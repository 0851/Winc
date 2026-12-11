//! 插件页面标签的绘制：各类节点排成一列，只绘制可见的行。
//!
//! 进程退出后的说明页和重新启动按钮由编辑区的占位页绘制。

use std::sync::Arc;

use winc_editor::DocumentId;

use super::*;
use crate::app::Focus;
use crate::app::plugins::page_input::PageHit;
use crate::app::plugins::pages::{LinkTarget, PageNode, PageState};
use crate::layout::{
    BUTTON_H, CodeRun, LIST_GAP, LIST_MARKER_GAP, ListItem, PROGRESS_H, PageLayout, RowKind,
    code_line, code_size, heading_line, heading_size, page_column, text_line,
};

/// 绘制第 `index` 个标签中的插件页面：进程启动中时提示正在启动，有内容时绘制内容。
///
/// 进程已退出的页面不在这里绘制，调用方改用占位页。
pub(super) fn draw(app: &mut App, frame: &mut Frame<'_>, index: usize) {
    let area = app.layout.editor;
    if area.w <= 0.0 || area.h <= 0.0 {
        return;
    }
    let doc = app.editor.documents[index].id;
    frame.surface(area, app.palette.editor_bg);
    let waiting = match app.plugin_page(doc).map(|page| (&page.state, &page.plugin)) {
        Some((PageState::Starting, plugin)) => Some(app.plugin_display_name(plugin)),
        Some((PageState::Ready(_), _)) => None,
        _ => return,
    };
    match waiting {
        Some(name) => draw_starting(app, frame, &name, area),
        None => draw_ready(app, frame, doc, area),
    }
}

/// 在 `area` 正中绘制一行淡色的提示：插件 `name` 正在启动。
fn draw_starting(app: &App, frame: &mut Frame<'_>, name: &str, area: Rect) {
    let message = t!("editor-page-starting", name = name);
    let message = ellipsize(frame, &message, app.fonts.ui, (area.w - 48.0).max(0.0));
    let w = frame.measure(Font::ui(app.fonts.ui), &message);
    let row = Rect::new(
        area.x,
        (area.y + (area.h - 20.0) / 2.0).round(),
        area.w,
        20.0,
    );
    let x = (area.x + (area.w - w) / 2.0).round();
    ui_text(frame, app, x, row, &message, app.palette.text_muted, area);
}

/// 在 `area` 中绘制插件发来的内容，内容比 `area` 高时按页面的滚动位置绘制。
fn draw_ready(app: &mut App, frame: &mut Frame<'_>, doc: DocumentId, area: Rect) {
    let size = app.fonts.ui;
    let font = [size, app.metrics.ui.cap_height];
    let (left, width, pad) = page_column(area);
    let cached = app.preview.pages.take(doc);
    let mut layout = {
        let Some(PageState::Ready(nodes)) = app.plugin_page(doc).map(|page| &page.state) else {
            return;
        };
        match cached {
            Some(layout) if layout.fits(nodes, width, font) => layout,
            _ => PageLayout::new(doc, nodes, (width, size), font, |font, text| {
                frame.measure(font, text)
            }),
        }
    };

    layout.max_scroll = (layout.height + 2.0 * pad - area.h).max(0.0);
    // 焦点只在键盘作用于编辑区时显示，内容中已没有焦点所在的节点时去掉焦点。
    let focus = app.plugin_page(doc).and_then(|page| page.focus.clone());
    let focus = focus.filter(|focus| {
        let kept = (layout.rows.iter()).any(|row| row.focus_key() == Some(focus.as_str()));
        if !kept && let Some(page) = app.plugin_page_mut(doc) {
            page.focus = None;
        }
        kept && app.focus == Focus::Editor
    });
    let scroll = match app.plugin_page_mut(doc) {
        Some(page) => {
            page.scroll = page.scroll.clamp(0.0, layout.max_scroll);
            page.scroll
        }
        None => 0.0,
    };
    // 滚动位置取整到物理像素，触控板的小数位移不使文字逐帧模糊。
    let scroll = (scroll * frame.scale()).round() / frame.scale();
    let top = area.y + pad - scroll;
    let first = layout
        .rows
        .partition_point(|row| top + row.y + row.h <= area.y);
    let color = app.palette.text;
    for row in &layout.rows[first..] {
        let y = top + row.y;
        if y >= area.bottom() {
            break;
        }
        match &row.kind {
            RowKind::Heading(lines) => {
                let font = Font::ui(heading_size(size)).bold();
                let line = heading_line(size);
                draw_lines(app, frame, (lines, font, line), (left, y), color, area);
            }
            RowKind::Text(lines) => {
                let line = text_line(size);
                draw_lines(
                    app,
                    frame,
                    (lines, Font::ui(size), line),
                    (left, y),
                    color,
                    area,
                );
            }
            RowKind::Muted(lines) => {
                let line = text_line(size);
                let muted = app.palette.text_muted;
                draw_lines(
                    app,
                    frame,
                    (lines, Font::ui(size), line),
                    (left, y),
                    muted,
                    area,
                );
            }
            RowKind::Code(runs) => {
                let rect = Rect::new(left, y, row.w, row.h);
                draw_code(app, frame, runs, rect, area);
            }
            RowKind::Link { lines, key } => {
                let PageNode::Link { target, .. } = &layout.nodes[row.node] else {
                    continue;
                };
                let line = text_line(size);
                let accent = app.palette.accent;
                draw_lines(
                    app,
                    frame,
                    (lines, Font::ui(size), line),
                    (left, y),
                    accent,
                    area,
                );
                let rect = Rect::new(left, y, row.w, row.h);
                if focus.as_deref() == Some(&**key) {
                    let ring = rect.inset(-2.0, -2.0);
                    super::dialog::focus_outline(frame, ring, RADIUS_ROW + 2.0, accent, area);
                }
                let (id, url) = match target {
                    LinkTarget::Click(id) => (Arc::from(id.as_str()), None),
                    LinkTarget::Url(url) => (Arc::from(""), Some(Arc::from(url.as_str()))),
                };
                let hit = PageHit {
                    doc,
                    id,
                    url,
                    link: true,
                };
                app.hits.plugin_page.push((rect.intersect(area), hit));
            }
            RowKind::List { items, indent } => {
                draw_list(app, frame, (items, *indent), (left, y), area);
            }
            RowKind::Progress { permille, caption } => {
                let line = text_line(size);
                draw_lines(
                    app,
                    frame,
                    (caption, Font::ui(size), line),
                    (left, y),
                    color,
                    area,
                );
                let track = Rect::new(left, y + row.h - PROGRESS_H, row.w, PROGRESS_H);
                let p = &app.palette;
                frame.rect_clipped(track, PROGRESS_H / 2.0, p.switch_off, area);
                let filled = (track.w * f32::from(*permille) / 1000.0).round();
                if filled > 0.0 {
                    let bar = Rect::new(track.x, track.y, filled, track.h);
                    frame.rect_clipped(bar, PROGRESS_H / 2.0, p.accent, area);
                }
            }
            RowKind::Button(id) => {
                let PageNode::Button { text, primary, .. } = &layout.nodes[row.node] else {
                    continue;
                };
                let rect = Rect::new(left + row.x, y, row.w, BUTTON_H);
                let at = app.hits.plugin_page.len();
                let hovered = app.pointer.hover == Hover::PluginPage(at);
                let role = if *primary {
                    ButtonRole::Primary
                } else {
                    ButtonRole::Normal
                };
                let label = ellipsize(
                    frame,
                    text,
                    size,
                    (rect.w - 2.0 * DIALOG_BUTTON_PAD).max(0.0),
                );
                draw_action_button(app, frame, rect, &label, role, true, hovered);
                if focus.as_deref() == Some(&**id) {
                    let ring = rect.inset(-2.0, -2.0);
                    let accent = app.palette.accent;
                    super::dialog::focus_outline(frame, ring, RADIUS_ROW + 2.0, accent, area);
                }
                let hit = PageHit {
                    doc,
                    id: Arc::clone(id),
                    url: None,
                    link: false,
                };
                app.hits.plugin_page.push((rect.intersect(area), hit));
            }
            RowKind::Separator => {
                let line = Rect::new(left, y.round(), row.w, 1.0);
                frame.rect(line, app.palette.separator);
            }
        }
    }
    app.preview.pages.put(layout);
}

