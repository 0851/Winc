//! 内置语言服务器的安装提示、终端任务和安装后的重新查找。

use std::path::{Path, PathBuf};

use winc_config::RunConfig;
use winc_config::plugin::Platform;
use winc_editor::format::{Formatter, LspInstall, ToolPlace};
use winc_i18n::t;
use winc_lsp::Server;

use super::Background;
use crate::app::plugins::program_platform;
use crate::app::terminal::run::RunEntry;
use crate::app::{App, NoticeAction, NoticeKind, UserEvent};
use crate::layout::Setting;

/// 内置语言服务器的安装方式、执行目录和目标平台。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Install {
    pub(super) recipe: LspInstall,
    dir: PathBuf,
    platform: Platform,
}

impl Install {
    /// 在后台查找安装工具。
    /// 在用户主目录运行，避免加载项目内的工具配置。
    pub(super) fn find(
        formatter: &Formatter,
        root: &Path,
        language: &str,
        command: Option<&str>,
    ) -> Option<Box<Self>> {
        let platform = program_platform(Some(root))?;
        let recipe = formatter.lsp_install(root, language, command, platform)?;
        let place = ToolPlace::of(root);
        let dir = if recipe.available {
            place.home_dir(root)?
        } else {
            root.to_path_buf()
        };
        if !ToolPlace::of(&dir).same(&place) {
            return None;
        }
        Some(Box::new(Self {
            recipe,
            dir,
            platform,
        }))
    }

    pub(crate) fn on_host(&self, path: &Path) -> bool {
        ToolPlace::of(&self.dir).same(&ToolPlace::of(path))
    }

    fn detail(&self) -> String {
        let command = self.recipe.command;
        let mut detail = if ToolPlace::of(&self.dir) == ToolPlace::Local {
            command.to_owned()
        } else {
            let dir = winc_editor::display_path(&self.dir, None);
            format!("{dir}\n{command}")
        };
        if let Some(note) = self.recipe.note() {
            detail.push('\n');
            detail.push_str(note);
        }
        detail
    }

    pub(super) fn instructions(&self) -> String {
        t!(
            "lsp-install-requires",
            tool = self.recipe.via,
            command = self.recipe.command
        )
    }

    fn label(&self) -> String {
        t!("lsp-install-server", server = self.recipe.server.name)
    }

    fn action(self: Box<Self>, enable_terminal: bool) -> NoticeAction {
        let label = if enable_terminal {
            t!(
                "lsp-install-enable-terminal",
                server = self.recipe.server.name
            )
        } else {
            self.label()
        };
        NoticeAction::InstallLsp {
            install: self,
            label,
            enable_terminal,
        }
    }
}

/// 安装命令成功退出后在原主机上查找服务器的结果。
#[derive(Debug)]
pub struct Installed {
    server: &'static Server,
    place: ToolPlace,
    found: bool,
}

impl App {
    /// 各窗口共用按服务器和主机区分的安装提示记录。
    fn first_lsp_install_offer(&self, install: &Install) -> bool {
        let server = install.recipe.server.name;
        let mut asked = self.link.shared.lsp_asked.borrow_mut();
        let record = match ToolPlace::of(&install.dir) {
            ToolPlace::Local => format!("install:{server}:local"),
            ToolPlace::Remote(target) => format!("install:{server}:ssh:{}", target.as_str()),
            ToolPlace::Wsl(distro) => {
                let record = format!("install:{server}:wsl:{distro}");
                if asked.contains(&record)
                    || asked.iter().any(|old| old.eq_ignore_ascii_case(&record))
                {
                    return false;
                }
                record
            }
        };
        asked.insert(record)
    }

    pub(super) fn offer_missing_lsp(&mut self, id: winc_editor::DocumentId) {
        let Some(probe) = self.lsp.probes.get(&id) else {
            return;
        };
        if probe.keys().next().is_some() || self.ignored_lsp_path(&probe.path) {
            return;
        }
        if let Some((error, install)) = probe
            .servers
            .iter()
            .filter_map(|found| Some((found.server.as_ref().err()?, found.install.as_ref()?)))
            .min_by_key(|(_, install)| !install.recipe.available)
            && self.first_lsp_install_offer(install)
        {
            self.post_lsp_install(NoticeKind::Info, error.clone(), install.clone());
        }
    }

    pub(super) fn notify_lsp_install(&mut self, error: String, install: Box<Install>) {
        self.post_lsp_install(NoticeKind::Error, error, install);
    }

    fn post_lsp_install(&mut self, kind: NoticeKind, message: String, install: Box<Install>) {
        let (detail, action) = if install.recipe.available {
            let detail = install.detail();
            (detail, Some(install.action(!self.terminal_enabled())))
        } else {
            (install.instructions(), None)
        };
        self.notify_optional(kind, message, Some(detail), action);
    }

    pub(super) fn close_lsp_installs(&mut self, matches: impl Fn(&Install) -> bool) {
        let ids: Vec<_> = self
            .notices
            .cards()
            .iter()
            .filter_map(|card| match &card.action {
                Some(NoticeAction::InstallLsp { install, .. }) if matches(install) => Some(card.id),
                _ => None,
            })
            .collect();
        for id in ids {
            self.close_notice(id);
        }
    }

