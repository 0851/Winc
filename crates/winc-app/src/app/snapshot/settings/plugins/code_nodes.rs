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

/// grow 容器取得兄弟节点之外的剩余高度，整页不再整体滚动，容器内容在自身内滚动。
#[test]
fn growing_box_fills_the_page_and_scrolls_inside() {
    use crate::layout::RowKind;
    let (mut app, dir) = page_app("plugin-page-grow");
    let doc = app.editor.active().unwrap().id;
    let lines = (0..80)
        .map(|i| node("text", &[("text", text(&format!("line {i}")))]))
        .collect::<Vec<_>>();
    let page = |grow: bool| {
        let thread = node(
            "box",
            &[
                ("id", text("thread")),
                ("grow", Json::Bool(grow)),
                ("anchor", text("end")),
                ("children", Json::Array(lines.clone())),
            ],
        );
        vec![
            node("heading", &[("text", text("Top"))]),
            thread,
            node("button", &[("id", text("send")), ("text", text("Send"))]),
        ]
    };
    render_nodes(&mut app, page(true));
    paint(&mut app);
    let layout = app.preview.pages.current(doc).unwrap();
    let room = layout.viewport.0 - 2.0 * layout.viewport.1;
    assert_eq!(layout.max_scroll, 0.0);
    assert!((layout.height - room).abs() < 0.01);
    let [_, thread, send] = &layout.blocks[..] else {
        panic!("three blocks")
    };
    assert!((send.y + send.laid.h - room).abs() < 0.01);
    let RowKind::Container { content, .. } = &thread.laid.rows[0].kind else {
        panic!("the growing box is a container")
    };
    assert!(thread.laid.h > 0.0 && content.h > thread.laid.h);

    render_nodes(&mut app, page(false));
    paint(&mut app);
    assert!(app.preview.pages.current(doc).unwrap().max_scroll > 0.0);
    delete_for_test(&dir).unwrap();
}

/// grow 容器内的 grow 子容器在外层容器的高度内排布，外层容器不因此滚动。
#[test]
fn growing_box_inside_a_growing_column_shares_its_height() {
    use crate::layout::RowKind;
    let (mut app, dir) = page_app("plugin-page-grow-nested");
    let doc = app.editor.active().unwrap().id;
    let lines = (0..80)
        .map(|i| node("text", &[("text", text(&format!("line {i}")))]))
        .collect::<Vec<_>>();
    let thread = node(
        "box",
        &[("grow", Json::Bool(true)), ("children", Json::Array(lines))],
    );
    let panel = node(
        "box",
        &[
            ("grow", Json::Bool(true)),
            (
                "children",
                Json::Array(vec![
                    node("heading", &[("text", text("Top"))]),
                    thread,
                    node("button", &[("id", text("send")), ("text", text("Send"))]),
                ]),
            ),
        ],
    );
    render_nodes(&mut app, vec![panel]);
    paint(&mut app);
    let layout = app.preview.pages.current(doc).unwrap();
    let room = layout.viewport.0 - 2.0 * layout.viewport.1;
    assert_eq!(layout.max_scroll, 0.0);
    let RowKind::Container { content, .. } = &layout.blocks[0].laid.rows[0].kind else {
        panic!("the outer box is a container")
    };
    assert!((content.h - room).abs() < 0.01);
    let bottom = content.rows.iter().map(|r| r.y + r.h).fold(0.0, f32::max);
    assert!((bottom - room).abs() < 0.01);
    let RowKind::Container { content: inner, .. } = &content.rows[1].kind else {
        panic!("the inner box is a container")
    };
    assert!(content.rows[1].h > 0.0 && inner.h > content.rows[1].h);
    delete_for_test(&dir).unwrap();
}

/// submit 为 enter 的多行输入框中回车提交、Shift+回车换行，输入法组字时回车不提交。
#[test]
fn enter_submits_a_multiline_input_unless_composing() {
    use winit::keyboard::{Key, ModifiersState, NamedKey};
    let (mut app, dir) = page_app("plugin-page-enter-submit");
    let doc = app.editor.active().unwrap().id;
    let enter = Key::Named(NamedKey::Enter);
    let press = |app: &mut App, submit: Option<&str>, modifiers, composing: bool| {
        let mut fields = vec![("id", text("msg")), ("multiline", Json::Bool(true))];
        fields.extend(submit.map(|mode| ("submit", text(mode))));
        render_nodes(app, vec![node("input", &fields)]);
        paint(app);
        app.focus_page_field(doc, "msg".into());
        app.focused_page_field().unwrap().field.set_text("");
        app.code_fake_sent("acme.a");
        app.pointer.modifiers = modifiers;
        app.ime.field_preedit = if composing {
            "ni".into()
        } else {
            String::new()
        };
        assert!(app.page_field_key(&enter, false));
        let sent = app.code_fake_sent("acme.a");
        let submits = sent.iter().filter(|s| s.contains("winc/submit")).count();
        (
            submits,
            app.focused_page_field().unwrap().field.text().to_owned(),
        )
    };
    let (none, shift) = (ModifiersState::empty(), ModifiersState::SHIFT);
    assert_eq!(
        press(&mut app, Some("enter"), none, false),
        (1, String::new())
    );
    assert_eq!(
        press(&mut app, Some("enter"), shift, false),
        (0, "\n".into())
    );
    assert_eq!(
        press(&mut app, Some("enter"), none, true),
        (0, String::new())
    );
    assert_eq!(press(&mut app, None, none, false), (0, "\n".into()));
    assert_eq!(
        press(&mut app, Some("modifier"), none, false),
        (0, "\n".into())
    );
    delete_for_test(&dir).unwrap();
}

