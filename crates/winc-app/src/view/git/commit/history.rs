//! 提交历史面板的绘制：提交图、说明、引用徽章、时间，以及尚未推送、尚未拉取的标记。

use winc_editor::git::recent::{Recent, Side};

use super::*;
use crate::app::{HistoryLine, HistorySlot, HistoryTarget};
use crate::view::git::log::{
    BADGE_GAP, GraphStyle, badges, badges_width, draw_badges, draw_graph_row, fit_badges,
};

/// 提交图最多画的车道数（条）：侧栏较窄，更多的车道压在最右边一条上，给说明留出宽度。
const HISTORY_LANES: usize = 4;
/// 提交图中相邻两条车道的间距（逻辑像素）。
///
/// 取自调参：比日志的车道窄，侧栏中提交图更紧凑；圆点之间仍留有间隙，并排的线可以区分。
const HISTORY_LANE: f32 = 10.0;
/// 提交图第一条车道的中心与标题的箭头对齐：车道的左边离行左边的距离（逻辑像素）。
const GRAPH_LEFT: f32 = ARROW - HISTORY_LANE / 2.0;
/// 说明离提交图右边的距离（逻辑像素）：只有一条车道时说明与标题的文字对齐。
const SUBJECT_GAP: f32 = STASH_TITLE - GRAPH_LEFT - HISTORY_LANE;
/// 行右端推送、拉取标记的图标宽度（逻辑像素）。
const MARK_ICON: f32 = 10.0;
/// 行右端推送、拉取标记占的宽度（逻辑像素）：图标右边留 2，与左边的时间相隔 6。
const MARK_ROOM: f32 = MARK_ICON + 8.0;
/// 时间离说明或徽章的最小距离（逻辑像素）。
const TIME_GAP: f32 = 8.0;
/// 引用徽章最多占说明区宽度的比例：侧栏较窄，说明优先，多的徽章收成「+N」。取自调参：三成时
/// 常见的分支名截短后仍可辨认，说明保留一半以上的宽度。
const HISTORY_BADGE_SHARE: f32 = 0.3;
/// 说明区窄于该宽度（逻辑像素）时不显示时间，先保证说明可读。取自调参：约六个汉字。
const TIME_MIN_ROOM: f32 = 140.0;

/// 绘制三个历史面板（提交历史、文件历史、行历史）。
pub(super) fn draw_history(
    app: &App,
    frame: &mut Frame<'_>,
    parts: &CommitParts,
    hits: &mut Vec<(Rect, CommitTarget)>,
) {
    for slot in HistorySlot::ALL {
        draw_history_panel(app, frame, slot, parts, hits);
    }
}

