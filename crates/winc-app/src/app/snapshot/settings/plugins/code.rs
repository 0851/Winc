//! 代码插件发来的页面内容：按上限截取，只写入发出消息的插件自己的页面。

use super::*;
use crate::app::plugins::PluginTarget;
use crate::app::plugins::code::CodeSource;
use crate::app::plugins::pages::{PageEvent, PageNode, PageState};

fn node(kind: &str, fields: &[(&str, Json)]) -> Json {
    let mut map = vec![("type", Json::String(kind.into()))];
    map.extend(fields.iter().map(|(key, value)| (*key, value.clone())));
    Json::object(map)
}

fn text(value: &str) -> Json {
    Json::String(value.into())
}

fn render(page: &str, nodes: Vec<Json>) -> String {
    let params = Json::object([("page", text(page)), ("nodes", Json::Array(nodes))]);
    let message = Json::object([
        ("jsonrpc", text("2.0")),
        ("method", text("winc/render")),
        ("params", params),
    ]);
    message.compact()
}

/// 内容中无效的节点被略去，节点数和文字长度受上限约束，按钮标识超过 64 个字符的按钮被略去。
/// 内容只写入发出消息的插件的同名页面，另一个插件的同名页面不受影响，格式错误的消息不改变
/// 任何页面。
#[test]
fn render_messages_fill_only_the_senders_page_and_obey_the_caps() {
    let dir = sample_folder("settings-plugin-code-render");
    let mut app = app_with(&dir, false);
    app.config.plugins_enabled = Some(true);
    app.receive_plugins(Some(Arc::new(PluginCatalog::load(
        dir.join("plugins"),
        &[],
        || true,
    ))));
    let (mine, _) = app.open_plugin_page("acme.a", "main", "A").unwrap();
    let (other, _) = app.open_plugin_page("acme.b", "main", "B").unwrap();
    let (second, _) = app.open_plugin_page("acme.a", "second", "A2").unwrap();

    let long_id = "x".repeat(65);
    let edge_id = "y".repeat(64);
    let mut nodes = vec![
        node("video", &[("text", text("unknown"))]),
        node(
            "button",
            &[("id", text(&long_id)), ("text", text("too long"))],
        ),
        node("button", &[("text", text("no id"))]),
        node("heading", &[]),
        node(
            "button",
            &[("id", text(&edge_id)), ("primary", Json::Bool(true))],
        ),
    ];
    nodes.extend((0..300).map(|_| node("text", &[("text", text(&"字".repeat(3000)))])));
    app.code_message("acme.a", &render("main", nodes));

    let state = |app: &App, doc| app.plugin_page(doc).unwrap().state.clone();
    let PageState::Ready(content) = state(&app, mine) else {
        panic!("the page must receive the content");
    };
    assert_eq!(content.len(), 256);
    assert_eq!(
        content[0],
        PageNode::Button {
            id: edge_id.clone(),
            text: edge_id,
            primary: true
        }
    );
    assert!(
        content[1..]
            .iter()
            .all(|node| { matches!(node, PageNode::Text(text) if text.chars().count() == 2000) })
    );
    assert_eq!(state(&app, other), PageState::Starting);
    assert_eq!(state(&app, second), PageState::Starting);

    for body in [
        "not json".to_owned(),
        "[]".to_owned(),
        r#"{"jsonrpc":"2.0","method":"winc/render","params":{"page":1,"nodes":[]}}"#.to_owned(),
        r#"{"jsonrpc":"2.0","method":"winc/render","params":{"page":"main"}}"#.to_owned(),
        r#"{"jsonrpc":"2.0","id":7,"method":"winc/render","params":{}}"#.to_owned(),
    ] {
        app.code_message("acme.a", &body);
    }
    assert_eq!(state(&app, mine), PageState::Ready(content));
    assert_eq!(state(&app, other), PageState::Starting);
    delete_for_test(&dir).unwrap();
}

