//! 告知进程本窗口的工作区：`winc/workspaceChanged` 与工作区所在主机的 `winc/connectionChanged`。

use std::path::Path;

use winc_backend::Target;
use winc_backend::remote;

use super::place::place;
use super::*;

/// 工作区所在主机的连接状况。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Link {
    /// 连接可用。
    Connected,
    /// 有请求在等待而对端久无动静。
    Stalled,
    /// 连接已中断或尚未重新建立。
    Lost,
}

impl Link {
    /// 主机 `target` 现在的连接状况。
    pub(super) fn of(target: &Target) -> Self {
        if !remote::is_connected(target) {
            Self::Lost
        } else if remote::is_stalled(target) {
            Self::Stalled
        } else {
            Self::Connected
        }
    }

    /// 协议中的名称。
    fn name(self) -> &'static str {
        match self {
            Self::Connected => "connected",
            Self::Stalled => "stalled",
            Self::Lost => "lost",
        }
    }
}

/// 主机 `target` 的连接状况为 `link` 的 `winc/connectionChanged` 通知。
pub(super) fn connection_changed(target: &Target, link: Link) -> String {
    let params = Json::object([
        ("host", Json::String(target.as_str().to_owned())),
        ("state", Json::String(link.name().to_owned())),
    ]);
    messages::notification("winc/connectionChanged", params)
}

impl CodeProcesses {
    /// 首次启动时由初始化消息传递当前工作区。
    pub(super) fn begin(&mut self, root: Option<&Path>, plugin: &str, process: Process) {
        if self.running.is_empty() {
            self.workspace = root.map(Path::to_path_buf);
            self.connection = root.and_then(winc_backend::locate).map(|at| {
                let link = Link::of(&at.target);
                (at.target, link)
            });
        }
        self.running.insert(plugin.to_owned(), process);
    }
}

impl App {
    /// 工作区换了目录，或工作区所在主机的连接状况变了时，通知启动中和运行中的进程。
    ///
    /// 换到的主机连接正常时只发 `winc/workspaceChanged`，其余变化另发 `winc/connectionChanged`。
    /// 窗口中没有代码插件进程的记录时立即返回。
    pub(in crate::app) fn code_watch_host(&mut self) {
        let Some(plugins) = self.plugins.as_mut() else {
            return;
        };
        if !plugins
            .code
            .running
            .values()
            .any(|p| matches!(p.phase, Phase::Starting | Phase::Running))
        {
            return;
        }
        let code = &mut plugins.code;
        let root = self.editor.root();
        let mut bodies = Vec::new();
        let moved = code.workspace.as_deref() != root;
        if moved {
            code.workspace = root.map(Path::to_path_buf);
            bodies.push(messages::notification("winc/workspaceChanged", place(root)));
        }
        let target = match (&code.connection, moved) {
            (Some((target, _)), false) => Some(target.clone()),
            (None, false) => None,
            (_, true) => root.and_then(winc_backend::locate).map(|at| at.target),
        };
        let state = target.map(|target| {
            let link = Link::of(&target);
            (target, link)
        });
        if state != code.connection {
            let same = matches!((&state, &code.connection), (Some((new, _)), Some((old, _))) if new == old);
            if let Some((target, link)) = &state
                && (same || *link != Link::Connected)
            {
                bodies.push(connection_changed(target, *link));
            }
            code.connection = state;
        }
        if bodies.is_empty() {
            return;
        }
        let now = Instant::now();
        let live = (code.running.values_mut())
            .filter(|process| matches!(process.phase, Phase::Starting | Phase::Running));
        for process in live {
            for body in &bodies {
                process.send(body.clone(), now);
            }
        }
    }
}
