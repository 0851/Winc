//! 代码插件的行标注与报告的问题，以及机密设置和文件变化通知的权限。

use std::time::Instant;

use super::*;

fn message(id: Option<f64>, method: &str, params: &str) -> String {
    let id = id.map_or(String::new(), |id| format!(r#""id":{id},"#));
    format!(r#"{{"jsonrpc":"2.0",{id}"method":"{method}","params":{params}}}"#)
}

/// 打开四行的 `notes.rs`，插件 `acme.a` 跟踪它。
fn app_with_document(dir: &Path) -> App {
    let mut app = app_with(dir, false);
    app.config.plugins_enabled = Some(true);
    app.receive_plugins(Some(Arc::new(PluginCatalog::load(
        dir.join("plugins"),
        &[],
        || true,
    ))));
    app.code_fake_documents("acme.a", &["rust"]);
    app.code_fake_start("acme.a", "test");
    let path = dir.join("notes.rs");
    winc_backend::fs::write(&path, b"// a\n// b\n// c\n// d\n").unwrap();
    app.open_path(&path);
    app.code_tick(Instant::now());
    app.code_fake_sent("acme.a");
    app
}

/// 有标注的行，从 0 起。
fn noted(app: &App) -> Vec<usize> {
    let doc = app.editor.active().unwrap();
    let notes = app.plugin_notes(doc);
    let lines = 0..doc.text().line_count();
    lines.filter(|&line| notes.on(line).count() > 0).collect()
}

/// 标注随之前的行一起移动，点击时告知现在的行，所在的行删去后不再显示。
#[test]
fn decorations_follow_their_line() {
    let dir = sample_folder("settings-plugin-decorations");
    let mut app = app_with_document(&dir);
    let doc = app.editor.active().unwrap();
    let (id, revision) = (doc.id.0, doc.revision);
    let params = format!(
        r#"{{"document":{id},"revision":{revision},"items":[{{"line":3,"text":"x","icon":"winc:run","id":"go"}}]}}"#
    );
    app.code_message("acme.a", &message(None, "winc/setDecorations", &params));
    assert_eq!(noted(&app), [2]);

    let select = |app: &mut App, from, to| {
        app.editor.active_mut().unwrap().selection = winc_core::Selection::new(from, to);
    };
    select(&mut app, 0, 0);
    app.run(Command::Insert("\n\n".into()));
    assert_eq!(noted(&app), [4]);
    let doc = app.editor.active().unwrap();
    let key = app.plugin_notes(doc).on(4).next().unwrap().0;
    app.code_fake_sent("acme.a");
    assert!(app.plugin_note_clicked(key));
    let sent = app.code_fake_sent("acme.a");
    let clicked = (sent.iter()).find(|body| body.contains("winc/decorationClicked"));
    assert!(clicked.unwrap().contains(r#""line":5"#), "{sent:?}");

    let content = app.editor.active().unwrap().text();
    let (from, to) = (content.line_start(3), content.line_start(5));
    select(&mut app, from, to);
    app.run(Command::Backspace { word: false });
    assert_eq!(noted(&app), [0usize; 0]);
    delete_for_test(&dir).unwrap();
}

/// 进程停止后，它报告的问题从打开的文档和问题列表中去掉。
#[test]
fn reported_problems_end_with_the_process() {
    let dir = sample_folder("settings-plugin-problems");
    let mut app = app_with_document(&dir);
    let doc = app.editor.active().unwrap();
    let path = Json::String(doc.path.as_ref().unwrap().to_string_lossy().into_owned());
    let params = format!(
        r#"{{"files":[{{"path":{},"items":[{{"start":{{"line":2,"column":1}},"message":"no"}}]}}]}}"#,
        path.compact()
    );
    app.code_message("acme.a", &message(None, "winc/setDiagnostics", &params));
    let shown = |app: &App| {
        let doc = app.editor.active().unwrap();
        (
            doc.diagnostics(0..4).count(),
            app.code_problem_items().count(),
        )
    };
    assert_eq!(shown(&app), (1, 1));
    app.code_fake_stop("acme.a");
    assert_eq!(shown(&app), (0, 0));
    delete_for_test(&dir).unwrap();
}

/// 清单没有声明的机密设置不能读取，没有读取文件的权限时不能得知文件变化。
#[test]
fn secrets_and_file_changes_need_their_grants() {
    let dir = sample_folder("settings-plugin-grants");
    let mut app = app_with_document(&dir);
    app.code_fake_grants("acme.a", &[]);
    app.code_fake_sent("acme.a");
    app.code_message(
        "acme.a",
        &message(Some(1.0), "winc/getSecret", r#"{"key":"token"}"#),
    );
    let watch = message(Some(2.0), "winc/watchFiles", r#"{"patterns":["*"]}"#);
    app.code_message("acme.a", &watch);
    app.code_tick(Instant::now());
    app.code_files_changed(false, &[dir.join("notes.rs")]);
    let sent = app.code_fake_sent("acme.a");
    let refused = sent.iter().filter(|body| body.contains("-32010")).count();
    assert_eq!(refused, 2, "{sent:?}");
    assert!(
        !sent.iter().any(|body| body.contains("winc/filesChanged")),
        "{sent:?}"
    );
    delete_for_test(&dir).unwrap();
}
