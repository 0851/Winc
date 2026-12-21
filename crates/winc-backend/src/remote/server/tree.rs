//! 命令连同它启动的进程：取消时一起结束，不留下继续占着输出管道的子进程。
//!
//! Unix 上命令自成一个进程组，结束时向整组发信号。Windows 上把命令放进一个作业对象，结束作业
//! 即结束其中的全部进程；作业对象关闭时其中的进程同样随之结束。

use std::process::{Child, Command};

/// 命令连同它启动的进程。
pub(super) struct Tree {
    /// 进程组（组长即命令的进程号）。
    #[cfg(unix)]
    group: i32,
    /// 命令所在的作业对象。
    #[cfg(windows)]
    job: std::os::windows::io::OwnedHandle,
}

impl Tree {
    /// 设置 `command`，使它启动后可以连同子进程一起结束；在启动之前调用。
    ///
    /// Windows 上同时不为命令新建控制台窗口：服务进程在后台运行，没有用户看得到的窗口。
    pub(super) fn prepare(command: &mut Command) {
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(command, 0);
        #[cfg(windows)]
        {
            /// `CREATE_NEW_PROCESS_GROUP`：命令不接收发给服务进程的 Ctrl+C。
            const NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            /// `CREATE_NO_WINDOW`。
            const NO_WINDOW: u32 = 0x0800_0000;
            std::os::windows::process::CommandExt::creation_flags(
                command,
                NEW_PROCESS_GROUP | NO_WINDOW,
            );
        }
    }

    /// 返回已启动的命令 `child` 所在的一组进程；无法建立时返回 `None`，取消时只能结束命令本身。
    ///
    /// Windows 上命令启动后才放进作业对象：在此之前启动的子进程不在其中。命令通常要先完成
    /// 初始化才会启动别的进程，这段时间极短。
    pub(super) fn of(child: &Child) -> Option<Self> {
        #[cfg(unix)]
        return i32::try_from(child.id()).ok().map(|group| Self { group });
        #[cfg(windows)]
        return job_for(child).map(|job| Self { job });
    }

    /// 观察组长退出；在 Unix 上保留进程号直至输出排空。
    pub(super) fn observe(child: &mut Child, block: bool) -> std::io::Result<bool> {
        #[cfg(unix)]
        {
            crate::process::exited_unreaped(child.id(), block)
        }
        #[cfg(windows)]
        {
            if block {
                child.wait().map(|_| true)
            } else {
                child.try_wait().map(|status| status.is_some())
            }
        }
    }

    /// 强制结束这一组进程。Unix 上只在组长尚未回收时调用。
    #[allow(unsafe_code, reason = "终止当前命令的进程组或作业")]
    pub(super) fn kill(&self) {
        #[cfg(unix)]
        {
            // SAFETY: 负的进程号表示进程组。`kill` 只发送信号，不访问内存，失败时返回 -1。
            unsafe { libc::kill(-self.group, libc::SIGKILL) };
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            // 作业对象由本进程持有，其中的进程结束后号码不会被别的程序沿用。
            // SAFETY: 句柄在 `self` 存续期间有效；结束作业只影响其中的进程。
            unsafe {
                windows_sys::Win32::System::JobObjects::TerminateJobObject(
                    self.job.as_raw_handle(),
                    1,
                )
            };
        }
    }
}

/// 新建一个关闭即结束其中进程的作业对象，把 `child` 放进去。
#[cfg(windows)]
#[allow(unsafe_code)]
pub(in crate::remote) fn job_for(child: &Child) -> Option<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };

    // SAFETY: 两个参数都可以为空：默认的安全属性，不命名。失败时返回空句柄。
    let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if raw.is_null() {
        return None;
    }
    // SAFETY: `raw` 是刚建立、尚未交给别处的句柄，由 `OwnedHandle` 负责关闭。
    let job = unsafe { OwnedHandle::from_raw_handle(raw) };
    // SAFETY: 全零是这个结构的合法值（没有任何限制）。
    let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    let size = u32::try_from(std::mem::size_of_val(&limits)).ok()?;
    // SAFETY: 指针指向大小为 `size` 的有效结构，调用期间不被别处修改。
    let set = unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            std::ptr::from_ref(&limits).cast(),
            size,
        )
    };
    // SAFETY: 两个句柄都有效：作业对象由 `job` 持有，进程句柄由 `child` 持有。
    let assigned = set != 0
        && unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) } != 0;
    assigned.then_some(job)
}

/// 返回 Windows 主机上现有的各个盘符（大写字母），按字母顺序。
#[cfg(windows)]
#[allow(unsafe_code)]
pub(super) fn drive_letters() -> impl Iterator<Item = char> {
    // SAFETY: 只查询，返回各盘是否存在的位图。
    let mask = unsafe { windows_sys::Win32::Storage::FileSystem::GetLogicalDrives() };
    (b'A'..=b'Z')
        .enumerate()
        .filter(move |&(bit, _)| mask & (1 << bit) != 0)
        .map(|(_, letter)| char::from(letter))
}
