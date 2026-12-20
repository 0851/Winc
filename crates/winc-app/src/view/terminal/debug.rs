//! 调试面板的绘制：工具栏，调用栈、变量和输出三个列表。可以点击的位置记入 `Hits::debug`。

use std::f32::consts::FRAC_PI_2;

use winc_pty::width::cells;

use super::*;
use crate::app::debug::{DebugHit, PANE_PAD as PAD, PANE_TITLE, Row, State, Step};
use crate::app::{MenuButton, ScrollArea};
use winc_layout::DebugPane;
use winc_theme::{RADIUS_ROW, TREE_INDENT, TREE_ROW};

/// 上一次停下时的内容的不透明度。
const STALE: f32 = 0.5;
/// 配置名按钮的最大宽度（逻辑像素）。
const NAME_MAX: f32 = 200.0;
/// 变量的值最多绘制的字符数，更长的只绘制开头。
const VALUE_CHARS: usize = 1000;

type DebugHits = Vec<(Rect, DebugHit)>;

/// 绘制整个面板。
pub(super) fn draw(app: &mut App, frame: &mut Frame<'_>) {
    let parts = app.debug_parts();
    let mut hits = Vec::new();
    frame.within(parts.body, |frame| {
        draw_toolbar(app, frame, parts.toolbar, &mut hits);
        for pane in DebugPane::ALL {
            let area = parts.panes[pane as usize];
            let p = &*app.palette;
            if !parts.wide || pane == DebugPane::Stack {
                frame.rect(Rect::new(area.x, area.y, parts.body.w, 1.0), p.separator);
            } else {
                frame.rect(Rect::new(area.x, area.y, 1.0, area.h), p.separator);
            }
            let title = Rect::new(area.x + PAD, area.y, area.w - 2.0 * PAD, PANE_TITLE);
            let name = match pane {
                DebugPane::Stack => t!("debug-call-stack"),
                DebugPane::Variables => t!("debug-variables"),
                DebugPane::Console => t!("debug-output"),
            };
            ui_text_small(frame, app, title.x, title, name, p.text_muted, title);
            if pane == DebugPane::Console && !app.debug.console().is_empty() {
                let copy = Rect::new(
                    area.right() - PAD - BUTTON_SMALL,
                    area.y + (PANE_TITLE - BUTTON_SMALL) / 2.0,
                    BUTTON_SMALL,
                    BUTTON_SMALL,
                );
                let hovered = app.pointer.hover == Hover::Debug(DebugHit::CopyOutput);
                draw_button(frame, p, copy, area, hovered, false);
                icons::copy(frame, center(copy), p.text_muted, area);
                hits.push((copy, DebugHit::CopyOutput));
            }
            let list = parts.list(pane);
            let stale = app.debug_stale(pane);
            frame.with_opacity(if stale { STALE } else { 1.0 }, |frame| {
                frame.within(list, |frame| match pane {
                    DebugPane::Stack => draw_stack(app, frame, list, &mut hits),
                    DebugPane::Variables => draw_variables(app, frame, list, &mut hits),
                    DebugPane::Console => draw_console(app, frame, list),
                });
            });
            let (scroll, content) = (app.debug_scroll(pane), app.debug_content(pane));
            let area = match pane {
                DebugPane::Stack => ScrollArea::DebugStack,
                DebugPane::Variables => ScrollArea::DebugVariables,
                DebugPane::Console => ScrollArea::DebugConsole,
            };
            draw_scrollbar(app, frame, area, 0, list, scroll, content);
        }
    });
    app.hits.debug = hits;
}

