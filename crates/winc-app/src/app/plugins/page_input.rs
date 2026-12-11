//! 插件页面的交互：按钮、链接和输入框的点击、滚轮滚动和重新启动，标签中和侧栏中的页面相同。

mod field;

use std::sync::Arc;

use winc_editor::{DocumentId, Reading};
use winit::keyboard::{Key, NamedKey};

use super::pages::{PageAction, PageEvent, PageNode, PageState};
use super::*;
use crate::layout::page_column;

/// 页面上一个按钮、链接或输入框在本帧的命中信息。
#[derive(Debug, Clone)]
pub(crate) struct PageHit {
    /// 所在页面的文档标识。
    pub doc: DocumentId,
    /// 点击时发回插件的标识或输入框的标识，点击网址链接时为空串。
    pub id: Arc<str>,
    /// 点击时打开的网址，只有网址链接有。
    pub url: Option<Arc<str>>,
    /// 命中的是否为链接，链接上显示手形光标。
    pub link: bool,
    /// 命中的是否为输入框，输入框上显示文本光标，按下即放置光标。
    pub field: bool,
}

/// 文档 `doc` 是否为插件页面标签。
pub(crate) fn is_page(doc: &winc_editor::Document) -> bool {
    doc.reading == Some(Reading::Page)
}

impl App {
    /// 窗口坐标 (`x`, `y`) 落在当前插件页面的编辑区内时返回页面的文档标识。
    pub(in crate::app) fn page_at(&self, x: f32, y: f32) -> Option<DocumentId> {
        let doc = (self.editor.active()).filter(|doc| is_page(doc))?;
        self.layout.editor.contains(x, y).then_some(doc.id)
    }

    /// 按滚动量 `dy`（逻辑像素，向下滚动为负）滚动页面 `doc` 的内容，限制在上次绘制得出的范围内。
    pub(in crate::app) fn scroll_page_by(&mut self, doc: DocumentId, dy: f32) {
        let max = self.preview.pages.max_scroll(doc);
        if let Some(page) = self.plugin_page_mut(doc) {
            page.scroll = (page.scroll - dy).clamp(0.0, max);
        }
    }

    /// 指针是否停在插件页面的链接上。
    pub(in crate::app) fn page_link_hovered(&self) -> bool {
        let Hover::PluginPage(at) = self.pointer.hover else {
            return false;
        };
        (self.hits.plugin_page.get(at)).is_some_and(|(_, hit)| hit.link)
    }

    /// 指针是否停在插件页面的输入框上。
    pub(in crate::app) fn page_field_hovered(&self) -> bool {
        let Hover::PluginPage(at) = self.pointer.hover else {
            return false;
        };
        self.page_hit_is_field(at)
    }

    /// 本帧第 `index` 个页面命中范围是否为输入框。
    pub(in crate::app) fn page_hit_is_field(&self, index: usize) -> bool {
        (self.hits.plugin_page.get(index)).is_some_and(|(_, hit)| hit.field)
    }

    /// 点击了本帧第 `index` 个页面按钮、链接或输入框：按钮标识和标识链接交给页面所属的插件，
    /// 网址链接用系统的默认应用打开，输入框获得焦点并按点击处放置光标。点击按钮和链接时键盘
    /// 焦点离开输入框。
    ///
    /// 所在的页面已不显示（上一帧之后切换了标签或侧栏视图）时忽略。进程已退出的侧栏页面上
    /// 只有重新启动按钮，点击时重新启动进程。
    pub(in crate::app) fn click_page_button(&mut self, index: usize) {
        let Some((_, hit)) = self.hits.plugin_page.get(index) else {
            return;
        };
        let doc = hit.doc;
        let field = hit.field.then(|| hit.id.to_string());
        let action = match &hit.url {
            Some(url) => PageAction::Open(url.to_string()),
            None => PageAction::Click(hit.id.to_string()),
        };
        if !self.page_visible(doc) {
            return;
        }
        if matches!(
            self.plugin_page(doc).map(|page| &page.state),
            Some(PageState::Failed(_))
        ) {
            return self.restart_sidebar_page(doc);
        }
        if let Some(id) = field {
            self.focus_page_field(doc, id);
            let (x, y) = self.pointer.mouse;
            self.click_field(x, y);
            return;
        }
        self.leave_page_field(doc);
        self.set_focus(self.page_home_focus(doc));
        self.run_page_action(doc, action);
    }

    /// 执行页面 `doc` 上节点的动作 `action`。
    fn run_page_action(&mut self, doc: DocumentId, action: PageAction) {
        match action {
            PageAction::Click(id) => self.send_page_click(doc, id),
            PageAction::Open(url) => {
                if let Err(e) = crate::system::open_url(&url) {
                    self.notify(
                        NoticeKind::Error,
                        t!("preview-markdown-link-open-failed", error = e.to_string()),
                    );
                }
            }
        }
    }

    /// 把页面 `doc` 上按钮 `id` 的点击交给页面所属的插件，输入框尚未发出的改动先发出。
    fn send_page_click(&mut self, doc: DocumentId, id: String) {
        self.flush_page_inputs();
        let Some(page) = self.plugin_page(doc) else {
            return;
        };
        let (plugin, page) = (page.plugin.clone(), page.page.clone());
        self.page_tab_event(&plugin, &page, Some(doc), PageEvent::Click(id));
    }

