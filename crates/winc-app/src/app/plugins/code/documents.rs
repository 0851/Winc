//! 代码插件跟踪的文本文档：打开、修改和关闭时通知插件进程。
//!
//! 声明了 `main.documents` 的插件在窗口中有对应语言的文本文档时启动。文档按插件记录改动，
//! [`App::code_tick`] 每次取走并发出，插件据此维护一份与编辑器一致的文本。

use std::collections::HashSet;

use winc_editor::shell::PLUGIN_TEXT_LIMIT;
use winc_editor::{Document, DocumentId};
use winc_lsp::{Change, DocumentChanges};

/// 每个跟踪的文档记下的最近发给进程的版本数。插件为更早的版本给出的颜色被忽略。
const SENT_REVISIONS: usize = 64;

use super::colors::forget_colors;
use super::editor::{describe, text_document};
use super::marks::forget_line_marks;
use super::*;

impl App {
    /// 让各代码插件跟踪的文档与窗口中打开的文档一致，并把新的改动发给插件。没有插件声明
    /// `main.documents`，也没有跟踪中的文档时直接返回。
    pub(super) fn code_documents_tick(&mut self, now: Instant) {
        let Some(plugins) = self.plugins.as_ref() else {
            return;
        };
        let declared = (plugins.active.code.iter()).filter(|(_, code)| !code.documents.is_empty());
        let following = (plugins.code.running.iter()).filter(|(_, p)| !p.followed.is_empty());
        let mut ids: Vec<String> = (declared.map(|(id, _)| id))
            .chain(following.map(|(id, _)| id))
            .cloned()
            .collect();
        if ids.is_empty() {
            return;
        }
        ids.sort_unstable();
        ids.dedup();
        for id in ids {
            self.code_follow(&id, now);
        }
    }

    /// 让插件 `plugin` 跟踪的文档与它应当跟踪的文档一致，并发出这些文档的新改动。
    ///
    /// 有应当跟踪的文档而进程没有运行时启动进程，意外退出之后等用户再次使用插件。
    fn code_follow(&mut self, plugin: &str, now: Instant) {
        let wanted = self.code_wanted_documents(plugin);
        self.code_drop_stale_links(plugin);
        let process = (self.plugins.as_ref()).and_then(|p| p.code.running.get(plugin));
        let live = process.is_some_and(|p| matches!(p.phase, Phase::Starting | Phase::Running));
        if !live {
            let start = process.is_none_or(|p| p.auto && !p.exhausted(now));
            if wanted.is_empty() || !start || self.code_activate(plugin, false).is_err() {
                return;
            }
        }
        let Some(plugins) = self.plugins.as_mut() else {
            return;
        };
        let Some(process) = plugins.code.running.get_mut(plugin) else {
            return;
        };
        process.link = process.generation;
        let link = process.link;
        let mut bodies = Vec::new();
        let editor = &self.editor;
        let gone: Vec<DocumentId> = (process.followed.iter())
            .filter(|(id, followed)| {
                let language = editor
                    .document(**id)
                    .map(|doc| doc.highlighter.language().id);
                !wanted.contains(id) || language != Some(followed.language)
            })
            .map(|(id, _)| *id)
            .collect();
        for id in gone {
            if let Some(doc) = self.editor.document_mut(id) {
                doc.detach_plugin(link);
            }
            process.followed.remove(&id);
            forget_colors(&mut plugins.code.colors, id, plugin);
            forget_line_marks(&mut plugins.code.line_marks, id, plugin);
            bodies.push(closed(id));
        }
        let new: Vec<DocumentId> = (wanted.iter())
            .filter(|id| !process.followed.contains_key(id))
            .copied()
            .collect();
        for id in new {
            let Some(doc) = self.editor.document_mut(id) else {
                continue;
            };
            let Some(text) = doc.attach_plugin(link) else {
                continue;
            };
            if text.len_bytes() > PLUGIN_TEXT_LIMIT {
                doc.detach_plugin(link);
                continue;
            }
            let mut fields = describe(doc);
            fields.insert("text".to_owned(), Json::String(text.to_string()));
            let body = messages::notification("winc/documentOpened", Json::Object(fields));
            bodies.push(body);
            let followed = Followed {
                language: doc.highlighter.language().id,
                sent: VecDeque::from([(doc.revision, text.len_lines())]),
            };
            process.followed.insert(id, followed);
        }
        let ids: Vec<DocumentId> = process.followed.keys().copied().collect();
        for id in ids {
            let Some(doc) = self.editor.document_mut(id) else {
                continue;
            };
            let lines = doc.text().rope().map_or(0, |rope| rope.len_lines());
            let sent = (doc.revision, lines);
            match doc.drain_plugin_changes(link) {
                Some(DocumentChanges::Incremental(changes)) => {
                    record(process.followed.get_mut(&id), sent);
                    let changes = changes.iter().map(change).collect();
                    bodies.push(changed(doc, ("changes", Json::Array(changes))));
                }
                Some(DocumentChanges::Full(text)) if text.len_bytes() <= PLUGIN_TEXT_LIMIT => {
                    record(process.followed.get_mut(&id), sent);
                    bodies.push(changed(doc, ("text", Json::String(text.to_string()))));
                }
                Some(DocumentChanges::Full(_)) => {
                    doc.detach_plugin(link);
                    process.followed.remove(&id);
                    forget_colors(&mut plugins.code.colors, id, plugin);
                    forget_line_marks(&mut plugins.code.line_marks, id, plugin);
                    bodies.push(closed(id));
                }
                None => {}
            }
        }
        for body in bodies {
            process.send(body, now);
        }
    }

