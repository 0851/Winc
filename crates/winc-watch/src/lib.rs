//! 在文件所在的机器上监视目录，把变化经标准输出报告给 winc。
//!
//! 用于 winc 自己监视不到的目录：Windows 通过文件共享访问 WSL 发行版中的目录，变化通知不一定
//! 送达；远端主机上的目录则根本不在本机。在发行版内由程序 `winc-watch <目录>` 运行，在远端
//! 主机上由服务进程运行（见 [`run`]）。用 inotify 递归监视目录，不写任何文件。
//!
//! 消息以 NUL 结尾，第一个字节是类型，路径按原样的字节传输：
//!
//! ```text
//! 标准输出：  S            开始监视
//!            P<路径>       路径发生变化
//!            R            通知丢失或监视出错，需要重新扫描；两次之间至少间隔 `RESCAN_INTERVAL`
//!            E            超出系统允许的监视数量，随后退出
//! 标准输入：  W<路径>       另外监视该目录
//!            U<路径>       不再监视该目录
//! ```

use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use notify::event::EventKind;
use notify::{ErrorKind, RecursiveMode, Watcher as _};

/// 两次要求重新扫描之间的最短间隔（秒）。
///
/// 重新扫描要经文件共享遍历整个目录，持续出错时不能连续进行。未经实测，取值只决定通知丢失后界面最迟
/// 多久更新。
const RESCAN_INTERVAL: Duration = Duration::from_secs(5);

/// 一次通知要做的事。
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    /// 发送这些消息（可以为空）。
    Send(Vec<u8>),
    /// 要求重新扫描。
    Rescan,
    /// 超出系统允许的监视数量。
    Limit,
}

/// 重新扫描请求的限流状态。
#[derive(Default)]
struct Throttle {
    /// 上一次发送的时刻。
    last: Option<Instant>,
    /// 是否已安排延迟发送。
    scheduled: bool,
}

/// 一次重新扫描请求的处理结果。
#[derive(Debug, PartialEq, Eq)]
enum Rescan {
    /// 已经安排了延迟发送，忽略这次请求。
    Ignore,
    /// 现在就可以发送。
    Now,
    /// 间隔结束后发送一次。
    Later(Duration),
}

impl Throttle {
    /// 按 `now` 处理一次重新扫描请求并推进状态。
    fn request(&mut self, now: Instant) -> Rescan {
        if self.scheduled {
            return Rescan::Ignore;
        }
        let delay = rescan_delay(self.last, now);
        if delay.is_zero() {
            self.last = Some(now);
            Rescan::Now
        } else {
            self.scheduled = true;
            Rescan::Later(delay)
        }
    }

    /// 延迟的重新扫描已经发送，记下发送时刻。
    fn finish(&mut self, now: Instant) {
        self.last = Some(now);
        self.scheduled = false;
    }
}

/// 发送一条协议消息的函数：正式运行时写到标准输出，测试时用于记录消息。
type Emit = Arc<dyn Fn(&[u8]) + Send + Sync>;

/// 监视 `root` 并把变化写到标准输出。
///
/// `commands` 为真时从标准输入读取命令，标准输入结束时返回（发行版内的用法：winc 退出时随之
/// 退出）。为假时不读标准输入，一直监视到进程被结束（远端主机上的用法：标准输入在启动时就已
/// 关闭，由服务进程在连接断开或不再需要时结束本进程）。
///
/// # Errors
///
/// 无法创建监视器或无法监视 `root` 时返回 `notify::Error`；超出系统允许的监视数量时先报告
/// `E` 再返回错误。
pub fn run(root: &Path, commands: bool) -> notify::Result<()> {
    let mut input = io::stdin().lock();
    let emit: Emit = Arc::new(send);
    let mut park_step = noop;
    run_with(root, commands, &mut input, &emit, &mut park_step)
}

/// 正式运行时挂起线程前不需要额外步骤。
fn noop() {}

/// 用指定的输入和消息发送函数运行监视；`park_step` 在每次挂起线程前调用。
fn run_with(
    root: &Path,
    commands: bool,
    input: &mut dyn BufRead,
    emit: &Emit,
    park_step: &mut dyn FnMut(),
) -> notify::Result<()> {
    let throttle = Arc::new(Mutex::new(Throttle::default()));
    // 不跟随符号链接：文件树不展开链接到的目录，监视它们只会多占监视名额。
    let config = notify::Config::default().with_follow_symlinks(false);
    let handler = {
        let emit = Arc::clone(emit);
        move |event: notify::Result<notify::Event>| {
            handle_event(event, &throttle, std::process::exit, &emit);
        }
    };
    let mut watcher = notify::RecommendedWatcher::new(handler, config)?;
    watch_root(
        root,
        &mut |root| watcher.watch(root, RecursiveMode::Recursive),
        emit,
    )?;
    emit(b"S\0");
    if !commands {
        // 监视在 `notify` 自己的线程上进行；这里只需保持 `watcher` 存活。
        wait_forever(park_step);
    }

    apply_commands(input, &mut |command| match command {
        Command::Watch(path) => watcher.watch(path, RecursiveMode::Recursive),
        Command::Unwatch(path) => watcher.unwatch(path),
    });
    Ok(())
}

