//! 通用的 JSON-RPC 对端：复用语言服务器的进程与消息帧，正文在读取线程中交给调用方给出的函数
//! 转换后再取出。

use std::collections::VecDeque;
use std::io::{self, BufReader, BufWriter};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::client::lock;
use crate::transport::{self, Control, Exit, Frame, Launch, Process, Spawned};

/// 收件箱最多保留的条目数。
///
/// 超出时丢弃最早的条目，使对端不读取时内存仍有上限。
const MAX_ITEMS: usize = 1024;
/// 收件箱保留的正文总量上限（16 MiB）。
///
/// 单条正文已受调用方的上限约束，总量上限防止许多条较大的正文同时积压。
const MAX_BYTES: usize = 16 << 20;
/// 待写入队列最多保留的消息数。
///
/// 进程不读取标准输入时队列写满，之后的消息被丢弃，调用方不会被阻塞。
const MAX_QUEUED: usize = 1024;
/// 标准输出结束后检查进程是否退出的间隔（10 毫秒）。
///
/// 标准输出结束通常紧随进程退出，轮询在后台线程中进行，不占用界面线程。
const EXIT_POLL: Duration = Duration::from_millis(10);
/// 进程退出后等待标准错误读完的最长时间（200 毫秒）。
///
/// 其他进程仍持有管道时到达时限，此时放弃等待，不再延迟报告退出。
const DRAIN_WAIT: Duration = Duration::from_millis(200);

/// 对端发来的一项内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Incoming<M = String> {
    /// 一条完整的消息正文经转换函数得到的结果，默认为原样的 UTF-8 文本。
    Message(M),
    /// 一帧被跳过，原因是正文超过上限或不是 UTF-8。值为声明的正文长度（字节）。
    Skipped(u64),
    /// 标准错误的一行，不含换行符，空行不投递，超过 16 KiB 的部分以省略号代替。
    ///
    /// 收件箱已满时先丢弃最早的标准错误行，再丢弃其他条目，因此标准错误的输出不会挤掉消息。
    Stderr(String),
    /// 进程已退出或输出已结束，附带结束的方式。
    Exited(Ended),
}

/// 进程结束的方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// 以退出码结束。
    Code(i32),
    /// 被信号终止，值为信号编号。
    Signal(i32),
    /// 无法得知，例如输出结束而进程状态查询失败。
    Unknown,
}

/// 收件箱中的消息计入总量上限的字节数。
pub trait Body {
    /// 消息所占的字节数，通常为转换之前正文的长度。
    fn bytes(&self) -> usize;
}

impl Body for String {
    fn bytes(&self) -> usize {
        self.len()
    }
}

impl<M: Body> Incoming<M> {
    /// 条目占用的正文字节数。
    fn size(&self) -> usize {
        match self {
            Self::Message(body) => body.bytes(),
            Self::Stderr(line) => line.len(),
            Self::Skipped(_) | Self::Exited(_) => 0,
        }
    }
}

/// 标准错误的一行保留的字节数上限（16 KiB），超出的部分换成省略号。
const MAX_LINE: usize = 16 << 10;

/// 把标准错误的字节流切成行。
#[derive(Default)]
struct Lines {
    /// 当前行已读到的部分，不超过 [`MAX_LINE`] 字节加省略号。
    partial: Vec<u8>,
    /// 当前行是否已截断，为真时读到换行之前的内容都丢弃。
    cut: bool,
}

impl Lines {
    /// 读入 `chunk`，每读完一行调用一次 `emit`。
    fn feed(&mut self, chunk: &[u8], emit: &mut impl FnMut(String)) {
        let mut rest = chunk;
        while !rest.is_empty() {
            let newline = rest.iter().position(|&byte| byte == b'\n');
            let piece = &rest[..newline.unwrap_or(rest.len())];
            rest = &rest[newline.map_or(rest.len(), |at| at + 1)..];
            if !self.cut {
                let room = MAX_LINE - self.partial.len();
                if piece.len() > room {
                    self.partial.extend_from_slice(&piece[..room]);
                    self.partial.truncate(complete_end(&self.partial));
                    self.partial.extend_from_slice("…".as_bytes());
                    self.cut = true;
                } else {
                    self.partial.extend_from_slice(piece);
                }
            }
            if newline.is_some() {
                self.finish(emit);
            }
        }
    }

