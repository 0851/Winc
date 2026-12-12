//! 代码插件发来的页面内容：按上限截取，只写入发出消息的插件自己的页面。

use super::*;
use crate::app::plugins::PluginTarget;
use crate::app::plugins::code::CodeSource;
use crate::app::plugins::pages::{NodeKind, PageEvent, PageState};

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

/// 内容中无效的节点被略去，节点数和文字长度受上限约束，按钮标识超过 128 个字符的按钮被略去。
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

    let long_id = "x".repeat(129);
    let edge_id = "y".repeat(128);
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
    nodes.push(node("text", &[("text", text(&"字".repeat(100_100)))]));
    nodes.extend((0..4200).map(|_| node("text", &[("text", text("x"))])));
    app.code_message("acme.a", &render("main", nodes));

    let state = |app: &App, doc| app.plugin_page(doc).unwrap().state.clone();
    let PageState::Ready(content) = state(&app, mine) else {
        panic!("the page must receive the content");
    };
    let content = &content.roots;
    assert_eq!(content.len(), 4096);
    assert_eq!(content[0].id.as_deref(), Some(edge_id.as_str()));
    assert_eq!(
        content[0].kind,
        NodeKind::Button {
            text: edge_id,
            icon: None,
            compact: false,
            primary: true,
            disabled: false,
            tooltip: None,
        }
    );
    assert!(matches!(&content[1].kind, NodeKind::Text(text) if text.chars().count() == 100_000));
    assert!(
        content
            .iter()
            .skip(2)
            .all(|node| matches!(&node.kind, NodeKind::Text(text) if text == "x"))
    );
    let content = state(&app, mine);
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
    assert_eq!(state(&app, mine), content);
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
    app.code_fake_grants("acme.a", &[winc_config::plugin::Permission::AllFiles]);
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

/// 链接只接受网页和邮件地址或有效的标识，进度取 0 到 1 之间的值，进度不是数字、列表为空或
/// 超过 100 项的节点被略去，页面文字总量超出上限后放不下的节点被略去，被略去的节点计数写入
/// 输出记录。
#[test]
fn rich_nodes_are_validated_and_the_page_text_is_budgeted() {
    let dir = sample_folder("settings-plugin-code-rich");
    let mut app = app_with(&dir, false);
    app.config.plugins_enabled = Some(true);
    app.receive_plugins(Some(Arc::new(PluginCatalog::load(
        dir.join("plugins"),
        &[],
        || true,
    ))));
    let (doc, _) = app.open_plugin_page("acme.a", "main", "A").unwrap();
    app.code_fake_start("acme.a", "python3 main.py");

    let items = |count: usize| Json::Array((0..count).map(|i| text(&i.to_string())).collect());
    let link = |fields: &[(&str, Json)]| node("link", fields);
    let nodes = vec![
        link(&[("text", text("a")), ("url", text("javascript:alert(1)"))]),
        link(&[("text", text("b")), ("url", text("file:///etc/passwd"))]),
        link(&[("text", text("c"))]),
        link(&[("text", text("d")), ("id", text("\0x"))]),
        node("progress", &[("value", Json::Number(f64::NAN))]),
        node("progress", &[("value", text("half"))]),
        node("list", &[("items", items(101))]),
        node("list", &[("items", Json::Array(Vec::new()))]),
        link(&[
            ("text", text("web")),
            ("url", text("HTTPS://example.com/a")),
        ]),
        link(&[("text", text("mail")), ("url", text("mailto:a@b.c"))]),
        link(&[("id", text("act"))]),
        node(
            "progress",
            &[("value", Json::Number(7.0)), ("text", text("Indexing"))],
        ),
        node("progress", &[("value", Json::Number(0.4))]),
        node(
            "list",
            &[("items", items(100)), ("ordered", Json::Bool(true))],
        ),
        node(
            "text",
            &[("text", text("quiet")), ("muted", Json::Bool(true))],
        ),
        node(
            "code",
            &[("text", text("fn main() {}")), ("language", text("rust"))],
        ),
    ];
    app.code_message("acme.a", &render("main", nodes));
    let PageState::Ready(content) = app.plugin_page(doc).unwrap().state.clone() else {
        panic!("the page must receive the content");
    };
    assert_eq!(content.roots[2].id.as_deref(), Some("act"));
    let url = |url: &str| Some(url.to_owned());
    let linked = |text: &str, url| NodeKind::Link {
        text: text.into(),
        url,
    };
    let content: Vec<&NodeKind> = content.roots.iter().map(|node| &node.kind).collect();
    assert_eq!(content.len(), 8);
    assert_eq!(*content[0], linked("web", url("HTTPS://example.com/a")));
    assert_eq!(*content[1], linked("mail", url("mailto:a@b.c")));
    assert_eq!(*content[2], linked("act", None));
    assert_eq!(
        *content[3],
        NodeKind::Progress {
            permille: 1000,
            text: "Indexing".into(),
            tone: None,
        }
    );
    assert!(matches!(
        content[4],
        NodeKind::Progress { permille: 400, text, .. } if text.is_empty()
    ));
    assert!(matches!(content[5], NodeKind::List { items, ordered: true } if items.len() == 100));
    assert_eq!(*content[6], NodeKind::Muted("quiet".into()));
    assert!(matches!(content[7], NodeKind::Code { language, .. } if language == "rust"));

    let long = node("text", &[("text", text(&"x".repeat(100_000)))]);
    app.code_message("acme.a", &render("main", vec![long; 18]));
    let PageState::Ready(content) = app.plugin_page(doc).unwrap().state.clone() else {
        panic!("the page must receive the content");
    };
    assert_eq!(content.roots.len(), 10);

    let log = app.plugin_command_runs.logs.text("acme.a").unwrap();
    let lines: Vec<_> = log.lines().collect();
    assert_eq!(lines.len(), 3, "{log}");
    assert!(lines[1].contains('8') && lines[2].contains('8'), "{log}");
    delete_for_test(&dir).unwrap();
}

