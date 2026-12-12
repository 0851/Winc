//! 文件页面的修改版本、保存和放弃修改。每个窗口按顺序等待页面应答。

use super::messages::{Inbound, MAX_INTEGER, Reason, integer};
use super::*;
use crate::app::{CloseRequest, SavePrompt};

/// 应答成功后继续执行的步骤。
#[derive(Debug)]
enum After {
    Done,
    Close(CloseRequest),
    Save(SavePrompt),
    Discard(SavePrompt),
}

/// 请求随进程释放。标签、路径和版本必须仍与发出请求时一致。
#[derive(Debug)]
pub(super) struct Pending {
    /// 接收请求的插件标识。
    pub(super) plugin: String,
    id: u64,
    tab: DocumentId,
    file: PathBuf,
    to: Option<PathBuf>,
    version: u64,
    until: Instant,
    after: After,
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
    Ok(Inbound::Dirty {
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
        self.plugin_page(id).is_some_and(|page| page.editable)
    }

    /// 每次发出合并后的本地改动时先标记未保存，避免等待应答期间关闭页面。
    pub(super) fn page_edited(&mut self, id: DocumentId) -> Option<u64> {
        if !self.editable_page(id) {
            return None;
        }
        let doc = self.editor.document_mut(id)?;
        doc.revision += 1;
        doc.history.mark_unsaved();
        if self.preview_tab == Some(id) {
            self.preview_tab = None
        }
        Some(doc.revision)
    }

    /// 只接受文件页面所属进程报告的当前版本或更新版本。
    pub(super) fn page_dirty(
        &mut self,
        plugin: &str,
        page: &str,
        id: DocumentId,
        dirty: bool,
        version: Option<u64>,
    ) {
        let Some(plugins) = self.plugins.as_mut() else {
            return;
        };
        let Some(open) = plugins
            .pages
            .get_mut(id)
            .filter(|p| p.plugin == plugin && p.page == page && p.file.is_some())
        else {
            return;
        };
        let Some(doc) = self.editor.document_mut(id) else {
            return;
        };
        if version.is_some_and(|v| v < doc.revision) {
            return;
        }
        open.editable = true;
        if dirty {
            doc.revision = version.unwrap_or(doc.revision + 1);
            doc.history.mark_unsaved();
            if self.preview_tab == Some(id) {
                self.preview_tab = None
            }
        } else if !plugins.code.saving.as_ref().is_some_and(|p| p.tab == id) {
            if let Some(v) = version {
                doc.revision = v
            }
            doc.history.mark_saved();
        }
        self.request_redraw();
    }

    /// 提交正在组字的页面输入并按顺序发送本帧改动。
    pub(in crate::app) fn prepare_page_save(&mut self) {
        if self.plugins.is_none() {
            return;
        }
        if self.focus == Focus::PageField
            && !self.ime.field_preedit.is_empty()
            && self
                .keyboard_page()
                .is_some_and(|id| self.editable_page(id))
        {
            let text = std::mem::take(&mut self.ime.field_preedit);
            self.edit_field(|field| field.insert(&text));
        }
        self.flush_page_inputs();
    }

    /// 页面请求是否正在进行，指定退出时只检查退出请求。
    pub(in crate::app) fn page_saving(&self, quitting: bool) -> bool {
        let Some(p) = self.plugins.as_ref().and_then(|p| p.code.saving.as_ref()) else {
            return false;
        };
        !quitting
            || match &p.after {
                After::Close(request) => *request == CloseRequest::Quit,
                After::Save(prompt) | After::Discard(prompt) => {
                    prompt.request == Some(CloseRequest::Quit)
                }
                After::Done => false,
            }
    }

    /// 手动保存还未完成时暂存关闭请求，成功后再判断是否需要询问。
    pub(in crate::app) fn defer_page_close(&mut self, request: &CloseRequest) -> bool {
        let Some(p) = self.plugins.as_mut().and_then(|p| p.code.saving.as_mut()) else {
            return false;
        };
        if matches!(p.after, After::Done) {
            p.after = After::Close(request.clone());
        }
        true
    }

    /// 保存文件页面，另存为时把目标位置一并发给插件。
    pub(in crate::app) fn save_page(
        &mut self,
        tab: DocumentId,
        to: Option<PathBuf>,
        then: Option<SavePrompt>,
    ) {
        self.prepare_page_save();
        if !self.begin_page_request(tab, to, then.map_or(After::Done, After::Save)) {
            self.notify(NoticeKind::Error, t!("plugin-page-save-failed"));
        }
    }

    /// 依次要求仍在运行的插件放弃修改，已停止的进程没有可恢复的页面内容。
    pub(in crate::app) fn discard_pages(&mut self, mut prompt: SavePrompt) {
        if !self
            .plugins
            .as_ref()
            .is_some_and(|p| p.pages.iter().any(|page| page.editable))
        {
            if let Some(request) = prompt.request {
                self.finish_close(request)
            }
            return;
        }
        while let Some(tab) = prompt.dirty.pop() {
            let Some(page) = self.plugin_page(tab).filter(|p| p.editable) else {
                continue;
            };
            if !self
                .plugins
                .as_ref()
                .is_some_and(|p| p.code.running.contains_key(&page.plugin))
                || !self.editor.document(tab).is_some_and(|d| d.is_dirty())
            {
                continue;
            }
            if !self.begin_page_request(tab, None, After::Discard(prompt)) {
                self.notify(NoticeKind::Error, t!("plugin-page-save-failed"));
            }
            return;
        }
        if let Some(request) = prompt.request {
            self.finish_close(request)
        }
    }

    /// 等待其他标签应答期间，已经处理过的页面也可能再次被修改。
    pub(in crate::app) fn page_changed_before_close(&self, request: &CloseRequest) -> bool {
        let Some(plugins) = &self.plugins else {
            return false;
        };
        plugins.pages.iter().any(|page| {
            page.editable
                && plugins.code.running.contains_key(&page.plugin)
                && match request {
                    CloseRequest::Tabs(ids) => {
                        ids.contains(&page.doc) && !self.editor.panes.elsewhere(page.doc)
                    }
                    _ => true,
                }
                && self
                    .editor
                    .document(page.doc)
                    .is_some_and(|doc| doc.is_dirty())
        })
    }

    fn begin_page_request(&mut self, tab: DocumentId, to: Option<PathBuf>, after: After) -> bool {
        let Some(plugins) = self.plugins.as_mut() else {
            return false;
        };
        if plugins.code.saving.is_some() {
            return false;
        }
        let Some(open) = plugins.pages.get(tab).filter(|p| p.editable) else {
            return false;
        };
        let Some(file) = open.file.as_ref() else {
            return false;
        };
        let Some(doc) = self.editor.document(tab) else {
            return false;
        };
        let Some(process) = plugins
            .code
            .running
            .get_mut(&open.plugin)
            .filter(|p| p.phase == Phase::Running)
        else {
            return false;
        };
        let (path, remote) = place::file_fields(Some(to.as_ref().unwrap_or(file)));
        if path == Json::Null && remote == Json::Null {
            return false;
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
            return false;
        }
        plugins.code.saving = Some(Pending {
            plugin: open.plugin.clone(),
            tab,
            id,
            version,
            file: file.clone(),
            to,
            after,
            until: now + host::FILE_TIMEOUT,
        });
        self.request_redraw();
        true
    }

    /// 超时后中止本次操作，保留页面的修改状态。
    pub(super) fn page_save_tick(&mut self, now: Instant) -> Option<Instant> {
        let code = &mut self.plugins.as_mut()?.code;
        let until = code.saving.as_ref()?.until;
        if now < until {
            return Some(until);
        }
        code.saving = None;
        self.notify(NoticeKind::Error, t!("plugin-page-save-failed"));
        None
    }

    /// 过期的应答不能清除后来产生的改动或继续关闭。
    pub(super) fn page_reply(&mut self, plugin: &str, id: u64, success: bool) {
        let pending = self
            .plugins
            .as_mut()
            .and_then(|p| p.code.saving.take_if(|s| s.plugin == plugin && s.id == id));
        let Some(pending) = pending else { return };
        self.prepare_page_save();
        let tab = pending.tab;
        if !success
            || Instant::now() >= pending.until
            || self.plugin_page_file(tab) != Some(pending.file.as_path())
            || !self
                .editor
                .document(tab)
                .is_some_and(|d| d.revision == pending.version)
        {
            self.notify(NoticeKind::Error, t!("plugin-page-save-failed"));
            return;
        }
        if let Some(doc) = self.editor.document_mut(tab) {
            doc.history.mark_saved();
            if let Some(path) = pending.to {
                doc.title = Some(winc_editor::display_name(&path).into_owned());
                if let Some(page) = self.plugin_page_mut(tab) {
                    page.file = Some(path)
                }
            }
        }
        self.request_redraw();
        match pending.after {
            After::Done => {}
            After::Close(request) => self.request_close(request),
            After::Save(prompt) => self.save_then_close(prompt),
            After::Discard(prompt) => self.discard_pages(prompt),
        }
    }
}
