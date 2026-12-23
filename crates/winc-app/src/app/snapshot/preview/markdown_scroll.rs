//! 分栏 Markdown 的真实输入与滚动动画：分别检查画出来的位置和保留的目标。

use std::fmt::Write;
use std::time::{Duration, Instant};

use winit::event::TouchPhase;
use winit::keyboard::NamedKey;

use super::*;
use crate::app::animation::SCROLL_GLIDE;
use crate::app::preview::markdown::laid;

fn document(prefix: &str) -> String {
    let mut text = prefix.to_owned();
    for i in 0..100 {
        writeln!(text, "## Section {i:02}\n\nA short paragraph {i:02}.\n").unwrap();
    }
    text
}

fn split(text: &str) -> (App, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("scroll.md");
    std::fs::write(&path, text).unwrap();
    (open_split(&path), dir)
}

fn open_split(path: &Path) -> App {
    let mut app = app_with(path, false);
    app.set_preview_mode(PreviewMode::Split);
    app.wait_for_markdown();
    app.paint_now();
    app.scroll.test_now = Some(Instant::now());
    app
}

/// 在 `dir` 中写入高 360 像素的图片 `tall.svg`。
fn write_tall_image(dir: &Path) {
    std::fs::write(
        dir.join("tall.svg"),
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="360"><rect width="120" height="360" fill="red"/></svg>"#,
    )
    .unwrap();
}

fn paint_at(app: &mut App, elapsed: Duration) {
    let clock = Clock::frozen(elapsed, SCROLL_GLIDE);
    if let Some(glide) = &mut app.scroll.glide {
        glide.clock = clock;
    }
    for glide in &mut app.scroll.pane_glides {
        glide.clock = clock;
    }
    app.paint_now();
}

fn source_goal(app: &App) -> f64 {
    app.editor.active().unwrap().scroll_line
}

fn painted(app: &App) -> (f64, f32) {
    let bars = &app.scroll.bars;
    let source = bars.painted_scroll(ScrollArea::Editor) / app.fonts.line_height;
    (f64::from(source), bars.painted_scroll(ScrollArea::Markdown))
}

fn source_at_preview(app: &App, y: f32) -> f64 {
    let doc = app.editor.active().unwrap();
    let layout = app.preview.markdown.layout.as_ref().unwrap();
    f64::from(layout.line_of_y(y, doc.text().line_count()))
}

fn assert_paired_frame(app: &App) {
    let (source, preview) = painted(app);
    let mapped = source_at_preview(app, preview);
    assert!(
        (source - mapped).abs() < 0.15,
        "source {source}, expected {mapped} at preview {preview}"
    );
}

/// 预览按整像素绘制，目标 `y` 可以带小数：两者相差不超过半个像素。
fn assert_preview_at(app: &App, y: f32) {
    let shown = painted(app).1;
    assert!((shown - y).abs() <= 0.5, "preview {shown}, expected {y}");
}

fn wheel(app: &mut App, preview: bool, delta: MouseScrollDelta) {
    let area = if preview {
        app.preview.markdown.area
    } else {
        app.layout.text
    };
    app.on_mouse_move(area.x + area.w * 0.6, area.y + area.h * 0.45);
    app.on_wheel_event(delta, TouchPhase::Moved);
}

fn touch(dy: f64) -> MouseScrollDelta {
    MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, dy * f64::from(SCALE)))
}

fn click_link(app: &mut App, url: &str) {
    let rect = app
        .hits
        .markdown_links
        .iter()
        .find(|(_, link, ..)| link == url)
        .unwrap()
        .0;
    click(app, (rect.x + rect.w / 2.0, rect.y + rect.h / 2.0));
}

#[test]
fn source_jump_keeps_its_goal_and_preview_follows_the_painted_row() {
    let (mut app, _dir) = split(&document(""));
    let line = 100;
    let goal = app.editor.active().unwrap().row_of(line) as f64;
    app.scroll_to_line(line, 0.0, false);
    assert_eq!(source_goal(&app), goal);

    let mut previous = (0.0, 0.0);
    for elapsed in [SCROLL_GLIDE / 4, SCROLL_GLIDE / 2, SCROLL_GLIDE] {
        paint_at(&mut app, elapsed);
        let shown = painted(&app);
        assert!(shown.0 > previous.0 && shown.1 > previous.1);
        assert_eq!(source_goal(&app), goal);
        assert_paired_frame(&app);
        previous = shown;
    }
    assert!((previous.0 - goal).abs() < 0.05);
    assert_preview_at(&app, app.preview.markdown.scroll());
}