/// 绘制一个历史面板：上沿一条分隔线，标题是箭头和面板的名字，悬停时右端是「在日志中显示」，
/// 文件历史、行历史时还有一个关闭的「×」；展开时每个提交一行，正在查看的提交铺选中的底色，
/// 还有更早的提交时最后一行读取下一批。行多于显示的行数时在组内滚动，上下两端有内容未显示时
/// 渐隐。
fn draw_history_panel(
    app: &App,
    frame: &mut Frame<'_>,
    slot: HistorySlot,
    parts: &CommitParts,
    hits: &mut Vec<(Rect, CommitTarget)>,
) {
    let Some(area) = parts.histories[slot.index()] else {
        return;
    };
    let multi = app.history_multi_repo(slot);
    let single_recent = (!multi)
        .then(|| app.git.commit.histories.get(slot).recent.as_ref())
        .flatten();
    if (!multi && single_recent.is_none()) || (multi && !app.history_has_content(slot)) {
        return;
    }
    let history = app.git.commit.histories.get(slot);
    let p = &*app.palette;
    let clip = app.layout.sidebar.intersect(area);
    let active_divider = app.commit_drawer_divider_active(crate::app::CommitDrawer::History(slot));
    let line = Rect::new(
        area.x,
        area.y,
        area.w,
        if active_divider { 2.0 } else { 1.0 },
    );
    frame.rect_clipped(
        line,
        0.0,
        if active_divider {
            p.accent
        } else {
            p.separator
        },
        clip,
    );
    // 顶部居中拖动抓手：提示用户可上下拖动调整面板高度（双击恢复自动高度）。
    let grip_w = if active_divider { 36.0 } else { 24.0 };
    let grip_h = if active_divider { 3.0 } else { 2.0 };
    let grip = Rect::new(
        area.x + (area.w - grip_w) / 2.0,
        area.y + 1.0,
        grip_w,
        grip_h,
    );
    frame.rect_clipped(
        grip,
        grip_h / 2.0,
        if active_divider { p.accent } else { p.text_dim },
        clip,
    );
    let band = |y: f32| Rect::new(area.x + 8.0, y, area.w - 16.0, COMMIT_ROW);
    let shade = |band: Rect| Rect::new(band.x, band.y + 1.0, band.w, band.h - 2.0);

    let head = band(area.y + crate::app::DRAWER_TOP);
    let title_target = CommitTarget::History(slot, HistoryTarget::Title);
    let log_target = CommitTarget::History(slot, HistoryTarget::Log);
    let clear_target = CommitTarget::History(slot, HistoryTarget::Clear);
    let on_title = matches!(
        app.pointer.hover,
        Hover::Commit(t) if t == title_target || t == log_target || t == clear_target
    );
    if on_title {
        frame.rect_clipped(shade(head), RADIUS_ROW, p.hover, clip);
    }
    let cy = head.y + head.h / 2.0;
    let turned = app.history_chevron(slot) * FRAC_PI_2;
    icons::chevron_turned(frame, (head.x + ARROW, cy), 6.0, turned, p.text_dim, clip);
    let size = app.fonts.ui_small;
    let at = (head.x + STASH_TITLE, head);
    let title = app.history_group_title(slot);
    label(frame, app, size, at, &title, p.text_muted, clip);
    if on_title {
        let button = end_slot(head);
        if slot != HistorySlot::Branch {
            let on = app.pointer.hover == Hover::Commit(clear_target);
            let clear = Rect::new(button.x - ACTION - 2.0, button.y, ACTION, ACTION);
            draw_button(frame, p, clear, clip, on, false);
            let color = if on { p.text } else { p.text_muted };
            icons::close(frame, center(clear), 6.0, color, clip);
            hits.push((clear, clear_target));
        }
        let on = app.pointer.hover == Hover::Commit(log_target);
        draw_button(frame, p, button, clip, on, false);
        let color = if on { p.text } else { p.text_muted };
        icons::history(frame, center(button), color, clip);
        hits.push((button, log_target));
    }
    hits.push((head, title_target));
    let moving = history.drawer.motion.is_some();
    if !history.drawer.open && !moving {
        return;
    }
    // 展开、收起的途中各行还没停稳，不响应点击。
    let mut still = Vec::new();
    let hits = if moving { &mut still } else { hits };
    let Some(rows) = app.history_rows_area(slot) else {
        return;
    };
    let rows_clip = clip.intersect(rows);
    let style = GraphStyle {
        height: COMMIT_ROW,
        bg: p.sidebar_bg,
        lanes: HISTORY_LANES,
        lane: HISTORY_LANE,
    };
    // 提交历史与文件历史的提交行支持点击树形展开，行首保留折叠箭头位。
    let expandable = slot != HistorySlot::Lines;
    let commit_chevron_w = if expandable { 10.0 } else { 0.0 };
    let graph_x = head.x + GRAPH_LEFT + commit_chevron_w;
    let sub_graph_x = head.x + GRAPH_LEFT + INDENT + commit_chevron_w;
    // 说明紧接本行的提交图：只用到主线的行不为其他行的分支留出空白。
    let text_x = |base: f32, lanes: usize| {
        base + lanes.clamp(1, HISTORY_LANES) as f32 * HISTORY_LANE + SUBJECT_GAP
    };
    let single_marks = single_recent.is_some_and(|r| r.sides.iter().any(|s| *s != Side::Both));
    let viewing = app.combined_commit();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    for (n, line) in app.history_lines(slot).into_iter().enumerate() {
        let row = band(rows.y + n as f32 * COMMIT_ROW - history.drawer.scroll);
        if row.bottom() <= rows_clip.y || row.y >= rows_clip.bottom() {
            continue;
        }
        let grab = row.intersect(rows_clip);
        match line {
            HistoryLine::Repo(repo) => {
                draw_history_repo_row(app, frame, slot, repo, (row, grab, rows_clip), hits);
            }
            HistoryLine::Commit(i) => {
                let Some(recent) = single_recent else {
                    continue;
                };
                let target = CommitTarget::History(slot, HistoryTarget::Commit(i));
                let hovered = app.pointer.hover == Hover::Commit(target);
                let expanded = app
                    .history_commit_target(slot, HistoryTarget::Commit(i))
                    .is_some_and(|(root, commit, _)| {
                        app.history_commit_expanded(slot, &root, &commit.oid)
                    });
                let selected =
                    viewing.is_some_and(|c| c.oid.as_str() == recent.commits[i].oid.as_str());
                let fill = row_color(p, selected, false, hovered);
                if let Some(color) = fill {
                    frame.rect_clipped(shade(row), RADIUS_ROW, color, rows_clip);
                }
                if expandable {
                    let turned = f32::from(u8::from(expanded)) * FRAC_PI_2;
                    icons::chevron_turned(
                        frame,
                        (row.x + ARROW, row.y + row.h / 2.0),
                        5.0,
                        turned,
                        p.text_dim,
                        rows_clip,
                    );
                }
                let lanes = recent.graph.get(i).map_or(1, |g| g.width);
                let cells = (graph_x, text_x(graph_x, lanes), single_marks, now);
                draw_commit_row(
                    app,
                    frame,
                    (row, cells),
                    (recent, i),
                    (style, fill),
                    rows_clip,
                );
                hits.push((grab, target));
            }
            HistoryLine::RepoCommit(repo, i) => {
                let Some(recent) = app.history_repo_recent(repo) else {
                    continue;
                };
                let Some(repo_root) = app.git.repositories.get(repo) else {
                    continue;
                };
                let guide_x = (row.x + ARROW).round();
                frame.rect_clipped(
                    Rect::new(guide_x, row.y, 1.0, COMMIT_ROW),
                    0.0,
                    p.indent_guide,
                    rows_clip,
                );
                let target = CommitTarget::History(slot, HistoryTarget::RepoCommit(repo, i));
                let hovered = app.pointer.hover == Hover::Commit(target);
                let expanded = app.history_commit_expanded(slot, repo_root, &recent.commits[i].oid);
                let selected = viewing.is_some_and(|c| {
                    c.root == *repo_root && c.oid.as_str() == recent.commits[i].oid.as_str()
                });
                let fill = row_color(p, selected, false, hovered);
                if let Some(color) = fill {
                    frame.rect_clipped(shade(row), RADIUS_ROW, color, rows_clip);
                }
                if expandable {
                    let turned = f32::from(u8::from(expanded)) * FRAC_PI_2;
                    icons::chevron_turned(
                        frame,
                        (row.x + ARROW + INDENT, row.y + row.h / 2.0),
                        5.0,
                        turned,
                        p.text_dim,
                        rows_clip,
                    );
                }
                let marks = recent.sides.iter().any(|side| *side != Side::Both);
                let lanes = recent.graph.get(i).map_or(1, |g| g.width);
                let cells = (sub_graph_x, text_x(sub_graph_x, lanes), marks, now);
                draw_commit_row(
                    app,
                    frame,
                    (row, cells),
                    (recent, i),
                    (style, fill),
                    rows_clip,
                );
                hits.push((grab, target));
            }
            HistoryLine::DetailAuthor { repo, commit } => {
                draw_detail_author_row(app, frame, slot, (repo, commit), (row, rows_clip, now));
            }
            HistoryLine::DetailMessage { repo, commit, line } => {
                draw_detail_message_row(app, frame, slot, (repo, commit, line), (row, rows_clip));
            }
            HistoryLine::DetailSummary { repo, commit } => {
                draw_detail_summary_row(
                    app,
                    frame,
                    slot,
                    (repo, commit),
                    (row, grab, rows_clip),
                    hits,
                );
            }
            HistoryLine::DetailFile { repo, commit, file } => {
                draw_detail_file_row(
                    app,
                    frame,
                    slot,
                    (repo, commit, file),
                    (row, grab, rows_clip),
                    hits,
                );
            }
            HistoryLine::DetailMoreFiles { repo, commit, rest } => {
                draw_detail_more_files_row(
                    app,
                    frame,
                    slot,
                    (repo, commit, rest),
                    (row, grab, rows_clip),
                    hits,
                );
            }
            HistoryLine::DetailStatus {
                repo,
                commit,
                failed,
            } => {
                draw_detail_status_row(app, frame, slot, (repo, commit, failed), (row, rows_clip));
            }
            HistoryLine::More => {
                let target = CommitTarget::History(slot, HistoryTarget::More);
                if app.pointer.hover == Hover::Commit(target) {
                    frame.rect_clipped(shade(row), RADIUS_ROW, p.hover, rows_clip);
                }
                let text = match history.running {
                    true => t!("git-history-loading-more"),
                    false => t!("git-history-load-more"),
                };
                ui_text_small(
                    frame,
                    app,
                    text_x(graph_x, 1),
                    row,
                    text,
                    p.text_muted,
                    rows_clip,
                );
                hits.push((grab, target));
            }
            HistoryLine::RepoMore(repo) => {
                let guide_x = (row.x + ARROW).round();
                frame.rect_clipped(
                    Rect::new(guide_x, row.y, 1.0, COMMIT_ROW),
                    0.0,
                    p.indent_guide,
                    rows_clip,
                );
                let target = CommitTarget::History(slot, HistoryTarget::RepoMore(repo));
                if app.pointer.hover == Hover::Commit(target) {
                    frame.rect_clipped(shade(row), RADIUS_ROW, p.hover, rows_clip);
                }
                let text = match app.history_repo_running(repo) {
                    true => t!("git-history-loading-more"),
                    false => t!("git-history-load-more"),
                };
                ui_text_small(
                    frame,
                    app,
                    text_x(sub_graph_x, 1),
                    row,
                    text,
                    p.text_muted,
                    rows_clip,
                );
                hits.push((grab, target));
            }
        }
    }
    draw_history_fades(app, frame, slot, rows_clip);
}

