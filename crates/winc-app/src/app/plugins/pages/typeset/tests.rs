use super::*;

fn cell(text: &str) -> Cell {
    spanned(text, 1, 1, Align::None)
}

fn spanned(text: &str, colspan: usize, rowspan: usize, align: Align) -> Cell {
    Cell {
        text: text.into(),
        colspan,
        rowspan,
        align,
        header: false,
    }
}

/// 一个块中表格各行的（文字，是否加粗）。
fn rows(block: &Block) -> Vec<Vec<(String, bool)>> {
    let Block::Table(_, rows, _) = block else {
        panic!("不是表格");
    };
    (rows.iter())
        .map(|row| {
            (row.iter())
                .map(|inline| {
                    let bold = inline
                        .runs
                        .first()
                        .is_some_and(|run| run.style.has(Style::STRONG));
                    (inline.text.clone(), bold)
                })
                .collect()
        })
        .collect()
}

/// 跨行跨列的单元格文字留在左上角，被盖住的格子为空，后面的单元格避开被盖住的格子。表头第一
/// 行之后的行加粗，表体中标有表头的单元格加粗。每列的对齐方式取该列最先指定的，标题是排在表格
/// 之前的次要颜色段落。
#[test]
fn table_conversion_flattens_spans_bolds_extra_head_rows_and_keeps_caption() {
    let spec = TableSpec {
        caption: "Prices".into(),
        head: vec![
            vec![
                spanned("", 1, 2, Align::None),
                spanned("price", 2, 1, Align::None),
            ],
            vec![cell("min"), cell("max")],
        ],
        body: vec![
            vec![
                Cell {
                    header: true,
                    ..cell("a")
                },
                spanned("1.5", 1, 1, Align::Right),
                cell("2"),
            ],
            vec![cell("b"), spanned("3", 1, 1, Align::Left)],
        ],
    };
    let (blocks, cells) = table_blocks(&spec, false).unwrap();
    assert_eq!(cells, 12);
    let [Block::Paragraph(caption), table] = &blocks[..] else {
        panic!("应为标题和表格");
    };
    assert_eq!(caption.text, "Prices");
    assert!(caption.runs[0].style.has(Style::SYNTAX));
    let Block::Table(aligns, _, head) = table else {
        panic!("不是表格");
    };
    assert!(*head);
    assert_eq!(*aligns, [Align::None, Align::Right, Align::None]);
    let plain = |text: &str, bold| (text.to_owned(), bold);
    assert_eq!(
        rows(table),
        [
            vec![plain("", false), plain("price", false), plain("", false)],
            vec![plain("", false), plain("min", true), plain("max", true)],
            vec![plain("a", true), plain("1.5", false), plain("2", false)],
            vec![plain("b", false), plain("3", false), plain("", false)],
        ]
    );
}
