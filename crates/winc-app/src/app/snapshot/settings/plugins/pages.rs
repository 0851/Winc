//! 插件页面标签：内容绘制出的按钮、点击落到的按钮，以及内容超出编辑区时的滚动。

use winc_editor::Reading;

use super::*;
use crate::app::plugins::page_input::HitKind;
use crate::app::plugins::pages::{LinkTarget, NodeKind, PageNode, PageState};
use crate::app::scroll::ScrollTarget;

/// 像素是否接近颜色 `c`（每个通道相差不超过 2，容许舍入）。
fn near(px: u32, c: cpui_render::Color) -> bool {
    let ch = |shift: u32, v: f32| ((px >> shift) & 0xff).abs_diff((v * 255.0).round() as u32);
    ch(16, c.r) <= 2 && ch(8, c.g) <= 2 && ch(0, c.b) <= 2
}

fn button(id: &str, text: &str, primary: bool) -> PageNode {
    PageNode::new(
        Some(id.into()),
        NodeKind::Button {
            text: text.into(),
            icon: None,
            compact: false,
            primary,
            disabled: false,
            tooltip: None,
        },
    )
}

/// 页面在进程启动期间不绘制按钮。收到内容后每个按钮在编辑区内留下带自己标识的命中范围，
/// 强调按钮用强调色填充，指针移上去的按钮是悬停目标。内容超出编辑区时滚动被限制在内容的
/// 范围内，滚轮作用于页面，关闭标签后页面的记录随之去掉。
#[test]
fn a_plugin_page_draws_buttons_and_scrolls_within_its_content() {
    let dir = sample_folder("settings-plugin-page");
    let mut app = app_with(&dir, false);
    app.config.plugins_enabled = Some(true);
    app.receive_plugins(Some(Arc::new(PluginCatalog::load(
        dir.join("plugins"),
        &[],
        || true,
    ))));
    let (doc, opened) = app.open_plugin_page("acme.page", "main", "Hello").unwrap();
    assert!(opened);
    assert_eq!(app.editor.active().unwrap().reading, Some(Reading::Page));
    paint(&mut app);
    assert!(app.hits.plugin_page.is_empty());

    let mut nodes = vec![
        NodeKind::Heading("Hello".into()).into(),
        NodeKind::Text("A paragraph that is long enough to need more than one line. ".repeat(8))
            .into(),
        button("go", "Go", true),
        NodeKind::Separator.into(),
        button("later", "Later", false),
    ];
    app.plugin_page_mut(doc).unwrap().state = PageState::ready(nodes.clone());
    paint(&mut app);
    let area = app.layout.editor;
    let hits: Vec<_> = app.hits.plugin_page.clone();
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].1.doc, doc);
    assert_eq!(&*hits[0].1.id, "go");
    assert_eq!(&*hits[1].1.id, "later");
    assert!(hits.iter().all(|(rect, _)| area.contains(rect.x, rect.y)));

    // 强调按钮的左侧留白里没有文字，取到的是按钮的底色。
    let (rect, _) = &hits[0];
    let image = app.frame.renderer.as_ref().unwrap().snapshot().unwrap();
    let (px, py) = ((rect.x + 3.0) * SCALE, (rect.y + rect.h / 2.0) * SCALE);
    let pixel = image.pixels[py as usize * image.width as usize + px as usize];
    assert!(near(pixel, app.palette.accent_fill));
    shoot_if_asked(&mut app, "plugin-page");

    let (x, y) = (hits[1].0.x + 4.0, hits[1].0.y + 4.0);
    app.on_mouse_move(x, y);
    assert_eq!(app.pointer.hover, Hover::PluginPage(1));

    // 内容比编辑区高时可以滚动：滚轮上的位置属于页面，滚动不越过两端。
    nodes.extend((0..60).map(|i| NodeKind::Text(format!("line {i}")).into()));
    app.plugin_page_mut(doc).unwrap().state = PageState::ready(nodes);
    paint(&mut app);
    let max = app.preview.pages.max_scroll(doc);
    assert!(max > 100.0);
    let target = app.scroll_target_at(area.x + 10.0, area.y + 10.0);
    assert_eq!(target, ScrollTarget::Page(doc));
    let at = (area.x + 10.0, area.y + 10.0);
    app.scroll_target_by(target, at, false, (0.0, -100.0));
    assert_eq!(app.plugin_page(doc).unwrap().scroll, 100.0);
    app.scroll_target_by(target, at, false, (0.0, -1.0e6));
    assert_eq!(app.plugin_page(doc).unwrap().scroll, max);
    app.scroll_target_by(target, at, false, (0.0, 1.0e6));
    assert_eq!(app.plugin_page(doc).unwrap().scroll, 0.0);

    app.remove_tabs(&[doc]);
    assert!(app.plugin_page(doc).is_none());
    assert_eq!(app.preview.pages.max_scroll(doc), 0.0);
    delete_for_test(&dir).unwrap();
}

