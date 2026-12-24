//! 提交视图底部可收起的一组行（储藏、工作树、历史面板）共用的状态：是否展开、拖动高度、滚动和
//! 高度过渡。
//!
//! 展开、收起的时长与文件树展开目录相同（`TREE_ANIMATION`）。

use super::*;
use crate::app::animation::Clock;

/// 一组的标题行离一组上沿的距离（逻辑像素）：上沿 1 像素的分隔线之下再留 [`STASH_GAP`]。
pub(crate) const DRAWER_TOP: f32 = 1.0 + STASH_GAP;
/// 一组收起时的高度（逻辑像素）：分隔线和标题一行，标题上下各留 [`STASH_GAP`]。
pub(crate) const DRAWER_CLOSED: f32 = DRAWER_TOP + COMMIT_ROW + STASH_GAP;
/// 一组展开时可拖动到的最小高度（逻辑像素）：标题行加上至少一行内容。
pub(crate) const DRAWER_MIN_OPEN: f32 = DRAWER_CLOSED + COMMIT_ROW;

/// 提交视图中支持拖动调整高度的区域。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CommitDrawer {
    /// 工作树一组。
    Worktrees,
    /// 储藏一组。
    Stashes,
    /// 历史面板：提交历史、文件历史或行历史。
    History(HistorySlot),
}

/// 一组的展开状态、用户拖动高度、滚动偏移和高度的过渡。
#[derive(Debug, Clone, Copy)]
pub(crate) struct Drawer {
    /// 是否展开。
    pub(crate) open: bool,
    /// 高度的过渡：起始高度（逻辑像素）和时钟；不在过渡中时为 `None`。
    pub(crate) motion: Option<(f32, Clock)>,
    /// 上一帧的终点高度（逻辑像素），见 [`Drawer::track`]。
    pub(crate) settled: f32,
    /// 用户拖动设定的总高度（逻辑像素，含标题行和上下留白）；未手动调整时为 `None`。
    pub(crate) custom_height: Option<f32>,
    /// 组内列表的竖直滚动偏移（逻辑像素）。
    pub(crate) scroll: f32,
}

impl Drawer {
    pub(crate) fn new(open: bool) -> Drawer {
        Drawer {
            open,
            motion: None,
            settled: 0.0,
            custom_height: None,
            scroll: 0.0,
        }
    }

    /// 返回终点高度为 `settled` 时当前的高度（逻辑像素），过渡中按时钟插值。
    pub(crate) fn height(&self, settled: f32) -> f32 {
        (self.motion).map_or(settled, |(from, clock)| clock.between(from, settled))
    }

    /// 返回标题上箭头的角度比例：0 朝右（收起），1 朝下（展开），随当前高度变化。
    ///
    /// `span` 是展开时标题下面各行的总高度（逻辑像素）。
    pub(crate) fn chevron(&self, settled: f32, span: f32) -> f32 {
        if span <= 0.0 {
            return 0.0;
        }
        ((self.height(settled) - DRAWER_CLOSED) / span).clamp(0.0, 1.0)
    }

    /// 终点高度变为 `settled` 时从当前高度开始过渡；`clock` 为 `None` 时直接到位。
    pub(crate) fn track(&mut self, settled: f32, clock: Option<Clock>) {
        let old = std::mem::replace(&mut self.settled, settled);
        if (settled - old).abs() < 0.5 {
            return;
        }
        if let Some(clock) = clock {
            let from = (self.motion).map_or(old, |(from, clock)| clock.between(from, old));
            self.motion = Some((from, clock));
        }
    }

    /// 收起或展开，从高度 `from` 开始过渡。调用后须把 `settled` 设为新的终点高度。
    pub(crate) fn toggle(&mut self, from: f32, clock: Option<Clock>) {
        self.open = !self.open;
        self.motion = clock.map(|clock| (from, clock));
    }
}

/// 返回区域 `area` 中标题行下方可用于绘制列表行的范围；空间不足时为 `None`。
pub(crate) fn drawer_rows_area(area: Rect) -> Option<Rect> {
    let top = area.y + DRAWER_TOP + COMMIT_ROW;
    let h = (area.bottom() - STASH_GAP - top).max(0.0);
    (h > 0.0).then(|| Rect::new(area.x, top, area.w, h))
}

impl App {
    /// 返回指定区域上沿的拖动命中条（上探 4 逻辑像素、下覆整个上沿留白直到标题行顶部）；
    /// 该区域未显示时为空。收起或高度过渡中也可直接拖动调整。
    pub(crate) fn commit_drawer_divider(&self, drawer: CommitDrawer) -> Rect {
        if !self.commit_shown() {
            return Rect::default();
        }
        let parts = self.commit_parts();
        let area = match drawer {
            CommitDrawer::Worktrees => parts.worktrees,
            CommitDrawer::Stashes => parts.stashes,
            CommitDrawer::History(slot) => parts.histories[slot.index()],
        };
        let Some(area) = area else {
            return Rect::default();
        };
        if area.w <= 0.0 || area.h <= 0.0 {
            return Rect::default();
        }
        Rect::new(area.x, area.y - 4.0, area.w, DRAWER_TOP + 4.0)
    }

    /// 返回指定区域的上沿分隔线当前是否处于悬停或拖动状态。
    pub(crate) fn commit_drawer_divider_active(&self, drawer: CommitDrawer) -> bool {
        matches!(
            self.pointer.drag,
            crate::app::Drag::CommitDrawerDivider { drawer: active, .. } if active == drawer
        ) || self.pointer.hover == crate::app::Hover::CommitDrawerDivider(drawer)
    }