/// 可滚动容器的内容与兄弟节点同宽，滚动条不占用内容的宽度。
#[test]
fn scrolling_box_content_keeps_the_column_edges() {
    use crate::layout::RowKind;
    let (mut app, dir) = page_app("plugin-page-column-edges");
    let doc = app.editor.active().unwrap().id;
    let lines = (0..80)
        .map(|i| node("text", &[("text", text(&format!("line {i}")))]))
        .collect::<Vec<_>>();
    let scrolling = |fields: &[(&str, Json)]| {
        let mut all = vec![("children", Json::Array(lines.clone()))];
        all.extend(fields.iter().map(|(k, v)| (*k, v.clone())));
        node("box", &all)
    };
    render_nodes(
        &mut app,
        vec![
            node("separator", &[]),
            scrolling(&[("grow", Json::Bool(true))]),
            scrolling(&[("maxHeight", Json::Number(120.0))]),
        ],
    );
    paint(&mut app);
    let layout = app.preview.pages.current(doc).unwrap();
    let first = layout.blocks[0].laid.rows[0].w;
    for block in &layout.blocks[1..] {
        let row = &block.laid.rows[0];
        let RowKind::Container { content, .. } = &row.kind else {
            panic!("the scrolling box is a container")
        };
        assert_eq!((row.x, row.w), (content.rows[0].x, content.rows[0].w));
        assert_eq!(row.w, first);
    }
    delete_for_test(&dir).unwrap();
}

/// 可点击的容器把标识发回插件，容器中的按钮仍发自己的标识，没有标识的容器不可点击。
#[test]
fn clickable_box_sends_its_id_unless_a_control_inside_takes_the_click() {
    let (mut app, dir) = page_app("plugin-page-click-box");
    let row = |id: Option<&str>| {
        let mut fields = vec![
            ("click", Json::Bool(true)),
            (
                "children",
                Json::Array(vec![
                    node("text", &[("text", text("Open"))]),
                    node("button", &[("id", text("inner")), ("text", text("Go"))]),
                ]),
            ),
        ];
        fields.extend(id.map(|id| ("id", text(id))));
        node("box", &fields)
    };
    render_nodes(&mut app, vec![row(Some("row")), row(None)]);
    paint(&mut app);
    let regions: Vec<_> = (app.hits.plugin_page.iter().enumerate())
        .filter(|(_, (_, hit))| hit.kind == HitKind::Region)
        .map(|(at, _)| at)
        .collect();
    assert_eq!(regions.len(), 1);
    let button = app
        .hits
        .plugin_page
        .iter()
        .position(|(_, h)| h.kind == HitKind::Button)
        .unwrap();
    assert!(button < regions[0]);
    let clicked = |app: &mut App, at: usize| {
        app.code_fake_sent("acme.a");
        let (rect, _) = app.hits.plugin_page[at].clone();
        app.pointer.mouse = (rect.x + 1.0, rect.y + 1.0);
        app.click_page_button(at);
        let sent = app.code_fake_sent("acme.a");
        let click = sent.iter().find(|s| s.contains("winc/click")).unwrap();
        Json::parse(click)
            .unwrap()
            .get("params")
            .unwrap()
            .get("id")
            .cloned()
    };
    assert_eq!(clicked(&mut app, regions[0]), Some(text("row")));
    assert_eq!(clicked(&mut app, button), Some(text("inner")));
    delete_for_test(&dir).unwrap();
}

