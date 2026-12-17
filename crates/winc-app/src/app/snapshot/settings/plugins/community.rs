//! 社区插件列表解析、状态展示、已安装标记、模块关闭保护与社区插件启用确认测试。

use std::sync::Arc;

use winc_config::plugin::Permission;
use winc_i18n::t;
use winit::keyboard::{Key, NamedKey};

use super::*;
use crate::app::input::context_menu::{MenuCommand, MenuEntry};
use crate::app::plugins::{CommunityError, PluginCatalog, PluginGitOutcome, parse_index};
use crate::layout::{CommunityAction, CommunityView, PluginTab, Setting};

pub(super) use crate::app::plugins::COMMUNITY_SAMPLE;

fn registry_source(repository: &str) -> winc_config::PluginSource {
    winc_config::PluginSource {
        registry: Some(Box::new(winc_config::RegistrySource {
            identity: Some((31, 72)),
            ..Default::default()
        })),
        url: format!("https://github.com/{repository}"),
        commit: "a".repeat(40),
        path: Some("plugins/zig".into()),
    }
}

#[test]
fn standalone_community_install_keeps_errors_visible_and_accepts_retry_and_cancel() {
    let dir = search_folder("settings-community-install");
    let mut app = super::git::plugin_app(&dir, &dir.join("plugins"));
    app.window.settings_only = true;
    let fail_download = |app: &mut App| {
        let dialog = app.overlays.form_dialog.as_ref().unwrap();
        let job = dialog.running.unwrap();
        app.plugin_git_finished(
            job,
            PluginGitOutcome::Failed(crate::web::Failure::Network.message()),
        );
    };
    app.open_settings();
    app.settings_show_page(SettingsPage::Plugins);
    app.load_community_body_for_test(COMMUNITY_SAMPLE);
    click_part(&mut app, SettingsPart::Action(Setting::CommunityPlugin(0)));
    assert!(!app.window.hidden);
    assert_eq!(app.focus, Focus::Dialog);
    fail_download(&mut app);
    paint(&mut app);
    let dialog = app.overlays.form_dialog.as_ref().unwrap();
    assert!(dialog.error.is_some());
    assert!(dialog.confirm_width.is_some());
    shoot_if_asked(&mut app, "settings-community-install-error");

    // 重新提交会再次返回错误；取消后同一个插件列表仍可操作。
    app.overlays.form_dialog.as_mut().unwrap().error = None;
    let confirm = app.dialog_layout().confirm;
    click(
        &mut app,
        (confirm.x + confirm.w / 2.0, confirm.y + confirm.h / 2.0),
    );
    fail_download(&mut app);
    assert!(app.overlays.form_dialog.as_ref().unwrap().error.is_some());
    let cancel = app.dialog_layout().cancel;
    click(
        &mut app,
        (cancel.x + cancel.w / 2.0, cancel.y + cancel.h / 2.0),
    );
    assert!(app.overlays.form_dialog.is_none());
    assert_eq!(app.focus, Focus::Settings);
    assert!(!app.window.hidden);
    assert_eq!(app.settings_layout().page, SettingsPage::Plugins);
    delete_for_test(&dir).unwrap();
}