#[test]
fn both_wheel_entries_take_over_from_the_shown_frame() {
    let (mut app, _dir) = split(&document("[Jump](#section-40)\n\n"));
    click_link(&mut app, "#section-40");
    let goal = app.preview.markdown.scroll();
    paint_at(&mut app, SCROLL_GLIDE / 4);
    let (row, shown) = painted(&app);
    assert!(0.0 < shown && shown < goal);
    assert_eq!(app.preview.markdown.scroll(), goal);
    assert_paired_frame(&app);

    // 左侧触控板接管右侧的正在进行的跳转，基准是这一帧而不是动画终点。
    wheel(&mut app, false, touch(84.0));
    app.paint_now();
    assert!((painted(&app).0 - (row - 84.0 / f64::from(app.fonts.line_height))).abs() < 0.12);
    assert!(painted(&app).1 < shown);
    assert_paired_frame(&app);

    app.scroll_to_line(140, 0.0, false);
    paint_at(&mut app, SCROLL_GLIDE / 4);
    let shown = painted(&app).1;
    let step = app.wheel_step().1;
    // 右侧整格滚轮接管左侧跳转。第一帧不应用位移，下一帧从屏幕上的位置继续。
    wheel(&mut app, true, MouseScrollDelta::LineDelta(0.0, 1.0));
    app.paint_now();
    assert!((painted(&app).1 - shown).abs() <= 1.0);
    let start = app.scroll.test_now.unwrap();
    app.scroll.test_now = Some(start + SCROLL_GLIDE);
    app.paint_now();
    assert!((painted(&app).1 - (shown - step)).abs() <= 1.0);
    assert_paired_frame(&app);
}

#[test]
fn rapid_wheel_input_extends_on_one_side_but_discards_the_other_sides_tail() {
    let (mut app, _dir) = split(&document(""));
    let t0 = app.scroll.test_now.unwrap();
    let step = app.wheel_step().1;
    let down = MouseScrollDelta::LineDelta(0.0, -1.0);
    wheel(&mut app, true, down);
    app.scroll.test_now = Some(t0 + SCROLL_GLIDE / 4);
    app.paint_now();
    let started = painted(&app).1;
    wheel(&mut app, true, down);
    app.scroll.test_now = Some(t0 + SCROLL_GLIDE / 2);
    app.paint_now();
    let extended = painted(&app);
    assert!(extended.1 > started && extended.1 < 2.0 * step);
    assert_paired_frame(&app);

    // 切到源代码并反向滚动时，不先把右侧剩余的距离一次性补完。
    wheel(&mut app, false, MouseScrollDelta::LineDelta(0.0, 1.0));
    app.paint_now();
    assert!((painted(&app).1 - extended.1).abs() < 1.0);
    app.scroll.test_now = Some(t0 + SCROLL_GLIDE * 2);
    app.paint_now();
    let back = painted(&app);
    assert!(back.1 < extended.1);
    assert!(
        (back.0 - (extended.0 - f64::from(step / app.fonts.line_height)).max(0.0)).abs() < 0.12
    );
    assert_paired_frame(&app);
}

#[test]
fn preview_jump_keeps_its_target_through_reflow() {
    let (mut app, _dir) = split(&document("[Jump](#section-40)\n\n"));
    click_link(&mut app, "#section-40");
    let target_before = app.preview.markdown.scroll();
    paint_at(&mut app, SCROLL_GLIDE / 4);
    let shown_before = painted(&app).1;
    app.settings_adjust(Setting::MarkdownSize, true);
    paint_at(&mut app, SCROLL_GLIDE / 4);
    let target = laid::anchor_box(&app, "section-40").unwrap().0;
    let after_reflow = painted(&app).1;
    assert!(target > target_before && after_reflow > shown_before && after_reflow < target);
    assert!((app.preview.markdown.scroll() - target).abs() < 1.0);
    assert_paired_frame(&app);
    paint_at(&mut app, SCROLL_GLIDE / 2);
    assert!(painted(&app).1 > after_reflow && painted(&app).1 < target);
    assert_paired_frame(&app);
    paint_at(&mut app, SCROLL_GLIDE);
    assert!((painted(&app).1 - target).abs() < 1.0);
    assert_paired_frame(&app);
}