    /// 处理当前标签是插件页面时的按键 `key`，返回是否已处理。
    ///
    /// 当前标签不是页面时立即返回 `false`。焦点不在输入框中时页面不接收文字，带 `Ctrl`、`Alt`
    /// 或 `⌘` 的按键和其余按键都不做任何事，也不再交给编辑区。
    ///
    /// 上下键滚动两行，翻页键和空格滚动编辑区高度的九成，`Home` 和 `End` 到两端。`Tab` 和
    /// `⇧Tab` 在按钮、链接和输入框之间按文档顺序循环移动焦点，回车和空格激活焦点所在的节点，
    /// `Esc` 去掉焦点。
    pub(in crate::app) fn page_key(&mut self, key: &Key) -> bool {
        let Some(doc) = (self.editor.active())
            .filter(|doc| is_page(doc))
            .map(|doc| doc.id)
        else {
            return false;
        };
        self.page_key_in(doc, key);
        true
    }

    /// 处理页面 `doc` 上的按键 `key`，规则见 [`Self::page_key`]，翻页的高度按页面所在的区域。
    pub(in crate::app) fn page_key_in(&mut self, doc: DocumentId, key: &Key) {
        let modifiers = self.pointer.modifiers;
        if modifiers.control_key() || modifiers.alt_key() || modifiers.super_key() {
            return;
        }
        let back = modifiers.shift_key();
        let step = self.fonts.line_height * 2.0;
        let page = (self.page_area(doc).h * 0.9).max(step);
        let space =
            matches!(key, Key::Named(NamedKey::Space)) || *key == Key::Character(" ".into());
        match key {
            Key::Named(NamedKey::ArrowUp) => self.scroll_page_by(doc, step),
            Key::Named(NamedKey::ArrowDown) => self.scroll_page_by(doc, -step),
            Key::Named(NamedKey::PageUp) => self.scroll_page_by(doc, page),
            Key::Named(NamedKey::PageDown) => self.scroll_page_by(doc, -page),
            Key::Named(NamedKey::Home) => self.scroll_page_by(doc, f32::MAX),
            Key::Named(NamedKey::End) => self.scroll_page_by(doc, f32::MIN),
            Key::Named(NamedKey::Tab) => self.move_page_focus(doc, back),
            Key::Named(NamedKey::Enter) => {
                self.click_focused_page_button(doc);
            }
            _ if space => {
                if self.click_focused_page_button(doc).is_none() {
                    self.scroll_page_by(doc, if back { page } else { -page });
                }
            }
            Key::Named(NamedKey::Escape) => {
                if let Some(page) = self.plugin_page_mut(doc) {
                    page.focus = None;
                }
            }
            _ => {}
        }
    }

    /// 把页面 `doc` 的键盘焦点移到下一个（`back` 为真时上一个）按钮、链接或输入框并滚动到
    /// 可见，到达两端时绕回另一端。移到输入框时键盘输入进入输入框，否则回到页面。页面没有
    /// 可聚焦的节点时不做什么。
    fn move_page_focus(&mut self, doc: DocumentId, back: bool) {
        let Some(page) = self.plugin_page(doc) else {
            return;
        };
        let keys: Vec<_> = page.focus_keys().collect();
        let count = keys.len();
        if count == 0 {
            return;
        }
        let current =
            (page.focus.as_deref()).and_then(|focus| keys.iter().position(|k| k == focus));
        let next = match current {
            Some(at) if back => (at + count - 1) % count,
            Some(at) => (at + 1) % count,
            None if back => count - 1,
            None => 0,
        };
        let key = keys[next].to_string();
        let area = self.page_area(doc);
        let (view_h, pad) = (area.h, page_column(area).2);
        let max = self.preview.pages.max_scroll(doc);
        let scroll = page.scroll;
        let shown = (self.preview.pages).scroll_to_show(doc, &key, (view_h, pad), scroll);
        let input = |node: Option<&PageNode>| matches!(node, Some(PageNode::Input { .. }));
        let (leaves, lands) = (input(page.focused_node()), input(page.node_of(&key)));
        if leaves {
            self.leave_page_field(doc);
        }
        if let Some(page) = self.plugin_page_mut(doc) {
            page.scroll = shown.unwrap_or(scroll).clamp(0.0, max);
            page.focus = Some(key.clone());
        }
        if lands {
            self.focus_page_field(doc, key);
        }
    }

    /// 激活页面 `doc` 中键盘焦点所在的按钮或链接，返回它的焦点键（按钮和标识链接即发回插件的
    /// 标识），没有焦点时返回 `None`。
    pub(in crate::app) fn click_focused_page_button(&mut self, doc: DocumentId) -> Option<String> {
        let node = self.plugin_page(doc)?.focused_node()?;
        let (key, action) = (node.focus_key()?.into_owned(), node.action()?);
        self.run_page_action(doc, action);
        Some(key)
    }

    /// 请求重新启动第 `tab` 个标签中的页面所属的插件进程，该标签不是插件页面时忽略。
    pub(in crate::app) fn restart_plugin_page(&mut self, tab: usize) {
        let Some(doc) = self.editor.documents.get(tab).map(|doc| doc.id) else {
            return;
        };
        let Some(page) = self.plugin_page(doc) else {
            return;
        };
        let (plugin, page) = (page.plugin.clone(), page.page.clone());
        self.plugin_page_event(&plugin, &page, PageEvent::Restart);
    }
}
