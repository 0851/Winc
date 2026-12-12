//! 页面内容先统一校验，再分批写入标签，同一进程的后续消息依次等待。

use super::*;

use crate::app::plugins::pages::{MAX_NODES, PluginPage, PluginPages};

/// 同一轮读取和续传共用配额，单棵树可独占一轮。
#[derive(Default)]
pub(super) struct Work {
    /// 本轮结束时需要同步的标签。
    pub(super) changed: HashSet<DocumentId>,
    pub(super) composing: bool,
    scanned: usize,
    delivered: usize,
    validated: usize,
    replaced: usize,
    bytes: usize,
    nodes: usize,
}

impl Work {
    fn deliver(&mut self, bytes: usize, nodes: usize) -> bool {
        if self.delivered >= BATCH
            || self.nodes + nodes > MAX_NODES
            || self.bytes != 0 && self.bytes + bytes > 256 * 1024
        {
            return false;
        }
        self.delivered += 1;
        self.bytes += bytes;
        self.nodes += nodes;
        true
    }
}

/// 需要按标签顺序分批处理的页面操作。
pub(super) enum Operation {
    Render(Arc<PageTree>),
    Update(String, Option<Arc<PageNode>>, bool),
    Title(String),
    Input {
        id: String,
        value: Arc<String>,
        single: Arc<String>,
        found: bool,
    },
}

impl Operation {
    /// 单行和多行输入框分别共享处理后的取值。
    pub(super) fn input(id: String, value: String) -> Self {
        let value = Arc::new(value);
        let single = if value.contains('\n') {
            Arc::new(value.replace('\n', " "))
        } else {
            value.clone()
        };
        Self::Input {
            id,
            value,
            single,
            found: false,
        }
    }
}

type Group = (Arc<PageTree>, Vec<DocumentId>);

/// 校验阶段只记录目标和用量，全部通过后才发布。
pub(in crate::app::plugins::code) struct Broadcast {
    page: String,
    tab: Option<u64>,
    range: std::ops::RangeInclusive<u64>,
    end: u64,
    operation: Operation,
    groups: Vec<Group>,
    indices: HashMap<u64, usize>,
    counts: HashMap<u64, usize>,
    retained: usize,
    added: usize,
    ready: Option<Delivery>,
    checked: bool,
}

struct Delivery {
    tree: Arc<PageTree>,
    docs: Vec<DocumentId>,
    previous: Option<u64>,
    root: Option<Arc<str>>,
    removal: Option<(String, usize, usize, bool)>,
    fields: bool,
    discard_media: bool,
}

impl Broadcast {
    /// 已经移除的子节点不再参与换算。
    pub(in crate::app::plugins) fn remap(&self, open: &PluginPage, id: &str, value: &mut Json) {
        if open.page == self.page
            && open.doc.0 <= self.end
            && self.tab.is_none_or(|tab| tab == open.doc.0)
            && let Operation::Update(removed, None, _) = &self.operation
            && (!self.checked
                || !self.groups.is_empty()
                || self.ready.as_ref().is_some_and(|r| r.removal.is_some()))
        {
            open.remap(removed, id, value);
        }
    }