#[test]
fn clicking_reordered_footnote_holds_preview_until_source_really_moves() {
    let text = document("A reference[^f].\n\n[^f]: This note is declared at the beginning.\n\n");
    let (mut app, _dir) = split(&text);
    wheel(&mut app, true, touch(-100_000.0));
    app.paint_now();
    let bottom = app.preview.markdown.max_scroll();
    assert_preview_at(&app, bottom);
    let md = &app.preview.markdown;
    let layout = md.layout.as_ref().unwrap();
    let offset = text.find("note is declared").unwrap();
    let (x, y, h) = layout.caret_point(offset).unwrap();
    let point = (layout.left + x, md.area.y + y + h / 2.0 - bottom);
    assert!(md.area.contains(point.0, point.1));
    click(&mut app, point);
    let doc = app.editor.active().unwrap();
    assert_eq!(doc.text().line_of(doc.selection.head), 2);
    assert_eq!(source_goal(&app), 0.0);
    paint_at(&mut app, SCROLL_GLIDE / 2);
    assert_preview_at(&app, bottom);
    paint_at(&mut app, SCROLL_GLIDE);
    assert_eq!(painted(&app).0, 0.0);
    assert_preview_at(&app, bottom);
    // 已经在文末，右侧没有真的移动时源码不能跳回文末。
    wheel(&mut app, true, touch(-84.0));
    app.paint_now();
    assert_eq!(painted(&app).0, 0.0);
    assert_preview_at(&app, bottom);

    // 预览缩放重排，但不能把读到的脚注拉回源码开头。
    app.settings_adjust(Setting::MarkdownSize, true);
    app.paint_now();
    let zoomed_bottom = app.preview.markdown.max_scroll();
    assert_eq!(painted(&app).0, 0.0);
    assert_preview_at(&app, zoomed_bottom);
    assert!(zoomed_bottom > bottom);
    app.toggle_heading_fold("section-04");
    app.paint_now();
    assert!(app.preview.markdown.max_scroll() < zoomed_bottom);
    assert_eq!(painted(&app).0, 0.0);
    assert_preview_at(&app, app.preview.markdown.max_scroll());
    wheel(&mut app, false, touch(-84.0));
    app.paint_now();
    assert!(painted(&app).1 < 300.0);
    assert_paired_frame(&app);
}

#[test]
fn loading_a_real_image_mid_jump_keeps_the_same_heading() {
    let dir = tempfile::tempdir().unwrap();
    write_tall_image(dir.path());
    let path = dir.path().join("scroll.md");
    std::fs::write(
        &path,
        document("[Jump](#section-40)\n\n![Tall](tall.svg)\n\n"),
    )
    .unwrap();
    let mut app = open_split(&path);
    let unloaded = laid::anchor_box(&app, "section-40").unwrap().0;
    click_link(&mut app, "#section-40");
    assert_eq!(app.preview.markdown.scroll(), unloaded);

    // 首帧才请求图片；跳转开始后收下解码结果，下一帧重排。
    app.wait_for_markdown();
    paint_at(&mut app, SCROLL_GLIDE / 4);
    let target = laid::anchor_box(&app, "section-40").unwrap().0;
    let shown = painted(&app).1;
    assert!(target - unloaded > 200.0);
    assert!(0.0 < shown && shown < target);
    assert_eq!(app.preview.markdown.scroll(), target);
    assert_paired_frame(&app);
    paint_at(&mut app, SCROLL_GLIDE / 2);
    assert!(shown < painted(&app).1 && painted(&app).1 < target);
    paint_at(&mut app, SCROLL_GLIDE);
    assert_preview_at(&app, target);
    assert_paired_frame(&app);
}

#[test]
fn preview_only_scroll_is_independent_and_switching_back_drops_the_old_glide() {
    let (mut app, _dir) = split(&document("[Jump](#section-40)\n\n"));
    click_link(&mut app, "#section-40");
    paint_at(&mut app, SCROLL_GLIDE / 4);
    assert!(painted(&app).1 < app.preview.markdown.scroll());

    app.set_preview_mode(PreviewMode::Preview);
    app.paint_now();
    let source = source_goal(&app);
    let preview = app.preview.markdown.scroll();
    wheel(&mut app, true, touch(-110.0));
    paint_at(&mut app, SCROLL_GLIDE);
    assert_eq!(source_goal(&app), source);
    assert!((app.preview.markdown.scroll() - preview - 110.0).abs() < 1.0);
    let reading = app.markdown_top_line().unwrap();

    app.set_preview_mode(PreviewMode::Split);
    app.paint_now();
    let returned = painted(&app);
    assert!((returned.0 - f64::from(reading)).abs() < 1.0);
    assert_paired_frame(&app);
    paint_at(&mut app, SCROLL_GLIDE);
    assert_eq!(painted(&app), returned);
}

