//! 一直开着的外部程序：标准输出按需一段一段地读（`git log` 的提交列表）。
//!
//! 没有读者时，程序写满管道缓冲区（64 KB 左右）就阻塞在写操作上，不继续计算；需要下一段时
//! 继续读取，不必像 `--skip` 那样从头重新执行；释放（`Drop`）时连同它启动的子进程一起终止并回收。
//!
//! 工作目录在远端主机上的程序在那台主机上运行（见 `winc_backend::remote::spawn`）：输出经连接
//! 随到随读，释放时通知远端结束它。远端不等读取就持续发送，尚未读取的部分留在本机的内存中，
//! 上限同样是 [`MAX_OUTPUT`]。

use std::io::{self, BufRead, BufReader, Read};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use winc_i18n::t;

use super::{Cancel, MAX_OUTPUT, Registration, RunError, remote_exec};

/// [`Stream::read_records`] 失败的原因。
#[derive(Debug)]
pub(crate) enum StreamError {
    /// 没能运行完：启动失败、读管道出错，或者超时被终止。
    Run(RunError),
    /// 程序退出了，退出码不是 0；内容是它的标准错误。
    Exited(Vec<u8>),
}

/// 一直开着、按需读输出的程序。
pub(crate) struct Stream {
    source: Source,
    /// 标准输出读完了。
    eof: bool,
}

/// 程序在哪里运行。
enum Source {
    /// 本机的子进程。
    Local(Option<Local>),
    /// 远端主机上的命令。
    Remote(BufReader<winc_backend::remote::Running>),
}

struct Local {
    child: Child,
    stdout: BufReader<Output>,
    /// 在另一个线程上读完的标准错误（最多 [`MAX_OUTPUT`] 字节）：程序退出以后用来说明失败
    /// 的原因。
    ///
    /// 不同时读，程序写满标准错误的管道时会停住，标准输出也就读不到了。
    stderr: mpsc::Receiver<Vec<u8>>,
    /// 已登记的进程组：取消时终止程序，读取的一端随即读到文件结尾。
    registration: Registration,
}

/// 从 `reader` 读取以 `separator` 结尾的记录追加到 `out`，直到读够 `count` 条或输出结束
/// （`eof` 置为真）；读取出错时返回该错误，同样视为输出结束。
fn read_some(
    reader: &mut impl BufRead,
    separator: u8,
    count: usize,
    out: &mut Vec<u8>,
    eof: &mut bool,
) -> Option<io::Error> {
    let mut read = 0;
    while read < count && !*eof {
        match reader.read_until(separator, out) {
            Ok(0) => *eof = true,
            Ok(_) if out.last() == Some(&separator) => read += 1,
            // 最后一条没有分隔符（只剩结尾的换行）：输出到头了。
            Ok(_) => *eof = true,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => {
                *eof = true;
                return Some(e);
            }
        }
    }
    None
}

impl Stream {
    /// 启动 `command`：标准输入接空设备，标准输出、标准错误接管道；进程自成一个进程组
    /// （与 [`super::run`] 相同）。启动前去掉 `WSLENV` 中命令上没有设置的变量（见
    /// `wsl::drop_unset`）。工作目录在远端主机上时在那台主机上启动。
    ///
    /// # Errors
    ///
    /// 程序无法启动时返回 [`RunError::Spawn`]。
    pub(crate) fn spawn(command: &mut Command) -> Result<Self, RunError> {
        Self::spawn_cancellable(command, &Cancel::default())
    }

    /// 同 [`Stream::spawn`]，`cancel` 取消时终止本机的程序（可以在另一个线程上取消正在进行的
    /// 读取）。远端主机上的命令不随之终止，读取继续进行，释放时结束。
    ///
    /// # Errors
    ///
    /// 程序无法启动时返回 [`RunError::Spawn`]，已经取消时返回 [`RunError::Cancelled`]。
    pub(crate) fn spawn_cancellable(
        command: &mut Command,
        cancel: &Cancel,
    ) -> Result<Self, RunError> {
        if cancel.is_cancelled() {
            return Err(RunError::Cancelled);
        }
        if let Some(dir) = command.get_current_dir()
            && winc_backend::is_remote(dir)
        {
            let exec = remote_exec(command, Vec::new()).limit(MAX_OUTPUT);
            let running = winc_backend::remote::spawn(dir, &exec).map_err(RunError::Spawn)?;
            return Ok(Self {
                source: Source::Remote(BufReader::new(running)),
                eof: false,
            });
        }
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let (mut child, registration) = super::spawn(command, cancel)?;
        let pipe = child
            .stdout
            .take()
            .ok_or_else(|| RunError::Spawn(io::Error::other(t!("editor-process-no-stdout"))))?;
        #[cfg(unix)]
        let pipe = Output {
            pipe,
            deadline: Instant::now(),
            cancel: cancel.clone(),
        };
        let stdout = BufReader::new(pipe);
        let (sender, stderr) = mpsc::channel();
        if let Some(pipe) = child.stderr.take() {
            thread::spawn(move || {
                let mut out = Vec::new();
                let _ = pipe.take(MAX_OUTPUT as u64).read_to_end(&mut out);
                let _ = sender.send(out);
            });
        }
        Ok(Self {
            source: Source::Local(Some(Local {
                child,
                stdout,
                stderr,
                registration,
            })),
            eof: false,
        })
    }

