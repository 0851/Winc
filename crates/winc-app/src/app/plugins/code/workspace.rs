//! 告知进程本窗口的工作区：`winc/workspaceChanged`、附加目录的 `winc/foldersChanged` 与工作区
//! 所在主机的 `winc/connectionChanged`。

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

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
    revoked: AtomicBool,
}

/// 读取线程收到消息时的工作区与连接。
#[derive(Debug, Default, Clone)]
pub(super) struct Receipt {
    location: Arc<Location>,
    /// 本机操作不持有远端连接。
    pub(super) session: Option<remote::Session>,
}

impl Workspace {
    fn change(&mut self, root: Option<&Path>) {
        let location = Location {
            root: root.map(Path::to_owned),
            target: root.and_then(winc_backend::locate).map(|at| at.target),
            revoked: AtomicBool::new(false),
        };
        let location = Arc::new(location);
        if let Some(current) = &self.0 {
            let mut current = current
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            current.revoked.store(true, Ordering::Release);
            *current = location;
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

    /// 本机操作只依赖工作区，远端操作还须固定收到请求时的连接。
    ///
    /// # Errors
    ///
    /// 工作区已切换、目标不符或连接失效时拒绝访问。
    pub(super) fn bind(&self, path: Option<&Path>) -> Result<Self, (i32, String)> {
        let session = if let Some(at) = path.and_then(winc_backend::locate) {
            if self.location.target.as_ref() != Some(&at.target) || self.session.is_none() {
                return Err(host::lost());
            }
            self.session.clone()
        } else {
            None
        };
        let bound = Self {
            location: self.location.clone(),
            session,
        };
        bound.valid().then_some(bound).ok_or_else(host::lost)
    }

    /// 目录切换后即使重新打开原路径也不能恢复旧请求的权限。
    pub(super) fn valid(&self) -> bool {
        self.workspace_valid() && self.session.as_ref().is_none_or(remote::Session::current)
    }

    /// 已完成的快照可在原工作区内通过新的连接保存。
    pub(super) fn workspace_valid(&self) -> bool {
        !self.location.revoked.load(Ordering::Acquire)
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

/// 附加目录 `folders` 的位置，按添加的顺序排列。
pub(super) fn folder_list(folders: &[PathBuf]) -> Json {
    Json::Array(folders.iter().map(|folder| place(Some(folder))).collect())
}

impl CodeProcesses {
    /// 首次启动时由初始化消息传递当前工作区。
    pub(super) fn begin(
        &mut self,
        (root, folders): (Option<&Path>, Vec<PathBuf>),
        plugin: &str,
        process: Process,
    ) {
        if self.running.is_empty() {
            self.folders = folders;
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
    /// 工作区换了目录，附加的目录变了，或工作区所在主机的连接状况变了时，通知启动中和运行中的
    /// 进程。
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
            code.source.change(root);
            code.workspace = root.map(Path::to_path_buf);
            for process in code.running.values_mut() {
                for job in &process.jobs {
                    job.cancel.cancel();
                }
                process.transfers = host::Transfers::default();
            }
            bodies.push(messages::notification("winc/workspaceChanged", place(root)));
        }
        let folders = (self.editor.workspace.as_ref()).map_or(&[][..], |ws| ws.extra_folders());
        if code.folders != folders {
            code.folders = folders.to_vec();
            let params = Json::object([("folders", folder_list(folders))]);
            bodies.push(messages::notification("winc/foldersChanged", params));
        }
        let epoch = remote::connection_epoch();
        if moved || code.connection.is_some() && code.connection_epoch != epoch {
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
        }
        if moved {
            self.code_forget_problems();
        }
        if bodies.is_empty() {
            return;
        }
        let Some(plugins) = self.plugins.as_mut() else {
            return;
        };
        let now = Instant::now();
        let live = (plugins.code.running.values_mut())
            .filter(|process| matches!(process.phase, Phase::Starting | Phase::Running));
        for process in live {
            for body in &bodies {
                process.send(body.clone(), now);
            }
        }
    }
}
