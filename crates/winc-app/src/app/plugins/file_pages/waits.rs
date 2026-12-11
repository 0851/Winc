//! 等插件读好之后再换成文件页面的文本标签：恢复的现场中的文件页面标签，以及启动时命令行给出
//! 的文件。
//!
//! 插件在窗口建好之后才在后台读好，这些文件先作为文本标签打开。

use super::*;

/// 等插件读好之后换成文件页面的文本标签。
#[derive(Debug, Default)]
pub(crate) struct PageWaits {
    /// 文本标签的文档，以及要换成的页面，为 `None` 时换成打开该文件的第一个页面。
    items: Vec<(DocumentId, Option<FilePage>)>,
}

impl App {
    /// 等插件读好之后把 `items` 中的文本标签换成文件页面标签，见 [`App::settle_page_waits`]。
    pub(crate) fn wait_for_pages(
        &mut self,
        items: impl IntoIterator<Item = (DocumentId, Option<FilePage>)>,
    ) {
        if !self.plugins_enabled() {
            return;
        }
        self.page_waits.items.extend(items);
        self.settle_page_waits();
    }

    /// 插件读好以后把等着的文本标签换成文件页面标签，标签留在原位置。
    ///
    /// 有未保存的修改的标签、不在磁盘上的文件、插件已不可用或不再打开该文件的页面，以及插件
    /// 功能关闭时，标签留作文本标签。没有等着的标签时立即返回。
    pub(in crate::app) fn settle_page_waits(&mut self) {
        if self.page_waits.items.is_empty() {
            return;
        }
        if !self.plugins_enabled() {
            self.page_waits.items.clear();
            return;
        }
        if !(self.plugins.as_ref()).is_some_and(|plugins| plugins.settled()) {
            return;
        }
        let items = std::mem::take(&mut self.page_waits.items);
        let active = self.editor.active().map(|doc| doc.id);
        let mut replaced = false;
        for (id, page) in items {
            let Some(doc) = self.editor.document(id).filter(|doc| !doc.is_dirty()) else {
                continue;
            };
            let Some(path) = doc.path.clone() else {
                continue;
            };
            let pages = self.file_pages_for(&path).into_iter();
            let chosen = match page {
                Some(page) => pages
                    .map(|(plugin, id, _)| (plugin, id))
                    .find(|open| *open == page),
                None => pages.map(|(plugin, id, _)| (plugin, id)).next(),
            };
            let Some((plugin, page)) = chosen.filter(|_| self.may_be_file(&path)) else {
                continue;
            };
            self.replace_with_page(id, (&plugin, &page), &path, active == Some(id));
            replaced = true;
        }
        if replaced {
            self.remember_session();
            self.request_redraw();
        }
    }

    /// 文档 `doc` 在现场中记作的文件页面：文件页面标签所示的页面，或者等着换成文件页面的文本
    /// 标签要换成的页面。
    pub(in crate::app) fn session_page(&self, doc: DocumentId) -> Option<FilePage> {
        if let Some(open) = self.plugin_page(doc).filter(|open| open.file.is_some()) {
            return Some((open.plugin.clone(), open.page.clone()));
        }
        let waiting = self.page_waits.items.iter().find(|(id, _)| *id == doc);
        waiting.and_then(|(_, page)| page.clone())
    }
}
