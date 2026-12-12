//! 普通写入从首块起固定磁盘版本，等待期间新增的保存目标也参与别名核对。

use std::io;
use std::sync::atomic::AtomicU64;

use super::*;

const MAX_BYTES: usize = 256 << 10;

/// 各窗口共用有限的变更记录，早于淘汰边界的写入不能再证明目标未变。
#[derive(Default)]
struct Changes {
    paths: VecDeque<(Instant, Arc<Path>)>,
    bytes: usize,
    discarded: Option<Instant>,
}

static CHANGES: std::sync::LazyLock<Mutex<Changes>> = std::sync::LazyLock::new(Mutex::default);
static EPOCH: AtomicU64 = AtomicU64::new(0);

/// 文件页面取得写入权或文件已被替换，先前受理的普通写入不得覆盖该目标。
pub(in crate::app::plugins::code) fn changed(path: &Path) {
    let path = Arc::<Path>::from(path);
    let mut changes = CHANGES.lock().unwrap_or_else(PoisonError::into_inner);
    changes.bytes += path.as_os_str().len();
    changes.paths.push_back((Instant::now(), path));
    while changes.bytes > MAX_BYTES || changes.paths.len() > process::MAX_TABS {
        let Some((at, path)) = changes.paths.pop_front() else {
            break;
        };
        changes.bytes -= path.as_os_str().len();
        changes.discarded = Some(at);
    }
    EPOCH.fetch_add(1, Ordering::Release);
}

/// 只有首块取得版本，后续分块不得重新选择覆盖依据。
pub(super) struct Ordinary {
    received: Instant,
    original: Option<(PathBuf, fs::Metadata)>,
}

impl Ordinary {
    /// 在工作线程上记录真实路径和磁盘版本。
    ///
    /// # Errors
    ///
    /// 目标存在但无法读取文件信息时拒绝写入。
    pub(super) fn begin(
        received: Instant,
        path: &Path,
        access: &fs::FileAccess<'_>,
    ) -> io::Result<Self> {
        let original = match access.inspect(path) {
            Ok(file) => Some(file),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        Ok(Self { received, original })
    }

    /// 核对记录时不持锁访问文件系统。主机核对目录别名和文件标识。
    fn protected(&self, path: &Path, reserved: &[PathBuf]) -> io::Result<(u64, Vec<PathBuf>)> {
        let (epoch, recent) = {
            let changes = CHANGES.lock().unwrap_or_else(PoisonError::into_inner);
            if changes.discarded.is_some_and(|at| at >= self.received) {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            let paths = changes
                .paths
                .iter()
                .rev()
                .take_while(|(at, _)| *at >= self.received)
                .map(|(_, path)| path.clone())
                .collect::<Vec<_>>();
            (EPOCH.load(Ordering::Acquire), paths)
        };
        let mut protected = reserved.to_vec();
        let target = winc_backend::locate(path).map(|at| at.target);
        for other in recent {
            if winc_backend::locate(&other).map(|at| at.target) == target {
                if other.as_ref() == path || protected.len() == process::MAX_TABS {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
                protected.push(other.to_path_buf());
            }
        }
        Ok((epoch, protected))
    }

    /// 本机在发布前补查新增的别名，远端另以首块的版本约束服务端替换。
    ///
    /// # Errors
    ///
    /// 写入资格失效、磁盘版本变化或文件操作失败时返回错误。
    pub(super) fn write(
        &self,
        path: &Path,
        data: &[u8],
        reserved: &[PathBuf],
        access: &fs::FileAccess<'_>,
    ) -> io::Result<Vec<u8>> {
        let mut version = self.original.as_ref().map(|(_, metadata)| *metadata);
        let (epoch, protected) = self.protected(path, reserved)?;
        let checked = std::cell::Cell::new(epoch);
        let stale = || {
            if EPOCH.load(Ordering::Acquire) == checked.get() {
                return false;
            }
            let Ok((now, paths)) = self.protected(path, &[]) else {
                return true;
            };
            let conflict = if access.session.is_none() {
                access.check_local_write(path, &paths).is_err()
            } else {
                self.original
                    .as_ref()
                    .is_some_and(|(real, _)| paths.contains(real))
            };
            checked.set(now);
            conflict || EPOCH.load(Ordering::Acquire) != now
        };
        let guarded = fs::FileAccess {
            cancelled: &|| (access.cancelled)() || stale(),
            ..*access
        };
        let result = guarded.write_excluding(path, data, Some(&mut version), &protected);
        if result.is_ok() {
            changed(path);
        }
        result
    }
}
