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
    pending: Option<(DocumentId, Option<usize>, usize, bool)>,
    activation: Option<Instant>,
    ready: VecDeque<(Arc<str>, u64)>,
    pub(super) retired: VecDeque<(
        String,
        u64,
        std::collections::hash_map::IntoKeys<DocumentId, Followed>,
    )>,
}

/// 每个进程独立维护实时事件和初次登记的进度。
#[derive(Default)]
pub(super) struct Deliveries {
    queue: VecDeque<Pending>,
    /// 登记进度领先于投递时仅保留下标范围，实时事件优先。
    scan: std::ops::Range<usize>,
}

impl Deliveries {
    /// 是否已投递全部文档事件。
    pub(super) fn is_empty(&self) -> bool {
        self.queue.is_empty() && self.scan.is_empty()
    }
}

struct Pending {
    check: Option<Box<scope::Check>>,
    id: DocumentId,
    index: Option<usize>,
    saved: Option<String>,
    rejected: Option<u64>,
}

impl Subscriptions {
    /// 将保存通知排在同一文档的文本同步之后。
    pub(super) fn saved(
        &mut self,
        plugin: &str,
        process: &mut Process,
        id: DocumentId,
        index: usize,
        body: String,
    ) {
        self.queue(
            Arc::from(plugin),
            process,
            Pending {
                id,
                index: Some(index),
                saved: Some(body),
                check: None,
                rejected: None,
            },
        );
    }

    fn queue(&mut self, plugin: Arc<str>, process: &mut Process, item: Pending) {
        let deliveries = &mut process.deliveries;
        if deliveries.is_empty() {
            self.ready.push_back((plugin, process.generation));
        }
        if item.saved.is_none()
            && let Some(last) = deliveries.queue.back_mut()
            && last.id == item.id
            && last.saved.is_none()
        {
            last.index = item.index;
            return;
        }
        if deliveries.queue.len() >= Peer::<messages::Parsed>::OUTBOX_LIMITS.0 {
            process.phase = Phase::Failed;
            return;
        }
        deliveries.queue.push_back(item);
    }

    /// 崩溃等待期结束后，重新检查未发生编辑的文档。
    pub(super) fn reconsider(&mut self, now: Instant) {
        if self.active > 0 {
            let at = now + EXIT_WINDOW;
            self.activation = Some(self.activation.map_or(at, |old| old.min(at)));
        }
    }

    /// 转交已结束进程的文档索引，供后续分批释放。
    pub(super) fn retire(
        &mut self,
        plugin: &str,
        generation: u64,
        followed: HashMap<DocumentId, Followed>,
    ) {
        self.retired
            .push_back((plugin.to_owned(), generation, followed.into_keys()));
    }
}

