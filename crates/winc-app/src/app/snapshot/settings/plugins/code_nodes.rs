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

/// 滚动嵌套容器后旧按钮坐标立即失效，局部更新保留偏移，定位只移动目标所在的容器。
#[test]
fn page_nested_scroll_invalidates_hits_and_preserves_the_container() {
    let (mut app, dir) = page_app("settings-plugin-page-box");
    let doc = app.editor.active().unwrap().id;
    app.code_message(
        "acme.a",
        r#"{"method":"winc/render","params":{"page":"main","width":"wide","nodes":[
        {"type":"box","id":"outer","maxHeight":120,"style":"card","selected":true,"children":[
            {"type":"box","id":"inner","maxHeight":80,"children":[
                {"type":"button","id":"run","text":"Run","icon":"winc:run","compact":true},
                {"type":"text","id":"out","text":"一\n二\n三\n四\n五\n六\n七\n八\n九"},
                {"type":"input","id":"name"}]},
            {"type":"text","text":"下\n一\n行"}]}]}}"#,
    );
    paint(&mut app);
    let (rect, hit) = &app.hits.plugin_page[0];
    assert_eq!(&*hit.id, "run");
    assert_eq!(rect.w, rect.h);
    let at = (rect.x + 4.0, rect.y + 4.0);
    app.scroll_target_by(crate::app::ScrollTarget::Page(doc), at, false, (0.0, -48.0));
    assert!(app.page_hit_at(0, at).is_none());
    update_node(
        &mut app,
        "out",
        node(
            "text",
            &[("text", text("新\n一\n二\n三\n四\n五\n六\n七\n八\n九"))],
        ),
    );
    paint(&mut app);
    let offsets = &app.plugin_page(doc).unwrap().view.offsets;
    assert_eq!(offsets["inner"], 48.0);
    assert!(!offsets.contains_key("outer"));
    assert!(!app.hits.plugin_page.iter().any(|(_, h)| &*h.id == "name"));
    app.page_interaction(Some(doc));
    app.code_message(
        "acme.a",
        r#"{"id":1,"method":"winc/focus","params":{"page":"main","id":"name"}}"#,
    );
    paint(&mut app);
    assert!(app.hits.plugin_page.iter().any(|(_, h)| &*h.id == "name"));
    assert_eq!(app.focused_page_field().unwrap().id, "name");
    delete_for_test(&dir).unwrap();
}

/// 分帧排版期间保留原焦点，目标出现后才将组字提交给新输入框。
#[test]
fn page_field_waits_for_its_row_across_sibling_updates() {
    use winit::event::Ime;
    let (mut app, dir) = page_app("plugin-page-deferred-field");
    let doc = app.editor.active().unwrap().id;
    let list = node("list", &[("items", Json::Array(vec![text("项"); 70]))]);
    let cell = node(
        "code",
        &[
            ("id", text("cell")),
            ("editable", Json::Bool(true)),
            ("text", text("行")),
        ],
    );
    let row = node(
        "box",
        &[
            ("direction", text("row")),
            ("children", Json::Array(vec![list.clone(), list, cell])),
        ],
    );
    render_nodes(
        &mut app,
        vec![
            node("text", &[("id", text("status")), ("text", text("一"))]),
            node("input", &[("id", text("old"))]),
            row,
        ],
    );
    app.page_interaction(Some(doc));
    app.focus_page_field(doc, "old".into());
    app.code_message(
        "acme.a",
        r#"{"id":1,"method":"winc/focus","params":{"page":"main","id":"cell"}}"#,
    );
    paint_once(&mut app);
    assert_eq!(app.focused_page_field().unwrap().id, "old");
    update_node(&mut app, "status", node("text", &[("text", text("二"))]));
    paint_once(&mut app);
    assert_eq!(app.focused_page_field().unwrap().id, "cell");
    app.on_ime(Ime::Preedit("拼".into(), Some((3, 3))));
    paint_once(&mut app);
    app.on_ime(Ime::Commit("拼".into()));
    assert_eq!(app.focused_page_field().unwrap().field.text(), "行拼");
    delete_for_test(&dir).unwrap();
}

