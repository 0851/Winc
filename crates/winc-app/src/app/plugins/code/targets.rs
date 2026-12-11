//! 页面和主进程动作作为按钮、菜单项、快捷键和命令面板条目的目标。

use super::process::params;
use super::*;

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
}
