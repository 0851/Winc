use super::super::{LayoutKey, PageLayout, PageMeasure};
use super::*;
use crate::app::plugins::pages::{NodeKind, PageNode, PageTree, PageView};
use cpui_render::Font;
use winc_editor::DocumentId;
use winc_typeset::Memo;

/// 每个字符宽 7 逻辑像素，每个 Markdown 块高 10 逻辑像素，记录排版引擎被请求的次数。
#[derive(Default)]
struct Fake {
    typeset_calls: usize,
}

impl PageMeasure for Fake {
    fn text(&mut self, _: Font, text: &str) -> f32 {
        text.chars().count() as f32 * 7.0
    }

    fn field(&mut self, _: &str, _: f32) -> f32 {
        20.0
    }

    fn typeset(&mut self, job: &TypesetJob<'_>, _: &mut Memo) -> Vec<LaidBlock> {
        self.typeset_calls += 1;
        (job.blocks.iter())
            .map(|_| LaidBlock::new(10.0, Vec::new(), Vec::new(), "".into(), 0, Box::default()))
            .collect()
    }
}

fn tree(note: &str, markdown: &str) -> PageTree {
    PageTree::new(vec![
        PageNode::from(NodeKind::Text(note.into())),
        PageNode::from(NodeKind::Typeset(Typeset::markdown(markdown).unwrap())),
    ])
}

fn key(tree: &PageTree, theme: u64) -> LayoutKey {
    LayoutKey {
        revision: tree.revision,
        view: 0,
        images: 0,
        width: 400.0,
        font: [14.0, 10.0],
        theme,
    }
}

/// 排好的第一块 Markdown 行中的块。
fn first_laid(layout: &PageLayout) -> Arc<LaidBlock> {
    let rows = layout.blocks.iter().flat_map(|block| &block.laid.rows);
    let found = rows.into_iter().find_map(|row| match &row.kind {
        RowKind::Typeset(typeset) => Some(Arc::clone(&typeset.laid)),
        _ => None,
    });
    found.expect("Markdown 行")
}

/// 整页重新渲染时内容没有变的 Markdown 节点沿用上次排好的块，不再请排版引擎排版。页面配色
/// 变了则重新排版。
#[test]
fn unchanged_markdown_keeps_its_laid_block_across_a_full_rerender() {
    let (doc, view) = (DocumentId(1), PageView::default());
    let mut fake = Fake::default();
    let source = "# Title\n\nbody with [link](https://example.com)";
    let first = tree("one", source);
    let laid = PageLayout::new(doc, (&first, &view), key(&first, 1), None, &mut fake);
    assert_eq!(fake.typeset_calls, 1);
    let kept = first_laid(&laid);

    // 另一个文字节点变了，Markdown 节点由新解析的同样内容重建。
    let second = tree("two", source);
    assert_ne!(first.revision, second.revision);
    let laid = PageLayout::new(
        doc,
        (&second, &view),
        key(&second, 1),
        Some(laid),
        &mut fake,
    );
    assert_eq!(fake.typeset_calls, 1);
    assert!(Arc::ptr_eq(&kept, &first_laid(&laid)));

    let third = tree("two", source);
    let laid = PageLayout::new(doc, (&third, &view), key(&third, 2), Some(laid), &mut fake);
    assert_eq!(fake.typeset_calls, 2);
    assert!(!Arc::ptr_eq(&kept, &first_laid(&laid)));
}
