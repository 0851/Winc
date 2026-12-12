//! 插件页面的布局：把节点树排成行，文字按宽度折行，相邻的按钮排在同一排。顶层节点分成块，
//! 每块的排版结果按内容散列缓存，整页的结果按页面缓存。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use cpui_render::{Font, Rect};
use winc_editor::DocumentId;
use winc_preview::markdown::Block;
use winc_typeset::{LaidBlock, Memo};

mod bars;
pub(crate) use bars::PageBars;
mod code;
mod controls;
mod flow;
mod media;
mod rich;
mod selection;
mod typeset;

pub(crate) use code::{CodeRun, code_line, code_size};
pub(crate) use flow::TAB_PAD;
pub(crate) use rich::{RichLines, TONE_PAD, rich_font, rich_line};
pub(crate) use typeset::TypesetRow;

use super::wrap_text;
use crate::app::plugins::page_images::ImageId;
use crate::app::plugins::pages::controls::{Caption, HIGH, Widget};
use crate::app::plugins::pages::{Anim, ImageRef, Media, MediaSource};
use crate::app::plugins::pages::{LinkTarget, PageTree, PageView, TextTarget, Tone};
use flow::{Flow, between, block_key, block_ranges, gap_kind};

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
/// 标签条和折叠面板标题的高度（逻辑像素）。
pub(crate) const TAB_H: f32 = 30.0;
/// 列表相邻两项之间的间距（逻辑像素）。
pub(crate) const LIST_GAP: f32 = 4.0;
/// 列表记号与项文字之间的间距（逻辑像素）。
pub(crate) const LIST_MARKER_GAP: f32 = 8.0;
/// 进度条的高度（逻辑像素）。
pub(crate) const PROGRESS_H: f32 = 6.0;
/// 当前帧没有显示的布局数上限。
const CACHED: usize = 4;

/// 排版时量取文字宽度和多行输入框高度的一方。
pub(crate) trait PageMeasure {
    /// 一段文字在字体 `font` 下的宽度（逻辑像素）。
    fn text(&mut self, font: Font, text: &str) -> f32;
    /// 标识为 `id` 的多行输入框在宽度 `width` 下按内容折行后的高度（逻辑像素）。
    fn field(&mut self, id: &str, width: f32) -> f32;
    /// 命名图片按实际内容核对版本。
    fn asset(&self, _name: &str) -> Option<u64> {
        None
    }
    /// 登记图片，返回按密度换算后的逻辑尺寸和解码是否失败。
    fn image(&mut self, _source: &MediaSource) -> (Option<(f32, f32)>, bool) {
        (None, false)
    }
    /// 取出这个块排版依赖的图片。
    fn take_images(&mut self) -> HashMap<ImageId, MediaSource> {
        HashMap::new()
    }
    /// 排出 `job` 中的各块，结果与 `job.blocks` 一一对应，排版缓存用 `memo`。
    fn typeset(&mut self, job: &TypesetJob<'_>, memo: &mut Memo) -> Vec<LaidBlock>;
}

/// 请排版引擎排出的一串 Markdown 块。
pub(crate) struct TypesetJob<'a> {
    /// 要排的各块。
    pub blocks: &'a [Block],
    /// 折叠块的出现次序。
    pub repeats: &'a [u32],
    /// 在读取线程上解析的图片引用。
    pub images: &'a [ImageRef],
    /// 块的宽度（逻辑像素）。
    pub width: f32,
    /// 正文字号（逻辑像素）。
    pub size: f32,
    /// 点过、和原文开合相反的折叠块。
    pub toggled: &'a HashSet<u64>,
}

/// 列表中的一项。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ListItem {
    /// 记号：圆点或序号。
    pub marker: String,
    /// 折行后的各行文字。
    pub lines: Vec<String>,
}

/// 标签条上的一个标题，位置相对标签条的左上角。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TabTitle {
    /// 标题文字。
    pub text: String,
    /// 左边的位置（逻辑像素）。
    pub x: f32,
    /// 上沿的位置（逻辑像素），标题放不下一排时换到下一排。
    pub y: f32,
    /// 宽度（逻辑像素）。
    pub w: f32,
}