/// 返回插件发给 Winc 的请求 `method` 的正文。
fn request(id: Json, method: &str, params: Json) -> String {
    let message = Json::object([
        ("jsonrpc", text("2.0")),
        ("id", id),
        ("method", text(method)),
        ("params", params),
    ]);
    message.compact()
}

/// 返回 `winc/applyEdit` 的一处修改：第 `line` 行第 `from` 到第 `to` 列换成 `inserted`。
fn edit(line: f64, from: f64, to: f64, inserted: &str) -> Json {
    let at = |column| {
        Json::object([
            ("line", Json::Number(line)),
            ("column", Json::Number(column)),
        ])
    };
    Json::object([
        ("start", at(from)),
        ("end", at(to)),
        ("text", text(inserted)),
    ])
}

/// 返回插件 `acme.a` 最近收到的一条消息。
fn last_reply(app: &mut App) -> Json {
    let sent = app.code_fake_sent("acme.a");
    Json::parse(sent.last().expect("the plugin must receive a reply")).unwrap()
}

/// 打开 `short.rs` 并登记插件 `acme.a` 已启动，返回插件用 `winc/getEditor` 读到的文档标识和
/// 版本号。
fn editor_with_plugin(dir: &Path) -> (App, Json, f64) {
    let mut app = app_with(dir, false);
    app.config.plugins_enabled = Some(true);
    app.receive_plugins(Some(Arc::new(PluginCatalog::load(
        dir.join("plugins"),
        &[],
        || true,
    ))));
    app.code_fake_grants("acme.a", &[winc_config::plugin::Permission::AllFiles]);
    app.open_path(&dir.join("short.rs"));
    app.code_fake_start("acme.a", "python3 main.py");
    app.code_message(
        "acme.a",
        &request(text("read"), "winc/getEditor", Json::Null),
    );
    let reply = last_reply(&mut app);
    assert_eq!(reply.get("id"), Some(&text("read")));
    let result = reply.get("result").unwrap();
    assert_eq!(result.get("name"), Some(&text("short.rs")));
    assert_eq!(
        result.get("text"),
        Some(&text("fn main() {\n    println!(\"hello\");\n}\n"))
    );
    let document = result.get("document").unwrap().clone();
    let revision = result.get("revision").and_then(Json::as_number).unwrap();
    (app, document, revision)
}

/// 返回当前文档的全文。
fn whole_text(app: &App) -> String {
    let doc = app.editor.active().unwrap();
    doc.text().rope().unwrap().to_string()
}

