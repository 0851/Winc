//! 代码插件的页面标签：页面内容的模型和窗口中打开的页面。

use winc_editor::DocumentId;

use super::*;

/// 页面中的一个节点，自上而下排列。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PageNode {
    /// 标题。
    Heading(String),
    /// 按宽度换行的段落。
    Text(String),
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
    /// 键盘焦点所在按钮的标识，内容中没有这个按钮时视为没有焦点。
    pub focus: Option<String>,
}

impl PluginPage {
    /// 页面中各按钮的标识，按从上到下的顺序。
    pub(crate) fn button_ids(&self) -> impl Iterator<Item = &str> {
        let nodes: &[PageNode] = match &self.state {
            PageState::Ready(nodes) => nodes,
            _ => &[],
        };
        nodes.iter().filter_map(|node| match node {
            PageNode::Button { id, .. } => Some(id.as_str()),
            _ => None,
        })
    }

    /// 键盘焦点所在按钮的标识，内容中没有这个按钮时返回 `None`。
    pub(crate) fn focused_button(&self) -> Option<&str> {
        let focus = self.focus.as_deref()?;
        self.button_ids().find(|&id| id == focus)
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