#[test]
fn community_list_inline_consent_installed_and_snapshots() {
    let dir = search_folder("settings-plugins-community");
    let root = dir.join("plugins");
    let mut app = app_with(&dir, false);

    // 插件模块关闭时刷新列表不得触发请求或弹出确认框。
    app.refresh_community_plugins();
    assert!(app.plugins.is_none());
    assert!(app.overlays.alert.is_none());
    assert_eq!(app.settings.community_request, 0);

    app.config.plugins_enabled = Some(true);
    manifest(
        &root,
        "acme.zig",
        r#"{"id":"acme.zig","name":"Zig Tools","version":"1.0.0","winc":">=0.2.0"}"#,
    );
    app.receive_plugins(Some(Arc::new(PluginCatalog::load(root, &[], || true))));
    app.open_settings();
    app.settings_show_page(SettingsPage::Plugins);
    // 首次打开时没有市场安装记录，避免测试发起真实的定时检查。
    app.state
        .record_plugin_source("acme.zig", registry_source("acme/winc-zig"));
    assert_eq!(app.settings.community_request, 0);
    assert!(app.overlays.alert.is_none());
    assert!(matches!(
        app.settings.listed.community,
        CommunityView::NotLoaded
    ));
    assert!(app.settings_layout().row(Setting::CommunityLoad).is_some());
    shoot_if_asked(&mut app, "settings-plugins-community-load");

    // 确认前不得请求列表，取消后保留加载入口。
    click_part(&mut app, SettingsPart::Action(Setting::CommunityLoad));
    assert!(app.overlays.alert.is_some());
    assert_eq!(app.settings.community_request, 0);
    shoot_if_asked(&mut app, "settings-plugins-community-network-consent");
    assert!(app.alert_key(&Key::Named(NamedKey::Escape), false));
    assert!(app.overlays.alert.is_none());
    assert_eq!(app.settings.community_request, 0);
    assert!(app.settings_layout().row(Setting::CommunityLoad).is_some());

    click_part(&mut app, SettingsPart::Action(Setting::CommunityLoad));
    assert!(app.alert_key(&Key::Named(NamedKey::Enter), false));
    assert!(app.overlays.alert.is_none());
    assert!(app.community_loading());
    assert_eq!(app.settings.community_request, 1);
    assert!(matches!(
        app.settings.listed.community,
        CommunityView::Loading
    ));

    app.load_community_body_for_test(COMMUNITY_SAMPLE);
    assert!(!app.community_loading());
    // 同一仓库里的插件按各自的标识匹配。
    let CommunityView::Loaded(listed) = &app.settings.listed.community else {
        panic!()
    };
    assert_eq!(listed[0].action, CommunityAction::Open(0));
    assert_eq!(listed[1].action, CommunityAction::Install);
    for (index, enabled) in [(0, false), (1, true)] {
        assert!(
            app.community_plugin_menu_entries(index)
                .contains(&MenuEntry::Item(
                    MenuCommand::InstallCommunityPlugin,
                    enabled
                ))
        );
    }
    let layout = app.settings_layout();
    assert!(layout.row(Setting::CommunityLoad).is_none());
    assert!(layout.row(Setting::CommunityRefresh).is_some());
    assert_eq!(layout.plugin_split.as_ref().unwrap().selected, Some(0));
    shoot_if_asked(&mut app, "settings-plugins-community-list");

    // 切换左侧选中项，右侧详情同步切换；切换顶部标签查看「已安装」与「设置」。
    click_part(&mut app, SettingsPart::CommunitySelect(1));
    assert_eq!(
        app.settings_layout()
            .plugin_split
            .as_ref()
            .unwrap()
            .selected,
        Some(1)
    );
    click_part(&mut app, SettingsPart::CommunitySelect(0));
    click_part(&mut app, SettingsPart::PluginTab(PluginTab::Installed));
    let installed_only = app.settings_layout();
    assert!(installed_only.row(Setting::Plugin(0)).is_some());
    assert!(installed_only.row(Setting::CommunityPlugin(0)).is_none());
    shoot_if_asked(&mut app, "settings-plugins-installed-split");
    click_part(&mut app, SettingsPart::PluginTab(PluginTab::Settings));
    let settings_only = app.settings_layout();
    assert!(settings_only.row(Setting::GithubToken).is_some());
    assert!(settings_only.row(Setting::Plugin(0)).is_none());
    click_part(&mut app, SettingsPart::PluginTab(PluginTab::Marketplace));

    // 已安装条目触发安装时不会打开 Git 安装对话框。
    app.install_community_plugin(0);
    assert!(app.overlays.form_dialog.is_none());

    // 已安装条目的按钮直接切到「已安装」并选中该插件（不再跳离分栏视图），有可用更新时改为更新。
    click_part(&mut app, SettingsPart::Action(Setting::CommunityPlugin(0)));
    assert_eq!(app.settings.listed.plugin_tab, PluginTab::Installed);
    assert_eq!(app.settings.listed.selected_installed, 0);
    assert!(app.overlays.form_dialog.is_none());
    click_part(&mut app, SettingsPart::PluginTab(PluginTab::Marketplace));
    app.state
        .record_plugin_update("acme.zig", Ok("89abcdef0123456789abcdef0123456789abcdef"));
    app.refresh_plugins();
    let CommunityView::Loaded(rows) = &app.settings.listed.community else {
        panic!()
    };
    assert_eq!(rows[0].action, CommunityAction::Update(0));
    assert_eq!(rows[1].action, CommunityAction::Install);

    // 离开插件页后重新进入时沿用内存缓存，手动刷新再次请求。
    app.settings_show_page(SettingsPage::Editor);
    assert!(
        app.settings_layout()
            .row(Setting::CommunityPlugin(0))
            .is_none()
    );
    app.settings_show_page(SettingsPage::Plugins);
    assert!(
        app.settings_layout()
            .row(Setting::CommunityPlugin(0))
            .is_some()
    );
    assert_eq!(app.settings.community_request, 1);
    click_part(&mut app, SettingsPart::Action(Setting::CommunityRefresh));
    assert!(app.overlays.alert.is_none());
    assert_eq!(app.settings.community_request, 2);

    app.fail_community_for_test(CommunityError::RateLimited {
        without_token: false,
    });
    let CommunityView::Error(message) = &app.settings.listed.community else {
        panic!("expected error view");
    };
    assert_eq!(message, t!("settings-plugin-community-rate-limited"));
    assert!(app.settings_layout().row(Setting::CommunityRetry).is_some());
    shoot_if_asked(&mut app, "settings-plugins-community-error");

    app.refresh_community_plugins();
    app.fail_community_for_test(CommunityError::RateLimited {
        without_token: true,
    });
    assert_eq!(
        app.settings.listed.community,
        CommunityView::Error(t!("settings-plugin-community-rate-limited-hint").to_owned())
    );
    app.refresh_community_plugins();
    app.fail_community_for_test(CommunityError::Offline);
    assert_eq!(
        app.settings.listed.community,
        CommunityView::Error(t!("settings-plugin-community-offline").to_owned())
    );
    app.refresh_community_plugins();
    let pending = app.settings.community_request;
    app.settings_toggle(Setting::PluginsModule);
    app.community_plugins_loaded(pending, Err(CommunityError::Offline));
    assert!(app.plugins.is_none());
    assert!(matches!(
        app.settings.listed.community,
        CommunityView::NotLoaded
    ));
    assert!(
        app.settings_layout()
            .row(Setting::CommunityRefresh)
            .is_none()
    );

    delete_for_test(&dir).unwrap();
}

