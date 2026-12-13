//! 内置语言服务器的安装提示、终端任务和安装后的重新查找。

use std::path::{Path, PathBuf};

use winc_config::RunConfig;
use winc_config::plugin::Platform;
use winc_editor::format::{Formatter, LspInstall, ToolPlace};
use winc_editor::shell::{Shell, VersionCheck};
use winc_i18n::t;
use winc_lsp::Server;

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
        let dir = if recipe.available() {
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
        if ToolPlace::of(&self.dir) == ToolPlace::Local {
            return command.to_owned();
        }
        let dir = winc_editor::display_path(&self.dir, None);
        format!("{dir}\n{command}")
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
    pub(crate) found: bool,
}

impl Installed {
    fn check(shell: &Shell, server: &'static Server, dir: &Path) -> Self {
        let check = shell.check_lsp(server.languages[0], dir, Some(&server.command_line()));
        Self {
            server,
            place: ToolPlace::of(dir),
            found: check.program.is_ok() && !matches!(check.version, VersionCheck::Failed(_)),
        }
    }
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
        if probe.keys().next().is_some() || self.excluded_lsp_path(&probe.path) {
            return;
        }
        if let Some((error, install)) = probe
            .servers
            .iter()
            .filter_map(|found| Some((found.server.as_ref().err()?, found.install.as_ref()?)))
            .min_by_key(|(_, install)| !install.recipe.available())
            && self.first_lsp_install_offer(install)
        {
            self.post_lsp_install(NoticeKind::Info, error.clone(), install.clone());
        }
    }

    pub(super) fn notify_lsp_install(&mut self, error: String, install: Box<Install>) {
        self.post_lsp_install(NoticeKind::Error, error, install);
    }

    fn post_lsp_install(&mut self, kind: NoticeKind, message: String, install: Box<Install>) {
        let (detail, action) = if install.recipe.available() {
            let detail = install.detail();
            (detail, Some(install.action(!self.terminal_enabled())))
        } else {
            (install.recipe.instructions(), None)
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
        if self.lsp.probes.values().any(|probe| {
            self.current_lsp_probe(probe)
                && probe
                    .servers
                    .iter()
                    .any(|found| found.install.as_deref() == Some(&install))
        }) {
            self.install_lsp(install, enable_terminal);
        }
    }

    /// 在独立设置窗口中把安装交给编辑窗口，避免在设置窗口自己的终端中执行。
    pub(super) fn install_from_settings(&mut self, install: Install) {
        let enable_terminal = !self.terminal_enabled();
        if self.is_settings_window() {
            self.request_lsp_from_settings(crate::winc::LspSettingsAction::Install(
                Box::new(install),
                enable_terminal,
            ));
            return;
        }
        self.close_settings();
        self.install_lsp(install, enable_terminal);
    }

    pub(crate) fn install_lsp(&mut self, install: Install, enable_terminal: bool) {
        if !self.lsp_enabled() || !install.recipe.available() {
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
            let _ = proxy.send_event(UserEvent::LspInstallChecked(Installed::check(
                &shell, server, &dir,
            )));
        });
    }

    pub(crate) fn lsp_installed(&mut self, result: &Installed) {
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
        let settings = result.place.same(&ToolPlace::of(&self.lsp_settings_dir()));
        // 沿用打开文档时的确认流程，安装不授予项目权限。
        let ids: Vec<_> = self
            .lsp
            .probes
            .iter()
            .filter_map(|(&id, probe)| {
                if !result.place.same(&ToolPlace::of(&probe.path)) {
                    return None;
                }
                let matches = probe.servers.iter().any(|found| {
                    found
                        .install
                        .as_ref()
                        .is_some_and(|install| install.recipe.server == result.server)
                }) || probe.keys().next().is_none()
                    && probe.configured.is_none()
                    && result.server.auto
                    && result.server.languages.contains(&probe.language);
                (matches && self.current_lsp_probe(probe)).then_some(id)
            })
            .collect();
        if !settings && ids.is_empty() {
            return;
        }
        self.format.formatter.forget_tools();
        if settings {
            self.reset_lsp_settings();
        }
        self.close_lsp_installs(|offer| {
            offer.recipe.server == result.server && result.place.same(&ToolPlace::of(&offer.dir))
        });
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
    use crate::winc::{LspSettingsAction, Request, Winc};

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
            status: winc_editor::format::LspInstallStatus::Available,
        },
        platform: program_platform(Some(&dir)).unwrap(),
        dir,
    };
    app.install_from_settings(install.clone());
    assert!(!app.window.hidden);
    assert!(app.terminal.queued_run_configs().is_empty());
    let (requests, _) = winc.settle_for_test();
    let action = LspSettingsAction::Install(Box::new(install), true);
    assert!(requests.contains(&Request::LspFromSettings(
        settings,
        Some(editor),
        action.clone()
    )));

    // 窗口失效时不能把同一请求悄悄交给另一窗口，也不能丢掉说明。
    winc.app(editor).window.hidden = true;
    winc.lsp_from_settings(None, settings, Some(editor), action);
    let app = winc.app(settings);
    assert!(!app.window.hidden);
    assert_eq!(
        app.overlays.alert.as_ref().unwrap().message,
        t!("lsp-install-window-unavailable")
    );
    assert!(app.terminal.queued_run_configs().is_empty());
}