/// 后台窗格首次点击第三行后，输入不得落在首行。
#[test]
fn page_first_click_uses_the_background_panes_field_geometry() {
    use winit::event::Ime;
    let (mut app, dir) = page_app("plugin-page-background-click");
    let doc = app.editor.active().unwrap().id;
    app.split_editor(winc_editor::panes::Axis::Row);
    app.editor.new_untitled();
    app.code_message(
        "acme.a",
        r#"{"method":"winc/render","params":{"page":"main","nodes":[
        {"type":"code","id":"cell","editable":true,"text":"一\n二\n三"}]}}"#,
    );
    paint(&mut app);
    let rect = app
        .hits
        .plugin_page
        .iter()
        .find(|(_, hit)| hit.doc == doc && &*hit.id == "cell")
        .unwrap()
        .0;
    click(&mut app, (rect.right() - 12.0, rect.bottom() - 10.0));
    app.on_ime(Ime::Commit("四".into()));
    assert_eq!(
        app.focused_page_field().unwrap().field.text(),
        "一\n二\n三四"
    );
    delete_for_test(&dir).unwrap();
}

/// 多层滚动后可见的光标仍指向原输入框，上方内容变化不移动组字位置。
#[test]
fn page_anchor_preserves_the_composing_cell_across_nested_updates() {
    use winit::event::Ime;

    let (mut app, dir) = page_app("plugin-page-anchor-ime");
    let doc = app.editor.active().unwrap().id;
    let before = "上\n".repeat(48);
    let code = "值\n".repeat(34);
    let content = format!(
        r#"{{"method":"winc/render","params":{{"page":"main","nodes":[
        {{"type":"text","id":"before","text":{before:?}}},
        {{"type":"box","id":"outer","maxHeight":96,"style":"card","children":[
            {{"type":"text","id":"log","text":"一\n二\n三\n四"}},
            {{"type":"box","id":"inner","maxHeight":140,"children":[
                {{"type":"text","id":"out","text":"一\n二"}},
                {{"type":"code","id":"cell","editable":true,"text":{code:?}}}
            ]}}
        ]}}
    ]}}}}"#
    );
    app.code_message("acme.a", &content);
    paint(&mut app);
    app.page_interaction(Some(doc));
    app.code_message(
        "acme.a",
        r#"{"id":0,"method":"winc/reveal","params":{"page":"main","id":"cell"}}"#,
    );
    paint(&mut app);
    assert!(app.plugin_page(doc).unwrap().focus.is_none());
    assert!(
        app.hits
            .plugin_page
            .iter()
            .any(|(_, hit)| &*hit.id == "cell")
    );
    app.code_message(
        "acme.a",
        r#"{"id":1,"method":"winc/focus","params":{"page":"main","id":"cell"}}"#,
    );
    paint(&mut app);
    let caret = app.ime.cursor.unwrap();
    let hit = |app: &App| {
        app.hits
            .plugin_page
            .iter()
            .find(|(_, hit)| &*hit.id == "cell")
            .unwrap()
            .0
    };
    assert!(hit(&app).contains(caret.x, caret.y));
    assert!(caret.bottom() <= hit(&app).bottom());
    app.on_ime(Ime::Preedit("拼".into(), Some((3, 3))));
    update_node(
        &mut app,
        "before",
        node("text", &[("text", text(&format!("新\n{before}")))]),
    );
    update_node(
        &mut app,
        "log",
        node("text", &[("text", text("一\n二\n三"))]),
    );
    update_node(
        &mut app,
        "out",
        node("text", &[("text", text("一\n二\n三\n四"))]),
    );
    paint(&mut app);
    assert_eq!(app.ime.cursor.unwrap().y, caret.y);
    assert!(hit(&app).contains(caret.x, caret.y));
    assert_eq!(app.ime.field_preedit, "拼");
    app.on_ime(Ime::Commit("拼".into()));
    assert_eq!(
        app.focused_page_field().unwrap().field.text(),
        format!("{code}拼")
    );
    app.focused_field().unwrap().move_to_edge(false, false);
    paint(&mut app);
    let top = app.ime.cursor.unwrap();
    assert!(hit(&app).contains(top.x, top.y));
    app.on_ime(Ime::Preedit("首".into(), Some((3, 3))));
    paint(&mut app);
    app.on_ime(Ime::Commit("首\n".into()));
    paint(&mut app);
    app.focused_field().unwrap().move_to_edge(true, false);
    paint(&mut app);
    let last = app.ime.cursor.unwrap();
    assert!(hit(&app).contains(last.x, last.y));
    let field = app.focused_field().unwrap();
    assert_eq!(
        field.view.position_at_point(last.x, last.y),
        format!("首\n{code}拼").len()
    );
    delete_for_test(&dir).unwrap();
}