    /// 按旧版本分组，共用同一内容的标签只校验一次。
    fn validate(
        &mut self,
        plugin: &str,
        pages: &PluginPages,
        open: &PluginPage,
        work: &mut Work,
    ) -> Result<bool, ()> {
        let old = match &open.state {
            PageState::Ready(tree) => Some(tree),
            _ => None,
        };
        match &mut self.operation {
            Operation::Render(tree) => {
                let ready = self.ready.get_or_insert_with(|| Delivery {
                    tree: tree.clone(),
                    docs: Vec::new(),
                    previous: None,
                    root: None,
                    removal: None,
                    fields: true,
                    discard_media: false,
                });
                if let Some(old) = old
                    && old.hash() == tree.hash()
                    && Arc::ptr_eq(&ready.tree, tree)
                {
                    ready.tree = old.clone();
                }
                ready.docs.push(open.doc);
                self.added = tree.image_bytes();
            }
            Operation::Update(id, node, _) => {
                let Some(tree) = old.filter(|tree| tree.contains(id)) else {
                    return Ok(true);
                };
                let index = match self.indices.entry(tree.revision) {
                    std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        let cost = node.as_deref().map_or(1, PageNode::nodes);
                        if work.validated + cost > MAX_NODES {
                            return Ok(false);
                        }
                        work.validated += cost;
                        self.added += tree.check_update(id, node.as_deref()).map_err(|_| ())?;
                        let index = self.groups.len();
                        entry.insert(index);
                        self.groups.push((tree.clone(), Vec::new()));
                        index
                    }
                };
                self.groups[index].1.push(open.doc);
            }
            _ => return Ok(true),
        }
        if let Some(tree) = old
            && tree.image_bytes() != 0
        {
            let n = self.counts.entry(tree.revision).or_default();
            *n += 1;
            if *n == pages.references(plugin, tree.revision) {
                self.retained = self.retained.saturating_sub(tree.image_bytes());
            }
        }
        Ok(true)
    }

    /// 按组创建新树，旧树在各标签完成切换前仍可读取。
    fn prepare(&mut self, work: &mut Work) {
        let Operation::Update(id, node, wide) = &mut self.operation else {
            return;
        };
        let Some((tree, _)) = self.groups.last() else {
            return;
        };
        let cost = node
            .as_deref()
            .map_or(MAX_NODES, PageNode::nodes)
            .max(tree.find(id).map_or(1, PageNode::nodes));
        let bytes = tree.copy_budget(id, node.as_deref());
        if work.replaced + cost > MAX_NODES || work.bytes != 0 && work.bytes + bytes > 256 * 1024 {
            return;
        }
        work.replaced += cost;
        work.bytes += bytes;
        let Some((mut tree, docs)) = self.groups.pop() else {
            return;
        };
        let id = id.as_str();
        let previous = tree.revision;
        let discard_media = tree.find(id).is_some_and(PageNode::has_images);
        let fields = tree.find(id).is_some_and(PageNode::has_inputs)
            || node.as_deref().is_some_and(PageNode::has_inputs);
        let removal = node.is_none().then(|| tree.tab_removal(id)).flatten();
        let root = node
            .as_ref()
            .and_then(|n| n.id.clone())
            .filter(|own| !tree.contains(own) || tree.under(id, own))
            .unwrap_or_else(|| Arc::from(id));
        let result = Arc::make_mut(&mut tree).publish(id, node.clone());
        debug_assert!(result.is_ok());
        Arc::make_mut(&mut tree).wide |= *wide;
        self.ready = Some(Delivery {
            tree,
            docs,
            previous: Some(previous),
            root: Some(root),
            removal,
            fields,
            discard_media,
        });
    }
}

impl App {
    /// 只向广播开始时已经打开的标签投递。
    pub(super) fn broadcast(
        &mut self,
        plugin: &str,
        page: String,
        tab: Option<u64>,
        operation: Operation,
        work: &mut Work,
    ) {
        let Some(plugins) = &self.plugins else { return };
        let end = tab
            .or_else(|| plugins.pages.tabs(plugin, &page)?.last().copied())
            .unwrap_or(0);
        let task = Broadcast {
            page,
            tab,
            range: tab.unwrap_or(0)..=end,
            end,
            operation,
            groups: Vec::new(),
            indices: HashMap::new(),
            counts: HashMap::new(),
            retained: plugins.pages.retained_bytes(plugin),
            added: 0,
            ready: None,
            checked: false,
        };
        self.publish_pages(plugin, task, work);
    }

