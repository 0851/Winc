//! 代码插件执行编辑器命令和输入按键的请求：`winc/runCommand` 与 `winc/sendKeys`。
//!
//! 两者都要求获准的 `commands` 权限。

use winc_vim::AppCommand;

use super::editor::text_document;
use super::messages::{self, Reason, Request};
use super::*;
use crate::app::vim::named_action;
use crate::keymap::Action;

/// `winc/sendKeys` 的 `keys` 最多的字节数。
pub(super) const MAX_KEYS: usize = 256;
/// 没有开启 Vim 模式的当前文本编辑区时返回的错误码。
const NO_VIM: i32 = -32014;

/// 插件不能执行的命令：退出、重启或关闭窗口，新建插件，导入设置，开启终端模块，安装或卸载
/// 命令行工具，启动终端、运行配置、当前文件或 HTTP 请求，以及与远端仓库同步或新建仓库。
const REFUSED: &[Action] = &[
    Action::Quit,
    Action::Restart,
    Action::CloseWindow,
    Action::NewPlugin,
    Action::NewCodePlugin,
    Action::ImportSettings,
    Action::EnableTerminal,
    Action::InstallShellCommand,
    Action::UninstallShellCommand,
    Action::OpenInTerminal,
    Action::ToggleTerminal,
    Action::ToggleTerminalPanel,
    Action::ToggleOtherTerminalPanel,
    Action::NewTerminal,
    Action::NewEditorTerminal,
    Action::SplitTerminal,
    Action::SendToTerminal,
    Action::RunConfiguration,
    Action::RunCurrentFile,
    Action::SendHttpRequest,
    Action::GitFetch,
    Action::GitPull,
    Action::GitPullRebase,
    Action::GitPush,
    Action::GitSync,
    Action::GitInit,
];

/// 插件能否执行命令 `action`：命令面板中列出，且不在 [`REFUSED`] 中。
fn plugin_may_run(action: Action) -> bool {
    action.in_palette() && !REFUSED.contains(&action)
}

/// 执行命令和输入按键的请求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum CommandRequest {
    /// `winc/runCommand`：执行标识为该值的命令。
    Run(String),
    /// `winc/sendKeys`：把按键记法写出的按键交给 Vim 层。
    Send(String),
}

/// 读取 `winc/runCommand` 的参数。
pub(super) fn run_command(params: &Json) -> Result<Request, Reason> {
    let command = (params.get("command").and_then(Json::as_str))
        .filter(|command| !command.is_empty())
        .ok_or(Reason::BadParams {
            method: "winc/runCommand",
            field: "command",
        })?;
    Ok(Request::Commands(CommandRequest::Run(command.to_owned())))
}

/// 读取 `winc/sendKeys` 的参数。
pub(super) fn send_keys(params: &Json) -> Result<Request, Reason> {
    let keys = (params.get("keys").and_then(Json::as_str))
        .filter(|keys| !keys.is_empty() && keys.len() <= MAX_KEYS)
        .ok_or(Reason::BadParams {
            method: "winc/sendKeys",
            field: "keys",
        })?;
    Ok(Request::Commands(CommandRequest::Send(keys.to_owned())))
}

impl App {
    /// 处理插件 `plugin` 的请求 `id`（方法 `method`），当场应答。
    pub(super) fn code_commands(
        &mut self,
        plugin: &str,
        id: Json,
        method: &'static str,
        request: CommandRequest,
    ) {
        let granted = (self.contributions().and_then(|all| all.code.get(plugin)))
            .is_some_and(|code| code.grants.contains(&Permission::Commands));
        let result = match request {
            _ if !granted => Err(host::denied()),
            CommandRequest::Run(command) => match Action::from_id(&command) {
                Some(action) if plugin_may_run(action) => {
                    let ran = self.run_action(action);
                    Ok(Json::object([("ran", Json::Bool(ran))]))
                }
                _ => {
                    let text = t!("plugin-log-code-command-refused", command = command);
                    Err((messages::INVALID_PARAMS, text))
                }
            },
            CommandRequest::Send(keys) => self.code_send_keys(&keys),
        };
        self.code_answer(plugin, id, method, result);
    }

    /// 把按键 `keys` 交给作用于当前文本编辑区的 Vim 层，键盘焦点移到编辑区。之后仍未完成的
    /// 按键和映射被丢弃，不会在请求之外执行。
    fn code_send_keys(&mut self, keys: &str) -> Result<Json, (i32, String)> {
        let refused = || (NO_VIM, t!("plugin-log-code-no-vim").to_owned());
        if self.vim.is_none() || !self.editor.active().is_some_and(text_document) {
            return Err(refused());
        }
        let focus = self.focus;
        self.set_focus(Focus::Editor);
        if self.vim_mode().is_none() {
            self.set_focus(focus);
            return Err(refused());
        }
        self.code_sending(true);
        self.vim_feed(keys);
        self.vim_drop_pending();
        self.code_sending(false);
        Ok(Json::Null)
    }

    fn code_sending(&mut self, on: bool) {
        if let Some(plugins) = self.plugins.as_mut() {
            plugins.code.sending = on;
        }
    }

    /// 插件输入的按键是否不能让 Vim 层执行 `command`：打开或写入命令行给出的路径、打开光标处
    /// 的路径、关闭窗口，或者执行插件不能执行的命令。
    pub(in crate::app) fn code_refuses_vim(&self, command: &AppCommand) -> bool {
        if !self.plugins.as_ref().is_some_and(|p| p.code.sending) {
            return false;
        }
        match command {
            AppCommand::Write { path: Some(_), .. }
            | AppCommand::Edit { path: Some(_), .. }
            | AppCommand::New { path: Some(_) }
            | AppCommand::OpenFile
            | AppCommand::QuitAll { .. } => true,
            AppCommand::Run(name) => !named_action(name).is_some_and(plugin_may_run),
            _ => false,
        }
    }
}