/// 绘制展开的提交详情行左侧的树形缩进引导线，并返回文字起始横坐标。
fn draw_detail_guides(app: &App, frame: &mut Frame<'_>, row: Rect, multi: bool, clip: Rect) -> f32 {
    let p = &*app.palette;
    let first_guide = (row.x + ARROW).round();
    frame.rect_clipped(
        Rect::new(first_guide, row.y, 1.0, COMMIT_ROW),
        0.0,
        p.indent_guide,
        clip,
    );
    if multi {
        let second_guide = (row.x + ARROW + INDENT).round();
        frame.rect_clipped(
            Rect::new(second_guide, row.y, 1.0, COMMIT_ROW),
            0.0,
            p.indent_guide,
            clip,
        );
        row.x + ARROW + 2.0 * INDENT
    } else {
        row.x + ARROW + INDENT
    }
}

/// 绘制树形提交详情中的「修改人」一行：作者、时间与右端等宽短提交号。
fn draw_detail_author_row(
    app: &App,
    frame: &mut Frame<'_>,
    slot: HistorySlot,
    (repo, commit_idx): (Option<usize>, usize),
    (row, clip, now): (Rect, Rect, i64),
) {
    let Some((_, commit)) = app.history_detail_commit(slot, repo, commit_idx) else {
        return;
    };
    let p = &*app.palette;
    let size = app.fonts.ui_small;
    let x = draw_detail_guides(app, frame, row, repo.is_some(), clip);
    let short = crate::app::git::log::short(&commit.oid);
    let short_w = frame.measure(Font::mono(size), short);
    let right = row.right() - END_PAD;
    mono_label(
        frame,
        app,
        size,
        (right - short_w, row),
        short,
        p.text_dim,
        clip,
    );
    let text_right = (right - short_w - 8.0).max(x);
    let text_clip = clip.intersect(Rect::new(x, row.y, (text_right - x).max(0.0), row.h));
    let label_end = ui_text_small(
        frame,
        app,
        x,
        row,
        t!("git-history-detail-author"),
        p.text_dim,
        text_clip,
    ) + 6.0;
    let author_end = ui_text_small(
        frame,
        app,
        label_end,
        row,
        &commit.author,
        p.text,
        text_clip,
    );
    let time = display_local(&commit.local, commit.time, now);
    let sep = format!(" · {time}");
    ui_text_small(frame, app, author_end, row, &sep, p.text_muted, text_clip);
}