/// 绘制工具栏：配置名、会话的按钮，右边是状态。
fn draw_toolbar(app: &App, frame: &mut Frame<'_>, bar: Rect, hits: &mut DebugHits) {
    let p = &*app.palette;
    let hovered = |hit| app.pointer.hover == Hover::Debug(hit);
    let y = bar.y + (bar.h - BUTTON) / 2.0;
    let name = app.debug_name();
    let name = name.as_deref().unwrap_or(t!("debug-no-selection"));
    // 面板较窄时先省去名字，按钮都留在面板中。
    let room = bar.w - 44.0 - 6.0 * (BUTTON + BUTTON_GAP);
    let name = match NAME_MAX.min(bar.w / 3.0).min(room) {
        room if room < 24.0 => "".into(),
        room => ellipsize(frame, name, app.fonts.ui, room),
    };
    let width = frame.measure(Font::ui(app.fonts.ui), &name) + 30.0;
    let choose = Rect::new(bar.x + 6.0, y, width, BUTTON);
    let open = app.overlays.menu_button == Some(MenuButton::DebugConfigs);
    draw_button(frame, p, choose, bar, hovered(DebugHit::Choose), open);
    ui_text(frame, app, choose.x + 8.0, choose, &name, p.text, choose);
    let arrow = (choose.right() - 12.0, choose.y + BUTTON / 2.0);
    icons::chevron(frame, arrow, 8.0, icons::Direction::Down, p.text_muted, bar);
    hits.push((choose, DebugHit::Choose));

    let state = app.debug.state();
    let stopped = app.debug_stopped();
    let active = state.is_some();
    let running = active && !stopped;
    let building = app.debug_building();
    let first = if running {
        DebugHit::Pause
    } else {
        DebugHit::Start
    };
    let buttons = [
        (
            first,
            !matches!(state, Some(State::Starting | State::Ending)),
        ),
        (DebugHit::Step(Step::Over), stopped),
        (DebugHit::Step(Step::Into), stopped),
        (DebugHit::Step(Step::Out), stopped),
        (DebugHit::Restart, active),
        (DebugHit::Stop, active || building),
    ];
    let mut x = choose.right() + 8.0;
    for (hit, enabled) in buttons {
        let button = Rect::new(x, y, BUTTON, BUTTON);
        x += BUTTON + BUTTON_GAP;
        if enabled {
            draw_button(frame, p, button, bar, hovered(hit), false);
            hits.push((button, hit));
        }
        let color = match hit {
            _ if !enabled => p.text_dim.alpha(p.text_dim.a * 0.5),
            DebugHit::Start => p.git_added,
            DebugHit::Stop => p.error,
            _ => p.text,
        };
        let at = center(button);
        match hit {
            DebugHit::Start => icons::play(frame, at, color, bar),
            DebugHit::Pause => icons::pause(frame, at, color, bar),
            DebugHit::Step(Step::Over) => icons::step_over(frame, at, color, bar),
            DebugHit::Step(Step::Into) => icons::step_into(frame, at, color, bar),
            DebugHit::Step(Step::Out) => icons::step_out(frame, at, color, bar),
            DebugHit::Restart => icons::refresh(frame, at, color, bar),
            _ => icons::stop(frame, at, color, bar),
        }
    }

    let (text, color) = match state {
        None if !building => return,
        None | Some(State::Starting) => (t!("debug-starting").to_owned(), p.text_muted),
        Some(State::Running) => (t!("debug-running").to_owned(), p.text_muted),
        Some(State::Ending) => (t!("debug-ending").to_owned(), p.text_muted),
        Some(State::Stopped { text: None }) => (t!("debug-paused").to_owned(), p.text_muted),
        Some(State::Stopped { text: Some(text) }) => {
            (t!("debug-paused-reason", reason = text.as_str()), p.warning)
        }
    };
    let room = Rect::new(
        x + 6.0,
        bar.y,
        (bar.right() - x - 6.0 - PAD).max(0.0),
        bar.h,
    );
    let text = ellipsize(frame, &text, app.fonts.ui, room.w);
    ui_text(frame, app, room.x, room, &text, color, room);
}

