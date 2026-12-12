//! 文件页面的修改版本、保存和放弃修改。各标签独立等待应答。

use std::sync::atomic::{AtomicBool, Ordering};

use super::messages::{Inbound, MAX_INTEGER, Reason, integer};
use super::*;
use crate::app::plugins::pages::{DiskVersion, Editing, MAX_CONTROLS};
use crate::app::{CloseRequest, SavePrompt};

/// 应答成功后继续执行的步骤。
#[derive(Debug)]
enum After {
    Done,
    Save(SavePrompt),
    Discard(Discard),
}

/// 只放弃选择时已确认的版本，整批共用一个截止时间。
#[derive(Debug)]
struct Discard {
    prompt: SavePrompt,
    approved: HashMap<DocumentId, u64>,
    until: Instant,
}

/// 同一窗口同时等待的页面数上限。
pub(super) const MAX_REQUESTS: usize = 8;

/// 请求随进程释放。标签、路径和版本必须仍与发出请求时一致。
#[derive(Debug)]
pub(super) struct Pending {
    /// 接收请求的插件标识。
    pub(super) plugin: String,
    id: u64,
    pub(super) tab: DocumentId,
    file: PathBuf,
    to: Option<PathBuf>,
    version: u64,
    started: Instant,
    pub(super) until: Instant,
    after: After,
    deferred: Option<CloseRequest>,
    disk: DiskVersion,
    written: Arc<AtomicBool>,
}

impl Pending {
    /// 保存目标使用独立的磁盘版本，放弃操作不授权写入。
    pub(super) fn destination(
        &self,
        plugin: &str,
        path: &Path,
        received: Instant,
    ) -> Option<(DiskVersion, Arc<AtomicBool>)> {
        (self.plugin == plugin
            && self.to.as_deref().unwrap_or(&self.file) == path
            && self.started <= received
            && Instant::now() < self.until
            && !matches!(self.after, After::Discard(_)))
        .then(|| (self.disk.clone(), self.written.clone()))
    }
}

/// 只有指定标签的文件页面可以参与保存。
///
/// # Errors
///
/// 页面、标签、修改状态或版本无效时返回参数错误。
pub(super) fn set_dirty(params: &Json) -> Result<Inbound, Reason> {
    let bad = |field| Reason::BadParams {
        method: "winc/setDirty",
        field,
    };
    let number = |field| integer(params.get(field), 0.0, MAX_INTEGER).ok_or_else(|| bad(field));
    let edits = params.get("edits").map(|list| {
        let items = list
            .as_array()
            .filter(|items| items.len() <= MAX_CONTROLS)?;
        items
            .iter()
            .map(|item| {
                item.as_str()
                    .filter(|id| messages::valid_id(id))
                    .map(str::to_owned)
            })
            .collect::<Option<_>>()
            .map(Arc::new)
    });
    Ok(Inbound::Dirty {
        edits: match edits {
            Some(ids) => Some(ids.ok_or_else(|| bad("edits"))?),
            None => None,
        },
        page: params
            .get("page")
            .and_then(Json::as_str)
            .ok_or_else(|| bad("page"))?
            .to_owned(),
        tab: number("tab")?,
        dirty: params
            .get("dirty")
            .and_then(Json::as_bool)
            .ok_or_else(|| bad("dirty"))?,
        version: params
            .get("version")
            .map(|_| number("version"))
            .transpose()?,
    })
}

impl App {
    /// 文件页面已启用保存。
    pub(in crate::app) fn editable_page(&self, id: DocumentId) -> bool {
        self.plugin_page(id)
            .is_some_and(|page| !matches!(page.editing, Editing::Inactive))
    }

    /// 本地编辑立即阻止预览替换和无提示退出，发送合并后的事件时才分配版本。
    pub(in crate::app::plugins) fn page_modified(
        &mut self,
        id: DocumentId,
    ) -> Option<&mut winc_editor::Document> {
        let doc = if self.editor.active().is_some_and(|doc| doc.id == id) {
            self.editor.active_mut()?
        } else {
            self.editor.document_mut(id)?
        };
        doc.history.mark_unsaved();
        if self.preview_tab == Some(id) {
            self.preview_tab = None;
        }
        Some(doc)
    }