/// 页面中一行的内容。
#[derive(Debug, Clone)]
pub(crate) enum RowKind {
    /// 标题，值为折行后的各行文字。
    Heading(Vec<String>),
    /// 段落，值为折行后的各行文字。
    Text(Vec<(usize, String)>),
    /// 次要颜色的段落，值为折行后的各行文字。
    Muted(Vec<(usize, String)>),
    /// 带样式的段落。
    Rich(RichLines),
    /// 代码块，值为各行，每行是按位置排列的着色段。
    Code(Vec<Vec<CodeRun>>),
    /// 链接。
    Link {
        /// 折行后的各行文字。
        lines: Vec<String>,
        /// 键盘焦点键。
        key: Arc<str>,
        /// 点击时的去向。
        target: LinkTarget,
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
        /// 条的色调。
        tone: Option<Tone>,
    },
    /// 独立裁剪的容器，子行纵坐标从内边距下沿算起。
    Container {
        /// 卡片的选中状态。
        card: Option<bool>,
        /// 上下内边距。
        pad: f32,
        /// 可滚动容器的标识。
        key: Option<Arc<str>>,
        /// 子行及其纵向索引。
        content: Arc<Laid>,
    },
    /// 按钮。
    Button {
        /// 点击时发回插件的标识。
        id: Arc<str>,
        /// 按钮文字。
        text: String,
        /// 已解析的图标。
        icon: Option<crate::app::plugins::pages::ButtonImage>,
        /// 是否只绘制图标。
        compact: bool,
        /// 是否用强调色绘制。
        primary: bool,
        /// 是否不可点击。
        disabled: bool,
        /// 悬停时的提示。
        tip: Option<Arc<str>>,
    },
    /// 输入框。
    Input {
        /// 说明和可用状态。
        caption: Caption,
        /// 说明占用的宽度。
        label: f32,
        /// 输入框标识。
        id: Arc<str>,
        /// 没有文字时显示的提示。
        placeholder: String,
    },
    /// 交互控件、左侧说明的宽度和每行按钮数。
    Control {
        /// 控件标识。
        id: Arc<str>,
        /// 说明和可用状态。
        caption: Caption,
        /// 说明占用的宽度。
        label: f32,
        /// 渲染时的控件取值。
        widget: Widget,
        /// 每行选项数。
        columns: usize,
    },
    /// 分隔线。
    Separator,
    /// 排版引擎排好的一块 Markdown、公式或表格。
    Typeset(TypesetRow),
    /// 图片和热点坐标的缩放比例。
    Media(Media, f32),
    /// 动画的焦点键、内容、图片宽度和热点坐标的缩放比例。
    Anim(Arc<str>, Anim, f32, f32),
    /// 标签组的标签条。
    TabStrip {
        /// 标签组的焦点键。
        key: Arc<str>,
        /// 各标题。
        titles: Vec<TabTitle>,
        /// 打开的标签页。
        open: Option<u16>,
    },
    /// 折叠面板中的一个标题。
    AccordionHead {
        /// 折叠面板的焦点键。
        key: Arc<str>,
        /// 第几个子节点的标题。
        index: u16,
        /// 标题文字。
        title: String,
        /// 这个子节点是否打开。
        open: bool,
        /// 键盘是否作用于这个子节点，焦点在折叠面板上时它显示焦点。
        cursor: bool,
    },
}

/// 页面中的一行，位置相对所在块的左上角。
#[derive(Debug, Clone)]
pub(crate) struct PageRow {
    /// 左边距正文列左沿的距离（逻辑像素）。
    pub x: f32,
    /// 上沿距所在块上沿的距离（逻辑像素）。
    pub y: f32,
    /// 行的高度（逻辑像素）。
    pub h: f32,
    /// 行的宽度（逻辑像素），按钮为按钮的宽度，链接为最长一行的宽度，其余为所在列的宽度。
    pub w: f32,
    /// 行的内容。
    pub kind: RowKind,
    target: Option<Arc<TextTarget>>,
}

