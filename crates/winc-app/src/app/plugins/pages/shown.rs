//! 页面在一个标签中的显示状态：用户在标签组中的选择，以及显示出来的可聚焦节点。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::tree::{NodeKind, PageNode, tabs_key};
use super::{LinkTarget, PageAction, PageState, PluginPage, URL_KEY};
use crate::system::openable_url;

/// 一个页面计入焦点顺序的文字段链接最多的个数。
const MAX_SPAN_LINKS: usize = 64;

/// 用户在一个标签组中的选择。
#[derive(Debug, Clone)]
struct TabChoice {
    /// 标签组的焦点键。
    key: Arc<str>,
    /// 选择时插件给出的取值。插件给出别的取值后选择作废。
    base: Option<u16>,
    /// 用户选的子节点，折叠面板可以都不打开。
    value: Option<u16>,
    /// 最近打开过的子节点，键盘在折叠面板上作用于它。
    cursor: u16,
}

/// 页面在一个标签中的显示状态。
#[derive(Debug, Clone, Default)]
pub(crate) struct PageView {
    /// 各标签组中用户的选择。
    choices: Vec<TabChoice>,
    /// 显示状态的版本号，选择或折叠块的开合变化时加一，布局据此判断是否重排。
    pub revision: u64,
    /// 点过、和原文开合相反的折叠块，见 `winc_typeset::Cx::toggled`。
    pub toggled: HashSet<u64>,
    /// [`PageView::toggled`] 中各标识异或的结果，开合记录变化时它随之变化，有折叠块的节点的
    /// 排版结果据此失效。
    pub toggle_sig: u64,
    /// 比正文列宽的表格的横向滚动位置（逻辑像素），键为表格所在行的标识和表格在其中的序号。
    pub hscroll: HashMap<(u64, u16), f32>,
}

/// 页面中的一个标签组。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TabsInfo {
    /// 插件给出的标识，有时选择变化发给插件。
    pub id: Option<Arc<str>>,
    /// 是否为折叠面板。
    pub accordion: bool,
    /// 插件给出的打开的子节点。
    pub rendered: Option<u16>,
    /// 子节点数。
    pub count: usize,
}

impl PageView {
    /// 焦点键为 `key` 的标签组打开的子节点：用户的选择仍有效时按选择，否则按插件给出的取值
    /// `rendered`。标签组总有一个打开的子节点，超出范围时打开最后一个。
    pub(crate) fn open_child(
        &self,
        key: &str,
        accordion: bool,
        rendered: Option<u16>,
        count: usize,
    ) -> Option<usize> {
        let chosen = match self.choice(key) {
            Some(choice) if choice.base == rendered => choice.value,
            _ => rendered,
        };
        match accordion {
            true => chosen.map(usize::from).filter(|&at| at < count),
            false => (count > 0).then(|| usize::from(chosen.unwrap_or(0)).min(count - 1)),
        }
    }

    /// 键盘在标签组 `key` 上作用的子节点：打开的子节点，都没有打开时为最近打开过的那个。
    pub(crate) fn cursor(&self, key: &str, info: &TabsInfo) -> usize {
        let open = self.open_child(key, info.accordion, info.rendered, info.count);
        open.unwrap_or(self.last_open(key))
            .min(info.count.saturating_sub(1))
    }

    /// 标签组 `key` 中用户最近打开过的子节点，没有选择过时为 0。
    pub(crate) fn last_open(&self, key: &str) -> usize {
        self.choice(key)
            .map_or(0, |choice| usize::from(choice.cursor))
    }

    /// 记下用户在标签组 `key` 中选了 `value`，此时插件给出的取值为 `rendered`。
    pub(crate) fn choose(&mut self, key: &str, rendered: Option<u16>, value: Option<u16>) {
        let at = match self.choices.iter().position(|choice| &*choice.key == key) {
            Some(at) => at,
            None => {
                self.choices.push(TabChoice {
                    key: Arc::from(key),
                    base: rendered,
                    value,
                    cursor: 0,
                });
                self.choices.len() - 1
            }
        };
        let choice = &mut self.choices[at];
        choice.base = rendered;
        choice.value = value;
        if let Some(value) = value {
            choice.cursor = value;
        }
        self.revision += 1;
    }

    /// 翻转折叠块 `id` 的开合。
    pub(crate) fn toggle(&mut self, id: u64) {
        if !self.toggled.remove(&id) {
            self.toggled.insert(id);
        }
        self.toggle_sig ^= id;
        self.revision += 1;
    }

    /// 标签组 `key` 中用户的选择。
    fn choice(&self, key: &str) -> Option<&TabChoice> {
        self.choices.iter().find(|choice| &*choice.key == key)
    }
}

impl PluginPage {
    /// 内容变化之后去掉已经作废的选择：标签组已不在内容中，或插件给出了别的取值。
    pub(crate) fn sync_view(&mut self) {
        let PageState::Ready(tree) = &self.state else {
            return;
        };
        if self.view.choices.is_empty() {
            return;
        }
        let mut alive = Vec::new();
        each_tabs(&tree.roots, &mut Vec::new(), &mut |key, info| {
            alive.push((Arc::<str>::from(key), info.rendered));
        });
        let before = self.view.choices.len();
        (self.view.choices).retain(|choice| {
            (alive.iter()).any(|(key, rendered)| *key == choice.key && *rendered == choice.base)
        });
        if self.view.choices.len() != before {
            self.view.revision += 1;
        }
    }