    /// 只接受文件页面所属进程报告的当前版本或更新版本。
    pub(super) fn page_dirty(
        &mut self,
        plugin: &str,
        page: &str,
        id: DocumentId,
        dirty: bool,
        version: Option<u64>,
        edits: Option<Arc<std::collections::HashSet<String>>>,
    ) {
        if self.discarding_document(id) {
            return;
        }
        let Some(plugins) = self.plugins.as_mut() else {
            return;
        };
        let Some(open) = plugins
            .pages
            .get_mut(id)
            .filter(|p| p.plugin == plugin && p.page == page && p.file.is_some() && !p.detached())
        else {
            return;
        };
        let Some(doc) = self.editor.document_mut(id) else {
            return;
        };
        if version.is_some_and(|v| v < doc.revision) {
            return;
        }
        let pending = plugins.code.saving.iter().find(|p| p.tab == id);
        if edits.is_some() || matches!(open.editing, Editing::Inactive) {
            open.editing = Editing::Active(edits);
        }
        if dirty {
            doc.revision = version.unwrap_or(doc.revision + 1);
            doc.history.mark_unsaved();
            if self.preview_tab == Some(id) {
                self.preview_tab = None
            }
        } else if pending.is_none() && (version.is_some() || doc.revision == 0) {
            if let Some(v) = version {
                doc.revision = v
            }
            doc.history.mark_saved();
        }
        self.request_redraw();
    }

    /// 可编辑页面尚有未提交的组字。
    pub(in crate::app) fn page_composing(&self) -> bool {
        self.focus == Focus::PageField
            && !self.ime.field_preedit.is_empty()
            && self
                .keyboard_page()
                .is_some_and(|id| self.editable_page(id))
    }

    /// 提交正在组字的页面输入并按顺序发送本帧改动。
    pub(in crate::app) fn prepare_page_save(&mut self) {
        if self.plugins.is_none() {
            return;
        }
        if self.page_composing() {
            let text = std::mem::take(&mut self.ime.field_preedit);
            self.edit_field(|field| field.insert(&text));
        }
        self.flush_page_inputs();
    }

    /// 同一批次内等待放弃的文档不参与自动保存。
    pub(in crate::app) fn discarding_document(&self, id: DocumentId) -> bool {
        let Some(plugins) = &self.plugins else {
            return false;
        };
        plugins.code.saving.iter().any(|pending| {
            matches!(&pending.after, After::Discard(batch) if batch.approved.contains_key(&id))
        })
    }

    /// 标签是否正在等待保存或放弃应答。
    pub(in crate::app) fn page_request_pending(&self, id: DocumentId) -> bool {
        self.plugins
            .as_ref()
            .is_some_and(|p| p.code.saving.iter().any(|req| req.tab == id))
    }

    /// 页面请求是否正在进行，指定退出时只检查退出请求。
    pub(in crate::app) fn page_saving(&self, quitting: bool) -> bool {
        self.plugins.as_ref().is_some_and(|plugins| {
            plugins.code.saving.iter().any(|p| {
                !quitting
                    || p.deferred == Some(CloseRequest::Quit)
                    || match &p.after {
                        After::Save(prompt) => prompt.request == Some(CloseRequest::Quit),
                        After::Discard(batch) => batch.prompt.request == Some(CloseRequest::Quit),
                        After::Done => false,
                    }
            })
        })
    }

