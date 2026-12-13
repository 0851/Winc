//! 页面更新、输入框替换和关闭时的编辑投递。

use super::*;
use crate::app::plugins::page_input::HitKind;
use crate::app::plugins::pages::PageState;

fn text(value: &str) -> Json {
    Json::String(value.into())
}

fn page_app(name: &str) -> (App, std::path::PathBuf) {
    let dir = sample_folder(name);
    let mut app = app_with(&dir, false);
    app.config.plugins_enabled = Some(true);
    app.receive_plugins(Some(Arc::new(PluginCatalog::load(
        dir.join("plugins"),
        &[],
        || true,
    ))));
    app.open_plugin_page("acme.a", "main", "A").unwrap();
    app.code_fake_start("acme.a", "python3 main.py");
    (app, dir)
}

fn node(kind: &str, fields: &[(&str, Json)]) -> Json {
    let mut map = vec![("type", text(kind))];
    map.extend(fields.iter().map(|(key, value)| (*key, value.clone())));
    Json::object(map)
}

fn notify(method: &str, params: Json) -> String {
    let message = Json::object([
        ("jsonrpc", text("2.0")),
        ("method", text(method)),
        ("params", params),
    ]);
    message.compact()
}

fn render_nodes(app: &mut App, nodes: Vec<Json>) {
    let params = Json::object([("page", text("main")), ("nodes", Json::Array(nodes))]);
    app.code_message("acme.a", &notify("winc/render", params));
}

fn update_node(app: &mut App, id: &str, replacement: Json) {
    let params = Json::object([
        ("page", text("main")),
        ("id", text(id)),
        ("node", replacement),
    ]);
    app.code_message("acme.a", &notify("winc/update", params));
}

/// 超出输入框数或节点数的替换保留原树及尚未送出的文字。
#[test]
fn page_update_rejects_truncated_children_atomically() {
    let (mut app, dir) = page_app("plugin-page-atomic");
    let doc = app.editor.active().unwrap().id;
    render_nodes(&mut app, vec![node("input", &[("id", text("old"))])]);
    let page = app.plugin_page_mut(doc).unwrap();
    page.inputs[0].field.set_text("local");
    page.inputs[0].changed = true;
    let PageState::Ready(before) = page.state.clone() else {
        panic!()
    };
    let fields = (0..65)
        .map(|i| node("input", &[("id", text(&i.to_string()))]))
        .collect();
    for children in [fields, vec![node("text", &[("text", text("line"))]); 4096]] {
        update_node(
            &mut app,
            "old",
            node("box", &[("children", Json::Array(children))]),
        );
        let page = app.plugin_page(doc).unwrap();
        let PageState::Ready(after) = &page.state else {
            panic!()
        };
        assert!(Arc::ptr_eq(&before, after));
        assert_eq!(page.inputs[0].field.text(), "local");
        assert!(page.inputs[0].changed);
    }
    delete_for_test(&dir).unwrap();
}

/// 关闭前按顺序发送最后的输入、合并后的取值和关闭事件，下一帧不再重复发送。
#[test]
fn page_close_delivers_pending_edits_once_in_order() {
    let (mut app, dir) = page_app("plugin-page-close");
    let doc = app.editor.active().unwrap().id;
    render_nodes(
        &mut app,
        vec![
            node("input", &[("id", text("body"))]),
            node(
                "checkbox",
                &[("id", text("checked")), ("value", Json::Bool(false))],
            ),
        ],
    );
    paint(&mut app);
    app.code_fake_sent("acme.a");
    let toggle = app
        .hits
        .plugin_page
        .iter()
        .position(|(_, h)| h.kind == HitKind::Toggle)
        .unwrap();
    for _ in 0..3 {
        app.click_page_button(toggle);
    }
    let input = &mut app.plugin_page_mut(doc).unwrap().inputs[0];
    input.field.set_text("last");
    input.changed = true;
    app.forget_plugin_page(doc);
    let messages: Vec<_> = app
        .code_fake_sent("acme.a")
        .iter()
        .map(|s| Json::parse(s).unwrap())
        .collect();
    let methods: Vec<_> = messages
        .iter()
        .map(|m| m.get("method").unwrap().as_str().unwrap())
        .collect();
    assert_eq!(methods, ["winc/input", "winc/change", "winc/pageClosed"]);
    assert_eq!(
        messages[0].get("params").unwrap().get("value"),
        Some(&text("last"))
    );
    assert_eq!(
        messages[1].get("params").unwrap().get("value"),
        Some(&Json::Bool(true))
    );
    app.flush_page_inputs();
    assert!(app.code_fake_sent("acme.a").is_empty());
    delete_for_test(&dir).unwrap();
}

/// 输入框与代码框沿用替换目标的标识，不得覆盖同名的兄弟输入框。
#[test]
fn replacement_inputs_cannot_take_a_siblings_edits() {
    let (mut app, dir) = page_app("plugin-page-inherited-input");
    let doc = app.editor.active().unwrap().id;
    render_nodes(
        &mut app,
        vec![
            node("button", &[("id", text("a"))]),
            node("input", &[("id", text("b")), ("value", text("kept"))]),
        ],
    );
    for replacement in [
        node("input", &[("id", text("b")), ("value", text("first"))]),
        node(
            "code",
            &[
                ("id", text("b")),
                ("editable", Json::Bool(true)),
                ("text", text("second")),
            ],
        ),
    ] {
        update_node(&mut app, "a", replacement);
        let page = app.plugin_page(doc).unwrap();
        assert_eq!(page.inputs.len(), 2);
        assert_eq!(
            page.inputs
                .iter()
                .find(|f| f.id == "b")
                .unwrap()
                .field
                .text(),
            "kept"
        );
    }
    let page = app.plugin_page(doc).unwrap();
    let code = page.inputs.iter().find(|f| f.id == "a").unwrap();
    assert!(code.language.is_some());
    assert_eq!(code.field.text(), "second");
    delete_for_test(&dir).unwrap();
}