#[test]
fn an_install_notice_does_not_follow_a_renamed_document() {
    use super::{Found, Probe};
    use winc_editor::format::LspInstallStatus;

    let dir = std::env::temp_dir().join(format!("winc-lsp-install-notice-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let dir = std::fs::canonicalize(dir).unwrap();
    let path = dir.join("main.go");
    let renamed = dir.join("notes.txt");
    std::fs::write(&path, "package main\n").unwrap();
    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );
    app.config.lsp_enabled = Some(true);
    app.config.terminal_enabled = Some(true);
    app.open_path(&path);
    let id = app.editor.active().unwrap().id;
    let install = Install {
        recipe: LspInstall {
            server: winc_lsp::servers_for("go").next().unwrap(),
            via: "true",
            command: "true",
            status: LspInstallStatus::Available,
        },
        platform: program_platform(Some(&dir)).unwrap(),
        dir: dir.clone(),
    };
    app.lsp.probes.insert(
        id,
        Probe {
            id,
            path: path.clone(),
            language: "go",
            folder: None,
            configured: None,
            plugin: false,
            platform: None,
            epoch: 0,
            start: false,
            navigated: false,
            missing: None,
            servers: vec![Found {
                server: Err("fixture".into()),
                vue: false,
                reuse: None,
                project: false,
                install: Some(Box::new(install.clone())),
            }],
        },
    );
    assert!(app.current_lsp_probe(&app.lsp.probes[&id]));
    app.post_lsp_install(NoticeKind::Info, "fixture".into(), Box::new(install));
    let notice = app.notices.top().unwrap().id;
    std::fs::rename(&path, &renamed).unwrap();
    app.paths_moved(&path, &renamed);
    assert_eq!(app.editor.active().unwrap().path.as_ref(), Some(&renamed));
    // 关闭终端后，有效的旧按钮只会再次提示开启终端，不会执行命令。
    app.config.terminal_enabled = Some(false);
    app.run_notice_action(notice);
    assert!(!app.notices.cards().iter().any(|card| card.live()
        && matches!(card.action, Some(NoticeAction::InstallLsp { .. }))));
    assert!(app.terminal.queued_run_configs().is_empty());
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn a_ready_install_refreshes_every_window_on_its_host() {
    use crate::winc::{Recipient, Winc};
    use winc_editor::format::LspInstallStatus;

    let dir = std::env::temp_dir().join(format!("winc-lsp-install-shared-{}", std::process::id()));
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let vars = vec![("PATH".into(), bin.clone().into_os_string())];
    let blank = || {
        let mut app = App::for_test(
            winc_editor::Editor::default(),
            winc_config::Config::default(),
        );
        app.config.lsp_enabled = Some(true);
        app.config.lsp_auto_start = Some(false);
        app.format.formatter = Formatter::with_vars(vars.clone());
        app
    };
    let mut winc = Winc::new(None, None);
    let owner = winc.add_detached(blank());
    let locals = [winc.add_detached(blank()), winc.add_detached(blank())];
    let remote = winc.add_detached(blank());
    let server = winc_lsp::servers_for("go").next().unwrap();
    for (i, key) in locals.into_iter().enumerate() {
        let path = dir.join(format!("main{i}.go"));
        std::fs::write(&path, "package main\n").unwrap();
        let app = winc.app(key);
        app.open_path(&path);
        let id = app.editor.active().unwrap().id;
        app.probe_lsp(id, false);
        assert!(app.lsp.keys(id).next().is_none());
    }
    let host = winc_backend::Target::new("fixture@example.invalid").unwrap();
    let remote_dir = winc_backend::virtual_path(&host, b"/project");
    let app = winc.app(remote);
    app.set_lsp_settings_context(Some((remote, remote_dir.clone())));
    let install = Install {
        recipe: LspInstall {
            server,
            via: "true",
            command: "true",
            status: LspInstallStatus::Available,
        },
        platform: program_platform(Some(&dir)).unwrap(),
        dir: remote_dir,
    };
    app.post_lsp_install(NoticeKind::Info, "fixture".into(), Box::new(install));

    let program = bin.join(server.name);
    let shell = Shell::with_vars(vars);
    winc_backend::testing::write_script(&program, "#!/bin/sh\nexit 1\n");
    assert!(!Installed::check(&shell, server, &dir).found);
    winc_backend::testing::write_script(&program, "#!/bin/sh\nprintf 'gopls fixture\\n'\n");
    let ready = Installed::check(&shell, server, &dir);
    assert!(ready.found);
    winc.app(owner).window.hidden = true;
    winc.settle_for_test();
    assert!(!winc.keys().contains(&owner));
    winc.lsp_install_checked(Recipient::Window(owner), &ready);

    let mut offered = false;
    for key in locals {
        let app = winc.app(key);
        let id = app.editor.active().unwrap().id;
        assert!(app.lsp.keys(id).any(|key| key.program == program));
        offered |= app.notices.cards().iter().any(|card| card.live()
            && matches!(&card.action, Some(NoticeAction::EnableLsp(key)) if key.program == program));
        assert!(app.state.lsp.approved.is_empty());
    }
    assert!(offered);
    assert!(
        winc.app(remote)
            .notices
            .top()
            .is_some_and(|card| card.live())
    );
    std::fs::remove_dir_all(dir).unwrap();
}
