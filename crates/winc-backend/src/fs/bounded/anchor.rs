//! 按已解析的目录逐级打开，读写和替换使用同一个父目录。

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Component, Path, PathBuf};

/// 在文件操作结束前保留目录句柄。
pub(super) struct Anchor {
    pub(super) path: PathBuf,
    #[cfg(unix)]
    parent: File,
    #[cfg(windows)]
    _parents: Vec<File>,
}

#[cfg(unix)]
impl Anchor {
    /// 核对当前父目录与写入临时文件时保留的目录句柄。
    ///
    /// # Errors
    ///
    /// 父目录已被替换或无法取得目录信息时拒绝发布。
    pub(super) fn check_parent(&self, target: &Path) -> io::Result<()> {
        use std::os::unix::fs::MetadataExt;
        let parent = target.parent().ok_or(io::ErrorKind::InvalidInput)?;
        let current = std::fs::symlink_metadata(parent)?;
        let pinned = self.parent.metadata()?;
        if (current.dev(), current.ino()) != (pinned.dev(), pinned.ino()) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(())
    }
}

/// 在访问文件系统前排除其他主机、盘符和父目录跳转。
///
/// # Errors
///
/// 路径不是授权目录下的绝对路径时拒绝访问。
pub(super) fn check_path(path: &Path, root: &Path) -> io::Result<()> {
    if !path.is_absolute()
        || !path.starts_with(root)
        || path.components().any(|part| part == Component::ParentDir)
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    #[cfg(windows)]
    {
        use std::path::Prefix;
        let Some(Component::Prefix(prefix)) = path.components().next() else {
            return Err(io::ErrorKind::PermissionDenied.into());
        };
        if !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_) | Prefix::UNC(..) | Prefix::VerbatimUNC(..))
            || path.components().any(|part| matches!(part, Component::Normal(name) if name.as_encoded_bytes().contains(&b':')))
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
    }
    Ok(())
}

/// 从目录句柄取得可用于相对访问的路径。
///
/// # Errors
///
/// 目录无法打开或已被替换为链接时返回错误。
#[cfg(unix)]
fn directory(file: &File) -> io::Result<PathBuf> {
    #[cfg(target_vendor = "apple")]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = file.metadata()?;
        let path = PathBuf::from(format!("/.vol/{}/{}", meta.dev(), meta.ino()));
        let found = std::fs::metadata(&path)?;
        if (found.dev(), found.ino()) != (meta.dev(), meta.ino()) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(path)
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        use std::os::fd::AsRawFd;
        Ok(PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd())))
    }
}

/// 逐级打开目录，保留目标的父目录句柄。
///
/// # Errors
///
/// 目录无法打开或已被替换为链接时返回错误。
#[cfg(unix)]
pub(super) fn pin(target: &Path) -> io::Result<Anchor> {
    use std::os::unix::fs::OpenOptionsExt;
    let name = target.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    let parent = target.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let mut options = OpenOptions::new();
    options
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let mut handle = options.open("/")?;
    for component in parent.components() {
        match component {
            Component::RootDir => continue,
            Component::Normal(part) => handle = options.open(directory(&handle)?.join(part))?,
            _ => return Err(io::ErrorKind::PermissionDenied.into()),
        }
    }
    Ok(Anchor {
        path: directory(&handle)?.join(name),
        parent: handle,
    })
}

/// 原路径下重建同名目录后，不能向已经移走的父目录发布文件。
#[cfg(all(test, unix))]
#[test]
fn replaced_directory_rejects_publication() {
    let base = std::env::temp_dir().join(format!("winc-replaced-{}", std::process::id()));
    let dir = base.join("work");
    let moved = base.join("moved");
    std::fs::create_dir_all(&dir).unwrap();
    let target = dir.join("file");
    let swapped = std::cell::Cell::new(false);
    let access = super::FileAccess {
        root: Some(&base),
        limit: 64,
        deadline: std::time::Instant::now() + std::time::Duration::from_secs(10),
        session: None,
        cancelled: &|| {
            if !swapped.get() && std::fs::read_dir(&dir).unwrap().next().is_some() {
                std::fs::rename(&dir, &moved).unwrap();
                std::fs::create_dir(&dir).unwrap();
                swapped.set(true);
            }
            false
        },
    };
    let result = access.transfer_checked(&target, Some(b"new"), &mut None);
    assert!(swapped.get());
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    assert!(!target.exists() && !moved.join("file").exists());
    std::fs::remove_dir_all(base).unwrap();
}

/// 父目录被替换为外部链接后，读取和原子替换仍指向原目录。
#[cfg(all(test, unix))]
#[test]
fn pinned_parent_survives_an_ancestor_swap() {
    let base = std::env::temp_dir().join(format!("winc-pinned-{}", std::process::id()));
    let dir = base.join("work");
    let moved = base.join("moved");
    let other = base.join("outside");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(dir.join("file"), b"old").unwrap();
    std::fs::write(other.join("file"), b"external").unwrap();
    let anchor = pin(&super::canonical(&dir.join("file")).unwrap()).unwrap();
    std::fs::rename(&dir, &moved).unwrap();
    std::os::unix::fs::symlink(&other, &dir).unwrap();
    assert_eq!(std::fs::read(&anchor.path).unwrap(), b"old");
    super::save::save_local(
        &anchor.path,
        &super::SaveOptions::default(),
        |out| out.write_all(b"new"),
        &|| Ok(()),
    )
    .unwrap();
    assert_eq!(std::fs::read(moved.join("file")).unwrap(), b"new");
    assert_eq!(std::fs::read(other.join("file")).unwrap(), b"external");
    std::fs::remove_dir_all(base).unwrap();
}

/// 逐级锁定目标的父目录。
///
/// # Errors
///
/// 无法锁定目录或遇到重解析点时拒绝访问。
#[cfg(windows)]
pub(super) fn pin(target: &Path) -> io::Result<Anchor> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_SHARE_READ,
    };

    let mut parents = Vec::new();

    let mut path = PathBuf::new();
    for component in target
        .parent()
        .ok_or(io::ErrorKind::InvalidInput)?
        .components()
    {
        path.push(component);
        if !matches!(component, Component::Normal(_)) {
            continue;
        }
        // 不共享删除和写入权限，持有期间目录不能改名或改为重解析点。
        let handle = OpenOptions::new()
            .access_mode(0)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&path)?;
        let meta = handle.metadata()?;
        if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        parents.push(handle);
    }
    match std::fs::symlink_metadata(target) {
        Ok(meta) if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 => {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    Ok(Anchor {
        path: target.to_owned(),
        _parents: parents,
    })
}