/// 页面标签上 Tab 在按钮之间循环移动焦点并滚动到按钮处，回车点击焦点所在的按钮，`Esc` 去掉
/// 焦点，键入文字不改变页面文档，上下键和翻页键在内容范围内滚动。
#[test]
fn a_plugin_page_moves_focus_between_buttons_from_the_keyboard() {
    use winit::keyboard::{Key, NamedKey};

    let dir = sample_folder("settings-plugin-page-keys");
    let mut app = app_with(&dir, false);
    app.config.plugins_enabled = Some(true);
    app.receive_plugins(Some(Arc::new(PluginCatalog::load(
        dir.join("plugins"),
        &[],
        || true,
    ))));
    let (doc, _) = app.open_plugin_page("acme.page", "main", "Hello").unwrap();
    let mut nodes = vec![button("go", "Go", true)];
    nodes.extend((0..60).map(|i| NodeKind::Text(format!("line {i}")).into()));
    nodes.push(button("later", "Later", false));
    app.plugin_page_mut(doc).unwrap().state = PageState::ready(nodes);
    app.focus = Focus::Editor;
    paint(&mut app);

    let press = |app: &mut App, key: Key, text: Option<&str>| {
        let key = crate::app::input::keyboard::EditorKey {
            key: &key,
            text,
            repeat: false,
        };
        app.on_key_editor(&key, false);
    };
    let named = |key| Key::Named(key);
    let focus = |app: &App| app.plugin_page(doc).unwrap().focus.clone();

    let revision = app.editor.active().unwrap().revision;
    press(&mut app, Key::Character("a".into()), Some("a"));
    press(&mut app, named(NamedKey::Enter), None);
    assert_eq!(app.editor.active().unwrap().revision, revision);
    assert_eq!(focus(&app), None);

    press(&mut app, named(NamedKey::Tab), None);
    assert_eq!(focus(&app).as_deref(), Some("go"));
    assert_eq!(app.click_focused_page_button(doc).as_deref(), Some("go"));
    press(&mut app, named(NamedKey::Tab), None);
    assert_eq!(focus(&app).as_deref(), Some("later"));
    assert!(app.plugin_page(doc).unwrap().scroll > 0.0);
    assert_eq!(app.click_focused_page_button(doc).as_deref(), Some("later"));
    press(&mut app, named(NamedKey::Tab), None);
    assert_eq!(focus(&app).as_deref(), Some("go"));
    assert_eq!(app.plugin_page(doc).unwrap().scroll, 0.0);
    press(&mut app, named(NamedKey::Escape), None);
    assert_eq!(focus(&app), None);

    paint(&mut app);
    let max = app.preview.pages.max_scroll(doc);
    press(&mut app, named(NamedKey::PageDown), None);
    let page = app.plugin_page(doc).unwrap().scroll;
    assert!(page > 0.0 && page < max);
    press(&mut app, named(NamedKey::End), None);
    assert_eq!(app.plugin_page(doc).unwrap().scroll, max);
    press(&mut app, named(NamedKey::ArrowDown), None);
    assert_eq!(app.plugin_page(doc).unwrap().scroll, max);
    press(&mut app, named(NamedKey::Home), None);
    assert_eq!(app.plugin_page(doc).unwrap().scroll, 0.0);
    delete_for_test(&dir).unwrap();
}

