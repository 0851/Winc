//! 「未提交的更改」标签：各段的顺序和比较的内容、跨文件跳转、折叠、与差异标签对等的操作、
//! 合并差异视图的开关、滚动中的排版，以及跟随 Git 状态和编辑器更新。

use super::*;
use crate::app::git::combined::Body;
use winc_editor::diff_view::RIGHT;

/// 第 `i` 段上一帧画出的差异部件。
fn section_hits(app: &App, i: usize) -> Vec<(Rect, DiffTarget)> {
    let tab = app.combined_tab().unwrap();
    (tab.section_hits.iter())
        .find(|(at, _)| *at == i)
        .map(|(_, hits)| hits.clone())
        .unwrap_or_default()
}

/// 第 `i` 段的差异。
fn view(app: &App, i: usize) -> &winc_editor::diff_view::DiffView {
    match &app.combined_tab().unwrap().sections[i].body {
        Body::Ready(view) => view,
        _ => panic!("第 {i} 段还没有差异"),
    }
}

/// 在仓库里加三个 40 行的新文件 `src/big_0.rs` … `src/big_2.rs`，标签比一屏长。
fn add_big_files(root: &Path) {
    let text: String = (0..40).map(|i| format!("let line_{i} = {i};\n")).collect();
    for i in 0..3 {
        std::fs::write(root.join(format!("src/big_{i}.rs")), &text).unwrap();
    }
}

/// 路径以 `name` 结尾的那一段在第几段。
fn section_of(app: &App, name: &str) -> usize {
    let sections = &app.combined_tab().unwrap().sections;
    sections
        .iter()
        .position(|s| s.path.ends_with(name))
        .unwrap()
}

/// 第 `i` 段的差异（借用 `app` 的另一份写法，方便在可变借用之后再取）。
fn view_of(app: &App, i: usize) -> &winc_editor::diff_view::DiffView {
    view(app, i)
}

/// 「未提交的更改」标签的样子：浅色和深色，开头和滚到中间（段头吸顶）。
///
/// 运行：`cargo test -p winc-app shoot_combined -- --ignored`，图片写到 `WINC_SNAPSHOT_DIR`
/// （默认为临时目录下的 `winc-snapshots`）。
#[test]
#[ignore = "截图，手动运行"]
fn shoot_combined() {
    for dark in [false, true] {
        let Some((mut app, root)) = git_app_in("git-combined-shot", true, dark) else {
            return;
        };
        add_big_files(&root);
        app.git_refresh();
        app.show_commit();
        assert!(app.run_action(Action::GitShowAllChanges));
        paint(&mut app);
        let theme = if dark { "dark" } else { "light" };
        shoot(&mut app, &format!("combined-{theme}"));
        let starts = app.combined_starts();
        app.set_active_scroll(starts[1] + 6.0);
        // 鼠标停在吸顶的段头上，露出它的按钮。
        let body = app.combined_parts().body;
        app.on_mouse_move(body.x + body.w / 2.0, body.y + 20.0);
        shoot(&mut app, &format!("combined-scrolled-{theme}"));
    }
}

/// 在某一段里与差异标签一样操作：点勾选框把这一处移出提交、文件成为部分提交；点进右侧的文字
/// 放下光标，键入的文字写进这个文件。
#[test]
fn sections_stage_and_edit_like_the_diff_tab() {
    let Some((mut app, root)) = git_app("git-combined-edit", true) else {
        return;
    };
    assert!(app.run_action(Action::GitShowAllChanges));
    paint(&mut app);
    let main = section_of(&app, "src/main.rs");
    let check = (section_hits(&app, main).into_iter())
        .find(|(_, t)| *t == DiffTarget::Include(0))
        .unwrap()
        .0;
    click(&mut app, (check.x + check.w / 2.0, check.y + check.h / 2.0));
    let status = app.git.status.as_ref().unwrap();
    let entry = status
        .entries
        .iter()
        .find(|e| e.path.ends_with("src/main.rs"))
        .unwrap();
    assert_eq!(app.git.commit.file_state(entry), Some(false));

    // 点在第一行的文字上放下只读光标，键入一个字时才打开 `src/main.rs`，字写进它的文档。
    paint(&mut app);
    let (area, _) = app.combined_section_area(main).unwrap();
    let view = view(&app, main);
    let parts = crate::app::diff_parts(area, view, app.metrics.cell, app.diff.split_share);
    let text = parts.panes[RIGHT].text;
    let at = (text.x + 8.0, text.y + app.fonts.line_height / 2.0);
    click(&mut app, at);
    assert!(!view_of(&app, main).editing);
    assert!(app.diff_edit_text("x"));
    let path = winc_editor::canonical_path(&root.join("src/main.rs"));
    let doc = app
        .editor
        .documents
        .iter()
        .find(|d| d.path.as_deref() == Some(path.as_path()));
    let first = doc.and_then(|d| d.text_range(0, 1));
    assert_eq!(first.as_deref(), Some("x"), "没有写进文件");
}