#[test]
fn registry_refresh_updates_only_newer_versions_from_the_original_repository() {
    let dir = search_folder("settings-registry-refresh");
    let root = dir.join("plugins");
    manifest(
        &root,
        "acme.zig",
        r#"{"id":"acme.zig","name":"Zig","version":"0.9.0","winc":">=0.2.0"}"#,
    );
    let mut app = super::git::plugin_app(&dir, &root);
    app.state.record_plugin_source(
        "acme.zig",
        winc_config::PluginSource {
            registry: Some(Box::default()),
            url: "https://github.com/acme/winc-zig".into(),
            commit: "c".repeat(40),
            path: Some("plugins/zig".into()),
        },
    );
    app.state.community_plugins_allowed = true;
    app.open_settings();
    app.settings_show_page(SettingsPage::Plugins);
    assert_eq!(app.settings.community_request, 1);
    app.load_community_body_for_test(COMMUNITY_SAMPLE);
    let CommunityView::Loaded(rows) = &app.settings.listed.community else {
        panic!()
    };
    assert_eq!(rows[0].action, CommunityAction::Update(0));
    assert_eq!(rows[1].action, CommunityAction::Install);
    assert_eq!(
        app.state
            .plugin_update("acme.zig")
            .unwrap()
            .version
            .as_deref(),
        Some("1.0.0")
    );
    for changed in [
        COMMUNITY_SAMPLE.replace("1.0.0", "0.9.0"),
        COMMUNITY_SAMPLE.replace("1.0.0", "0.8.0"),
        COMMUNITY_SAMPLE.replace("acme/winc-zig", "other/winc-zig"),
        r#"{"schemaVersion":1,"plugins":[]}"#.into(),
    ] {
        app.load_community_body_for_test(&changed);
        assert_eq!(app.settings.listed.plugin_update_count(), 0);
    }
    delete_for_test(&dir).unwrap();
}

