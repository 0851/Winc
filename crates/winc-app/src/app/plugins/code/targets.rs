//! 页面和主进程动作作为按钮、菜单项、快捷键和命令面板条目的目标。

use super::super::running::installed_id;
use super::process::params;
use super::*;

/// 命令面板和菜单中针对插件进程的操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::app) enum CodeProcessAction {
    /// 停止进程后重新启动。
    Restart,
    /// 打开插件的输出记录。
    ShowLog,
}

impl App {
    /// 目标 `target` 现在是否可用：插件的主进程已可使用，页面已声明。
    pub(in crate::app) fn code_available(&self, target: &CodeTarget) -> bool {
        self.contributions()
            .is_some_and(|all| all.code_usable(target))
    }

    /// 第 `index` 个键绑定指向的目标现在是否可用。
    pub(in crate::app) fn code_key_available(&self, index: usize) -> bool {
        (self.contributions())
            .and_then(|all| all.code_keys.get(index))
            .is_some_and(|(_, _, target)| self.code_available(target))
    }

    /// 执行目标 `target`，返回目标是否可用。
    ///
    /// 页面目标打开页面标签，动作目标把动作交给进程。进程尚未运行时先启动它。
    pub(in crate::app) fn run_code_target(&mut self, target: &CodeTarget) -> bool {
        if !self.code_available(target) {
            return false;
        }
        match target {
            CodeTarget::Page { plugin, page } => self.open_code_page(target, plugin, page),
            CodeTarget::Main { plugin, action } => self.run_code_action(plugin, action),
        }
        true
    }

    /// 打开插件 `plugin` 的页面 `page`，新开了标签而进程已在运行时通知进程。
    fn open_code_page(&mut self, target: &CodeTarget, plugin: &str, page: &str) {
        let title = (self.contributions())
            .map_or_else(String::new, |all| all.code_title(target).to_owned());
        let Some((_, opened)) = self.open_plugin_page(plugin, page, &title) else {
            return;
        };
        match self.code_activate(plugin, false) {
            // 新启动的进程会收到全部已打开页面的通知，其中包括这一个。
            Ok(true) => {}
            Ok(false) if opened => {
                self.code_send(plugin, "winc/pageOpened", params([("page", page)]));
            }
            Ok(false) => {}
            Err(reason) => self.code_fail_pages(plugin, &reason),
        }
    }

    /// 把动作 `action` 交给插件 `plugin` 的进程。
    fn run_code_action(&mut self, plugin: &str, action: &str) {
        match self.code_activate(plugin, false) {
            Ok(_) => self.code_send(plugin, "winc/action", params([("action", action)])),
            Err(reason) => self.notify(NoticeKind::Error, reason),
        }
    }

    /// 返回命令面板中第 `index` 个页面条目：插件标识、插件和页面。
    pub(in crate::app) fn plugin_code_page(
        &self,
        index: usize,
    ) -> Option<(&str, &CodePlugin, &CodePage)> {
        self.contributions()?.code_pages().nth(index)
    }

    /// 命令面板中针对进程的条目数：每个可用的代码插件两条，先重新启动后输出记录。
    pub(in crate::app) fn code_process_count(&self) -> usize {
        self.contributions().map_or(0, |all| all.code.len() * 2)
    }

    /// 返回命令面板中第 `index` 个针对进程的条目：插件标识、插件和操作。
    pub(in crate::app) fn code_process_entry(
        &self,
        index: usize,
    ) -> Option<(&str, &CodePlugin, CodeProcessAction)> {
        let (id, code) = self.contributions()?.code.iter().nth(index / 2)?;
        let action = if index.is_multiple_of(2) {
            CodeProcessAction::Restart
        } else {
            CodeProcessAction::ShowLog
        };
        Some((id.as_str(), code, action))
    }

    /// 返回位于目录 `path` 的插件的标识，插件不是可用的代码插件时为 `None`。
    pub(in crate::app) fn code_plugin_at(&self, path: &Path) -> Option<String> {
        let catalog = self.plugins.as_ref()?.catalog.as_ref()?;
        let id = installed_id(catalog.plugins.iter().find(|each| each.folder == path)?)?;
        self.contributions()?
            .code
            .contains_key(id)
            .then(|| id.to_owned())
    }

    /// 对插件 `plugin` 的进程执行操作 `action`。
    pub(in crate::app) fn run_code_process_action(
        &mut self,
        plugin: &str,
        action: CodeProcessAction,
    ) {
        match action {
            CodeProcessAction::Restart => self.code_restart(plugin),
            CodeProcessAction::ShowLog => self.show_plugin_log(plugin),
        }
    }

    /// 停止插件 `plugin` 正在运行的进程并重新启动，不理会近期意外退出的次数。
    ///
    /// 插件的页面回到启动中的状态，无法启动时页面显示原因并给出通知。
    pub(in crate::app) fn code_restart(&mut self, plugin: &str) {
        let running = (self.plugins.as_mut()).and_then(|p| p.code.running.get_mut(plugin));
        if let Some(process) = running {
            process.stop();
        }
        if let Err(reason) = self.code_activate(plugin, true) {
            self.code_fail_pages(plugin, &reason);
            self.notify(NoticeKind::Error, reason);
        }
    }
}
