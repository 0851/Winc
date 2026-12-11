//! 代码插件页面中的容器节点：`winc/update` 按标识替换节点，标签组的选择以 `winc/change` 发回
//! 插件。

use super::*;
use crate::app::plugins::page_input::HitKind;
use crate::app::plugins::pages::{NodeKind, PageState, PageTree, Tone};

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

fn slider_page(name: &str) -> (App, std::path::PathBuf, cpui_render::Rect) {
    let (mut app, dir) = page_app(name);
    render_slider(&mut app, 2.0);
    paint(&mut app);
    let track = app
        .hits
        .plugin_page
        .iter()
        .find_map(|(_, hit)| match hit.kind {
            HitKind::Slider(track) => Some(track),
            _ => None,
        })
        .unwrap();
    app.code_fake_sent("acme.a");
    (app, dir, track)
}

fn render_slider(app: &mut App, lo: f64) {
    let slider = node(
        "slider",
        &[
            ("id", text("x")),
            ("min", Json::Number(0.0)),
            ("max", Json::Number(10.0)),
            ("step", Json::Number(0.25)),
            (
                "value",
                Json::Array(vec![Json::Number(lo), Json::Number(7.0)]),
            ),
        ],
    );
    let params = Json::object([("page", text("main")), ("nodes", Json::Array(vec![slider]))]);
    app.code_message("acme.a", &notify("winc/render", params));
}

/// 同一帧内多次拖动只发最后的取值，松开时再发一次。滑钮吸附到刻度且不越界或交叉。
#[test]
fn page_slider_snaps_clamps_and_flushes_the_final_range() {
    use winit::event::MouseButton;
    let (mut app, dir, track) = slider_page("settings-plugin-page-slider");
    let move_to =
        |app: &mut App, n: f32| app.on_mouse_move(track.x + n * track.w / 10.0, track.y + 2.0);
    let flush = |app: &mut App, lo, hi| {
        app.flush_page_inputs();
        let changes: Vec<_> = app
            .code_fake_sent("acme.a")
            .iter()
            .filter_map(|body| Json::parse(body))
            .filter(|m| m.get("method") == Some(&text("winc/change")))
            .collect();
        assert_eq!(changes.len(), 1, "{changes:?}");
        let params = changes[0].get("params").unwrap();
        assert_eq!(params.get("id"), Some(&text("x")));
        assert_eq!(params.get("property"), Some(&text("value")));
        assert_eq!(
            params.get("value"),
            Some(&Json::Array(vec![Json::Number(lo), Json::Number(hi)]))
        );
    };
    move_to(&mut app, 2.0);
    app.on_mouse_down(MouseButton::Left);
    move_to(&mut app, 3.3);
    move_to(&mut app, 4.63);
    flush(&mut app, 4.75, 7.0);
    move_to(&mut app, -1.0);
    flush(&mut app, 0.0, 7.0);
    move_to(&mut app, 9.0);
    flush(&mut app, 7.0, 7.0);
    app.on_mouse_up(MouseButton::Left);
    flush(&mut app, 7.0, 7.0);
    move_to(&mut app, 8.0);
    app.on_mouse_down(MouseButton::Left);
    move_to(&mut app, 12.0);
    flush(&mut app, 7.0, 10.0);
    move_to(&mut app, 1.0);
    app.on_mouse_up(MouseButton::Left);
    flush(&mut app, 7.0, 7.0);
    delete_for_test(&dir).unwrap();
}

/// 拖动期间忽略渲染的取值，松开后即使内容散列不变也以渲染的取值为准。
#[test]
fn page_render_replaces_a_local_patch_except_during_slider_drag() {
    use crate::app::plugins::pages::controls::Widget;
    use winit::event::MouseButton;
    let (mut app, dir, track) = slider_page("settings-plugin-page-render");
    let doc = app.editor.active().unwrap().id;
    let lo = |app: &App| match app.plugin_page(doc).unwrap().widget("x") {
        Some(Widget::Slider { value, .. }) => value.lo.get(),
        _ => panic!("missing slider"),
    };
    app.on_mouse_move(track.x + track.w * 0.4, track.y + 2.0);
    app.on_mouse_down(MouseButton::Left);
    assert_eq!(lo(&app), 4.0);
    render_slider(&mut app, 1.0);
    paint(&mut app);
    assert_eq!(lo(&app), 4.0);
    app.on_mouse_up(MouseButton::Left);
    assert_eq!(lo(&app), 4.0);
    render_slider(&mut app, 1.0);
    assert_eq!(lo(&app), 1.0);
    delete_for_test(&dir).unwrap();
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

/// 移除前一项时，标题、默认选择和本地选择均跟随原来的子节点。
#[test]
fn page_tab_removal_preserves_both_selections_and_shifted_ids() {
    let (mut app, dir) = page_app("plugin-page-tab-removal");
    let doc = app.editor.active().unwrap().id;
    let children = ["a", "b", "c"].map(|id| node("text", &[("id", text(id)), ("text", text(id))]));
    render_nodes(
        &mut app,
        vec![node(
            "tabs",
            &[
                ("id", text("group")),
                ("selected", Json::Number(1.0)),
                ("titles", Json::Array(vec![text("A"), text("B"), text("C")])),
                ("children", Json::Array(children.into())),
            ],
        )],
    );
    app.plugin_page_mut(doc)
        .unwrap()
        .view
        .choose("group", Some(1), Some(2));
    update_node(&mut app, "a", Json::Null);
    update_node(&mut app, "c", node("text", &[("text", text("changed"))]));
    let page = app.plugin_page(doc).unwrap();
    let PageState::Ready(tree) = &page.state else {
        panic!()
    };
    let NodeKind::Tabs {
        titles,
        selected,
        children,
        ..
    } = &tree.roots[0].kind
    else {
        panic!()
    };
    assert_eq!(titles, &["B", "C"]);
    assert_eq!(*selected, Some(0));
    assert_eq!(page.view.open_child("group", false, *selected, 2), Some(1));
    assert!(matches!(&children[1].kind, NodeKind::Text(s) if s == "changed"));
    delete_for_test(&dir).unwrap();
}
