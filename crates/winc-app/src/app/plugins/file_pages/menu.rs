//! 文件树和标签右键菜单中的「打开方式」子菜单：在文本编辑器或打开该文件的插件页面之间换用。

use winc_i18n::t;

use super::*;
use crate::app::input::context_menu::{MenuCommand, MenuEntry, MenuTarget};

/// 菜单所指的文件当前的打开方式。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Shown {
    /// 文件树中的文件，不在标签中。
    Tree,
    /// 文本标签。
    Text,
    /// 文件页面标签。
    Page(FilePage),
}

impl App {
    /// 菜单 `target` 所指的文件（编辑器中的文档路径）和它当前的打开方式：文件树中右键点击的
    /// 单个文件，或者文本标签和文件页面标签所示的文件。
    fn open_with_file(&self, target: &MenuTarget) -> Option<(PathBuf, Shown)> {
        match target {
            MenuTarget::Tree(Some(path)) => {
                let workspace = self.editor.workspace.as_ref()?;
                if workspace.multi_selected() || self.is_folder(path) {
                    return None;
                }
                Some((self.editor.document_path(path), Shown::Tree))
            }
            MenuTarget::Tab(id) => {
                if let Some(open) = self.plugin_page(*id) {
                    let page = (open.plugin.clone(), open.page.clone());
                    return Some((open.file.clone()?, Shown::Page(page)));
                }
                let doc = self.editor.document(*id).filter(|doc| doc.diff.is_none())?;
                Some((doc.path.clone()?, Shown::Text))
            }
            _ => None,
        }
    }

    /// 菜单 `target` 所指的文件由插件页面打开时，在菜单 `items` 中「用默认应用打开」之前加入
    /// 「打开方式」子菜单，没有这一项时加在末尾。当前的打开方式不可选。没有页面声明 `opens`
    /// 时立即返回。
    pub(in crate::app) fn add_open_with_menu(
        &self,
        target: &MenuTarget,
        items: &mut Vec<MenuEntry>,
    ) {
        if (self.contributions()).is_none_or(|all| all.opens.is_empty()) {
            return;
        }
        let Some((file, shown)) = self.open_with_file(target) else {
            return;
        };
        let pages = self.file_pages_for(&file);
        if pages.is_empty() {
            return;
        }
        let mut entries = vec![MenuEntry::Item(
            MenuCommand::OpenWith(0),
            shown != Shown::Text,
        )];
        for (row, (plugin, page, _)) in pages.into_iter().enumerate() {
            let current = shown == Shown::Page((plugin, page));
            entries.push(MenuEntry::Item(MenuCommand::OpenWith(row + 1), !current));
        }
        let submenu = MenuEntry::Submenu(t!("menu-open-with").to_owned(), entries);
        let at = items
            .iter()
            .position(|item| matches!(item, MenuEntry::Item(MenuCommand::OpenWithDefaultApp, _)));
        match at {
            Some(at) => items.insert(at, submenu),
            None => {
                if items
                    .last()
                    .is_some_and(|last| *last != MenuEntry::Separator)
                {
                    items.push(MenuEntry::Separator);
                }
                items.push(submenu);
            }
        }
    }

    /// 「打开方式」子菜单中第 `index` 项的标题：0 为文本编辑器，其余为页面的标题。
    pub(in crate::app) fn open_with_label(&self, index: usize) -> String {
        if index == 0 {
            return t!("menu-open-with-text").to_owned();
        }
        let target = self.overlays.context_menu.as_ref().map(|menu| &menu.target);
        let file = target.and_then(|target| self.open_with_file(target));
        let pages = file
            .map(|(file, _)| self.file_pages_for(&file))
            .unwrap_or_default();
        pages
            .into_iter()
            .nth(index - 1)
            .map(|(_, _, title)| title)
            .unwrap_or_default()
    }

    /// 执行「打开方式」子菜单中的第 `index` 项。
    ///
    /// 文件树中的文件在新标签中打开。标签换成新的打开方式，新标签留在原位置，原标签关闭。文本
    /// 标签有未保存的修改时保留它，新标签开在最后。
    pub(in crate::app) fn run_open_with(&mut self, target: &MenuTarget, index: usize) {
        let Some((file, shown)) = self.open_with_file(target) else {
            return;
        };
        let old = match target {
            MenuTarget::Tab(id) => Some(*id),
            _ => None,
        };
        if index == 0 {
            self.open_text_path(&file);
            if let (Some(old), Shown::Page(_)) = (old, shown)
                && let Some(doc) = self.editor.active().map(|doc| doc.id)
            {
                self.put_in_place(old, doc);
            }
            return;
        }
        let Some((plugin, page, _)) = self.file_pages_for(&file).into_iter().nth(index - 1) else {
            return;
        };
        if let Some((doc, _)) = self.show_file_page(&plugin, &page, &file, OpenOrigin::User)
            && let Some(old) = old
        {
            self.put_in_place(old, doc);
            if let Some(index) = self.editor.index_of(doc) {
                self.activate_tab(index);
            }
        }
        self.request_redraw();
    }
}
