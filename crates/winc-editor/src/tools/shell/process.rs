//! 运行外部程序：写入标准输入，同时收集标准输出和标准错误；超时或取消时连同它启动的子进程
//! 一起终止。

use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use winc_i18n::t;

/// 标准输出、标准错误各自允许收集的最大字节数（64 MiB，取自调参）。
///
/// 任一路超过该值即视为失败（[`RunError::TooLarge`]）并终止进程组，防止失控的程序耗尽内存。
pub(crate) const MAX_OUTPUT: usize = 64 << 20;
/// 程序退出后，等待其遗留的子进程释放输出管道的时长（200 毫秒，取自调参）；超时后终止进程组。
const GRACE: Duration = Duration::from_millis(200);
/// 启动程序最多尝试的次数（次，取自调参）。
#[cfg(unix)]
const SPAWN_TRIES: u32 = 5;

/// 程序的运行结果：退出状态和捕获的输出。
#[derive(Debug)]
pub(crate) struct Output {
    /// 程序的退出状态。
    pub status: ExitStatus,
    /// 标准输出的内容（字节）。
    pub stdout: Vec<u8>,
    /// 标准错误的内容（字节）；调用方没有把它设为 `Stdio::piped()` 时为空。
    pub stderr: Vec<u8>,
}

/// 运行外部程序时的失败原因。
#[derive(Debug)]
pub(crate) enum RunError {
    /// 无法启动程序（如找不到、没有执行权限），或无法获取退出状态。
    Spawn(io::Error),
    /// 超过限定时间仍未结束。
    Timeout,
    /// 输出超过了 [`MAX_OUTPUT`]。
    TooLarge,
    /// 已被 [`Cancel`] 取消。
    Cancelled,
}

impl std::fmt::Display for RunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RunError::Spawn(e) => write!(f, "{e}"),
            RunError::Timeout => f.write_str(t!("editor-process-timeout")),
            RunError::TooLarge => f.write_str(t!("editor-process-too-large")),
            RunError::Cancelled => f.write_str(t!("editor-process-cancelled")),
        }
    }
}

/// 用于取消同一任务下所有运行中程序的句柄。
///
/// 取消在程序启动之前也有效：已经取消时不再启动程序，启动途中取消的立即被终止。
#[derive(Debug, Clone, Default)]
pub struct Cancel(Arc<Mutex<CancelState>>);

#[derive(Debug, Default)]
struct CancelState {
    cancelled: bool,
    groups: Vec<Group>,
}

/// 取消、超时、输出超过上限时共用同一组进程。
#[derive(Clone, Debug)]
struct Group {
    #[cfg(unix)]
    pid: Arc<Mutex<Option<u32>>>,
    #[cfg(windows)]
    job: Arc<winc_backend::local::ProcessJob>,
}

impl Group {
    fn same(&self, other: &Self) -> bool {
        #[cfg(unix)]
        return Arc::ptr_eq(&self.pid, &other.pid);
        #[cfg(windows)]
        return Arc::ptr_eq(&self.job, &other.job);
    }

    #[allow(unsafe_code)]
    fn kill(&self) {
        #[cfg(unix)]
        if let Some(pid) = *self.pid.lock().unwrap_or_else(PoisonError::into_inner) {
            // SAFETY: 命令自成一组，持锁期间组长尚未回收，不会误用已复用的进程号。
            unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGKILL) };
        }
        #[cfg(windows)]
        self.job.terminate();
    }
}

impl Cancel {
    /// 请求取消：标记为已取消，并终止正在运行的进程组。
    pub fn cancel(&self) {
        let mut state = self.lock();
        state.cancelled = true;
        for group in &state.groups {
            group.kill();
        }
    }

