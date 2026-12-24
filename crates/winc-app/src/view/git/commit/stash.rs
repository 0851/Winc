//! 贮藏列表及其中目录/文件行的绘制，支持树形与列表显示切换、组内滚动与批量删除。

use super::*;

/// 储藏面板中仓库分节下各行的缩进层数：多仓库时仓库标题在最外层，储藏缩进一层，文件树再按
/// 目录的层数继续缩进；单仓库没有仓库标题，不额外缩进。
fn stash_base(app: &App) -> usize {
    usize::from(app.stash_shows_repos())
}

/// 仓库标题行折叠箭头的中心横坐标（逻辑像素）：最外层，与「储藏」标题的箭头同列。
fn stash_repo_arrow_x(row_x: f32) -> f32 {
    row_x + ARROW
}

/// 储藏行折叠箭头的中心横坐标（逻辑像素）：单仓库时与「储藏」标题的箭头同列，多仓库时在
/// 仓库标题下缩进一层，与提交历史里另一个仓库的提交同列。
fn stash_row_arrow_x(row_x: f32, base: usize) -> f32 {
    row_x + ARROW + base as f32 * INDENT
}

/// 储藏文件树中第 `depth` 层目录箭头的中心横坐标（逻辑像素）：第 0 层在储藏名右移 4 处，
/// 每深一层缩进 `INDENT`，缩进参考线与目录箭头同列；多仓库时整体再缩进 `base` 层。
fn stash_tree_arrow_x(row_x: f32, depth: usize, base: usize) -> f32 {
    row_x + STASH_TITLE + 4.0 + (depth + base) as f32 * INDENT
}

/// 储藏文件树中第 `depth` 层目录图标（及对齐的文件图标区域）左边缘的横坐标（逻辑像素）。
fn stash_tree_icon_x(row_x: f32, depth: usize, base: usize) -> f32 {
    stash_tree_arrow_x(row_x, depth, base) + 8.0
}

/// 多仓库时在仓库标题下面各行的仓库这一层画一条缩进参考线，与仓库标题的折叠箭头同列；
/// 单仓库没有仓库标题，不画。
fn draw_stash_repo_guide(app: &App, frame: &mut Frame<'_>, row: Rect, clip: Rect) {
    if !app.stash_shows_repos() {
        return;
    }
    let x = stash_repo_arrow_x(row.x).round();
    frame.rect_clipped(
        Rect::new(x, row.y, 1.0, row.h),
        0.0,
        app.palette.indent_guide,
        clip,
    );
}

