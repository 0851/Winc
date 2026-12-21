//! 通过终端工具栏、菜单和命令拆分，验证嵌套窗格的绘制、命中及 shell 尺寸。

use super::*;
use crate::app::input::context_menu::{MenuCommand, MenuTarget};
use crate::app::terminal::HeaderHit;
use winc_editor::panes::Axis;
use winc_keymap::Action;

#[test]
fn splitting_down_inside_the_right_pane_keeps_the_left_pane() {
    let dir = sample_folder("terminal-mixed-split");
    let mut app = app_with(&dir.join("short.rs"), false);
    show_terminal(&mut app, "left");
    let log = app.attach_recording_helper(&dir);
    app.terminal.height = 360.0;
    app.relayout();
    let full = app.terminal_size();

    app.run_action(Action::SplitTerminalRight);
    paint(&mut app);
    let right = app.terminal_content_card();
    let size = app.terminal_size();
    assert_eq!(size.rows, full.rows);
    assert!(size.cols < full.cols);
    let left_view = app.with_terminal_pane(0, |app| app.terminal_view());
    let button = app
        .hits
        .terminal
        .iter()
        .find(|(_, h)| *h == HeaderHit::Split(Axis::Column))
        .unwrap()
        .0;
    click(
        &mut app,
        (button.x + button.w / 2.0, button.y + button.h / 2.0),
    );
    shoot_if_asked(&mut app, "terminal-mixed-split");
    assert_eq!(app.terminal.tab().unwrap().pane_count(), 3);
    assert_eq!(app.terminal_size().cols, size.cols);
    assert!(app.terminal_size().rows < size.rows);
    assert_eq!(
        app.with_terminal_pane(0, |app| app.terminal_view()),
        left_view
    );

    app.sync_terminal();
    if let Some((_, at)) = &mut app.terminal.tabs[0].settling {
        *at -= terminal::RESIZE_SETTLE;
    }
    app.sync_terminal();
    let lower_size = app.terminal_size();
    let id = app.terminal.tab().unwrap().id;
    assert!(app.sent_to_helper(&log).iter().any(|msg| matches!(msg,
        winc_pty::protocol::ToHelper::Resize { tab, size } if *tab == id && *size == lower_size
    )));
    let lower = app.terminal_view();
    let upper = app.with_terminal_pane(1, |app| app.terminal_view());
    assert_eq!((lower.x, lower.w), (upper.x, upper.w));
    assert!(upper.bottom() < lower.y);
    let divider = &app.terminal_pane_dividers()[1];
    assert!(divider.column);
    let (x, y) = (right.x + right.w / 2.0, divider.line.y);
    assert_eq!(app.terminal_split_at(x, y), Some(1));
    assert_eq!(app.terminal_split_at(left_view.x + 10.0, y), None);
    app.on_mouse_move(x, y);
    assert_eq!(
        app.pointer.cursor_icon,
        winit::window::CursorIcon::RowResize
    );
    app.on_mouse_down(MouseButton::Left);
    app.on_mouse_move(x, y + 32.0);
    app.on_mouse_up(MouseButton::Left);
    assert!(app.terminal_view().y > lower.y + 24.0);
    let moved = app.terminal_pane_dividers()[1].line.y;
    app.pointer.last_click = None;
    click(&mut app, (x, moved));
    click(&mut app, (x, moved));
    assert_eq!(app.terminal_view().y, lower.y);

    click(&mut app, (upper.x + 10.0, upper.y + 8.0));
    assert_eq!(app.terminal.tab().unwrap().pane_at(), 1);
    app.run_action(Action::CloseTerminal);
    assert_eq!(app.terminal_content_card(), right);
    assert_eq!(
        app.with_terminal_pane(0, |app| app.terminal_view()),
        left_view
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn queued_down_split_uses_its_original_pane_and_working_directory() {
    let dir = sample_folder("terminal-queued-split");
    let mut app = app_with(&dir.join("short.rs"), false);
    show_terminal(&mut app, "left");
    let first = app.terminal.tab().unwrap().id;
    let size = app.terminal_size();
    // 辅助进程准备好之前，先在前台以外的终端打开拆分菜单，再切走。
    app.terminal.tabs[0].insert_pane(TermTab::new(2, size), None);
    app.terminal.tabs[0].split.as_mut().unwrap().others[0].cwd =
        dir.as_os_str().as_encoded_bytes().to_vec();
    let card = app.terminal_whole_card();
    app.open_context_menu(
        MenuTarget::Terminal(first, None),
        (card.x + 20.0, card.bottom() - 20.0),
    );
    app.run_menu_command(MenuCommand::SplitTerminal(Axis::Column));
    app.focus_terminal_pane(1);
    app.terminal.error = None;
    let _log = app.attach_recording_helper(&dir);
    app.relayout();
    paint(&mut app);
    let tab = app.terminal.tab().unwrap();
    assert_eq!((tab.pane_at(), tab.pane_count()), (1, 3));
    assert_eq!(tab.cwd, dir.as_os_str().as_encoded_bytes());
    assert_eq!(tab.split_order()[2].id, 2);
    let lower = app.terminal_grid();
    let upper = app.with_terminal_pane(0, |app| app.terminal_grid());
    let right = app.with_terminal_pane(2, |app| app.terminal_grid());
    assert_eq!(upper.x, lower.x);
    assert!(upper.bottom() < lower.y && lower.right() < right.x);
    // 默认方向随停靠位置改变，明确指定的上下拆分仍为上下排列。
    app.config.terminal_right = Some(true);
    app.relayout();
    let dividers = app.terminal_pane_dividers();
    assert!(dividers.iter().all(|d| d.column));
    std::fs::remove_dir_all(dir).unwrap();
}