    /// 是否已经请求取消。
    pub fn is_cancelled(&self) -> bool {
        self.lock().cancelled
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, CancelState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// 运行结束时只注销当前命令，同一任务的其他命令仍可取消。
struct Registration {
    cancel: Cancel,
    group: Group,
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.cancel
            .lock()
            .groups
            .retain(|group| !group.same(&self.group));
        // 管道线程可能晚于命令返回，回收组长前先禁止它们再向进程组发信号。
        #[cfg(unix)]
        self.group
            .pid
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
    }
}

/// 启动后立即登记，避免在设置管道和启动读取线程期间遗漏取消请求。
fn spawn(command: &mut Command, cancel: &Cancel) -> Result<(Child, Registration), RunError> {
    crate::wsl::drop_unset(command);
    #[cfg(unix)]
    let (mut child, group) = {
        const TEXT_BUSY: i32 = 26;
        std::os::unix::process::CommandExt::process_group(command, 0);
        let mut tries = 1;
        let child = loop {
            match command.spawn() {
                Err(e) if e.raw_os_error() == Some(TEXT_BUSY) && tries < SPAWN_TRIES => {
                    thread::sleep(Duration::from_millis(10 * u64::from(tries)));
                    tries += 1;
                }
                result => break result.map_err(RunError::Spawn)?,
            }
        };
        let pid = Arc::new(Mutex::new(Some(child.id())));
        (child, Group { pid })
    };
    #[cfg(windows)]
    let (mut child, group) = {
        let (child, job) =
            winc_backend::local::ProcessJob::spawn(command).map_err(RunError::Spawn)?;
        (child, Group { job: Arc::new(job) })
    };
    let mut state = cancel.lock();
    if state.cancelled {
        drop(state);
        group.kill();
        let _ = child.wait();
        return Err(RunError::Cancelled);
    }
    state.groups.push(group.clone());
    Ok((
        child,
        Registration {
            cancel: cancel.clone(),
            group,
        },
    ))
}

/// 运行 `command`，最多等待 `timeout`，返回退出状态和捕获的输出。
///
/// 标准输入不继承 winc 自己的；程序自成一个进程组，超时、取消、输出过多时终止整个进程组。
/// `command` 的工作目录在远端主机上时，命令在该主机上运行（见 [`run_remote`]）。
///
/// # Errors
///
/// 无法启动、超时、输出超过 [`MAX_OUTPUT`]、已取消时，分别返回 [`RunError::Spawn`]、
/// [`RunError::Timeout`]、[`RunError::TooLarge`]、[`RunError::Cancelled`]。
pub(crate) fn run(
    command: &mut Command,
    input: Vec<u8>,
    timeout: Duration,
    cancel: &Cancel,
) -> Result<Output, RunError> {
    run_watched(command, input, timeout, cancel, None)
}

/// 命令运行途中每读到一段输出（标准输出或标准错误）就调用一次，在读取的线程上。
pub(crate) type Watch = Arc<dyn Fn(&[u8]) + Send + Sync>;

/// 和 [`run`] 相同，另外把运行途中读到的输出随时交给 `watch`。
///
/// 在远端运行的命令结束后才取回输出，途中不调用 `watch`。
pub(crate) fn run_watched(
    command: &mut Command,
    input: Vec<u8>,
    timeout: Duration,
    cancel: &Cancel,
    watch: Option<Watch>,
) -> Result<Output, RunError> {
    // 已经取消时不启动：启动后再终止的，返回时它在 Windows 上的子进程可能还没退出，
    // 仍占着工作目录中刚写的文件。
    if cancel.is_cancelled() {
        return Err(RunError::Cancelled);
    }
    if let Some(dir) = command.get_current_dir()
        && winc_backend::is_remote(dir)
    {
        return run_remote(command, dir, input, timeout, cancel);
    }
    let watch = [watch.clone(), watch];
    let feed = Feed::Once(input);
    let (status, [stdout, stderr]) =
        run_local(command, feed, timeout, cancel, watch, [Some(MAX_OUTPUT); 2]);
    Ok(Output {
        status: status?,
        stdout,
        stderr,
    })
}

/// 和 [`run`] 相同，只在本机运行，标准输出最多收集 `stdout_limit` 字节，超过时返回
/// [`RunError::TooLarge`]。
///
/// # Errors
///
/// 同 [`run`]。
pub(crate) fn run_limited(
    command: &mut Command,
    input: Vec<u8>,
    timeout: Duration,
    cancel: &Cancel,
    stdout_limit: usize,
) -> Result<Output, RunError> {
    if cancel.is_cancelled() {
        return Err(RunError::Cancelled);
    }
    let feed = Feed::Once(input);
    let limits = [Some(stdout_limit), Some(MAX_OUTPUT)];
    let (status, [stdout, stderr]) =
        run_local(command, feed, timeout, cancel, [None, None], limits);
    Ok(Output {
        status: status?,
        stdout,
        stderr,
    })
}

/// 流式写入子进程标准输入的回调。
pub(crate) type StdinWriter = Box<dyn FnOnce(&mut dyn Write) + Send>;
/// 流式消费子进程标准输出的回调。
pub(crate) type StdoutSink = Box<dyn FnMut(&[u8]) -> io::Result<()> + Send>;

/// 和 [`run`] 相同，但标准输入由 `stdin_writer` 流式写入、标准输出直接交给 `stdout_sink`
/// 消费，不把全文加载进内存。仅在本机运行，标准错误仍按 [`MAX_OUTPUT`] 捕获。
///
/// # Errors
///
/// 同 [`run`]；`stdout_sink` 返回错误时终止进程组并返回 [`RunError::Spawn`]。
pub(crate) fn run_streaming(
    command: &mut Command,
    stdin_writer: Option<StdinWriter>,
    mut stdout_sink: StdoutSink,
    timeout: Duration,
    cancel: &Cancel,
) -> Result<(ExitStatus, Vec<u8>), RunError> {
    if cancel.is_cancelled() {
        return Err(RunError::Cancelled);
    }
    command
        .stdin(if stdin_writer.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped());
    let (mut child, registration) = spawn(command, cancel)?;
    let group = &registration.group;
    let deadline = Instant::now() + timeout;
    let too_large = Arc::new(AtomicBool::new(false));

    if let (Some(mut stdin), Some(write_fn)) = (child.stdin.take(), stdin_writer) {
        thread::spawn(move || {
            write_fn(&mut stdin);
        });
    }

    let (stdout_tx, stdout_rx) = mpsc::channel::<io::Result<()>>();
    if let Some(mut pipe) = child.stdout.take() {
        let group = group.clone();
        thread::spawn(move || {
            let mut buf = vec![0u8; 64 << 10];
            let res = loop {
                match pipe.read(&mut buf) {
                    Ok(0) => break Ok(()),
                    Ok(n) => {
                        if let Err(err) = stdout_sink(&buf[..n]) {
                            group.kill();
                            break Err(err);
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(err) => break Err(err),
                }
            };
            let _ = stdout_tx.send(res);
        });
    } else {
        let _ = stdout_tx.send(Ok(()));
    }

    let (stderr_tx, stderr_rx) = mpsc::channel::<Vec<u8>>();
    if let Some(pipe) = child.stderr.take() {
        let too_large = too_large.clone();
        let group = group.clone();
        thread::spawn(move || {
            let _ = stderr_tx.send(read_capped(
                pipe,
                &group,
                &too_large,
                None,
                Some(MAX_OUTPUT),
            ));
        });
    } else {
        let _ = stderr_tx.send(Vec::new());
    }

    let (status, stdout_res, stderr) =
        registration.finish(child, deadline, Some(stdout_rx), stderr_rx);
    if cancel.is_cancelled() {
        return Err(RunError::Cancelled);
    }
    if too_large.load(Ordering::Relaxed) {
        return Err(RunError::TooLarge);
    }
    if let Some(Err(err)) = stdout_res {
        return Err(if err.kind() == io::ErrorKind::FileTooLarge {
            RunError::TooLarge
        } else {
            RunError::Spawn(err)
        });
    }
    let status = status?;
    Ok((status, stderr))
}

/// 交给程序的标准输入。
pub enum Feed {
    /// 写入这些字节后关闭，为空时接空设备。
    Once(Vec<u8>),
    /// 写入这些字节后保持打开，直到程序结束或这次运行返回。读标准输入的一端读到结束，即可知道
    /// 本机一端的进程已经不在，例如经 `ssh` 或 `wsl.exe` 运行的命令在本机的进程被终止。
    Held(Vec<u8>),
}

/// 在本机运行命令，`watch` 依次对应标准输出和标准错误，返回退出状态和两路输出。
fn run_local(
    command: &mut Command,
    feed: Feed,
    timeout: Duration,
    cancel: &Cancel,
    watch: [Option<Watch>; 2],
    limits: [Option<usize>; 2],
) -> (Result<ExitStatus, RunError>, [Vec<u8>; 2]) {
    let failed = |error| (Err(error), Default::default());
    let (input, held) = match feed {
        Feed::Once(input) => (input, false),
        Feed::Held(input) => (input, true),
    };
    let stdin = if input.is_empty() && !held {
        // 不继承 winc 自己的标准输入：从终端启动 winc 时，读标准输入的 hooks、凭据助手会一直
        // 等终端输入，直到超时。
        Stdio::null()
    } else {
        Stdio::piped()
    };
    command.stdin(stdin).stdout(Stdio::piped());
    let (mut child, registration) = match spawn(command, cancel) {
        Ok(pair) => pair,
        Err(error) => return failed(error),
    };
    let group = &registration.group;
    let deadline = Instant::now() + timeout;
    let too_large = Arc::new(AtomicBool::new(false));

    // 保持标准输入打开的线程等它断开：这次运行返回时随之断开，线程关闭标准输入后结束。
    let (_hold, release) = mpsc::channel::<()>();
    if let Some(mut stdin) = child.stdin.take() {
        // 输入与每路输出各占一个线程：先写完输入再读输出会互相等待而锁死。
        // 程序没读完输入就退出（报错或根本不读输入）时，写入会失败；忽略该错误，结果以退出状态
        // 为准。
        thread::spawn(move || {
            let _ = stdin.write_all(&input);
            if held {
                let _ = release.recv();
            }
        });
    }
    let [stdout_limit, stderr_limit] = limits;
    let [stdout_watch, stderr_watch] = watch;
    let readers = [
        (
            child
                .stdout
                .take()
                .map(|p| Box::new(p) as Box<dyn Read + Send>),
            stdout_limit,
            stdout_watch,
        ),
        (
            child
                .stderr
                .take()
                .map(|p| Box::new(p) as Box<dyn Read + Send>),
            stderr_limit,
            stderr_watch,
        ),
    ]
    .map(|(pipe, limit, watch)| {
        let (sender, receiver) = mpsc::channel();
        if let Some(pipe) = pipe {
            let too_large = too_large.clone();
            let group = group.clone();
            thread::spawn(move || {
                let _ = sender.send(read_capped(pipe, &group, &too_large, watch.as_ref(), limit));
            });
        } else {
            let _ = sender.send(Vec::new());
        }
        receiver
    });

    let [stdout, stderr] = readers;
    let (mut status, stdout, stderr) = registration.finish(child, deadline, Some(stdout), stderr);
    let outputs = [stdout.unwrap_or_default(), stderr];
    if cancel.is_cancelled() {
        status = Err(RunError::Cancelled);
    } else if too_large.load(Ordering::Relaxed) {
        status = Err(RunError::TooLarge);
    }
    (status, outputs)
}

/// 等待退出但不回收，避免在超时或取消期间复用进程组号。
#[cfg(unix)]
#[allow(unsafe_code)]
fn wait_for_exit(pid: u32) -> io::Result<()> {
    let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::uninit();
    loop {
        // SAFETY: 只等待本命令。info 指向可写的 siginfo_t，调用后不读取其中的字段。
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                pid,
                info.as_mut_ptr(),
                libc::WEXITED | libc::WNOWAIT,
            )
        };
        if result == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

impl Registration {
    /// 先等组长退出并收完两路输出，再注销并回收。超时时由等待线程负责回收。
    fn finish<T>(
        self,
        child: Child,
        deadline: Instant,
        stdout: Option<mpsc::Receiver<T>>,
        stderr: mpsc::Receiver<Vec<u8>>,
    ) -> (Result<ExitStatus, RunError>, Option<T>, Vec<u8>) {
        let (sender, exited) = mpsc::sync_channel(0);
        thread::spawn(move || {
            #[cfg(unix)]
            let result = wait_for_exit(child.id());
            #[cfg(windows)]
            let mut child = child;
            #[cfg(windows)]
            let result = child.wait().map(|_| ());
            if let Err(error) = sender.send((child, result)) {
                let (mut child, _) = error.0;
                let _ = child.wait();
            }
        });
        let wait = deadline.saturating_duration_since(Instant::now());
        let (child, mut status, deadline) = match exited.recv_timeout(wait) {
            Ok((child, result)) => (Some(child), result.map_err(RunError::Spawn), deadline),
            Err(_) => {
                self.group.kill();
                // 普通命令超时仍要收取管道里已有的内容，例如插件已经列出的候选项。
                (None, Err(RunError::Timeout), Instant::now() + GRACE)
            }
        };
        let stdout = stdout.and_then(|rx| self.group.collect(rx, deadline, &mut status));
        let stderr = self
            .group
            .collect(stderr, deadline, &mut status)
            .unwrap_or_default();
        // 先注销，再回收或断开与等待线程的通道，保证它也不会提前回收组长。
        drop(self);
        let result = match child {
            Some(mut child) => status.and(child.wait().map_err(RunError::Spawn)),
            None => Err(RunError::Timeout),
        };
        (result, stdout, stderr)
    }
}

impl Group {
    /// 包装程序退出后，给仍持有管道的子进程留出收尾时间。终止后继续收取已有输出。
    fn collect<T>(
        &self,
        receiver: mpsc::Receiver<T>,
        deadline: Instant,
        status: &mut Result<(), RunError>,
    ) -> Option<T> {
        let left = || {
            deadline
                .saturating_duration_since(Instant::now())
                .min(GRACE)
        };
        if let Ok(value) = receiver.recv_timeout(left()) {
            return Some(value);
        }
        self.kill();
        match receiver.recv_timeout(left()) {
            Ok(value) => Some(value),
            Err(_) => {
                *status = Err(RunError::Timeout);
                None
            }
        }
    }
}

/// 把 `command` 的程序、参数和显式设置的环境变量换成在远端运行的命令，标准输入为 `input`。
///
/// 调用方不能把本机的环境整个设置到 `command` 上再交到这里：那样本机的变量会发到远端。
fn remote_exec(command: &Command, input: Vec<u8>) -> winc_backend::remote::Exec {
    let mut exec =
        winc_backend::remote::Exec::new(command.get_program().as_encoded_bytes()).stdin(input);
    for arg in command.get_args() {
        exec = exec.arg(arg.as_encoded_bytes());
    }
    // 值为 `None` 的是要从环境中移除的变量：本机的环境原本就不传递，无需处理。本机的 askpass
    // 程序和它的端点在远端没有意义，不传：远端的输入请求另经连接转回（见 `Askpass`）。
    for (name, value) in command.get_envs() {
        if let Some(value) = value.filter(|_| !ASKPASS_VARS.iter().any(|var| name == *var)) {
            exec = exec.env(name.as_encoded_bytes(), value.as_encoded_bytes());
        }
    }
    exec
}

/// 为本机的 `git` 设置 askpass 程序的各个环境变量，见 `Git::ask_through`。
const ASKPASS_VARS: [&str; 4] = [
    "GIT_ASKPASS",
    "SSH_ASKPASS",
    "SSH_ASKPASS_REQUIRE",
    crate::git::ASKPASS_ENDPOINT,
];

/// `command` 上设置的本机 askpass 程序及其端点：远端运行的命令需要用户输入时，由它在本机
/// 询问用户。
struct Askpass {
    program: std::ffi::OsString,
    endpoint: std::ffi::OsString,
}

impl Askpass {
    /// 取出 `command` 上设置的 askpass 程序；没有设置时返回 `None`。
    fn of(command: &Command) -> Option<Self> {
        let value = |wanted: &str| {
            let found = command.get_envs().find(|(name, _)| *name == wanted)?;
            found.1.map(std::ffi::OsStr::to_os_string)
        };
        Some(Self {
            program: value("GIT_ASKPASS")?,
            endpoint: value(crate::git::ASKPASS_ENDPOINT)?,
        })
    }

    /// 运行本机的 askpass 程序回答远端的一次提问，方式与 `git` 运行它相同：提示作为参数，
    /// 答复取自标准输出；用户取消（程序以失败状态退出）时返回 `None`。
    fn answer(&self, ask: &winc_backend::remote::Ask) -> Option<Vec<u8>> {
        let mut program = Command::new(&self.program);
        program
            .arg(String::from_utf8_lossy(&ask.prompt).as_ref())
            .env(crate::git::ASKPASS_ENDPOINT, &self.endpoint)
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        // Windows 上图形程序启动命令行工具时默认弹出控制台窗口：`CREATE_NO_WINDOW`
        // （0x0800_0000）使其不创建窗口。
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut program, 0x0800_0000);
        if !ask.mode.is_empty() {
            program.env(
                "SSH_ASKPASS_PROMPT",
                String::from_utf8_lossy(&ask.mode).as_ref(),
            );
        }
        let output = program
            .output()
            .ok()
            .filter(|output| output.status.success())?;
        let reply = output.stdout;
        Some(
            reply
                .strip_suffix(b"\n")
                .map_or(reply.clone(), <[u8]>::to_vec),
        )
    }
}

/// 在目录 `dir` 所在的远端主机上运行 `command`，以 `dir` 为工作目录。
///
/// 传给远端的是 `command` 的程序、参数和显式设置的环境变量；本机的环境不传递，命令继承远端
/// 服务进程的环境。超时和取消由远端强制结束命令（连同它启动的子进程）。输出超过
/// [`MAX_OUTPUT`] 时结束命令，不继续接收。
fn run_remote(
    command: &Command,
    dir: &Path,
    input: Vec<u8>,
    timeout: Duration,
    cancel: &Cancel,
) -> Result<Output, RunError> {
    use winc_backend::remote;

    let mut exec = remote_exec(command, input).limit(MAX_OUTPUT);
    let askpass = Askpass::of(command);
    if askpass.is_some() {
        exec = exec.asking();
    }
    if cancel.is_cancelled() {
        return Err(RunError::Cancelled);
    }
    let deadline = Instant::now() + timeout;
    let stop = || cancel.is_cancelled() || Instant::now() >= deadline;
    let answer = |ask: &remote::Ask| askpass.as_ref().and_then(|askpass| askpass.answer(ask));
    let output = match remote::exec_asking(dir, &exec, &stop, &answer) {
        Ok(output) => output,
        Err(_) if cancel.is_cancelled() => return Err(RunError::Cancelled),
        Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(RunError::Timeout),
        Err(e) if e.kind() == io::ErrorKind::FileTooLarge => return Err(RunError::TooLarge),
        Err(e) => return Err(RunError::Spawn(e)),
    };
    Ok(Output {
        status: exit_status(output.code),
        stdout: output.stdout,
        stderr: output.stderr,
    })
}

/// 把远端命令的退出码换成本机的退出状态；被信号结束（没有退出码）时是一个表示失败的状态。
fn exit_status(code: Option<i32>) -> ExitStatus {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        // 等待状态的低 7 位是结束进程的信号，为 0 时第 8 到 15 位是退出码。
        ExitStatus::from_raw(code.map_or(libc::SIGKILL, |code| (code & 0xFF) << 8))
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::ExitStatusExt;
        ExitStatus::from_raw(code.map_or(1, i32::cast_unsigned))
    }
}

/// 读取管道直到关闭，最多读 `limit` 字节，返回已读到的内容。每读到一段先交给 `watch`。
///
/// 超过上限时设置 `too_large` 并终止进程组。`limit` 为 `None` 时不保留读到的内容，也
/// 没有上限，返回空。
fn read_capped(
    mut pipe: impl Read,
    group: &Group,
    too_large: &AtomicBool,
    watch: Option<&Watch>,
    limit: Option<usize>,
) -> Vec<u8> {
    let mut out = Vec::new();
    // 每次读 64 KiB，与常见的管道缓冲区大小相当，读满一次的等待即可返回。
    let mut buffer = vec![0; 64 << 10];
    loop {
        match pipe.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => {
                let data = &buffer[..n];
                if let Some(limit) = limit {
                    if out.len() + n > limit {
                        out.extend_from_slice(&data[..limit - out.len()]);
                        too_large.store(true, Ordering::Relaxed);
                        group.kill();
                        break;
                    }
                    out.extend_from_slice(data);
                }
                if let Some(watch) = watch {
                    watch(data);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    out
}

mod stream;
pub(crate) use stream::{Stream, StreamError};

#[cfg(all(test, unix))]
mod tests;

/// 插件命令允许接收的 UTF-8 输入和标准输出的字节上限。
pub const PLUGIN_TEXT_LIMIT: usize = 16 << 20;

/// 后台插件命令的结束方式。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackgroundExit {
    /// 程序自行退出，参数为退出码。
    Code(i32),
    /// 程序被信号终止，参数为信号编号。
    Signal(i32),
    /// 运行被取消，程序连同它启动的子进程一起被终止。
    Cancelled,
    /// 程序无法启动、超时或输出过多，参数为原因。
    Failed(String),
}

/// 后台插件命令结束后要用到的标准输出。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kept {
    /// 全部内容，超过 [`PLUGIN_TEXT_LIMIT`] 时终止程序并以失败结束。
    Whole,
    /// 只要末尾这么多字节，输出的长度不受限制。
    Tail(usize),
    /// 不需要，输出的长度不受限制。
    Nothing,
}

/// 后台插件命令保留的标准输出与失败原因。
pub struct BackgroundOutput {
    /// 按 [`Kept`] 保留的标准输出，无法解码的字节替换为 Unicode 替换字符。
    pub stdout: String,
    /// 只保留末尾时，之前是否还有输出。
    pub cut: bool,
    /// 失败时的原因及输出末尾。
    pub failure: Option<String>,
    /// 命令的结束方式。
    pub exit: BackgroundExit,
}

/// 一路或两路输出的末尾，最多 `limit` 字节。
struct Tail {
    bytes: std::collections::VecDeque<u8>,
    limit: usize,
    /// 是否删去过更早的内容。
    cut: bool,
}

impl Tail {
    fn new(limit: usize) -> Self {
        Self {
            bytes: std::collections::VecDeque::with_capacity(limit),
            limit,
            cut: false,
        }
    }

    fn push(&mut self, data: &[u8]) {
        let tail = &data[data.len().saturating_sub(self.limit)..];
        let excess = (self.bytes.len() + tail.len()).saturating_sub(self.limit);
        self.cut |= excess > 0 || tail.len() < data.len();
        self.bytes.drain(..excess);
        self.bytes.extend(tail);
    }
}

/// 运行已配置的后台插件命令，写入标准输入 `feed`，标准输出按 `kept` 保留，标准错误不保留。
/// `cancel` 取消时终止程序及其启动的子进程。
///
/// 运行途中每读到一段输出就在读取的线程上交给 `live`，第一个参数为 0 表示标准输出，为 1 表示
/// 标准错误。
pub fn capture_background(
    command: &mut Command,
    feed: Feed,
    cancel: &Cancel,
    kept: Kept,
    live: impl Fn(usize, &[u8]) + Send + Sync + 'static,
) -> BackgroundOutput {
    use std::sync::{Mutex, PoisonError};

    // 失败说明所附的两路输出末尾的字节数。
    const FAILURE_TAIL: usize = 4096;
    let last = Arc::new(Mutex::new(Tail::new(FAILURE_TAIL)));
    let end = Arc::new(Mutex::new(Tail::new(match kept {
        Kept::Tail(limit) => limit,
        Kept::Whole | Kept::Nothing => 0,
    })));
    let live = Arc::new(live);
    let watch = [0, 1].map(|pipe| {
        let (last, end, live) = (Arc::clone(&last), Arc::clone(&end), Arc::clone(&live));
        let watch: Watch = Arc::new(move |data: &[u8]| {
            (last.lock().unwrap_or_else(PoisonError::into_inner)).push(data);
            if pipe == 0 && matches!(kept, Kept::Tail(_)) {
                (end.lock().unwrap_or_else(PoisonError::into_inner)).push(data);
            }
            live(pipe, data);
        });
        Some(watch)
    });
    command.stderr(Stdio::piped());
    let limits = [(kept == Kept::Whole).then_some(PLUGIN_TEXT_LIMIT), None];
    let timeout = Duration::from_secs(3600);
    let (status, [mut stdout, _]) = run_local(command, feed, timeout, cancel, watch, limits);
    let exit = match &status {
        Ok(status) => match status.code() {
            Some(code) => BackgroundExit::Code(code),
            #[cfg(unix)]
            None if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(status) => {
                BackgroundExit::Signal(signal)
            }
            None => BackgroundExit::Failed(status.to_string()),
        },
        Err(RunError::Cancelled) => BackgroundExit::Cancelled,
        Err(RunError::TooLarge) => {
            BackgroundExit::Failed(t!("settings-plugin-command-output-too-large").to_owned())
        }
        // 工作目录不存在时系统报告的也是找不到文件，那时保留系统的说明。
        Err(RunError::Spawn(error))
            if error.kind() == io::ErrorKind::NotFound
                && command.get_current_dir().is_none_or(Path::is_dir) =>
        {
            let program = command.get_program().to_string_lossy();
            BackgroundExit::Failed(t!("terminal-start-not-found", program = program))
        }
        Err(error) => BackgroundExit::Failed(error.to_string()),
    };
    let failure = match status {
        Ok(status) if status.success() => None,
        failure => {
            let reason = match (failure, &exit) {
                (Ok(status), _) => status.to_string(),
                (Err(_), BackgroundExit::Failed(reason)) => reason.clone(),
                (Err(error), _) => error.to_string(),
            };
            let mut last = last.lock().unwrap_or_else(PoisonError::into_inner);
            let text = String::from_utf8_lossy(last.bytes.make_contiguous());
            let text = text.trim();
            Some(if text.is_empty() {
                reason
            } else {
                format!("{reason}\n{text}")
            })
        }
    };
    let mut end = end.lock().unwrap_or_else(PoisonError::into_inner);
    if let Kept::Tail(_) = kept {
        stdout = std::mem::take(&mut end.bytes).into();
        // 删去的位置落在字符中间时，开头是这个字符余下的字节，一并删去。
        let lead = stdout.iter().take_while(|&&byte| byte & 0xC0 == 0x80);
        let lead = if end.cut { lead.count().min(3) } else { 0 };
        stdout.drain(..lead);
    }
    BackgroundOutput {
        stdout: String::from_utf8(stdout)
            .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()),
        cut: end.cut,
        failure,
        exit,
    }
}

/// 列出选项候选值的命令的标准输出上限（256 KiB）。
pub const LISTING_LIMIT: usize = 256 << 10;

/// 运行列出选项候选值的命令，写入标准输入 `feed`，最多等待 `timeout`，返回收到的标准输出。
/// 超时、取消或输出超过 [`LISTING_LIMIT`] 时终止进程组，输出超过上限时只保留其中完整的各行。
pub fn capture_listing(
    command: &mut Command,
    feed: Feed,
    timeout: Duration,
    cancel: &Cancel,
) -> Vec<u8> {
    if cancel.is_cancelled() {
        return Vec::new();
    }
    command.stderr(Stdio::null());
    let limits = [Some(LISTING_LIMIT), Some(MAX_OUTPUT)];
    let (status, [mut stdout, _]) = run_local(command, feed, timeout, cancel, [None, None], limits);
    match status {
        Err(RunError::Cancelled) => Vec::new(),
        Err(RunError::TooLarge) => {
            let end = stdout
                .iter()
                .rposition(|&byte| byte == b'\n')
                .map_or(0, |at| at + 1);
            stdout.truncate(end);
            stdout
        }
        _ => stdout,
    }
}
