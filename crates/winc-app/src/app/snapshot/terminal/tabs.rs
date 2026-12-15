//! 竖向终端标签的布局、滚动与拖动，及终端内容区域的隔离。

use super::*;
use crate::app::terminal::HeaderHit;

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

/// 标签栏上第 `i` 个终端标签的命中区域宽度。
fn header_tab_width(app: &App, i: usize) -> f32 {
    let hit = (app.hits.terminal.iter()).find(|(_, hit)| *hit == HeaderHit::Tab(i));
    hit.expect("标签应该在标签栏里").0.w
}

/// 横向标签的宽度随名字：短名字不被拉宽，长名字不超过上限，放不下时按名字宽度一起收窄但不窄于
/// 最小宽度。命中区域、拖动和滚动用的宽度与绘制的一致。
#[test]
fn terminal_tabs_follow_their_labels() {
    use crate::app::terminal::strip::{TAB_MAX, TAB_SQUEEZED};
    let mut app = blank_app(false);
    show_terminal(&mut app, "");
    add_tab(&mut app, "node server.js", "");
    add_tab(&mut app, &"x".repeat(60), "");
    paint(&mut app);
    let widths: Vec<f32> = (0..3).map(|i| header_tab_width(&app, i)).collect();
    assert_eq!(widths, app.terminal.strip.sizes);
    assert!(widths[0] < 100.0, "短名字不被拉宽：{widths:?}");
    assert!(widths[0] < widths[1] && widths[1] < widths[2], "{widths:?}");
    assert_eq!(widths[2], TAB_MAX);
    assert!(widths.iter().all(|w| w.fract() == 0.0), "{widths:?}");

    for _ in 0..6 {
        add_tab(&mut app, "node server.js", "");
    }
    paint(&mut app);
    let crowded = &app.terminal.strip.sizes;
    assert_eq!(crowded[0], widths[0], "短名字保持原宽：{crowded:?}");
    assert!(crowded[2] < widths[2], "最宽的先收窄：{crowded:?}");
    assert!(crowded.iter().all(|&w| w >= TAB_SQUEEZED), "{crowded:?}");
    let visible = (0..crowded.len()).map(|i| header_tab_width(&app, i));
    assert!(visible.zip(crowded).all(|(hit, &size)| hit == size));
}