/// 绘制树形提交详情中的「提交信息」一行：首行带标签且用正文色，后续段落用次要色。
fn draw_detail_message_row(
    app: &App,
    frame: &mut Frame<'_>,
    slot: HistorySlot,
    (repo, commit_idx, line_idx): (Option<usize>, usize, usize),
    (row, clip): (Rect, Rect),
) {
    let Some((_, commit)) = app.history_detail_commit(slot, repo, commit_idx) else {
        return;
    };
    let p = &*app.palette;
    let size = app.fonts.ui_small;
    let x = draw_detail_guides(app, frame, row, repo.is_some(), clip);
    let text = match app.history_card_by_oid(&commit.oid) {
        Some(crate::app::CardState::Ready(card)) => card
            .message_lines()
            .get(line_idx)
            .copied()
            .unwrap_or(commit.subject.as_str()),
        _ => commit.subject.as_str(),
    };
    let right = row.right() - END_PAD;
    let text_clip = clip.intersect(Rect::new(x, row.y, (right - x).max(0.0), row.h));
    let text_x = if line_idx == 0 {
        ui_text_small(
            frame,
            app,
            x,
            row,
            t!("git-history-detail-message"),
            p.text_dim,
            text_clip,
        ) + 6.0
    } else {
        x + 12.0
    };
    let color = if line_idx == 0 { p.text } else { p.text_muted };
    let shown = fit(frame, text, size, (right - text_x).max(0.0), false);
    ui_text_small(frame, app, text_x, row, &shown, color, text_clip);
}

/// 绘制树形提交详情中的「修改内容」汇总行：文件数及增删行数，点击查看整个提交的合并差异。
fn draw_detail_summary_row(
    app: &App,
    frame: &mut Frame<'_>,
    slot: HistorySlot,
    (repo, commit_idx): (Option<usize>, usize),
    (row, grab, clip): (Rect, Rect, Rect),
    hits: &mut Vec<(Rect, CommitTarget)>,
) {
    let Some((_, commit)) = app.history_detail_commit(slot, repo, commit_idx) else {
        return;
    };
    let Some(crate::app::CardState::Ready(card)) = app.history_card_by_oid(&commit.oid) else {
        return;
    };
    let p = &*app.palette;
    let target = CommitTarget::History(
        slot,
        HistoryTarget::DetailAll {
            repo,
            commit: commit_idx,
        },
    );
    if app.pointer.hover == Hover::Commit(target) {
        let shade = Rect::new(row.x, row.y + 1.0, row.w, row.h - 2.0);
        frame.rect_clipped(shade, RADIUS_ROW, p.hover, clip);
    }
    let x = draw_detail_guides(app, frame, row, repo.is_some(), clip);
    let right = row.right() - END_PAD;
    let text_clip = clip.intersect(Rect::new(x, row.y, (right - x).max(0.0), row.h));
    let mut at = ui_text_small(
        frame,
        app,
        x,
        row,
        t!("git-history-detail-changes"),
        p.text_dim,
        text_clip,
    ) + 6.0;
    let count = t!("git-history-card-files", count = card.files.len());
    at = ui_text_small(frame, app, at, row, &count, p.text_muted, text_clip) + 8.0;
    if card.added > 0 {
        let added = format!("+{}", card.added);
        at = ui_text_small(frame, app, at, row, &added, p.git_added, text_clip) + 6.0;
    }
    if card.removed > 0 {
        let removed = format!("-{}", card.removed);
        ui_text_small(frame, app, at, row, &removed, p.git_deleted, text_clip);
    }
    hits.push((grab, target));
}

