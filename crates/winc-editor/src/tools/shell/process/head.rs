//! 只保留输出开头的运行：每路输出保留前若干字节，其余读走后丢弃，程序照常运行到结束。

use std::io::{self, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::{Cancel, Feed, RunError, Watch, remote_exec, run_local};

/// 结束远端命令之后等待它的输出结束的时长（2 秒）。连接停滞时不再等下去。
const STOP_GRACE: Duration = Duration::from_secs(2);
/// 等待远端输出时检查取消和时限的间隔（50 毫秒）。
const POLL: Duration = Duration::from_millis(50);

/// 一路输出的开头部分。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Head {
    /// 保留的字节。
    pub bytes: Vec<u8>,
    /// 之后是否还有被丢弃的输出。
    pub truncated: bool,
}

impl Head {
    /// 追加读到的 `data`，超出 `cap` 字节的部分丢弃并记下。
    fn push(&mut self, data: &[u8], cap: usize) {
        let room = cap.saturating_sub(self.bytes.len());
        self.bytes.extend_from_slice(&data[..data.len().min(room)]);
        self.truncated |= data.len() > room;
    }
}

/// [`capture_head`] 的结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HeadOutput {
    /// 退出码，被信号结束或超时被终止时为 `None`。
    pub code: Option<i32>,
    /// 是否因超时被终止。
    pub timed_out: bool,
    /// 标准输出的开头。
    pub stdout: Head,
    /// 标准错误的开头。
    pub stderr: Head,
}

/// 运行 `command`，写入标准输入 `input`，最多等待 `timeout`，标准输出和标准错误各保留开头
/// `cap` 字节。超时或取消时连同它启动的子进程一起终止。
///
/// 工作目录在远端主机上时在那台主机上运行，传过去的是程序、参数和显式设置的环境变量，程序名
/// 按那台主机的 `PATH` 查找。远端的命令和输入须放得进一帧（约 1 MiB）。
///
/// # Errors
///
/// 无法启动或连接中断时返回对应的错误，已取消时返回 [`io::ErrorKind::Interrupted`]。
pub fn capture_head(
    command: &mut Command,
    input: Vec<u8>,
    timeout: Duration,
    cancel: &Cancel,
    cap: usize,
) -> io::Result<HeadOutput> {
    if cancel.is_cancelled() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    if let Some(dir) = command.get_current_dir()
        && winc_backend::is_remote(dir)
    {
        return remote_head(command, dir, input, (timeout, cancel), cap);
    }
    let heads = [(); 2].map(|()| Arc::new(Mutex::new(Head::default())));
    let watch = heads.clone().map(|head| {
        let watch: Watch = Arc::new(move |data: &[u8]| {
            (head.lock().unwrap_or_else(PoisonError::into_inner)).push(data, cap);
        });
        Some(watch)
    });
    command.stderr(Stdio::piped());
    let (status, _) = run_local(
        command,
        Feed::Once(input),
        timeout,
        cancel,
        watch,
        [None; 2],
    );
    let take = |head: &Arc<Mutex<Head>>| {
        std::mem::take(&mut *head.lock().unwrap_or_else(PoisonError::into_inner))
    };
    let (code, timed_out) = match status {
        Ok(status) => (status.code(), false),
        Err(RunError::Timeout) => (None, true),
        Err(RunError::Cancelled) => return Err(io::ErrorKind::Interrupted.into()),
        Err(RunError::Spawn(error)) => return Err(error),
        Err(RunError::TooLarge) => (None, false),
    };
    Ok(HeadOutput {
        code,
        timed_out,
        stdout: take(&heads[0]),
        stderr: take(&heads[1]),
    })
}

/// 在目录 `dir` 所在的远端主机上运行 `command`，其余同 [`capture_head`]。
fn remote_head(
    command: &Command,
    dir: &Path,
    input: Vec<u8>,
    (timeout, cancel): (Duration, &Cancel),
    cap: usize,
) -> io::Result<HeadOutput> {
    let exec = remote_exec(command, input);
    let mut running = winc_backend::remote::spawn(dir, &exec)?;
    let stderr = Arc::new(Mutex::new(Head::default()));
    let sink = Arc::clone(&stderr);
    running.forward_stderr(move |data| {
        (sink.lock().unwrap_or_else(PoisonError::into_inner)).push(data, cap);
    });
    let stopper = running.stopper();
    let deadline = Instant::now() + timeout;
    let mut stdout = Head::default();
    let mut buffer = vec![0; 64 << 10];
    let (mut stopped, mut timed_out) = (None::<Instant>, false);
    loop {
        let now = Instant::now();
        let wait = match stopped {
            Some(until) => until,
            None => deadline.min(now + POLL),
        };
        running.read_until(Some(wait));
        match running.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => stdout.push(&buffer[..count], cap),
            Err(error) if error.kind() != io::ErrorKind::TimedOut => return Err(error),
            Err(_) if stopped.is_some() => break,
            Err(_) if cancel.is_cancelled() || now >= deadline => {
                timed_out = !cancel.is_cancelled();
                stopper.stop();
                stopped = Some(now + STOP_GRACE);
            }
            Err(_) => {}
        }
    }
    if cancel.is_cancelled() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let stderr = std::mem::take(&mut *stderr.lock().unwrap_or_else(PoisonError::into_inner));
    Ok(HeadOutput {
        code: running.code().flatten(),
        timed_out,
        stdout,
        stderr,
    })
}
