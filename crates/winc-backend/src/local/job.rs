//! 本机命令的 Windows 作业对象。进程号可以被复用，作业句柄始终只指向原来的一组进程。

use std::os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle};
use std::process::Child;

use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::TerminateProcess;

/// 命令及其派生的进程。系统不允许嵌套作业时保留命令本身的句柄。
#[derive(Debug)]
pub struct ProcessJob(Target);

#[derive(Debug)]
enum Target {
    Job(OwnedHandle),
    Process(OwnedHandle),
}

impl ProcessJob {
    /// 在命令启动后立即登记。正常结束时只关闭句柄，允许已脱离管道的辅助程序继续运行。
    ///
    /// # Errors
    ///
    /// 无法建立作业且无法复制进程句柄时返回系统错误。
    pub fn attach(child: &Child) -> std::io::Result<Self> {
        if let Some(job) = Self::create(child, false) {
            return Ok(job);
        }
        child
            .as_handle()
            .try_clone_to_owned()
            .map(|handle| Self(Target::Process(handle)))
    }

    /// 远端服务断开时还要随作业关闭清理全部子进程。
    pub(crate) fn for_server(child: &Child) -> Option<Self> {
        Self::create(child, true)
    }

    #[allow(unsafe_code)]
    fn create(child: &Child, kill_on_close: bool) -> Option<Self> {
        // SAFETY: 默认的安全属性，不命名。失败时返回空句柄。
        let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if raw.is_null() {
            return None;
        }
        // SAFETY: 句柄刚建立，所有权交给 job。
        let job = unsafe { OwnedHandle::from_raw_handle(raw) };
        if kill_on_close {
            // SAFETY: 全零表示没有限制。
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let size = u32::try_from(std::mem::size_of_val(&limits)).ok()?;
            // SAFETY: 指针指向大小为 size 的有效结构，调用期间不被修改。
            if unsafe {
                SetInformationJobObject(
                    raw,
                    JobObjectExtendedLimitInformation,
                    std::ptr::from_ref(&limits).cast(),
                    size,
                )
            } == 0
            {
                return None;
            }
        }
        // SAFETY: 两个句柄分别由 job 和 child 持有，调用期间有效。
        let assigned = unsafe { AssignProcessToJobObject(raw, child.as_raw_handle()) };
        (assigned != 0).then_some(Self(Target::Job(job)))
    }

    /// 请求终止命令及其子进程，不等待它们退出。没有作业时只结束命令本身。
    #[allow(unsafe_code)]
    pub fn terminate(&self) {
        // SAFETY: 句柄由 self 持有，类型与相应的系统调用匹配。
        unsafe {
            match &self.0 {
                Target::Job(job) => TerminateJobObject(job.as_raw_handle(), 1),
                Target::Process(process) => TerminateProcess(process.as_raw_handle(), 1),
            };
        }
    }
}