/// `winc/applyEdit` 的版本号与插件读到的不符时被拒绝，文本不变。用户操作之后按读到的版本号
/// 发来的两处修改（顺序与位置相反）一起应用，主光标停在后一处插入的文字末尾，一次撤销恢复原文。
#[test]
fn apply_edit_checks_the_revision_and_is_one_undo_step() {
    let dir = sample_folder("settings-plugin-code-apply-edit");
    let (mut app, document, revision) = editor_with_plugin(&dir);
    let original = whole_text(&app);
    let edits = Json::Array(vec![
        edit(2.0, 5.0, 13.0, "print!"),
        edit(1.0, 4.0, 8.0, "start"),
    ]);
    let apply = |revision: f64| {
        let params = Json::object([
            ("document", document.clone()),
            ("revision", Json::Number(revision)),
            ("edits", edits.clone()),
        ]);
        request(Json::Number(9.0), "winc/applyEdit", params)
    };
    app.plugin_page_event("acme.a", "main", PageEvent::Click("go".into()));

    app.code_message("acme.a", &apply(revision + 1.0));
    let reply = last_reply(&mut app);
    assert_eq!(reply.get("id"), Some(&Json::Number(9.0)));
    let code = reply.get("error").and_then(|e| e.get("code")?.as_number());
    assert_eq!(code, Some(-32002.0));
    assert_eq!(whole_text(&app), original);

    app.code_message("acme.a", &apply(revision));
    let reply = last_reply(&mut app);
    let applied = reply.get("result").and_then(|r| r.get("applied"));
    assert_eq!(applied, Some(&Json::Bool(true)), "{reply:?}");
    assert_eq!(
        whole_text(&app),
        "fn start() {\n    print!(\"hello\");\n}\n"
    );
    assert_eq!(app.editor.active().unwrap().selection, Selection::point(23));
    assert!(app.editor.active().unwrap().is_dirty());

    app.run(winc_editor::Command::Undo);
    assert_eq!(whole_text(&app), original);
    assert!(!app.editor.active().unwrap().is_dirty());
    delete_for_test(&dir).unwrap();
}

/// 两类读取共用时限，延迟后仍按请求顺序应答。
#[test]
fn reading_the_whole_text_too_soon_waits_and_keeps_the_order() {
    use std::time::{Duration, Instant};

    let dir = sample_folder("settings-plugin-code-read-rate");
    let (mut app, _, _) = editor_with_plugin(&dir);
    let ids = |app: &mut App| -> Vec<(Json, bool)> {
        (app.code_fake_sent("acme.a").iter())
            .map(|body| Json::parse(body).unwrap())
            .filter(|message| message.get("id").is_some())
            .map(|reply| {
                let has_text = (reply.get("result").and_then(|r| r.get("text"))).is_some();
                (reply.get("id").cloned().unwrap(), has_text)
            })
            .collect()
    };
    let light = Json::object([("text", Json::Bool(false))]);
    app.code_fake_read_ready("acme.a", Instant::now() + Duration::from_secs(3600));

    let read = |id: &str, params: &Json| request(text(id), "winc/getEditor", params.clone());
    app.code_message("acme.a", &read("light", &light));
    assert!(ids(&mut app).is_empty());
    app.code_message("acme.a", &read("full", &Json::Null));
    app.code_message("acme.a", &read("after", &light));
    assert_eq!(ids(&mut app), vec![]);
    let wake = app.code_tick(Instant::now());
    assert!(wake.is_some_and(|at| at > Instant::now() + Duration::from_secs(60)));

    let mut replies = Vec::new();
    for _ in 0..3 {
        app.code_fake_read_ready("acme.a", Instant::now());
        app.code_tick(Instant::now());
        replies.extend(ids(&mut app));
    }
    assert_eq!(
        replies,
        [
            (text("light"), false),
            (text("full"), true),
            (text("after"), false)
        ]
    );
    delete_for_test(&dir).unwrap();
}