    /// 窗口中插件 `plugin` 应当跟踪的文档：语言在 `main.documents` 之列的文本文档。插件不可用时
    /// 为空。
    fn code_wanted_documents(&self, plugin: &str) -> HashSet<DocumentId> {
        let code = (self.plugins.as_ref()).and_then(|p| p.active.code.get(plugin));
        let Some(code) = code.filter(|code| !code.documents.is_empty()) else {
            return HashSet::new();
        };
        (self.editor.documents.iter())
            .filter(|doc| text_document(doc) && code.follows(doc.highlighter.language().id))
            .map(|doc| doc.id)
            .collect()
    }

    /// 进程停止或换了一次运行之后，解除插件 `plugin` 上一次运行留下的跟踪和颜色。
    fn code_drop_stale_links(&mut self, plugin: &str) {
        let Some(plugins) = self.plugins.as_mut() else {
            return;
        };
        let Some(process) = plugins.code.running.get_mut(plugin) else {
            return;
        };
        let live = matches!(process.phase, Phase::Starting | Phase::Running);
        if process.followed.is_empty() || (live && process.link == process.generation) {
            return;
        }
        for id in std::mem::take(&mut process.followed).into_keys() {
            if let Some(doc) = self.editor.document_mut(id) {
                doc.detach_plugin(process.link);
            }
            forget_colors(&mut plugins.code.colors, id, plugin);
            forget_line_marks(&mut plugins.code.line_marks, id, plugin);
        }
        self.request_redraw();
    }
}

/// 记下发给进程的版本及其行数 `sent`，只保留最近 [`SENT_REVISIONS`] 个。
fn record(followed: Option<&mut Followed>, sent: (u64, usize)) {
    if let Some(Followed {
        sent: revisions, ..
    }) = followed
    {
        if revisions.len() == SENT_REVISIONS {
            revisions.pop_front();
        }
        revisions.push_back(sent);
    }
}

/// `winc/documentClosed` 通知。
fn closed(id: DocumentId) -> String {
    let params = Json::object([("document", Json::Number(id.0 as f64))]);
    messages::notification("winc/documentClosed", params)
}

/// 文档 `doc` 的 `winc/documentChanged` 通知，改动放在 `field` 中。
fn changed(doc: &Document, field: (&str, Json)) -> String {
    let params = Json::object([
        ("document", Json::Number(doc.id.0 as f64)),
        ("revision", Json::Number(doc.revision as f64)),
        ("modified", Json::Bool(doc.is_dirty())),
        field,
    ]);
    messages::notification("winc/documentChanged", params)
}

/// 一处改动：改动之前文本中的起止位置（行号和列号从 1 起，列按字符计）和新的文字。
fn change(change: &Change) -> Json {
    let point = |at: winc_lsp::Position| {
        Json::object([
            ("line", Json::Number((at.line + 1) as f64)),
            ("column", Json::Number((at.character + 1) as f64)),
        ])
    };
    Json::object([
        ("start", point(change.range.start)),
        ("end", point(change.range.end)),
        ("text", Json::String(change.text.clone())),
    ])
}