    /// 先完成校验，再写入本轮可处理的标签，未完成的任务由进程保留。
    pub(super) fn publish_pages(
        &mut self,
        plugin: &str,
        mut broadcast: Broadcast,
        work: &mut Work,
    ) {
        let composing = self.composing_page();
        let draining = self
            .plugins
            .as_ref()
            .and_then(|p| p.code.running.get(plugin))
            .is_some_and(|process| process.phase == Phase::Draining);
        // 每轮开始时先核对组字位置，尚未交付的页面仍占用原有图片。
        if let Some(doc) = composing
            && doc.0 <= broadcast.end
            && broadcast.tab.is_none_or(|tab| doc.0 == tab)
            && let Some(plugins) = &mut self.plugins
            && let Some(open) = plugins.pages.get(doc)
            && open.plugin == plugin
            && open.page == broadcast.page
            && !open.detached()
            && match &broadcast.operation {
                Operation::Render(tree) => !open.keeps_input(tree),
                Operation::Update(id, _, _) => matches!(&open.state,PageState::Ready(old)
                    if open.focus.as_deref().is_some_and(|focus|old.under(id,focus))),
                _ => false,
            }
            && let Some(process) = plugins.code.running.get_mut(plugin)
        {
            work.composing = true;
            process.broadcast = Some(Box::new(broadcast));
            return;
        }
        let mut redraw = false;
        while !broadcast.checked {
            let Some(plugins) = &mut self.plugins else {
                return;
            };
            let pages = &mut plugins.pages;
            let next = (!broadcast.range.is_empty())
                .then(|| {
                    pages
                        .tabs(plugin, &broadcast.page)
                        .and_then(|ids| ids.range(broadcast.range.clone()).next().copied())
                })
                .flatten();
            let Some(at) = next else {
                match &broadcast.operation {
                    Operation::Update(id, _, _) if broadcast.groups.is_empty() => {
                        let text = t!(
                            "plugin-log-code-update-missing",
                            id = id,
                            page = broadcast.page.as_str()
                        );
                        return self.code_log(plugin, &text);
                    }
                    Operation::Input {
                        id, found: false, ..
                    } => {
                        let text = t!(
                            "plugin-log-code-no-input",
                            id = id,
                            page = broadcast.page.as_str()
                        );
                        return self.code_log(plugin, &text);
                    }
                    _ => {}
                }
                let available = plugins
                    .code
                    .running
                    .get(plugin)
                    .map_or(assets::MAX_ASSETS, |p| p.assets.available());
                if broadcast.added != 0 && broadcast.added + broadcast.retained > available {
                    return self.code_log(
                        plugin,
                        &t!(
                            "plugin-log-code-page-images",
                            page = broadcast.page.as_str()
                        ),
                    );
                }
                broadcast.checked = true;
                break;
            };
            if work.scanned >= BATCH {
                break;
            }
            work.scanned += 1;
            let doc = DocumentId(at);
            if let Some(open) = pages.get_mut(doc).filter(|p| !p.detached()) {
                match &mut broadcast.operation {
                    Operation::Input {
                        id,
                        value,
                        single,
                        found,
                    } => {
                        if !work.deliver(value.len(), 0) {
                            break;
                        }
                        if composing == Some(doc) && open.focus.as_deref() == Some(id)
                            || draining && open.inputs.iter().any(|f| f.local && f.id == *id)
                        {
                            *found = true;
                        } else if open.set_input(id, value, single) {
                            *found = true;
                            redraw = true;
                        }
                    }
                    Operation::Title(title) => {
                        if !work.deliver(0, 0) {
                            break;
                        }
                        if let Some(index) = self.editor.page_index(doc) {
                            let title = if title.is_empty() {
                                let file = open.file.clone();
                                self.code_page_title(plugin, &broadcast.page, file.as_deref())
                            } else {
                                title.clone()
                            };
                            let current = &mut self.editor.documents[index].title;
                            if current.as_ref() != Some(&title) {
                                *current = Some(title);
                                redraw = true;
                            }
                        }
                    }
                    _ => {
                        if let Some(open) = pages.get(doc) {
                            match broadcast.validate(plugin, pages, open, work) {
                                Ok(true) => {}
                                Ok(false) => break,
                                Err(()) => {
                                    return self.code_log_dropped(plugin, &broadcast.page, 1);
                                }
                            }
                        }
                    }
                }
            }
            broadcast.range = at + 1..=broadcast.end;
        }
        if redraw {
            self.request_redraw();
        }
        let Some(plugins) = &mut self.plugins else {
            return;
        };
        let pages = &mut plugins.pages;
        'publish: while broadcast.checked && work.delivered < BATCH {
            if broadcast.ready.is_none() {
                broadcast.prepare(work);
            }
            let Some(delivery) = &mut broadcast.ready else {
                break;
            };
            let tree = &delivery.tree;
            while let Some(&doc) = delivery.docs.last() {
                let previous = pages.get(doc).and_then(|page| match &page.state {
                    PageState::Ready(old) => Some(old.nodes()),
                    _ => None,
                });
                if !work.deliver(
                    if delivery.fields {
                        tree.input_bytes()
                    } else {
                        0
                    },
                    tree.nodes().max(previous.unwrap_or(0)),
                ) {
                    break 'publish;
                }
                // 校验与投递之间也可能开始组字，保留当前收件位置。
                if composing == Some(doc)
                    && pages
                        .get(doc)
                        .is_some_and(|p| !p.detached() && !p.keeps_input(tree))
                {
                    work.composing = true;
                    break 'publish;
                }
                delivery.docs.pop();
                let Some(open) = pages.get_mut(doc).filter(|p| !p.detached()) else {
                    continue;
                };
                // 进程退出后，队列中的输入未必已写入管道。
                if draining && delivery.fields && open.inputs.iter().any(|field| {
                    field.local && !matches!(tree.find(&field.id).map(|n| &n.kind),
                        Some(crate::app::plugins::pages::NodeKind::Input { kind, multiline, language, .. })
                        if *kind == field.kind && *multiline == field.field.is_multiline()
                            && language.is_some() == field.language.is_some())
                }) {
                    continue;
                }
                if let Some(previous) = delivery.previous {
                    if matches!(&open.state, PageState::Ready(old) if old.revision != previous) {
                        continue;
                    }
                } else if matches!(&open.state, PageState::Ready(old) if Arc::ptr_eq(old, tree)) {
                    if !open.controls.patches.is_empty() {
                        work.changed.insert(doc);
                    }
                    open.controls.rendered(tree, None);
                    continue;
                }
                if delivery.discard_media
                    || (delivery.previous.is_none()
                        && matches!(&open.state, PageState::Ready(old) if old.image_bytes() != 0))
                {
                    if let Some(layout) = self.preview.pages.current(doc) {
                        layout.remember(&mut open.view, open.scroll, open.focus.as_deref());
                    }
                    self.preview.pages.forget(doc);
                }
                let change = match &broadcast.operation {
                    Operation::Update(id, node, _) => {
                        Some((id.as_str(), node.as_ref().and(delivery.root.as_deref())))
                    }
                    _ => None,
                };
                let Some(open) = pages.install(doc, PageState::Ready(tree.clone()), change) else {
                    continue;
                };
                if let Some(removal) = &delivery.removal {
                    open.view.removed(removal);
                }
                open.controls.rendered(tree, delivery.root.as_deref());
                if delivery.fields {
                    open.sync_fields();
                }
                work.changed.insert(doc);
            }
            if delivery.docs.is_empty() {
                broadcast.ready = None;
            }
        }
        if (!broadcast.checked || broadcast.ready.is_some() || !broadcast.groups.is_empty())
            && let Some(process) = plugins.code.running.get_mut(plugin)
        {
            process.broadcast = Some(Box::new(broadcast));
        }
    }
}