/// 末尾新增按钮后命中新的按钮，向上滚动后追加内容不改变原位置的目标。
#[test]
fn page_anchor_end_keeps_hits_on_the_visible_button() {
    let (mut app, dir) = page_app("plugin-page-anchor-hit");
    let doc = app.editor.active().unwrap().id;
    let render = |app: &mut App, ids: &[&str]| {
        let children = ids
            .iter()
            .map(|id| {
                let button = node("button", &[("id", text(id)), ("text", text(id))]);
                node("box", &[("children", Json::Array(vec![button]))])
            })
            .collect();
        render_nodes(
            app,
            vec![node(
                "box",
                &[
                    ("id", text("stream")),
                    ("maxHeight", Json::Number(28.0)),
                    ("anchor", text("end")),
                    ("children", Json::Array(children)),
                ],
            )],
        );
        paint(app);
    };
    render(&mut app, &["甲", "乙"]);
    let (rect, hit) = &app.hits.plugin_page[0];
    assert_eq!(&*hit.id, "乙");
    let at = (rect.x + 4.0, rect.y + 4.0);
    render(&mut app, &["甲", "乙", "丙"]);
    assert_eq!(&*app.page_hit_at(0, at).unwrap().1.id, "丙");
    app.scroll_page_boxes(doc, at, 200.0);
    assert!(app.page_hit_at(0, at).is_none());
    render(&mut app, &["甲", "乙", "丙", "丁"]);
    assert_eq!(&*app.page_hit_at(0, at).unwrap().1.id, "甲");
    app.scroll_page_boxes(doc, at, -200.0);
    render(&mut app, &["甲", "乙", "丙", "丁", "戊"]);
    assert_eq!(&*app.page_hit_at(0, at).unwrap().1.id, "戊");
    delete_for_test(&dir).unwrap();
}

/// 嵌套滚动后只激活可见的内层节点，按钮仍收到点击，键盘激活只作用于焦点节点。
#[test]
fn page_activation_targets_the_visible_node_or_focused_parent() {
    use winit::keyboard::{Key, NamedKey};

    let mut app = blank_app(false);
    app.plugins = Some(Box::default());
    let (doc, _) = app.open_plugin_page("acme.a", "main", "A").unwrap();
    app.code_fake_start("acme.a", "test");
    app.code_message(
        "acme.a",
        r#"{"method":"winc/render","params":{"page":"main","nodes":[
        {"type":"box","id":"card","style":"card","activate":true,"maxHeight":128,"children":[
            {"type":"box","id":"inner","maxHeight":80,"anchor":"end","children":[
                {"type":"markdown","id":"old","activate":true,"source":"一\n\n二\n\n三"},
                {"type":"markdown","id":"note","activate":true,"source":"中文"},
                {"type":"button","id":"run","text":"Run"}]}]}]}}"#,
    );
    paint(&mut app);
    let button = app.hits.plugin_page[0].0;
    let at = (button.x + 3.0, button.y - 20.0);
    click(&mut app, at);
    app.pointer.last_click.as_mut().unwrap().at = std::time::Instant::now();
    click(&mut app, at);
    assert!(
        app.plugin_page(doc)
            .unwrap()
            .view
            .selection
            .as_ref()
            .unwrap()
            .range()
            .is_empty()
    );
    app.page_key_in(doc, &Key::Named(NamedKey::Tab));
    app.page_key_in(doc, &Key::Named(NamedKey::Enter));
    let at = (button.x + 3.0, button.y + 3.0);
    click(&mut app, at);
    click(&mut app, at);
    let events: Vec<_> = app
        .code_fake_sent("acme.a")
        .iter()
        .filter_map(|body| Json::parse(body))
        .filter_map(|msg| {
            let method = msg.get("method")?.as_str()?;
            let params = msg.get("params")?;
            matches!(method, "winc/activate" | "winc/click")
                .then(|| (method.to_owned(), params.clone()))
        })
        .collect();
    let event = |method: &str, id: &str| {
        (
            method.to_owned(),
            Json::object([
                ("page", text("main")),
                ("tab", Json::Number(doc.0 as f64)),
                ("id", text(id)),
            ]),
        )
    };
    assert_eq!(
        events,
        [
            event("winc/activate", "note"),
            event("winc/activate", "card"),
            event("winc/click", "run"),
            event("winc/click", "run")
        ]
    );
}