impl PageRow {
    /// 这一行是否含焦点键为 `key` 的可聚焦节点。
    pub(crate) fn holds(&self, key: &str) -> bool {
        match &self.kind {
            RowKind::Button {
                id,
                disabled: false,
                ..
            } => **id == *key,
            RowKind::Input { id, caption, .. } => !caption.disabled && **id == *key,
            RowKind::Control {
                id,
                caption,
                widget,
                ..
            } => {
                !caption.disabled
                    && (**id == *key || widget.range() && key.strip_suffix(HIGH) == Some(id))
            }
            RowKind::Anim(own, ..)
            | RowKind::Link { key: own, .. }
            | RowKind::TabStrip { key: own, .. } => **own == *key,
            RowKind::AccordionHead {
                key: own, cursor, ..
            } => *cursor && **own == *key,
            RowKind::Rich(lines) => lines.focused_span(key).is_some(),
            RowKind::Typeset(row) => row.links.iter().any(|(_, k)| &**k == key),
            _ => false,
        }
    }

    /// 焦点键为 `key` 的节点在这一行中的上沿和高度（相对所在块的上沿），这一行不含它时为
    /// `None`。Markdown 中的链接只占它所在的那几行。
    fn focus_box(&self, key: &str, option: Option<u16>) -> Option<(f32, f32)> {
        if let (Some(at), RowKind::Control { id, columns, .. }) = (option, &self.kind)
            && &**id == key
        {
            return Some((
                self.y + (usize::from(at) / columns) as f32 * BUTTON_H,
                BUTTON_H,
            ));
        }
        if let RowKind::Rich(lines) = &self.kind {
            let span = lines.focused_span(key)?;
            let at = lines
                .lines
                .iter()
                .position(|runs| runs.iter().any(|run| run.span == span))?;
            let pad = if lines.tone.is_some() { TONE_PAD } else { 0.0 };
            let h = (self.h - 2.0 * pad) / lines.lines.len() as f32;
            return Some((self.y + pad + h * at as f32, h));
        }
        if let RowKind::Anim(id, ..) = &self.kind {
            return (&**id == key).then_some((self.y + self.h - BUTTON_H, BUTTON_H));
        }
        if let RowKind::Typeset(row) = &self.kind {
            let (at, _) = row.links.iter().find(|(_, k)| &**k == key)?;
            let winc_typeset::Item::Link { rect, .. } = row.laid.items.get(*at)? else {
                return None;
            };
            return Some((self.y + rect.y, rect.h));
        }
        self.holds(key).then_some((self.y, self.h))
    }
}

/// 相邻两行之间按种类而定的间距类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Gap {
    /// 按钮。
    Button,
    /// 标题。
    Heading,
    /// 其余节点。
    Other,
}

/// 一个块排好的各行。
#[derive(Debug)]
pub(crate) struct Laid {
    anchors: Vec<(Arc<str>, f32, f32)>,
    fields: Vec<FieldSlot>,
    sections: Vec<u64>,
    /// 各行，位置相对块的上沿。
    pub rows: Vec<PageRow>,
    /// 按绘制顺序分组的纵向范围，横排子列的行可以重叠。
    bounds: Vec<(f32, f32)>,
    /// 这个块依赖的图片，重用排版结果时一并保留。
    pub images: HashMap<ImageId, MediaSource>,
    /// 块的高度（逻辑像素）。
    pub h: f32,
}

impl Laid {
    fn bounds(rows: &[PageRow]) -> Vec<(f32, f32)> {
        if rows.len() <= 16 {
            return Vec::new();
        }
        let leaves = rows.len().div_ceil(16).next_power_of_two();
        let mut bounds = vec![(f32::INFINITY, f32::NEG_INFINITY); leaves * 2];
        for (slot, group) in bounds[leaves..].iter_mut().zip(rows.chunks(16)) {
            for row in group {
                slot.0 = slot.0.min(row.y);
                slot.1 = slot.1.max(row.y + row.h);
            }
        }
        for at in (1..leaves).rev() {
            let (a, b) = (bounds[2 * at], bounds[2 * at + 1]);
            bounds[at] = (a.0.min(b.0), a.1.max(b.1));
        }
        bounds
    }

