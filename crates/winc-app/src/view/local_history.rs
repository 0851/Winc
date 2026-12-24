//! 本地文件与目录修改历史标签页的绘制：顶部工具与过滤栏、左侧时间线列表、右侧变更详情与本地对比列表。

use std::f32::consts::FRAC_PI_2;

use cpui_render::{Font, Frame, Rect, StrokeStyle};
use winc_editor::DocumentId;
use winc_history::{HistoryOp, LocalDiffKind};
use winc_i18n::t;

use super::{
    RADIUS_ROW, ScrollArea, center, draw_button, draw_empty_state, draw_scrollbar, ellipsize,
    label, ui_text, ui_text_small,
};
use crate::app::local_history::{
    LOCAL_HISTORY_ROW_H as ROW_H, LocalHistoryMode, LocalHistoryPanelTarget, LocalHistoryScope,
    LocalHistoryTarget, file_event_summary, format_panel_timestamp, format_timestamp,
    local_diff_label, source_label,
};
use crate::app::{App, Hover, OUTLINE_GAP, OUTLINE_TOP};
use crate::icons;
use winc_theme::{BUTTON_SMALL, TREE_ROW};

/// 顶部工具栏高度（逻辑像素）。
const TOOLBAR_H: f32 = 42.0;
/// 可选标签输入栏高度（逻辑像素）。
const LABEL_BAR_H: f32 = 34.0;
/// 内边距（逻辑像素）。
const PAD: f32 = 12.0;
/// 侧栏面板标题行箭头中心距左边的距离（逻辑像素）。
const PANEL_ARROW: f32 = 10.0;
/// 侧栏面板标题文字距底色左边的距离（逻辑像素）。
const PANEL_TITLE: f32 = PANEL_ARROW + 10.0;

