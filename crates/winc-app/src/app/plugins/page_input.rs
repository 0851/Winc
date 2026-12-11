//! 插件页面标签的交互：按钮点击、滚轮滚动和重新启动。

use std::sync::Arc;

use winc_editor::{DocumentId, Reading};
use winit::keyboard::{Key, NamedKey};

use super::pages::PageEvent;
use super::*;
use crate::layout::page_column;

/// 页面上一个按钮在本帧的命中信息。
#[derive(Debug, Clone)]
pub(crate) struct PageHit {
    /// 按钮所在页面的文档标识。
    pub doc: DocumentId,
    /// 点击时发回插件的按钮标识。
    pub id: Arc<str>,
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

    /// 点击了本帧第 `index` 个页面按钮：把按钮标识交给页面所属的插件。
    ///
    /// 按钮所在的页面不是当前标签（上一帧之后切换了标签）时忽略。
    pub(in crate::app) fn click_page_button(&mut self, index: usize) {
        let Some((_, hit)) = self.hits.plugin_page.get(index) else {
            return;
        };
        let (doc, id) = (hit.doc, hit.id.to_string());
        if self.editor.active().is_none_or(|active| active.id != doc) {
            return;
        }
        self.send_page_click(doc, id);
    }

    /// 把页面 `doc` 上按钮 `id` 的点击交给页面所属的插件。
    fn send_page_click(&mut self, doc: DocumentId, id: String) {
        let Some(page) = self.plugin_page(doc) else {
            return;
        };
        let (plugin, page) = (page.plugin.clone(), page.page.clone());
        self.plugin_page_event(&plugin, &page, PageEvent::Click(id));
    }

    /// 处理当前标签是插件页面时的按键 `key`，返回是否已处理。
    ///
    /// 当前标签不是页面时立即返回 `false`。页面只显示内容，不接收文字，带 `Ctrl`、`Alt` 或
    /// `⌘` 的按键和其余按键都不做任何事，也不再交给编辑区。
    ///
    /// 上下键滚动两行，翻页键和空格滚动编辑区高度的九成，`Home` 和 `End` 到两端。`Tab` 和
    /// `⇧Tab` 在按钮之间循环移动焦点，回车和空格点击焦点所在的按钮，`Esc` 去掉焦点。
    pub(in crate::app) fn page_key(&mut self, key: &Key) -> bool {
        let Some(doc) = (self.editor.active())
            .filter(|doc| is_page(doc))
            .map(|doc| doc.id)
        else {
            return false;
        };
        let modifiers = self.pointer.modifiers;
        if modifiers.control_key() || modifiers.alt_key() || modifiers.super_key() {
            return true;
        }
        let back = modifiers.shift_key();
        let step = self.fonts.line_height * 2.0;
        let page = (self.layout.editor.h * 0.9).max(step);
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
        true
    }

    /// 把页面 `doc` 的键盘焦点移到下一个（`back` 为真时上一个）按钮并滚动到可见，到达两端时
    /// 绕回另一端。页面没有按钮时不做什么。
    fn move_page_focus(&mut self, doc: DocumentId, back: bool) {
        let Some(page) = self.plugin_page(doc) else {
            return;
        };
        let count = page.button_ids().count();
        if count == 0 {
            return;
        }
        let current = page
            .focused_button()
            .and_then(|focus| page.button_ids().position(|id| id == focus));
        let next = match current {
            Some(at) if back => (at + count - 1) % count,
            Some(at) => (at + 1) % count,
            None if back => count - 1,
            None => 0,
        };
        let Some(id) = page.button_ids().nth(next).map(str::to_owned) else {
            return;
        };
        let (view_h, pad) = (self.layout.editor.h, page_column(self.layout.editor).2);
        let max = self.preview.pages.max_scroll(doc);
        let scroll = page.scroll;
        let shown = (self.preview.pages).scroll_to_show(doc, &id, (view_h, pad), scroll);
        if let Some(page) = self.plugin_page_mut(doc) {
            page.scroll = shown.unwrap_or(scroll).clamp(0.0, max);
            page.focus = Some(id);
        }
    }

    /// 点击页面 `doc` 中键盘焦点所在的按钮，返回被点击的按钮标识，没有焦点时返回 `None`。
    pub(in crate::app) fn click_focused_page_button(&mut self, doc: DocumentId) -> Option<String> {
        let id = self.plugin_page(doc)?.focused_button()?.to_owned();
        self.send_page_click(doc, id.clone());
        Some(id)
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
