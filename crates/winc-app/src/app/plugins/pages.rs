//! 代码插件的页面标签：页面内容的模型和窗口中打开的页面。

use std::borrow::Cow;

use winc_editor::DocumentId;

use super::*;

/// 网址链接的焦点键前缀。按钮和标识链接的焦点键就是插件给出的标识，标识不会以这个字符开头。
pub(crate) const URL_KEY: char = '\0';

/// 链接被点击时的去向。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LinkTarget {
    /// 用系统的默认应用打开网址。
    Url(String),
    /// 像按钮一样把标识发回插件。
    Click(String),
}

/// 激活一个可聚焦的节点所做的事。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PageAction {
    /// 把标识发回插件。
    Click(String),
    /// 打开网址。
    Open(String),
}

/// 页面中的一个节点，自上而下排列。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PageNode {
    /// 标题。
    Heading(String),
    /// 按宽度换行的段落。
    Text(String),
    /// 用次要颜色绘制的段落。
    Muted(String),
    /// 等宽的代码块。
    Code {
        /// 代码。
        text: String,
        /// 语言标识，没有指定时为空串。
        language: String,
    },
    /// 链接。
    Link {
        /// 链接文字。
        text: String,
        /// 点击时的去向。
        target: LinkTarget,
    },
    /// 无序或有序的列表。
    List {
        /// 各项的文字。
        items: Vec<String>,
        /// 是否带序号。
        ordered: bool,
    },
    /// 进度条。
    Progress {
        /// 进度，千分之几，范围 0 到 1000。
        permille: u16,
        /// 条上方的说明，可以为空串。
        text: String,
    },
    /// 按钮。`id` 在点击时发回插件。
    Button {
        /// 插件给出的按钮标识。
        id: String,
        /// 按钮文字。
        text: String,
        /// 是否用强调色绘制。
        primary: bool,
    },
    /// 分隔线。
    Separator,
}

impl PageNode {
    /// 节点的键盘焦点键，不能获得焦点的节点返回 `None`。
    ///
    /// 按钮和标识链接的键是标识本身，网址链接的键是 [`URL_KEY`] 加网址，两者不会相同。
    pub(crate) fn focus_key(&self) -> Option<Cow<'_, str>> {
        match self {
            Self::Button { id, .. }
            | Self::Link {
                target: LinkTarget::Click(id),
                ..
            } => Some(Cow::Borrowed(id)),
            Self::Link {
                target: LinkTarget::Url(url),
                ..
            } => Some(Cow::Owned(format!("{URL_KEY}{url}"))),
            _ => None,
        }
    }

    /// 激活节点所做的事，不能获得焦点的节点返回 `None`。
    pub(crate) fn action(&self) -> Option<PageAction> {
        match self {
            Self::Button { id, .. }
            | Self::Link {
                target: LinkTarget::Click(id),
                ..
            } => Some(PageAction::Click(id.clone())),
            Self::Link {
                target: LinkTarget::Url(url),
                ..
            } => Some(PageAction::Open(url.clone())),
            _ => None,
        }
    }
}

/// 页面的状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PageState {
    /// 插件进程正在启动，或还没有发来页面内容。
    Starting,
    /// 插件发来的页面内容。
    Ready(Vec<PageNode>),
    /// 插件进程已退出或无法启动，值为说明文字。
    Failed(String),
}

/// 窗口中打开的一个插件页面。
#[derive(Debug, Clone)]
pub(crate) struct PluginPage {
    /// 页面所在标签的文档标识。
    pub doc: DocumentId,
    /// 插件标识。
    pub plugin: String,
    /// 插件内的页面标识。
    pub page: String,
    /// 页面的状态。
    pub state: PageState,
    /// 内容向上滚动的距离（像素）。
    pub scroll: f32,
    /// 键盘焦点所在节点的焦点键（见 [`PageNode::focus_key`]），内容中没有这个节点时视为没有
    /// 焦点。
    pub focus: Option<String>,
}

impl PluginPage {
    /// 页面中各可聚焦节点的焦点键，按从上到下的顺序。
    pub(crate) fn focus_keys(&self) -> impl Iterator<Item = Cow<'_, str>> {
        let nodes: &[PageNode] = match &self.state {
            PageState::Ready(nodes) => nodes,
            _ => &[],
        };
        nodes.iter().filter_map(PageNode::focus_key)
    }

    /// 键盘焦点所在的节点，内容中没有这个节点时返回 `None`。
    pub(crate) fn focused_node(&self) -> Option<&PageNode> {
        let focus = self.focus.as_deref()?;
        let PageState::Ready(nodes) = &self.state else {
            return None;
        };
        nodes
            .iter()
            .find(|node| node.focus_key().is_some_and(|key| key == focus))
    }
}

/// 页面标签发给插件的事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PageEvent {
    /// 点击了标识为该值的按钮。
    Click(String),
    /// 页面标签已关闭。
    Closed,
    /// 用户在插件进程停止后请求重新启动。
    Restart,
}