/// 绘制本地历史标签页 `id`。
pub(in crate::view) fn draw_local_history(app: &mut App, frame: &mut Frame<'_>, id: DocumentId) {
    let area = app.layout.editor;
    if area.w <= 0.0 || area.h <= 0.0 {
        return;
    }

    app.local_history.hits.items.clear();
    let p = &*app.palette;
    let ui_font = Font::ui(app.fonts.ui);

    frame.rect(area, p.editor_bg);

    let Some(tab) = app.local_history.tabs.get(&id) else {
        draw_centered_message(
            app,
            frame,
            area,
            t!("workspace-local-history-empty"),
            p.text_muted,
        );
        return;
    };

    let is_dir = matches!(tab.scope, LocalHistoryScope::Dir { .. });
    let toolbar = Rect::new(area.x, area.y, area.w, TOOLBAR_H);
    frame.rect(toolbar, p.group_bg);
    frame.rect(
        Rect::new(area.x, toolbar.bottom() - 1.0, area.w, 1.0),
        p.border,
    );

    let mut hits = Vec::new();

    // 顶部左侧：过滤输入框。
    let filter_w = (area.w * 0.28).clamp(140.0, 280.0);
    let filter_rect = Rect::new(toolbar.x + PAD, toolbar.y + 7.0, filter_w, toolbar.h - 14.0);
    frame.rect_clipped(filter_rect, 6.0, p.editor_bg, toolbar);
    let border_col = if tab.filter_focused {
        p.accent
    } else {
        p.border
    };
    frame.stroke_rounded(filter_rect, 6.0, StrokeStyle::new(1.0), border_col, toolbar);
    let filter_text = tab.filter.text();
    let (display_filter, filter_color) = if filter_text.is_empty() {
        (t!("workspace-local-history-filter-placeholder"), p.text_dim)
    } else {
        (filter_text, p.text)
    };
    let filter_inner = filter_rect.inset(8.0, 0.0);
    let clipped_filter = ellipsize(frame, display_filter, app.fonts.ui, filter_inner.w);
    ui_text(
        frame,
        app,
        filter_inner.x,
        filter_rect,
        &clipped_filter,
        filter_color,
        filter_inner,
    );
    hits.push((filter_rect, LocalHistoryTarget::FilterInput));

    let mut cursor_x = filter_rect.right() + 10.0;

    // 目录模式：切换「该次变更」与「与当前本地对比」。
    if is_dir {
        let changes_btn = draw_pill_button(
            app,
            frame,
            cursor_x,
            toolbar.y + 7.0,
            toolbar.h - 14.0,
            t!("workspace-local-history-changes-tab"),
            tab.mode == LocalHistoryMode::RevisionChanges,
            toolbar,
        );
        hits.push((changes_btn, LocalHistoryTarget::ModeChanges));
        cursor_x = changes_btn.right() + 6.0;

        let local_btn = draw_pill_button(
            app,
            frame,
            cursor_x,
            toolbar.y + 7.0,
            toolbar.h - 14.0,
            t!("workspace-local-history-local-diff-tab"),
            tab.mode == LocalHistoryMode::CompareWithLocal,
            toolbar,
        );
        hits.push((local_btn, LocalHistoryTarget::ModeCompareLocal));
        cursor_x = local_btn.right() + 12.0;
    }

    // 右侧动作按钮：与本地对比、与上一版对比（单文件）、添加标签、恢复/回滚。
    let mut right_x = toolbar.right() - PAD;
    let restore_label = if is_dir {
        t!("workspace-local-history-restore-dir")
    } else {
        t!("workspace-local-history-restore")
    };
    let restore_w = measure_button_w(frame, ui_font, restore_label);
    if right_x - restore_w > cursor_x {
        let rect = Rect::new(
            right_x - restore_w,
            toolbar.y + 7.0,
            restore_w,
            toolbar.h - 14.0,
        );
        draw_button_rect(app, frame, rect, restore_label, true, toolbar);
        hits.push((rect, LocalHistoryTarget::ActionRestore));
        right_x = rect.x - 6.0;
    }

    let label_text = t!("workspace-local-history-label");
    let label_w = measure_button_w(frame, ui_font, label_text);
    if right_x - label_w > cursor_x {
        let rect = Rect::new(
            right_x - label_w,
            toolbar.y + 7.0,
            label_w,
            toolbar.h - 14.0,
        );
        draw_button_rect(app, frame, rect, label_text, false, toolbar);
        hits.push((rect, LocalHistoryTarget::ActionLabel));
        right_x = rect.x - 6.0;
    }

    if !is_dir {
        let prev_text = t!("workspace-local-history-diff-prev");
        let prev_w = measure_button_w(frame, ui_font, prev_text);
        if right_x - prev_w > cursor_x {
            let rect = Rect::new(right_x - prev_w, toolbar.y + 7.0, prev_w, toolbar.h - 14.0);
            draw_button_rect(app, frame, rect, prev_text, false, toolbar);
            hits.push((rect, LocalHistoryTarget::ActionDiffPrev));
            right_x = rect.x - 6.0;
        }

        let diff_text = t!("workspace-local-history-diff-local");
        let diff_w = measure_button_w(frame, ui_font, diff_text);
        if right_x - diff_w > cursor_x {
            let rect = Rect::new(right_x - diff_w, toolbar.y + 7.0, diff_w, toolbar.h - 14.0);
            draw_button_rect(app, frame, rect, diff_text, false, toolbar);
            hits.push((rect, LocalHistoryTarget::ActionDiffLocal));
        }
    }

    let mut content_y = toolbar.bottom();

    // 可选内联标签输入条。
    if let Some(field) = &tab.label_input {
        let bar = Rect::new(area.x, content_y, area.w, LABEL_BAR_H);
        frame.rect(bar, p.group_bg);
        frame.rect(Rect::new(bar.x, bar.bottom() - 1.0, bar.w, 1.0), p.border);
        let input_rect = Rect::new(
            bar.x + PAD,
            bar.y + 4.0,
            (bar.w - PAD * 2.0).max(0.0),
            bar.h - 8.0,
        );
        frame.rect_clipped(input_rect, 6.0, p.editor_bg, bar);
        frame.stroke_rounded(input_rect, 6.0, StrokeStyle::new(1.0), p.accent, bar);
        let text = field.text();
        let (shown, col) = if text.is_empty() {
            (t!("workspace-local-history-label-placeholder"), p.text_dim)
        } else {
            (text, p.text)
        };
        let inner = input_rect.inset(8.0, 0.0);
        ui_text(frame, app, inner.x, input_rect, shown, col, inner);
        content_y = bar.bottom();
    }

    let body = Rect::new(
        area.x,
        content_y,
        area.w,
        (area.bottom() - content_y).max(0.0),
    );
    if tab.len() == 0 {
        draw_centered_message(
            app,
            frame,
            body,
            t!("workspace-local-history-empty"),
            p.text_muted,
        );
        app.local_history.hits.items = hits;
        app.local_history.hits.left_area = body;
        app.local_history.hits.right_area = Rect::default();
        return;
    }

    let left_w = (body.w * 0.44).clamp(220.0, (body.w - 180.0).max(220.0));
    let left_area = Rect::new(body.x, body.y, left_w, body.h);
    let right_area = Rect::new(
        left_area.right() + 1.0,
        body.y,
        (body.w - left_w - 1.0).max(0.0),
        body.h,
    );

    // 垂直分隔线。
    frame.rect(Rect::new(left_area.right(), body.y, 1.0, body.h), p.border);

    // 左侧：时间线列表。
    let count = tab.len();
    for idx in 0..count {
        let row_y = left_area.y + idx as f32 * ROW_H - tab.left_scroll;
        if row_y + ROW_H < left_area.y || row_y > left_area.bottom() {
            continue;
        }
        let row_rect = Rect::new(left_area.x, row_y, left_area.w, ROW_H);
        if idx == tab.selected {
            frame.rect_clipped(row_rect, 0.0, p.selection, left_area);
        }
        match &tab.scope {
            LocalHistoryScope::File { .. } => {
                let entry = &tab.file_entries[idx];
                let mut left_label = format!("#{} {}", entry.rev_id, file_event_summary(entry));
                if let Some(lbl) = &entry.label {
                    left_label.push_str(&format!(" [{lbl}]"));
                }
                let time = format_timestamp(entry.timestamp_ms);
                let stats = format!("+{} -{}", entry.added_lines, entry.removed_lines);
                let right_meta = format!("{stats}  {time}");
                let meta_w = frame.measure(ui_font, &right_meta);
                let max_left = (row_rect.w - meta_w - PAD * 3.0).max(40.0);
                let shown_left = ellipsize(frame, &left_label, app.fonts.ui, max_left);
                ui_text(
                    frame,
                    app,
                    row_rect.x + PAD,
                    row_rect,
                    &shown_left,
                    p.text,
                    left_area,
                );
                ui_text(
                    frame,
                    app,
                    (row_rect.right() - PAD - meta_w).max(row_rect.x + PAD),
                    row_rect,
                    &right_meta,
                    p.text_muted,
                    left_area,
                );
            }
            LocalHistoryScope::Dir { .. } => {
                let rev = &tab.dir_revisions[idx];
                let mut title = format!("#{} {}", rev.rev_id, source_label(rev.source));
                if let Some(lbl) = &rev.label {
                    title.push_str(&format!(" [{lbl}]"));
                } else if let Some(first) = rev.ops.first().and_then(HistoryOp::primary_path) {
                    title.push_str(&format!(" · {first}"));
                }
                let meta = format!("{} · {}", rev.ops.len(), format_timestamp(rev.timestamp_ms));
                let meta_w = frame.measure(ui_font, &meta);
                let max_left = (row_rect.w - meta_w - PAD * 3.0).max(40.0);
                let shown_title = ellipsize(frame, &title, app.fonts.ui, max_left);
                ui_text(
                    frame,
                    app,
                    row_rect.x + PAD,
                    row_rect,
                    &shown_title,
                    p.text,
                    left_area,
                );
                ui_text(
                    frame,
                    app,
                    (row_rect.right() - PAD - meta_w).max(row_rect.x + PAD),
                    row_rect,
                    &meta,
                    p.text_muted,
                    left_area,
                );
            }
        }
        hits.push((row_rect, LocalHistoryTarget::TimelineRow(idx)));
    }

    // 右侧：详情面板或目录本地差异列表。
    match (&tab.scope, tab.mode) {
        (LocalHistoryScope::File { rel_path }, _) => {
            if let Some(entry) = tab.selected_file() {
                let line1 = Rect::new(
                    right_area.x + PAD,
                    right_area.y + PAD,
                    right_area.w - PAD * 2.0,
                    ROW_H,
                );
                let line2 = Rect::new(line1.x, line1.bottom(), line1.w, ROW_H);
                ui_text(
                    frame,
                    app,
                    line1.x,
                    line1,
                    &format!(
                        "{}  (#{} / v{})",
                        rel_path,
                        entry.rev_id,
                        entry.version.unwrap_or(0)
                    ),
                    p.text,
                    right_area,
                );
                ui_text(
                    frame,
                    app,
                    line2.x,
                    line2,
                    &format!(
                        "{}  ·  +{} -{}  ·  {}",
                        file_event_summary(entry),
                        entry.added_lines,
                        entry.removed_lines,
                        format_timestamp(entry.timestamp_ms)
                    ),
                    p.text_muted,
                    right_area,
                );
                if let Some(lbl) = &entry.label {
                    let line3 = Rect::new(line1.x, line2.bottom(), line1.w, ROW_H);
                    ui_text(
                        frame,
                        app,
                        line3.x,
                        line3,
                        &format!("[{lbl}]"),
                        p.accent,
                        right_area,
                    );
                }
            }
        }
        (LocalHistoryScope::Dir { .. }, LocalHistoryMode::RevisionChanges) => {
            if let Some(rev) = tab.selected_dir() {
                for (i, op) in rev.ops.iter().enumerate() {
                    let row_y = right_area.y + i as f32 * ROW_H - tab.right_scroll;
                    if row_y + ROW_H < right_area.y || row_y > right_area.bottom() {
                        continue;
                    }
                    let row_rect = Rect::new(right_area.x, row_y, right_area.w, ROW_H);
                    if tab.right_selected == Some(i) {
                        frame.rect_clipped(row_rect, 0.0, p.selection, right_area);
                    }
                    let summary = format_op(op);
                    let shown = ellipsize(
                        frame,
                        &summary,
                        app.fonts.ui,
                        (row_rect.w - PAD * 2.0).max(40.0),
                    );
                    ui_text(
                        frame,
                        app,
                        row_rect.x + PAD,
                        row_rect,
                        &shown,
                        p.text,
                        right_area,
                    );
                    hits.push((row_rect, LocalHistoryTarget::DetailRow(i)));
                }
            }
        }
        (LocalHistoryScope::Dir { .. }, LocalHistoryMode::CompareWithLocal) => {
            if tab.local_diff.is_empty() {
                draw_centered_message(
                    app,
                    frame,
                    right_area,
                    t!("workspace-local-history-no-diff"),
                    p.text_muted,
                );
            } else {
                for (i, entry) in tab.local_diff.iter().enumerate() {
                    let row_y = right_area.y + i as f32 * ROW_H - tab.right_scroll;
                    if row_y + ROW_H < right_area.y || row_y > right_area.bottom() {
                        continue;
                    }
                    let row_rect = Rect::new(right_area.x, row_y, right_area.w, ROW_H);
                    if tab.right_selected == Some(i) {
                        frame.rect_clipped(row_rect, 0.0, p.selection, right_area);
                    }
                    let badge = local_diff_label(entry.kind);
                    let line = format!("[{badge}]  {}", entry.path);
                    let color = match entry.kind {
                        LocalDiffKind::DeletedLocally | LocalDiffKind::DirDeletedLocally => p.error,
                        LocalDiffKind::AddedLocally | LocalDiffKind::DirAddedLocally => p.accent,
                        LocalDiffKind::Modified => p.text,
                    };

                    let mut reserve_right = PAD;
                    if entry.history_ref.is_some_and(|(_, v)| v.is_some()) {
                        let btn_text = t!("workspace-local-history-restore");
                        let bw = measure_button_w(frame, ui_font, btn_text);
                        let btn_rect = Rect::new(
                            row_rect.right() - PAD - bw,
                            row_rect.y + 4.0,
                            bw,
                            row_rect.h - 8.0,
                        );
                        draw_button_rect(app, frame, btn_rect, btn_text, false, right_area);
                        hits.push((btn_rect, LocalHistoryTarget::DetailRestore(i)));
                        reserve_right = bw + PAD * 2.0;
                    }

                    let shown = ellipsize(
                        frame,
                        &line,
                        app.fonts.ui,
                        (row_rect.w - PAD - reserve_right).max(40.0),
                    );
                    ui_text(
                        frame,
                        app,
                        row_rect.x + PAD,
                        row_rect,
                        &shown,
                        color,
                        right_area,
                    );
                    hits.push((row_rect, LocalHistoryTarget::DetailRow(i)));
                }
            }
        }
    }

    app.local_history.hits.items = hits;
    app.local_history.hits.left_area = left_area;
    app.local_history.hits.right_area = right_area;
}