    /// 结束当前行：去掉行尾的回车，非空时交给 `emit`。
    fn finish(&mut self, emit: &mut impl FnMut(String)) {
        self.cut = false;
        let mut bytes = std::mem::take(&mut self.partial);
        if bytes.last() == Some(&b'\r') {
            bytes.pop();
        }
        if !bytes.is_empty() {
            emit(String::from_utf8_lossy(&bytes).into_owned());
        }
    }
}

/// 返回 `bytes` 去掉末尾不完整的 UTF-8 字符后的长度。
fn complete_end(bytes: &[u8]) -> usize {
    match std::str::from_utf8(bytes) {
        Err(error) if error.error_len().is_none() => error.valid_up_to(),
        _ => bytes.len(),
    }
}

/// 读取线程写入、调用方取出的条目。
struct Inbox<M> {
    /// 尚未取出的条目，按到达顺序排列。
    items: VecDeque<Incoming<M>>,
    /// `items` 中正文的总字节数。
    bytes: usize,
    /// 是否已经唤醒调用方且之后尚未取空。
    waking: bool,
}

impl<M> Default for Inbox<M> {
    fn default() -> Self {
        Self {
            items: VecDeque::new(),
            bytes: 0,
            waking: false,
        }
    }
}

/// 保留的标准错误末尾。
#[derive(Default)]
struct Log {
    /// 最近的标准错误字节。
    bytes: VecDeque<u8>,
    /// 标准错误是否已读到结束。
    closed: bool,
}

/// 句柄与后台线程共用的状态。
struct Shared<M> {
    /// 已到达的条目。
    inbox: Mutex<Inbox<M>>,
    /// 标准错误末尾。
    log: Mutex<Log>,
    /// 标准错误读完时通知。
    log_closed: Condvar,
    /// 句柄已释放，后台线程应尽快结束且不再唤醒调用方。
    stopping: AtomicBool,
    /// 有新条目时的唤醒回调。
    wake: Box<dyn Fn() + Send + Sync>,
}

impl<M: Body> Shared<M> {
    /// 入队一个条目。超出上限时先丢弃最早的标准错误行，没有时再丢弃最早的其他条目，`Exited`
    /// 始终保留。入队的是标准错误行而收件箱里已没有可丢弃的标准错误行时，丢弃这一行本身。
    /// 收件箱由空变为非空时才调用唤醒回调，之后到取空前不再重复调用。
    fn push(&self, item: Incoming<M>) {
        let wake = {
            let mut inbox = lock(&self.inbox);
            let size = item.size();
            let stderr = matches!(item, Incoming::Stderr(_));
            while !matches!(item, Incoming::Exited(_))
                && (inbox.items.len() >= MAX_ITEMS || inbox.bytes + size > MAX_BYTES)
            {
                let oldest = (inbox.items.iter())
                    .position(|item| matches!(item, Incoming::Stderr(_)))
                    .or_else(|| {
                        let other = |item: &Incoming<M>| !matches!(item, Incoming::Exited(_));
                        inbox.items.iter().position(other).filter(|_| !stderr)
                    });
                let Some(index) = oldest else {
                    if stderr {
                        return;
                    }
                    break;
                };
                if let Some(dropped) = inbox.items.remove(index) {
                    inbox.bytes -= dropped.size();
                }
            }
            inbox.bytes += size;
            inbox.items.push_back(item);
            !std::mem::replace(&mut inbox.waking, true)
        };
        if wake && !self.stopping.load(Ordering::Relaxed) {
            (self.wake)();
        }
    }
}

