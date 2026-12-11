//! Git 视图菜单中的插件菜单项。

use std::time::{Duration, Instant};

use super::*;
use crate::app::input::context_menu::MenuEntry;
use crate::app::snapshot::git::{git_unusable, make_repo};
use crate::keymap::Action;

/// 在测试仓库中写入插件 `acme.git` 并打开 Git 模块：提交菜单中有 `main:` 动作，分支和仓库
/// 菜单中有引用 `${git:branch}` 的命令。git 不可用时返回 `None`。
fn git_plugin_app(name: &str) -> Option<(App, PathBuf)> {
    let dir = search_folder(name);
    if !make_repo(&dir) {
        return None;
    }
    manifest(
        &dir.join("plugins"),
        "git",
        r#"{
            "id":"acme.git","name":"Acme Git","version":"1.0.0","winc":">=0.2.0",
            "permissions":["process"],
            "main":{"command":"true"},
            "contributes":{
                "commands":[{"id":"show","title":"Show Branch","command":"tool",
                             "args":["${git:branch}"],"in":"background"}],
                "menus":[
                    {"command":"main:acme.git.review","where":["commit"],"title":"Review"},
                    {"command":"acme.git.show","where":["commit","branch","repository"]}
                ]
            }
        }"#,
    );
    let mut app = app_with(&dir, false);
    app.settings_toggle(Setting::GitModule);
    if git_unusable(&app) {
        return None;
    }
    app.config.plugins_enabled = Some(true);
    app.config.plugins_active.insert("acme.git".into(), true);
    app.state.approve_plugin(
        "acme.git",
        "1.0.0",
        &[winc_config::plugin::Permission::Process],
    );
    app.receive_plugins(Some(Arc::new(PluginCatalog::load(
        dir.join("plugins"),
        &[],
        || true,
    ))));
    let deadline = Instant::now() + Duration::from_secs(10);
    while app.git.branches.is_empty() {
        assert!(Instant::now() < deadline, "等待分支列表超时");
        app.poll_git();
        std::thread::sleep(Duration::from_millis(5));
    }
    Some((app, dir))
}

/// 打开着的菜单中的插件菜单项及其标题。
fn plugin_items(app: &App) -> Vec<(MenuCommand, String)> {
    let entries = &app.overlays.context_menu.as_ref().unwrap().entries;
    (entries.iter())
        .filter_map(|entry| match entry {
            MenuEntry::Item(command @ MenuCommand::PluginContribution(_), true) => {
                Some((*command, app.menu_label(*command).title))
            }
            _ => None,
        })
        .collect()
}

/// 日志中提交菜单的插件项在分隔线后列出，`main:` 动作的上下文带着提交号、说明和仓库根目录。
/// 引用 `${git:branch}` 的命令在提交菜单中不列出。
#[test]
fn a_commit_menu_entry_carries_the_commit_and_repository() {
    let Some((mut app, dir)) = git_plugin_app("plugin-git-menu-commit") else {
        return;
    };
    app.run_action(Action::GitShowLog);
    paint(&mut app);
    let view = app.editor.active().unwrap().log.as_deref().unwrap();
    let commit = view.commits.last().unwrap();
    let (oid, subject) = (commit.oid.clone(), commit.subject.clone());
    assert_eq!(subject, "first");
    app.open_context_menu(MenuTarget::LogCommit(oid.clone()), (0.0, 0.0));
    let items = plugin_items(&app);
    let titles: Vec<_> = items.iter().map(|(_, title)| title.as_str()).collect();
    assert_eq!(titles, ["Review"]);
    let entries = &app.overlays.context_menu.as_ref().unwrap().entries;
    let at = (entries.iter())
        .position(|entry| *entry == MenuEntry::Item(items[0].0, true))
        .unwrap();
    assert_eq!(entries[at - 1], MenuEntry::Separator);

    let context = app.plugin_menu_code_context().unwrap();
    let text = |value: &str| Json::String(value.to_owned());
    assert_eq!(context.get("target"), Some(&text("commit")));
    assert_eq!(context.get("commit"), Some(&text(&oid)));
    assert_eq!(context.get("subject"), Some(&text("first")));
    let repository = context.get("repository").unwrap();
    assert_eq!(repository.get("path"), Some(&text(&dir.to_string_lossy())));
    assert_eq!(repository.get("remote"), Some(&Json::Null));
    delete_for_test(&dir).unwrap();
}

/// 分支菜单中引用 `${git:branch}` 的命令展开为点中的分支，没有分支的仓库菜单中不列出它。
#[test]
fn a_branch_variable_expands_to_the_clicked_branch() {
    let Some((mut app, dir)) = git_plugin_app("plugin-git-menu-branch") else {
        return;
    };
    let index = (app.git.branches.iter())
        .position(|b| b.name == "main" && !b.remote)
        .unwrap();
    app.open_context_menu(MenuTarget::Repository(dir.clone()), (0.0, 0.0));
    assert!(plugin_items(&app).is_empty());
    app.overlays.context_menu = None;

    app.open_context_menu(MenuTarget::BranchOps(index), (0.0, 0.0));
    let items = plugin_items(&app);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].1, "Show Branch");
    app.run_menu_command(items[0].0);
    let run = &app.plugin_command_runs.background[0];
    assert_eq!(run.entry.config.args, ["main"]);
    delete_for_test(&dir).unwrap();
}