fn measure_button_w(frame: &mut Frame<'_>, font: Font, label: &str) -> f32 {
    frame.measure(font, label) + 18.0
}

#[allow(clippy::too_many_arguments)]
fn draw_pill_button(
    app: &App,
    frame: &mut Frame<'_>,
    x: f32,
    y: f32,
    h: f32,
    label: &str,
    active: bool,
    clip: Rect,
) -> Rect {
    let w = measure_button_w(frame, Font::ui(app.fonts.ui), label);
    let rect = Rect::new(x, y, w, h);
    draw_button_rect(app, frame, rect, label, active, clip);
    rect
}

fn draw_button_rect(
    app: &App,
    frame: &mut Frame<'_>,
    rect: Rect,
    label: &str,
    primary: bool,
    clip: Rect,
) {
    let p = &*app.palette;
    let (bg, fg) = if primary {
        (p.accent_fill, p.text_on_accent)
    } else {
        (p.editor_bg, p.text)
    };
    frame.rect_clipped(rect, 6.0, bg, clip);
    if !primary {
        frame.stroke_rounded(rect, 6.0, StrokeStyle::new(1.0), p.border, clip);
    }
    let tw = frame.measure(Font::ui(app.fonts.ui), label);
    ui_text(
        frame,
        app,
        rect.x + (rect.w - tw) * 0.5,
        rect,
        label,
        fg,
        clip,
    );
}

