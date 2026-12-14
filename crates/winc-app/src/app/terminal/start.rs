//! 新终端的启动目录：打开的目录，没有打开目录时按设置（`terminal.startFolder`）。

use std::path::{Path, PathBuf};

use super::*;

impl App {
    /// 是否开着终端，且都没有输入过内容、没有运行配置。
    pub(in crate::app) fn terminals_untouched(&self) -> bool {
        let t = &self.terminal;
        let mut panes = t.all_tabs().flat_map(TermTab::panes);
        t.tab_count() > 0 && panes.all(|tab| !tab.typed && tab.run.is_none())
    }

    /// 打开的目录。没有打开目录时为空，表示用户主目录（辅助进程按空路径处理）。
    pub(super) fn terminal_cwd(&self) -> Vec<u8> {
        self.editor
            .root()
            .map(|root| os_bytes(root.as_os_str()))
            .unwrap_or_default()
    }

    /// 没有指定目录的新终端从哪里启动：有工作区时取当前活动编辑器文件所属的工作区目录
    /// （取不到时回退到打开的主目录）；没有打开目录时是设置中的启动目录。设置为空、写法不符
    /// 或目录不存在时为空，从用户主目录启动。
    pub(super) fn terminal_start_dir(&self) -> Vec<u8> {
        if let Some(workspace) = &self.editor.workspace {
            let folder = self
                .editor
                .active()
                .and_then(|doc| doc.path.as_deref())
                .and_then(|path| workspace.folder_of(path))
                .unwrap_or(&workspace.root);
            return os_bytes(folder.as_os_str());
        }
        let home = crate::app::workspace::picker::home_dir();
        (self.config.terminal_start_folder.as_deref())
            .and_then(|text| start_folder(text, home.as_deref()))
            .filter(|dir| winc_backend::fs::is_dir(dir))
            .map(|dir| os_bytes(dir.as_os_str()))
            .unwrap_or_default()
    }
}

/// 展开设置中的启动目录 `text`：`~` 和 `~/` 开头的路径相对于用户主目录 `home`（Windows 上也接受
/// `~\`），其余须是绝对路径。写法不符或需要主目录而 `home` 为 `None` 时返回 `None`。
fn start_folder(text: &str, home: Option<&Path>) -> Option<PathBuf> {
    let text = text.trim();
    if let Some(rest) = text.strip_prefix('~') {
        let separator = |c: char| c == '/' || (cfg!(windows) && c == '\\');
        if !rest.is_empty() && !rest.starts_with(separator) {
            return None;
        }
        let rest = rest.trim_start_matches(separator);
        return home.map(|home| match rest.is_empty() {
            true => home.to_path_buf(),
            false => home.join(rest),
        });
    }
    let path = PathBuf::from(text);
    path.is_absolute().then_some(path)
}