    /// 同一标签只等待一次。关闭整个窗口或目录时，完成后重新核对全部文档。
    pub(in crate::app) fn defer_page_close(&mut self, request: &mut CloseRequest) -> bool {
        let Some(plugins) = self.plugins.as_mut() else {
            return false;
        };
        for pending in &mut plugins.code.saving {
            match request {
                CloseRequest::Tabs(ids) => {
                    if !ids.contains(&pending.tab) || self.editor.panes.elsewhere(pending.tab) {
                        continue;
                    }
                    ids.retain(|id| *id != pending.tab);
                    pending
                        .deferred
                        .get_or_insert_with(|| CloseRequest::Tabs(vec![pending.tab]));
                    if ids.is_empty() {
                        return true;
                    }
                }
                _ => {
                    if pending.deferred != Some(CloseRequest::Quit) {
                        pending.deferred = Some(request.clone());
                    }
                    return true;
                }
            }
        }
        false
    }

    /// 保存文件页面，另存为时把目标位置一并发给插件。
    pub(in crate::app) fn save_page(
        &mut self,
        tab: DocumentId,
        to: Option<PathBuf>,
        then: Option<SavePrompt>,
    ) {
        self.prepare_page_save();
        if self
            .begin_page_request(tab, to, then.map_or(After::Done, After::Save))
            .is_some()
        {
            self.notify(NoticeKind::Error, t!("plugin-page-save-failed"));
        }
    }

    /// 放弃只需本地确认，进程可以在短暂的等待期内恢复自己的状态。
    pub(in crate::app) fn discard_pages(&mut self, prompt: SavePrompt) {
        if self.plugins.is_none() || !prompt.dirty.iter().any(|&id| self.editable_page(id)) {
            if let Some(request) = prompt.request {
                self.finish_close(request);
            }
            return;
        }
        let approved = prompt
            .dirty
            .iter()
            .filter_map(|&id| self.editor.document(id).map(|doc| (id, doc.revision)))
            .collect();
        self.continue_discard(Discard {
            prompt,
            approved,
            until: Instant::now() + Duration::from_secs(2),
        });
    }

    fn continue_discard(&mut self, mut batch: Discard) {
        while Instant::now() < batch.until
            && let Some(tab) = batch.prompt.dirty.pop()
        {
            if !self.editable_page(tab)
                || self.editor.document(tab).is_none_or(|doc| {
                    !doc.is_dirty() || batch.approved.get(&tab) != Some(&doc.revision)
                })
            {
                continue;
            }
            let Some(After::Discard(rest)) =
                self.begin_page_request(tab, None, After::Discard(batch))
            else {
                return;
            };
            batch = rest;
        }
        if let Some(request) = batch.prompt.request {
            self.close_checked(request, Some(&batch.approved));
        }
    }

    /// 无法发送时归还后续步骤。
    fn begin_page_request(
        &mut self,
        tab: DocumentId,
        to: Option<PathBuf>,
        after: After,
    ) -> Option<After> {
        let Some(plugins) = self.plugins.as_mut() else {
            return Some(after);
        };
        if plugins.code.saving.len() >= MAX_REQUESTS
            || plugins.code.saving.iter().any(|p| p.tab == tab)
        {
            return Some(after);
        }
        let Some(open) = plugins
            .pages
            .get(tab)
            .filter(|p| matches!(p.editing, Editing::Active(_)))
        else {
            return Some(after);
        };
        let Some((file, disk)) = open.file.as_ref().zip(open.disk.as_ref()) else {
            return Some(after);
        };
        let Some(doc) = self.editor.document(tab) else {
            return Some(after);
        };
        let Some(process) = plugins
            .code
            .running
            .get_mut(&open.plugin)
            .filter(|p| p.phase == Phase::Running)
        else {
            return Some(after);
        };
        let target = to.as_ref().unwrap_or(file);
        let mut direct = false;
        if !matches!(after, After::Discard(_)) {
            let Some(spec) = plugins.active.code.get(&open.plugin) else {
                return Some(after);
            };
            match scope::root(&spec.grants, self.editor.root()) {
                Ok(None) => direct = disk.try_lock().is_ok_and(|version| version.is_none()),
                Ok(Some(dir)) if scope::inside(target, dir) => {}
                _ => return Some(after),
            }
        }
        let (path, remote) = place::file_fields(Some(target));
        if path == Json::Null && remote == Json::Null {
            return Some(after);
        }
        let version = doc.revision;
        let params = Json::object([
            ("page", Json::String(open.page.clone())),
            ("tab", Json::Number(tab.0 as f64)),
            ("path", path),
            ("remote", remote),
            ("version", Json::Number(version as f64)),
        ]);
        let method = if matches!(after, After::Discard(_)) {
            "winc/revert"
        } else {
            "winc/save"
        };
        process.tokens += 1;
        let id = process.tokens;
        let body = Json::object([
            ("jsonrpc", Json::String("2.0".into())),
            ("id", Json::Number(id as f64)),
            ("method", Json::String(method.into())),
            ("params", params),
        ])
        .compact();
        let now = Instant::now();
        if !process.send(body, now) {
            return Some(after);
        }
        let until = match &after {
            After::Discard(batch) => batch.until,
            _ => now + host::FILE_TIMEOUT,
        };
        // 工作区权限下的保存必须等主机核对范围并完成写入。
        let disk = if to.as_ref().is_some_and(|path| path != file) {
            DiskVersion::default()
        } else {
            disk.clone()
        };
        if self.preview_tab == Some(tab) {
            self.preview_tab = None;
        }
        plugins.code.saving.push(Pending {
            deferred: None,
            disk,
            written: Arc::new(AtomicBool::new(direct)),
            plugin: open.plugin.clone(),
            tab,
            id,
            version,
            file: file.clone(),
            to,
            after,
            started: now,
            until,
        });
        self.request_redraw();
        None
    }

