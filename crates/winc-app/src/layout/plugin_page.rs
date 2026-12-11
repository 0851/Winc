//! 插件页面的布局：把节点自上而下排成行，文字按宽度折行，相邻的按钮排在同一排，结果按页面
//! 缓存。

use std::sync::Arc;

use cpui_render::{Font, Rect};
use winc_editor::DocumentId;

mod code;

pub(crate) use code::{CodeRun, code_line, code_size};

use super::wrap_text;
use crate::app::plugins::pages::PageNode;
use crate::theme::{DIALOG_BUTTON_PAD, DIALOG_BUTTON_W, DIALOG_FIELD_H};

/// 正文列的最大宽度（逻辑像素）。
const MAX_WIDTH: f32 = 720.0;
/// 编辑区不窄于 600 逻辑像素时，正文列两侧和上下的留白。
const PAD: f32 = 32.0;
/// 编辑区较窄时的留白。
const PAD_NARROW: f32 = 20.0;
/// 标题的字号比正文大多少（逻辑像素）。
const HEADING_GROW: f32 = 6.0;
/// 正文的行高与字号之比。
const TEXT_LEADING: f32 = 1.55;
/// 标题的行高与字号之比。
const HEADING_LEADING: f32 = 1.4;
/// 按钮的高度（逻辑像素）。
pub(crate) const BUTTON_H: f32 = 28.0;
/// 同一排相邻两个按钮之间的间距（逻辑像素）。
const BUTTON_GAP: f32 = 8.0;
/// 列表相邻两项之间的间距（逻辑像素）。
pub(crate) const LIST_GAP: f32 = 4.0;
/// 列表记号与项文字之间的间距（逻辑像素）。
pub(crate) const LIST_MARKER_GAP: f32 = 8.0;
/// 进度条的高度（逻辑像素）。
pub(crate) const PROGRESS_H: f32 = 6.0;
/// 进度条与上方说明之间的间距（逻辑像素）。
const PROGRESS_GAP: f32 = 6.0;
/// 同时缓存布局的页面数上限。
const CACHED: usize = 4;

/// 列表中的一项。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ListItem {
    /// 记号：圆点或序号。
    pub marker: String,
    /// 折行后的各行文字。
    pub lines: Vec<String>,
}

/// 页面中一行的内容。
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum RowKind {
    /// 标题，值为折行后的各行文字。
    Heading(Vec<String>),
    /// 段落，值为折行后的各行文字。
    Text(Vec<String>),
    /// 次要颜色的段落，值为折行后的各行文字。
    Muted(Vec<String>),
    /// 代码块，值为各行，每行是按位置排列的着色段。
    Code(Vec<Vec<CodeRun>>),
    /// 链接，`key` 是键盘焦点键。
    Link {
        /// 折行后的各行文字。
        lines: Vec<String>,
        /// 键盘焦点键。
        key: Arc<str>,
    },
    /// 列表。
    List {
        /// 各项。
        items: Vec<ListItem>,
        /// 记号一列的宽度，项文字从这里起排。
        indent: f32,
    },
    /// 进度条。
    Progress {
        /// 进度，千分之几。
        permille: u16,
        /// 条上方折行后的说明，没有说明时为空。
        caption: Vec<String>,
    },
    /// 按钮，值为点击时发回插件的标识。
    Button(Arc<str>),
    /// 输入框，值为输入框标识。
    Input(Arc<str>),
    /// 分隔线。
    Separator,
}

/// 页面中的一行：对应一个节点，位置相对正文列的上沿。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PageRow {
    /// 节点在页面中的序号。
    pub node: usize,
    /// 左边距正文列左沿的距离（逻辑像素），只有同一排中靠后的按钮不为 0。
    pub x: f32,
    /// 上沿距正文列上沿的距离（逻辑像素）。
    pub y: f32,
    /// 行的高度（逻辑像素）。
    pub h: f32,
    /// 行的宽度（逻辑像素），按钮为按钮的宽度，链接为最长一行的宽度，其余为正文列的宽度。
    pub w: f32,
    /// 行的内容。
    pub kind: RowKind,
}