fn draw_centered_message(
    app: &App,
    frame: &mut Frame<'_>,
    area: Rect,
    text: &str,
    color: cpui_render::Color,
) {
    let w = frame.measure(Font::ui(app.fonts.ui), text);
    let x = area.x + (area.w - w).max(0.0) * 0.5;
    ui_text(frame, app, x, area, text, color, area);
}

fn format_op(op: &HistoryOp) -> String {
    match op {
        HistoryOp::FileCreated {
            path, added_lines, ..
        } => format!("+ {path} (+{added_lines})"),
        HistoryOp::FileModified {
            path,
            added_lines,
            removed_lines,
            ..
        } => format!("M {path} (+{added_lines} -{removed_lines})"),
        HistoryOp::FileDeleted { path, .. } => format!("- {path}"),
        HistoryOp::FileRenamed { from, to, .. } => format!("R {from} → {to}"),
        HistoryOp::DirCreated { path } => format!("+ {path}/"),
        HistoryOp::DirDeleted { path } => format!("- {path}/"),
        HistoryOp::DirRenamed { from, to } => format!("R {from}/ → {to}/"),
        HistoryOp::LabelUpdated { label, .. } => format!("★ {label}"),
    }
}

/// 绘制左侧文件面板底部的「本地历史」分节：支持折叠展开、跟随当前文件/选中项显示带时间标注的
/// 版本时间线、点击直接与当前内容对比、悬停显示「对比」与「回退到指定版本」快捷按钮。
pub(in crate::view) fn draw_sidebar_local_history(app: &mut App, frame: &mut Frame<'_>) {
    let section = app.layout.local_history_panel;
    if section.h <= 0.0 || section.w <= 0.0 {
        app.hits.sidebar_local_history.clear();
        return;
    }
    app.sync_local_history_panel();

    let p = &*app.palette;
    let clip = app.layout.sidebar.intersect(section);
    // 遮盖上方文件树滚出底部的行并画顶部分隔线。
    frame.surface_clipped(section, 0.0, p.sidebar_bg, clip);
    let active_divider = app.local_history_panel_divider_active();
    frame.rect_clipped(
        Rect::new(
            section.x,
            section.y,
            section.w,
            if active_divider { 2.0 } else { 1.0 },
        ),
        0.0,
        if active_divider {
            p.accent
        } else {
            p.separator
        },
        clip,
    );

    let mut hits = Vec::new();
    draw_panel_header(app, frame, clip, &mut hits);

    let list = app.local_history_panel_list();
    if list.h > 0.0 && !app.local_history.panel.collapsed {
        let len = app.local_history.panel.len();
        if len == 0 {
            draw_empty_state(
                app,
                frame,
                (list, list),
                t!("workspace-local-history-panel-empty"),
                None,
            );
        } else {
            draw_panel_rows(app, frame, list, &mut hits);
        }
    }
    app.hits.sidebar_local_history = hits;
}

