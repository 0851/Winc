//! 在文件所在的主机上核对访问范围和文件大小。

use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::Instant;

use super::{Metadata, SaveError, SaveOptions, save};
use crate::remote::Session;

/// 一次文件请求的限制。远端请求须持有受理时的连接。
pub struct FileAccess<'a> {
    /// 允许的根目录，为空时不限制目录。
    pub root: Option<&'a Path>,
    /// 文件字节数上限。
    pub limit: usize,
    /// 远端连接，本机文件不需要。
    pub session: Option<&'a Session>,
    /// 传输截止时间。
    pub deadline: Instant,
    /// 请求是否已取消。
    pub cancelled: &'a dyn Fn() -> bool,
}

impl FileAccess<'_> {
    /// 读取普通文件，或将给定的内容原子保存并返回空数组。
    ///
    /// # Errors
    ///
    /// 目标越界、文件过大、读写失败、超时或取消时返回错误。
    pub fn transfer(&self, path: &Path, data: Option<&[u8]>) -> io::Result<Vec<u8>> {
        self.transfer_inner(path, data, None)
    }

    /// 读取时记录文件版本，写入时核对并更新版本。没有版本时只能新建文件。
    ///
    /// # Errors
    ///
    /// 版本冲突返回文件已存在错误，其他错误与普通传输相同。
    pub fn transfer_checked(
        &self,
        path: &Path,
        data: Option<&[u8]>,
        version: &mut Option<Metadata>,
    ) -> io::Result<Vec<u8>> {
        self.transfer_inner(path, data, Some(version))
    }

    fn transfer_inner(
        &self,
        path: &Path,
        data: Option<&[u8]>,
        version: Option<&mut Option<Metadata>>,
    ) -> io::Result<Vec<u8>> {
        self.check()?;
        if data.is_some_and(|bytes| bytes.len() > self.limit) {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        if crate::is_remote(path) {
            let session = self.session.ok_or(io::ErrorKind::NotConnected)?;
            return session.file(path, self, data, version);
        }
        if self.root.is_some_and(crate::is_remote) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let target = resolve(path, data.is_some())?;
        crate::ensure_local(&target)?;
        let root = self.root.map(canonical).transpose()?;
        if root.is_some_and(|dir| !target.starts_with(dir)) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let expected = version.as_deref().copied().filter(|_| data.is_some());
        let check = || {
            self.check()?;
            if resolve(path, data.is_some())? != target {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            let current = match std::fs::symlink_metadata(&target) {
                Ok(metadata) => {
                    self.validate(&metadata)?;
                    Some(Metadata::from(&metadata))
                }
                Err(error) if data.is_some() && error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => return Err(error),
            };
            if expected.is_some_and(|old| old != current) {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            Ok(())
        };
        check()?;
        if let Some(bytes) = data {
            let written = save::save_local(
                &target,
                &SaveOptions::default(),
                |out| out.write_all(bytes),
                &check,
            )
            .map_err(|error| match error {
                SaveError::Io(error) => error,
                other => io::Error::other(other),
            })?;
            if let Some(version) = version {
                *version = Some(written);
            }
            return Ok(Vec::new());
        }
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
        }
        let file = options.open(&target)?;
        let metadata = file.metadata()?;
        self.validate(&metadata)?;
        let mut input = file.take((self.limit as u64).saturating_add(1));
        let mut bytes = Vec::new();
        let mut buffer = vec![0; 64 << 10];
        loop {
            self.check()?;
            let len = input.read(&mut buffer)?;
            if len == 0 {
                if let Some(version) = version {
                    let before = Metadata::from(&metadata);
                    if Metadata::from(&input.get_ref().metadata()?) != before {
                        return Err(io::ErrorKind::AlreadyExists.into());
                    }
                    *version = Some(before);
                }
                return Ok(bytes);
            }
            if len > self.limit - bytes.len() {
                return Err(io::ErrorKind::FileTooLarge.into());
            }
            bytes.extend_from_slice(&buffer[..len]);
        }
    }

    fn validate(&self, metadata: &std::fs::Metadata) -> io::Result<()> {
        if !metadata.is_file() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        if metadata.len() > self.limit as u64 {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        Ok(())
    }

    fn check(&self) -> io::Result<()> {
        if (self.cancelled)() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if Instant::now() >= self.deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(())
    }
}

#[allow(
    clippy::disallowed_methods,
    reason = "根目录与目标统一使用系统返回的绝对路径"
)]
fn canonical(path: &Path) -> io::Result<PathBuf> {
    std::fs::canonicalize(path)
}

/// 仅允许在已有目录中新建文件，悬空链接不能作为新文件。
fn resolve(path: &Path, create: bool) -> io::Result<PathBuf> {
    match canonical(path) {
        Err(error) if create && error.kind() == io::ErrorKind::NotFound => {
            let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
            let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
            Ok(canonical(parent)?.join(name))
        }
        result => result,
    }
}