#[test]
fn community_plugin_consent_modal_lifecycle_and_snapshots() {
    let dir = search_folder("settings-plugins-consent");
    let root = dir.join("plugins");
    let dev = dir.join("dev");
    manifest(
        &root,
        "acme.theme",
        r#"{
            "id":"acme.theme","name":"Nord Theme","version":"1.0.0","winc":">=0.2.0",
            "description":"A community theme without permissions"
        }"#,
    );
    manifest(
        &root,
        "acme.tools",
        r#"{
            "id":"acme.tools","name":"Zig Tools","version":"1.0.0","winc":">=0.2.0",
            "permissions":["process", {"kind":"process","command":"zls"}]
        }"#,
    );
    manifest(
        &dev,
        "acme.dev",
        r#"{
            "id":"acme.dev","name":"Local Dev","version":"1.0.0","winc":">=0.2.0"
        }"#,
    );

    let mut app = app_with(&dir, false);
    app.config.plugins_enabled = Some(true);
    app.state.set_plugin_source(
        "acme.theme",
        "https://github.com/acme/nord-theme.git",
        "1111111111111111",
        None,
    );
    app.state.set_plugin_source(
        "acme.tools",
        "https://github.com/acme/zig-tools.git",
        "2222222222222222",
        None,
    );
    let dev_folder = dev.join("acme.dev");
    let reload = |app: &mut App| {
        app.receive_plugins(Some(Arc::new(PluginCatalog::load(
            root.clone(),
            std::slice::from_ref(&dev_folder),
            || true,
        ))));
    };
    reload(&mut app);
    app.open_settings();
    app.settings_show_page(SettingsPage::Plugins);

    // 排序按 id：0 = acme.dev，1 = acme.theme，2 = acme.tools。
    assert_eq!(app.plugin_row(0).unwrap().0, "Local Dev");
    assert_eq!(app.plugin_row(1).unwrap().0, "Nord Theme");
    assert_eq!(app.plugin_row(2).unwrap().0, "Zig Tools");

    // 开发插件无权限时不弹出社区插件确认对话框，直接开启。
    app.settings_toggle(Setting::Plugin(0));
    assert!(app.overlays.alert.is_none());
    assert!(app.plugin_on(0));

    // 启动程序的社区插件开启时弹出应用内确认框，列出来源和程序，未勾选前主按钮禁用且忽略回车。
    let declared = vec![Permission::Process, Permission::Program("zls".into())];
    app.settings_toggle(Setting::Plugin(2));
    let alert = app.overlays.alert.as_ref().unwrap();
    assert!(alert.suppression.is_some());
    assert!(alert.require_checked);
    assert!(!alert.checked);
    assert!(!alert.button_enabled(0));
    assert!(alert.detail.starts_with(t!("settings-plugin-consent-body")));
    assert!(
        alert
            .detail
            .contains("https://github.com/acme/zig-tools.git")
    );
    assert!(
        alert
            .detail
            .contains(t!("settings-plugin-permission-any-program"))
    );
    assert!(
        alert
            .detail
            .contains(&t!("settings-plugin-consent-program", program = "zls"))
    );
    shoot_if_asked(&mut app, "settings-plugins-consent-unchecked");

    assert!(app.alert_key(&Key::Named(NamedKey::Enter), false));
    assert!(app.overlays.alert.is_some());
    assert!(!app.plugin_on(2));
    assert!(
        app.state
            .plugin_grants("acme.tools", "1.0.0", &declared)
            .is_none()
    );

    // 直接点击禁用的开启按钮也不生效。
    paint(&mut app);
    let btn0 = app.overlays.alert.as_ref().unwrap().parts.buttons[0];
    app.pointer.mouse = (btn0.x + btn0.w / 2.0, btn0.y + btn0.h / 2.0);
    assert!(app.alert_mouse_down());
    assert!(app.overlays.alert.is_some());
    assert!(!app.plugin_on(2));

    // 取消后状态和批准记录均不变。
    assert!(app.alert_key(&Key::Named(NamedKey::Escape), false));
    assert!(app.overlays.alert.is_none());
    assert!(!app.plugin_on(2));
    assert!(
        app.state
            .plugin_grants("acme.tools", "1.0.0", &declared)
            .is_none()
    );

    // 再次开启并勾选确认框后，开启按钮启用，回车确认即开启并记录批准。
    app.settings_toggle(Setting::Plugin(2));
    assert!(app.alert_key(&Key::Named(NamedKey::Space), false));
    assert!(app.overlays.alert.as_ref().unwrap().checked);
    assert!(app.overlays.alert.as_ref().unwrap().button_enabled(0));
    shoot_if_asked(&mut app, "settings-plugins-consent-checked");

    assert!(app.alert_key(&Key::Named(NamedKey::Enter), false));
    assert!(app.overlays.alert.is_none());
    assert!(app.plugin_on(2));
    assert_eq!(
        app.state.plugin_grants("acme.tools", "1.0.0", &declared),
        Some(declared.as_slice())
    );

    // 确认后撤销单项权限保留同意记录。
    app.change_plugin_permission(&root.join("acme.tools"), 0, false);
    assert_eq!(
        app.state.plugin_grants("acme.tools", "1.0.0", &declared),
        Some(&[Permission::Program("zls".into())][..])
    );
    assert!(app.plugin_on(2));

    // 不启动程序的社区插件仍弹出确认框说明来源和内容，但没有勾选框，回车即开启并记录批准。
    app.settings_toggle(Setting::Plugin(1));
    let alert = app.overlays.alert.as_ref().unwrap();
    assert!(alert.suppression.is_none());
    assert!(!alert.require_checked);
    assert!(alert.button_enabled(0));
    assert!(
        alert
            .detail
            .starts_with(t!("settings-plugin-consent-declarative"))
    );
    assert!(
        alert
            .detail
            .contains("https://github.com/acme/nord-theme.git")
    );
    shoot_if_asked(&mut app, "settings-plugins-consent-declarative");

    assert!(app.alert_key(&Key::Named(NamedKey::Enter), false));
    assert!(app.overlays.alert.is_none());
    assert!(app.plugin_on(1));
    assert_eq!(
        app.state.plugin_grants("acme.theme", "1.0.0", &[]),
        Some(&[][..])
    );

    // 同一版本关闭再开启时不再重复弹出确认框。
    app.settings_toggle(Setting::Plugin(1));
    assert!(!app.plugin_on(1));
    app.settings_toggle(Setting::Plugin(1));
    assert!(app.overlays.alert.is_none());
    assert!(app.plugin_on(1));

    // 新版本开始启动程序时插件关闭，重新开启时弹出须勾选的社区插件确认框。
    manifest(
        &root,
        "acme.theme",
        r#"{
            "id":"acme.theme","name":"Nord Theme","version":"1.1.0","winc":">=0.2.0",
            "description":"Updated version","permissions":["process"]
        }"#,
    );
    reload(&mut app);
    assert!(!app.plugin_on(1));
    app.settings_toggle(Setting::Plugin(1));
    assert!(app.overlays.alert.is_some());
    assert!(app.overlays.alert.as_ref().unwrap().require_checked);
    assert!(!app.overlays.alert.as_ref().unwrap().checked);

    delete_for_test(&dir).unwrap();
}

