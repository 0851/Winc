//! 从提交视图拖动文件到终端窗格。

use super::*;
use crate::app::snapshot::terminal::show_terminal;
use crate::app::terminal::shell_quote;
use winit::window::CursorIcon;

fn file_point(app: &App, target: CommitTarget) -> (f32, f32) {
    let row = app
        .hits
        .commit
        .iter()
        .find(|(_, t)| *t == target)
        .unwrap()
        .0;
    (row.x + row.w / 2.0, row.y + row.h / 2.0)
}

#[test]
fn dragging_a_git_selection_types_quoted_paths_in_the_target_terminal_pane() {
    let Some((mut app, root)) = git_app("git-file-drag-terminal", false) else {
        return;
    };
    let main = root.join("src/main.rs");
    let spaced = root.join("src/two words.rs");
    std::fs::rename(root.join("src/new.rs"), &spaced).unwrap();
    app.git_refresh();
    show_terminal(&mut app, "$ ");
    let log = app.attach_recording_helper(&root.join(".git"));
    let left_id = app.terminal.tab().unwrap().id;
    app.run_action(Action::SplitTerminal);
    let right_id = app.terminal.tab().unwrap().id;
    assert_ne!(left_id, right_id);
    app.run_action(Action::ShowCommit);
    paint(&mut app);
    let tabs = app.editor.documents.len();
    let from = file_point(&app, CommitTarget::File(1));
    app.select_commit_files(vec![main.clone(), spaced.clone()]);
    app.on_mouse_move(from.0, from.1);
    app.on_mouse_down(MouseButton::Left);
    assert_eq!(app.editor.documents.len(), tabs);
    let left = app.with_terminal_pane(0, |app| app.terminal_view());
    app.on_mouse_move(left.x + 5.0, left.y + 5.0);
    assert_eq!(
        app.commit_dragging().unwrap().paths,
        [main.clone(), spaced.clone()]
    );
    assert_eq!(app.pointer.cursor_icon, CursorIcon::Copy);
    shoot_if_asked(&mut app, "git-drag-terminal");
    app.on_mouse_up(MouseButton::Left);

    let expected = format!("{} {} ", shell_quote(&main), shell_quote(&spaced));
    assert_eq!(app.input_sent_to(&log, left_id), expected.as_bytes());
    assert!(app.input_sent_to(&log, right_id).is_empty());
    assert_eq!(app.focus, Focus::Terminal);
    assert_eq!(app.editor.documents.len(), tabs);
    assert!(app.commit_dragging().is_none());

    // 拖到自定义变更列表时仍然移动选区，终端不应再收到输入。
    assert!(app.create_changelist(root.clone(), "Review", Vec::new(), true));
    let list = app.git.commit.active_changelist(&root).unwrap();
    paint(&mut app);
    let from = file_point(&app, CommitTarget::File(0));
    let to = file_point(&app, CommitTarget::Group(CommitGroup::Custom(list)));
    app.on_mouse_move(from.0, from.1);
    app.on_mouse_down(MouseButton::Left);
    app.on_mouse_move(to.0, to.1);
    app.on_mouse_up(MouseButton::Left);
    for path in [&main, &spaced] {
        assert_eq!(app.git.commit.file_changelist(&root, path), Some(list));
    }
    assert_eq!(app.input_sent_to(&log, left_id), expected.as_bytes());
}

#[test]
fn another_repository_file_can_be_dropped_in_an_editor_terminal() {
    let Some((mut app, a, b)) = others::two_repositories("git-file-drag-other", false) else {
        return;
    };
    app.state.commit_all_repositories = Some(true);
    show_terminal(&mut app, "$ ");
    let log = app.attach_recording_helper(&a.join(".git"));
    let id = app.terminal.tab().unwrap().id;
    app.move_terminal_to_editor();
    app.run_action(Action::ShowCommit);
    paint(&mut app);
    let from = file_point(&app, CommitTarget::OtherFile(1, 0));
    let terminal = app.terminal_view();
    let drop_at = (terminal.x + 5.0, terminal.y + 5.0);
    app.on_mouse_move(from.0, from.1);
    app.on_mouse_down(MouseButton::Left);
    app.on_mouse_move(drop_at.0, drop_at.1);
    app.on_mouse_move(from.0, from.1);
    assert_eq!(app.pointer.cursor_icon, CursorIcon::NotAllowed);
    app.on_mouse_up(MouseButton::Left);
    assert!(app.terminal_in_editor());
    assert!(app.input_sent_to(&log, id).is_empty());

    app.on_mouse_down(MouseButton::Left);
    app.on_mouse_move(drop_at.0, drop_at.1);
    app.cursor_left();
    app.on_mouse_up(MouseButton::Left);
    assert!(app.input_sent_to(&log, id).is_empty());

    app.on_mouse_move(from.0, from.1);
    app.on_mouse_down(MouseButton::Left);
    app.on_mouse_move(drop_at.0, drop_at.1);
    app.on_mouse_up(MouseButton::Left);
    assert_eq!(
        app.input_sent_to(&log, id),
        format!("{} ", shell_quote(&b.join("src/main.rs"))).as_bytes()
    );
    assert_eq!(app.git.root.as_ref(), Some(&a));
    assert!(app.terminal_in_editor());
    assert!(app.editor.documents.iter().all(|d| d.diff.is_none()));
}
