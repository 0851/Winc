//! 依据文档事件维护订阅，快照与增量按入队顺序在写入线程编码。

use winc_editor::shell::PLUGIN_TEXT_LIMIT;
use winc_editor::{Document, DocumentId};
use winc_lsp::{Change, DocumentChanges};

use super::colors::forget_colors;
use super::editor::{describe, text_document};
use super::marks::forget_line_marks;
use super::*;

pub(super) const SENT_REVISIONS: usize = 64;
/// 每轮最多核对的订阅数及允许提交的文本字节数。
pub(super) const CHECKS: usize = 32;
pub(super) const BYTES: usize = PLUGIN_TEXT_LIMIT;
pub(super) const RETRY: Duration = Duration::from_millis(20);

/// 文档订阅列表及跨轮保留的投递进度。
#[derive(Debug, Default)]
pub(super) struct Subscriptions {
    /// 前段为当前订阅，末尾临时保留需要发送关闭通知的插件。
    plugins: Vec<Arc<str>>,
    active: usize,
    pending: Option<Pending>,
}

#[derive(Debug)]
struct Pending {
    id: DocumentId,
    index: Option<usize>,
    next: usize,
    blocked: Option<Instant>,
}

enum Delivery {
    Accepted(usize),
    Defer,
    Full,
}

impl App {
    /// 声明变化时才更新订阅列表。原有订阅仍需发送关闭通知。
    pub(in crate::app) fn code_subscriptions(&mut self) {
        let Some(plugins) = &mut self.plugins else {
            return;
        };
        let code = &mut plugins.code;
        let subscriptions = &mut code.documents;
        subscriptions.plugins.clear();
        for (id, spec) in &plugins.active.code {
            if !spec.documents.is_empty() {
                subscriptions.plugins.push(Arc::from(id.as_str()));
            }
        }
        subscriptions.active = subscriptions.plugins.len();
        for (id, process) in &code.running {
            if !process.followed.is_empty()
                && plugins
                    .active
                    .code
                    .get(id)
                    .is_some_and(|c| c.documents.is_empty())
            {
                subscriptions.plugins.push(Arc::from(id.as_str()));
            }
        }
        if subscriptions.plugins.is_empty() {
            subscriptions.pending = None;
        } else if let Some(pending) = &mut subscriptions.pending {
            pending.next = 0;
            pending.blocked = None;
        }
        self.editor
            .watch_plugin_documents(!subscriptions.plugins.is_empty());
    }

    /// 每次只核对有变化的文档，跨轮保留尚未处理的插件位置。
    pub(super) fn code_documents_tick(&mut self, now: Instant) -> Option<Instant> {
        let subscriptions = &mut self.plugins.as_mut()?.code.documents;
        if subscriptions.plugins.is_empty() {
            return None;
        }
        let mut pending = subscriptions.pending.take();
        let mut bytes = BYTES;
        for _ in 0..CHECKS {
            if pending.is_none() {
                let Some((id, index)) = self.editor.next_plugin_document() else {
                    let list = &mut self.plugins.as_mut()?.code.documents;
                    if list.plugins.len() > list.active {
                        list.plugins.truncate(list.active);
                        if list.active == 0 {
                            self.editor.watch_plugin_documents(false);
                        }
                    }
                    return None;
                };
                pending = Some(Pending {
                    id,
                    index,
                    next: 0,
                    blocked: None,
                });
            }
            let work = pending.as_mut()?;
            let followers = &self.plugins.as_ref()?.code.documents.plugins;
            let plugin = Arc::clone(followers.get(work.next)?);
            let count = followers.len();
            let doc = work
                .index
                .and_then(|i| self.editor.documents.get(i))
                .filter(|d| d.id == work.id);
            if work.index.is_some() && doc.is_none() {
                // 标签调序后编辑器会按新下标重新登记。
                pending = None;
                continue;
            }
            let plugins = self.plugins.as_ref()?;
            let wanted = doc.is_some_and(|doc| {
                eligible(doc)
                    && plugins
                        .active
                        .code
                        .get(&*plugin)
                        .is_some_and(|c| c.follows(doc.highlighter.language().id))
            });
            let process = plugins.code.running.get(&*plugin);
            if wanted
                && process.is_none_or(|p| matches!(p.phase, Phase::Exiting(_)))
                && !plugins.code.crashes.iter().any(|(id, at)| {
                    id == &*plugin && now.saturating_duration_since(*at) < EXIT_WINDOW
                })
            {
                let _ = self.code_activate(&plugin, false);
            }
            let code = &mut self.plugins.as_mut()?.code;
            let doc = work.index.and_then(|i| self.editor.documents.get_mut(i));
            match code.sync_document(&plugin, doc, work, wanted, bytes, now) {
                Delivery::Accepted(n) => bytes -= n,
                Delivery::Defer => break,
                Delivery::Full => {
                    let since = *work.blocked.get_or_insert(now);
                    if now.saturating_duration_since(since) < EXIT_GRACE {
                        code.documents.pending = pending;
                        return Some(now + RETRY);
                    }
                    self.code_transport_failed(&plugin);
                }
            }
            work.blocked = None;
            work.next += 1;
            if work.next == count {
                pending = None;
            }
        }
        self.plugins.as_mut()?.code.documents.pending = pending;
        Some(now)
    }
}