impl PageRow {
    /// 行对应的键盘焦点键，不能获得焦点的行返回 `None`。
    pub(crate) fn focus_key(&self) -> Option<&str> {
        match &self.kind {
            RowKind::Button(id) | RowKind::Input(id) => Some(id),
            RowKind::Link { key, .. } => Some(key),
            _ => None,
        }
    }
}

/// 决定排版结果的字体参数：正文字号和界面字体的一项度量。字体设置改变时布局随之重排。
pub(crate) type PageFont = [f32; 2];

/// 一个页面的布局：节点的快照，以及按某个宽度和字体排出的各行。
#[derive(Debug)]
pub(crate) struct PageLayout {
    /// 页面所在标签的文档标识。
    pub doc: DocumentId,
    /// 排版时的节点，与页面当前的节点相同时布局仍然有效。
    pub nodes: Vec<PageNode>,
    /// 排版时的正文列宽度（逻辑像素）。
    pub width: f32,
    /// 排版时的字体参数。
    pub font: PageFont,
    /// 排版时各多行输入框的高度，按节点顺序。
    pub fields: Vec<f32>,
    /// 各行，按位置从上到下排列。
    pub rows: Vec<PageRow>,
    /// 全部行的总高度（逻辑像素），不含上下留白。
    pub height: f32,
    /// 上次绘制时内容滚动的上限（逻辑像素）。
    pub max_scroll: f32,
}

/// 返回编辑区 `area` 中正文列的左边、宽度和上下留白（逻辑像素）。
pub(crate) fn page_column(area: Rect) -> (f32, f32, f32) {
    let pad = if area.w >= 600.0 { PAD } else { PAD_NARROW };
    let width = (area.w - pad * 2.0).clamp(1.0, MAX_WIDTH).floor();
    let left = (area.x + (area.w - width) / 2.0).round();
    (left, width, pad)
}

/// 返回字号为 `size` 的正文一行的高度（逻辑像素）。
pub(crate) fn text_line(size: f32) -> f32 {
    (size * TEXT_LEADING).round()
}

/// 返回正文字号为 `size` 时标题的字号（逻辑像素）。
pub(crate) fn heading_size(size: f32) -> f32 {
    size + HEADING_GROW
}

/// 返回正文字号为 `size` 时标题一行的高度（逻辑像素）。
pub(crate) fn heading_line(size: f32) -> f32 {
    (heading_size(size) * HEADING_LEADING).round()
}

/// 返回相邻两行之间的间距（逻辑像素）。
fn gap(prev: &RowKind, next: &RowKind) -> f32 {
    match (prev, next) {
        (RowKind::Button(_), RowKind::Button(_)) => 8.0,
        (_, RowKind::Heading(_)) => 20.0,
        (RowKind::Heading(_), _) => 8.0,
        _ => 12.0,
    }
}

/// 把 `text` 按换行分段，每段按宽度 `width` 折成几行。
fn wrap_lines(
    text: &str,
    width: f32,
    font: Font,
    measure: &mut impl FnMut(Font, &str) -> f32,
) -> Vec<String> {
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let paragraph = paragraph.trim_end_matches('\r');
        let wrapped = wrap_text(paragraph, width, |piece| measure(font, piece));
        lines.extend(wrapped.into_iter().map(str::to_owned));
    }
    lines
}