/// 声明的按键发给插件而不执行默认动作，未声明的按键不变，组字时从不捕获，声明的回车优先于
/// 回车提交。
#[test]
fn declared_input_keys_go_to_the_plugin() {
    use winit::keyboard::{Key, ModifiersState, NamedKey};
    let (mut app, dir) = page_app("plugin-page-input-keys");
    let doc = app.editor.active().unwrap().id;
    let input = |keys: &[&str]| {
        let keys = keys.iter().map(|k| text(k)).collect();
        node(
            "input",
            &[
                ("id", text("msg")),
                ("multiline", Json::Bool(true)),
                ("submit", text("enter")),
                ("keys", Json::Array(keys)),
            ],
        )
    };
    render_nodes(&mut app, vec![input(&["up", "enter", "shift+tab"])]);
    paint(&mut app);
    app.focus_page_field(doc, "msg".into());
    let field = &mut app.focused_page_field().unwrap().field;
    field.set_text("one\ntwo");
    field.set_caret(7, false);
    let press = |app: &mut App, key: NamedKey, shift: bool, composing: bool| {
        app.code_fake_sent("acme.a");
        app.pointer.modifiers = if shift {
            ModifiersState::SHIFT
        } else {
            ModifiersState::empty()
        };
        app.ime.field_preedit = if composing {
            "ni".into()
        } else {
            String::new()
        };
        assert!(
            app.page_field_key(&Key::Named(key), false) || composing || key == NamedKey::ArrowDown
        );
        (app.code_fake_sent("acme.a"))
            .iter()
            .filter_map(|s| Json::parse(s))
            .inspect(|m| assert_ne!(m.get("method"), Some(&text("winc/submit"))))
            .filter(|m| m.get("method").and_then(Json::as_str) == Some("winc/key"))
            .filter_map(|m| m.get("params")?.get("key")?.as_str().map(str::to_owned))
            .collect::<Vec<_>>()
    };
    assert_eq!(press(&mut app, NamedKey::ArrowUp, false, false), ["up"]);
    assert_eq!(press(&mut app, NamedKey::Enter, false, false), ["enter"]);
    assert_eq!(press(&mut app, NamedKey::Tab, true, false), ["shift+tab"]);
    assert!(press(&mut app, NamedKey::ArrowUp, false, true).is_empty());
    assert!(press(&mut app, NamedKey::ArrowDown, false, false).is_empty());
    assert!(press(&mut app, NamedKey::Enter, true, false).is_empty());
    assert_eq!(app.focused_page_field().unwrap().field.text(), "one\ntwo\n");
    delete_for_test(&dir).unwrap();
}

/// 替换输入框节点以改变声明的按键时，文字、选区、焦点和组字都保持不变。
#[test]
fn replacing_an_input_keeps_its_text_selection_focus_and_composition() {
    let (mut app, dir) = page_app("plugin-page-input-keys-update");
    let doc = app.editor.active().unwrap().id;
    let input = |keys: &[&str]| {
        let keys = keys.iter().map(|k| text(k)).collect();
        node(
            "input",
            &[
                ("id", text("msg")),
                ("value", text("initial")),
                ("keys", Json::Array(keys)),
            ],
        )
    };
    render_nodes(&mut app, vec![input(&["up"])]);
    paint(&mut app);
    app.focus_page_field(doc, "msg".into());
    let field = &mut app.focused_page_field().unwrap().field;
    field.set_text("hello world");
    field.set_caret(2, false);
    field.set_caret(7, true);
    app.ime.field_preedit = "ni".into();
    update_node(&mut app, "msg", input(&["tab"]));
    let page = app.plugin_page(doc).unwrap();
    assert!(page.declares_key("tab") && !page.declares_key("up"));
    assert_eq!(page.focus.as_deref(), Some("msg"));
    let field = &page.inputs[0].field;
    assert_eq!((field.text(), field.selection()), ("hello world", (2, 7)));
    assert_eq!(app.ime.field_preedit, "ni");
    delete_for_test(&dir).unwrap();
}

/// 声明接收图片的输入框收到剪贴板中的图片，发给插件的是 base64，不插入文字，超过上限的图片
/// 被拒绝。
#[test]
fn pasting_an_image_into_an_accepting_input_sends_it_to_the_plugin() {
    let (mut app, dir) = page_app("plugin-page-paste-image");
    let doc = app.editor.active().unwrap().id;
    render_nodes(
        &mut app,
        vec![
            node(
                "input",
                &[("id", text("msg")), ("images", Json::Bool(true))],
            ),
            node("input", &[("id", text("plain"))]),
        ],
    );
    paint(&mut app);
    let sent = |app: &mut App| {
        (app.code_fake_sent("acme.a").iter())
            .filter_map(|s| Json::parse(s))
            .filter(|m| m.get("method") == Some(&text("winc/paste")))
            .map(|m| m.get("params").unwrap().clone())
            .collect::<Vec<_>>()
    };
    app.focus_page_field(doc, "msg".into());
    app.clipboard.copied = Some("ignored text".into());
    app.clipboard.copied_image = Some(vec![0x89, b'P', b'N', b'G']);
    app.paste();
    let params = sent(&mut app).pop().unwrap();
    assert_eq!(params.get("id"), Some(&text("msg")));
    assert_eq!(params.get("mime"), Some(&text("image/png")));
    assert_eq!(params.get("data"), Some(&text("iVBORw==")));
    assert_eq!(app.focused_page_field().unwrap().field.text(), "");

    app.clipboard.copied_image = Some(vec![0; 3_000_001]);
    app.paste();
    assert!(sent(&mut app).is_empty());
    assert_eq!(app.focused_page_field().unwrap().field.text(), "");

    app.focus_page_field(doc, "plain".into());
    app.clipboard.copied_image = Some(vec![0x89, b'P', b'N', b'G']);
    app.paste();
    assert!(sent(&mut app).is_empty());
    assert_eq!(
        app.focused_page_field().unwrap().field.text(),
        "ignored text"
    );
    delete_for_test(&dir).unwrap();
}
