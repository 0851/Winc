//! 文件授权与已打开文档的异步范围核对。

use std::path::{Component, Path};
use std::sync::OnceLock;

use winc_backend::remote::Session;
use winc_editor::Document;

use super::*;

/// 不限制目录时返回空根目录，未获授权时返回错误。
///
/// # Errors
///
/// 没有文件权限或工作区不可用时拒绝访问。
pub(super) fn root<'a>(
    grants: &[Permission],
    folder: Option<&'a Path>,
) -> Result<Option<&'a Path>, (i32, String)> {
    if grants.contains(&Permission::AllFiles) {
        return Ok(None);
    }
    if grants.contains(&Permission::WorkspaceFiles) && folder.is_some() {
        return Ok(folder);
    }
    Err(host::denied())
}

/// 在解析前排除其他目录和上级路径。
pub(super) fn inside(path: &Path, dir: &Path) -> bool {
    path.starts_with(dir) && !path.components().any(|part| part == Component::ParentDir)
}

/// 仅复用与文档内容来源一致的核对结果。
#[derive(Debug)]
pub(super) struct Identity {
    path: PathBuf,
    inode: Option<(u64, u64)>,
}

impl Identity {
    pub(super) fn from_file((path, metadata): (PathBuf, fs::Metadata)) -> Self {
        Self {
            path,
            inode: metadata.unix.map(|u| (u.dev, u.ino)),
        }
    }

    pub(super) fn matches(&self, doc: &Document) -> bool {
        doc.file_source() == Some((&self.path, self.inode))
    }
}

/// 仅在核对期间持有位置与进程所属的连接。
#[derive(Debug)]
pub(super) struct Check {
    document: DocumentId,
    stamp: (Option<fs::Stamp>, u64),
    path: PathBuf,
    folder: PathBuf,
    session: Option<Session>,
    result: Arc<OnceLock<Option<Arc<Identity>>>>,
}

impl Check {
    pub(super) fn identity(&self) -> Option<Arc<Identity>> {
        self.result.get()?.clone()
    }

    /// 未命名文档无磁盘位置。工作区内的文件由所在主机核对，等待期间返回空。
    pub(super) fn permitted(
        slot: &mut Option<Box<Self>>,
        grants: &[Permission],
        folder: Option<&Path>,
        doc: &Document,
        receipt: Option<&workspace::Receipt>,
    ) -> Option<bool> {
        if slot
            .as_ref()
            .is_some_and(|check| check.document != doc.id || doc.path.is_none())
        {
            return Some(false);
        }
        let Some(path) = doc.path.as_deref() else {
            return Some(true);
        };
        let dir = match root(grants, folder) {
            Ok(None) => return Some(true),
            Ok(Some(dir)) if inside(path, dir) => dir,
            _ => return Some(false),
        };
        if let Some(check) = slot {
            if check.stamp != doc.disk_stamp()
                || check.path != path
                || check.folder != dir
                || check
                    .session
                    .as_ref()
                    .is_some_and(|session| !session.current())
            {
                return Some(false);
            }
            return Some(
                check
                    .result
                    .get()?
                    .as_ref()
                    .is_some_and(|file| file.matches(doc)),
            );
        }
        let Ok(session) = receipt.map_or_else(|| host::session(path), |r| r.session(path)) else {
            return Some(false);
        };
        let result = Arc::new(OnceLock::new());
        let done = Arc::downgrade(&result);
        *slot = Some(Box::new(Self {
            document: doc.id,
            stamp: doc.disk_stamp(),
            path: path.to_owned(),
            folder: dir.to_owned(),
            session: session.clone(),
            result,
        }));
        let (path, folder) = (path.to_owned(), dir.to_owned());
        let deadline = Instant::now() + host::FILE_TIMEOUT;
        winc_editor::background::spawn_blocking(move || {
            let access = fs::FileAccess {
                root: Some(&folder),
                limit: usize::MAX,
                session: session.as_ref(),
                deadline,
                cancelled: &|| done.strong_count() == 0,
            };
            let allowed = access
                .inspect(&path)
                .ok()
                .map(Identity::from_file)
                .map(Arc::new);
            if let Some(done) = done.upgrade() {
                let _ = done.set(allowed);
            }
        });
        None
    }
}

