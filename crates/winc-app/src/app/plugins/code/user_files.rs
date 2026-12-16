//! 用户亲手交给插件的文件：放到页面上的文件和文件选择对话框选中的文件。
//!
//! 这些文件不受清单中文件权限范围的限制，但进程只能读取其中确切的路径，不能写入，也不能读取
//! 同一目录下的其他文件。授权随进程结束而失效。

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};

use super::*;
use crate::app::plugins::page_input::images::{Content, Enter, Position};
use crate::app::plugins::pages::PluginPage;

/// 一次放下或一次选择最多交给插件的文件数。
pub(in crate::app::plugins) const MAX_PATHS: usize = 32;
/// 一个进程同时持有读取授权的文件数，超过时放弃最早的。
pub(super) const MAX_GRANTED: usize = 256;
/// 一次粘贴最多交给插件的图片文件数。
pub(in crate::app::plugins) const MAX_PASTED: usize = 8;

/// 同时保留的批次数量上限，每批可能含有多张图片。
const MAX_PENDING: usize = 2;

/// 进程可以读取的用户文件。
#[derive(Debug, Default)]
pub(super) struct UserFiles {
    paths: VecDeque<PathBuf>,
    pending: VecDeque<Batch>,
    serial: u64,
}

#[derive(Debug)]
struct Batch {
    serial: u64,
    doc: Option<DocumentId>,
    id: String,
    paste: bool,
    position: Option<Position>,
    enter: Option<(Enter, u64)>,
    result: Receiver<Content>,
}

impl UserFiles {
    pub(super) fn limit(&self, affects: impl Fn(DocumentId) -> bool) -> u64 {
        self.pending
            .iter()
            .rev()
            .find(|b| b.doc.is_some_and(&affects))
            .map_or(0, |b| b.serial)
    }

    pub(super) fn waiting(&self, through: u64) -> bool {
        self.pending
            .iter()
            .any(|b| b.doc.is_some() && b.serial <= through)
    }

    /// 控件消失后即使重用同一标识也不再投递。后台任务完成前仍计入并发上限。
    pub(super) fn reconcile(&mut self, page: &PluginPage) {
        for batch in &mut self.pending {
            if batch.doc == Some(page.doc) && !page.accepts_files(&batch.id, batch.paste) {
                batch.doc = None;
            }
        }
    }

    /// 授权读取 `paths`，已授权的路径不重复登记。
    pub(super) fn grant(&mut self, paths: &[PathBuf]) {
        for path in paths {
            if !self.paths.contains(path) {
                self.paths.push_back(path.clone());
            }
        }
        while self.paths.len() > MAX_GRANTED {
            self.paths.pop_front();
        }
    }

    /// `path` 是否是授权过的某个文件，只比较完整路径。
    pub(super) fn allows(&self, path: &Path) -> bool {
        self.paths.iter().any(|granted| granted == path)
    }
}

/// 一次交互中检查的候选路径上限，包括目录和不可用路径。
pub(in crate::app::plugins) const MAX_CANDIDATES: usize = MAX_PATHS * 4;

/// 在 `paths` 中保留本机的、路径为有效文字的普通文件，至多 [`MAX_PATHS`] 个。
pub(in crate::app::plugins) fn usable(paths: &[PathBuf]) -> Vec<PathBuf> {
    paths
        .iter()
        .filter(|path| {
            path.is_absolute()
                && path.to_str().is_some_and(|text| !text.contains('\0'))
                && !winc_backend::is_remote(path)
                && winc_backend::fs::is_file(path)
        })
        .take(MAX_PATHS)
        .cloned()
        .collect()
}

impl App {
    /// 每次运行只保留少量未交付的批次，退出时随文件记录一起释放。
    pub(in crate::app::plugins) fn prepare_page_files(
        &mut self,
        plugin: String,
        doc: DocumentId,
        id: String,
        paste: bool,
        work: impl FnOnce() -> Content + Send + 'static,
    ) {
        let position = self.paste_position(doc, &id);
        let Some(process) = self
            .plugins
            .as_mut()
            .and_then(|p| p.code.running.get_mut(&plugin))
            .filter(|p| p.running())
        else {
            return;
        };
        if process.files.pending.len() >= MAX_PENDING {
            self.notify(NoticeKind::Warning, t!("plugin-page-files-busy"));
            return;
        }
        let (send, receive) = mpsc::channel();
        process.files.serial += 1;
        process.files.pending.push_back(Batch {
            serial: process.files.serial,
            doc: Some(doc),
            id,
            paste,
            position,
            enter: None,
            result: receive,
        });
        let proxy = self.link.proxy.clone();
        winc_editor::background::spawn(move || {
            if send.send(work()).is_ok()
                && let Some(proxy) = proxy
            {
                let _ = proxy.send_event(UserEvent::CodePlugin(plugin));
            }
        });
    }

