//! 代码插件页面中的容器节点：`winc/update` 按标识替换节点，标签组的选择以 `winc/change` 发回
//! 插件。

use super::*;
use crate::app::plugins::page_input::HitKind;
use crate::app::plugins::pages::{NodeKind, PageState, PageTree, Tone};

fn text(value: &str) -> Json {
    Json::String(value.into())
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

/// 打开的页面中 `winc/update` 只替换标识对应的一个节点，同一容器中的标签组原样保留。点击
/// 标签组的第二个标题打开它，合并发送一条 `winc/change`，带着标签组的标识、属性 `selected`
/// 和新的取值。
#[test]
fn an_update_replaces_one_node_and_a_tab_click_sends_a_change() {
    let dir = sample_folder("settings-plugin-code-nodes");
    let mut app = app_with(&dir, false);
    app.config.plugins_enabled = Some(true);
    app.receive_plugins(Some(Arc::new(PluginCatalog::load(
        dir.join("plugins"),
        &[],
        || true,
    ))));
    let (doc, _) = app.open_plugin_page("acme.a", "main", "A").unwrap();
    app.code_fake_start("acme.a", "python3 main.py");
    let views = node(
        "tabs",
        &[
            ("id", text("views")),
            ("titles", Json::Array(vec![text("One"), text("Two")])),
            (
                "children",
                Json::Array(vec![
                    node("text", &[("text", text("first"))]),
                    node("text", &[("text", text("second"))]),
                ]),
            ),
        ],
    );
    let status = node("text", &[("id", text("status")), ("text", text("Idle"))]);
    let column = node("box", &[("children", Json::Array(vec![status, views]))]);
    let params = Json::object([("page", text("main")), ("nodes", Json::Array(vec![column]))]);
    app.code_message("acme.a", &notify("winc/render", params));
    let tree = |app: &App| -> Arc<PageTree> {
        match &app.plugin_page(doc).unwrap().state {
            PageState::Ready(tree) => Arc::clone(tree),
            state => panic!("the page must receive the content: {state:?}"),
        }
    };
    let before = tree(&app);

    let busy = node("text", &[("text", text("Busy")), ("tone", text("warning"))]);
    let params = Json::object([
        ("page", text("main")),
        ("id", text("status")),
        ("node", busy),
    ]);
    app.code_message("acme.a", &notify("winc/update", params));
    let after = tree(&app);
    assert!(after.revision > before.revision);
    let (old, new) = (before.roots[0].children(), after.roots[0].children());
    assert_eq!(new[0].id.as_deref(), Some("status"));
    assert!(matches!(
        &new[0].kind,
        NodeKind::Rich(rich) if rich.text == "Busy" && rich.tone == Some(Tone::Warning)
    ));
    assert_eq!(old[1], new[1]);

    app.focus = Focus::Editor;
    paint(&mut app);
    let hits = &app.hits.plugin_page;
    let second = (hits.iter()).position(|(_, hit)| hit.kind == HitKind::Tab(1));
    app.code_fake_sent("acme.a");
    app.click_page_button(second.expect("a hit for the second title"));
    let open = |app: &App| {
        app.plugin_page(doc)
            .unwrap()
            .view
            .open_child("views", false, None, 2)
    };
    assert_eq!(open(&app), Some(1));
    app.flush_page_inputs();
    let changes: Vec<Json> = (app.code_fake_sent("acme.a").iter())
        .filter_map(|body| Json::parse(body))
        .filter(|message| message.get("method") == Some(&text("winc/change")))
        .collect();
    assert_eq!(changes.len(), 1, "{changes:?}");
    let params = changes[0].get("params").unwrap();
    assert_eq!(params.get("page"), Some(&text("main")));
    assert_eq!(params.get("id"), Some(&text("views")));
    assert_eq!(params.get("property"), Some(&text("selected")));
    assert_eq!(params.get("value"), Some(&Json::Number(1.0)));
    delete_for_test(&dir).unwrap();
}