/// 关闭时补入的行尾换行须在保存和关闭通知之前同步。
#[test]
fn followed_document_syncs_final_newline_before_save_and_close() {
    use crate::app::SaveChoice;
    use std::time::Instant;
    let dir = sample_folder("plugin-save-close");
    let mut app = app_with(&dir, false);
    app.config.plugins_enabled = Some(true);
    app.config.files_insert_final_newline = Some(true);
    app.receive_plugins(Some(Arc::new(PluginCatalog::load(
        dir.join("plugins"),
        &[],
        || true,
    ))));
    app.code_fake_documents("acme.a", &["rust"]);
    app.code_fake_start("acme.a", "test");
    let path = dir.join("tail.rs");
    winc_backend::fs::write(&path, b"// ").unwrap();
    app.open_path(&path);
    app.run(Command::Insert("行".into()));
    app.code_tick(Instant::now());
    assert!(
        app.code_fake_sent("acme.a")
            .iter()
            .any(|body| body.contains("winc/documentOpened"))
    );
    app.close_tab(app.editor.active.unwrap());
    app.answer_save_prompt(SaveChoice::Save);
    app.code_tick(Instant::now());
    let sent: Vec<_> = app
        .code_fake_sent("acme.a")
        .into_iter()
        .filter(|s| s.contains("winc/document"))
        .collect();
    assert_eq!(sent.len(), 3, "{sent:?}");
    assert!(sent[0].contains("winc/documentChanged") && sent[0].contains("\\n"));
    assert!(sent[1].contains("winc/documentSaved"));
    assert!(sent[2].contains("winc/documentClosed"));

    let mut ids = Vec::new();
    for name in ["one.rs", "two.rs", "three.rs"] {
        let path = dir.join(name);
        winc_backend::fs::write(&path, format!("{}// 尾", "// 文本\n".repeat(24)).as_bytes())
            .unwrap();
        app.open_path(&path);
        app.run(Command::Insert("行".into()));
        ids.push(app.editor.active().unwrap().id);
    }
    app.code_tick(Instant::now());
    app.code_fake_sent("acme.a");
    app.close_tabs(ids.clone());
    app.answer_save_prompt(SaveChoice::Save);
    app.code_tick(Instant::now());
    let sent = app.code_fake_sent("acme.a");
    for id in ids {
        let messages: Vec<_> = sent
            .iter()
            .filter_map(|body| Json::parse(body))
            .filter(|msg| {
                msg.get("params").and_then(|p| p.get("document"))
                    == Some(&Json::Number(id.0 as f64))
            })
            .collect();
        let methods: Vec<_> = messages
            .iter()
            .filter_map(|m| m.get("method")?.as_str())
            .collect();
        assert_eq!(
            methods,
            [
                "winc/documentChanged",
                "winc/documentSaved",
                "winc/documentClosed"
            ]
        );
        assert!(messages[0].get("params").unwrap().get("changes").is_some());
    }
    delete_for_test(&dir).unwrap();
}

