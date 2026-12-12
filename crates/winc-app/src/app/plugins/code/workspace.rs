//! 告知进程本窗口的工作区：`winc/workspaceChanged` 与工作区所在主机的 `winc/connectionChanged`。

use std::path::Path;

use winc_backend::Target;
use winc_backend::remote;

use super::place::place;
use super::*;

/// 工作区切换时替换整份记录，旧请求不能跨越目录切换。
#[derive(Debug, Default, Clone)]
pub(super) struct Workspace(Option<Arc<std::sync::Mutex<Arc<Location>>>>);

#[derive(Debug, Default)]
struct Location {
    root: Option<PathBuf>,
    target: Option<Target>,
}

/// 读取线程收到消息时的工作区与连接。
#[derive(Debug, Default)]
pub(super) struct Receipt {
    location: Arc<Location>,
    session: Option<remote::Session>,
}

impl Workspace {
    fn change(&mut self, root: Option<&Path>) {
        let location = Location {
            root: root.map(Path::to_owned),
            target: root.and_then(winc_backend::locate).map(|at| at.target),
        };
        let location = Arc::new(location);
        if let Some(current) = &self.0 {
            *current
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = location;
        } else {
            self.0 = Some(Arc::new(std::sync::Mutex::new(location)));
        }
    }

    pub(super) fn capture(&self) -> Receipt {
        let Some(current) = &self.0 else {
            return Receipt::default();
        };
        let location = current
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let session = location.target.as_ref().and_then(remote::Session::capture);
        Receipt { location, session }
    }
}

impl Receipt {
    pub(super) fn current(&self, code: &CodeProcesses, root: Option<&Path>) -> bool {
        self.location.root.as_deref() == root
            && code.source.0.as_ref().is_some_and(|current| {
                Arc::ptr_eq(
                    &self.location,
                    &current
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner),
                )
            })
    }

    pub(super) fn session(&self, path: &Path) -> Result<Option<remote::Session>, (i32, String)> {
        let Some(at) = winc_backend::locate(path) else {
            return Ok(None);
        };
        self.session
            .as_ref()
            .filter(|s| self.location.target.as_ref() == Some(&at.target) && s.current())
            .cloned()
            .map(Some)
            .ok_or_else(host::lost)
    }
}

/// 工作区所在主机的连接状况。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Link {
    /// 连接可用。
    Connected(u64),
    /// 有请求在等待而对端久无动静。
    Stalled(u64),
    /// 连接已中断或尚未重新建立。
    Lost,
}

impl Link {
    /// 主机 `target` 现在的连接状况。
    pub(super) fn of(target: &Target) -> Self {
        match remote::connection_state(target) {
            None => Self::Lost,
            Some((id, true)) => Self::Stalled(id),
            Some((id, false)) => Self::Connected(id),
        }
    }

    /// 协议中的名称。
    fn name(self) -> &'static str {
        match self {
            Self::Connected(_) => "connected",
            Self::Stalled(_) => "stalled",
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
            self.source.change(root);
            self.connection_epoch = remote::connection_epoch();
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
            code.source.change(root);
            bodies.push(messages::notification("winc/workspaceChanged", place(root)));
        }
        if !moved && code.connection.is_none() {
            return;
        }
        let epoch = remote::connection_epoch();
        if !moved && code.connection_epoch == epoch {
            return;
        }
        code.connection_epoch = epoch;
        let previous = code.connection.take();
        let target = if moved {
            root.and_then(winc_backend::locate).map(|at| at.target)
        } else {
            previous.as_ref().map(|(target, _)| target.clone())
        };
        if let Some(target) = target {
            let link = Link::of(&target);
            let old = previous.as_ref().filter(|(host, _)| *host == target);
            if old.is_some_and(|(_, state)| *state != link)
                || old.is_none() && !matches!(link, Link::Connected(_))
            {
                bodies.push(connection_changed(&target, link));
            }
            code.connection = Some((target, link));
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