    /// 读取接下来 `count` 条以 `separator` 结尾的记录，最多等待 `timeout`；返回字节和是否读完。
    ///
    /// 字节含分隔符。输出读完时（不满 `count` 条）顺带等程序退出，退出码非 0 时返回标准错误的原因。
    ///
    /// # Errors
    ///
    /// 超时（终止程序）返回 [`RunError::Timeout`]，读管道出错返回 [`RunError::Spawn`]，程序失败时
    /// 返回 [`StreamError::Exited`]。
    pub(crate) fn read_records(
        &mut self,
        separator: u8,
        count: usize,
        timeout: Duration,
    ) -> Result<(Vec<u8>, bool), StreamError> {
        let deadline = Instant::now() + timeout;
        let slot = match &mut self.source {
            Source::Local(slot) => slot,
            Source::Remote(running) => {
                // 远端的命令没有本机的进程可以终止：到时读取返回超时，释放时通知远端结束它。
                running.get_mut().read_until(Some(deadline));
                let mut out = Vec::new();
                let failed = read_some(running, separator, count, &mut out, &mut self.eof);
                return match failed {
                    Some(e) if e.kind() == io::ErrorKind::TimedOut => {
                        Err(StreamError::Run(RunError::Timeout))
                    }
                    Some(e) if e.kind() == io::ErrorKind::FileTooLarge => {
                        Err(StreamError::Run(RunError::TooLarge))
                    }
                    Some(e) => Err(StreamError::Run(RunError::Spawn(e))),
                    None if self.eof && running.get_ref().code() != Some(Some(0)) => {
                        Err(StreamError::Exited(running.get_ref().stderr().to_vec()))
                    }
                    None => Ok((out, self.eof)),
                };
            }
        };
        let Some(mut local) = slot.take() else {
            return Ok((Vec::new(), true));
        };
        let (stdout, out, eof) = match read_local(local.stdout, separator, count, deadline) {
            Ok(batch) => batch,
            Err(error) => {
                stop(local.child, local.registration);
                return Err(StreamError::Run(match error.kind() {
                    io::ErrorKind::TimedOut => RunError::Timeout,
                    _ => RunError::Spawn(error),
                }));
            }
        };
        self.eof = eof;
        if !eof {
            local.stdout = stdout;
            *slot = Some(local);
            return Ok((out, false));
        }
        let (status, _, diagnostic) =
            local
                .registration
                .finish::<()>(local.child, deadline, None, local.stderr);
        if !status.map_err(StreamError::Run)?.success() {
            return Err(StreamError::Exited(diagnostic));
        }
        Ok((out, true))
    }
}

fn stop(mut child: Child, registration: Registration) {
    // 即使启动程序已经退出，同组子进程仍可能在运行。先终止整组，再回收组长。
    registration.group.kill();
    drop(registration);
    let _ = child.wait();
}

impl Drop for Stream {
    fn drop(&mut self) {
        if let Source::Local(slot) = &mut self.source
            && let Some(local) = slot.take()
        {
            stop(local.child, local.registration);
        }
    }
}

#[cfg(windows)]
type Output = ChildStdout;

fn read_local(
    mut stdout: BufReader<Output>,
    separator: u8,
    count: usize,
    deadline: Instant,
) -> io::Result<(BufReader<Output>, Vec<u8>, bool)> {
    #[cfg(unix)]
    {
        stdout.get_mut().deadline = deadline;
    }
    let read = move || {
        let mut data = Vec::new();
        let mut eof = false;
        if let Some(error) = read_some(&mut stdout, separator, count, &mut data, &mut eof) {
            return Err(error);
        }
        Ok((stdout, data, eof))
    };
    #[cfg(unix)]
    return read();
    // Windows 的匿名管道不支持 poll；按批读取，只在本批完成后交还缓冲区。
    #[cfg(windows)]
    {
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            let _ = sender.send(read());
        });
        match receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(io::ErrorKind::TimedOut.into()),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(io::ErrorKind::BrokenPipe.into()),
        }
    }
}

/// 只有补充缓冲区时才等待管道，后台任务即使脱离了进程组也不能拖住本批读取。
#[cfg(unix)]
struct Output {
    pipe: ChildStdout,
    deadline: Instant,
    cancel: Cancel,
}

#[cfg(unix)]
impl Read for Output {
    #[allow(unsafe_code)]
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        use std::os::fd::AsRawFd;

        let mut fd = libc::pollfd {
            fd: self.pipe.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        loop {
            if self.cancel.is_cancelled() {
                return Ok(0);
            }
            let left = self.deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            // 正常取消会关闭管道；管道仍被其他进程持有时也要及时响应。
            let millis = left.as_millis().clamp(1, 100) as i32;
            // SAFETY: fd 指向一个有效的 pollfd，期间管道由本线程独占。
            match unsafe { libc::poll(&mut fd, 1, millis) } {
                -1 => return Err(io::Error::last_os_error()),
                0 => continue,
                _ => return self.pipe.read(buf),
            }
        }
    }
}
