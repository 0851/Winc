//! 代码插件经 `winc/openTerminal` 打开的终端：程序不经 shell，按参数直接启动，标签作为运行
//! 标签放在终端面板中，退出后保留输出。

use std::path::PathBuf;

use winc_editor::shell::Shell;
use winc_pty::protocol::ToHelper;

use super::super::python::TermPython;
use super::super::{Dock, Request};
use super::*;

/// 插件要打开的终端。
pub(in crate::app) struct PluginTerminal {
    /// 程序和参数。
    pub(in crate::app) argv: Vec<String>,
    /// 工作目录，本机的绝对路径。
    pub(in crate::app) cwd: PathBuf,
    /// 在用户环境之上额外设置的环境变量。
    pub(in crate::app) env: Vec<(String, String)>,
    /// 标签上显示的名字。
    pub(in crate::app) title: String,
    /// 是否切到新标签并把焦点交给它。
    pub(in crate::app) show: bool,
}

/// 设置环境变量 `key`，替换已有的同名变量。Windows 上变量名不区分大小写。
fn set_env(env: &mut Env, key: Vec<u8>, value: Vec<u8>) {
    env.retain(|(old, _)| match cfg!(windows) {
        true => !old.eq_ignore_ascii_case(&key),
        false => *old != key,
    });
    env.push((key, value));
}

impl App {
    /// 排入启动 `spec` 的请求并显示终端面板，返回为新标签保留的编号。
    ///
    /// 辅助进程在面板排好版以后才建标签，所以面板收起时也要先展开。`shell` 是用户的 shell 环境，
    /// 程序在其中的 `PATH` 里查找。
    ///
    /// # Errors
    ///
    /// 终端模块没有开启，或辅助进程无法启动时返回说明。
    pub(in crate::app) fn open_plugin_terminal(
        &mut self,
        spec: PluginTerminal,
        shell: &Shell,
    ) -> Result<u16, String> {
        if !self.terminal_enabled() {
            return Err(t!("plugin-log-code-terminal-off").to_owned());
        }
        if self.terminal.crashed {
            self.restart_terminal_tab();
        }
        let prompt = self.config.terminal_prompt != Some(false);
        let mut env = environment(prompt, &TermPython::Found, false);
        for (key, value) in shell.vars_now().unwrap_or_default() {
            set_env(&mut env, os_bytes(key), os_bytes(value));
        }
        for (key, value) in spec.env {
            set_env(&mut env, key.into_bytes(), value.into_bytes());
        }
        let mut words = spec.argv.into_iter();
        let program = words.next().unwrap_or_default();
        let config = RunConfig {
            name: spec.title,
            command: program,
            args: words.collect(),
            cwd: None,
            env: Vec::new(),
        };
        let launch = Launch {
            program: Some(config.command.clone().into_bytes()),
            args: config
                .args
                .iter()
                .cloned()
                .map(String::into_bytes)
                .collect(),
            login: false,
            cwd: os_bytes(spec.cwd.as_os_str()),
        };
        let banner = banner(&config, launch_kind(&launch, cfg!(windows)));
        let id = self.terminal.reserve_id();
        let label = config.name.clone();
        let entry = RunEntry {
            folder: spec.cwd,
            config,
            detected: false,
            install: None,
            plugin: None,
        };
        self.terminal.run_queue.push(RunStart {
            entry,
            launch,
            env,
            banner,
            label,
            replaces: None,
            reserved: Some(id),
            quiet: !spec.show,
        });
        self.reveal_run_panel();
        if let Some(error) = self.terminal.error.clone() {
            self.terminal
                .run_queue
                .retain(|start| start.reserved != Some(id));
            return Err(error.to_string());
        }
        if spec.show {
            self.focus_terminal_dock(Dock::Primary);
        }
        Ok(id)
    }

    /// 结束编号是 `tab` 的终端中的程序，标签保留。还没有启动的不再启动，此时返回 `true`。
    pub(in crate::app) fn stop_plugin_terminal(&mut self, tab: u16) -> bool {
        let queued = self.terminal.run_queue.len();
        self.terminal
            .run_queue
            .retain(|start| start.reserved != Some(tab));
        if self.terminal.run_queue.len() != queued {
            return true;
        }
        let Some(at) = self.terminal.group_of(tab) else {
            return false;
        };
        self.with_terminal_group(at, |app| {
            let t = &mut app.terminal;
            let Some(found) = t.by_id(tab).filter(|found| found.ended.is_none()) else {
                return;
            };
            found.stopped = true;
            if let Some(client) = &t.client {
                client.send(&ToHelper::Stop { tab });
            }
        });
        false
    }

    /// 向辅助进程要编号是 `tab` 的终端的全部内容，返回请求的编号。标签还没有建出来或已经不在时
    /// 返回 `None`。
    pub(in crate::app) fn request_plugin_output(&mut self, tab: u16) -> Option<u32> {
        let t = &mut self.terminal;
        let client = t.client.as_ref()?;
        t.group_of(tab)?;
        t.next_request = t.next_request.wrapping_add(1);
        let id = t.next_request;
        t.requests.push((id, tab, Request::Plugin));
        client.send(&ToHelper::Output {
            tab,
            id,
            start: 0,
            end: u64::MAX,
        });
        Some(id)
    }

    /// 编号是 `tab` 的终端是否已经交给辅助进程。
    pub(in crate::app) fn plugin_terminal_spawned(&self, tab: u16) -> bool {
        self.terminal.group_of(tab).is_some()
    }
}
