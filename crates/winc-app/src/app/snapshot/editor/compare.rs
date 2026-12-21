//! 当前文档与剪贴板、与已保存的版本比较：打开的差异标签、右侧随文档编辑，以及无法比较时的提示。

use winc_editor::diff_view::DiffView;

use crate::keymap::Action;

use super::*;

/// 当前标签的差异视图。
fn active_view(app: &App) -> &DiffView {
    app.editor.active().unwrap().diff.as_deref().unwrap()
}

#[test]
fn file_comparison_copies_hunks_in_both_directions_as_undoable_edits() {
    use crate::app::DiffTarget;
    use crate::app::input::context_menu::{MenuCommand, MenuEntry, MenuTarget};
    use winc_editor::diff_view::{LEFT, RIGHT};

    let dir = sample_folder("compare-transfer");
    let left = dir.join("left.txt");
    let right = dir.join("right.txt");
    let left_text = "左一\n共同一\n共同行二\n左二\n";
    let right_text = "右一\n共同一\n共同行二\n右二\n";
    std::fs::write(&left, left_text).unwrap();
    std::fs::write(&right, right_text).unwrap();
    let mut app = app_with(&dir, false);
    app.open_path(&right);
    app.run(Command::Insert("未保存\n".into()));
    let right_id = app.editor.active().unwrap().id;

    app.compare_files(&left, &right);
    let compare_id = app.editor.active().unwrap().id;
    assert!(
        active_view(&app)
            .new
            .text
            .to_string()
            .starts_with("未保存\n")
    );
    paint(&mut app);
    let arrow = app
        .hits
        .diff
        .iter()
        .find(|(_, target)| *target == DiffTarget::CopyHunk(1, RIGHT))
        .unwrap()
        .0;
    click(&mut app, (arrow.x + 5.0, arrow.y + 5.0));
    let right_after = format!("未保存\n{}", right_text.replace("右二", "左二"));
    assert_eq!(active_view(&app).new.text.to_string(), right_after);
    assert_eq!(active_view(&app).hunks.len(), 1);

    app.go_to_hunk(0);
    app.open_context_menu(MenuTarget::Diff(compare_id, false), (0.0, 0.0));
    let entries = &app.overlays.context_menu.as_ref().unwrap().entries;
    for command in [MenuCommand::DiffCopyToLeft, MenuCommand::DiffCopyToRight] {
        assert!(
            entries
                .iter()
                .any(|entry| matches!(entry, MenuEntry::Item(c, true) if *c == command))
        );
    }
    app.run_menu_command(MenuCommand::DiffCopyToLeft);
    assert!(active_view(&app).is_identical());
    assert_eq!(app.editor.active().unwrap().id, compare_id);
    let left_index = app
        .editor
        .documents
        .iter()
        .position(|doc| doc.path.as_deref() == Some(left.as_path()))
        .unwrap();
    let left_id = app.editor.documents[left_index].id;
    assert!(app.editor.document(left_id).unwrap().is_dirty());
    assert!(app.editor.document(right_id).unwrap().is_dirty());
    assert_eq!(std::fs::read_to_string(&left).unwrap(), left_text);
    assert_eq!(std::fs::read_to_string(&right).unwrap(), right_text);

    app.activate_tab(left_index);
    app.run(Command::Undo);
    app.activate_tab(app.editor.index_of(compare_id).unwrap());
    paint(&mut app);
    assert_eq!(active_view(&app).side(LEFT).text.to_string(), left_text);
    app.activate_tab(app.editor.index_of(right_id).unwrap());
    app.run(Command::Undo);
    assert_eq!(
        app.editor
            .active()
            .unwrap()
            .text()
            .rope()
            .unwrap()
            .to_string(),
        format!("未保存\n{right_text}")
    );

    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_file_changed_after_comparison_is_refreshed_before_copying() {
    let dir = sample_folder("compare-transfer-stale");
    let left = dir.join("left.txt");
    let right = dir.join("right.txt");
    std::fs::write(&left, "左\n").unwrap();
    std::fs::write(&right, "右\n").unwrap();
    let mut app = app_with(&dir, false);
    app.compare_files(&left, &right);
    std::fs::write(&right, "在别处修改\n右\n").unwrap();

    app.go_to_hunk(0);
    assert!(app.run_action(Action::DiffCopyToRight));
    assert_eq!(active_view(&app).new.text.to_string(), "在别处修改\n右\n");
    // 为复制而打开的文件没有改动，复制被拒绝后随即关掉。
    assert!(
        !(app.editor.documents.iter()).any(|doc| doc.path.as_ref() == Some(&right)),
        "复制被拒绝后不应留下目标文件的标签"
    );

    app.go_to_hunk(0);
    assert!(app.run_action(Action::DiffCopyToRight));
    assert!(active_view(&app).is_identical());
    assert_eq!(std::fs::read_to_string(&right).unwrap(), "在别处修改\n右\n");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn successive_copies_can_be_undone_and_redone_in_the_same_comparison() {
    let dir = sample_folder("compare-successive-copy-history");
    let before = "left a\nsame 1\nsame 2\nsame 3\nsame 4\nleft b\n";
    let after = "right a\nsame 1\nsame 2\nsame 3\nsame 4\nright b\n";
    let left = dir.join("left.txt");
    let right = dir.join("right.txt");
    std::fs::write(&left, before).unwrap();
    std::fs::write(&right, after).unwrap();
    let mut app = app_with(&dir, false);
    app.compare_files(&left, &right);
    assert_eq!(active_view(&app).hunks.len(), 2);
    for _ in 0..2 {
        app.go_to_hunk(0);
        assert!(app.run_action(Action::DiffCopyToRight));
    }
    assert!(active_view(&app).is_identical());
    let right_index = app
        .editor
        .documents
        .iter()
        .position(|doc| doc.path.as_ref() == Some(&right))
        .unwrap();
    app.editor.documents[right_index].readonly = true;
    assert!(app.run_action(Action::Undo));
    assert!(active_view(&app).is_identical());
    app.editor.documents[right_index].readonly = false;
    for _ in 0..2 {
        assert!(app.run_action(Action::Undo));
    }
    assert_eq!(active_view(&app).new.text.to_string(), after);
    app.editor.documents[right_index].readonly = true;
    assert!(app.run_action(Action::Redo));
    assert_eq!(active_view(&app).new.text.to_string(), after);
    app.editor.documents[right_index].readonly = false;
    for _ in 0..2 {
        assert!(app.run_action(Action::Redo));
    }
    assert!(active_view(&app).is_identical());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rejected_undo_does_not_clear_another_file_pairs_history() {
    let dir = sample_folder("compare-pair-rejected-undo");
    let original = "right a\nsame 1\nsame 2\nsame 3\nsame 4\nright b\n";
    let content = "left a\nsame 1\nsame 2\nsame 3\nsame 4\nleft b\n";
    let paths = ["A", "B"].map(|name| {
        let sub = dir.join(name);
        std::fs::create_dir_all(&sub).unwrap();
        let [left, right] = [sub.join("left.txt"), sub.join("right.txt")];
        std::fs::write(&left, content).unwrap();
        std::fs::write(&right, original).unwrap();
        [left, right]
    });
    let [[a_left, a_right], [b_left, b_right]] = paths;
    let mut app = app_with(&dir, false);
    let mut copy = |left: &std::path::Path, right: &std::path::Path| {
        app.compare_files(left, right);
        assert_eq!(active_view(&app).hunks.len(), 2);
        app.go_to_hunk(0);
        assert!(app.run_action(Action::DiffCopyToRight));
        assert_eq!(active_view(&app).hunks.len(), 1);
        app.editor.active().unwrap().id
    };
    let compare = copy(&a_left, &a_right);
    assert_eq!(compare, copy(&b_left, &b_right));
    let at = app
        .editor
        .documents
        .iter()
        .position(|d| d.path.as_ref() == Some(&b_right))
        .unwrap();
    app.activate_tab(at);
    app.run(Command::Insert("unrelated edit\n".into()));
    app.activate_tab(app.editor.index_of(compare).unwrap());
    assert!(app.run_action(Action::Undo));
    app.compare_files(&a_left, &a_right);
    assert_eq!(app.editor.active().unwrap().id, compare);
    assert!(app.run_action(Action::Undo));
    assert_eq!(active_view(&app).new.text.to_string(), original);
    std::fs::remove_dir_all(dir).unwrap();
}