    /// 按原绘制顺序访问与视口相交的行。
    pub(crate) fn visible(&self, top: f32, bottom: f32, mut draw: impl FnMut(&PageRow)) {
        self.visit(1, top, bottom, &mut |_, row| draw(row));
    }

    fn visit(&self, at: usize, top: f32, bottom: f32, draw: &mut impl FnMut(usize, &PageRow)) {
        if let Some(&(lo, hi)) = self.bounds.get(at)
            && (lo >= bottom || hi <= top)
        {
            return;
        }
        let leaves = (self.bounds.len() / 2).max(1);
        if at < leaves {
            self.visit(at * 2, top, bottom, draw);
            self.visit(at * 2 + 1, top, bottom, draw);
        } else {
            let first = (at - leaves) * 16;
            for (i, row) in self.rows[first..(first + 16).min(self.rows.len())]
                .iter()
                .enumerate()
            {
                if row.y < bottom && row.y + row.h > top {
                    draw(first + i, row);
                }
            }
        }
    }

    /// 按文档顺序遍历各级容器内的行，用于核对排版缓存和链接。
    pub(crate) fn all_rows(&self) -> impl Iterator<Item = &PageRow> + Clone {
        let mut rows = self.rows.iter();
        let mut parents = Vec::new();
        std::iter::from_fn(move || {
            loop {
                if let Some(row) = rows.next() {
                    if let RowKind::Container { content, .. } = &row.kind {
                        parents.push(rows.clone());
                        rows = content.rows.iter();
                    }
                    return Some(row);
                }
                rows = parents.pop()?;
            }
        })
    }

    /// 从内到外调整滚动位置，将目标在容器内可见的部分交给外层。
    fn locate(
        &self,
        key: &str,
        option: Option<u16>,
        view: &mut PageView,
        end: bool,
    ) -> Option<(f32, f32)> {
        for row in &self.rows {
            if let RowKind::Container {
                key: id,
                content,
                pad,
                ..
            } = &row.kind
            {
                let Some((top, h)) = content.locate(key, option, view, end) else {
                    continue;
                };
                let room = row.h - 2.0 * pad;
                let max = (content.h - room).max(0.0);
                let mut offset = 0.0;
                if let Some(id) = id
                    && max > 0.0
                {
                    let old = view.offsets.get(id).copied().unwrap_or_default();
                    offset = expose(old, top, h, room, end).clamp(0.0, max);
                    if old != offset {
                        view.offsets.insert(id.clone(), offset);
                        view.geometry += 1;
                    }
                }
                return Some((row.y + pad + (top - offset).max(0.0), h.min(room)));
            }
            if let Some(span) = row.focus_box(key, option) {
                return Some(span);
            }
        }
        self.anchors
            .iter()
            .find(|(id, ..)| &**id == key)
            .map(|&(_, y, h)| (y, h))
    }

    /// 各行用到的排版缓存条目，见 [`Memo::sweep`]。
    fn memo_keys(&self) -> impl Iterator<Item = &[u64]> + Clone {
        self.all_rows().filter_map(|row| match &row.kind {
            RowKind::Typeset(row) => Some(&*row.laid.memo),
            _ => None,
        })
    }
}

/// 排版引擎的排版缓存，包一层以便布局派生 `Debug`。
#[derive(Default)]
struct PageMemo(Memo);

impl std::fmt::Debug for PageMemo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PageMemo")
            .field("entries", &self.0.len())
            .finish()
    }
}

/// 页面中的一个块：一个顶层节点，或相邻的一串顶层按钮。
#[derive(Debug, Clone)]
pub(crate) struct TopBlock {
    /// 上沿距正文列上沿的距离（逻辑像素）。
    pub y: f32,
    /// 排好的各行。
    pub laid: Arc<Laid>,
}

/// 决定排版结果的字体参数：正文字号和界面字体的一项度量。字体设置改变时布局随之重排。
pub(crate) type PageFont = [f32; 2];

/// 布局所依据的内容和尺寸，相同时布局仍然有效。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct LayoutKey {
    /// 内容的版本号。
    pub revision: u64,
    /// 显示状态的版本号。
    pub view: u64,
    /// 正文列的宽度（逻辑像素）。
    pub width: f32,
    /// 字体参数。
    pub font: PageFont,
    /// 配色的标识：排版引擎把颜色算进了排版结果，换配色时随之重排。
    pub theme: u64,
    /// 进程图片库的版本号。
    pub images: u64,
}