fn draw_panel_header(
    app: &App,
    frame: &mut Frame<'_>,
    clip: Rect,
    hits: &mut Vec<(Rect, LocalHistoryPanelTarget)>,
) {
    let p = &*app.palette;
    let header = app.local_history_panel_header();
    let band = Rect::new(
        header.x + 8.0,
        header.y + OUTLINE_TOP,
        (header.w - 16.0).max(0.0),
        (header.h - OUTLINE_TOP - OUTLINE_GAP).max(0.0),
    );

    let open_btn = (band.w > BUTTON_SMALL + PANEL_TITLE + 24.0).then(|| {
        let y = band.y + (band.h - BUTTON_SMALL) / 2.0;
        Rect::new(band.right() - BUTTON_SMALL, y, BUTTON_SMALL, BUTTON_SMALL)
    });

    let header_hovered =
        app.pointer.hover == Hover::LocalHistoryPanel(LocalHistoryPanelTarget::Header);
    if header_hovered {
        let shade = Rect::new(band.x, band.y + 1.0, band.w, (band.h - 2.0).max(0.0));
        frame.rect_clipped(shade, RADIUS_ROW, p.hover, clip);
    }

    if let Some(btn) = open_btn {
        let btn_hovered =
            app.pointer.hover == Hover::LocalHistoryPanel(LocalHistoryPanelTarget::OpenFull);
        draw_button(frame, p, btn, clip, btn_hovered, false);
        let color = if btn_hovered { p.text } else { p.text_muted };
        icons::history(frame, center(btn), color, btn.intersect(clip));
        hits.push((btn, LocalHistoryPanelTarget::OpenFull));
    }

    let cy = band.y + band.h / 2.0;
    let turned = if app.local_history.panel.collapsed {
        0.0
    } else {
        FRAC_PI_2
    };
    icons::chevron_turned(
        frame,
        (band.x + PANEL_ARROW, cy),
        6.0,
        turned,
        p.text_dim,
        clip,
    );

    let title_x = band.x + PANEL_TITLE;
    let title = t!("workspace-local-history-panel-title");
    let size = app.fonts.ui_small;
    let right_limit = open_btn.map_or(band.right() - 4.0, |b| b.x - 4.0);
    let end = label(
        frame,
        app,
        size,
        (title_x, band),
        title,
        if header_hovered { p.text } else { p.text_muted },
        Rect::new(title_x, band.y, (right_limit - title_x).max(0.0), band.h).intersect(clip),
    );

    let target_name = &app.local_history.panel.target_name;
    if !target_name.is_empty() && right_limit - end > 20.0 {
        let name_x = end + 6.0;
        let room = (right_limit - name_x).max(0.0);
        let shown = ellipsize(frame, target_name, size, room);
        label(
            frame,
            app,
            size,
            (name_x, band),
            &shown,
            p.text_dim,
            Rect::new(name_x, band.y, room, band.h).intersect(clip),
        );
    }

    hits.push((band, LocalHistoryPanelTarget::Header));
}

