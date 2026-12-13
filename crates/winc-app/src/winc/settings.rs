//! 独立设置窗口与编辑窗口之间的交接。

use super::{SettingsTarget, Winc, WindowKey};
use cpui_render::FontSystem;
use winc_config::State;
use winc_editor::Editor;
use winit::application::ApplicationHandler;
use winit::event_loop::ActiveEventLoop;

use crate::app::{App, NoticeKind, font_set, lsp::Install};
use crate::bench::Bench;

impl Winc {
    /// 在同一主机的编辑窗口中启动安装。目标失效时保留设置窗口并提示原因。
    pub(super) fn install_lsp_from_settings(
        &mut self,
        event_loop: &ActiveEventLoop,
        settings: WindowKey,
        editor: Option<WindowKey>,
        install: Install,
        enable_terminal: bool,
    ) {
        if !self
            .by_key(settings)
            .is_some_and(|app| app.is_settings_window() && !app.window.hidden)
        {
            return;
        }
        let editor = editor.or_else(|| self.editor_window_for_settings(event_loop));
        let target = editor.filter(|&key| {
            self.by_key(key).is_some_and(|app| {
                !app.is_settings_window() && app.lsp_enabled() && install.on_host(&app.format_dir())
            })
        });
        let Some(target) = target else {
            if let Some(app) = self.by_key(settings) {
                app.notify(NoticeKind::Error, winc_i18n::t!("lsp-host-unavailable"));
            }
            return;
        };
        if let Some(app) = self.by_key(settings) {
            app.close_settings();
        }
        if let Some(app) = self.by_key(target) {
            app.install_lsp(install, enable_terminal);
            app.raise();
            self.activate(target);
        }
    }

    /// 路由到最近的可见编辑窗口；没有可用窗口时新建（或恢复隐藏窗口）。
    pub(super) fn editor_window_for_settings(
        &mut self,
        event_loop: &ActiveEventLoop,
    ) -> Option<WindowKey> {
        self.recent_editor_key(true)
            .or_else(|| self.new_window(event_loop, None, None, true))
    }

    /// 打开或聚焦全局单例的独立「设置」窗口；临时打开模式无法新建窗口时回退到当前窗口内浮层。
    pub(super) fn open_settings_window(
        &mut self,
        event_loop: &ActiveEventLoop,
        target: SettingsTarget,
    ) -> Option<WindowKey> {
        let editor = self
            .active_editor_key()
            .or_else(|| self.recent_editor_key(true));
        let context = editor.and_then(|key| {
            self.windows
                .iter()
                .find(|slot| slot.key == key)
                .map(|slot| (key, slot.app.format_dir()))
        });
        if let Some(key) = self
            .windows
            .iter()
            .find(|slot| slot.app.is_settings_window() && !slot.app.window.hidden)
            .map(|slot| slot.key)
        {
            if let Some(app) = self.by_key(key) {
                app.set_lsp_settings_context(context);
                app.open_settings_local(target);
                app.raise();
            }
            self.activate(key);
            return Some(key);
        }
        let Some(template) = self.template.clone() else {
            let key = self.active_key()?;
            if let Some(app) = self.by_key(key) {
                app.open_settings_local(target);
            }
            return Some(key);
        };
        let from = editor.or_else(|| self.active_key());
        let (config, fonts) = from
            .and_then(|key| {
                let slot = self.windows.iter().find(|s| s.key == key)?;
                Some((slot.app.config.clone(), Some(slot.app.fonts())))
            })
            .unwrap_or_default();
        let fonts = match fonts.map_or_else(|| FontSystem::new(&font_set(&config)), Ok) {
            Ok(fonts) => fonts,
            Err(e) => {
                eprintln!("winc: 无法初始化设置窗口渲染：{e}");
                return None;
            }
        };
        let (key, proxy) = self.reserve();
        let mut app = App::new(
            Editor::default(),
            proxy,
            Bench::off(),
            config,
            fonts,
            template.themes,
        );
        app.window.settings_only = true;
        app.set_lsp_settings_context(context);
        app.store.config_path = template.config_path;
        winc_config::state_writer::flush();
        app.state = (template.state_path.as_deref())
            .map(State::load_from)
            .unwrap_or_default();
        app.store.state_path = template.state_path;
        app.backup.root = template.backup_root;
        self.add(key, app);
        self.activate(key);
        let app = self.by_key(key)?;
        app.open_settings_local(target);
        app.resumed(event_loop);
        app.raise();
        self.refresh_shared();
        Some(key)
    }
}
