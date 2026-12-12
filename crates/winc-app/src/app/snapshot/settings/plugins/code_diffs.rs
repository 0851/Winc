//! 代码插件打开的差异标签。

use std::time::{Duration, Instant};

use super::*;

fn text(value: &str) -> Json {
    Json::String(value.into())
}

/// 返回 `winc/showDiff` 请求的正文：左侧为文字 `left`（栏标题为 HEAD），右侧为文件 `right`，
/// 标识为 `id`，标签标题为 `title`。
fn show_diff(request: &str, left: &str, right: &Path, (id, title): (&str, &str)) -> String {
    let left = Json::object([("title", text("HEAD")), ("text", text(left))]);
    let right = Json::object([("path", text(&right.to_string_lossy()))]);
    let params = Json::object([
        ("title", text(title)),
        ("left", left),
        ("right", right),
        ("id", text(id)),
    ]);
    let message = Json::object([
        ("jsonrpc", text("2.0")),
        ("id", text(request)),
        ("method", text("winc/showDiff")),
        ("params", params),
    ]);
    message.compact()
}

/// 等到插件 `acme.a` 收到请求 `request` 的应答，返回其中的标签编号。
fn replied_tab(app: &mut App, request: &str) -> f64 {
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        assert!(Instant::now() < until, "等待 {request} 的应答超时");
        app.code_wake("acme.a");
        let sent = app.code_fake_sent("acme.a");
        let reply = (sent.iter())
            .filter_map(|body| Json::parse(body))
            .find(|message| message.get("id") == Some(&text(request)));
        if let Some(reply) = reply {
            let result = reply.get("result").expect("a result");
            return result.get("tab").and_then(Json::as_number).unwrap();
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// 打开插件可用的窗口，登记插件 `acme.a` 已启动。
fn app_with_plugin(dir: &Path) -> App {
    let mut app = app_with(dir, false);
    app.config.plugins_enabled = Some(true);
    app.receive_plugins(Some(Arc::new(PluginCatalog::load(
        dir.join("plugins"),
        &[],
        || true,
    ))));
    app.code_fake_grants("acme.a", &[winc_config::plugin::Permission::WorkspaceFiles]);
    app.code_fake_start("acme.a", "python3 main.py");
    app
}

/// 文字与文件的差异在标签中打开，应答带着标签编号。右侧是文件的内容并可编辑，左侧是插件给的
/// 文字。
#[test]
fn a_text_and_file_diff_opens_a_tab_with_the_file_on_the_right() {
    let dir = sample_folder("settings-plugin-code-diff-open");
    let mut app = app_with_plugin(&dir);
    let file = dir.join("short.rs");
    let message = show_diff("d1", "fn main() {}\n", &file, ("short.rs", "short.rs"));
    app.code_interacted("acme.a");
    app.code_message("acme.a", &message);
    let tab = replied_tab(&mut app, "d1");
    let doc = app.editor.active().unwrap();
    assert_eq!(doc.id.0 as f64, tab);
    let view = doc.diff.as_deref().expect("a diff tab");
    assert_eq!(view.old.title, "HEAD");
    assert_eq!(view.old.text.to_string(), "fn main() {}\n");
    assert_eq!(view.new.path.as_deref(), Some(file.as_path()));
    let on_disk = std::fs::read_to_string(&file).unwrap();
    assert_eq!(view.new.text.to_string(), on_disk);
    delete_for_test(&dir).unwrap();
}

/// 同一标识的第二次请求在原标签中更新差异，不另开标签。关闭标签时插件收到
/// `winc/diffClosed`，带着标签编号和标识。
#[test]
fn the_same_id_updates_its_tab_and_closing_tells_the_plugin() {
    let dir = sample_folder("settings-plugin-code-diff-update");
    let mut app = app_with_plugin(&dir);
    let file = dir.join("short.rs");
    app.code_interacted("acme.a");
    app.code_message("acme.a", &show_diff("d1", "one\n", &file, ("f", "First")));
    let first = replied_tab(&mut app, "d1");
    let count = app.editor.documents.len();
    // 标题不同：按标题替换标签时会另开一个。
    app.code_message("acme.a", &show_diff("d2", "two\n", &file, ("f", "Second")));
    assert_eq!(replied_tab(&mut app, "d2"), first);
    assert_eq!(app.editor.documents.len(), count);
    let doc = app.editor.active().unwrap();
    assert_eq!(doc.title.as_deref(), Some("Second"));
    let view = doc.diff.as_deref().unwrap();
    assert_eq!(view.old.text.to_string(), "two\n");

    let index = app.editor.active.unwrap();
    app.close_tab(index);
    let closed = (app.code_fake_sent("acme.a").iter())
        .filter_map(|body| Json::parse(body))
        .find(|message| message.get("method") == Some(&text("winc/diffClosed")))
        .expect("winc/diffClosed");
    let params = closed.get("params").unwrap();
    assert_eq!(params.get("tab"), Some(&Json::Number(first)));
    assert_eq!(params.get("id"), Some(&text("f")));
    delete_for_test(&dir).unwrap();
}
