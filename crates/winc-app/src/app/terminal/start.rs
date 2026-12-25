//! 新终端的启动目录：打开的目录，没有打开目录时按设置（`terminal.startFolder`）。

use std::path::{Path, PathBuf};

use super::*;

impl App {
    /// 从终端启动时沿用进程环境。图形界面启动时由登录 shell 提供 SSH 代理套接字。
    pub(super) fn waiting_for_agent(&self) -> bool {
        cfg!(unix)
            && !self.format.formatter.is_ready()
            && !winc_editor::shell::started_from_terminal()
    }

    /// 在远端主机的主目录 `home`（虚拟路径）新建终端标签，不打开目录。
    pub(in crate::app) fn new_terminal_on_host(&mut self, home: &Path) {
        self.new_terminal_tab_in(os_bytes(home.as_os_str()));
    }

    /// 这一批待启动的终端使用的远端主机。
    fn terminal_hosts(&self) -> impl Iterator<Item = winc_backend::Target> + '_ {
        let cwd = self.terminal_cwd();
        self.terminal.want.iter().filter_map(move |want| {
            let dir = if want.is_empty() { &cwd } else { want };
            Some(winc_backend::locate(&helper::bytes_path(dir))?.target)
        })
    }

    /// 远端连接建立后才打开集成时，补写脚本并在完成后唤醒等待的窗口。
    pub(super) fn prepare_terminal_scripts(&self) {
        for host in self.terminal_hosts() {
            let proxy = self.link.proxy.clone();
            crate::app::remote::prepare_scripts(&host, move || {
                if let Some(proxy) = &proxy {
                    let _ = proxy.send_event(UserEvent::RemoteShells);
                }
            });
        }
    }

    /// 返回待建标签中还在准备脚本或 shell 列表的主机。
    pub(crate) fn terminal_awaited_host(&self) -> Option<winc_backend::Target> {
        self.terminal_hosts()
            .find(crate::app::remote::shell_pending)
    }

    /// 按当前项目文件（`.winc-project`）中的 `terminals` 配置自动新建终端，返回是否新建了。
    ///
    /// 终端模块未启用、当前没有项目文件、项目没有配置终端，或配置的终端都已经开着（或等着
    /// 建）时不新建：已有标签（恢复的现场或之前打开的）里没有的才补开，写明了名字的按名字
    /// 判断，没写名字的按工作目录判断。还没有标签时面板收起的一并展开，但不抢走当前输入
    /// 焦点。终端在各配置的目录中启动，名字写进标签。
    pub(in crate::app) fn open_project_terminals(&mut self) -> bool {
        if !self.terminal_enabled() || self.terminal.crashed {
            return false;
        }
        let Some(file) = (self.editor.workspace.as_ref())
            .and_then(|workspace| workspace.project().map(Path::to_path_buf))
        else {
            return false;
        };
        let Ok(project) = self.project_of(&file) else {
            return false;
        };
        if project.terminals.is_empty() {
            return false;
        }
        let t = &self.terminal;
        let opened_names: Vec<&str> = (t.all_tabs().flat_map(TermTab::panes))
            .map(|tab| tab.name.as_str())
            .chain(t.want_names.iter().map(String::as_str))
            .filter(|name| !name.is_empty())
            .collect();
        let opened_dirs: Vec<&[u8]> = (t.all_tabs().flat_map(TermTab::panes))
            .filter(|tab| tab.name.is_empty())
            .map(|tab| tab.cwd.as_slice())
            .chain(
                (t.want.iter().enumerate())
                    .filter(|(i, _)| t.want_names.get(*i).is_none_or(|name| name.is_empty()))
                    .map(|(_, dir)| dir.as_slice()),
            )
            .filter(|dir| !dir.is_empty())
            .collect();
        let missing: Vec<(Vec<u8>, String)> = (project.terminals.iter())
            .filter_map(|terminal| {
                let dir = os_bytes(terminal.path.as_os_str());
                let opened = match terminal.name.as_deref() {
                    Some(name) => opened_names.contains(&name),
                    None => opened_dirs.contains(&dir.as_slice()),
                };
                (!opened).then(|| (dir, terminal.name.clone().unwrap_or_default()))
            })
            .collect();
        if missing.is_empty() {
            return false;
        }
        let fresh = self.terminal.tab_count() == 0 && self.terminal.want.is_empty();
        let group = if fresh {
            self.hide_aux_tab(Dock::Primary);
            let group = self.ensure_terminal_panel_group();
            self.blur_terminal_tab();
            self.rotate_terminal_group(group);
            self.reveal_terminal_dock(Dock::Primary);
            self.set_terminal_open(true);
            if self.terminal.height <= 0.0 {
                self.terminal.height = DEFAULT_HEIGHT;
            }
            group
        } else {
            self.terminal.group_at
        };
        let count = missing.len();
        let dirs: Vec<Vec<u8>> = missing.iter().map(|(dir, _)| dir.clone()).collect();
        let names: Vec<String> = missing.into_iter().map(|(_, name)| name).collect();
        let t = &mut self.terminal;
        let base = t.want.len();
        t.want_names.resize(base, String::new());
        t.want_shells.resize(base, None);
        t.want_groups.resize(base, t.group_at);
        t.want_into.resize(base, None);
        t.want_editor.resize(base, None);
        t.want_outputs.resize(base, String::new());
        t.want.extend(dirs);
        t.want_names.extend(names);
        t.want_shells.resize(base + count, None);
        t.want_groups.resize(base + count, group);
        t.want_into.resize(base + count, None);
        t.want_editor.resize(base + count, None);
        t.want_outputs.resize(base + count, String::new());
        if fresh {
            t.want_active = Some(0);
        }
        self.start_terminal();
        self.relayout();
        self.request_redraw();
        true
    }

    /// 是否开着终端，且都没有输入过内容、没有运行配置。
    pub(in crate::app) fn terminals_untouched(&self) -> bool {
        let t = &self.terminal;
        let mut panes = t.all_tabs().flat_map(TermTab::panes);
        t.tab_count() > 0 && panes.all(|tab| !tab.typed && tab.run.is_none())
    }

    /// 打开的目录。没有打开目录时为空，表示用户主目录（辅助进程按空路径处理）。
    pub(super) fn terminal_cwd(&self) -> Vec<u8> {
        self.editor
            .root()
            .map(|root| os_bytes(root.as_os_str()))
            .unwrap_or_default()
    }

    /// 没有指定目录的新终端从哪里启动：有工作区时取当前活动编辑器文件所属的工作区目录
    /// （取不到时回退到打开的主目录）；没有打开目录时是设置中的启动目录。设置为空、写法不符
    /// 或目录不存在时为空，从用户主目录启动。
    pub(super) fn terminal_start_dir(&self) -> Vec<u8> {
        if let Some(workspace) = &self.editor.workspace {
            let folder = self
                .editor
                .active()
                .and_then(|doc| self.document_file_target(doc.id))
                .and_then(|path| workspace.folder_of(path))
                .unwrap_or(&workspace.root);
            return os_bytes(folder.as_os_str());
        }
        let home = crate::app::workspace::picker::home_dir();
        (self.config.terminal_start_folder.as_deref())
            .and_then(|text| start_folder(text, home.as_deref()))
            .filter(|dir| winc_backend::fs::is_dir(dir))
            .map(|dir| os_bytes(dir.as_os_str()))
            .unwrap_or_default()
    }
}

/// 展开设置中的启动目录 `text`：`~` 和 `~/` 开头的路径相对于用户主目录 `home`（Windows 上也接受
/// `~\`），其余须是绝对路径。写法不符或需要主目录而 `home` 为 `None` 时返回 `None`。
fn start_folder(text: &str, home: Option<&Path>) -> Option<PathBuf> {
    let text = text.trim();
    if let Some(rest) = text.strip_prefix('~') {
        let separator = |c: char| c == '/' || (cfg!(windows) && c == '\\');
        if !rest.is_empty() && !rest.starts_with(separator) {
            return None;
        }
        let rest = rest.trim_start_matches(separator);
        return home.map(|home| match rest.is_empty() {
            true => home.to_path_buf(),
            false => home.join(rest),
        });
    }
    let path = PathBuf::from(text);
    path.is_absolute().then_some(path)
}
