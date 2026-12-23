//! 竖向终端标签的布局、滚动与拖动，及终端内容区域的隔离。

use super::*;
use crate::app::input::context_menu::{MenuCommand, MenuEntry, MenuTarget};

/// 打开第一个目录时只替换没有输入过内容的终端，用过的保留。
#[test]
fn opening_the_first_folder_keeps_used_terminals() {
    let dir = sample_folder("terminal-first-folder");
    for typed in [false, true] {
        let mut app = blank_app(false);
        show_terminal(&mut app, "");
        let id = app.terminal.tabs[0].id;
        app.terminal.tabs[0].typed = typed;
        app.open_path(&dir);
        let kept = app.terminal.all_tabs().any(|tab| tab.id == id);
        assert_eq!(kept, typed, "typed = {typed}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 多文件夹工作区中新建终端时，优先使用当前活动文件所属工作区文件夹的根目录；
/// 未命名文档或不属于任何工作区文件夹的外部文件回退到主目录。
#[test]
fn new_terminal_uses_active_file_workspace_folder() {
    use winc_pty::protocol::ToHelper;

    let dir_a = sample_folder("terminal-multi-a");
    let dir_b = sample_folder("terminal-multi-b");
    let outside = sample_folder("terminal-multi-outside");
    let nested = dir_b.join("sub");
    std::fs::create_dir_all(&nested).unwrap();
    let nested_file = nested.join("main.rs");
    std::fs::write(&nested_file, "fn main() {}\n").unwrap();
    let outside_file = outside.join("other.rs");
    std::fs::write(&outside_file, "fn other() {}\n").unwrap();

    let mut app = app_with(&dir_a.join("short.rs"), false);
    app.config.terminal_enabled = Some(true);
    app.add_folder(&dir_b);
    app.relayout();
    let log = app.attach_recording_helper(&dir_a);

    let root_a = app.editor.root().unwrap().to_path_buf();
    let root_b = app
        .editor
        .workspace
        .as_ref()
        .unwrap()
        .extra_folders()
        .first()
        .unwrap()
        .clone();

    let last_spawn_cwd = |app: &App| {
        app.sent_to_helper(&log)
            .into_iter()
            .rev()
            .find_map(|msg| match msg {
                ToHelper::Spawn { cwd, .. } => Some(cwd),
                _ => None,
            })
            .expect("应该发了 Spawn")
    };

    // 活动文件在附加目录的子目录里：新终端应进入附加目录的根目录。
    app.open_path(&nested_file);
    app.new_terminal_tab();
    app.relayout();
    assert_eq!(last_spawn_cwd(&app), root_b.to_str().unwrap().as_bytes());

    // 未命名文档：回退到主目录。
    app.new_file();
    app.new_terminal_tab();
    app.relayout();
    assert_eq!(last_spawn_cwd(&app), root_a.to_str().unwrap().as_bytes());

    // 外部文件：回退到主目录。
    app.open_path(&outside_file);
    app.new_terminal_tab();
    app.relayout();
    assert_eq!(last_spawn_cwd(&app), root_a.to_str().unwrap().as_bytes());

    let _ = std::fs::remove_dir_all(&dir_a);
    let _ = std::fs::remove_dir_all(&dir_b);
    let _ = std::fs::remove_dir_all(&outside);
}

/// 终端标签默认使用竖向列表，`terminal.verticalTabs: false` 时回到顶部。
#[test]
fn terminal_tabs_are_vertical_by_default() {
    let mut app = blank_app(false);
    assert!(app.terminal_vertical_tabs());
    app.config.terminal_vertical_tabs = Some(false);
    assert!(!app.terminal_vertical_tabs());

    let dir = sample_folder("terminal-vertical-default");
    let mut app = app_with(&dir.join("short.rs"), false);
    let _term = show_terminal(&mut app, "line\r\n");
    paint(&mut app);
    assert!(app.terminal_tab_list().is_some());
    app.config.terminal_vertical_tabs = Some(false);
    paint(&mut app);
    assert!(app.terminal_tab_list().is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

/// 拆分的标签在竖向列表中：组名行的拆分图标与普通标签行的终端图标对齐在同一列。
#[test]
fn split_group_icon_aligns_with_plain_tab_icons() {
    use crate::app::terminal::HeaderHit;

    let dir = sample_folder("terminal-list-split-align");
    let mut app = app_with(&dir.join("short.rs"), false);
    let _ = show_terminal(&mut app, "$ ");
    let _ = add_tab(&mut app, "zsh", "$ ");
    let _ = add_tab(&mut app, "zsh", "$ ");
    // 第一个标签拆成两个终端，第二个标签仍是普通的一行；正在看拆分的标签。
    let pane = app.terminal.tabs.remove(1);
    app.terminal.tabs[0].insert_pane(pane, None);
    app.terminal.active = 0;
    paint(&mut app);

    let row = |app: &App, index: usize| -> Rect {
        (app.hits.terminal.iter())
            .find(|(_, hit)| *hit == HeaderHit::Tab(index))
            .map(|(rect, _)| *rect)
            .expect("列表里有这一行")
    };
    let group = row(&app, 0);
    let plain = row(&app, 1);
    assert!(group.y + group.h <= plain.y, "拆分组在上面，普通标签在下面");

    // 比较两行图标笔画的最左像素列：组名行不应比普通标签行偏左。
    let image = app.frame.renderer.as_ref().unwrap().snapshot().unwrap();
    let width = image.width as usize;
    let icon_left = |row: Rect| -> usize {
        let top = ((row.y + 2.0) * SCALE) as usize;
        let bottom = ((row.y + row.h - 2.0) * SCALE) as usize;
        let bg = image.pixels[top * width + ((row.x + 1.0) * SCALE) as usize];
        let left = ((row.x + 2.0) * SCALE) as usize;
        let right = ((row.x + 30.0) * SCALE) as usize;
        (left..right)
            .find(|&x| (top..bottom).any(|y| image.pixels[y * width + x] != bg))
            .expect("行里应画出图标")
    };
    assert_eq!(icon_left(group), icon_left(plain));
    let _ = std::fs::remove_dir_all(&dir);
}

/// 项目有多个目录时，新建终端菜单列出各目录，选择后在该目录新建终端。
#[test]
fn multiple_project_folders_can_be_chosen_when_opening_a_terminal() {
    let main = sample_folder("terminal-folder-menu-main");
    let extra = sample_folder("terminal-folder-menu-extra");
    let mut app = app_with(&main.join("short.rs"), false);
    app.config.terminal_enabled = Some(true);
    app.add_folder(&extra);
    assert!(app.terminal_menu_shown());
    let folders = app.terminal_folder_list();
    assert_eq!(folders.len(), 2);
    assert_eq!(folders[0].name, "terminal-folder-menu-main");
    assert_eq!(folders[1].name, "terminal-folder-menu-extra");

    app.open_context_menu(MenuTarget::TerminalShells, (10.0, 10.0));
    let menu = app.overlays.context_menu.take().unwrap();
    let commands: Vec<MenuCommand> = (menu.entries.into_iter())
        .filter_map(|entry| match entry {
            MenuEntry::Item(command, true) => Some(command),
            _ => None,
        })
        .collect();
    assert!(commands.contains(&MenuCommand::NewTerminalFolder(0)));
    assert!(commands.contains(&MenuCommand::NewTerminalFolder(1)));

    app.new_terminal_in_project_folder(1);
    assert_eq!(app.terminal.want.len(), 1);
    assert_eq!(
        String::from_utf8_lossy(&app.terminal.want[0]),
        extra.to_string_lossy()
    );
    for dir in [&main, &extra] {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// 未命名的标签打开重命名时预填当前显示名，未修改直接确认不会把自动名称固化成自定义名称。
#[test]
fn renaming_an_unnamed_tab_keeps_its_automatic_label() {
    let dir = sample_folder("terminal-rename-label");
    let mut app = app_with(&dir.join("short.rs"), false);
    show_terminal(&mut app, "prompt");
    let cwd = dir.to_string_lossy().into_owned().into_bytes();
    app.terminal.tabs[0].cwd = cwd;

    let label = app.terminal_tab_label(&app.terminal.tabs[0]);
    assert_eq!(label, "terminal-rename-label");
    app.open_terminal_rename(0);
    assert_eq!(app.terminal.rename.as_ref().unwrap().1.text(), label);
    app.finish_terminal_rename(true);
    assert!(app.terminal.tabs[0].name.is_empty());
    assert_eq!(app.terminal_tab_label(&app.terminal.tabs[0]), label);

    app.open_terminal_rename(0);
    app.terminal.rename.as_mut().unwrap().1.set_text("ops");
    app.finish_terminal_rename(true);
    assert_eq!(app.terminal.tabs[0].name, "ops");
    assert_eq!(
        app.terminal_tab_label(&app.terminal.tabs[0]),
        "ops · terminal-rename-label"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 标签显示自定义名称（没有自定义名称时是项目目录名）加工作目录最后一段；悬停提示完整路径。
#[test]
fn terminal_tabs_show_names_and_last_path_segment_with_full_path_tooltip() {
    use crate::app::terminal::HeaderHit;

    let main = sample_folder("terminal-label-main");
    let extra = sample_folder("terminal-label-extra");
    let file = main.join("team.winc-project");
    let text = "{\n    \"folders\": [\n        { \"path\": \".\", \"name\": \"前端\" },\n        { \"path\": \"../terminal-label-extra\", \"name\": \"后端\" }\n    ],\n    \"terminals\": [\n        { \"name\": \"web\", \"folder\": \"前端\" },\n        { \"folder\": \"后端\" }\n    ]\n}\n";
    std::fs::write(&file, text).unwrap();

    let mut app = blank_app(false);
    app.config.terminal_enabled = Some(true);
    let _log = app.attach_recording_helper(&main);
    app.open_from_outside(&file);
    paint(&mut app);
    assert_eq!(app.terminal.tabs.len(), 2);
    let labels: Vec<String> = (app.terminal.tabs.iter())
        .map(|tab| app.terminal_tab_label(tab))
        .collect();
    assert_eq!(
        labels,
        ["web · terminal-label-main", "后端 · terminal-label-extra"]
    );
    assert_eq!(
        app.terminal.tabs[0].cwd_full_path(),
        Some(main.to_string_lossy().into_owned())
    );
    assert_eq!(
        app.terminal.tabs[1].cwd_full_path(),
        Some(extra.to_string_lossy().into_owned())
    );

    // 悬停在第一个标签上显示完整路径。
    let tab = app
        .hits
        .terminal
        .iter()
        .find(|(_, hit)| *hit == HeaderHit::Tab(0))
        .map(|(rect, _)| *rect)
        .expect("有第一个标签的命中区域");
    app.on_mouse_move(tab.x + tab.w / 2.0, tab.y + tab.h / 2.0);
    assert_eq!(app.pointer.hover, Hover::TerminalHeader(HeaderHit::Tab(0)));
    app.overlays.tooltip.since = Some(
        std::time::Instant::now() - winc_theme::TOOLTIP_DELAY - crate::app::animation::TOOLTIP_FADE,
    );
    paint(&mut app);
    let tip = app
        .overlays
        .tooltip
        .last
        .borrow()
        .as_ref()
        .map(|(_, label, _)| label.clone());
    assert_eq!(tip, Some(main.to_string_lossy().into_owned()));

    // 横向标签栏同样显示完整路径。
    app.config.terminal_vertical_tabs = Some(false);
    paint(&mut app);
    let tab = app
        .hits
        .terminal
        .iter()
        .find(|(_, hit)| *hit == HeaderHit::Tab(0))
        .map(|(rect, _)| *rect)
        .expect("有横向第一个标签的命中区域");
    app.on_mouse_move(tab.x + tab.w / 2.0, tab.y + tab.h / 2.0);
    app.overlays.tooltip.since = Some(
        std::time::Instant::now() - winc_theme::TOOLTIP_DELAY - crate::app::animation::TOOLTIP_FADE,
    );
    paint(&mut app);
    let tip = app
        .overlays
        .tooltip
        .last
        .borrow()
        .as_ref()
        .map(|(_, label, _)| label.clone());
    assert_eq!(tip, Some(main.to_string_lossy().into_owned()));

    for dir in [&main, &extra] {
        let _ = std::fs::remove_dir_all(dir);
    }
}