fn draw_panel_rows(
    app: &mut App,
    frame: &mut Frame<'_>,
    list: Rect,
    hits: &mut Vec<(Rect, LocalHistoryPanelTarget)>,
) {
    let p = &*app.palette;
    let len = app.local_history.panel.len();
    let content = len as f32 * TREE_ROW;
    let scroll = app
        .local_history
        .panel
        .scroll
        .clamp(0.0, (content - list.h).max(0.0));
    let is_dir = matches!(
        app.local_history.panel.scope,
        Some((_, LocalHistoryScope::Dir { .. }))
    );

    for i in 0..len {
        let y = list.y + i as f32 * TREE_ROW - scroll;
        if y + TREE_ROW <= list.y || y >= list.bottom() {
            continue;
        }
        let row = Rect::new(list.x + 8.0, y, (list.w - 16.0).max(0.0), TREE_ROW);
        let clip = row.intersect(list);
        if clip.h <= 0.0 {
            continue;
        }

        let selected = app.local_history.panel.selected == Some(i);
        let hovered = matches!(
            app.pointer.hover,
            Hover::LocalHistoryPanel(
                LocalHistoryPanelTarget::Row(h)
                    | LocalHistoryPanelTarget::RowCompare(h)
                    | LocalHistoryPanelTarget::RowRestore(h)
            ) if h == i
        );

        if selected {
            frame.rect_clipped(row, RADIUS_ROW, p.selected, list);
        } else if hovered {
            frame.rect_clipped(row, RADIUS_ROW, p.hover, list);
        }

        if app.config.tree_show_indent_guides != Some(false) {
            let guide_x = (row.x + PANEL_ARROW).round();
            frame.rect_clipped(
                Rect::new(guide_x, row.y, 1.0, row.h),
                0.0,
                p.indent_guide,
                clip,
            );
        }

        let (summary, time_text, can_actions) = if is_dir {
            let rev = &app.local_history.panel.dir_revisions[i];
            let title = rev
                .label
                .clone()
                .unwrap_or_else(|| format!("{} ({})", source_label(rev.source), rev.ops.len()));
            (title, format_panel_timestamp(rev.timestamp_ms), true)
        } else {
            let entry = &app.local_history.panel.file_entries[i];
            let title = entry
                .label
                .clone()
                .unwrap_or_else(|| file_event_summary(entry));
            (
                title,
                format_panel_timestamp(entry.timestamp_ms),
                entry.version.is_some(),
            )
        };

        let mut right_edge = row.right() - 6.0;
        if hovered && can_actions {
            let restore_rect = Rect::new(
                row.right() - BUTTON_SMALL - 2.0,
                row.y + (row.h - BUTTON_SMALL) / 2.0,
                BUTTON_SMALL,
                BUTTON_SMALL,
            );
            let compare_rect = Rect::new(
                restore_rect.x - BUTTON_SMALL - 2.0,
                restore_rect.y,
                BUTTON_SMALL,
                BUTTON_SMALL,
            );
            let restore_hover = app.pointer.hover
                == Hover::LocalHistoryPanel(LocalHistoryPanelTarget::RowRestore(i));
            let compare_hover = app.pointer.hover
                == Hover::LocalHistoryPanel(LocalHistoryPanelTarget::RowCompare(i));

            draw_button(frame, p, compare_rect, clip, compare_hover, false);
            icons::compare(
                frame,
                center(compare_rect),
                if compare_hover { p.text } else { p.text_muted },
                compare_rect.intersect(clip),
            );
            hits.push((
                compare_rect.intersect(list),
                LocalHistoryPanelTarget::RowCompare(i),
            ));

            draw_button(frame, p, restore_rect, clip, restore_hover, false);
            icons::rollback(
                frame,
                center(restore_rect),
                if restore_hover { p.text } else { p.text_muted },
                restore_rect.intersect(clip),
            );
            hits.push((
                restore_rect.intersect(list),
                LocalHistoryPanelTarget::RowRestore(i),
            ));

            right_edge = compare_rect.x - 4.0;
        } else {
            let tw = frame.measure(Font::ui(app.fonts.ui_small), &time_text);
            let tx = (right_edge - tw).max(row.x + PANEL_TITLE + 24.0);
            ui_text_small(frame, app, tx, row, &time_text, p.text_dim, clip);
            right_edge = tx - 6.0;
        }

        let label_x = row.x + PANEL_TITLE;
        let room = (right_edge - label_x).max(0.0);
        let clipped = ellipsize(frame, &summary, app.fonts.ui, room);
        let text_clip = Rect::new(label_x, row.y, room, row.h).intersect(clip);
        let color = if selected || hovered {
            p.text
        } else {
            p.text_muted
        };
        ui_text(frame, app, label_x, row, &clipped, color, text_clip);
        hits.push((clip, LocalHistoryPanelTarget::Row(i)));
    }

    draw_scrollbar(
        app,
        frame,
        ScrollArea::LocalHistoryPanel,
        0,
        list,
        scroll,
        content,
    );
}