    /// 回车只等待按键时这个输入框已受理的最后一个批次。
    pub(in crate::app::plugins) fn defer_field_enter(
        &mut self,
        doc: DocumentId,
        action: Enter,
    ) -> bool {
        let Some(plugins) = self.plugins.as_mut() else {
            return false;
        };
        let Some(page) = plugins.pages.get_mut(doc) else {
            return false;
        };
        let Some(process) = plugins.code.running.get_mut(&page.plugin) else {
            return false;
        };
        if process.files.pending.is_empty() {
            return false;
        }
        let Some(field) = page.focused_input() else {
            return false;
        };
        let Some(batch) = process
            .files
            .pending
            .iter_mut()
            .rev()
            .find(|b| b.doc == Some(doc) && b.id == field.id)
        else {
            return false;
        };
        batch.enter = Some((action, field.revision));
        true
    }

    #[cfg(test)]
    pub(in crate::app) fn wait_page_files(&mut self, plugin: &str) {
        let until = Instant::now() + Duration::from_secs(3);
        while self
            .plugins
            .as_ref()
            .and_then(|p| p.code.running.get(plugin))
            .is_some_and(|p| !p.files.pending.is_empty())
        {
            assert!(Instant::now() < until);
            self.code_wake(plugin);
            std::thread::sleep(Duration::from_millis(1));
        }
        self.code_tick(Instant::now());
    }

    /// 后完成的任务不能越过先提交的任务。只有发起操作的进程持有接收端。
    pub(super) fn take_page_files(&mut self, plugin: &str) {
        while let Some(process) = self
            .plugins
            .as_mut()
            .and_then(|p| p.code.running.get_mut(plugin))
            .filter(|p| p.running())
        {
            let Some(next) = process.files.pending.front() else {
                break;
            };
            let result = next.result.try_recv();
            if matches!(result, Err(mpsc::TryRecvError::Empty)) {
                break;
            }
            let Some(batch) = process.files.pending.pop_front() else {
                break;
            };
            let (Some(doc), Ok(content)) = (batch.doc, result) else {
                continue;
            };
            let Batch {
                id,
                position,
                enter,
                paste,
                ..
            } = batch;
            if !self.plugin_page(doc).is_some_and(|page| {
                page.plugin == plugin && !page.detached() && page.accepts_files(&id, paste)
            }) {
                continue;
            }
            if let Some(next) = self.finish_page_files(doc, &id, content, position, enter)
                && Some(next) != position
                && let Some(process) = self
                    .plugins
                    .as_mut()
                    .and_then(|p| p.code.running.get_mut(plugin))
            {
                for later in &mut process.files.pending {
                    if later.doc != Some(doc) || later.id != id {
                        continue;
                    }
                    if later.position == position {
                        later.position = Some(next);
                    }
                    if let Some((_, revision)) = &mut later.enter
                        && position.is_some_and(|at| at.revision == *revision)
                    {
                        *revision = next.revision;
                    }
                }
            }
        }
    }

    /// 授权插件 `plugin` 读取 `paths`，返回这些路径的文字，供发给插件。进程不在运行时不授权。
    pub(in crate::app::plugins) fn code_grant_files(
        &mut self,
        plugin: &str,
        paths: &[PathBuf],
    ) -> Vec<String> {
        let Some(process) = (self.plugins.as_mut()).and_then(|p| p.code.running.get_mut(plugin))
        else {
            return Vec::new();
        };
        process.files.grant(paths);
        paths
            .iter()
            .filter_map(|path| path.to_str().map(str::to_owned))
            .collect()
    }

    /// 插件 `plugin` 是否被用户授权读取 `path`。
    pub(super) fn code_user_file(&self, plugin: &str, path: &Path) -> bool {
        (self.plugins.as_ref())
            .and_then(|p| p.code.running.get(plugin))
            .is_some_and(|process| process.files.allows(path))
    }
}