/// 跟踪文档的插件收到打开时的全文、之后按字符位置给出的改动和关闭通知，它给出的颜色叠加在
/// 对应的行上。没有发给插件的版本的颜色被忽略。
#[test]
fn a_following_plugin_gets_document_changes_and_colors_the_lines() {
    use std::time::Instant;
    use winc_syntax::{Token, TokenKind};

    let dir = sample_folder("settings-plugin-code-documents");
    let mut app = app_with(&dir, false);
    app.config.plugins_enabled = Some(true);
    app.receive_plugins(Some(Arc::new(PluginCatalog::load(
        dir.join("plugins"),
        &[],
        || true,
    ))));
    app.code_fake_documents("acme.a", &["rust"]);
    app.code_fake_start("acme.a", "python3 main.py");
    app.open_path(&dir.join("short.rs"));
    app.open_path(&dir.join("a.txt"));
    app.code_tick(Instant::now());
    let sent = |app: &mut App| -> Vec<Json> {
        let bodies = app.code_fake_sent("acme.a");
        let active = Some(&text("winc/activeEditorChanged"));
        bodies
            .iter()
            .map(|body| Json::parse(body).unwrap())
            .filter(|message| message.get("method") != active)
            .collect()
    };
    let opened = sent(&mut app);
    let method = |message: &Json| {
        message
            .get("method")
            .and_then(Json::as_str)
            .map(str::to_owned)
    };
    assert_eq!(
        opened.iter().map(method).collect::<Vec<_>>(),
        [Some("winc/documentOpened".to_owned())]
    );
    let params = opened[0].get("params").unwrap();
    assert_eq!(params.get("name"), Some(&text("short.rs")));
    assert_eq!(params.get("modified"), Some(&Json::Bool(false)));
    let document = params.get("document").unwrap().clone();

    let index = app
        .editor
        .documents
        .iter()
        .position(|doc| doc.name() == "short.rs")
        .unwrap();
    app.editor.active = Some(index);
    let doc = app.editor.active_mut().unwrap();
    doc.selection = winc_core::Selection::point(3);
    app.run(winc_editor::Command::Insert("x".into()));
    app.code_tick(Instant::now());
    let changed = sent(&mut app);
    let params = changed[0].get("params").unwrap();
    let change = &params.get("changes").and_then(Json::as_array).unwrap()[0];
    let at = |key: &str, field: &str| change.get(key)?.get(field)?.as_number();
    assert_eq!(
        (at("start", "line"), at("start", "column")),
        (Some(1.0), Some(4.0))
    );
    assert_eq!(change.get("text"), Some(&text("x")));
    let revision = params.get("revision").and_then(Json::as_number).unwrap();

    let colors = |revision: f64| {
        let params = Json::object([
            ("document", document.clone()),
            ("revision", Json::Number(revision)),
            (
                "kinds",
                Json::Array(vec![text("keyword"), text("nonsense")]),
            ),
            (
                "data",
                Json::Array(
                    [1.0, 1.0, 2.0, 0.0, 1.0, 4.0, 1.0, 1.0]
                        .map(Json::Number)
                        .to_vec(),
                ),
            ),
        ]);
        let message = Json::object([
            ("jsonrpc", text("2.0")),
            ("method", text("winc/setColors")),
            ("params", params),
        ]);
        message.compact()
    };
    let colored = |app: &App| {
        let doc = app.editor.active().unwrap();
        let mut tokens = Vec::new();
        app.plugin_highlight_line(doc, 0, (0, 12), &mut tokens, &mut Vec::new());
        tokens
    };
    app.code_message("acme.a", &colors(revision + 1.0));
    assert!(colored(&app).is_empty());
    app.code_message("acme.a", &colors(revision));
    let keyword = Token {
        start: 0,
        end: 2,
        kind: TokenKind::Keyword,
    };
    assert_eq!(colored(&app), [keyword]);

    app.run(winc_editor::Command::Undo);
    app.close_tab(index);
    app.code_tick(Instant::now());
    assert_eq!(
        sent(&mut app).iter().map(method).collect::<Vec<_>>(),
        [Some("winc/documentClosed".to_owned())]
    );
    delete_for_test(&dir).unwrap();
}

/// 带 `lines` 的颜色只替换这些行，此前的颜色和落后版本的颜色随其后的修改移动，范围外的段使
/// 整条消息无效。
#[test]
fn colors_for_some_lines_keep_the_rest_moved_by_edits() {
    use std::time::Instant;
    use winc_syntax::{Token, TokenKind};

    let dir = sample_folder("settings-plugin-code-color-lines");
    let mut app = app_with(&dir, false);
    app.config.plugins_enabled = Some(true);
    app.receive_plugins(Some(Arc::new(PluginCatalog::load(
        dir.join("plugins"),
        &[],
        || true,
    ))));
    app.code_fake_documents("acme.a", &["rust"]);
    app.code_fake_start("acme.a", "python3 main.py");
    app.open_path(&dir.join("short.rs"));
    app.code_tick(Instant::now());
    let colors = |app: &App, lines: Option<(f64, f64)>, data: &[f64]| {
        let doc = app.editor.active().unwrap();
        let mut params = vec![
            ("document", Json::Number(doc.id.0 as f64)),
            ("revision", Json::Number(doc.revision as f64)),
            ("kinds", Json::Array(vec![text("keyword"), text("string")])),
            (
                "data",
                Json::Array(data.iter().copied().map(Json::Number).collect()),
            ),
        ];
        if let Some((start, end)) = lines {
            let range = [("start", Json::Number(start)), ("end", Json::Number(end))];
            params.push(("lines", Json::object(range)));
        }
        let message = [("jsonrpc", text("2.0")), ("method", text("winc/setColors"))];
        let mut message = message.to_vec();
        message.push(("params", Json::object(params)));
        Json::object(message).compact()
    };
    let colored = |app: &App, line: usize| {
        let doc = app.editor.active().unwrap();
        let mut tokens = Vec::new();
        app.plugin_highlight_line(doc, line, (0, 40), &mut tokens, &mut Vec::new());
        tokens
    };
    let token = |start, end, kind| Token { start, end, kind };
    let message = colors(&app, None, &[1.0, 1.0, 2.0, 0.0, 2.0, 14.0, 7.0, 1.0]);
    app.code_message("acme.a", &message);

    app.editor.active_mut().unwrap().selection = winc_core::Selection::point(0);
    app.run(winc_editor::Command::Newline);
    app.code_tick(Instant::now());
    let message = colors(&app, Some((1.0, 1.0)), &[2.0, 1.0, 2.0, 0.0]);
    app.code_message("acme.a", &message);
    let string = token(13, 20, TokenKind::String);
    assert_eq!(
        colored(&app, 2),
        [string],
        "颜色不在给出的行中，整条消息无效"
    );
    let message = colors(&app, Some((1.0, 1.0)), &[]);
    app.code_message("acme.a", &message);
    assert_eq!(colored(&app, 1), [token(0, 2, TokenKind::Keyword)]);
    assert_eq!(colored(&app, 2), [string]);

    let message = colors(&app, Some((2.0, 3.0)), &[2.0, 4.0, 4.0, 0.0]);
    app.code_message("acme.a", &message);
    assert_eq!(colored(&app, 1), [token(3, 7, TokenKind::Keyword)]);
    assert!(colored(&app, 2).is_empty());

    // 版本落后一步的颜色随其后的修改下移一行后合并。
    let message = colors(&app, Some((2.0, 2.0)), &[2.0, 1.0, 2.0, 0.0]);
    app.editor.active_mut().unwrap().selection = winc_core::Selection::point(0);
    app.run(winc_editor::Command::Newline);
    app.code_tick(Instant::now());
    app.code_message("acme.a", &message);
    assert_eq!(colored(&app, 2), [token(0, 2, TokenKind::Keyword)]);
    delete_for_test(&dir).unwrap();
}

