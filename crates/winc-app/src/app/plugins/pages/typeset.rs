//! 交给排版引擎绘制的节点内容：Markdown、公式和表格都先转成 Markdown 预览使用的块，其中的
//! 链接和开合状态在读取时记下，界面线程只需排版。

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use winc_preview::markdown::{Align, Block, Inline, Run, SoftBreaks, Style, parse_with};

use crate::app::preview::markdown::laid::has_toggles;

mod images;

pub(crate) use images::ImageRef;

/// 一个 Markdown 节点最多保留的字节数。
pub(crate) const MAX_MARKDOWN: usize = 256 * 1024;
/// 一个公式最多保留的字符数。
pub(crate) const MAX_MATH: usize = 10_000;
/// 一张表最多的单元格数，行数乘列数。
pub(crate) const MAX_TABLE_CELLS: usize = 10_000;
/// 一张表最多的列数，更靠右的单元格被略去。
pub(crate) const MAX_TABLE_COLUMNS: usize = 256;
/// 一个页面中全部表格合计最多的单元格数。
pub(crate) const MAX_PAGE_CELLS: usize = 50_000;
/// 一个单元格和表格标题最多保留的字符数。
pub(crate) const MAX_CELL_TEXT: usize = 2000;
/// 一个节点最多登记的互不相同的链接数，登记的链接可以用键盘聚焦。
const MAX_LINKS: usize = 64;

/// 排好版之前的节点内容：块、其中的链接，以及计入页面上限的字数和单元格数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Typeset {
    /// 顶层的块，依次排列。
    pub blocks: Arc<[Block]>,
    /// 块中互不相同的链接地址，按出现的先后。
    pub links: Arc<[String]>,
    /// 块中是否有开合状态（`<details>`、Mermaid 图），有时排版结果还取决于页面中的开合记录。
    pub toggles: bool,
    /// 块中会加载的图片地址，排版结果还取决于这些图片的读取状态。
    pub images: Arc<[ImageRef]>,
    /// 节点中文字的字符数。
    pub chars: usize,
    /// 节点中表格的单元格数。
    pub cells: usize,
    /// 全部块的散列。
    hash: u64,
}

impl Hash for Typeset {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u64(self.hash);
    }
}

/// 表格中的一个单元格。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Cell {
    /// 单元格的文字，可以含换行。
    pub text: String,
    /// 横跨的列数，至少为 1。
    pub colspan: usize,
    /// 纵跨的行数，至少为 1，不越过所在的表头或表体。
    pub rowspan: usize,
    /// 对齐方式，没有指定时为 [`Align::None`]。
    pub align: Align,
    /// 表体中的单元格是否按表头的样子加粗。
    pub header: bool,
}

/// 插件给出的表格：标题、表头各行和表体各行。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct TableSpec {
    /// 表格上方的说明，可以为空串。
    pub caption: String,
    /// 表头的各行。
    pub head: Vec<Vec<Cell>>,
    /// 表体的各行。
    pub body: Vec<Vec<Cell>>,
}

impl Typeset {
    /// 由块 `blocks` 创建内容，`chars` 是文字的字符数，`cells` 是表格的单元格数。
    fn new(blocks: Vec<Block>, chars: usize, cells: usize) -> Self {
        let mut links = Vec::new();
        collect_links(&blocks, &mut links);
        let mut hasher = DefaultHasher::new();
        blocks.hash(&mut hasher);
        Self {
            toggles: blocks.iter().any(has_toggles),
            images: images::collect(&blocks).into(),
            blocks: blocks.into(),
            links: links.into(),
            chars,
            cells,
            hash: hasher.finish(),
        }
    }

    /// 解析 Markdown 文字 `source`，段落中的单个换行按空格连接。
    pub(crate) fn markdown(source: &str) -> Self {
        let blocks = parse_with(source, SoftBreaks::Joined).blocks;
        Self::new(blocks, source.chars().count(), 0)
    }

    /// 公式 `tex`：`display` 为真时单独成块，否则放在一个段落里，与正文同样的字号。
    pub(crate) fn math(tex: &str, display: bool) -> Self {
        let chars = tex.chars().count();
        if tex.trim().is_empty() {
            return Self::new(Vec::new(), chars, 0);
        }
        let block = match display {
            true => Block::Math(tex.to_owned(), 0),
            false => Block::Paragraph(styled(tex, Style::MATH)),
        };
        Self::new(vec![block], chars, 0)
    }

    /// 表格 `spec`，转换规则见 [`table_blocks`]。
    pub(crate) fn table(spec: &TableSpec) -> Self {
        let (blocks, cells) = table_blocks(spec);
        let cells_text = spec.head.iter().chain(&spec.body).flatten();
        let chars = cells_text
            .map(|cell| cell.text.chars().count())
            .sum::<usize>()
            + spec.caption.chars().count();
        Self::new(blocks, chars, cells)
    }
}

/// 文字 `text` 全部用一种样式 `flags` 的行内文字。
fn styled(text: &str, flags: u16) -> Inline {
    let mut inline = Inline::default();
    if !text.is_empty() {
        inline.text = text.to_owned();
        inline.runs.push(Run {
            end: text.len(),
            style: Style { flags, link: 0 },
        });
    }
    inline
}