/// 绘制树形提交详情中的单个修改文件行：文件图标、文件名、淡色目录、增删行数与状态字母，
/// 点击在预览标签中打开该文件的具体差异。
fn draw_detail_file_row(
    app: &App,
    frame: &mut Frame<'_>,
    slot: HistorySlot,
    (repo, commit_idx, file_idx): (Option<usize>, usize, usize),
    (row, grab, clip): (Rect, Rect, Rect),
    hits: &mut Vec<(Rect, CommitTarget)>,
) {
    let Some((root, commit)) = app.history_detail_commit(slot, repo, commit_idx) else {
        return;
    };
    let Some(crate::app::CardState::Ready(card)) = app.history_card_by_oid(&commit.oid) else {
        return;
    };
    let Some(file) = card.files.get(file_idx) else {
        return;
    };
    let p = &*app.palette;
    let target = CommitTarget::History(
        slot,
        HistoryTarget::DetailFile {
            repo,
            commit: commit_idx,
            file: file_idx,
        },
    );
    if app.pointer.hover == Hover::Commit(target) {
        let shade = Rect::new(row.x, row.y + 1.0, row.w, row.h - 2.0);
        frame.rect_clipped(shade, RADIUS_ROW, p.hover, clip);
    }
    let x = draw_detail_guides(app, frame, row, repo.is_some(), clip) + 8.0;
    let size = app.fonts.ui_small;
    let cy = row.y + row.h / 2.0;
    let name = winc_editor::display_name(&file.path).into_owned();
    draw_file_icon(frame, app, (x, cy), &name, clip);

    let mut right = row.right() - END_PAD;
    let letter = file.change.letter().to_string();
    let letter_w = frame.measure(Font::ui(size), &letter);
    let ink = git_color(p, file.change);
    ui_text_small(frame, app, right - letter_w, row, &letter, ink, clip);
    right -= letter_w + 6.0;

    // 紧挨状态字母左侧显示该文件的增删行数（空间足够时）。
    if let Some((added, removed)) = file.lines {
        if removed > 0 {
            let text = format!("-{removed}");
            let w = frame.measure(Font::ui(size), &text);
            if right - w > x + 90.0 {
                ui_text_small(frame, app, right - w, row, &text, p.git_deleted, clip);
                right -= w + 4.0;
            }
        }
        if added > 0 {
            let text = format!("+{added}");
            let w = frame.measure(Font::ui(size), &text);
            if right - w > x + 90.0 {
                ui_text_small(frame, app, right - w, row, &text, p.git_added, clip);
                right -= w + 6.0;
            }
        }
    }

    let text_x = x + icons::FILE_WIDTH + 6.0;
    let room = (right - text_x).max(0.0);
    let name_w = frame.measure(Font::ui(size), &name).min(room);
    let shown = fit(frame, &name, size, room, false);
    let area = clip.intersect(Rect::new(text_x, row.y, room, row.h));
    ui_text_small(frame, app, text_x, row, &shown, ink, area);

    let dir = file.path.parent().and_then(|parent| {
        let rel = parent.strip_prefix(&root).unwrap_or(parent);
        let dir = rel.to_string_lossy().into_owned();
        (!dir.is_empty()).then_some(dir)
    });
    if let Some(dir) = dir {
        let dir_x = text_x + name_w + 6.0;
        let dir_room = (text_x + room - dir_x).max(0.0);
        if dir_room > 16.0 {
            let dir = fit(frame, &dir, size, dir_room, false);
            ui_text_small(frame, app, dir_x, row, &dir, p.text_dim, clip);
        }
    }
    hits.push((grab, target));
}

/// 绘制树形提交详情中的「还有 N 个文件」行，点击打开整个提交的合并差异。
fn draw_detail_more_files_row(
    app: &App,
    frame: &mut Frame<'_>,
    slot: HistorySlot,
    (repo, commit_idx, rest): (Option<usize>, usize, usize),
    (row, grab, clip): (Rect, Rect, Rect),
    hits: &mut Vec<(Rect, CommitTarget)>,
) {
    let p = &*app.palette;
    let target = CommitTarget::History(
        slot,
        HistoryTarget::DetailAll {
            repo,
            commit: commit_idx,
        },
    );
    if app.pointer.hover == Hover::Commit(target) {
        let shade = Rect::new(row.x, row.y + 1.0, row.w, row.h - 2.0);
        frame.rect_clipped(shade, RADIUS_ROW, p.hover, clip);
    }
    let x = draw_detail_guides(app, frame, row, repo.is_some(), clip) + 8.0;
    let text = t!("git-peek-more-files", count = rest);
    ui_text_small(frame, app, x, row, &text, p.text_muted, clip);
    hits.push((grab, target));
}

/// 绘制树形提交详情中的状态提示行（加载中 / 读取失败 / 无改动文件）。
fn draw_detail_status_row(
    app: &App,
    frame: &mut Frame<'_>,
    slot: HistorySlot,
    (repo, commit_idx, failed): (Option<usize>, usize, bool),
    (row, clip): (Rect, Rect),
) {
    let Some((_, commit)) = app.history_detail_commit(slot, repo, commit_idx) else {
        return;
    };
    let p = &*app.palette;
    let x = draw_detail_guides(app, frame, row, repo.is_some(), clip);
    let text = if failed {
        t!("git-history-card-failed")
    } else if matches!(
        app.history_card_by_oid(&commit.oid),
        Some(crate::app::CardState::Ready(_))
    ) {
        t!("git-peek-no-files")
    } else {
        t!("git-log-details-loading-files")
    };
    ui_text_small(frame, app, x, row, text, p.text_dim, clip);
}

