//! 同方向的终端平分一行或一列，交叉拆分在被选中的终端内另起一层。

use super::*;
use crate::app::workspace::panes::{DIVIDER, GRIP};
use winc_editor::panes::Axis;

#[derive(Debug, PartialEq)]
pub(super) enum PaneLayout {
    Pane(u16),
    Split {
        /// 默认拆分跟随停靠位置，指定方向的拆分保留该方向。
        axis: Option<Axis>,
        children: Vec<(f32, PaneLayout)>,
    },
}

impl PaneLayout {
    pub(super) fn insert(&mut self, source: u16, new: u16, axis: Option<Axis>) -> bool {
        match self {
            Self::Pane(id) if *id == source => {
                *self = Self::Split {
                    axis,
                    children: vec![(1.0, Self::Pane(source)), (1.0, Self::Pane(new))],
                };
                true
            }
            Self::Pane(_) => false,
            Self::Split {
                axis: existing,
                children,
            } => {
                if *existing == axis
                    && let Some(at) = children
                        .iter()
                        .position(|(_, node)| *node == Self::Pane(source))
                {
                    children.insert(at + 1, (1.0, Self::Pane(new)));
                    for (share, _) in children {
                        *share = 1.0;
                    }
                    return true;
                }
                children
                    .iter_mut()
                    .any(|(_, node)| node.insert(source, new, axis))
            }
        }
    }

    pub(super) fn remove(&mut self, id: u16) -> bool {
        let Self::Split { children, .. } = self else {
            return false;
        };
        if let Some(at) = children
            .iter()
            .position(|(_, node)| *node == Self::Pane(id))
        {
            children.remove(at);
            if children.len() == 1 {
                *self = children.remove(0).1;
            }
            return true;
        }
        children.iter_mut().any(|(_, node)| node.remove(id))
    }

    /// 本层的分隔线排在子层之前，与 `place` 中的顺序一致。
    pub(super) fn resize(&mut self, index: &mut usize, fraction: f32) -> bool {
        let Self::Split { children, .. } = self else {
            return false;
        };
        let count = children.len() - 1;
        if *index < count {
            let total = children[*index].0 + children[*index + 1].0;
            children[*index].0 = total * fraction;
            children[*index + 1].0 = total - children[*index].0;
            return true;
        }
        *index -= count;
        children
            .iter_mut()
            .any(|(_, node)| node.resize(index, fraction))
    }

    fn place(&self, body: Rect, dock_column: bool, out: &mut PaneGeometry) {
        match self {
            Self::Pane(_) => out.bodies.push(body),
            Self::Split { axis, children } => {
                let column = axis.map_or(dock_column, |a| a == Axis::Column);
                let shares: Vec<_> = children.iter().map(|(share, _)| *share).collect();
                let parts = groups::group_cards(body, &shares, column);
                for pair in parts.windows(2) {
                    let (left, right) = (pair[0], pair[1]);
                    let (line, start, end) = if column {
                        (
                            Rect::new(left.x, left.bottom(), left.w, DIVIDER),
                            left.y,
                            right.bottom(),
                        )
                    } else {
                        (
                            Rect::new(left.right(), left.y, DIVIDER, left.h),
                            left.x,
                            right.right(),
                        )
                    };
                    out.dividers.push(PaneDivider {
                        line,
                        column,
                        start,
                        end,
                    });
                }
                for ((_, child), part) in children.iter().zip(parts) {
                    child.place(part, dock_column, out);
                }
            }
        }
    }

    pub(super) fn geometry(&self, card: Rect, dock_column: bool) -> PaneGeometry {
        let header = header_height(card);
        let body = Rect::new(card.x, card.y + header, card.w, (card.h - header).max(0.0));
        let mut out = PaneGeometry::default();
        self.place(body, dock_column, &mut out);
        out
    }
}

#[derive(Default)]
pub(super) struct PaneGeometry {
    pub bodies: Vec<Rect>,
    pub dividers: Vec<PaneDivider>,
}

/// 同一层相邻两块之间的分隔线，以及可重新分配的范围。
pub(crate) struct PaneDivider {
    pub line: Rect,
    pub column: bool,
    pub(super) start: f32,
    pub(super) end: f32,
}

impl PaneDivider {
    pub(super) fn hit(&self, x: f32, y: f32) -> bool {
        let line = self.line;
        let grip = if self.column {
            Rect::new(line.x, line.y - GRIP, line.w, line.h + 2.0 * GRIP)
        } else {
            Rect::new(line.x - GRIP, line.y, line.w + 2.0 * GRIP, line.h)
        };
        grip.contains(x, y)
    }
}