/// 一个子进程上的 JSON-RPC 对端，所有操作都不阻塞调用线程。
///
/// 消息体按 `Content-Length` 定界，进程、管道与线程的处理与语言服务器客户端相同。
/// 释放句柄时终止进程及其派生的进程，回收工作交给后台线程。
pub struct Peer<M = String> {
    /// 与后台线程共用的状态。
    shared: Arc<Shared<M>>,
    /// 向写入线程提交消息的队列，关闭后为空。
    send: Mutex<Option<SyncSender<String>>>,
    /// 进程的控制，读取线程在输出结束后用它检查退出。
    control: Arc<Mutex<Box<dyn Control>>>,
}

impl Peer {
    /// 按 `launch` 启动进程，接收的单条正文上限为 `max_message` 字节，正文原样取出。
    ///
    /// `wake` 在后台线程中调用，表示有新条目可取。取空之前至多调用一次。
    ///
    /// # Errors
    ///
    /// 进程无法启动或后台线程无法创建时返回错误。
    pub fn start(
        launch: Launch,
        max_message: u64,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> io::Result<Self> {
        Self::start_with(launch, max_message, |body| body, wake)
    }
}

impl<M: Body + Send + 'static> Peer<M> {
    /// 同 [`Peer::start`]，每条正文在读取线程中经 `decode` 转换后入队。
    ///
    /// # Errors
    ///
    /// 进程无法启动或后台线程无法创建时返回错误。
    pub fn start_with(
        launch: Launch,
        max_message: u64,
        decode: impl Fn(String) -> M + Send + 'static,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> io::Result<Self> {
        let Spawned {
            stdin,
            stdout,
            stderr,
            control,
        } = match launch {
            Launch::Command(mut command) => transport::local(Process::spawn(&mut command)?)?,
            Launch::Spawned(spawned) => spawned,
        };
        let shared = Arc::new(Shared {
            inbox: Mutex::default(),
            log: Mutex::default(),
            log_closed: Condvar::new(),
            stopping: AtomicBool::new(false),
            wake: Box::new(wake),
        });
        let control = Arc::new(Mutex::new(control));
        let (send, recv) = mpsc::sync_channel::<String>(MAX_QUEUED);
        let peer = Self {
            shared: Arc::clone(&shared),
            send: Mutex::new(Some(send)),
            control: Arc::clone(&control),
        };

        std::thread::Builder::new()
            .name("winc-rpc-writer".into())
            .spawn(move || {
                let mut stdin = BufWriter::new(stdin);
                while let Ok(body) = recv.recv() {
                    if transport::write(&mut stdin, &body).is_err() {
                        break;
                    }
                }
            })?;
        let log_shared = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("winc-rpc-stderr".into())
            .spawn(move || {
                let mut lines = Lines::default();
                let mut emit = |line| {
                    if !log_shared.stopping.load(Ordering::Relaxed) {
                        log_shared.push(Incoming::Stderr(line));
                    }
                };
                transport::read_chunks(stderr, |chunk| {
                    transport::retain_tail(&mut lock(&log_shared.log).bytes, chunk);
                    lines.feed(chunk, &mut emit);
                });
                lines.finish(&mut emit);
                lock(&log_shared.log).closed = true;
                log_shared.log_closed.notify_all();
            })?;
        std::thread::Builder::new()
            .name("winc-rpc-reader".into())
            .spawn(move || {
                let failed = read_frames(stdout, max_message, &shared, &decode).is_err();
                let ended = finish(&control, failed, &shared);
                if !shared.stopping.load(Ordering::Relaxed) {
                    shared.push(Incoming::Exited(ended));
                }
            })?;
        Ok(peer)
    }

    /// 排入一条消息正文，由写入线程加帧后写入。进程已退出、输入已关闭或队列已满时不做任何事。
    pub fn send(&self, body: String) {
        let mut send = lock(&self.send);
        if let Some(queue) = send.as_ref()
            && let Err(TrySendError::Disconnected(_)) = queue.try_send(body)
        {
            *send = None;
        }
    }