/// 绘制多仓库提交历史树中的一个仓库节点行：折叠箭头、文件夹图标、仓库名和所在分支，悬停时
/// 右端显示「在日志中显示」按钮。
fn draw_history_repo_row(
    app: &App,
    frame: &mut Frame<'_>,
    slot: HistorySlot,
    repo: usize,
    (row, grab, rows_clip): (Rect, Rect, Rect),
    hits: &mut Vec<(Rect, CommitTarget)>,
) {
    let p = &*app.palette;
    let target = CommitTarget::History(slot, HistoryTarget::Repo(repo));
    let log_target = CommitTarget::History(slot, HistoryTarget::RepoLog(repo));
    let hovered = matches!(
        app.pointer.hover,
        Hover::Commit(t) if t == target || t == log_target
    );
    if hovered {
        let shade = Rect::new(row.x, row.y + 1.0, row.w, row.h - 2.0);
        frame.rect_clipped(shade, RADIUS_ROW, p.hover, rows_clip);
    }
    let cy = row.y + row.h / 2.0;
    let open = !app.history_repo_folded(repo);
    let turned = f32::from(u8::from(open)) * FRAC_PI_2;
    icons::chevron_turned(
        frame,
        (row.x + ARROW, cy),
        6.0,
        turned,
        p.text_dim,
        rows_clip,
    );

    let button = hovered.then(|| end_slot(row));
    let right = button.map_or(row.right() - END_PAD, |b| b.x - 4.0);
    let content_clip =
        rows_clip.intersect(Rect::new(row.x, row.y, (right - row.x).max(0.0), row.h));

    let root = app.git.repositories.get(repo);
    let is_current = root.is_some_and(|r| app.git.root.as_ref() == Some(r));
    let worktree = root.is_some_and(|r| app.is_linked_worktree(r));
    let icon_x = row.x + ARROW + ICON;
    let icon_color = if is_current { p.accent } else { p.text_muted };
    if worktree {
        icons::worktree_small(frame, (icon_x + 6.0, cy), icon_color, content_clip);
    } else {
        icons::folder_small(frame, (icon_x + 6.0, cy), icon_color, content_clip);
    }
    let name_x = icon_x + 6.0 + ICON;
    let name = app.git_repository_name(repo);
    let mut end = ui_text(frame, app, name_x, row, &name, p.text, content_clip);
    if worktree {
        end = draw_worktree_badge(app, frame, end, row, false, content_clip);
    }

    if let Some(head) = root.and_then(|r| app.place_state(r).head) {
        let branch_x = end + 12.0;
        icons::branch_small(frame, (branch_x, cy), p.text_dim, content_clip);
        ui_text_small(
            frame,
            app,
            branch_x + 8.0,
            row,
            &head,
            p.text_dim,
            content_clip,
        );
    }

    if let Some(button) = button {
        let on = app.pointer.hover == Hover::Commit(log_target);
        draw_button(frame, p, button, rows_clip, on, false);
        let color = if on { p.text } else { p.text_muted };
        icons::history(frame, center(button), color, rows_clip);
        hits.push((button.intersect(rows_clip), log_target));
    }
    hits.push((grab, target));
}

/// 组内的行上下有内容未露出时，在 `rows` 的上沿、下沿画渐隐，表明可以滚动。
fn draw_history_fades(app: &App, frame: &mut Frame<'_>, slot: HistorySlot, rows: Rect) {
    use crate::view::workspace::top_bar::TAB_FADE;
    let height = TAB_FADE.min(rows.h / 2.0);
    if height <= 0.0 {
        return;
    }
    let history = app.git.commit.histories.get(slot);
    let scroll = history.drawer.scroll;
    let below = app.history_max_scroll(slot) - scroll;
    let color = app.palette.sidebar_bg;
    frame.within(rows, |frame| {
        let top = Rect::new(rows.x, rows.y, rows.w, height);
        let strength = (scroll / TAB_FADE).min(1.0);
        if strength > 0.0 {
            frame.with_opacity(strength, |frame| fade_down(app, frame, top, color));
        }
        let bottom = Rect::new(rows.x, rows.bottom() - height, rows.w, height);
        let strength = (below / TAB_FADE).min(1.0);
        if strength > 0.0 {
            frame.with_opacity(strength, |frame| fade_up(app, frame, bottom, color));
        }
    });
}