/// 兄弟节点更新不影响复制，目标缩短后旧菜单不能复制替换内容。
#[test]
fn page_selection_keeps_source_and_rejects_a_stale_copy() {
    use crate::keymap::Action;

    let (mut app, dir) = page_app("plugin-page-copy");
    let doc = app.editor.active().unwrap().id;
    let source = "中文abc\t例\r\n值👩‍💻\n";
    render_nodes(
        &mut app,
        vec![
            node(
                "text",
                &[
                    ("id", text("out")),
                    ("text", text(source)),
                    ("mono", Json::Bool(true)),
                ],
            ),
            node("text", &[("id", text("other")), ("text", text("old"))]),
        ],
    );
    paint(&mut app);
    let (x, y, _) = app.preview.pages.current(doc).unwrap().placement;
    let at = (x + 1.0, y + 4.0);
    click(&mut app, at);
    app.pointer.last_click.as_mut().unwrap().at = std::time::Instant::now();
    click(&mut app, at);
    app.run_action(Action::Copy);
    assert_eq!(app.clipboard.copied.as_deref(), Some("中文"));
    app.run_action(Action::SelectAll);
    update_node(&mut app, "other", node("text", &[("text", text("new"))]));
    app.run_action(Action::Copy);
    assert_eq!(app.clipboard.copied.as_deref(), Some(source));
    right_click(&mut app, at);
    assert!(menu_commands(&app).contains(&(MenuCommand::Copy, true)));
    update_node(&mut app, "out", node("text", &[("text", text("甲"))]));
    app.clipboard.copied = None;
    app.run_menu_command(MenuCommand::Copy);
    app.run_action(Action::Copy);
    assert!(app.clipboard.copied.is_none());
    assert!(app.plugin_page(doc).unwrap().view.selection.is_none());
    delete_for_test(&dir).unwrap();
}

/// 跨块拖选按原文字节复制，表格中重复的单元格不能共用选区位置。
#[test]
fn page_selection_uses_the_selected_blocks_and_cells() {
    use crate::keymap::Action;
    use crate::layout::RowKind;
    use winc_typeset::Item;

    let (mut app, dir) = page_app("plugin-page-copy-blocks");
    let doc = app.editor.active().unwrap().id;
    let source = "左 **粗体**\n\n第二行";
    app.code_message(
        "acme.a",
        r#"{"method":"winc/render","params":{"page":"main","nodes":[
        {"type":"markdown","source":"左 **粗体**\n\n第二行"},
        {"type":"table","body":[["一","重复"],["二\t乙","重复"]]}]}}"#,
    );
    paint(&mut app);
    let layout = app.preview.pages.current(doc).unwrap();
    let (left, top, _) = layout.placement;
    let mut runs = Vec::new();
    for block in &layout.blocks {
        for row in &block.laid.rows {
            let RowKind::Typeset(t) = &row.kind else {
                continue;
            };
            for item in &t.laid.items {
                if let Item::Text {
                    x,
                    baseline,
                    span: Some(s),
                    ..
                } = item
                {
                    let x = left + row.x + x;
                    let y = top + block.y + row.y + baseline - 2.0;
                    runs.push(((x + 0.1, y), (x + s.advances.iter().sum::<f32>() - 0.1, y)));
                }
            }
        }
    }
    let mut drag = |(x, y), (a, b)| {
        app.on_mouse_move(x, y);
        app.on_mouse_down(MouseButton::Left);
        app.on_mouse_move(a, b);
        app.on_mouse_up(MouseButton::Left);
        app.run_action(Action::Copy);
        app.clipboard.copied.take()
    };
    let table = runs.len() - 4;
    assert_eq!(drag(runs[0].0, runs[table - 1].1).as_deref(), Some(source));
    assert_eq!(
        drag(runs[table + 3].1, runs[table + 2].0).as_deref(),
        Some("二\t乙\t重复")
    );
    delete_for_test(&dir).unwrap();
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