    /// 焦点键为 `key` 的标签组，内容中没有时返回 `None`。
    pub(crate) fn tabs_info(&self, key: &str) -> Option<TabsInfo> {
        let PageState::Ready(tree) = &self.state else {
            return None;
        };
        let mut found = None;
        each_tabs(&tree.roots, &mut Vec::new(), &mut |other, info| {
            if found.is_none() && other == key {
                found = Some(info);
            }
        });
        found
    }

    /// 显示出来的可聚焦节点，按文档顺序：（焦点键，激活时所做的事）。
    ///
    /// 不可点击的按钮、未打开的标签页和折叠面板的内容不在其中。标签组是一个焦点。
    pub(crate) fn focus_stops(&self) -> Vec<(String, PageAction)> {
        let PageState::Ready(tree) = &self.state else {
            return Vec::new();
        };
        let mut stops = Stops {
            view: &self.view,
            list: Vec::new(),
            links: 0,
        };
        let mut path = Vec::new();
        for (at, node) in tree.roots.iter().enumerate() {
            path.push(at as u16);
            stops.visit(node, &mut path);
            path.pop();
        }
        stops.list
    }
}

/// 收集可聚焦节点时的状态。
struct Stops<'a> {
    /// 页面的显示状态。
    view: &'a PageView,
    /// 已收集的焦点。
    list: Vec<(String, PageAction)>,
    /// 已收集的文字段链接数。
    links: usize,
}

impl Stops<'_> {
    /// 收集位置 `path` 上的节点 `node` 及其显示出来的子节点中的焦点。
    fn visit(&mut self, node: &PageNode, path: &mut Vec<u16>) {
        match &node.kind {
            NodeKind::Button {
                id,
                disabled: false,
                ..
            } => self.list.push((id.clone(), PageAction::Click(id.clone()))),
            NodeKind::Input { id, .. } => self.list.push((id.clone(), PageAction::Field)),
            NodeKind::Link { target, .. } => self.list.push(link_stop(target)),
            NodeKind::Rich(rich) => {
                for (_, style) in rich.runs() {
                    let Some(target) = &style.link else {
                        continue;
                    };
                    if self.links >= MAX_SPAN_LINKS {
                        break;
                    }
                    self.links += 1;
                    self.list.push(link_stop(target));
                }
            }
            NodeKind::Typeset(typeset) => {
                for url in typeset.links.iter() {
                    if self.links >= MAX_SPAN_LINKS {
                        break;
                    }
                    let stop = url_stop(url);
                    if self.list.iter().any(|(key, _)| *key == stop.0) {
                        continue;
                    }
                    self.links += 1;
                    self.list.push(stop);
                }
            }
            NodeKind::Tabs {
                accordion,
                selected,
                children,
                ..
            } => {
                let key = tabs_key(node.id.as_ref(), path);
                let open = self
                    .view
                    .open_child(&key, *accordion, *selected, children.len());
                self.list.push((key.into_owned(), PageAction::Tabs));
                if let Some(at) = open {
                    path.push(at as u16);
                    self.visit(&children[at], path);
                    path.pop();
                }
            }
            NodeKind::Box { children, .. } => {
                for (at, child) in children.iter().enumerate() {
                    path.push(at as u16);
                    self.visit(child, path);
                    path.pop();
                }
            }
            _ => {}
        }
    }
}

/// Markdown 中地址为 `url` 的链接的焦点键和激活时所做的事：网页和邮件地址打开，其余的地址
/// 发回插件。
fn url_stop(url: &str) -> (String, PageAction) {
    let action = match openable_url(url) {
        true => PageAction::Open(url.to_owned()),
        false => PageAction::ClickUrl(url.to_owned()),
    };
    (format!("{URL_KEY}{url}"), action)
}

/// 链接的焦点键和激活时所做的事。
fn link_stop(target: &LinkTarget) -> (String, PageAction) {
    match target {
        LinkTarget::Url(url) => (format!("{URL_KEY}{url}"), PageAction::Open(url.clone())),
        LinkTarget::Click(id) => (id.clone(), PageAction::Click(id.clone())),
    }
}

/// 按文档顺序对 `nodes` 中的每个标签组（含未显示的）调用 `f`，传入焦点键和信息。`path` 为
/// `nodes` 所在的位置。
fn each_tabs(nodes: &[PageNode], path: &mut Vec<u16>, f: &mut dyn FnMut(&str, TabsInfo)) {
    for (at, node) in nodes.iter().enumerate() {
        path.push(at as u16);
        if let NodeKind::Tabs {
            accordion,
            selected,
            children,
            ..
        } = &node.kind
        {
            let info = TabsInfo {
                id: node.id.clone(),
                accordion: *accordion,
                rendered: *selected,
                count: children.len(),
            };
            f(&tabs_key(node.id.as_ref(), path), info);
        }
        each_tabs(node.children(), path, f);
        path.pop();
    }
}
