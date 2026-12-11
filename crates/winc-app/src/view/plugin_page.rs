//! 插件页面标签的绘制：标题、段落、按钮和分隔线排成一列，只绘制可见的行。
//!
//! 进程退出后的说明页和重新启动按钮由编辑区的占位页绘制。

use std::sync::Arc;

use winc_editor::DocumentId;

use super::*;
use crate::app::Focus;
use crate::app::plugins::page_input::PageHit;
use crate::app::plugins::pages::{PageNode, PageState};
use crate::layout::{
    BUTTON_H, PageLayout, RowKind, heading_line, heading_size, page_column, text_line,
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
    // 焦点只在键盘作用于编辑区时显示，内容中已没有焦点所在的按钮时去掉焦点。
    let focus = app.plugin_page(doc).and_then(|page| page.focus.clone());
    let focus = focus.filter(|focus| {
        let kept = (layout.rows.iter())
            .any(|row| matches!(&row.kind, RowKind::Button(id) if &**id == focus));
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
            RowKind::Button(id) => {
                let PageNode::Button { text, primary, .. } = &layout.nodes[row.node] else {
                    continue;
                };
                let rect = Rect::new(left, y, row.w, BUTTON_H);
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