/// 无效消息、被丢弃的节点和未支持的请求都带着原因写入插件自己的输出记录，有效的消息不写。
#[test]
fn invalid_messages_are_logged_with_their_reason() {
    let dir = sample_folder("settings-plugin-code-log");
    let mut app = app_with(&dir, false);
    app.config.plugins_enabled = Some(true);
    app.receive_plugins(Some(Arc::new(PluginCatalog::load(
        dir.join("plugins"),
        &[],
        || true,
    ))));
    app.code_fake_start("acme.a", "python3 main.py");
    app.code_fake_start("acme.b", "node main.js");

    let ok = render("main", vec![node("text", &[("text", text("hi"))])]);
    app.code_message("acme.a", &ok);
    app.code_message("acme.a", "not json");
    app.code_message(
        "acme.a",
        r#"{"jsonrpc":"2.0","method":"winc/foo","params":{}}"#,
    );
    let bad = r#"{"jsonrpc":"2.0","method":"winc/render","params":{"page":"main"}}"#;
    app.code_message("acme.a", bad);
    app.code_message("acme.a", r#"{"jsonrpc":"2.0","id":7,"method":"winc/ask"}"#);
    app.code_message("acme.a", &render("main", vec![node("video", &[])]));

    let log = app.plugin_command_runs.logs.text("acme.a").unwrap();
    let lines: Vec<_> = log.lines().collect();
    assert!(lines[0].contains("python3 main.py"));
    assert_eq!(lines.len(), 6, "{log}");
    assert!(lines[2].contains("winc/foo"));
    assert!(lines[3].contains("winc/render") && lines[3].contains("\"nodes\""));
    assert!(lines[4].contains("winc/ask"));
    assert!(lines[5].contains("\"main\""));
    let other = app.plugin_command_runs.logs.text("acme.b").unwrap();
    assert_eq!(other.lines().count(), 1);
    delete_for_test(&dir).unwrap();
}

/// `winc/openFile` 没有近期的用户操作时被忽略并写入记录，操作之后只生效一次。
#[test]
fn open_file_needs_a_fresh_interaction_and_is_used_once() {
    let dir = sample_folder("settings-plugin-code-open-file");
    let mut app = app_with(&dir, false);
    app.config.plugins_enabled = Some(true);
    app.receive_plugins(Some(Arc::new(PluginCatalog::load(
        dir.join("plugins"),
        &[],
        || true,
    ))));
    app.code_fake_start("acme.a", "python3 main.py");
    let open = |name: &str| {
        let path = Json::String(dir.join(name).to_string_lossy().into_owned());
        let params = Json::object([("path", path)]);
        let message = Json::object([
            ("jsonrpc", text("2.0")),
            ("method", text("winc/openFile")),
            ("params", params),
        ]);
        message.compact()
    };
    let active = |app: &App| {
        let doc = app.editor.active();
        doc.and_then(|doc| doc.path.as_ref()?.file_name()?.to_str().map(str::to_owned))
    };

    app.code_message("acme.a", &open("short.rs"));
    assert_ne!(active(&app).as_deref(), Some("short.rs"));
    let log = app.plugin_command_runs.logs.text("acme.a").unwrap();
    assert!(log.contains("winc/openFile"), "{log}");

    app.plugin_page_event("acme.a", "main", PageEvent::Click("go".into()));
    app.code_message("acme.a", &open("short.rs"));
    assert_eq!(active(&app).as_deref(), Some("short.rs"));
    app.code_message("acme.a", &open("a.txt"));
    assert_eq!(active(&app).as_deref(), Some("short.rs"));
    delete_for_test(&dir).unwrap();
}

/// `winc/action` 的上下文带着来源和对象，文件对象带本机路径，多个文件带路径列表。
#[test]
fn action_context_names_the_source_and_the_local_paths() {
    let dir = sample_folder("settings-plugin-code-context");
    let app = app_with(&dir, false);
    let file = dir.join("short.rs");
    let context = app.code_context(CodeSource::Menu, PluginTarget::File(&file));
    let path = text(&file.to_string_lossy());
    assert_eq!(context.get("source"), Some(&text("menu")));
    assert_eq!(context.get("target"), Some(&text("file")));
    assert_eq!(context.get("path"), Some(&path));

    let files = [file.clone(), PathBuf::from("relative.rs")];
    let context = app.code_context(CodeSource::Button, PluginTarget::Multiple(&files));
    assert_eq!(context.get("target"), Some(&text("files")));
    assert_eq!(context.get("paths"), Some(&Json::Array(vec![path])));
    assert_eq!(context.get("path"), None);
    delete_for_test(&dir).unwrap();
}