/// 没有用户操作时 `winc/applyEdit` 被拒绝，文本不变，原因写入插件的输出记录。
#[test]
fn apply_edit_without_an_interaction_is_refused() {
    let dir = sample_folder("settings-plugin-code-apply-edit-denied");
    let (mut app, document, revision) = editor_with_plugin(&dir);
    let original = whole_text(&app);
    let params = Json::object([
        ("document", document),
        ("revision", Json::Number(revision)),
        ("edits", Json::Array(vec![edit(1.0, 1.0, 3.0, "pub fn")])),
    ]);
    app.code_message(
        "acme.a",
        &request(Json::Number(1.0), "winc/applyEdit", params),
    );
    let reply = last_reply(&mut app);
    let code = reply.get("error").and_then(|e| e.get("code")?.as_number());
    assert_eq!(code, Some(-32004.0));
    assert_eq!(whole_text(&app), original);
    let log = app.plugin_command_runs.logs.text("acme.a").unwrap();
    assert!(log.contains("winc/applyEdit"), "{log}");
    delete_for_test(&dir).unwrap();
}

/// 打开插件 `plugin` 的页面 `main`，内容为 `nodes`，绘制一次后用 `Tab` 把焦点移到第一个可聚焦
/// 的节点。
fn focus_first(app: &mut App, plugin: &str, nodes: Vec<Json>) {
    use winit::keyboard::{Key, NamedKey};

    app.open_plugin_page(plugin, "main", "A").unwrap();
    app.code_message(plugin, &render("main", nodes));
    paint(app);
    let tab = Key::Named(NamedKey::Tab);
    let key = crate::app::input::keyboard::EditorKey {
        key: &tab,
        text: None,
        repeat: false,
    };
    app.on_key_editor(&key, false);
}

/// 重新渲染时输入框保留用户键入的文字和撤销记录，内容中的取值只是初始文字，`winc/setInput`
/// 才换掉文字。
#[test]
fn a_page_field_keeps_typed_text_until_the_plugin_sets_it() {
    use crate::keymap::Action;
    use winit::event::Ime;

    let dir = sample_folder("settings-plugin-code-field-keep");
    let mut app = app_with(&dir, false);
    app.config.plugins_enabled = Some(true);
    app.receive_plugins(Some(Arc::new(PluginCatalog::load(
        dir.join("plugins"),
        &[],
        || true,
    ))));
    let field = |value: &str| node("input", &[("id", text("q")), ("value", text(value))]);
    focus_first(&mut app, "acme.a", vec![field("")]);
    assert_eq!(app.focus, Focus::PageField);
    app.on_ime(Ime::Commit("abc".into()));
    let typed =
        |app: &mut App| (app.focused_page_field()).map(|input| input.field.text().to_owned());

    let heading = node("heading", &[("text", text("Find"))]);
    app.code_message("acme.a", &render("main", vec![heading, field("")]));
    paint(&mut app);
    assert_eq!(typed(&mut app).as_deref(), Some("abc"));
    assert!(app.run_field_action(Action::Undo));
    assert_eq!(typed(&mut app).as_deref(), Some(""));
    assert!(app.run_field_action(Action::Redo));

    app.code_message("acme.a", &render("main", vec![field("new")]));
    paint(&mut app);
    assert_eq!(typed(&mut app).as_deref(), Some("abc"));
    let set = r#"{"jsonrpc":"2.0","method":"winc/setInput","params":{"page":"main","id":"q","value":""}}"#;
    app.code_message("acme.a", set);
    assert_eq!(typed(&mut app).as_deref(), Some(""));
    delete_for_test(&dir).unwrap();
}