enum Delivery {
    Checking,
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
            subscriptions.activation = None;
        } else if let Some((_, _, next, _)) = &mut subscriptions.pending {
            *next = 0;
        }
        self.editor
            .watch_plugin_documents(!subscriptions.plugins.is_empty());
    }

    /// 移除已结束订阅的记录，保留后续进程重新登记的颜色和行标记。
    fn clean_subscriptions(&mut self, now: Instant) -> Option<Instant> {
        let code = &mut self.plugins.as_mut()?.code;
        for _ in 0..CHECKS {
            let Some((plugin, generation, ids)) = code.documents.retired.front_mut() else {
                break;
            };
            let Some(id) = ids.next() else {
                code.documents.retired.pop_front();
                continue;
            };
            if let Some(at) = self.editor.plugin_document_index(id) {
                self.editor.documents[at].detach_plugin(*generation);
            }
            if !code
                .running
                .get(plugin)
                .is_some_and(|p| p.followed.contains_key(&id))
            {
                forget_colors(&mut code.colors, id, plugin);
                forget_line_marks(&mut code.line_marks, id, plugin);
            }
        }
        let mut due = (!code.documents.retired.is_empty()).then_some(now);
        if let Some(at) = code.documents.activation {
            if now >= at {
                code.documents.activation = None;
                self.editor.watch_plugin_documents(true);
            } else {
                due = Some(due.map_or(at, |old| old.min(at)));
            }
        }
        due
    }

    /// 每轮为新事件保留至少一半的检查次数，阻塞的进程每轮至多重试一次。
    pub(super) fn code_documents_tick(&mut self, now: Instant) -> Option<Instant> {
        let mut due = self.clean_subscriptions(now);
        let mut bytes = BYTES;
        let retries = self.plugins.as_ref()?.code.documents.ready.len();
        let attempts = retries.min(CHECKS / 2);
        for _ in 0..attempts {
            let code = &mut self.plugins.as_mut()?.code;
            let (plugin, generation) = code.documents.ready.pop_front()?;
            let Some(process) = code
                .running
                .get_mut(&*plugin)
                .filter(|p| p.generation == generation)
            else {
                continue;
            };
            if process.phase == Phase::Starting {
                code.documents.ready.push_back((plugin, generation));
                continue;
            }
            let mut item = if let Some(item) = process.deliveries.queue.pop_front() {
                item
            } else {
                let Some(index) = process.deliveries.scan.next() else {
                    continue;
                };
                let Some(doc) = self.editor.documents.get(index) else {
                    process.deliveries.scan = 0..0;
                    continue;
                };
                Pending {
                    id: doc.id,
                    index: Some(index),
                    saved: None,
                    check: None,
                    rejected: None,
                }
            };
            let result = self.deliver_document(&plugin, &mut item, bytes, now);
            let code = &mut self.plugins.as_mut()?.code;
            let process = code.running.get_mut(&*plugin)?;
            let queue = &mut process.deliveries.queue;
            match result {
                Delivery::Accepted(n) => bytes -= n,
                Delivery::Full | Delivery::Checking | Delivery::Defer => queue.push_front(item),
            }
            if !process.deliveries.is_empty() {
                code.documents.ready.push_back((plugin, generation));
                let at = if matches!(result, Delivery::Checking | Delivery::Full) {
                    now + RETRY
                } else {
                    now
                };
                due = Some(due.map_or(at, |old| old.min(at)));
            }
        }
        if retries > attempts {
            let at = now + RETRY;
            due = Some(due.map_or(at, |old| old.min(at)));
        }
        self.send_documents(now, CHECKS - attempts, bytes, due)
    }

    fn send_documents(
        &mut self,
        now: Instant,
        checks: usize,
        mut bytes: usize,
        mut due: Option<Instant>,
    ) -> Option<Instant> {
        for _ in 0..checks {
            let list = &mut self.plugins.as_mut()?.code.documents;
            if list.plugins.is_empty() {
                return due;
            }
            let Some((id, index, next, scan)) = list.pending.take().or_else(|| {
                let scan = self.editor.plugin_scan_position().is_some();
                self.editor
                    .next_plugin_document()
                    .map(|(id, index)| (id, index, 0, scan))
            }) else {
                if list.plugins.len() > list.active && list.ready.is_empty() {
                    list.plugins.truncate(list.active);
                    if list.active == 0 {
                        self.editor.watch_plugin_documents(false);
                    }
                }
                return due;
            };
            let index = index.and_then(|at| {
                if self.editor.documents.get(at).is_some_and(|d| d.id == id) {
                    Some(at)
                } else {
                    self.editor.plugin_document_index(id)
                }
            });
            let plugin = Arc::clone(list.plugins.get(next)?);
            if next + 1 < list.plugins.len() {
                list.pending = Some((id, index, next + 1, scan));
            }
            let mut item = Pending {
                id,
                index,
                saved: None,
                check: None,
                rejected: None,
            };
            let plugins = self.plugins.as_ref()?;
            let process = plugins.code.running.get(&*plugin);
            if process.is_none_or(|p| matches!(p.phase, Phase::Exiting(_)))
                && index
                    .and_then(|at| self.editor.documents.get(at))
                    .is_some_and(|d| {
                        d.id == id
                            && eligible(d)
                            && plugins
                                .active
                                .code
                                .get(&*plugin)
                                .is_some_and(|c| c.follows(d.highlighter.language().id))
                    })
            {
                if let Some(at) = plugins
                    .code
                    .crashes
                    .iter()
                    .rev()
                    .find(|(name, _)| name == &*plugin)
                    .map(|(_, at)| *at + EXIT_WINDOW)
                    .filter(|at| *at > now)
                {
                    let next = &mut self.plugins.as_mut()?.code.documents.activation;
                    *next = Some(next.map_or(at, |old| old.min(at)));
                    due = Some(due.map_or(at, |old| old.min(at)));
                } else {
                    let _ = self.code_activate(&plugin, false);
                }
            }
            let code = &mut self.plugins.as_mut()?.code;
            let Some(process) = code
                .running
                .get_mut(&*plugin)
                .filter(|p| p.phase == Phase::Running)
            else {
                continue;
            };
            if !process.deliveries.is_empty() {
                if scan && let Some(index) = index {
                    let range = &mut process.deliveries.scan;
                    if range.start >= range.end {
                        *range = index..index + 1;
                    } else {
                        range.start = range.start.min(index);
                        range.end = range.end.max(index + 1);
                    }
                    continue;
                }
                if !process.followed.contains_key(&id)
                    && !index
                        .and_then(|at| self.editor.documents.get(at))
                        .is_some_and(eligible)
                {
                    continue;
                }
                if process.deliveries.queue.len() >= Peer::<messages::Parsed>::OUTBOX_LIMITS.0 {
                    code.documents.pending = Some((id, index, next, scan));
                    return Some(now + RETRY);
                }
                code.documents.queue(plugin, process, item);
                continue;
            }
            let result = self.deliver_document(&plugin, &mut item, bytes, now);
            if let Delivery::Accepted(n) = result {
                bytes -= n;
                continue;
            }
            let code = &mut self.plugins.as_mut()?.code;
            if matches!(result, Delivery::Defer) {
                code.documents.pending = Some((id, index, next, scan));
                return Some(now);
            }
            let process = code.running.get_mut(&*plugin)?;
            let at = now + RETRY;
            due = Some(due.map_or(at, |old| old.min(at)));
            code.documents.queue(plugin, process, item);
        }
        Some(now)
    }

    fn deliver_document(
        &mut self,
        plugin: &str,
        item: &mut Pending,
        budget: usize,
        now: Instant,
    ) -> Delivery {
        let Some(plugins) = self.plugins.as_mut() else {
            return Delivery::Accepted(0);
        };
        let index = item.index.and_then(|at| {
            self.editor
                .documents
                .get(at)
                .filter(|doc| doc.id == item.id)
                .map(|_| at)
                .or_else(|| self.editor.plugin_document_index(item.id))
        });
        let folder = self.editor.root();
        let doc = index.and_then(|at| self.editor.documents.get(at));
        let mut wanted = doc.is_some_and(|doc| {
            eligible(doc)
                && plugins
                    .active
                    .code
                    .get(plugin)
                    .is_some_and(|c| c.follows(doc.highlighter.language().id))
        });
        if wanted
            && let Some(doc) = doc
            && let Some(path) = &doc.path
        {
            let grants = plugins
                .active
                .code
                .get(plugin)
                .map_or(&[][..], |code| &code.grants);
            let followed = plugins
                .code
                .running
                .get(plugin)
                .and_then(|p| p.followed.get(&doc.id));
            let attached = grants.contains(&Permission::AllFiles)
                || followed.is_some_and(|f| {
                    f.path.as_ref() == Some(path)
                        && f.folder.as_deref() == folder
                        && f.stamp == doc.disk_stamp()
                        && f.source.as_ref().is_some_and(|source| source.matches(doc))
                });
            if !attached {
                let Some(allowed) =
                    scope::Check::permitted(&mut item.check, grants, folder, doc, None)
                else {
                    return Delivery::Checking;
                };
                wanted = allowed;
            }
        }
        let folder = if item.check.is_some() {
            folder.map(Path::to_owned)
        } else {
            None
        };
        let doc = index.and_then(|at| self.editor.documents.get_mut(at));
        let revision = doc.as_ref().map(|doc| doc.revision);
        let result = plugins
            .code
            .sync_document(plugin, doc, item, (wanted, folder), budget, now);
        if matches!(result, Delivery::Full) {
            item.rejected = revision;
        }
        if let Delivery::Accepted(_) = result
            && let Some(body) = &item.saved
            && let Some(process) = plugins.code.running.get_mut(plugin)
        {
            let body = body.clone();
            if !process.enqueue(body.len(), now, move || body) {
                return Delivery::Full;
            }
        }
        result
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
        (wanted, folder): (bool, Option<PathBuf>),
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
                    previous.language != d.highlighter.language().id
                        || previous.path != d.path
                        || !d.plugin_attached(link)
                }))
        {
            if !process.enqueue(128, now, move || closed(id)) {
                return Delivery::Full;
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
            doc.follow_plugin(link, &process.owner);
            forget_colors(&mut self.colors, id, plugin);
            forget_line_marks(&mut self.line_marks, id, plugin);
            process.followed.insert(
                id,
                Followed {
                    language: doc.highlighter.language().id,
                    path: doc.path.clone(),
                    folder,
                    stamp: doc.disk_stamp(),
                    source: work.check.as_deref().and_then(scope::Check::identity),
                    sent: VecDeque::from([sent]),
                },
            );
            return Delivery::Accepted(bytes);
        };
        if let Some(followed) = process.followed.get_mut(&id)
            && work.check.is_some()
        {
            followed.folder = folder;
            followed.stamp = doc.disk_stamp();
            followed.source = work.check.as_deref().and_then(scope::Check::identity);
        }
        let changes = if work.rejected.is_some_and(|rejected| rejected != revision) {
            DocumentChanges::Full(text.clone())
        } else if let Some(changes) = doc.plugin_changes(link) {
            changes
        } else if base != revision {
            DocumentChanges::Full(text.clone())
        } else {
            return Delivery::Accepted(0);
        };
        let bytes = match &changes {
            DocumentChanges::Full(text) => text.len_bytes(),
            DocumentChanges::Incremental(items) => items.iter().map(|c| c.text.len() + 128).sum(),
        };
        let (changes, bytes) = if bytes > BYTES {
            (DocumentChanges::Full(text.clone()), text.len_bytes())
        } else {
            (changes, bytes)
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
