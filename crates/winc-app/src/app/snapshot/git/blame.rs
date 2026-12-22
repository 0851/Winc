//! 逐行追溯的测试：行号栏标注、未提交的行、悬停提示与跳到日志中的提交。

use super::*;

/// 在 `root` 中以作者 `who`（姓名、邮箱）提交 `file`，提交时间设为 `days` 天前。
fn dated_commit(root: &Path, file: &str, text: &str, message: &str, who: (&str, &str), days: i64) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let date = format!("{} +0800", now - days * 86_400);
    let path = root.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, text).unwrap();
    git_in(root, &["add", "."]);
    let ok = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["-c", &format!("user.name={}", who.0), "-c"])
        .arg(format!("user.email={}", who.1))
        .args(["commit", "-q", "-m", message])
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_DATE", &date)
        .output()
        .is_ok_and(|o| o.status.success());
    assert!(ok, "commit {message}");
}

/// 为 `src/server.rs` 生成三次提交：两个作者分别修改监听地址与连接处理，供逐行追溯使用。
fn blame_repo(root: &Path) {
    let zhang = ("张伟", "zhang@example.com");
    let alice = ("Alice Chen", "alice@example.com");
    let v1 = "use std::net::TcpListener;\n\nfn main() {\n    let listener = TcpListener::bind(\"127.0.0.1:8080\").unwrap();\n    for stream in listener.incoming() {\n        handle(stream.unwrap());\n    }\n}\n";
    dated_commit(
        root,
        "src/server.rs",
        v1,
        "服务器：监听 8080 端口",
        zhang,
        120,
    );
    let v2 = v1.replace("127.0.0.1:8080", "0.0.0.0:8080");
    dated_commit(root, "src/server.rs", &v2, "服务器：对外网开放", alice, 30);
    let v3 = v2.replace(
        "        handle(stream.unwrap());\n",
        "        let stream = stream.unwrap();\n        log::info!(\"连接 {:?}\", stream.peer_addr());\n        handle(stream);\n",
    );
    dated_commit(root, "src/server.rs", &v3, "记录每个连接的来源", zhang, 1);
}