    /// 超时的保存保留修改，放弃操作按已确认的版本继续。
    pub(super) fn page_save_tick(&mut self, now: Instant) -> Option<Instant> {
        loop {
            let pending = &mut self.plugins.as_mut()?.code.saving;
            let (at, first) = pending.iter().enumerate().min_by_key(|(_, p)| p.until)?;
            if now < first.until {
                return Some(first.until);
            }
            let expired = pending.swap_remove(at);
            self.complete_page_request(expired, false, true);
        }
    }

    /// 过期的应答不能清除后来产生的改动或继续关闭。
    pub(super) fn page_reply(&mut self, plugin: &str, id: u64, success: bool, received: Instant) {
        let Some(plugins) = self.plugins.as_mut() else {
            return;
        };
        let pending = &mut plugins.code.saving;
        let Some(at) = pending
            .iter()
            .position(|p| p.plugin == plugin && p.id == id && p.started <= received)
        else {
            return;
        };
        let reply = pending.swap_remove(at);
        let expired = Instant::now() >= reply.until;
        self.complete_page_request(reply, success, expired);
    }

    fn complete_page_request(&mut self, pending: Pending, success: bool, expired: bool) {
        self.prepare_page_save();
        let tab = pending.tab;
        let current = self.plugin_page_file(tab) == Some(pending.file.as_path())
            && self
                .editor
                .document(tab)
                .is_some_and(|d| d.revision == pending.version);
        let mut retry = pending.deferred;
        if let After::Discard(batch) = pending.after {
            self.continue_discard(batch);
        } else if success && !expired && current && pending.written.load(Ordering::Acquire) {
            if let Some(doc) = self.editor.document_mut(tab) {
                doc.history.mark_saved();
                if let Some(path) = pending.to {
                    doc.title = Some(winc_editor::display_name(&path).into_owned());
                    if let Some(plugins) = &mut self.plugins
                        && let Some(page) = plugins.pages.get_mut(tab)
                    {
                        page.file = Some(path);
                        page.disk = Some(pending.disk);
                        plugins.pages.index_files();
                    }
                }
            }
            self.request_redraw();
            if let After::Save(prompt) = pending.after {
                self.save_then_close(prompt);
            }
        } else {
            self.notify(NoticeKind::Error, t!("plugin-page-save-failed"));
            if expired
                && retry.is_none()
                && let After::Save(prompt) = pending.after
            {
                retry = prompt.request;
            }
        }
        if let Some(request) = retry
            && !self.closing.quit_requested
            && !self.window.hidden
        {
            self.request_close(request);
        }
    }
}
