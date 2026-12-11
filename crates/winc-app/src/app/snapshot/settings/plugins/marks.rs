//! 代码插件给出的行标记。

use std::time::Instant;

use super::*;

fn text(value: &str) -> Json {
    Json::String(value.into())
}

/// 打开插件可用的窗口。
fn app_with_plugins(dir: &Path) -> App {
    let mut app = app_with(dir, false);
    app.config.plugins_enabled = Some(true);
    app.receive_plugins(Some(Arc::new(PluginCatalog::load(
        dir.join("plugins"),
        &[],
        || true,
    ))));
    app
}

/// 行标记按给出时的版本记下，其后的修改使它们随之移动，进程停止后去掉，Git 的改动标记随之
/// 恢复比较。
#[test]
fn line_marks_move_with_edits_and_leave_with_the_process() {
    let dir = sample_folder("settings-plugin-line-marks");
    let mut app = app_with_plugins(&dir);
    app.code_fake_documents("acme.a", &["rust"]);
    app.code_fake_start("acme.a", "python3 main.py");
    app.open_path(&dir.join("short.rs"));
    app.code_tick(Instant::now());
    let doc = app.editor.active().unwrap();
    let (id, revision) = (doc.id, doc.revision);
    let mark = |start: f64, end: f64, kind: &str| {
        let range = [("start", Json::Number(start)), ("end", Json::Number(end))];
        let mut fields = range.to_vec();
        fields.push(("kind", text(kind)));
        Json::object(fields)
    };
    let params = Json::object([
        ("document", Json::Number(id.0 as f64)),
        ("revision", Json::Number(revision as f64)),
        (
            "marks",
            Json::Array(vec![mark(2.0, 2.0, "added"), mark(1.0, 1.0, "deleted")]),
        ),
    ]);
    let message = Json::object([
        ("jsonrpc", text("2.0")),
        ("method", text("winc/setLineMarks")),
        ("params", params),
    ]);
    app.code_message("acme.a", &message.compact());
    // （新文本中的行，是否为新增的行）。
    let marks = |app: &App| {
        app.plugin_line_hunks(id).map(|hunks| {
            (hunks.iter())
                .map(|hunk| (hunk.new.clone(), hunk.old.is_empty()))
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(marks(&app), Some(vec![(0..0, false), (1..2, true)]));

    app.editor.active_mut().unwrap().selection = winc_core::Selection::point(0);
    app.run(winc_editor::Command::Newline);
    assert_eq!(marks(&app), Some(vec![(1..1, false), (2..3, true)]));

    app.code_fake_stop("acme.a");
    app.code_tick(Instant::now());
    assert_eq!(marks(&app), None);
    assert!(!app.has_plugin_line_marks(id));
    delete_for_test(&dir).unwrap();
}