/// 截图：逐行追溯（`blame-light`、`blame-dark`）。
#[test]
#[ignore]
fn shoot_blame() {
    for dark in [false, true] {
        let theme = if dark { "dark" } else { "light" };
        let Some((mut app, root)) = git_app_in(&format!("git-blame-shot-{theme}"), false, dark)
        else {
            return;
        };
        blame_repo(&root);
        app.git_refresh();
        app.open_path(&root.join("src/server.rs"));
        app.run_action(Action::GitBlame);
        let at = app.editor.active().unwrap().text().line_start(1);
        app.select(at, at);
        app.run(winc_editor::Command::Insert(
            "// TODO：限制并发连接数\n".into(),
        ));
        paint(&mut app);
        // 鼠标停在第 7 行（「记录每个连接的来源」）上，提示已显示。
        let l = app.layout;
        let y = l.text.y + 6.5 * app.fonts.line_height;
        app.on_mouse_move(l.gutter.x + 40.0, y);
        app.overlays.tooltip.since = Some(
            std::time::Instant::now()
                - winc_theme::TOOLTIP_DELAY
                - crate::app::animation::TOOLTIP_FADE,
        );
        shoot(&mut app, &format!("blame-{theme}"));
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[test]
fn blame_preserves_file_encoding_and_unsaved_changes() {
    let Some((mut app, root)) = git_app("blame-encoding", false) else {
        return;
    };
    let utf16 = winc_editor::Encoding::Utf16Le
        .encode("第一行\r\n第二行\r\n第三行\r\n")
        .unwrap();
    std::fs::write(root.join("note.txt"), utf16).unwrap();
    std::fs::write(
        root.join("mixed.properties"),
        "a=中文\nb=two\nc=\\u4e2D\\u6587\n",
    )
    .unwrap();
    git_in(&root, &["add", "note.txt", "mixed.properties"]);
    git_in(&root, &["commit", "-qm", "encoded files"]);
    for file in ["note.txt", "mixed.properties"] {
        app.open_path(&root.join(file));
        let at = app.editor.active().unwrap().text().line_start(1);
        app.select(at, at);
        app.run(winc_editor::Command::Insert("修改".into()));
        app.run_action(Action::GitBlame);
        assert_eq!(
            [0, 1, 2].map(|line| app.blame_commit(line).unwrap().uncommitted),
            [false, true, false],
            "{file}"
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn diff_inline_blame_shows_commit_and_hover_tip_on_both_sides() {
    use winc_editor::diff_view::{
        BlameSource, BlameVersion, DiffSide, DiffView, LEFT, RIGHT, ReadSelection,
    };

    let Some((mut app, root)) = git_app("diff-inline-blame", false) else {
        return;
    };
    let file = root.join("a.rs");
    std::fs::write(&file, "fn one() {}\nfn stay() {}\n").unwrap();
    git_in(&root, &["add", "a.rs"]);
    git_in(&root, &["commit", "-qm", "first commit"]);

    std::fs::write(&file, "fn two() {}\nfn stay() {}\n").unwrap();
    git_in(&root, &["add", "a.rs"]);
    git_in(&root, &["commit", "-qm", "second commit"]);

    let lang = winc_syntax::detect("a.rs");
    let left = DiffSide::new("parent", "fn one() {}\nfn stay() {}\n", None, lang).with_blame(
        BlameSource {
            root: root.clone(),
            path: file.clone(),
            version: BlameVersion::Commit("HEAD~1".into()),
        },
    );
    let right =
        DiffSide::new("head", "fn two() {}\nfn stay() {}\n", None, lang).with_blame(BlameSource {
            root: root.clone(),
            path: file.clone(),
            version: BlameVersion::Commit("HEAD".into()),
        });
    let mut view = DiffView::new(left, right);
    view.read_selection = Some(ReadSelection {
        side: LEFT,
        range: (0, 0),
    });
    app.editor.show_diff("a.rs", view);
    app.relayout();
    // 第一次绘制发起后台 `git blame`，测试中同步等待后再次绘制即渲染行尾标注与命中框。
    paint(&mut app);
    paint(&mut app);

    let id = app.editor.active().unwrap().id;
    let (side, line, text) = app.diff_inline_blame(id, 0).expect("left inline blame");
    assert_eq!((side, line), (LEFT, 0));
    assert!(text.contains("first commit"), "{text}");
    assert_eq!(app.hits.inline_blame.map(|(_, l)| l), Some(0));
    let (_, tip) = app.inline_blame_tip(0).expect("left hover tip");
    assert!(tip.contains("first commit"), "{tip}");

    app.editor
        .active_mut()
        .unwrap()
        .diff
        .as_deref_mut()
        .unwrap()
        .read_selection = Some(ReadSelection {
        side: RIGHT,
        range: (0, 0),
    });
    paint(&mut app);
    paint(&mut app);

    let (side, line, text) = app.diff_inline_blame(id, 0).expect("right inline blame");
    assert_eq!((side, line), (RIGHT, 0));
    assert!(text.contains("second commit"), "{text}");
    let (_, tip) = app.inline_blame_tip(0).expect("right hover tip");
    assert!(tip.contains("second commit"), "{tip}");

    // 左侧无追溯来源（如未暂存差异的暂存区）时不显示行尾标注。
    {
        let diff = app
            .editor
            .active_mut()
            .unwrap()
            .diff
            .as_deref_mut()
            .unwrap();
        diff.old.blame = None;
        diff.read_selection = Some(ReadSelection {
            side: LEFT,
            range: (0, 0),
        });
    }
    paint(&mut app);
    assert!(app.diff_inline_blame(id, 0).is_none());

    std::fs::remove_dir_all(root).unwrap();
}