/// 阻塞当前线程直到进程被结束；每次挂起前调用 `step`。
fn wait_forever(step: &mut dyn FnMut()) -> ! {
    loop {
        step();
        std::thread::park();
    }
}

/// 处理一次文件系统通知。
fn handle_event(
    event: notify::Result<notify::Event>,
    throttle: &Arc<Mutex<Throttle>>,
    exit: fn(i32) -> !,
    emit: &Emit,
) {
    match classify(&event) {
        Outcome::Send(messages) => emit(&messages),
        Outcome::Rescan => request_rescan(throttle, emit),
        Outcome::Limit => {
            emit(b"E\0");
            exit(1);
        }
    }
}

/// 监视 `root`；超出系统允许的监视数量时先报告 `E`。
fn watch_root(
    root: &Path,
    watch: &mut dyn FnMut(&Path) -> notify::Result<()>,
    emit: &Emit,
) -> notify::Result<()> {
    if let Err(error) = watch(root) {
        if matches!(error.kind, ErrorKind::MaxFilesWatch) {
            emit(b"E\0");
        }
        return Err(error);
    }
    Ok(())
}

/// 标准输入中的一条命令。
enum Command<'a> {
    /// 另外监视该目录。
    Watch(&'a Path),
    /// 不再监视该目录。
    Unwatch(&'a Path),
}

/// 从 `input` 读取以 NUL 结尾的命令并处理；输入结束时返回。
fn apply_commands(
    input: &mut dyn BufRead,
    handle: &mut dyn FnMut(Command<'_>) -> notify::Result<()>,
) {
    let mut line = Vec::new();
    loop {
        line.clear();
        match input.read_until(0, &mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        // 没有结尾 NUL 的是被截断的命令。
        let Some((kind, path)) = line.strip_suffix(&[0]).and_then(<[u8]>::split_first) else {
            continue;
        };
        let Some(path) = path_from_bytes(path) else {
            continue;
        };
        // 附加目录是可选的：监视失败时打开的目录仍然有效。
        let _ = match kind {
            b'W' => handle(Command::Watch(&path)),
            b'U' => handle(Command::Unwatch(&path)),
            _ => Ok(()),
        };
    }
}

/// 判断一次通知要做的事；打开、读取文件不算变化，没有消息要发送。
fn classify(event: &notify::Result<notify::Event>) -> Outcome {
    match event {
        Ok(event) if event.need_rescan() => Outcome::Rescan,
        Ok(event) if matches!(event.kind, EventKind::Access(_)) => Outcome::Send(Vec::new()),
        Ok(event) => Outcome::Send(
            event
                .paths
                .iter()
                .flat_map(|path| {
                    let mut message = vec![b'P'];
                    message.extend_from_slice(&path_bytes(path));
                    message.push(0);
                    message
                })
                .collect(),
        ),
        Err(error) if matches!(error.kind, ErrorKind::MaxFilesWatch) => Outcome::Limit,
        Err(_) => Outcome::Rescan,
    }
}

/// 距离下一次可以要求重新扫描还要等多久；上一次在 `last`，现在是 `now`。
fn rescan_delay(last: Option<Instant>, now: Instant) -> Duration {
    last.map_or(Duration::ZERO, |last| {
        RESCAN_INTERVAL.saturating_sub(now.saturating_duration_since(last))
    })
}

/// 要求重新扫描：距上一次足够久时立即发送，否则安排在间隔结束时发送一次。
fn request_rescan(throttle: &Arc<Mutex<Throttle>>, emit: &Emit) {
    let action = throttle
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .request(Instant::now());
    match action {
        Rescan::Ignore => {}
        Rescan::Now => emit(b"R\0"),
        Rescan::Later(delay) => {
            let throttle = Arc::clone(throttle);
            let emit = Arc::clone(emit);
            std::thread::spawn(move || {
                std::thread::sleep(delay);
                throttle
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .finish(Instant::now());
                emit(b"R\0");
            });
        }
    }
}

/// 发送消息；winc 已退出、管道已关闭时结束进程。
fn send(message: &[u8]) {
    if message.is_empty() {
        return;
    }
    let mut output = io::stdout().lock();
    deliver(&mut output, message, std::process::exit);
}

/// 写出 `message`；失败时调用 `exit` 结束进程。
fn deliver(output: &mut dyn Write, message: &[u8], exit: fn(i32) -> !) {
    if output
        .write_all(message)
        .and_then(|()| output.flush())
        .is_err()
    {
        exit(0);
    }
}

/// 返回路径在消息中的字节，写法见 `winc_backend::host_path`：Unix 上按原样传输（文件名不一定
/// 是 UTF-8），Windows 上盘符作为第一段。
fn path_bytes(path: &Path) -> Vec<u8> {
    winc_backend::host_path::wire(path)
}

/// 把消息中的字节换成路径；不是绝对路径或无法换算时返回 `None`。
fn path_from_bytes(bytes: &[u8]) -> Option<PathBuf> {
    winc_backend::host_path::native(bytes).ok()
}

#[cfg(test)]
mod tests;
