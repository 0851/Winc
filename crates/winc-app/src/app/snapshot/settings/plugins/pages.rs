//! 插件页面标签：内容绘制出的按钮、点击落到的按钮，以及内容超出编辑区时的滚动。

use winc_editor::Reading;

use super::*;
use crate::app::plugins::pages::{PageNode, PageState};
use crate::app::scroll::ScrollTarget;

/// 像素是否接近颜色 `c`（每个通道相差不超过 2，容许舍入）。
fn near(px: u32, c: cpui_render::Color) -> bool {
    let ch = |shift: u32, v: f32| ((px >> shift) & 0xff).abs_diff((v * 255.0).round() as u32);
    ch(16, c.r) <= 2 && ch(8, c.g) <= 2 && ch(0, c.b) <= 2
}

fn button(id: &str, text: &str, primary: bool) -> PageNode {
    PageNode::Button {
        id: id.into(),
        text: text.into(),
        primary,
    }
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
        PageNode::Heading("Hello".into()),
        PageNode::Text("A paragraph that is long enough to need more than one line. ".repeat(8)),
        button("go", "Go", true),
        PageNode::Separator,
        button("later", "Later", false),
    ];
    app.plugin_page_mut(doc).unwrap().state = PageState::Ready(nodes.clone());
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
    nodes.extend((0..60).map(|i| PageNode::Text(format!("line {i}"))));
    app.plugin_page_mut(doc).unwrap().state = PageState::Ready(nodes);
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