/// 回归：在某一段里放下光标后 Git 状态刷新、前面多了一个文件：按键仍然交给原来那个文件的段，
/// 不交给现在排在原位置上的另一个文件。
#[test]
fn the_current_section_follows_its_file_across_refreshes() {
    let Some((mut app, root)) = git_app("git-combined-current", true) else {
        return;
    };
    add_big_files(&root);
    app.git_refresh();
    assert!(app.run_action(Action::GitShowAllChanges));
    let i = section_of(&app, "src/big_1.rs");
    app.set_active_scroll(app.combined_heads()[i]);
    paint(&mut app);
    let (area, _) = app.combined_section_area(i).unwrap();
    let parts = crate::app::diff_parts(area, view(&app, i), app.metrics.cell, app.diff.split_share);
    let text = parts.panes[RIGHT].text;
    let at = (text.x + 8.0, text.y + app.fonts.line_height / 2.0);
    click(&mut app, at);
    assert_eq!(app.combined_tab().unwrap().current, Some(i));

    // 排在它前面的新文件。
    std::fs::write(root.join("src/big_00.rs"), "let a = 1;\n").unwrap();
    app.git_refresh();
    let current = app.combined_tab().unwrap().current.unwrap();
    assert_ne!(current, i, "新文件应排在前面");
    assert_eq!(current, section_of(&app, "src/big_1.rs"));
}

#[test]
fn buffered_input_returns_only_to_its_combined_section() {
    use crate::app::diff::DeferredTyping;

    let Some((mut app, root)) = git_app("combined-deferred-current", true) else {
        return;
    };
    let path = winc_editor::canonical_path(&root.join("src/main.rs"));
    app.open_path(&path);
    let source = app.editor.active().unwrap().id;
    assert!(app.run_action(Action::GitShowAllChanges));
    let section = section_of(&app, "src/main.rs");
    paint(&mut app);
    let (area, _) = app.combined_section_area(section).unwrap();
    let parts = crate::app::diff_parts(
        area,
        view(&app, section),
        app.metrics.cell,
        app.diff.split_share,
    );
    let text = parts.panes[RIGHT].text;
    let at = (text.x + 8.0, text.y + app.fonts.line_height / 2.0);
    click(&mut app, at);
    assert_eq!(app.combined_tab().unwrap().current, Some(section));
    let selection = winc_editor::diff_view::ReadSelection {
        side: RIGHT,
        range: (0, 0),
    };
    app.with_combined_section(section, |app| {
        let view = app
            .editor
            .active_mut()
            .unwrap()
            .diff
            .as_deref_mut()
            .unwrap();
        view.editing = false;
        view.read_selection = Some(selection);
    })
    .unwrap();
    let section = app.combined_tab().unwrap().sections[section].id;
    let tab = app.editor.active().unwrap().id;
    let index = app.editor.index_of(source).unwrap();
    for (id, expected) in [(section ^ 1, "l"), (section, "x")] {
        app.diff.type_after_load = Some(DeferredTyping {
            tab,
            section: Some(id),
            source,
            path: path.clone(),
            selection,
            shown: app.editor.documents[index].text().rope().unwrap().clone(),
            text: "x".into(),
        });
        app.diff_source_loaded(index);
        let text = app.editor.document(source).unwrap().text_range(0, 1);
        assert_eq!(text.as_deref(), Some(expected));
    }
}

#[test]
fn ime_commit_stays_with_its_combined_diff_section() {
    use winit::event::Ime;

    let Some((mut app, root)) = git_app("combined-ime-owner", true) else {
        return;
    };
    add_big_files(&root);
    app.git_refresh();
    assert!(app.run_action(Action::GitShowAllChanges));
    let select = |app: &mut App, name: &str| {
        let section = section_of(app, name);
        app.set_active_scroll(app.combined_heads()[section]);
        paint(app);
        let (area, _) = app.combined_section_area(section).unwrap();
        let parts = crate::app::diff_parts(
            area,
            view(app, section),
            app.metrics.cell,
            app.diff.split_share,
        );
        let text = parts.panes[RIGHT].text;
        let at = (text.x + 8.0, text.y + app.fonts.line_height / 2.0);
        click(app, at);
        assert_eq!(app.combined_tab().unwrap().current, Some(section));
    };
    select(&mut app, "src/big_0.rs");
    app.on_ime(Ime::Preedit("X".into(), None));
    app.on_ime(Ime::Preedit(String::new(), None));
    select(&mut app, "src/big_1.rs");
    app.on_ime(Ime::Commit("X".into()));
    let second = winc_editor::canonical_path(&root.join("src/big_1.rs"));
    let edited = |app: &App| {
        app.editor
            .documents
            .iter()
            .find(|doc| doc.path.as_ref() == Some(&second))
            .and_then(|doc| doc.text_range(0, 1))
    };
    assert_ne!(edited(&app).as_deref(), Some("X"));
    app.on_ime(Ime::Preedit("Y".into(), None));
    app.on_ime(Ime::Commit("Y".into()));
    assert_eq!(edited(&app).as_deref(), Some("Y"));
}
