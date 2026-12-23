//! Git 面板的测试：面板模式下日志在编辑区下方的面板中，与编辑区的标签之间整体移动。

use super::*;
use crate::app::git::log::LogTarget;
use crate::app::git::panel::PanelHit;

/// 打开一个有历史的仓库，切到面板模式（测试默认是编辑区模式），按 ⌘9 显示面板。
fn panel_app(name: &str, dark: bool) -> Option<(App, PathBuf)> {
    let dir = search_folder(name);
    let made = use_template(&dir, Template::Panel, |dir| {
        if !build_repo(dir) {
            return false;
        }
        git_in(dir, &["add", "-A"]);
        git_in(dir, &["commit", "-q", "-m", "base"]);
        build_log_history(dir, 6);
        true
    });
    if !made {
        skip_without_git("无法用 git 建测试仓库");
        return None;
    }
    let (mut app, root) = open_git_app(&dir, dark)?;
    app.config.git_log_placement = Some(winc_config::LogPlacement::Panel);
    app.git.panel.docked = true;
    app.git_refresh();
    app.run_action(Action::GitShowLog);
    paint(&mut app);
    Some((app, root))
}

/// 截图：窗口底部的 Git 面板（`git-panel`、`git-panel-dark`），选中一个提交，打开着一个
/// 文件历史的标签；状态栏的面板开关（`git-panel-status`）；设置中的「日志位置」
/// （`git-panel-settings`）。
///
/// 运行：`WINC_SNAPSHOT_DIR=… cargo test -p winc-app shoot_git_panel -- --ignored`。
#[test]
#[ignore = "截图，手动运行"]
fn shoot_git_panel() {
    for dark in [false, true] {
        let name = if dark { "git-panel-dark" } else { "git-panel" };
        let Some((mut app, root)) = panel_app(name, dark) else {
            return;
        };
        app.open_path(&root.join("src/main.rs"));
        app.open_log_history(&root.join("src/main.rs"), None);
        app.press_git_panel(PanelHit::Tab(0));
        app.change_log_query(|q| q.branches.clear());
        paint(&mut app);
        app.press_log(LogTarget::Row(2));
        paint(&mut app);
        shoot(&mut app, name);
        if !dark {
            // 状态栏右端的 Git 面板开关和它的提示。
            let button = crate::app::BarButtonId::Builtin(winc_keymap::Action::GitShowLog);
            let pill = app.bar_button_rect(button).unwrap();
            app.on_mouse_move(pill.x + 4.0, pill.y + 4.0);
            app.overlays.tooltip.since = Some(
                std::time::Instant::now()
                    - winc_theme::TOOLTIP_DELAY
                    - crate::app::animation::TOOLTIP_FADE,
            );
            shoot(&mut app, "git-panel-status");
            // 设置 → Git 中的「日志位置」。
            app.open_settings();
            app.settings_show_page(winc_layout::SettingsPage::Git);
            app.settle_animations();
            shoot(&mut app, "git-panel-settings");
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// 从状态栏打开的分支选择器盖在面板模式的 Git 面板上，滚轮落在选择器上时滚动选择器的列表。
#[test]
fn the_wheel_over_the_status_branch_picker_scrolls_the_picker() {
    use crate::app::scroll::ScrollTarget;

    let Some((mut app, root)) = panel_app("git-panel-picker-wheel", false) else {
        return;
    };
    app.open_branch_picker(crate::app::GitAnchor::Status);
    paint(&mut app);
    let picker = app.layout.picker;
    let (x, y) = (picker.x + picker.w / 2.0, picker.y + picker.h / 2.0);
    assert!(app.in_git_panel(x, y), "选择器应盖在 Git 面板上");
    assert_eq!(app.scroll_target_at(x, y), ScrollTarget::Picker);
    let _ = std::fs::remove_dir_all(&root);
}

/// 面板模式下每个仓库的 Git 日志是面板标题行中各自的标签：换仓库时保留原来的标签，
/// 点标签旁的「+」选择仓库为它打开日志标签，点标签切回来时当前仓库跟回去，日志也还在。
#[test]
fn panel_keeps_a_log_tab_for_each_repository() {
    use crate::app::input::context_menu::MenuCommand;
    let Some((mut app, a, b)) = super::commit::two_repositories("git-panel-repositories", false)
    else {
        return;
    };
    app.config.git_log_placement = Some(winc_config::LogPlacement::Panel);
    app.git.panel.docked = true;
    app.git_refresh();
    history_wait(&mut app, |app| {
        app.git.repositories.len() >= 2 && app.git.root.as_ref() == Some(&a)
    });
    app.run_action(Action::GitShowLog);
    history_wait(&mut app, |app| {
        app.log_view().is_some_and(|v| !v.commits.is_empty())
    });
    paint(&mut app);
    assert_eq!(app.git.panel.docs.len(), 1);
    assert_eq!(app.active_log_root(), Some(a.as_path()));

    // 标题行的「+」菜单选 b：为 b 新建一个面板里的日志标签，a 的标签留在原处。
    paint(&mut app);
    assert!(
        app.hits
            .git_panel
            .iter()
            .any(|(_, hit)| *hit == PanelHit::NewLog)
    );
    let index_b = app.git.repositories.iter().position(|r| r == &b).unwrap();
    app.press_git_panel(PanelHit::NewLog);
    app.run_menu_command(MenuCommand::LogOpen(index_b));
    history_wait(&mut app, |app| {
        app.git.root.as_ref() == Some(&b)
            && app.active_log_root() == Some(b.as_path())
            && app.log_view().is_some_and(|v| !v.commits.is_empty())
    });
    paint(&mut app);
    assert_eq!(app.git.panel.docs.len(), 2);
    let title = |app: &App, root: &Path| {
        app.git
            .panel
            .docs
            .iter()
            .find(|d| {
                d.log
                    .as_deref()
                    .is_some_and(|v| v.root.as_deref() == Some(root))
            })
            .and_then(|d| d.title.clone())
    };
    let (title_a, title_b) = (title(&app, &a).unwrap(), title(&app, &b).unwrap());
    assert!(title_a.ends_with('a'), "{title_a}");
    assert!(title_b.ends_with('b'), "{title_b}");

    // 点面板标题行中 a 的标签切回去：当前仓库跟回 a，b 的标签仍在。
    let at_a = app
        .git
        .panel
        .docs
        .iter()
        .position(|d| {
            d.log
                .as_ref()
                .is_some_and(|v| v.root.as_deref() == Some(a.as_path()))
        })
        .unwrap();
    app.select_panel_log(at_a);
    history_wait(&mut app, |app| app.git.root.as_ref() == Some(&a));
    assert_eq!(app.git.panel.docs.len(), 2);
    assert_eq!(app.active_log_root(), Some(a.as_path()));
    assert!(app.log_view().is_some_and(|v| !v.commits.is_empty()));
    let _ = std::fs::remove_dir_all(a.parent().unwrap());
}

/// 只有一个仓库时，面板标题行的日志标签旁没有「+」。
#[test]
fn panel_plus_shows_only_with_multiple_repositories() {
    let Some((mut app, root)) = panel_app("git-panel-single-repository", false) else {
        return;
    };
    assert_eq!(app.git.repositories.len(), 1);
    paint(&mut app);
    assert!(
        !app.hits
            .git_panel
            .iter()
            .any(|(_, hit)| *hit == PanelHit::NewLog)
    );
    let _ = std::fs::remove_dir_all(&root);
}