/// 在 `rect` 内绘制代码块：圆角底色和各行着色的等宽文字，裁剪到 `area`。
fn draw_code(app: &App, frame: &mut Frame<'_>, runs: &[Vec<CodeRun>], rect: Rect, area: Rect) {
    let p = &app.palette;
    // 底色与 Markdown 预览中的代码块相同。
    let fill = p.text.alpha(if p.dark { 0.05 } else { 0.04 });
    frame.rect_clipped(rect, 6.0, fill, area);
    let size = app.fonts.ui;
    let (font, line) = (Font::mono(code_size(size)), code_line(size));
    let m = frame.metrics(font);
    let (x, top) = (rect.x + size, rect.y + size);
    let skipped = ((area.y - top) / line).floor().max(0.0) as usize;
    for (i, runs) in runs.iter().enumerate().skip(skipped) {
        let row = Rect::new(x, top + i as f32 * line, rect.w, line);
        if row.y >= area.bottom() {
            break;
        }
        let baseline = super::baseline_in(row, m.ascent, m.descent);
        for run in runs {
            let at = (x + run.x, baseline);
            frame.text(font, at, &run.text, p.token(run.kind), area);
        }
    }
}

/// 从 (`left`, `y`) 起绘制列表 `items`，记号一列宽 `indent`，只绘制与 `area` 相交的项。
fn draw_list(
    app: &App,
    frame: &mut Frame<'_>,
    (items, indent): (&[ListItem], f32),
    (left, y): (f32, f32),
    area: Rect,
) {
    let (size, p) = (app.fonts.ui, &app.palette);
    let (font, line) = (Font::ui(size), text_line(size));
    let mut top = y;
    for item in items {
        let h = item.lines.len() as f32 * line;
        if top >= area.bottom() {
            break;
        }
        if top + h > area.y {
            let marker = std::slice::from_ref(&item.marker);
            let at = left + indent - LIST_MARKER_GAP - frame.measure(font, &item.marker);
            draw_lines(
                app,
                frame,
                (marker, font, line),
                (at, top),
                p.text_muted,
                area,
            );
            let body = (&item.lines[..], font, line);
            draw_lines(app, frame, body, (left + indent, top), p.text, area);
        }
        top += h + LIST_GAP;
    }
}

/// 从 (`left`, `y`) 起逐行绘制 `lines`，每行高 `line` 逻辑像素，只绘制与 `area` 相交的行。
fn draw_lines(
    app: &App,
    frame: &mut Frame<'_>,
    (lines, font, line): (&[String], Font, f32),
    (left, y): (f32, f32),
    color: Color,
    area: Rect,
) {
    let skipped = ((area.y - y) / line).floor().max(0.0) as usize;
    for (i, text) in lines.iter().enumerate().skip(skipped) {
        let row = Rect::new(left, y + i as f32 * line, area.w, line);
        if row.y >= area.bottom() {
            break;
        }
        if !text.is_empty() {
            let baseline = ui_baseline(app, row, font.size);
            frame.text(font, (left, baseline), text, color, area);
        }
    }
}