impl PageLayout {
    /// 把 `nodes` 排进宽度 `width` 的正文列，正文字号为 `size`。
    ///
    /// `fields` 是各多行输入框按内容折行后的高度，按节点顺序，单行输入框与表单中的输入框
    /// 一样高。`measure` 返回一段文字在给定字体下的宽度。
    pub(crate) fn new(
        doc: DocumentId,
        nodes: &[PageNode],
        (width, size): (f32, f32),
        font: PageFont,
        fields: &[f32],
        mut measure: impl FnMut(Font, &str) -> f32,
    ) -> PageLayout {
        let body = Font::ui(size);
        let heading = Font::ui(heading_size(size)).bold();
        let (text_h, heading_h) = (text_line(size), heading_line(size));
        let mut rows: Vec<PageRow> = Vec::with_capacity(nodes.len());
        let mut y = 0.0;
        let mut tall = fields.iter().copied();
        for (node, content) in nodes.iter().enumerate() {
            let (kind, h, w) = match content {
                PageNode::Heading(text) => {
                    let lines = wrap_lines(text, width, heading, &mut measure);
                    let h = lines.len() as f32 * heading_h;
                    (RowKind::Heading(lines), h, width)
                }
                PageNode::Text(text) => {
                    let lines = wrap_lines(text, width, body, &mut measure);
                    let h = lines.len() as f32 * text_h;
                    (RowKind::Text(lines), h, width)
                }
                PageNode::Muted(text) => {
                    let lines = wrap_lines(text, width, body, &mut measure);
                    let h = lines.len() as f32 * text_h;
                    (RowKind::Muted(lines), h, width)
                }
                PageNode::Code { text, language } => {
                    let pad = size;
                    let room = (width - 2.0 * pad).max(size);
                    let runs = code::code_runs(text, language, room, size, &mut measure);
                    let h = 2.0 * pad + runs.len() as f32 * code_line(size);
                    (RowKind::Code(runs), h, width)
                }
                PageNode::Link { text, .. } => {
                    let mut lines = wrap_lines(text, width, body, &mut measure);
                    if lines.is_empty() {
                        lines.push(String::new());
                    }
                    let h = lines.len() as f32 * text_h;
                    let widest =
                        (lines.iter()).fold(0.0f32, |most, line| most.max(measure(body, line)));
                    let key = content.focus_key().unwrap_or_default();
                    let kind = RowKind::Link {
                        lines,
                        key: Arc::from(&*key),
                    };
                    (kind, h, widest.ceil().min(width))
                }
                PageNode::List { items, ordered } => {
                    let markers: Vec<String> = (0..items.len())
                        .map(|i| {
                            if *ordered {
                                format!("{}.", i + 1)
                            } else {
                                "•".to_owned()
                            }
                        })
                        .collect();
                    let widest = (markers.iter())
                        .fold(0.0f32, |most, marker| most.max(measure(body, marker)));
                    let indent = (widest + LIST_MARKER_GAP).ceil().min(width / 2.0);
                    let items: Vec<ListItem> = items
                        .iter()
                        .zip(markers)
                        .map(|(item, marker)| {
                            let mut lines = wrap_lines(item, width - indent, body, &mut measure);
                            if lines.is_empty() {
                                lines.push(String::new());
                            }
                            ListItem { marker, lines }
                        })
                        .collect();
                    let lines: usize = items.iter().map(|item| item.lines.len()).sum();
                    let gaps = items.len().saturating_sub(1) as f32 * LIST_GAP;
                    (
                        RowKind::List { items, indent },
                        lines as f32 * text_h + gaps,
                        width,
                    )
                }
                PageNode::Progress { permille, text } => {
                    let caption = match text.is_empty() {
                        true => Vec::new(),
                        false => wrap_lines(text, width, body, &mut measure),
                    };
                    let above = match caption.is_empty() {
                        true => 0.0,
                        false => caption.len() as f32 * text_h + PROGRESS_GAP,
                    };
                    let kind = RowKind::Progress {
                        permille: *permille,
                        caption,
                    };
                    (kind, above + PROGRESS_H, width)
                }
                PageNode::Button { id, text, .. } => {
                    let w = (measure(body, text) + 2.0 * DIALOG_BUTTON_PAD).max(DIALOG_BUTTON_W);
                    let w = w.min(width).ceil();
                    let kind = RowKind::Button(Arc::from(id.as_str()));
                    // 前一行是按钮且这一排还放得下时，接在它右边。
                    if let Some(last) = rows.last().filter(|last| {
                        matches!(last.kind, RowKind::Button(_))
                            && last.x + last.w + BUTTON_GAP + w <= width
                    }) {
                        let (x, top) = (last.x + last.w + BUTTON_GAP, last.y);
                        rows.push(PageRow {
                            node,
                            x,
                            y: top,
                            h: BUTTON_H,
                            w,
                            kind,
                        });
                        continue;
                    }
                    (kind, BUTTON_H, w)
                }
                PageNode::Input { id, multiline, .. } => {
                    let h = match multiline {
                        true => tall.next().unwrap_or(DIALOG_FIELD_H),
                        false => DIALOG_FIELD_H,
                    };
                    (RowKind::Input(Arc::from(id.as_str())), h, width)
                }
                PageNode::Separator => (RowKind::Separator, 1.0, width),
            };
            if let Some(last) = rows.last() {
                y += gap(&last.kind, &kind);
            }
            rows.push(PageRow {
                node,
                x: 0.0,
                y,
                h,
                w,
                kind,
            });
            y += h;
        }
        PageLayout {
            doc,
            nodes: nodes.to_vec(),
            width,
            font,
            fields: fields.to_vec(),
            rows,
            height: y,
            max_scroll: 0.0,
        }
    }

