//! 代码插件的进程：按需启动，经 JSON-RPC 收发消息。

use super::pages::PageEvent;
use super::*;

/// 窗口中运行着的代码插件进程。
#[derive(Debug, Default)]
pub(crate) struct CodeProcesses {}

impl App {
    /// 把插件 `plugin` 的页面 `page` 上发生的 `event` 交给插件进程。
    pub(crate) fn plugin_page_event(&mut self, plugin: &str, page: &str, event: PageEvent) {
        let _ = (plugin, page, event);
    }
}
