//! 代码插件请用户选择、输入，以及状态栏上的文字项。

use std::time::Instant;

use super::*;

fn text(value: &str) -> Json {
    Json::String(value.into())
}

/// 返回插件发给 Winc 的消息 `method` 的正文，`id` 为 `None` 时是通知。
fn message(id: Option<&str>, method: &str, params: Json) -> String {
    let mut fields = vec![
        ("jsonrpc", text("2.0")),
        ("method", text(method)),
        ("params", params),
    ];
    if let Some(id) = id {
        fields.push(("id", text(id)));
    }
    Json::object(fields).compact()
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
    app.code_fake_start("acme.a", "python3 main.py");
    app
}

/// 取出插件 `acme.a` 收到的标识为 `id` 的应答的结果。
fn result_of(app: &mut App, id: &str) -> Option<Json> {
    (app.code_fake_sent("acme.a").iter())
        .filter_map(|body| Json::parse(body))
        .find(|reply| reply.get("id") == Some(&text(id)))
        .and_then(|reply| reply.get("result").cloned())
}

/// 筛选之后选中的项按它在请求中的序号应答，应答带着请求的标识。用户关掉列表时应答 `null`。
#[test]
fn a_pick_replies_with_the_index_in_the_request() {
    let dir = sample_folder("settings-plugin-code-pick");
    let mut app = app_with_plugin(&dir);
    let item = |label: &str| Json::object([("label", text(label))]);
    let items = Json::Array(vec![item("alpha"), item("beta"), item("gamma")]);
    let params = Json::object([("title", text("Choose")), ("items", items.clone())]);
    let pick = message(Some("background"), "winc/showPick", params.clone());
    app.code_message("acme.a", &pick);
    assert!(!app.overlays.picker.open);
    app.start_new_entry(false);
    app.edit_field(|field| field.insert("unfinished"));
    app.code_interacted("acme.a");
    app.code_message("acme.a", &pick);
    assert!(!app.overlays.picker.open);
    assert_eq!(
        app.panels.name_input.as_ref().unwrap().field.text(),
        "unfinished"
    );
    app.close_name_input();
    app.code_interacted("acme.a");
    app.code_message("acme.a", &message(Some("p1"), "winc/showPick", params));
    assert!(app.overlays.picker.open && app.overlays.picker.plugin().is_some());
    app.overlays.picker.input.set_text("gam");
    app.picker_refresh();
    app.picker_accept();
    let index = Json::object([("index", Json::Number(2.0))]);
    assert_eq!(result_of(&mut app, "p1"), Some(index));
    assert!(!app.overlays.picker.open);

    let params = Json::object([("title", text("Again")), ("items", items)]);
    app.code_message("acme.a", &message(Some("p2"), "winc/showPick", params));
    app.close_picker();
    app.code_tick(Instant::now());
    let dismissed = Json::object([("index", Json::Null)]);
    assert_eq!(result_of(&mut app, "p2"), Some(dismissed));
    delete_for_test(&dir).unwrap();
}

/// 一个插件最多显示 4 个文字项。进程停止时它的文字项被移去，等待输入的对话框随之关闭。
#[test]
fn stopping_the_process_removes_its_status_items_and_input() {
    let dir = sample_folder("settings-plugin-code-status-stop");
    let mut app = app_with_plugin(&dir);
    for id in ["s1", "s2", "s3", "s4", "s5"] {
        let params = Json::object([("id", text(id)), ("text", text(id))]);
        app.code_message("acme.a", &message(None, "winc/setStatus", params));
    }
    assert_eq!(app.code_fake_status("acme.a"), ["s1", "s2", "s3", "s4"]);
    let params = Json::object([("title", text("Name"))]);
    app.code_interacted("acme.a");
    app.code_message("acme.a", &message(Some("i1"), "winc/showInput", params));
    assert!(app.overlays.plugin_input.is_some());

    app.code_fake_stop("acme.a");
    app.code_tick(Instant::now());
    assert!(app.overlays.plugin_input.is_none());
    assert!(app.code_fake_status("acme.a").is_empty());
    delete_for_test(&dir).unwrap();
}