/// 绘制改动列表下面的储藏一组：上沿一条分隔线和拖动抓手；标题是箭头、「储藏」、树形/列表切换和
/// 数量（悬停时换成树形/列表切换与批量删除）；展开时列出全部储藏，正在查看的那条下面完整列出
/// 改动的文件（支持树形目录折叠和平铺列表），内容超出高度时在组内滚动并绘制上下渐隐。
pub(super) fn draw_stashes(
    app: &App,
    frame: &mut Frame<'_>,
    parts: &CommitParts,
    hits: &mut Vec<(Rect, CommitTarget)>,
) {
    let Some(area) = parts.stashes else {
        return;
    };
    let p = &*app.palette;
    let clip = app.layout.sidebar.intersect(area);
    let active_divider = app.commit_drawer_divider_active(crate::app::CommitDrawer::Stashes);
    frame.rect_clipped(
        Rect::new(
            area.x,
            area.y,
            area.w,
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
    // 顶部居中拖动抓手：提示用户可上下拖动调整储藏面板高度（双击恢复自动高度）。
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

    let size = app.fonts.ui_small;
    let band = |y: f32| Rect::new(area.x + 8.0, y, area.w - 16.0, COMMIT_ROW);
    let shade = |band: Rect| Rect::new(band.x, band.y + 1.0, band.w, band.h - 2.0);

    // 标题：和改动列表的组标题一样，小一号的次要色字，右端写数量的徽标；展开或悬停时显示树形/列表切换。
    let head = band(area.y + crate::app::DRAWER_TOP);
    let on_title = matches!(
        app.pointer.hover,
        Hover::Commit(
            CommitTarget::Stashes | CommitTarget::StashLayout | CommitTarget::StashDropAll
        )
    );
    if on_title {
        frame.rect_clipped(shade(head), RADIUS_ROW, p.hover, clip);
    }
    let cy = head.y + head.h / 2.0;
    let turned = app.stash_chevron() * FRAC_PI_2;
    icons::chevron_turned(frame, (head.x + ARROW, cy), 6.0, turned, p.text_dim, clip);
    let title = t!("git-stash-group");
    label(
        frame,
        app,
        size,
        (head.x + STASH_TITLE, head),
        title,
        p.text_muted,
        clip,
    );
    let flat = app.stash_files_flat();
    let multi = app.stash_shows_repos();
    let base = usize::from(multi);
    let total = app.stash_total_count();
    let count = total.to_string();
    let slot = end_slot(head);
    let tail = count_tail(app, frame, &count);
    let layout_right = slot.x.min(head.right() - END_PAD - tail) - 2.0;
    let layout = Rect::new(layout_right - ACTION, slot.y, ACTION, ACTION);
    if on_title && !multi && !app.git.stashes.is_empty() {
        let drop = slot;
        let enabled = app.git.branch.running.is_none();
        let on = enabled && app.pointer.hover == Hover::Commit(CommitTarget::StashDropAll);
        draw_button(frame, p, drop, clip, on, false);
        let color = match (enabled, on) {
            (_, true) => p.text,
            (true, false) => p.text_muted,
            (false, false) => p.text_dim,
        };
        icons::trash(frame, center(drop), color, clip);
        hits.push((drop.intersect(clip), CommitTarget::StashDropAll));

        draw_stash_layout_button(app, frame, layout, flat, false, clip, hits);
    } else {
        draw_count_pill(app, frame, head, &count, clip);
        if (app.git.commit.stashes.open || on_title) && total > 0 {
            draw_stash_layout_button(app, frame, layout, flat, !on_title, clip, hits);
        }
    }
    hits.push((head, CommitTarget::Stashes));

    // 展开、收起的途中各行跟着标题移动，露出多少由一组的范围裁掉；这时行还没停稳，不响应点击。
    let moving = app.git.commit.stashes.motion.is_some();
    if !app.git.commit.stashes.open && !moving {
        return;
    }
    let mut still = Vec::new();
    let hits = if moving { &mut still } else { hits };

    let Some(rows) = crate::app::drawer_rows_area(area) else {
        return;
    };
    let rows_clip = clip.intersect(rows);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let listed = app.listed_peek();
    let scroll = app.git.commit.stashes.scroll;
    for (n, line) in app.stash_lines().into_iter().enumerate() {
        let row = band(rows.y + n as f32 * COMMIT_ROW - scroll);
        if row.bottom() <= rows_clip.y || row.y >= rows_clip.bottom() {
            continue;
        }
        let hit_row = row.intersect(rows_clip);
        let (stash, root, row_target, apply_target, menu_target) = match line {
            StashLine::Repo { repo, open, count } => {
                draw_stash_repo_row(app, frame, (row, repo, open, count), rows_clip, hits);
                continue;
            }
            StashLine::Dir {
                label, depth, open, ..
            } => {
                let hovered = app.pointer.hover == Hover::Commit(CommitTarget::StashDir(n));
                draw_stash_dir(app, frame, (row, &label, depth, open), hovered, rows_clip);
                hits.push((hit_row, CommitTarget::StashDir(n)));
                continue;
            }
            StashLine::File { index: at, depth } => {
                if let Some(view) = listed {
                    let hovered = app.pointer.hover == Hover::Commit(CommitTarget::StashFile(at));
                    draw_peek_file(app, frame, (row, depth, flat), view, at, hovered, rows_clip);
                    hits.push((hit_row, CommitTarget::StashFile(at)));
                }
                continue;
            }
            StashLine::Stash(i) => {
                let Some(stash) = app.git.stashes.get(i) else {
                    continue;
                };
                (
                    stash,
                    app.stash_repo_root(None),
                    CommitTarget::Stash(i),
                    CommitTarget::StashApply(i),
                    CommitTarget::StashMenu(i),
                )
            }
            StashLine::OtherStash { repo, index } => {
                let Some(stash) = app.other_stash(repo, index) else {
                    continue;
                };
                (
                    stash,
                    app.stash_repo_root(Some(repo)),
                    CommitTarget::OtherStash(repo, index),
                    CommitTarget::OtherStashApply(repo, index),
                    CommitTarget::OtherStashMenu(repo, index),
                )
            }
        };
        let hovered = matches!(
            app.pointer.hover,
            Hover::Commit(t) if t == row_target || t == apply_target || t == menu_target
        );
        let selected = app.viewing_peek_in(root, &stash.oid);
        if let Some(color) = row_color(p, selected, false, hovered) {
            frame.rect_clipped(shade(row), RADIUS_ROW, color, rows_clip);
        }
        draw_stash_repo_guide(app, frame, row, rows_clip);
        let expanded =
            listed.is_some_and(|view| view.oid == stash.oid && app.stash_peek_root(view) == root);
        let turned = f32::from(u8::from(expanded)) * FRAC_PI_2;
        icons::chevron_turned(
            frame,
            (stash_row_arrow_x(row.x, base), row.y + row.h / 2.0),
            5.0,
            turned,
            p.text_dim,
            rows_clip,
        );
        // 右端：平时是分支和时间，悬停时换成「应用」和「⋯」。
        let mut right = row.right() - END_PAD;
        if hovered {
            let more = end_slot(row);
            let on = app.pointer.hover == Hover::Commit(menu_target);
            draw_button(frame, p, more, rows_clip, on, false);
            let color = if on { p.text } else { p.text_muted };
            icons::more(frame, center(more), color, rows_clip);
            hits.push((more.intersect(rows_clip), menu_target));
            let text = t!("git-stash-apply");
            let w = frame.measure(Font::ui(size), text) + 2.0 * STASH_APPLY_PAD;
            let apply = Rect::new(more.x - BUTTON_GAP - w, more.y, w, more.h);
            let on = app.pointer.hover == Hover::Commit(apply_target);
            draw_button(frame, p, apply, rows_clip, on, false);
            ui_text_small(
                frame,
                app,
                apply.x + STASH_APPLY_PAD,
                apply,
                text,
                p.accent,
                rows_clip,
            );
            hits.push((apply.intersect(rows_clip), apply_target));
            right = apply.x - 6.0;
        } else {
            let time = display_local(&stash.local, stash.time, now);
            let meta = match stash.branch() {
                Some(branch) => format!("{branch} · {time}"),
                None => time,
            };
            let room = (right - row.x - STASH_TITLE - base as f32 * INDENT) / 2.0;
            let meta = fit(frame, &meta, size, room.max(0.0), false);
            let w = frame.measure(Font::ui(size), &meta);
            ui_text_small(frame, app, right - w, row, &meta, p.text_dim, rows_clip);
            right -= w + 8.0;
        }
        let x = row.x + STASH_TITLE + base as f32 * INDENT;
        let name = crate::app::git::branch::stash_title(stash);
        let name = fit(frame, &name, app.fonts.ui, (right - x).max(0.0), false);
        let room = rows_clip.intersect(Rect::new(row.x, row.y, (right - row.x).max(0.0), row.h));
        label(frame, app, app.fonts.ui, (x, row), &name, p.text, room);
        hits.push((hit_row, row_target));
    }
    draw_stash_fades(app, frame, rows_clip);
}

/// 绘制多仓库储藏面板中一个仓库的标题行：折叠箭头、仓库图标与名称、该仓库的储藏数；悬停时
/// 右端换成删除这一仓库全部储藏的按钮。点击整行折叠或展开这一节。
fn draw_stash_repo_row(
    app: &App,
    frame: &mut Frame<'_>,
    (row, repo, open, count): (Rect, Option<usize>, bool, usize),
    clip: Rect,
    hits: &mut Vec<(Rect, CommitTarget)>,
) {
    let p = &*app.palette;
    let header = CommitTarget::StashRepo(repo);
    let drop = match repo {
        None => CommitTarget::StashDropAll,
        Some(i) => CommitTarget::OtherStashDropAll(i),
    };
    let can_drop = count > 0 && app.git.branch.running.is_none();
    let hovered = matches!(
        app.pointer.hover,
        Hover::Commit(t) if t == header || (can_drop && t == drop)
    );
    if hovered {
        let shade = Rect::new(row.x, row.y + 1.0, row.w, row.h - 2.0);
        frame.rect_clipped(shade, RADIUS_ROW, p.hover, clip);
    }
    let Some(root) = app.stash_repo_root(repo) else {
        return;
    };
    let cy = row.y + row.h / 2.0;
    let turned = f32::from(u8::from(open)) * FRAC_PI_2;
    icons::chevron_turned(
        frame,
        (stash_repo_arrow_x(row.x), cy),
        6.0,
        turned,
        p.text_dim,
        clip,
    );
    let icon_x = row.x + ARROW + ICON;
    let ink = if repo.is_none() {
        p.accent
    } else {
        p.text_muted
    };
    if app.is_linked_worktree(root) {
        icons::worktree_small(frame, (icon_x + 6.0, cy), ink, clip);
    } else {
        icons::folder_small(frame, (icon_x + 6.0, cy), ink, clip);
    }
    let name_x = icon_x + 6.0 + ICON;
    let name = match repo {
        Some(i) => app.git_repository_name(i),
        None => app.git_current_repository_name(),
    };
    let right = if hovered && can_drop {
        end_slot(row).x - 4.0
    } else {
        row.right() - END_PAD
    };
    let room = (right - name_x).max(0.0);
    let name = fit(frame, &name, app.fonts.ui, room, false);
    let area = clip.intersect(Rect::new(name_x, row.y, room, row.h));
    label(frame, app, app.fonts.ui, (name_x, row), &name, p.text, area);
    if hovered && can_drop {
        let slot = end_slot(row);
        let on = app.pointer.hover == Hover::Commit(drop);
        draw_button(frame, p, slot, clip, on, false);
        let color = if on { p.text } else { p.text_muted };
        icons::trash(frame, center(slot), color, clip);
        hits.push((slot.intersect(clip), drop));
    } else {
        draw_count_pill(app, frame, row, &count.to_string(), clip);
    }
    hits.push((row.intersect(clip), header));
}

/// 绘制储藏标题行右端的树形/列表显示切换按钮。
fn draw_stash_layout_button(
    app: &App,
    frame: &mut Frame<'_>,
    button: Rect,
    flat: bool,
    quiet: bool,
    clip: Rect,
    hits: &mut Vec<(Rect, CommitTarget)>,
) {
    let p = &*app.palette;
    let on = app.pointer.hover == Hover::Commit(CommitTarget::StashLayout);
    draw_button(frame, p, button, clip, on, false);
    let color = if on {
        p.text
    } else if quiet {
        p.text_dim
    } else {
        p.text_muted
    };
    let at = center(button);
    if flat {
        icons::tree_view(frame, at, color, clip);
    } else {
        icons::list_view(frame, at, color, clip);
    }
    hits.push((button.intersect(clip), CommitTarget::StashLayout));
}

/// 绘制储藏文件树上级各层的缩进参考线；多仓库时先在仓库这一层画一条，与仓库标题的箭头同列。
fn draw_stash_guides(app: &App, frame: &mut Frame<'_>, row: Rect, depth: usize, clip: Rect) {
    draw_stash_repo_guide(app, frame, row, clip);
    let base = stash_base(app);
    for level in 0..depth {
        let x = stash_tree_arrow_x(row.x, level, base).round();
        let guide = Rect::new(x, row.y, 1.0, row.h);
        frame.rect_clipped(guide, 0.0, app.palette.indent_guide, clip);
    }
}

/// 绘制储藏文件树中的一个目录行：上级缩进参考线、折叠箭头、文件夹图标与目录名。
fn draw_stash_dir(
    app: &App,
    frame: &mut Frame<'_>,
    (row, name, depth, open): (Rect, &str, usize, bool),
    hovered: bool,
    clip: Rect,
) {
    let p = &*app.palette;
    if hovered {
        let shade = Rect::new(row.x, row.y + 1.0, row.w, row.h - 2.0);
        frame.rect_clipped(shade, RADIUS_ROW, p.hover, clip);
    }
    draw_stash_guides(app, frame, row, depth, clip);
    let base = stash_base(app);
    let cy = row.y + row.h / 2.0;
    let arrow = stash_tree_arrow_x(row.x, depth, base);
    let turned = f32::from(u8::from(open)) * FRAC_PI_2;
    icons::chevron_turned(frame, (arrow, cy), 5.0, turned, p.text_dim, clip);
    let icon_x = stash_tree_icon_x(row.x, depth, base);
    icons::folder(frame, (icon_x, (cy - 6.0).round()), open, p.folder, clip);
    let text_x = icon_x + icons::FOLDER_WIDTH + LABEL_GAP;
    let right = row.right() - END_PAD;
    let room = (right - text_x).max(0.0);
    let shown = fit(frame, name, app.fonts.ui, room, true);
    let area = clip.intersect(Rect::new(text_x, row.y, room, row.h));
    label(
        frame,
        app,
        app.fonts.ui,
        (text_x, row),
        &shown,
        p.text,
        area,
    );
}

/// 绘制正在查看的储藏下面的一个文件：树形模式下按层级缩进并绘制参考线，平铺模式下在文件名后
/// 淡色写出相对仓库根目录的所在目录；右端是状态字母，正在查看的文件铺选中的底色。
pub(super) fn draw_peek_file(
    app: &App,
    frame: &mut Frame<'_>,
    (row, depth, flat): (Rect, usize, bool),
    view: &PeekView,
    at: usize,
    hovered: bool,
    clip: Rect,
) {
    let p = &*app.palette;
    let Some((file, ..)) = view.files.get(at) else {
        return;
    };
    let shade = Rect::new(row.x, row.y + 1.0, row.w, row.h - 2.0);
    if let Some(color) = row_color(p, at == view.at, false, hovered) {
        frame.rect_clipped(shade, RADIUS_ROW, color, clip);
    }
    if flat {
        draw_stash_repo_guide(app, frame, row, clip);
    } else {
        draw_stash_guides(app, frame, row, depth, clip);
    }
    let base = stash_base(app);
    let size = app.fonts.ui_small;
    let cy = row.y + row.h / 2.0;
    let name = winc_editor::display_name(&file.path).into_owned();
    let (icon_x, text_x) = if flat {
        let x = row.x + STASH_FILE + base as f32 * INDENT;
        (x, x + icons::FILE_WIDTH + 6.0)
    } else {
        let slot = stash_tree_icon_x(row.x, depth, base);
        let x = slot + (icons::FOLDER_WIDTH - icons::FILE_WIDTH) / 2.0;
        (x, slot + icons::FOLDER_WIDTH + LABEL_GAP)
    };
    draw_file_icon(frame, app, (icon_x, cy), &name, clip);
    let letter = file.change.letter().to_string();
    let letter_w = frame.measure(Font::ui(size), &letter);
    let right = row.right() - END_PAD;
    let ink = git_color(p, file.change);
    ui_text_small(frame, app, right - letter_w, row, &letter, ink, clip);
    let room = (right - letter_w - 8.0 - text_x).max(0.0);
    let name_w = frame.measure(Font::ui(app.fonts.ui), &name).min(room);
    let shown = fit(frame, &name, app.fonts.ui, room, false);
    let area = clip.intersect(Rect::new(text_x, row.y, room, row.h));
    label(frame, app, app.fonts.ui, (text_x, row), &shown, ink, area);
    if flat {
        // 平铺模式下所在目录相对仓库根目录写在文件名后面，放不下时截短。
        let dir = app.stash_peek_root(view).and_then(|root| {
            let parent = file.path.parent()?.strip_prefix(root).ok()?;
            let dir = parent.to_string_lossy().into_owned();
            (!dir.is_empty()).then_some(dir)
        });
        if let Some(dir) = dir {
            let dir_x = text_x + name_w + 6.0;
            let dir_room = (text_x + room - dir_x).max(0.0);
            let dir = fit(frame, &dir, size, dir_room, false);
            ui_text_small(frame, app, dir_x, row, &dir, p.text_dim, clip);
        }
    }
}

/// 组内的行上下有内容未露出时，在 `rows` 的上沿、下沿画渐隐，表明可以滚动。
fn draw_stash_fades(app: &App, frame: &mut Frame<'_>, rows: Rect) {
    use crate::view::workspace::top_bar::TAB_FADE;
    let height = TAB_FADE.min(rows.h / 2.0);
    if height <= 0.0 {
        return;
    }
    let scroll = app.git.commit.stashes.scroll;
    let below = app.stash_max_scroll() - scroll;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stash_rows_and_tree_indent_under_repository_sections() {
        let row_x = 8.0;
        let repo = stash_repo_arrow_x(row_x);
        // 单仓库：储藏行与「储藏」标题的箭头同列，文件树从下一层开始。
        assert_eq!(stash_row_arrow_x(row_x, 0), repo);
        let single_tree = stash_tree_arrow_x(row_x, 0, 0);
        assert!(single_tree > repo);
        assert!(single_tree < stash_tree_arrow_x(row_x, 1, 0));
        assert_eq!(
            stash_tree_arrow_x(row_x, 1, 0) - single_tree,
            INDENT,
            "目录每深一层缩进一层"
        );
        // 多仓库：储藏行在仓库标题下缩进一层，文件树整体再缩进一层，箭头与图标同步右移。
        let stash = stash_row_arrow_x(row_x, 1);
        assert_eq!(stash, repo + INDENT);
        let multi_tree = stash_tree_arrow_x(row_x, 0, 1);
        assert_eq!(multi_tree, single_tree + INDENT);
        assert!(multi_tree > stash);
        assert_eq!(stash_tree_icon_x(row_x, 0, 1), multi_tree + 8.0);
    }
}