/// 排版时一个多行输入框的宽度和高度。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct FieldSlot {
    /// 输入框标识。
    pub id: Arc<str>,
    /// 宽度（逻辑像素）。
    pub width: f32,
    /// 按内容折行后的高度（逻辑像素）。
    pub h: f32,
}

/// 多行输入框的排版结果。
#[derive(Debug)]
pub(crate) struct FieldLines {
    /// 文字版本号。
    pub revision: u64,
    /// 可用宽度。
    pub width: f32,
    /// 绘制字体。
    pub font: Font,
    /// 缩放比例。
    pub scale: f32,
    /// 字符格宽度。
    pub cell: f32,
    /// 组字起点、光标位置和文字。
    pub preedit: Option<(usize, Option<usize>, String)>,
    /// 折好的行。
    pub wrap: crate::field::AreaWrap,
}

/// 由窗格布局持有的输入框绘制缓存。
#[derive(Debug, Default)]
pub(crate) struct FieldPaint {
    /// 此输入框在标签中的位置。
    pub index: usize,
    /// 折行结果。
    pub lines: Option<FieldLines>,
    /// 文字版本、语言与逐字节词法类别。
    pub tokens: Option<(u64, Arc<str>, Vec<winc_syntax::TokenKind>)>,
    /// 后台窗格的输入几何。
    pub geometry: crate::field::FieldView,
}

/// 一个页面的布局。
#[derive(Debug)]
pub(crate) struct PageLayout {
    /// 页面所在标签的文档标识。
    pub doc: DocumentId,
    /// 后台窗格保留独立的宽度和输入几何，前台使用输入框自身的几何。
    pub background: Option<winc_editor::panes::PaneId>,
    /// 内容左沿、页面原点及绘制比例。
    pub placement: (f32, f32, f32),
    /// 各输入框的绘制缓存。
    pub wraps: HashMap<String, FieldPaint>,
    /// 仅保存当前布局中需要截短的标签，按可用宽度和原文查找。
    pub labels: HashMap<u32, HashMap<String, String>>,
    /// 滑块和播放控件的读数按取值缓存。
    pub readouts: HashMap<Arc<str>, (crate::app::plugins::pages::controls::Thumbs, String)>,
    /// 绘制时可见项序号的缓冲区。
    pub shown: Vec<u32>,
    /// 排版所依据的内容和尺寸。
    pub key: LayoutKey,
    /// 排版时各多行输入框的宽度和高度，按文档顺序。
    pub fields: Vec<FieldSlot>,
    /// 各块，按位置从上到下排列。
    pub blocks: Vec<TopBlock>,
    /// 可以重用的块，键为块的内容散列。
    cache: HashMap<u64, Arc<Laid>>,
    sections: HashMap<u64, typeset::Section>,
    named: HashMap<Arc<str>, Option<u64>>,
    /// 剩余排版块在下一帧继续。
    pub pending: bool,
    dependencies: HashMap<ImageId, Vec<u64>>,
    drawn: bool,
    /// 排版引擎的排版缓存，宽度、字体和配色都不变时跨次排版保留。
    memo: PageMemo,
    /// 全部块的总高度（逻辑像素），不含上下留白。
    pub height: f32,
    /// 上次绘制时内容滚动的上限（逻辑像素）。
    pub max_scroll: f32,
    /// 页面和各层容器的可见滚动条。
    pub bars: PageBars,
}

