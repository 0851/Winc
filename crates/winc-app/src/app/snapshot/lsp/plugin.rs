//! 代码插件经 `winc/lspRequest` 使用文档已关联的语言服务器。

use std::sync::Arc;

use winc_config::Json;

use super::interactive::attach;
use super::*;
use crate::app::plugins::PluginCatalog;

/// 返回插件发给 Winc 的请求 `method` 的正文。
fn call(id: f64, method: &str, params: Json) -> String {
    Json::object([
        ("jsonrpc", Json::String("2.0".into())),
        ("id", Json::Number(id)),
        ("method", Json::String(method.into())),
        ("params", params),
    ])
    .compact()
}

/// 轮询服务器事件，直到插件收到对请求 `id` 的应答。
fn reply_to(app: &mut App, id: f64) -> Json {
    let until = Instant::now() + TIMEOUT;
    loop {
        app.poll_lsp(None);
        app.code_tick(Instant::now());
        let found = app
            .code_fake_sent("acme.a")
            .iter()
            .filter_map(|body| Json::parse(body))
            .find(|message| message.get("id") == Some(&Json::Number(id)));
        if let Some(reply) = found {
            return reply;
        }
        assert!(Instant::now() < until, "no reply to request {id}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// 插件的请求交给文档的服务器，使用 Winc 的文档 URI 而不是插件给出的，服务器收到请求前已有文档
/// 的当前文本，服务器的结果原样交还。
#[test]
fn plugin_requests_reach_the_attached_server_with_the_current_text() {
    let (mut app, dir, key, trace) = server_app("lsp-plugin-request", false);
    app.config.plugins_enabled = Some(true);
    app.receive_plugins(Some(Arc::new(PluginCatalog::load(
        dir.join("plugins"),
        &[],
        || true,
    ))));
    let app = attach(app, key);
    let mut app = app;
    app.code_fake_documents("acme.a", &["rust"]);
    app.code_fake_start("acme.a", "test");
    app.code_tick(Instant::now());
    let doc = app.editor.active().unwrap();
    let document = Json::Number(doc.id.0 as f64);

    app.code_message(
        "acme.a",
        &call(
            1.0,
            "winc/lspServers",
            Json::object([("document", document.clone())]),
        ),
    );
    let servers = reply_to(&mut app, 1.0);
    let listed = servers.get("result").and_then(|r| r.get("servers"));
    let expected = Json::parse(r#"[{"name":"fake-ls","encoding":"utf-16"}]"#).unwrap();
    assert_eq!(listed, Some(&expected), "{servers:?}");

    app.run(winc_editor::Command::Insert("x".into()));
    let revision = app.editor.active().unwrap().revision;
    let position = Json::parse(r#"{"line":0,"character":4}"#).unwrap();
    let elsewhere = Json::parse(r#"{"uri":"file:///elsewhere.rs"}"#).unwrap();
    let params = Json::object([("textDocument", elsewhere), ("position", position.clone())]);
    let body = Json::object([
        ("document", document),
        ("revision", Json::Number(revision as f64)),
        ("method", Json::String("textDocument/hover".into())),
        ("params", params),
    ]);
    app.code_message("acme.a", &call(2.0, "winc/lspRequest", body));
    let reply = reply_to(&mut app, 2.0);
    let result = reply.get("result").unwrap();
    assert_eq!(result.get("server"), Some(&Json::String("fake-ls".into())));
    assert_eq!(result.get("encoding"), Some(&Json::String("utf-16".into())));
    let hover = result.get("result").and_then(|r| r.get("contents"));
    let value = hover.and_then(|c| c.get("value")?.as_str());
    assert!(
        value.is_some_and(|v| v.contains("Application entry point")),
        "{reply:?}"
    );

    let uri = winc_lsp::file_uri(&dir.join("short.rs")).unwrap();
    let frames: Vec<_> = std::fs::read_to_string(&trace)
        .unwrap()
        .lines()
        .filter_map(Json::parse)
        .collect();
    let method = |frame: &Json| {
        frame
            .get("method")
            .and_then(Json::as_str)
            .map(str::to_owned)
    };
    let hover_at = frames
        .iter()
        .position(|f| method(f).as_deref() == Some("textDocument/hover"))
        .unwrap();
    let params = frames[hover_at].get("params").unwrap();
    let sent_uri = params
        .get("textDocument")
        .and_then(|t| t.get("uri")?.as_str());
    assert_eq!(sent_uri, Some(uri.as_str()));
    assert_eq!(params.get("position"), Some(&position));
    let changed = frames[..hover_at]
        .iter()
        .rev()
        .find(|f| method(f).as_deref() == Some("textDocument/didChange"))
        .expect("the server must receive the edit before the request");
    assert!(changed.compact().contains('x'));
    finish_server_fixture(app, dir);
}