/// 返回滚动到 `scroll` 时列表 `list` 中可见的行号和第一行的位置，每行高 `height`。
fn visible(list: Rect, scroll: f32, height: f32, count: usize) -> (std::ops::Range<usize>, f32) {
    let first = ((scroll / height).floor().max(0.0) as usize).min(count);
    let shown = (list.h / height).ceil() as usize + 1;
    let y = list.y + first as f32 * height - scroll;
    (first..(first + shown).min(count), y)
}

/// 绘制一行的底色，返回可以点击的区域。
fn draw_row(app: &App, frame: &mut Frame<'_>, row: Rect, hit: DebugHit, selected: bool) -> Rect {
    let pill = Rect::new(row.x + 4.0, row.y + 1.0, row.w - 8.0, row.h - 2.0);
    let hovered = app.pointer.hover == Hover::Debug(hit);
    if let Some(color) = row_color(&app.palette, selected, false, hovered) {
        frame.rounded(pill, RADIUS_ROW, color);
    }
    pill
}

/// 绘制调用栈：函数名，右边是文件名和行号。
fn draw_stack(app: &App, frame: &mut Frame<'_>, list: Rect, hits: &mut DebugHits) {
    let p = &*app.palette;
    let rows = app.debug_rows();
    let (range, mut y) = visible(
        list,
        app.debug_scroll(DebugPane::Stack),
        TREE_ROW,
        rows.len(),
    );
    let step = |found: bool| if found { 14.0 } else { 0.0 };
    let thread_x = PAD + step(matches!(rows.first(), Some(Row::Session(_))));
    let frame_x = thread_x + step(rows.iter().any(|row| matches!(row, Row::Thread(_))));
    for &row in &rows[range] {
        let rect = Rect::new(list.x, y, list.w, TREE_ROW);
        y += TREE_ROW;
        match row {
            Row::Session(index) | Row::Thread(index) => {
                let (found, hit, left) = match row {
                    Row::Session(_) => (app.debug_session(index), DebugHit::Session(index), PAD),
                    _ => (app.debug_thread(index), DebugHit::Thread(index), thread_x),
                };
                let Some((name, selected)) = found else {
                    continue;
                };
                let pill = draw_row(app, frame, rect, hit, false);
                let turn = if selected { FRAC_PI_2 } else { 0.0 };
                let at = (rect.x + left + 4.0, rect.y + TREE_ROW / 2.0);
                icons::chevron_turned(frame, at, 6.0, turn, p.text_dim, list);
                let x = rect.x + left + 14.0;
                let mut right = list.right() - PAD;
                if let Row::Session(index) = row
                    && app.debug_session_stopped(index)
                {
                    let (text, size) = (t!("debug-paused"), app.fonts.ui_small);
                    right -= frame.measure(Font::ui(size), text);
                    ui_text_small(frame, app, right, rect, text, p.text_muted, list);
                    right -= 8.0;
                }
                let name = ellipsize(frame, name, app.fonts.ui, (right - x).max(0.0));
                ui_text(frame, app, x, rect, &name, p.text_muted, list);
                hits.push((pill.intersect(list), hit));
            }
            Row::Frame(index) => {
                let Some((found, selected)) = app.debug_frame(index) else {
                    continue;
                };
                let hit = DebugHit::Frame(index);
                let pill = draw_row(app, frame, rect, hit, selected);
                let x = rect.x + frame_x;
                let mut right = list.right() - PAD;
                if let Some(path) = &found.path {
                    let file = path.rsplit(['/', '\\']).next().unwrap_or_default();
                    let place = format!("{file}:{}", found.line + 1);
                    let size = app.fonts.ui_small;
                    let place = ellipsize(frame, &place, size, (right - x) / 2.0);
                    right -= frame.measure(Font::ui(size), &place);
                    ui_text_small(frame, app, right, rect, &place, p.text_muted, list);
                    right -= 8.0;
                }
                let name = ellipsize(frame, &found.name, app.fonts.ui, (right - x).max(0.0));
                let color = if found.path.is_some() {
                    p.text
                } else {
                    p.text_dim
                };
                ui_text(frame, app, x, rect, &name, color, list);
                hits.push((pill.intersect(list), hit));
            }
        }
    }
}