/// 返回编辑区 `area` 中正文列的左边、宽度和上下留白（逻辑像素）。
pub(crate) fn page_column(area: Rect, wide: bool) -> (f32, f32, f32) {
    let pad = if area.w >= 600.0 { PAD } else { PAD_NARROW };
    let width = (area.w - pad * 2.0)
        .clamp(1.0, if wide { 1200.0 } else { MAX_WIDTH })
        .floor();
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

fn expose(scroll: f32, top: f32, height: f32, room: f32, end: bool) -> f32 {
    let bottom = top + height - room;
    if end && bottom > top {
        bottom
    } else {
        scroll.max(bottom).min(top)
    }
}

impl PageLayout {
    /// 根据当前布局定位节点，必要时先滚动各级容器。
    pub(crate) fn reveal(
        &self,
        page: &mut crate::app::plugins::pages::PluginPage,
        key: &str,
        end: bool,
        (height, pad): (f32, f32),
    ) {
        let option = page.option_cursor(key);
        for block in &self.blocks {
            if let Some((y, h)) = block.laid.locate(key, option, &mut page.view, end) {
                page.scroll = expose(
                    page.scroll,
                    block.y + y,
                    h,
                    (height - 2.0 * pad).max(1.0),
                    end,
                )
                .clamp(0.0, self.max_scroll);
                break;
            }
        }
    }

    /// 图片库变化后只核对本布局引用的名称。
    pub(crate) fn refresh_assets(&mut self, revision: u64, measure: &dyn PageMeasure) {
        if self.key.images != revision
            && self
                .named
                .iter()
                .all(|(name, old)| measure.asset(name) == *old)
        {
            self.key.images = revision;
        }
    }

    /// 按 `key` 中的宽度和字体排出内容 `tree`，标签组按显示状态 `view` 打开子节点。
    ///
    /// `old` 是这个页面上一次的布局，宽度和字体相同时内容散列未变的块直接重用。
    pub(crate) fn new(
        doc: DocumentId,
        (tree, view): (&PageTree, &PageView),
        key: LayoutKey,
        old: Option<PageLayout>,
        measure: &mut dyn PageMeasure,
    ) -> PageLayout {
        let (cache, mut memo, sections) = match old {
            Some(old)
                if old.key.width == key.width
                    && old.key.font == key.font
                    && old.key.theme == key.theme =>
            {
                (old.cache, old.memo, old.sections)
            }
            _ => (HashMap::new(), PageMemo::default(), HashMap::new()),
        };
        memo.0.prepare(winc_typeset::memo_key(|hasher| {
            use std::hash::Hash;
            (key.width.to_bits(), key.font.map(f32::to_bits), key.theme).hash(hasher);
        }));
        let mut flow = Flow {
            m: measure,
            view,
            memo: &mut memo.0,
            size: key.font[0],
            width: key.width,
            fields: Vec::new(),
            anchors: Vec::new(),
            sections,
            used: Vec::new(),
            remaining: 128,
            pending: false,
        };
        let mut named = HashMap::new();
        let mut fields = Vec::new();
        let mut live = HashSet::new();
        let mut fresh: HashMap<u64, Arc<Laid>> = HashMap::new();
        let mut blocks = Vec::new();
        let mut dependencies: HashMap<ImageId, Vec<u64>> = HashMap::new();
        let (mut y, mut prev) = (0.0, None);
        for range in block_ranges(&tree.roots) {
            let hash = block_key(
                &tree.roots,
                range.clone(),
                view,
                &mut |source| match source {
                    MediaSource::Key(name, _) => named
                        .entry(name.clone())
                        .or_insert_with(|| flow.m.asset(name))
                        .unwrap_or_default(),
                    MediaSource::Blob(blob) => blob.hash,
                },
            );
            let (first, last) = (
                gap_kind(&tree.roots[range.start]),
                gap_kind(&tree.roots[range.end - 1]),
            );
            let reused = fresh
                .get(&hash)
                .or_else(|| cache.get(&hash))
                .filter(|laid| {
                    laid.fields
                        .iter()
                        .all(|s| flow.m.field(&s.id, s.width) == s.h)
                });
            let laid = match reused {
                Some(laid) => Arc::clone(laid),
                None => Arc::new(flow.block(&tree.roots, range)),
            };
            for path in laid.images.keys() {
                dependencies.entry(*path).or_default().push(hash);
            }
            fields.extend_from_slice(&laid.fields);
            live.extend(laid.sections.iter().copied());
            if !flow.pending {
                fresh.insert(hash, Arc::clone(&laid));
            }
            if let Some(prev) = prev {
                y += between(prev, first);
            }
            let h = laid.h;
            blocks.push(TopBlock { y, laid });
            y += h;
            prev = Some(last);
            if flow.pending {
                break;
            }
        }
        let pending = flow.pending;
        let mut sections = flow.sections;
        sections.retain(|key, _| live.contains(key));
        memo.0
            .sweep(fresh.values().flat_map(|laid| laid.memo_keys()));
        PageLayout {
            doc,
            background: None,
            placement: (0.0, 0.0, 1.0),
            wraps: HashMap::new(),
            labels: HashMap::new(),
            readouts: HashMap::new(),
            shown: Vec::new(),
            key,
            fields,
            blocks,
            dependencies,
            drawn: false,
            cache: fresh,
            named,
            pending,
            sections,
            memo,
            height: y,
            max_scroll: 0.0,
            bars: PageBars::default(),
        }
    }
}

/// 把 `text` 按换行分段，每段按宽度 `width` 折成几行。
fn wrap_lines(text: &str, width: f32, font: Font, measure: &mut dyn PageMeasure) -> Vec<String> {
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let paragraph = paragraph.trim_end_matches('\r');
        let wrapped = wrap_text(paragraph, width, |piece| measure.text(font, piece));
        lines.extend(wrapped.into_iter().map(str::to_owned));
    }
    lines
}

