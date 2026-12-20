//! 调试时在终端中运行的命令：开始调试之前的构建，和调试适配器请求启动的程序。

use std::path::Path;

use winc_config::RunConfig;

use super::script::program_word;
use super::{RunEntry, launch_kind, remote};
use crate::app::App;
use crate::app::terminal::helper::{Integration, default_shell_applies, launch, os_bytes};

/// 返回在目录 `folder` 中运行 `config` 的临时配置，不写入配置文件。
fn entry(folder: &Path, config: RunConfig) -> RunEntry {
    RunEntry {
        folder: folder.to_path_buf(),
        config,
        detected: false,
        install: None,
        plugin: None,
        debug: true,
    }
}

impl App {
    /// 在终端中运行命令行 `command`，标签名为 `name`，工作目录为 `folder`。
    pub(in crate::app) fn run_debug_build(&mut self, folder: &Path, name: String, command: String) {
        let config = RunConfig {
            name,
            command,
            args: Vec::new(),
            cwd: None,
            env: Vec::new(),
        };
        self.start_run(entry(folder, config));
    }

    /// 在项目 `folder` 所在主机的终端中启动被调试的程序：`args` 的第一项是程序，`cwd` 是工作目录，
    /// 写法与运行配置中的相同。
    pub(in crate::app) fn run_debuggee(
        &mut self,
        folder: &Path,
        name: String,
        args: &[String],
        cwd: String,
        env: Vec<(String, String)>,
    ) {
        let Some((program, args)) = args.split_first() else {
            return;
        };
        let shell = self.config.terminal_shell.as_deref();
        let kind = remote::host_kind(folder).unwrap_or_else(|| {
            let windows = cfg!(windows);
            let dir = os_bytes(folder.join(&cwd).as_os_str());
            let shell = shell.filter(|_| default_shell_applies(&dir, windows));
            launch_kind(&launch(shell, dir, windows, Integration::Off), windows)
        });
        let config = RunConfig {
            name,
            command: program_word(program, kind),
            args: args.to_vec(),
            cwd: Some(cwd),
            env,
        };
        self.start_run(entry(folder, config));
    }

    /// 停止在 `folder` 中运行的名为 `name` 的命令，标签保留，还在等待启动时不再启动。
    pub(in crate::app) fn stop_run_tab(&mut self, folder: &Path, name: &str) {
        let config = RunConfig {
            name: name.to_owned(),
            command: String::new(),
            args: Vec::new(),
            cwd: None,
            env: Vec::new(),
        };
        let entry = entry(folder, config);
        (self.terminal.run_queue).retain(|start| !start.entry.matches(&entry));
        self.stop_config(&entry);
    }

    /// 终端标签 `id` 是在 `folder` 中运行的名为 `name` 的命令，且不是用户停止的。
    pub(in crate::app) fn is_run_tab(&mut self, id: u16, folder: &Path, name: &str) -> bool {
        let tab = self.terminal.by_id(id).filter(|tab| !tab.rerun);
        (tab.and_then(|tab| tab.run.as_ref()))
            .is_some_and(|run| run.debug && run.folder == folder && run.config.name == name)
    }
}