/// 绘制一个提交的一行：提交图、说明和引用徽章，右端是时间和推送、拉取标记。
///
/// `cells` 是提交图的左边、说明的左边、是否为标记留出一列，以及现在的 Unix 秒；`fill` 是行的
/// 底色（选中、悬停时），提交图中淡化的线与它混色。
fn draw_commit_row(
    app: &App,
    frame: &mut Frame<'_>,
    (row, (graph_x, text_x, marks, now)): (Rect, (f32, f32, bool, i64)),
    (recent, i): (&Recent, usize),
    (style, fill): (GraphStyle, Option<Color>),
    clip: Rect,
) {
    let p = &*app.palette;
    let commit = &recent.commits[i];
    let side = recent.sides.get(i).copied().unwrap_or(Side::Both);
    if let Some(graph) = recent.graph.get(i) {
        let mut ignored = Vec::new();
        let at = (style, graph_x, row.y, fill);
        draw_graph_row(
            app,
            frame,
            (graph, None, &[]),
            (commit, i),
            at,
            clip,
            &mut ignored,
        );
    }
    let mut right = row.right() - END_PAD;
    if marks {
        let cx = right - 2.0 - MARK_ICON / 2.0;
        let cy = row.y + row.h / 2.0;
        match side {
            Side::Outgoing => icons::push_small(frame, (cx, cy), p.accent, clip),
            Side::Incoming => icons::pull_small(frame, (cx, cy), p.text_muted, clip),
            Side::Both => {}
        }
        right -= MARK_ROOM;
    }
    let size = app.fonts.ui_small;
    if right - text_x >= TIME_MIN_ROOM {
        let time = display_local(&commit.local, commit.time, now);
        let w = frame.measure(Font::ui(size), &time);
        ui_text_small(frame, app, right - w, row, &time, p.text_dim, clip);
        right -= w + TIME_GAP;
    }
    let room = (right - text_x).max(0.0);
    let compact_remote = app.git.remotes.len() <= 1;
    let fitted = fit_badges(
        app,
        frame,
        &badges(p, commit, compact_remote),
        room * HISTORY_BADGE_SHARE,
    );
    let badges_w = badges_width(app, frame, &fitted);
    let gap = if fitted.is_empty() { 0.0 } else { BADGE_GAP };
    let subject_room = (room - badges_w - gap).max(0.0);
    let subject = fit(frame, &commit.subject, app.fonts.ui, subject_room, false);
    // 尚未拉取的提交还不在工作区中，合并提交只是汇合：两者的说明都用次要色。
    let quiet = side == Side::Incoming || commit.parents.len() > 1;
    let color = if quiet { p.text_muted } else { p.text };
    let area = clip.intersect(Rect::new(text_x, row.y, subject_room, row.h));
    let end = label(
        frame,
        app,
        app.fonts.ui,
        (text_x, row),
        &subject,
        color,
        area,
    );
    if !fitted.is_empty() {
        draw_badges(app, frame, (end + gap, row), &fitted, clip);
    }
}

/// 详情卡片的宽度（逻辑像素）。取自调参：一行约 28 个汉字，说明的段落不至于折得过碎。
const CARD_W: f32 = 380.0;
/// 详情卡片的内边距（逻辑像素）。取自调参：与悬停提示的留白相近，卡片显得紧凑。
const CARD_PAD: f32 = 10.0;
/// 详情卡片中一行文字的高度（逻辑像素），与悬停提示相同。
const CARD_LINE: f32 = 18.0;
/// 详情卡片中首行与说明之间、分隔线上下的留白（逻辑像素）。
const CARD_GAP: f32 = 6.0;
/// 详情卡片与侧栏边缘的距离（逻辑像素）。
const CARD_OFFSET: f32 = 6.0;
/// 说明最多显示的行数（行），更长时截断；完整的说明在日志中查看。取自调参：常见的说明不截断，
/// 卡片不超过侧栏高度的一半。
const CARD_MESSAGE_LINES: usize = 12;

