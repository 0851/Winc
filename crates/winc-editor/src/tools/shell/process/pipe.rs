//! 输出管道等待数据时同时等待停止信号，脱离进程组的写端不会阻止读取线程退出。

use std::io::{self, Read};
use std::sync::Arc;
use std::time::Instant;

#[cfg(unix)]
use std::os::fd::AsRawFd as PipeHandle;
#[cfg(windows)]
use std::os::windows::io::AsHandle as PipeHandle;
#[cfg(windows)]
pub(super) use winc_backend::local::PipeStop;

#[cfg(unix)]
#[derive(Debug)]
pub(super) struct PipeStop {
    reader: io::PipeReader,
    writer: std::sync::Mutex<Option<io::PipeWriter>>,
}

#[cfg(unix)]
impl PipeStop {
    pub(super) fn new() -> io::Result<Self> {
        let (reader, writer) = io::pipe()?;
        Ok(Self {
            reader,
            writer: std::sync::Mutex::new(Some(writer)),
        })
    }

    pub(super) fn stop(&self) {
        // 关闭唯一的写端，所有正在等待和随后开始等待的读者都会看到挂断。
        self.writer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
    }

    #[allow(unsafe_code)]
    fn read(
        &self,
        reader: &mut (impl Read + PipeHandle),
        buf: &mut [u8],
        wait: Option<u32>,
    ) -> io::Result<usize> {
        let pollfd = |fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let mut fds = [pollfd(reader.as_raw_fd()), pollfd(self.reader.as_raw_fd())];
        let timeout = wait.map_or(-1, |ms| ms as i32);
        // SAFETY: 数组包含两个有效的 pollfd，调用期间两个读端一直有效。
        match unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout) } {
            -1 => Err(io::Error::last_os_error()),
            0 => Err(io::ErrorKind::TimedOut.into()),
            _ if fds[1].revents != 0 => Ok(0),
            _ => reader.read(buf),
        }
    }
}

pub(super) struct Pipe<R> {
    reader: R,
    group: Arc<super::Group>,
    pub(super) deadline: Option<Instant>,
}

impl<R> Pipe<R> {
    pub(super) fn new(reader: R, group: &Arc<super::Group>) -> Self {
        Self {
            reader,
            group: group.clone(),
            deadline: None,
        }
    }
}

impl<R: Read + PipeHandle> Read for Pipe<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let wait = match self.deadline {
            Some(deadline) => {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                Some(left.as_nanos().div_ceil(1_000_000).min(i32::MAX as u128) as u32)
            }
            None => None,
        };
        #[cfg(unix)]
        return self.group.pipes.read(&mut self.reader, buf, wait);
        #[cfg(windows)]
        return self.group.pipes.read(self.reader.as_handle(), buf, wait);
    }
}