#[test]
fn typing_after_scrolling_the_preview_keeps_the_source_still() {
    let long = " with a description long enough to wrap over several lines in the narrow preview \
                pane because it keeps going on and on for quite a while";
    // 整个列表是一个块：改动其中一项会改变块内各行与预览位置的对应。
    let mut text = String::from("# Notes\n\nIntro.\n\n");
    for i in 0..160 {
        let tail = if i % 4 == 0 { long } else { "" };
        writeln!(text, "- Item {i:03}{tail}").unwrap();
    }
    let (mut app, _dir) = split(&text);
    wheel(&mut app, true, touch(-1500.0));
    app.paint_now();
    let doc = app.editor.active().unwrap();
    let (goal, lines) = (doc.scroll_line, doc.text().line_count());
    assert!(goal > 0.0);
    let line = doc.line_of_row(goal as usize) + 8;
    let row = doc.row_of(line) as f64 - goal;
    let area = app.layout.text;
    let y = area.y + (row as f32 + 0.5) * app.fonts.line_height;
    click(&mut app, (area.x + area.w * 0.9, y));
    app.paint_now();
    assert_eq!(source_goal(&app), goal);

    for typed in 1..=6 {
        app.press_editor_key(NamedKey::Enter);
        app.run(Command::Insert(format!("Typed{long}")));
        app.wait_for_markdown();
        app.paint_now();
        let doc = app.editor.active().unwrap();
        assert_eq!(doc.text().line_count(), lines + typed);
        assert_eq!(source_goal(&app), goal);
    }

    // 再滚动预览时按编辑后的文本重新接管，源码随之移动。
    let before = painted(&app);
    wheel(&mut app, true, touch(-84.0));
    app.paint_now();
    let after = painted(&app);
    assert!((after.1 - before.1 - 84.0).abs() <= 1.0);
    assert!(after.0 > before.0);
}

#[test]
fn toggling_a_task_in_the_preview_moves_neither_side() {
    let dir = tempfile::tempdir().unwrap();
    write_tall_image(dir.path());
    let mut text = String::from("![Tall](tall.svg)\n\n");
    for i in 0..160 {
        writeln!(text, "- [ ] Item {i:03}").unwrap();
    }
    let path = dir.path().join("scroll.md");
    std::fs::write(&path, &text).unwrap();
    let mut app = open_split(&path);
    let unloaded = app.preview.markdown.max_scroll();
    app.wait_for_markdown();
    app.paint_now();
    assert!(app.preview.markdown.max_scroll() - unloaded > 200.0);

    // 视口顶端停在高图中间：源码的一个像素对应预览的十几个像素，取整的误差会放大成跳动。
    let (at, _) = text.match_indices("[ ]").nth(3).unwrap();
    let task = format!("{}{at}", laid::TASK);
    for _ in 0..4 {
        wheel(&mut app, true, touch(-41.0));
        app.paint_now();
        let (source, preview) = (source_goal(&app), app.preview.markdown.scroll());
        let revision = app.editor.active().unwrap().revision;
        click_link(&mut app, &task);
        assert!(app.editor.active().unwrap().revision > revision);
        app.wait_for_markdown();
        app.paint_now();
        assert_eq!(source_goal(&app), source);
        assert_preview_at(&app, preview);
    }
}

#[test]
fn folding_a_heading_starts_from_the_painted_position() {
    let (mut app, _dir) = split(&document(""));
    wheel(&mut app, true, touch(-100.4));
    app.paint_now();
    app.preview.markdown.frozen = Some(Duration::ZERO);
    app.toggle_heading_fold("section-04");
    app.paint_now();
    // 下方的块滑向新位置；上方的块没有移动，不能带着滚动位置的小数部分一起滑。
    let motion = app.preview.markdown.motion.as_ref().unwrap();
    assert!(motion.moving());
    assert_eq!(motion.offset(0), 0.0);
}

#[test]
fn split_preview_paints_whole_pixels_without_losing_slow_scrolling() {
    let (mut app, _dir) = split(&document(""));
    // 触控板慢速滚动时每次不足一个像素：画面落在整像素上，小数留在目标里继续累积。
    for i in 1..=10u8 {
        wheel(&mut app, true, touch(-0.4));
        app.paint_now();
        let shown = painted(&app).1;
        assert_eq!(shown, shown.round());
        assert_preview_at(&app, 0.4 * f32::from(i));
    }
    // 由源码换算出的预览位置同样取整。
    for _ in 0..4 {
        wheel(&mut app, false, touch(-37.3));
        app.paint_now();
        let shown = painted(&app).1;
        assert_eq!(shown, shown.round());
        assert_preview_at(&app, app.preview.markdown.scroll());
    }
}
