//! 各台远端主机的设置（`remote.hosts`）在本进程中的副本：启动、改动配置时登记，供不持有配置的
//! 一方（连接、终端、在远端启动的工具）按主机取用。

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use winc_backend::Target;
use winc_backend::remote;
use winc_config::{Config, RemoteHost};

use crate::app::App;

/// 各台主机的设置，由 [`install`] 登记。
static HOSTS: Mutex<Option<HashMap<Target, RemoteHost>>> = Mutex::new(None);

/// 按配置 `config` 登记各台主机的设置，此前的登记全部替换。
///
/// 环境变量另外登记到连接层（见 `winc_backend::remote::set_envs`），由在远端启动工具和终端的
/// 一方取用。键不是有效连接目标的主机在读入配置时已报告并略过。
pub(crate) fn install(config: &Config) {
    let hosts: HashMap<Target, RemoteHost> = (config.remote_hosts.iter())
        .filter_map(|(host, settings)| Some((Target::new(host)?, settings.clone())))
        .collect();
    let envs = (hosts.iter()).map(|(target, settings)| {
        let env = (settings.env.iter()).map(|(k, v)| (k.clone(), v.clone()));
        (target.clone(), env.collect())
    });
    remote::set_envs(envs);
    *HOSTS.lock().unwrap_or_else(PoisonError::into_inner) = Some(hosts);
}

/// 返回为主机 `target` 登记的设置中的一项，没有登记时返回 `None`。
fn setting<T>(target: &Target, item: impl FnOnce(&RemoteHost) -> Option<T>) -> Option<T> {
    let hosts = HOSTS.lock().unwrap_or_else(PoisonError::into_inner);
    item(hosts.as_ref()?.get(target)?)
}

/// 返回为主机 `target` 设置的终端默认 shell，没有设置时返回 `None`。
pub(crate) fn shell(target: &Target) -> Option<String> {
    setting(target, |host| host.shell.clone())
}

/// 返回为主机 `target` 设置的服务程序安装目录，没有设置时返回 `None`。
pub(crate) fn server_dir(target: &Target) -> Option<String> {
    setting(target, |host| host.server_dir.clone())
}

impl App {
    /// 返回打开的目录（没有时为当前文件所在的目录）所在的远端主机，在本机时返回 `None`。按主机
    /// 选用的命令（见 [`Config::lsp_command`]）以它为准。
    pub(in crate::app) fn workspace_host(&self) -> Option<Target> {
        let active = || self.editor.active()?.path.as_deref()?.parent();
        let dir = self.editor.root().or_else(active).or_else(|| {
            self.settings
                .lsp_context
                .as_ref()
                .map(|(_, dir)| dir.as_path())
        })?;
        winc_backend::locate(dir).map(|at| at.target)
    }

    /// 返回 `language` 在打开的目录所在主机上的服务器命令：主机的设置优先于全局的设置。
    pub(in crate::app) fn lsp_commands_for(
        &self,
        language: &str,
    ) -> Option<&Vec<winc_config::LspCommand>> {
        let host = self.workspace_host();
        self.config
            .lsp_command(language, host.as_ref().map(Target::as_str))
    }
}