    /// 提示历史中的操作只对仍缺少该服务器的文档有效。
    pub(in crate::app) fn install_offered_lsp(&mut self, install: Install, enable_terminal: bool) {
        if self.lsp_enabled()
            && self.lsp.probes.values().any(|probe| {
                !self.lsp_off(probe.language)
                    && probe
                        .servers
                        .iter()
                        .any(|found| found.install.as_deref() == Some(&install))
            })
        {
            self.install_lsp(install, enable_terminal);
        }
    }

    /// 在独立设置窗口中把安装交给编辑窗口，避免在设置窗口自己的终端中执行。
    pub(super) fn install_from_settings(&mut self, install: Install) {
        let enable_terminal = !self.terminal_enabled();
        if self.is_settings_window() {
            if let Some(settings) = self.link.key {
                self.link.shared.request(crate::winc::Request::InstallLsp {
                    settings,
                    editor: self.settings.lsp_context.as_ref().map(|(key, _)| *key),
                    install: Box::new(install),
                    enable_terminal,
                });
            }
            return;
        }
        self.close_settings();
        self.install_lsp(install, enable_terminal);
    }

    pub(crate) fn install_lsp(&mut self, install: Install, enable_terminal: bool) {
        if !self.lsp_enabled() || !install.recipe.available {
            return;
        }
        if program_platform(Some(&install.dir)) != Some(install.platform) {
            self.notify(NoticeKind::Error, t!("lsp-host-unavailable"));
            return;
        }
        if !self.terminal_enabled() {
            if !enable_terminal {
                self.notify_detailed(
                    NoticeKind::Info,
                    t!("terminal-module-disabled"),
                    install.detail(),
                    Box::new(install).action(true),
                );
                return;
            }
            self.settings_toggle(Setting::TerminalModule);
        }
        self.close_lsp_installs(|offered| offered == &install);
        let Some(index) = winc_lsp::SERVERS
            .iter()
            .position(|s| s == install.recipe.server)
            .and_then(|i| u8::try_from(i).ok())
        else {
            return;
        };
        let mut words = install.recipe.command.split_ascii_whitespace();
        let Some(command) = words.next() else { return };
        let config = RunConfig {
            name: install.label(),
            command: command.to_owned(),
            args: words.map(str::to_owned).collect(),
            cwd: None,
            env: Vec::new(),
        };
        self.start_run(RunEntry {
            folder: install.dir,
            config,
            detected: false,
            plugin: None,
            install: Some(index),
        });
    }

    /// 安装命令正常退出后重新查询原主机。
    /// 发起安装的文档已关闭时仍查询。
    pub(in crate::app) fn recheck_lsp_install(&mut self, index: u8, dir: PathBuf) {
        let Some(server) = winc_lsp::SERVERS.get(usize::from(index)) else {
            return;
        };
        let Some(proxy) = self.link.proxy.clone() else {
            return;
        };
        let shell = self.format.formatter.shell().clone();
        winc_editor::background::spawn_blocking(move || {
            let found = shell
                .lsp_program(server.languages[0], &dir, Some(&server.command_line()), &[])
                .is_ok();
            let result = Installed {
                server,
                place: ToolPlace::of(&dir),
                found,
            };
            let _ = proxy.send_event(UserEvent::LspTask(Box::new(Background::Installed(result))));
        });
    }

    pub(super) fn lsp_installed(&mut self, result: Installed) {
        if !self.lsp_enabled() {
            return;
        }
        if !result.found {
            self.notify(
                NoticeKind::Warning,
                t!("lsp-install-path", server = result.server.name),
            );
            return;
        }
        self.format.formatter.forget_tools();
        self.reset_lsp_settings();
        // 沿用打开文档时的确认流程，安装不授予项目权限。
        let ids: Vec<_> = self
            .lsp
            .probes
            .iter()
            .filter_map(|(&id, probe)| {
                let matches = probe.servers.iter().any(|found| {
                    found.install.as_ref().is_some_and(|install| {
                        install.recipe.server == result.server
                            || probe.configured.is_none()
                                && result.server.auto
                                && result.server.languages.contains(&probe.language)
                    })
                });
                (matches && result.place.same(&ToolPlace::of(&probe.path))).then_some(id)
            })
            .collect();
        for id in ids {
            self.lsp.probes.remove(&id);
            self.probe_lsp(id, false);
        }
        self.request_redraw();
    }
}

#[cfg(test)]
#[test]
fn standalone_settings_routes_install_to_its_editor_window() {
    use crate::winc::{Request, Winc};

    let blank = || {
        App::for_test(
            winc_editor::Editor::default(),
            winc_config::Config::default(),
        )
    };
    let mut winc = Winc::new(None, None);
    let editor = winc.add_detached(blank());
    let settings = winc.add_detached(blank());
    let app = winc.app(settings);
    app.window.settings_only = true;
    app.settings.open = true;
    app.config.lsp_enabled = Some(true);
    app.config.terminal_enabled = Some(false);
    let dir = std::env::temp_dir();
    app.set_lsp_settings_context(Some((editor, dir.clone())));
    let install = Install {
        recipe: LspInstall {
            server: winc_lsp::servers_for("go").next().unwrap(),
            via: "true",
            command: "true",
            available: true,
        },
        platform: program_platform(Some(&dir)).unwrap(),
        dir,
    };
    app.install_from_settings(install.clone());
    assert!(!app.window.hidden);
    assert!(app.terminal.queued_run_configs().is_empty());
    let (requests, _) = winc.settle_for_test();
    assert!(requests.contains(&Request::InstallLsp {
        settings,
        editor: Some(editor),
        install: Box::new(install),
        enable_terminal: true,
    }));
}
