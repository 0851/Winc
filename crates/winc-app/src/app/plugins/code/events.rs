//! 发给每个运行中的进程的通知：`winc/documentSaved` 与 `winc/activeEditorChanged`。
//!
//! 插件不必在清单中声明。窗口中没有代码插件进程时两者都立即返回。

use std::path::{Path, PathBuf};

use winc_editor::DocumentId;

use super::editor::{describe, text_document};
use super::place::file_fields;
use super::*;

/// 最近告知进程的当前文本文档：标识、路径与语言，没有当前文本文档时为 `None`。
pub(super) type Active = Option<(DocumentId, Option<PathBuf>, &'static str)>;

/// 告知过的当前文档 `sent` 是否就是 `now`。从未告知过时为假。
fn same(sent: Option<&Active>, now: Option<(DocumentId, Option<&Path>, &'static str)>) -> bool {
    match (sent, now) {
        (Some(None), None) => true,
        (Some(Some((id, path, language))), Some((now_id, now_path, now_language))) => {
            *id == now_id && path.as_deref() == now_path && *language == now_language
        }
        _ => false,
    }
}

/// 进程是否在启动中或运行中，发给它的消息会送达。
fn live(process: &Process) -> bool {
    matches!(process.phase, Phase::Starting | Phase::Running)
}

impl App {
    /// 文档 `id` 保存成功后发出 `winc/documentSaved`。没有进程时立即返回。
    pub(in crate::app) fn code_document_saved(&mut self, id: DocumentId) {
        let Some(plugins) = self.plugins.as_mut() else {
            return;
        };
        if !plugins.code.running.values().any(live) {
            return;
        }
        let Some(doc) = self.editor.document(id) else {
            return;
        };
        let (path, remote) = file_fields(doc.path.as_deref());
        let params = Json::object([
            ("document", Json::Number(id.0 as f64)),
            ("path", path),
            ("remote", remote),
            (
                "language",
                Json::String(doc.highlighter.language().id.to_owned()),
            ),
        ]);
        let body = messages::notification("winc/documentSaved", params);
        let now = Instant::now();
        for process in plugins.code.running.values_mut().filter(|p| live(p)) {
            process.send(body.clone(), now);
        }
    }

    /// 当前文本文档换了（或换了路径、语言）时向尚未得知的进程发出 `winc/activeEditorChanged`，
    /// 内容与 `winc/getEditor` 不带全文时的字段相同，没有当前文本文档时为 `{"document": null}`。
    /// 新启动的进程随即收到一次。没有进程时立即返回。
    pub(super) fn code_active_tick(&mut self, now: Instant) {
        let Some(plugins) = self.plugins.as_mut() else {
            return;
        };
        if plugins.code.running.is_empty() {
            return;
        }
        let doc = self.editor.active().filter(|doc| text_document(doc));
        let key = doc.map(|doc| (doc.id, doc.path.as_deref(), doc.highlighter.language().id));
        let mut body = None;
        for process in plugins.code.running.values_mut().filter(|p| live(p)) {
            if same(process.active.as_ref(), key) {
                continue;
            }
            process.active =
                Some(key.map(|(id, path, language)| (id, path.map(Path::to_path_buf), language)));
            let body = body.get_or_insert_with(|| {
                let params = match doc {
                    Some(doc) => Json::Object(describe(doc)),
                    None => Json::object([("document", Json::Null)]),
                };
                messages::notification("winc/activeEditorChanged", params)
            });
            process.send(body.clone(), now);
        }
    }
}
