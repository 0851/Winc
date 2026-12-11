//! 插件页面标签的交互：按钮点击、滚轮滚动和重新启动。

use std::sync::Arc;

use winc_editor::{DocumentId, Reading};

use super::pages::PageEvent;
use super::*;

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
        let Some(page) = self.plugin_page(doc) else {
            return;
        };
        let (plugin, page) = (page.plugin.clone(), page.page.clone());
        self.plugin_page_event(&plugin, &page, PageEvent::Click(id));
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