fn eligible(doc: &Document) -> bool {
    text_document(doc)
        && doc.shows_text()
        && doc
            .text()
            .rope()
            .is_some_and(|r| r.len_bytes() <= PLUGIN_TEXT_LIMIT)
}

impl CodeProcesses {
    fn sync_document(
        &mut self,
        plugin: &str,
        mut doc: Option<&mut Document>,
        work: &Pending,
        wanted: bool,
        budget: usize,
        now: Instant,
    ) -> Delivery {
        let Some(process) = self
            .running
            .get_mut(plugin)
            .filter(|p| p.phase == Phase::Running)
        else {
            return Delivery::Accepted(0);
        };
        let id = work.id;
        let link = process.generation;
        if let Some(previous) = process.followed.get(&id)
            && (!wanted
                || doc.as_ref().is_none_or(|d| {
                    previous.language != d.highlighter.language().id || !d.plugin_attached(link)
                }))
        {
            if !process.send(closed(id), now) {
                return Delivery::Accepted(0);
            }
            if let Some(doc) = &mut doc {
                doc.detach_plugin(link);
            }
            process.followed.remove(&id);
            forget_colors(&mut self.colors, id, plugin);
            forget_line_marks(&mut self.line_marks, id, plugin);
        }
        let Some(doc) = doc.filter(|_| wanted) else {
            return Delivery::Accepted(0);
        };
        let Some(text) = doc.text().rope() else {
            return Delivery::Accepted(0);
        };
        let revision = doc.revision;
        let sent = (revision, text.len_lines());
        let Some(&(base, _)) = process
            .followed
            .get(&id)
            .and_then(|followed| followed.sent.back())
        else {
            let bytes = text.len_bytes();
            if bytes > budget {
                return Delivery::Defer;
            }
            let mut fields = describe(doc);
            let snapshot = text.clone();
            if !process.enqueue(bytes + 1024, now, move || {
                fields.insert("text".into(), Json::String(snapshot.to_string()));
                messages::notification("winc/documentOpened", Json::Object(fields))
            }) {
                return Delivery::Full;
            }
            doc.attach_plugin(link);
            process.followed.insert(
                id,
                Followed {
                    language: doc.highlighter.language().id,
                    sent: VecDeque::from([sent]),
                },
            );
            return Delivery::Accepted(bytes);
        };
        let changes = if work.blocked.is_some() {
            DocumentChanges::Full(text.clone())
        } else if let Some(changes) = doc.plugin_changes(link) {
            changes
        } else {
            return Delivery::Accepted(0);
        };
        let bytes = match &changes {
            DocumentChanges::Full(text) => text.len_bytes(),
            DocumentChanges::Incremental(items) => items.iter().map(|c| c.text.len() + 128).sum(),
        };
        if bytes > budget {
            return Delivery::Defer;
        }
        let modified = doc.is_dirty();
        if !process.enqueue(bytes + 256, now, move || {
            changed(id, revision, modified, base, changes)
        }) {
            return Delivery::Full;
        }
        doc.drain_plugin_changes(link);
        record(process.followed.get_mut(&id), sent);
        Delivery::Accepted(bytes)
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

/// 文档 `id` 的 `winc/documentChanged` 通知，增量携带起始版本。
fn changed(
    id: DocumentId,
    revision: u64,
    modified: bool,
    base: u64,
    changes: DocumentChanges,
) -> String {
    let incremental = matches!(changes, DocumentChanges::Incremental(_));
    let field = match changes {
        DocumentChanges::Full(text) => ("text", Json::String(text.to_string())),
        DocumentChanges::Incremental(changes) => (
            "changes",
            Json::Array(changes.into_iter().map(change).collect()),
        ),
    };
    let mut params = Json::object([
        ("document", Json::Number(id.0 as f64)),
        ("revision", Json::Number(revision as f64)),
        ("modified", Json::Bool(modified)),
        field,
    ]);
    if incremental && let Json::Object(fields) = &mut params {
        fields.insert("baseRevision".into(), Json::Number(base as f64));
    }
    messages::notification("winc/documentChanged", params)
}

/// 一处改动：改动之前文本中的起止位置（行号和列号从 1 起，列按字符计）和新的文字。
fn change(change: Change) -> Json {
    let point = |at: winc_lsp::Position| {
        Json::object([
            ("line", Json::Number((at.line + 1) as f64)),
            ("column", Json::Number((at.character + 1) as f64)),
        ])
    };
    Json::object([
        ("start", point(change.range.start)),
        ("end", point(change.range.end)),
        ("text", Json::String(change.text)),
    ])
}