/// 绘制鼠标停在 `slot` 面板中指定提交目标（单仓库 `Commit` 或多仓库 `RepoCommit`）上时的详情卡片：
/// 首行是作者、时间和短提交号，之后是完整的说明，分隔线下是改动的统计。
///
/// 卡片放在侧栏旁（右侧放不下时在左侧），首行与该行对齐，不超出窗口；宽度随内容、不超过
/// [`CARD_W`]。说明的首段用正文色，其余段落用次要色。说明和统计尚未读取完时先写说明的首行。
pub(in crate::view) fn draw_history_card(
    app: &App,
    frame: &mut Frame<'_>,
    slot: HistorySlot,
    history_target: HistoryTarget,
    opacity: f32,
) {
    let Some((_, commit, _)) = app.history_commit_target(slot, history_target) else {
        return;
    };
    let target = CommitTarget::History(slot, history_target);
    let Some(&(row, _)) = app.hits.commit.iter().find(|(_, t)| *t == target) else {
        return;
    };
    let p = &*app.palette;
    let size = app.fonts.ui_small;
    let window = app.layout.window;
    let room = CARD_W.min(window.w - 8.0) - 2.0 * CARD_PAD;
    let state = app.history_card(slot, history_target);
    let card = match state {
        Some(crate::app::CardState::Ready(card)) => Some(card),
        _ => None,
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    // 作者，相对时间（本机时间）；较早的提交只写本机时间。
    let relative = display_local(&commit.local, commit.time, now);
    let time = match relative == commit.local {
        true => relative,
        false => t!(
            "git-history-card-time",
            relative = relative,
            absolute = commit.local.as_str()
        ),
    };
    let byline = t!("git-history-card-byline", time = time);
    let message = card.map_or(commit.subject.as_str(), |c| c.message.trim_end());
    let lines = card_lines(frame, size, message, room);
    let stats = card_stats(app, state);
    let short = crate::app::git::log::short(&commit.oid);
    // 提交号是标识符，用等宽字体，与日志和对话框里的提交号一致。
    let short_w = frame.measure(Font::mono(size), short);
    let mut measure = |text: &str| frame.measure(Font::ui(size), text);
    let header = measure(&commit.author) + measure(&byline) + 2.0 * CARD_GAP + short_w;
    let stats_w = stats.iter().map(|(text, _)| measure(text)).sum::<f32>()
        + STATS_GAP * stats.len().saturating_sub(1) as f32;
    let mut content = header.max(stats_w);
    for line in &lines {
        content = content.max(measure(line));
    }
    let width = content.min(room) + 2.0 * CARD_PAD;
    // 段落之间的空行只占半行。
    let line_h = |text: &str| {
        if text.is_empty() {
            CARD_LINE / 2.0
        } else {
            CARD_LINE
        }
    };
    let message_h: f32 = lines.iter().map(|line| line_h(line)).sum();
    let height = 2.0 * CARD_PAD + 2.0 * CARD_LINE + message_h + 3.0 * CARD_GAP + 1.0;
    let sidebar = app.layout.sidebar;
    let x = match sidebar.right() + CARD_OFFSET + width <= window.right() - 4.0 {
        true => sidebar.right() + CARD_OFFSET,
        false => sidebar.x - CARD_OFFSET - width,
    };
    // 换到另一个提交时从原来的行滑过来。
    let slide = (app.git.commit.histories.get(slot).card_slide)
        .map_or(0.0, |(offset, clock)| offset * (1.0 - clock.progress()));
    let y = row.y + row.h / 2.0 - CARD_PAD - CARD_LINE / 2.0 + slide;
    let bottom = (window.bottom() - height - 4.0).max(4.0);
    let rect = Rect::new(x.max(4.0), y.clamp(4.0, bottom), width, height);
    frame.with_opacity(opacity, |frame| {
        crate::view::draw_card(frame, p, rect, RADIUS_POPUP, p.popup_bg);
        let left = rect.x + CARD_PAD;
        let inner = width - 2.0 * CARD_PAD;
        let mut y = rect.y + CARD_PAD;
        let line = |y: f32, h: f32| Rect::new(rect.x, y, rect.w, h);
        let x = ui_text_small(
            frame,
            app,
            left,
            line(y, CARD_LINE),
            &commit.author,
            p.text,
            rect,
        );
        ui_text_small(
            frame,
            app,
            x,
            line(y, CARD_LINE),
            &byline,
            p.text_muted,
            rect,
        );
        let at = rect.right() - CARD_PAD - short_w;
        mono_label(
            frame,
            app,
            size,
            (at, line(y, CARD_LINE)),
            short,
            p.text_muted,
            rect,
        );
        y += CARD_LINE + CARD_GAP;
        // 首段（说明的标题）用正文色，空行之后的段落用次要色。
        let mut color = p.text;
        for text in &lines {
            if text.is_empty() {
                color = p.text_muted;
            }
            let h = line_h(text);
            ui_text_small(frame, app, left, line(y, h), text, color, rect);
            y += h;
        }
        y += CARD_GAP;
        frame.rect_clipped(Rect::new(left, y, inner, 1.0), 0.0, p.separator, rect);
        y += 1.0 + CARD_GAP;
        let mut x = left;
        for (text, color) in &stats {
            x = ui_text_small(frame, app, x, line(y, CARD_LINE), text, *color, rect) + STATS_GAP;
        }
    });
}

/// 详情卡片中改动统计各项之间的距离（逻辑像素）。
const STATS_GAP: f32 = 8.0;

/// 把说明 `message` 按宽度 `room`（逻辑像素）折行；超过 [`CARD_MESSAGE_LINES`] 行时截断，
/// 最后一行末尾加省略号。空行保留，分开段落。
fn card_lines<'a>(
    frame: &mut Frame<'_>,
    size: f32,
    message: &'a str,
    room: f32,
) -> Vec<Cow<'a, str>> {
    let mut lines: Vec<Cow<'a, str>> = Vec::new();
    for paragraph in message.lines() {
        let measure = |text: &str| frame.measure(Font::ui(size), text);
        let wrapped = winc_layout::wrap_text(paragraph, room, measure);
        match wrapped.is_empty() {
            true => lines.push(Cow::Borrowed("")),
            false => lines.extend(wrapped.into_iter().map(Cow::Borrowed)),
        }
    }
    if lines.len() > CARD_MESSAGE_LINES {
        lines.truncate(CARD_MESSAGE_LINES);
        let last = lines.pop().unwrap_or_default();
        lines.push(Cow::Owned(format!("{last}…")));
    }
    lines
}

/// 返回详情卡片中改动统计的各段文字和颜色：文件数，之后是增加和删除的行数，后两项用差异的
/// 颜色；尚未读取完时是「正在读取」，读取失败时写明。
fn card_stats(app: &App, state: Option<&crate::app::CardState>) -> Vec<(String, Color)> {
    use crate::app::CardState;
    let p = &*app.palette;
    let card = match state {
        Some(CardState::Ready(card)) => card,
        Some(CardState::Failed) => {
            return vec![(t!("git-history-card-failed").to_owned(), p.text_muted)];
        }
        _ => {
            let text = t!("git-log-details-loading-files").to_owned();
            return vec![(text, p.text_muted)];
        }
    };
    vec![
        (
            t!("git-history-card-files", count = card.files.len()),
            p.text_muted,
        ),
        (
            t!("git-history-card-added", count = card.added),
            p.git_added,
        ),
        (
            t!("git-history-card-removed", count = card.removed),
            p.git_deleted,
        ),
    ]
}
