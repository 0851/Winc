//! Markdown、公式和表格节点的排版：各块交给排版引擎排好，每块占页面中的一行，块之间的间距
//! 取相邻两块外边距的较大值。

use std::hash::Hash;
use std::sync::Arc;

use winc_typeset::{LaidBlock, margins, memo_key};

use super::flow::Flow;
use super::{PageRow, RowKind, TypesetJob};
use crate::app::plugins::pages::Typeset;

/// 页面中的一行排版引擎排好的内容。
#[derive(Clone)]
pub(crate) struct TypesetRow {
    /// 排好的块，位置相对行的左上角。
    pub laid: Arc<LaidBlock>,
    /// 这一行的标识：所在节点的散列和块的序号，横向滚动的位置按它记录。
    pub key: u64,
}

impl std::fmt::Debug for TypesetRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TypesetRow")
            .field("height", &self.laid.height)
            .field("key", &self.key)
            .finish()
    }
}

impl Flow<'_> {
    /// 排出散列为 `hash` 的节点中的 `typeset`，左边为 `x`、宽 `width`，从 `y` 起，返回高度。
    pub(super) fn typeset(
        &mut self,
        hash: u64,
        typeset: &Typeset,
        (x, y, width): (f32, f32, f32),
        rows: &mut Vec<PageRow>,
    ) -> f32 {
        if typeset.blocks.is_empty() {
            return 0.0;
        }
        let job = TypesetJob {
            blocks: &typeset.blocks,
            images: &typeset.images,
            width,
            size: self.size,
            toggled: &self.view.toggled,
        };
        let laid = self.m.typeset(&job, self.memo);
        let mut top = y;
        let mut below: Option<f32> = None;
        for (i, (block, laid)) in typeset.blocks.iter().zip(laid).enumerate() {
            let (before, after) = margins(block, self.size, false);
            if let Some(below) = below {
                top += below.max(before);
            }
            let h = laid.height;
            rows.push(PageRow {
                x,
                y: top,
                h,
                w: width,
                kind: RowKind::Typeset(TypesetRow {
                    laid: Arc::new(laid),
                    key: memo_key(|hasher| (hash, i).hash(hasher)),
                }),
            });
            top += h;
            below = Some(after);
        }
        top - y
    }
}

#[cfg(test)]
mod tests;