/// 把 `blocks` 中各行内文字的链接地址按出现的先后记入 `out`，已有的地址不再记，最多
/// [`MAX_LINKS`] 个。
fn collect_links(blocks: &[Block], out: &mut Vec<String>) {
    each_inline(blocks, &mut |inline| {
        for link in &inline.links {
            if out.len() < MAX_LINKS && !out.contains(link) {
                out.push(link.clone());
            }
        }
    });
}

/// 对 `blocks` 中的每段行内文字（含嵌套的块和表格单元格）依次调用 `f`。
fn each_inline(blocks: &[Block], f: &mut dyn FnMut(&Inline)) {
    for block in blocks {
        match block {
            Block::Paragraph(inline) | Block::Heading(_, inline) => f(inline),
            Block::Table(_, rows, _) => {
                for cell in rows.iter().flatten() {
                    f(cell);
                }
            }
            Block::Details {
                summary, blocks, ..
            } => {
                f(summary);
                each_inline(blocks, f);
            }
            Block::Quote(_, inner) | Block::Footnote(_, inner) => each_inline(inner, f),
            Block::List(_, items) => {
                for item in items {
                    each_inline(&item.blocks, f);
                }
            }
            Block::Code { .. } | Block::Math(..) | Block::Rule(_) => {}
        }
    }
}

/// 表格格子的占位：空格子、被跨行跨列的单元格盖住的格子，或单元格 `Cell` 的左上角。
#[derive(Clone, Copy)]
enum Slot<'a> {
    Empty,
    Covered,
    Cell(&'a Cell),
}

/// 格子是否已被单元格占用。
fn taken(slot: Option<&Slot<'_>>) -> bool {
    matches!(slot, Some(Slot::Covered | Slot::Cell(_)))
}

/// 把一组行 `rows` 按 HTML 表格的规则放进格子：单元格接在上一个单元格之后，跳过被上方单元格
/// 的跨行盖住的格子。跨列、跨行不越过第 [`MAX_TABLE_COLUMNS`] 列、已被占用的格子和这一组行的
/// 最后一行，更靠右的单元格被略去。返回的每一行长度不一，较短的行右边没有格子。
fn place(rows: &[Vec<Cell>]) -> Vec<Vec<Slot<'_>>> {
    let mut grid: Vec<Vec<Slot<'_>>> = vec![Vec::new(); rows.len()];
    for (r, row) in rows.iter().enumerate() {
        let mut c = 0;
        for cell in row {
            while taken(grid[r].get(c)) {
                c += 1;
            }
            if c >= MAX_TABLE_COLUMNS {
                break;
            }
            let wide = cell.colspan.clamp(1, MAX_TABLE_COLUMNS - c);
            let cols = (c..c + wide)
                .take_while(|&i| !taken(grid[r].get(i)))
                .count();
            let lines = cell.rowspan.clamp(1, rows.len() - r);
            for line in grid.iter_mut().skip(r).take(lines) {
                if line.len() < c + cols {
                    line.resize(c + cols, Slot::Empty);
                }
            }
            for (down, line) in grid.iter_mut().skip(r).take(lines).enumerate() {
                for slot in &mut line[c..c + cols] {
                    *slot = Slot::Covered;
                }
                if down == 0 {
                    line[c] = Slot::Cell(cell);
                }
            }
            c += cols;
        }
    }
    grid
}

/// 把表格 `spec` 转成预览使用的块和单元格数。
///
/// 单元格按 [`place`] 的规则放进格子，跨行跨列的单元格文字留在左上角，被盖住的格子为空。表头
/// 的第一行由排版引擎加粗，其后的表头行和标有 `header` 的表体单元格另加粗体。每列的对齐方式取
/// 该列中最先指定对齐的单元格。行数乘列数超过 [`MAX_TABLE_CELLS`] 时略去最后的行。标题排在
/// 表格上方，用次要颜色。没有任何单元格时不生成表格。
pub(crate) fn table_blocks(spec: &TableSpec) -> (Vec<Block>, usize) {
    let mut blocks = Vec::new();
    if !spec.caption.is_empty() {
        blocks.push(Block::Paragraph(styled(&spec.caption, Style::SYNTAX)));
    }
    let head = place(&spec.head);
    let body = place(&spec.body);
    let cols = head.iter().chain(&body).map(Vec::len).max().unwrap_or(0);
    let total = head.len() + body.len();
    if cols == 0 || total == 0 {
        return (blocks, 0);
    }
    let kept = total.min(MAX_TABLE_CELLS / cols);
    let mut aligns = vec![Align::None; cols];
    let mut rows = Vec::with_capacity(kept);
    let all = head
        .iter()
        .map(|row| (row, true))
        .chain(body.iter().map(|row| (row, false)));
    for (r, (row, in_head)) in all.take(kept).enumerate() {
        let mut cells = Vec::with_capacity(cols);
        for (c, align) in aligns.iter_mut().enumerate() {
            let Some(Slot::Cell(cell)) = row.get(c).copied() else {
                cells.push(Inline::default());
                continue;
            };
            if *align == Align::None {
                *align = cell.align;
            }
            let bold = match in_head {
                true => r > 0,
                false => cell.header,
            };
            let flags = if bold { Style::STRONG } else { 0 };
            cells.push(styled(&cell.text, flags));
        }
        rows.push(cells);
    }
    blocks.push(Block::Table(aligns, rows, !head.is_empty()));
    (blocks, kept * cols)
}

#[cfg(test)]
mod tests;