/// 各个页面最近一次排好的布局。
#[derive(Debug, Default)]
pub(crate) struct PageLayouts {
    entries: Vec<PageLayout>,
}

impl PageLayouts {
    /// 取出页面 `doc` 的布局，绘制后用 [`PageLayouts::put`] 放回。
    pub(crate) fn take(
        &mut self,
        doc: DocumentId,
        background: Option<winc_editor::panes::PaneId>,
    ) -> Option<PageLayout> {
        let index = self
            .entries
            .iter()
            .position(|layout| layout.doc == doc && layout.background == background)?;
        Some(self.entries.remove(index))
    }

    /// 绘制结束后再清理本帧未用的布局。
    pub(crate) fn put(&mut self, mut layout: PageLayout) {
        layout.drawn = true;
        self.entries.push(layout);
    }

    /// 保留各个可见窗格的布局及最近用过的少量后台布局。
    pub(crate) fn finish(&mut self) {
        let mut drop = self
            .entries
            .iter()
            .filter(|l| !l.drawn)
            .count()
            .saturating_sub(CACHED);
        self.entries.retain_mut(|layout| {
            if !layout.drawn && drop != 0 {
                drop -= 1;
                return false;
            }
            if !layout.drawn {
                layout.bars = PageBars::default();
            }
            layout.drawn = false;
            true
        });
    }

    /// 仅使使用该图片尺寸的布局及其对应块失效。
    pub(crate) fn invalidate_image(&mut self, path: ImageId) {
        for layout in &mut self.entries {
            if let Some(keys) = layout.dependencies.get(&path) {
                layout.key.revision = 0;
                for key in keys {
                    layout.cache.remove(key);
                }
            }
        }
    }

    /// 丢弃页面 `doc` 的布局。
    pub(crate) fn forget(&mut self, doc: DocumentId) {
        self.entries.retain(|layout| layout.doc != doc);
    }

    /// 仅在布局版本与当前页面相符时使用缓存的文字坐标。
    pub(crate) fn text_layout(
        &mut self,
        doc: DocumentId,
        revision: u64,
        view: u64,
    ) -> Option<&mut PageLayout> {
        self.entries.iter_mut().find(|l| {
            l.doc == doc
                && l.background.is_none()
                && l.key.revision == revision
                && l.key.view == view
        })
    }

    /// 返回页面当前前台布局。
    pub(crate) fn current(&self, doc: DocumentId) -> Option<&PageLayout> {
        self.entries
            .iter()
            .find(|layout| layout.doc == doc && layout.background.is_none())
    }

    /// 返回页面 `doc` 内容滚动的上限（逻辑像素），还没有绘制过时为 0。
    pub(crate) fn max_scroll(&self, doc: DocumentId) -> f32 {
        self.current(doc).map_or(0.0, |layout| layout.max_scroll)
    }
}