#[test]
fn registry_withdrawals_preserve_local_use_but_revoked_pins_stay_disabled_offline() {
    use winc_config::{PluginSource, RegistryStatus, State};
    let dir = search_folder("plugin-registry-withdrawal");
    let root = dir.join("plugins");
    let id = "acme.zig";
    super::git::write_manifest(&root.join(id), id, "Zig", "0.9.0");
    let mut app = super::git::plugin_app(&dir, &root);
    app.state.record_plugin_source(
        id,
        PluginSource {
            commit: "c".repeat(40),
            ..registry_source("acme/old-name")
        },
    );
    app.state.approve_plugin(id, "0.9.0", &[]);
    app.config.plugins_active.insert(id.into(), true);
    app.load_community_body_for_test(COMMUNITY_SAMPLE);
    assert!(app.plugin_on(0));
    assert_eq!(app.settings.listed.plugin_update_count(), 1);
    let withdrawn = |status: &str| {
        format!(
            r#"{{"schemaVersion":1,"plugins":[],"withdrawn":[{{
              "id":"acme.zig","version":"0.9.0","status":"{status}",
              "blockedCommits":["dddddddddddddddddddddddddddddddddddddddd"],
              "source":{{"ownerId":"31","repositoryId":"72","url":"https://github.com/acme/old-name","path":"plugins/zig","commit":"{}","official":false}},
              "download":{{"type":"github-archive","url":"https://codeload.github.com/acme/old-name/zip/{}","filesSha256":"{}"}}
            }}]}}"#,
            "c".repeat(40),
            "c".repeat(40),
            "d".repeat(64),
        )
    };
    let unlisted = withdrawn("unlisted");
    let policy = parse_index(unlisted.as_bytes()).unwrap();
    assert_eq!(
        policy.installed_status(id, &"d".repeat(40)),
        RegistryStatus::Blocked
    );
    assert_eq!(
        policy.installed_status(id, &"c".repeat(40)),
        RegistryStatus::Unlisted
    );
    app.load_community_body_for_test(&unlisted);
    assert!(app.plugin_on(0));
    assert_eq!(app.settings.listed.plugin_update_count(), 0);
    app.config.plugins_check_updates = Some(false);
    // 手动更新拿到封禁记录后，归档下载前就停用，无需刷新市场。
    app.update_plugin_at(0);
    let job = app.overlays.form_dialog.as_ref().unwrap().running.unwrap();
    app.plugin_registry_loaded(job, parse_index(withdrawn("blocked").as_bytes()));
    assert_eq!(
        app.overlays.form_dialog.as_ref().unwrap().error.as_deref(),
        Some(t!("settings-plugin-blocked"))
    );
    app.close_form_dialog();
    assert!(!app.plugin_on(0));
    app.state = State::parse(&app.state.to_json());
    super::git::reload_plugins(&mut app, &root);
    app.fail_community_for_test(CommunityError::Offline);
    assert!(!app.plugin_on(0));
    assert_eq!(
        app.state.plugin_source(id).unwrap().registry_status(),
        Some(&RegistryStatus::Blocked)
    );
    app.config.plugins_check_updates = Some(true);
    let fixed = COMMUNITY_SAMPLE.replacen(
        r#""status": "active""#,
        r#""status":"active","blockedCommits":["cccccccccccccccccccccccccccccccccccccccc"]"#,
        1,
    );
    app.load_community_body_for_test(&fixed);
    assert!(!app.plugin_on(0));
    assert_eq!(app.settings.listed.plugin_update_count(), 1);
    delete_for_test(&dir).unwrap();
}