    /// 这份布局是否仍适用于节点 `nodes`、宽度 `width`、字体参数 `font` 和多行输入框的高度
    /// `fields`。
    pub(crate) fn fits(
        &self,
        nodes: &[PageNode],
        width: f32,
        font: PageFont,
        fields: &[f32],
    ) -> bool {
        self.width == width && self.font == font && self.fields == fields && self.nodes == nodes
    }
}

/// 各个页面最近一次排好的布局。
#[derive(Debug, Default)]
pub(crate) struct PageLayouts {
    entries: Vec<PageLayout>,
}

impl PageLayouts {
    /// 取出页面 `doc` 的布局，绘制后用 [`PageLayouts::put`] 放回。
    pub(crate) fn take(&mut self, doc: DocumentId) -> Option<PageLayout> {
        let index = self.entries.iter().position(|layout| layout.doc == doc)?;
        Some(self.entries.remove(index))
    }

    /// 放回页面的布局，缓存满时丢弃最久没有放回的一份。
    pub(crate) fn put(&mut self, layout: PageLayout) {
        if self.entries.len() >= CACHED {
            self.entries.remove(0);
        }
        self.entries.push(layout);
    }

    /// 丢弃页面 `doc` 的布局。
    pub(crate) fn forget(&mut self, doc: DocumentId) {
        self.entries.retain(|layout| layout.doc != doc);
    }

    /// 返回使页面 `doc` 中焦点键为 `key` 的节点完整落在可视范围内的滚动位置（逻辑像素），
    /// 已在范围内时返回 `scroll` 本身。
    ///
    /// `view_h` 是编辑区的高度，`pad` 是正文列上下的留白，按钮与可视范围的边缘至少相距 `pad`。
    /// 页面还没有布局，或没有这个节点时返回 `None`。
    pub(crate) fn scroll_to_show(
        &self,
        doc: DocumentId,
        key: &str,
        (view_h, pad): (f32, f32),
        scroll: f32,
    ) -> Option<f32> {
        let layout = self.entries.iter().find(|layout| layout.doc == doc)?;
        let row = (layout.rows.iter()).find(|row| row.focus_key() == Some(key))?;
        let lowest = row.y + row.h + 2.0 * pad - view_h;
        Some(scroll.max(lowest).min(row.y))
    }

    /// 返回页面 `doc` 内容滚动的上限（逻辑像素），还没有绘制过时为 0。
    pub(crate) fn max_scroll(&self, doc: DocumentId) -> f32 {
        let found = self.entries.iter().find(|layout| layout.doc == doc);
        found.map_or(0.0, |layout| layout.max_scroll)
    }
}