/// 代码框按选区逐行增减缩进，回车保留缩进，组合键提交时不插入换行。
#[test]
fn editable_page_code_field_indents_lines_and_submits() {
    use winit::keyboard::{Key, ModifiersState, NamedKey};

    let dir = sample_folder("settings-plugin-code-cell");
    let mut app = app_with(&dir, false);
    app.config.plugins_enabled = Some(true);
    app.receive_plugins(Some(Arc::new(PluginCatalog::load(
        dir.join("plugins"),
        &[],
        || true,
    ))));
    app.code_fake_starting("acme.a");
    let source = "if x:\n    print('值')\nnext()";
    let cell = node(
        "code",
        &[
            ("id", text("cell-1")),
            ("language", text("python")),
            ("editable", Json::Bool(true)),
            ("text", text(source)),
        ],
    );
    focus_first(&mut app, "acme.a", vec![cell]);
    let field = app.focused_field().unwrap();
    let end = source.find("next").unwrap();
    field.set_caret(0, false);
    field.set_caret(end, true);
    let tab = Key::Named(NamedKey::Tab);
    assert!(app.page_field_key(&tab, false));
    paint(&mut app);
    assert_eq!(
        app.focused_field().unwrap().text(),
        "    if x:\n        print('值')\nnext()"
    );
    app.pointer.modifiers = ModifiersState::SHIFT;
    assert!(app.page_field_key(&tab, false));
    let field = app.focused_field().unwrap();
    assert_eq!(field.text(), source);
    field.set_caret(end - 1, false);
    let enter = Key::Named(NamedKey::Enter);
    app.pointer.modifiers = ModifiersState::empty();
    assert!(app.page_field_key(&enter, false));
    let expected = "if x:\n    print('值')\n    \nnext()";
    paint(&mut app);
    assert_eq!(app.focused_field().unwrap().text(), expected);
    app.pointer.modifiers = ModifiersState::SHIFT;
    assert!(app.page_field_key(&enter, false));
    assert_eq!(app.focused_field().unwrap().text(), expected);
    let sent = app.code_take_queued("acme.a");
    let submit = Json::parse(sent.last().unwrap()).unwrap();
    assert_eq!(submit.get("method"), Some(&text("winc/submit")));
    let params = submit.get("params").unwrap();
    assert_eq!(params.get("id"), Some(&text("cell-1")));
    assert_eq!(params.get("value"), Some(&text(expected)));
    delete_for_test(&dir).unwrap();
}

/// 连续键入的改动合并成一条带最后文字的 `winc/input`，回车先发出它，再发出一条
/// `winc/submit`，之后不再有重复的消息。
#[test]
fn typing_in_a_page_field_sends_one_input_and_then_a_submit() {
    use winit::event::Ime;
    use winit::keyboard::{Key, NamedKey};

    let dir = sample_folder("settings-plugin-code-field-submit");
    let mut app = app_with(&dir, false);
    app.config.plugins_enabled = Some(true);
    app.receive_plugins(Some(Arc::new(PluginCatalog::load(
        dir.join("plugins"),
        &[],
        || true,
    ))));
    app.code_fake_starting("acme.a");
    let field = node(
        "input",
        &[("id", text("q")), ("placeholder", text("Search"))],
    );
    focus_first(&mut app, "acme.a", vec![field]);
    app.on_ime(Ime::Commit("hel".into()));
    app.on_ime(Ime::Commit("lo".into()));
    assert!(app.page_field_key(&Key::Named(NamedKey::Enter), false));
    app.flush_page_inputs();

    let queued = app.code_take_queued("acme.a");
    let sent: Vec<_> = (queued.iter())
        .map(|body| {
            let message = Json::parse(body).unwrap();
            let method = message
                .get("method")
                .and_then(Json::as_str)
                .unwrap()
                .to_owned();
            (method, message.get("params").cloned().unwrap())
        })
        .collect();
    let methods: Vec<_> = sent.iter().map(|(method, _)| method.as_str()).collect();
    assert_eq!(methods, ["winc/input", "winc/submit"], "{queued:?}");
    for (_, params) in &sent {
        assert_eq!(params.get("page"), Some(&text("main")));
        assert_eq!(params.get("id"), Some(&text("q")));
        assert_eq!(params.get("value"), Some(&text("hello")));
    }
    delete_for_test(&dir).unwrap();
}