    /// 返回窗口坐标 (`x`, `y`) 处命中的可拖动区域分隔线。
    ///
    /// 从下往上检查：相邻两组的交界线上优先调整下面的一组。
    pub(crate) fn commit_drawer_divider_at(&self, x: f32, y: f32) -> Option<CommitDrawer> {
        let drawers = [
            CommitDrawer::Stashes,
            CommitDrawer::Worktrees,
            CommitDrawer::History(HistorySlot::Lines),
            CommitDrawer::History(HistorySlot::File),
            CommitDrawer::History(HistorySlot::Branch),
        ];
        drawers
            .into_iter()
            .find(|&drawer| self.commit_drawer_divider(drawer).contains(x, y))
    }

    fn commit_drawer_mut(&mut self, drawer: CommitDrawer) -> &mut Drawer {
        match drawer {
            CommitDrawer::Worktrees => &mut self.git.commit.worktrees,
            CommitDrawer::Stashes => &mut self.git.commit.stashes,
            CommitDrawer::History(slot) => &mut self.git.commit.histories.get_mut(slot).drawer,
        }
    }

    /// 拖动指定区域的上沿分隔线：向上拖动增大高度，并确保相邻区域与改动列表保留可用空间。
    /// 收起状态下向上拖动超过阈值时自动展开。
    pub(in crate::app) fn drag_commit_drawer(
        &mut self,
        drawer: CommitDrawer,
        start: f32,
        size: f32,
        y: f32,
    ) {
        let max = self.commit_drawer_max_height(drawer);
        let wanted = size - (y - start);
        let was_open = match drawer {
            CommitDrawer::Worktrees => self.git.commit.worktrees.open,
            CommitDrawer::Stashes => self.git.commit.stashes.open,
            CommitDrawer::History(slot) => self.git.commit.histories.get(slot).drawer.open,
        };
        if !was_open {
            if wanted <= DRAWER_CLOSED + 4.0 {
                return;
            }
            if let CommitDrawer::History(slot) = drawer {
                self.git.commit.histories.get_mut(slot).folded_for_panel = false;
            }
            self.commit_drawer_mut(drawer).open = true;
        }
        let height = wanted.clamp(DRAWER_MIN_OPEN.min(max), max);
        let state = self.commit_drawer_mut(drawer);
        state.custom_height = Some(height);
        state.motion = None;
        state.settled = height;
        let max_scroll = match drawer {
            CommitDrawer::History(slot) => self.history_max_scroll(slot),
            CommitDrawer::Worktrees => self.worktree_max_scroll(),
            CommitDrawer::Stashes => self.stash_max_scroll(),
        };
        let state = self.commit_drawer_mut(drawer);
        state.scroll = state.scroll.clamp(0.0, max_scroll);
        self.git.commit.scroll = self.git.commit.scroll.min(self.commit_max_scroll());
        self.request_redraw();
    }

    /// 双击指定区域的上沿分隔线：恢复自动高度。
    pub(in crate::app) fn reset_commit_drawer_height(&mut self, drawer: CommitDrawer) {
        let clock = self.clock(crate::app::animation::TREE_ANIMATION);
        let from = match drawer {
            CommitDrawer::History(slot) => self.history_section_height(slot),
            CommitDrawer::Worktrees => self.worktree_section_height(),
            CommitDrawer::Stashes => self.stash_section_height(),
        };
        let state = self.commit_drawer_mut(drawer);
        state.custom_height = None;
        state.scroll = 0.0;
        let settled = match drawer {
            CommitDrawer::History(slot) => self.history_settled_height(slot),
            CommitDrawer::Worktrees => self.worktree_settled_height(),
            CommitDrawer::Stashes => self.stash_settled_height(),
        };
        let state = self.commit_drawer_mut(drawer);
        state.settled = settled;
        state.motion = clock.map(|c| (from, c));
        self.git.commit.scroll = self.git.commit.scroll.min(self.commit_max_scroll());
        self.request_redraw();
    }

    /// 计算指定区域在当前侧栏高度下允许拖动到的最大高度（逻辑像素）。
    ///
    /// 拖动历史面板时，其他各组保持当前高度，只占用改动列表下方的空间；拖动储藏或工作树时，
    /// 历史面板可以压到只剩标题。
    fn commit_drawer_max_height(&self, drawer: CommitDrawer) -> f32 {
        let parts = self.commit_parts();
        let total_room = (parts.stack_bottom - parts.list.y - HISTORY_LIST_KEEP).max(DRAWER_CLOSED);
        let mut reserved = 0.0;
        if drawer != CommitDrawer::Stashes
            && let Some(rect) = parts.stashes
        {
            reserved += rect.h;
        }
        if drawer != CommitDrawer::Worktrees
            && let Some(rect) = parts.worktrees
        {
            reserved += rect.h;
        }
        let history_slot = match drawer {
            CommitDrawer::History(slot) => Some(slot),
            CommitDrawer::Worktrees | CommitDrawer::Stashes => None,
        };
        for slot in HistorySlot::ALL {
            if history_slot == Some(slot) {
                continue;
            }
            let Some(rect) = parts.histories[slot.index()] else {
                continue;
            };
            reserved += match history_slot {
                Some(_) => rect.h,
                None => DRAWER_CLOSED,
            };
        }
        (total_room - reserved).max(DRAWER_CLOSED)
    }
}