impl App {
    /// 按进程当前的批准记录确定读写范围。
    ///
    /// # Errors
    ///
    /// 没有插件声明或文件权限时拒绝访问。
    pub(super) fn code_file_root(&self, plugin: &str) -> Result<Option<PathBuf>, (i32, String)> {
        let code = self
            .contributions()
            .and_then(|all| all.code.get(plugin))
            .ok_or_else(host::denied)?;
        root(&code.grants, self.editor.root()).map(|root| root.map(Path::to_owned))
    }

    /// 按发起顺序打开经过核对的快照，至多保留两份。
    pub(super) fn code_open_scoped(
        &mut self,
        plugin: &str,
        root: PathBuf,
        path: PathBuf,
        position: (Option<usize>, Option<usize>),
        text: bool,
        session: Option<Session>,
    ) {
        let Some(process) = self
            .plugins
            .as_mut()
            .and_then(|p| p.code.running.get_mut(plugin))
        else {
            return;
        };
        if process.opening.len() >= MAX_OPEN {
            return self.code_log(plugin, &t!("plugin-log-code-busy", count = MAX_OPEN));
        }
        let (sender, result) = std::sync::mpsc::sync_channel(1);
        let done = Arc::downgrade(&process.owner);
        process.opening.push_back(Opening {
            root: root.clone(),
            session: session.clone(),
            position,
            text,
            result,
        });
        let proxy = self.link.proxy.clone();
        let name = plugin.to_owned();
        let deadline = Instant::now() + host::FILE_TIMEOUT;
        winc_editor::background::spawn_blocking(move || {
            let access = fs::FileAccess {
                root: Some(&root),
                limit: winc_editor::shell::PLUGIN_TEXT_LIMIT,
                session: session.as_ref(),
                deadline,
                cancelled: &|| done.strong_count() == 0,
            };
            let result = (|| {
                let file = access.resolve_file(&path)?;
                let mut version = None;
                let bytes = access.transfer_checked(&file, None, &mut version)?;
                let version = version.ok_or(std::io::ErrorKind::InvalidData)?;
                let opened = winc_editor::Opened::from_snapshot(&file, &bytes, version, &access);
                if Instant::now() >= deadline {
                    return Err(std::io::ErrorKind::TimedOut.into());
                }
                Ok((file, opened))
            })();
            if sender.send(result).is_err() {
                return;
            }
            if let Some(proxy) = proxy {
                let _ = proxy.send_event(UserEvent::CodePlugin(name));
            }
        });
    }

    /// 已切换工作区或连接的请求不能打开标签。
    pub(super) fn code_take_openings(&mut self, plugin: &str) {
        for _ in 0..MAX_OPEN {
            let Some(process) = self
                .plugins
                .as_mut()
                .and_then(|p| p.code.running.get_mut(plugin))
            else {
                return;
            };
            if process.phase != Phase::Running {
                return;
            }
            let Some(open) = process.opening.pop_front() else {
                return;
            };
            let result = match open.result.try_recv() {
                Ok(result) => result,
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    process.opening.push_front(open);
                    return;
                }
                Err(_) => continue,
            };
            if self.editor.root() != Some(&open.root)
                || open.session.as_ref().is_some_and(|s| !s.current())
            {
                continue;
            }
            let (path, opened) = match result {
                Ok(pair) => pair,
                Err(error) => {
                    self.code_log(
                        plugin,
                        &t!(
                            "plugin-log-code-open-unreachable",
                            reason = error.to_string()
                        ),
                    );
                    continue;
                }
            };
            if !open.text
                && self.open_in_file_page(
                    &path,
                    false,
                    super::super::file_pages::OpenOrigin::Checked,
                )
            {
                self.request_redraw();
                continue;
            }
            self.open_checked_text(&path, opened);
            if let (Some(line), column) = open.position {
                self.when_loaded(move |app| app.jump_to(line - 1, column.unwrap_or(1) - 1, 0));
            }
        }
    }
}

const MAX_OPEN: usize = 2;

/// 进程结束时连同未完成的读取一并释放。
pub(super) struct Opening {
    root: PathBuf,
    session: Option<Session>,
    position: (Option<usize>, Option<usize>),
    text: bool,
    result: std::sync::mpsc::Receiver<std::io::Result<(PathBuf, winc_editor::Opened)>>,
}