/// 跟踪所有语言的插件在文档改用另一种语言后收到文档关闭和带新语言的重新打开。
#[test]
fn a_document_switching_language_is_opened_again_with_the_new_one() {
    use std::time::Instant;

    let dir = sample_folder("settings-plugin-code-language-switch");
    let mut app = app_with(&dir, false);
    app.config.plugins_enabled = Some(true);
    app.receive_plugins(Some(Arc::new(PluginCatalog::load(
        dir.join("plugins"),
        &[],
        || true,
    ))));
    app.code_fake_documents("acme.a", &["*"]);
    app.code_fake_start("acme.a", "python3 main.py");
    app.open_path(&dir.join("short.rs"));
    app.code_tick(Instant::now());
    app.code_fake_sent("acme.a");
    app.editor.active_mut().unwrap().set_language("a.py");
    app.code_tick(Instant::now());
    let sent: Vec<Json> = (app.code_fake_sent("acme.a").iter())
        .map(|body| Json::parse(body).unwrap())
        .filter(|message| message.get("method") != Some(&text("winc/activeEditorChanged")))
        .collect();
    let field = |message: &Json, key: &str| {
        let params = message.get("params").and_then(|params| params.get(key));
        message
            .get(key)
            .or(params)
            .and_then(Json::as_str)
            .map(str::to_owned)
    };
    let got: Vec<_> = (sent.iter())
        .map(|message| (field(message, "method"), field(message, "language")))
        .collect();
    let closed = (Some("winc/documentClosed".to_owned()), None);
    let opened = (
        Some("winc/documentOpened".to_owned()),
        Some("python".to_owned()),
    );
    assert_eq!(got, [closed, opened]);
}

/// 插件打开页面不会更新操作许可，切换标签也不会改变编辑许可的目标。
#[test]
fn page_navigation_cannot_renew_or_redirect_grants() {
    let dir = sample_folder("settings-plugin-grant-origin");
    let (mut app, document, revision) = editor_with_plugin(&dir);
    app.code_fake_file_page("acme.a", "outline", &["*.txt"]);
    let open = |name: &str| {
        let params = Json::object([("path", text(name))]);
        Json::object([
            ("jsonrpc", text("2.0")),
            ("method", text("winc/openFile")),
            ("params", params),
        ])
        .compact()
    };
    app.code_interacted("acme.a");
    app.code_message("acme.a", &open("a.txt"));
    let page = app.editor.active().unwrap().id;
    assert!(app.plugin_page(page).is_some());
    app.code_message("acme.a", &open("short.rs"));
    assert_eq!(app.editor.active().unwrap().id, page);
    app.open_text_path(&dir.join("a.txt"));
    let other = app.editor.active().unwrap();
    let apply = |document: Json, revision| {
        let params = Json::object([
            ("document", document),
            ("revision", Json::Number(revision)),
            ("edits", Json::Array(vec![edit(1.0, 1.0, 1.0, "x")])),
        ]);
        request(text("edit"), "winc/applyEdit", params)
    };
    let wrong = apply(Json::Number(other.id.0 as f64), other.revision as f64);
    app.code_message("acme.a", &wrong);
    assert_eq!(
        last_reply(&mut app).get("error").unwrap().get("code"),
        Some(&Json::Number(-32004.0))
    );
    app.code_message("acme.a", &apply(document, revision));
    assert!(last_reply(&mut app).get("result").is_some());
    delete_for_test(&dir).unwrap();
}