/// 窗口中打开的全部插件页面。
#[derive(Debug, Default)]
pub(crate) struct PluginPages {
    pages: Vec<PluginPage>,
}

impl PluginPages {
    /// 返回标签 `doc` 中的页面。
    pub(crate) fn get(&self, doc: DocumentId) -> Option<&PluginPage> {
        self.pages.iter().find(|page| page.doc == doc)
    }

    /// 返回标签 `doc` 中的页面，可修改。
    pub(crate) fn get_mut(&mut self, doc: DocumentId) -> Option<&mut PluginPage> {
        self.pages.iter_mut().find(|page| page.doc == doc)
    }

    /// 返回插件 `plugin` 的页面 `page` 所在的标签。
    pub(crate) fn find(&self, plugin: &str, page: &str) -> Option<DocumentId> {
        (self.pages.iter())
            .find(|open| open.plugin == plugin && open.page == page)
            .map(|open| open.doc)
    }

    /// 返回插件 `plugin` 打开着的全部页面，可修改。
    pub(crate) fn of_plugin_mut<'a>(
        &'a mut self,
        plugin: &'a str,
    ) -> impl Iterator<Item = &'a mut PluginPage> + 'a {
        self.pages
            .iter_mut()
            .filter(move |page| page.plugin == plugin)
    }

    /// 插件 `plugin` 是否还有打开着的页面。
    pub(crate) fn any_of(&self, plugin: &str) -> bool {
        self.pages.iter().any(|page| page.plugin == plugin)
    }

    /// 去掉标签 `doc` 中的页面并返回它。
    pub(crate) fn remove(&mut self, doc: DocumentId) -> Option<PluginPage> {
        let index = self.pages.iter().position(|page| page.doc == doc)?;
        Some(self.pages.remove(index))
    }
}

impl App {
    /// 返回标签 `doc` 中的插件页面。
    pub(crate) fn plugin_page(&self, doc: DocumentId) -> Option<&PluginPage> {
        self.plugins.as_ref()?.pages.get(doc)
    }

    /// 返回第 `index` 个标签在名字旁标注的小字，只有另有同名标签时才有：文件标签为区分所需的
    /// 上级目录，插件页面为所属插件的名称。
    pub(crate) fn tab_hint(&self, index: usize) -> Option<String> {
        let docs = self.editor.tabs();
        if let Some(folder) = crate::app::workspace::tab_names::tab_folder(docs, index) {
            return Some(folder);
        }
        let doc = docs.get(index)?;
        let page = self.plugin_page(doc.id)?;
        let name = doc.name();
        (docs
            .iter()
            .any(|other| other.id != doc.id && other.name() == name))
        .then(|| self.plugin_display_name(&page.plugin))
    }

    /// 返回标签 `doc` 中的插件页面，可修改。
    pub(crate) fn plugin_page_mut(&mut self, doc: DocumentId) -> Option<&mut PluginPage> {
        self.plugins.as_mut()?.pages.get_mut(doc)
    }

    /// 打开插件 `plugin` 的页面 `page` 并切换过去，标签上显示 `title`，返回标签的文档标识和
    /// 是否新开了标签。
    ///
    /// 页面已经打开时切换到它所在的标签。新页面的状态为 [`PageState::Starting`]。插件功能
    /// 关闭时返回 `None`。
    pub(crate) fn open_plugin_page(
        &mut self,
        plugin: &str,
        page: &str,
        title: &str,
    ) -> Option<(DocumentId, bool)> {
        let plugins = self.plugins.as_mut()?;
        let documents = &self.editor.documents;
        plugins
            .pages
            .pages
            .retain(|open| documents.iter().any(|doc| doc.id == open.doc));
        let existing = plugins.pages.find(plugin, page);
        self.close_settings();
        let (doc, opened) = match existing
            .and_then(|doc| (self.editor.documents.iter()).position(|d| d.id == doc))
        {
            Some(index) => {
                self.activate_tab(index);
                (self.editor.documents[index].id, false)
            }
            None => {
                let index = self.editor.open_page(title);
                let doc = self.editor.documents[index].id;
                let plugins = self.plugins.as_mut()?;
                plugins.pages.pages.push(PluginPage {
                    doc,
                    plugin: plugin.to_owned(),
                    page: page.to_owned(),
                    state: PageState::Starting,
                    scroll: 0.0,
                    focus: None,
                });
                (doc, true)
            }
        };
        self.set_focus(Focus::Editor);
        self.relayout();
        self.request_redraw();
        Some((doc, opened))
    }

    /// 去掉标签 `doc` 中的插件页面，并告诉插件页面已关闭。不是插件页面时不做什么。
    pub(crate) fn forget_plugin_page(&mut self, doc: DocumentId) {
        let Some(page) = self.plugins.as_mut().and_then(|p| p.pages.remove(doc)) else {
            return;
        };
        self.plugin_page_event(&page.plugin, &page.page, PageEvent::Closed);
    }
}
