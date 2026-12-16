//! 编辑区分栏预览与终端面板的布局。

use super::*;

impl App {
    /// 分栏预览：编辑区按 [`App::split_position`] 左右或上下分开，一边是行号栏和文字，另一边
    /// 画预览，中间一道分隔线。
    ///
    /// 在前的一边（左边或上边）占的比例按 `split_share`（默认各占一半），两边都至少留
    /// `SPLIT_MIN`。编辑区太窄（上下分栏时太矮）、两边都放不下 `SPLIT_MIN` 时不分，只显示源代码。
    pub(super) fn place_split(&mut self) {
        let fits = self.preview_fits(self.layout.editor);
        // 分隔线两侧各放宽的可拖动范围（逻辑像素，取自调参）。
        const GRIP: f32 = 4.0;
        let share = self.preview.split_share.unwrap_or(0.5);
        let position = self.split_position();
        let split = self.display_mode();
        let l = &mut self.layout;
        l.split = Rect::default();
        l.split_divider = Rect::default();

        let total = if position.vertical() {
            l.editor.h
        } else {
            l.editor.w
        };
        if split != Some(winc_editor::PreviewMode::Split) || !fits {
            return;
        }
        let first = (total * share).round().clamp(SPLIT_MIN, total - SPLIT_MIN);
        let e = l.editor;
        if position.vertical() {
            l.split_divider = Rect::new(e.x, e.y + first - GRIP, e.w, 2.0 * GRIP + 1.0);
            place_split_rows(l, position.preview_first(), first);
        } else {
            l.split_divider = Rect::new(e.x + first - GRIP, e.y, 2.0 * GRIP + 1.0, e.h);
            place_split_columns(l, position.preview_first(), first);
        }
    }

    /// 终端面板开着时从编辑区划出空间：先从右边切出整个一栏，再从剩下的编辑区卡片下面切出
    /// 一张卡片。两张卡片之间留间距，右侧间距可左右拖动改宽度，下方间距可上下拖动改高度。
    ///
    /// 窗口放不下最小尺寸时，面板不显示。动画里面板只露出一部分，这时间距不能拖。最大化时两种
    /// 位置相同：面板铺满编辑区一栏（连同顶栏那一行），编辑区和另一侧面板不占地方，见
    /// [`Self::place_full_terminal`]。
    pub(super) fn place_terminal(&mut self) {
        use terminal::Dock;
        let l = &self.layout;
        let column = Rect::new(
            l.top_bar.x,
            l.top_bar.y,
            l.top_bar.w,
            l.editor.bottom() - l.top_bar.y,
        );
        self.layout.column = Rect::default();
        let right = if self.terminal_right() {
            Dock::Primary
        } else {
            Dock::Other
        };
        for dock in [right, right.opposite()] {
            let (shown, on_right) = self.dock_shown(dock);
            let full = self.terminal.fullscreen_dock();
            let (card, divider) = if shown > 0.0 && full.is_none_or(|full| full == dock) {
                self.layout.column = column;
                self.place_terminal_dock(column, shown, on_right, self.terminal.dock(dock).fill())
            } else {
                (Rect::default(), Rect::default())
            };
            match dock {
                Dock::Primary => {
                    self.layout.terminal = card;
                    self.layout.terminal_divider = divider;
                }
                Dock::Other => {
                    self.layout.other_terminal = card;
                    self.layout.other_terminal_divider = divider;
                }
            }
        }
    }

    /// 按露出比例和最大化进度划出面板的卡片与可拖动的间距。
    fn place_terminal_dock(
        &mut self,
        column: Rect,
        shown: f32,
        right: bool,
        full: f32,
    ) -> (Rect, Rect) {
        if full >= 1.0 {
            return (
                self.place_full_terminal(column, shown, right),
                Rect::default(),
            );
        }
        let l = &mut self.layout;
        let gap = if shown < 1.0 { 0.0 } else { ISLAND_GAP };
        let (card, divider) = if right {
            let room = l.editor.w - terminal::EDITOR_MIN_WIDTH - ISLAND_GAP;
            if room < terminal::MIN_WIDTH {
                return (Rect::default(), Rect::default());
            }
            let w = match self.terminal.width {
                w if w > 0.0 => w,
                _ => terminal::DEFAULT_WIDTH,
            };
            let w = w.clamp(terminal::MIN_WIDTH, room);
            let shrink = ((w + ISLAND_GAP) * shown).round();
            for rect in [&mut l.top_bar, &mut l.tabs, &mut l.editor, &mut l.text] {
                rect.w = (rect.w - shrink).max(0.0);
            }
            // 查找条贴着编辑区右边。
            l.search.x -= shrink;
            let top = l.top_bar.y;
            let h = l.editor.bottom() - top;
            (
                Rect::new(l.editor.right() + ISLAND_GAP, top, w, h),
                Rect::new(l.editor.right(), top, gap, h),
            )
        } else {
            let room = l.editor.h - terminal::EDITOR_MIN - ISLAND_GAP;
            if room < terminal::MIN_HEIGHT {
                return (Rect::default(), Rect::default());
            }
            let h = match self.terminal.height {
                h if h > 0.0 => h,
                _ => terminal::DEFAULT_HEIGHT,
            };
            let h = h.clamp(terminal::MIN_HEIGHT, room);
            let shrink = ((h + ISLAND_GAP) * shown).round();
            for rect in [&mut l.editor, &mut l.gutter, &mut l.text] {
                rect.h = (rect.h - shrink).max(0.0);
            }
            (
                Rect::new(l.editor.x, l.editor.bottom() + ISLAND_GAP, l.editor.w, h),
                Rect::new(l.editor.x, l.editor.bottom(), l.editor.w, gap),
            )
        };
        // 最大化、还原途中：编辑区按平常的大小排好不动，面板在平常的位置和整栏之间伸缩，
        // 盖在编辑区上面；途中分隔条不能拖。
        if full > 0.0 {
            let mix = |a: f32, b: f32| (a + (b - a) * full).round();
            let card = Rect::new(
                mix(card.x, column.x),
                mix(card.y, column.y),
                mix(card.w, column.w),
                mix(card.h, column.h),
            );
            (card, Rect::default())
        } else {
            (card, divider)
        }
    }

    /// 最大化的面板：铺满编辑区一栏 `column`，编辑区、标签栏都不占地方；⌘P 面板仍在这一栏
    /// 中间，浮在面板上。
    ///
    /// 打开、收起的动画里面板整个从窗口边上滑进滑出（下面的滑到状态栏后面，右边的滑出窗口），
    /// 这时编辑区仍然显示在它后面。
    fn place_full_terminal(&mut self, column: Rect, shown: f32, right: bool) -> Rect {
        let l = &mut self.layout;
        let slide = 1.0 - shown;
        let card = if right {
            let dx = ((column.w + ISLAND_GAP) * slide).round();
            Rect::new(column.x + dx, column.y, column.w, column.h)
        } else {
            let dy = ((column.h + ISLAND_GAP) * slide).round();
            Rect::new(column.x, column.y + dy, column.w, column.h)
        };
        if shown < 1.0 {
            return card;
        }
        for rect in [
            &mut l.top_bar,
            &mut l.tabs,
            &mut l.editor,
            &mut l.gutter,
            &mut l.text,
        ] {
            rect.w = 0.0;
        }
        l.search = Rect::default();
        card
    }
}
