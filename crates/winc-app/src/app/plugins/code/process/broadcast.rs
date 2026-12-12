//! 页面内容先统一校验，再分批写入标签，同一进程的后续消息依次等待。

use super::*;

type Group = (Arc<PageTree>, Vec<DocumentId>);

/// 一次渲染或节点替换。共享内容的标签只计算一次替换结果。
pub(in crate::app::plugins::code) struct Broadcast {
    groups: Vec<Group>,
    id: String,
    node: Option<Box<PageNode>>,
    ready: Option<Delivery>,
}

/// 已完成替换的内容和仍待同步的标签。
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
    pub(super) fn render(tree: Arc<PageTree>, docs: Vec<DocumentId>) -> Self {
        Self {
            ready: Some(Delivery {
                tree,
                docs,
                previous: None,
                root: None,
                removal: None,
                fields: false,
                discard_media: false,
            }),
            ..Self::update(String::new(), None, Vec::new())
        }
    }

    pub(super) fn update(id: String, node: Option<Box<PageNode>>, groups: Vec<Group>) -> Self {
        Self {
            groups,
            id,
            node,
            ready: None,
        }
    }

    /// 等待期间开始的组字只在即将替换对应输入框时提交。
    pub(super) fn replaces_input(&self, app: &App) -> bool {
        if !app.page_composing() {
            return false;
        }
        let Some(page) = app.keyboard_page().and_then(|doc| app.plugin_page(doc)) else {
            return false;
        };
        let (Some(id), PageState::Ready(old)) = (&page.focus, &page.state) else {
            return false;
        };
        let ready = self.ready.iter().flat_map(|d| d.docs.iter().rev());
        let waiting = self
            .groups
            .iter()
            .rev()
            .flat_map(|(_, docs)| docs.iter().rev());
        if !ready.chain(waiting).take(BATCH).any(|doc| *doc == page.doc) {
            return false;
        }
        match &self.ready {
            Some(d) if d.previous.is_none() => !d.tree.contains(id),
            _ => old.under(&self.id, id),
        }
    }

    /// 仅在本轮能写入整组时释放页面持有的旧引用，使独占的树可以原地修改。
    fn prepare(&mut self, pages: &mut crate::app::plugins::pages::PluginPages, budget: usize) {
        let Some((mut tree, docs)) = self.groups.pop() else {
            return;
        };
        let id = self.id.as_str();
        let previous = tree.revision;
        let discard_media = tree.find(id).is_some_and(PageNode::has_images);
        let fields = tree.find(id).is_some_and(PageNode::has_inputs)
            || self.node.as_deref().is_some_and(PageNode::has_inputs);
        let removal = self.node.is_none().then(|| tree.tab_removal(id)).flatten();
        let root = self
            .node
            .as_ref()
            .and_then(|n| n.id.clone())
            .filter(|own| !tree.contains(own) || tree.under(id, own))
            .unwrap_or_else(|| Arc::from(id));
        let replacement = if self.groups.is_empty() {
            self.node.take()
        } else {
            self.node.clone()
        };
        if docs.len() <= budget {
            for &doc in &docs {
                if pages.get(doc).is_some_and(|p| {
                    !p.detached()
                        && matches!(&p.state, PageState::Ready(old) if old.revision == previous)
                }) {
                    pages.install(doc, PageState::Starting);
                }
            }
        }
        let result = Arc::make_mut(&mut tree).update(id, replacement.map(|n| *n));
        debug_assert!(result.is_ok());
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
    /// 每轮至多写入一批标签，等待期间已关闭或脱离进程的标签不再接收内容。
    pub(super) fn publish_pages(
        &mut self,
        plugin: &str,
        mut broadcast: Broadcast,
        changed: &mut HashSet<DocumentId>,
    ) {
        let Some(plugins) = &mut self.plugins else {
            return;
        };
        let pages = &mut plugins.pages;
        let mut budget = BATCH;
        while budget > 0 {
            if broadcast.ready.is_none() {
                broadcast.prepare(pages, budget);
            }
            let Some(delivery) = &mut broadcast.ready else {
                break;
            };
            let tree = &delivery.tree;
            while budget > 0
                && let Some(doc) = delivery.docs.pop()
            {
                budget -= 1;
                let Some(open) = pages.get_mut(doc).filter(|p| !p.detached()) else {
                    continue;
                };
                if let Some(previous) = delivery.previous {
                    if matches!(&open.state, PageState::Ready(old) if old.revision != previous) {
                        continue;
                    }
                } else if matches!(&open.state, PageState::Ready(old) if Arc::ptr_eq(old, tree)) {
                    if !open.controls.patches.is_empty() {
                        changed.insert(doc);
                    }
                    open.controls.rendered(tree, None);
                    continue;
                }
                if delivery.discard_media
                    || (delivery.previous.is_none()
                        && matches!(&open.state, PageState::Ready(old) if old.image_bytes() != 0))
                {
                    self.preview.pages.forget(doc);
                }
                let Some(open) = pages.install(doc, PageState::Ready(tree.clone())) else {
                    continue;
                };
                if let Some(removal) = &delivery.removal {
                    open.view.removed(removal);
                }
                open.controls.rendered(tree, delivery.root.as_deref());
                if delivery.fields {
                    open.sync_fields();
                }
                changed.insert(doc);
            }
            if delivery.docs.is_empty() {
                broadcast.ready = None;
            }
        }
        if (broadcast.ready.is_some() || !broadcast.groups.is_empty())
            && let Some(process) = plugins.code.running.get_mut(plugin)
        {
            process.broadcast = Some(Box::new(broadcast));
        }
    }
}