    /// 取出已到达的至多 `limit` 个条目追加到 `out`，不等待。返回是否还有剩余。
    pub fn drain(&self, limit: usize, out: &mut Vec<Incoming<M>>) -> bool {
        let mut inbox = lock(&self.shared.inbox);
        let count = limit.min(inbox.items.len());
        let taken: Vec<_> = inbox.items.drain(..count).collect();
        inbox.bytes -= taken.iter().map(Incoming::size).sum::<usize>();
        out.extend(taken);
        let more = !inbox.items.is_empty();
        inbox.waking = more;
        more
    }

    /// 关闭进程的标准输入，使其可以自行退出。此前排入的消息仍会写完。
    pub fn close(&self) {
        lock(&self.send).take();
    }

    /// 返回目前保留的标准错误末尾。无效的 UTF-8 字节以替代字符显示。
    pub fn stderr_tail(&self) -> String {
        let bytes: Vec<_> = lock(&self.shared.log).bytes.iter().copied().collect();
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

impl<M> Drop for Peer<M> {
    /// 终止进程及其派生的进程。后台线程在管道关闭后自行结束并回收进程。
    fn drop(&mut self) {
        self.shared.stopping.store(true, Ordering::Relaxed);
        lock(&self.control).kill();
    }
}

/// 逐帧读取标准输出，正文经 `decode` 转换后入队，读到结束时返回。
///
/// # Errors
///
/// 读取失败或报头无效时返回错误，此后无法在流中重新定位下一帧。
fn read_frames<M: Body>(
    stdout: impl io::Read,
    max_message: u64,
    shared: &Shared<M>,
    decode: &impl Fn(String) -> M,
) -> io::Result<()> {
    let mut stdout = BufReader::new(stdout);
    let mut body = Vec::new();
    loop {
        match transport::read_limited(&mut stdout, &mut body, max_message)? {
            Frame::Message => match String::from_utf8(std::mem::take(&mut body)) {
                Ok(text) => shared.push(Incoming::Message(decode(text))),
                Err(error) => shared.push(Incoming::Skipped(
                    u64::try_from(error.as_bytes().len()).unwrap_or(u64::MAX),
                )),
            },
            Frame::Skipped(length) => shared.push(Incoming::Skipped(length)),
            Frame::End => return Ok(()),
        }
    }
}

/// 输出结束后等待进程退出，终止其遗留的进程，等标准错误读完，返回结束的方式。
///
/// `failed` 为真时输出已无法解析，先终止进程。句柄释放时提前返回。
fn finish<M>(control: &Mutex<Box<dyn Control>>, failed: bool, shared: &Shared<M>) -> Ended {
    if failed {
        lock(control).kill();
    }
    let exit = loop {
        let status = lock(control).try_wait();
        match status {
            Ok(Some(exit)) => break Some(exit),
            Ok(None) if shared.stopping.load(Ordering::Relaxed) => return Ended::Unknown,
            Ok(None) => std::thread::sleep(EXIT_POLL),
            Err(_) => break None,
        }
    };
    // 进程留下的子进程可能仍持有输出管道。
    lock(control).kill();
    let until = Instant::now() + DRAIN_WAIT;
    let mut log = lock(&shared.log);
    while !log.closed {
        let wait = until.saturating_duration_since(Instant::now());
        if wait.is_zero() {
            break;
        }
        log = shared
            .log_closed
            .wait_timeout(log, wait)
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .0;
    }
    exit.as_ref().map_or(Ended::Unknown, ended)
}

/// 由退出状态的描述得出结束的方式：`exit status: 1` 为退出码，`signal: 15 (SIGTERM)` 为信号。
fn ended(exit: &Exit) -> Ended {
    if exit.success {
        return Ended::Code(0);
    }
    let number = |text: &str| -> Option<i32> {
        let digits = text.trim_start();
        let end = (digits.find(|c: char| !c.is_ascii_digit() && c != '-')).unwrap_or(digits.len());
        digits[..end].parse().ok()
    };
    if let Some(rest) = exit.text.strip_prefix("signal:") {
        return number(rest).map_or(Ended::Unknown, Ended::Signal);
    }
    (exit.text.rsplit(':').next())
        .and_then(number)
        .map_or(Ended::Unknown, Ended::Code)
}

#[cfg(test)]
mod tests;