#[test]
fn registry_deprecated_install_requires_confirmation() {
    let dir = search_folder("plugin-registry-deprecated");
    let mut app = super::git::plugin_app(&dir, &dir.join("plugins"));
    app.open_settings();
    app.settings_show_page(SettingsPage::Plugins);
    let body = COMMUNITY_SAMPLE.replacen(
        r#""status": "active""#,
        r#""status":"deprecated","replacement":"nord.nord""#,
        1,
    );
    app.load_community_body_for_test(&body);
    let CommunityView::Loaded(rows) = &app.settings.listed.community else {
        panic!()
    };
    assert!(rows[0].description.contains("nord.nord"));
    app.install_community_plugin(0);
    assert!(app.overlays.alert.is_some());
    assert!(app.alert_key(&Key::Named(NamedKey::Escape), false));
    assert!(app.overlays.form_dialog.is_none());
    app.install_community_plugin(0);
    assert!(app.alert_key(&Key::Named(NamedKey::Enter), false));
    assert!(app.overlays.form_dialog.is_some());
    delete_for_test(&dir).unwrap();
}

#[test]
fn registry_rename_syncs_location_and_ignores_late_responses() {
    let dir = search_folder("registry-rename");
    let root = dir.join("plugins");
    let id = "acme.zig";
    super::git::write_manifest(&root.join(id), id, "Zig", "1.0.0");
    let mut app = super::git::plugin_app(&dir, &root);
    app.state
        .record_plugin_source(id, registry_source("acme/old"));
    app.state.approve_plugin(id, "1.0.0", &[]);
    app.config.plugins_active.insert(id.into(), true);
    let current =
        COMMUNITY_SAMPLE.replacen('{', r#"{"publishedAt":"2026-12-17T12:00:00+00:00","#, 1);
    app.load_community_body_for_test(&current);
    assert_eq!(
        app.state.plugin_source(id),
        Some(&registry_source("acme/winc-zig"))
    );
    assert!(app.plugin_on(0));
    assert_eq!(app.settings.listed.plugin_update_count(), 0);
    let newer = current
        .replace("T12:", "T13:")
        .replace("plugins/zig", "plugins/new");
    app.load_community_body_for_test(&newer);
    app.load_community_body_for_test(&current);
    let saved = winc_config::State::parse(&app.state.to_json());
    assert_eq!(
        saved.plugin_source(id).unwrap().path.as_deref(),
        Some("plugins/new")
    );
    assert_eq!(app.settings.listed.plugin_update_count(), 0);
    assert!(app.plugin_on(0));
    delete_for_test(&dir).unwrap();
}

#[test]
fn registry_same_id_from_another_source_requires_replacement() {
    use crate::app::git::form::FormKind;
    let dir = search_folder("registry-other-source");
    let root = dir.join("plugins");
    let id = "acme.zig";
    super::git::write_manifest(&root.join(id), id, "Zig", "1.0.0");
    let mut app = super::git::plugin_app(&dir, &root);
    for repository in [None, Some("other/fork"), Some("acme/winc-zig")] {
        if let Some(repo) = repository {
            app.state.set_plugin_source(
                id,
                &format!("https://github.com/{repo}"),
                &"c".repeat(40),
                None,
            );
            app.state.record_plugin_update(id, Ok(&"b".repeat(40)));
        }
        let before = app.state.plugin_source(id).cloned();
        app.load_community_body_for_test(COMMUNITY_SAMPLE);
        let CommunityView::Loaded(rows) = &app.settings.listed.community else {
            panic!()
        };
        assert_eq!(rows[0].action, CommunityAction::Replace);
        app.run_community_plugin_button(0);
        let dialog = app.overlays.form_dialog.as_ref().unwrap();
        let FormKind::PluginGit(form) = &dialog.kind else {
            panic!()
        };
        assert!(form.is_registry() && form.update.is_empty());
        app.close_form_dialog();
        assert_eq!(app.state.plugin_source(id), before.as_ref());
    }
    delete_for_test(&dir).unwrap();
}

#[test]
fn plugin_split_keeps_actions_separate_and_centers_empty_search() {
    let dir = search_folder("settings-plugins-empty-search");
    let root = dir.join("plugins");
    manifest(
        &root,
        "build",
        r#"{
            "id":"acme.build","name":"Build Tools","version":"1.0.0","winc":">=0.2.0",
            "contributes":{
                "inputs":[{"key":"target","title":"Target","type":"text"}],
                "keybindings":[{"key":"ctrl+alt+f1","snippet":"build"}]
            }
        }"#,
    );
    let mut app = super::git::plugin_app(&dir, &root);
    app.window.settings_only = true;
    app.open_settings();
    app.settings_show_page(SettingsPage::Plugins);
    app.load_community_body_for_test(COMMUNITY_SAMPLE);
    let CommunityView::Loaded(rows) = &mut app.settings.listed.community else {
        panic!()
    };
    rows[0].official = true;
    rows[0].full_name = "DEEIX-AI/winc-plugins".into();
    let check_actions = |app: &App, expected| {
        let layout = app.settings_layout();
        let split = layout.plugin_split.as_ref().unwrap();
        assert_eq!(split.detail_actions.len(), expected);
        for (i, &(rect, part)) in split.detail_actions.iter().enumerate() {
            assert!(rect.x >= split.detail.x && rect.right() <= split.detail.right());
            for other in split.detail_actions[..i]
                .iter()
                .map(|r| r.0)
                .chain([split.title_line])
            {
                let overlap = rect.intersect(other);
                assert!(
                    overlap.w <= 0.0 || overlap.h <= 0.0,
                    "{part:?} overlaps {other:?}"
                );
            }
            assert_eq!(
                app.settings_part_at(rect.x + rect.w / 2.0, rect.y + rect.h / 2.0),
                Some(part)
            );
        }
    };
    for (width, height, name) in [
        (860.0, 620.0, "plugins-official"),
        (660.0, 480.0, "plugins-official-narrow"),
    ] {
        app.frame.renderer = Some(offscreen(&app, (width, height), SCALE));
        app.relayout();
        check_actions(&app, 5);
        shoot_if_asked(&mut app, name);
    }
    click_part(&mut app, SettingsPart::PluginTab(PluginTab::Installed));
    app.settings.listed.plugin_runs[0].logged = 1;
    app.settings.listed.plugin_details_page[0].update = true;
    check_actions(&app, 6);
    shoot_if_asked(&mut app, "plugins-installed-narrow");
    app.settings.plugin_query.set_text("aaa");
    app.plugin_search_changed();
    for (tab, setting, name) in [
        (
            PluginTab::Marketplace,
            Setting::CommunityStatus,
            "plugins-browse-no-matches",
        ),
        (
            PluginTab::Installed,
            Setting::PluginsEmpty,
            "plugins-installed-no-matches",
        ),
    ] {
        click_part(&mut app, SettingsPart::PluginTab(tab));
        let layout = app.settings_layout();
        let split = layout.plugin_split.as_ref().unwrap();
        let row = layout.row(setting).unwrap().row;
        assert_eq!(split.tab, tab);
        assert_eq!(split.detail, split.content);
        assert_eq!(split.content.y, split.tab_bar.bottom());
        assert_eq!(
            row.y + row.h / 2.0,
            (split.tab_bar.bottom() + layout.body.bottom()) / 2.0
        );
        assert_eq!(row.x + row.w / 2.0, split.content.x + split.content.w / 2.0);
        assert!(layout.headings.is_empty() && layout.groups.is_empty());
        assert!(layout.row(Setting::PluginStarter).is_none());
        assert_eq!(layout.max_scroll(), 0.0);
        shoot_if_asked(&mut app, name);
    }
    app.settings.plugin_query.set_text("");
    app.plugin_search_changed();
    assert!(app.settings_layout().row(Setting::Plugin(0)).is_some());

    // 清空已安装目录后保留可点击的浏览入口。
    super::git::reload_plugins(&mut app, &dir.join("empty-plugins"));
    let layout = app.settings_layout();
    let starter = layout.row(Setting::PluginStarter).unwrap();
    let area = layout.plugin_split.as_ref().unwrap().content;
    assert!((starter.row.y + starter.row.h / 2.0 - area.y - area.h / 2.0).abs() <= 0.5);
    click_part(&mut app, SettingsPart::Action(Setting::PluginStarter));
    assert_eq!(app.settings.listed.plugin_tab, PluginTab::Marketplace);
    delete_for_test(&dir).unwrap();
}