/// 绘制变量树：名字和值。
fn draw_variables(app: &App, frame: &mut Frame<'_>, list: Rect, hits: &mut DebugHits) {
    let p = &*app.palette;
    let nodes = app.debug_nodes();
    let scroll = app.debug_scroll(DebugPane::Variables);
    let (range, mut y) = visible(list, scroll, TREE_ROW, nodes.len());
    for index in range {
        let node = &nodes[index];
        let rect = Rect::new(list.x, y, list.w, TREE_ROW);
        y += TREE_ROW;
        let hit = DebugHit::Variable(index);
        let x = rect.x + PAD + node.depth as f32 * TREE_INDENT;
        let label_x = x + 14.0;
        if node.more {
            ui_text(
                frame,
                app,
                label_x,
                rect,
                t!("debug-more"),
                p.text_dim,
                list,
            );
            continue;
        }
        let pill = draw_row(app, frame, rect, hit, false);
        hits.push((pill.intersect(list), hit));
        if node.reference > 0 {
            let turn = if node.open { FRAC_PI_2 } else { 0.0 };
            let at = (x + 4.0, rect.y + TREE_ROW / 2.0);
            icons::chevron_turned(frame, at, 6.0, turn, p.text_dim, list);
        }
        let right = list.right() - PAD;
        let room = (right - label_x).max(0.0);
        if node.depth == 0 {
            let name = ellipsize(frame, &node.name, app.fonts.ui, room);
            ui_text(frame, app, label_x, rect, &name, p.text_muted, list);
            continue;
        }
        let name = ellipsize(frame, &node.name, app.fonts.ui, room / 2.0);
        let end = ui_text(frame, app, label_x, rect, &name, p.syntax_property, list);
        let value_x = end + 10.0;
        let line = node.value.lines().next().unwrap_or_default();
        let end = line.char_indices().nth(VALUE_CHARS);
        let line = &line[..end.map_or(line.len(), |(at, _)| at)];
        let value = ellipsize(frame, line, app.fonts.ui, (right - value_x).max(0.0));
        ui_text(frame, app, value_x, rect, &value, p.text, list);
    }
}

/// 绘制输出的各行，放不下的行折成多行显示。
fn draw_console(app: &App, frame: &mut Frame<'_>, list: Rect) {
    let p = &*app.palette;
    if app.debug.console().is_empty()
        && let Some(tab) = app.debug_terminal()
    {
        let text = t!("debug-output-terminal", tab = tab);
        let row = Rect::new(list.x, list.y, list.w, TREE_ROW);
        let text = ellipsize(frame, &text, app.fonts.ui, list.w - 2.0 * PAD);
        ui_text(frame, app, list.x + PAD, row, &text, p.text_dim, list);
        return;
    }
    let (columns, height) = (app.console_columns(), app.console_row());
    let font = Font::mono(app.fonts.code);
    let mut y = list.y - app.debug_scroll(DebugPane::Console);
    for line in app.debug.console() {
        let next = y + line.rows(columns) as f32 * height;
        if y >= list.bottom() {
            break;
        }
        if next > list.y {
            let color = if line.error { p.error } else { p.text };
            let (mut start, mut column, mut row) = (0, 0, 0);
            let mut draw = |text: &str, row: usize| {
                let top = y + row as f32 * height;
                let rect = Rect::new(list.x, top, list.w, height);
                let baseline = baseline_in(rect, app.metrics.mono.ascent, app.metrics.mono.descent);
                frame.text(font, (list.x + PAD, baseline), text, color, list);
            };
            for ((at, _), (_, width)) in line.text.char_indices().zip(cells(&line.text)) {
                // 不占格的字符与前一个字同在一行。
                if width > 0 && column / columns > row {
                    draw(&line.text[start..at], row);
                    (start, row) = (at, column / columns);
                }
                column += width;
            }
            draw(&line.text[start..], row);
        }
        y = next;
    }
}