/// 相邻的按钮排在同一排。标识链接和按钮一样留下命中范围、进入 Tab 的焦点顺序，回车激活它时
/// 与按钮一样交出标识，网址链接的焦点键与同名的按钮标识不同，悬停在链接上时显示手形光标。
#[test]
fn a_link_with_an_id_takes_focus_and_clicks_like_a_button() {
    use winit::keyboard::{Key, NamedKey};

    let dir = sample_folder("settings-plugin-page-links");
    let mut app = app_with(&dir, false);
    app.config.plugins_enabled = Some(true);
    app.receive_plugins(Some(Arc::new(PluginCatalog::load(
        dir.join("plugins"),
        &[],
        || true,
    ))));
    let (doc, _) = app.open_plugin_page("acme.page", "main", "Hello").unwrap();
    let link = |text: &str, target| -> PageNode {
        let (id, url) = match target {
            LinkTarget::Click(id) => (Some(id), None),
            LinkTarget::Url(url) => (None, Some(url.to_string())),
        };
        PageNode::new(
            id,
            NodeKind::Link {
                text: text.into(),
                url,
            },
        )
    };
    let site = "https://example.com";
    let nodes = vec![
        button("a", "A", false),
        button("b", "B", false),
        link("Open", LinkTarget::Url(site.into())),
        link("Act", LinkTarget::Click(site.into())),
        button("c", "C", false),
        NodeKind::Muted("Secondary text.".into()).into(),
        NodeKind::Code {
            text: "fn main() {\n    println!(\"hi\");\n}".into(),
            language: "rust".into(),
        }
        .into(),
        NodeKind::List {
            items: vec!["First".into(), "Second item ".repeat(20)],
            ordered: true,
        }
        .into(),
        NodeKind::Progress {
            permille: 400,
            text: "Indexing".into(),
            tone: None,
        }
        .into(),
    ];
    app.plugin_page_mut(doc).unwrap().state = PageState::ready(nodes);
    app.focus = Focus::Editor;
    shoot_if_asked(&mut app, "plugin-page-nodes");

    let hits = app.hits.plugin_page.clone();
    assert_eq!(hits.len(), 5);
    assert_eq!(hits[0].0.y, hits[1].0.y);
    assert!(hits[1].0.x > hits[0].0.right());
    assert!(hits[4].0.y > hits[3].0.y);
    assert_eq!(hits[2].1.url.as_deref(), Some(site));
    assert!(hits[3].1.kind == HitKind::Link && hits[3].1.url.is_none() && &*hits[3].1.id == site);

    let tab = |app: &mut App| {
        let key = Key::Named(NamedKey::Tab);
        let key = crate::app::input::keyboard::EditorKey {
            key: &key,
            text: None,
            repeat: false,
        };
        app.on_key_editor(&key, false);
    };
    for _ in 0..4 {
        tab(&mut app);
    }
    let focus = app.plugin_page(doc).unwrap().focus.clone();
    assert_eq!(focus.as_deref(), Some(site));
    assert_eq!(app.click_focused_page_button(doc).as_deref(), Some(site));
    tab(&mut app);
    assert_eq!(app.plugin_page(doc).unwrap().focus.as_deref(), Some("c"));

    let (rect, _) = &hits[3];
    app.on_mouse_move(rect.x + 2.0, rect.y + 2.0);
    assert_eq!(app.pointer.hover, Hover::PluginPage(3));
    assert!(app.page_link_hovered());
    delete_for_test(&dir).unwrap();
}
