//! 页面内容的节点树：节点的种类、标识和散列，标识索引，以及按标识替换节点。

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::controls::{Caption, InputKind, Widget};
use super::media::{Anim, Media};
use super::typeset::{MAX_PAGE_CELLS, Typeset};
use super::{LinkTarget, URL_KEY};

/// 一个页面最多的节点数，嵌套的节点也计入。
pub(crate) const MAX_NODES: usize = 4096;
/// 容器（`box` 和 `tabs`）最多嵌套的层数。
pub(crate) const MAX_DEPTH: usize = 8;
/// 一个页面最多的控件数，含标识链接、标签组和动画。
pub(crate) const MAX_CONTROLS: usize = 512;
/// 一个页面最多的输入框数。
pub(crate) const MAX_INPUTS: usize = 64;
/// 一个页面中全部节点的文字合计最多的字符数。
pub(crate) const MAX_PAGE_TEXT: usize = 1_000_000;
/// 没有标识的标签组的焦点键在 [`URL_KEY`] 之后的第二个字符，网址中不会有这个字符。
const PATH_KEY: char = '\u{1}';

/// 已经用过的内容版本号，每棵新的或改过的树取下一个，全窗口唯一。
static REVISIONS: AtomicU64 = AtomicU64::new(0);

/// 返回一个新的内容版本号。
fn next_revision() -> u64 {
    REVISIONS.fetch_add(1, Ordering::Relaxed) + 1
}

/// 文字的提示色调：圆角的底色和进度条的颜色。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Tone {
    /// 说明。
    Info,
    /// 成功。
    Success,
    /// 警告。
    Warning,
    /// 错误。
    Error,
}

impl Tone {
    /// 按名称读取色调，名称未知时为 `None`。
    pub(crate) fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "info" => Self::Info,
            "success" => Self::Success,
            "warning" => Self::Warning,
            "error" => Self::Error,
            _ => return None,
        })
    }
}

/// 文字段的颜色，绘制时才换成界面颜色。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum SpanColor {
    /// 终端 16 色之一，按主题的终端颜色绘制。
    Ansi(u8),
    /// 原样绘制的 `0xRRGGBB` 颜色。
    Rgb(u32),
}

/// 一段文字的样式。
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub(crate) struct SpanStyle {
    /// 字色，没有时用正文色。
    pub fg: Option<SpanColor>,
    /// 底色。
    pub bg: Option<SpanColor>,
    /// 粗体。
    pub bold: bool,
    /// 斜体。
    pub italic: bool,
    /// 下划线。
    pub underline: bool,
    /// 删除线。
    pub strike: bool,
    /// 淡色：字色向底色调和一半。
    pub dim: bool,
    /// 点击时的去向。
    pub link: Option<LinkTarget>,
}

/// 富文本中的一段：从上一段的结尾到 `end`（字节）的文字使用 `style`。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct Span {
    /// 这一段在全文中结束的字节位置。
    pub end: usize,
    /// 样式。
    pub style: SpanStyle,
}

/// 带样式的文字。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct RichText {
    /// 各段文字连在一起的全文，可以含换行。
    pub text: String,
    /// 各段，按位置排列，最后一段在全文的结尾结束。
    pub spans: Vec<Span>,
    /// 是否用等宽字体，按字折行。
    pub mono: bool,
    /// 没有字色的文字是否用次要颜色。
    pub muted: bool,
    /// 色调，有时文字带着色的圆角底色。
    pub tone: Option<Tone>,
}

impl RichText {
    /// 依次返回各段的字节范围和样式。
    pub(crate) fn runs(&self) -> impl Iterator<Item = (Range<usize>, &SpanStyle)> {
        let mut start = 0;
        self.spans.iter().map(move |span| {
            let range = start..span.end;
            start = span.end;
            (range, &span.style)
        })
    }
}

/// 节点的种类和内容。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum NodeKind {
    /// 标题。
    Heading(String),
    /// 按宽度换行的段落。
    Text(String),
    /// 用次要颜色绘制的段落。
    Muted(String),
    /// 带样式、等宽或色调的段落。
    Rich(RichText),
    /// 等宽的代码块。
    Code {
        /// 代码。
        text: String,
        /// 语言标识，没有指定时为空串。
        language: String,
    },
    /// 链接。
    Link {
        /// 链接文字。
        text: String,
        /// 点击时的去向。
        target: LinkTarget,
    },
    /// 无序或有序的列表。
    List {
        /// 各项的文字。
        items: Vec<String>,
        /// 是否带序号。
        ordered: bool,
    },
    /// 进度条。
    Progress {
        /// 进度，千分之几，范围 0 到 1000。
        permille: u16,
        /// 条上方的说明，可以为空串。
        text: String,
        /// 条的色调，没有时用强调色。
        tone: Option<Tone>,
    },
    /// 按钮。`id` 在点击时发回插件。
    Button {
        /// 插件给出的按钮标识。
        id: String,
        /// 按钮文字。
        text: String,
        /// 是否用强调色绘制。
        primary: bool,
        /// 是否不可点击。
        disabled: bool,
        /// 悬停时的提示。
        tooltip: Option<String>,
    },
    /// 带说明的交互控件。
    Control(Caption, Widget),
    /// 输入框。文字由 Winc 保管，见 [`super::PageField`]。
    Input {
        /// 输入框的说明和可用状态。
        caption: Caption,
        /// 文字类型。
        kind: InputKind,
        /// 代码框的语言标识，未指定语言时为空串，普通输入框为 `None`。
        language: Option<Arc<str>>,
        /// 插件给出的输入框标识。
        id: String,
        /// 插件给出的取值。
        value: String,
        /// 没有文字时显示的提示，可以为空串。
        placeholder: String,
        /// 是否可以输入多行。
        multiline: bool,
    },
    /// 分隔线。
    Separator,
    /// Markdown、公式或表格，由排版引擎排版。
    Typeset(Typeset),
    /// 图片或 SVG。
    Media(Media),
    /// 逐帧播放的图片或 SVG，带播放条。
    Anim(Anim),
    /// 把子节点排成一列或一行的容器。
    Box {
        /// 是否横排。横排时放不下的子节点换到下一行。
        row: bool,
        /// 子节点之间的间距（逻辑像素），没有时按节点种类而定。
        gap: Option<u16>,
        /// 子节点。
        children: Vec<PageNode>,
    },
    /// 每次只显示一个子节点的标签组或折叠面板。
    Tabs {
        /// 是否为折叠面板，否则为标签组。
        accordion: bool,
        /// 各子节点的标题。
        titles: Vec<String>,
        /// 插件给出的打开的子节点，折叠面板可以都不打开。
        selected: Option<u16>,
        /// 子节点。
        children: Vec<PageNode>,
    },
}

/// 页面中的一个节点。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PageNode {
    /// 节点在页面中的标识，页面内唯一，`winc/update` 据此找到节点。
    pub id: Option<Arc<str>>,
    /// 标识和内容（含子节点）的散列。
    pub hash: u64,
    /// 种类和内容。
    pub kind: NodeKind,
}

impl Hash for PageNode {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u64(self.hash);
    }
}

impl From<NodeKind> for PageNode {
    fn from(kind: NodeKind) -> Self {
        Self::new(None, kind)
    }
}

impl PageNode {
    /// 创建标识为 `id` 的节点并算出散列。子节点的散列须已算好。
    pub(crate) fn new(id: Option<Arc<str>>, kind: NodeKind) -> Self {
        let mut node = Self { id, hash: 0, kind };
        node.rehash();
        node
    }

    /// 按标识、内容和子节点的散列重新计算散列。
    pub(crate) fn rehash(&mut self) {
        let mut hasher = DefaultHasher::new();
        self.id.hash(&mut hasher);
        self.kind.hash(&mut hasher);
        self.hash = hasher.finish();
    }

    /// 子节点，不是容器时为空。
    pub(crate) fn children(&self) -> &[PageNode] {
        match &self.kind {
            NodeKind::Box { children, .. } | NodeKind::Tabs { children, .. } => children,
            _ => &[],
        }
    }

    /// 子节点，可修改，不是容器时为 `None`。
    fn children_mut(&mut self) -> Option<&mut Vec<PageNode>> {
        match &mut self.kind {
            NodeKind::Box { children, .. } | NodeKind::Tabs { children, .. } => Some(children),
            _ => None,
        }
    }
}

impl NodeKind {
    /// 是否为容器。
    pub(crate) fn is_container(&self) -> bool {
        matches!(self, Self::Box { .. } | Self::Tabs { .. })
    }

    /// 是否为计入 [`MAX_CONTROLS`] 的控件。
    pub(crate) fn is_control(&self) -> bool {
        matches!(
            self,
            Self::Button { .. }
                | Self::Input { .. }
                | Self::Control(..)
                | Self::Tabs { .. }
                | Self::Anim(_)
                | Self::Link {
                    target: LinkTarget::Click(_),
                    ..
                }
        )
    }

    /// 节点自身的文字（不含子节点）的字符数，计入页面的文字总量。
    pub(crate) fn text_len(&self) -> usize {
        let count = |text: &String| text.chars().count();
        match self {
            NodeKind::Heading(text) | NodeKind::Text(text) | NodeKind::Muted(text) => count(text),
            NodeKind::Rich(rich) => count(&rich.text),
            NodeKind::Code { text, .. }
            | NodeKind::Link { text, .. }
            | NodeKind::Progress { text, .. } => count(text),
            NodeKind::Button { text, tooltip, .. } => {
                count(text) + tooltip.as_ref().map_or(0, count)
            }
            NodeKind::List { items, .. } => items.iter().map(count).sum(),
            // 代码框的初始文字计入页面总量，普通输入框只计入说明和提示。
            NodeKind::Input {
                placeholder,
                caption,
                language,
                value,
                ..
            } => {
                count(placeholder) + caption.chars() + language.as_ref().map_or(0, |_| count(value))
            }
            NodeKind::Control(caption, widget) => {
                caption.chars()
                    + match widget {
                        Widget::Select { options, .. } => options.iter().map(count).sum(),
                        _ => 0,
                    }
            }
            NodeKind::Tabs { titles, .. } => titles.iter().map(count).sum(),
            NodeKind::Typeset(typeset) => typeset.chars,
            NodeKind::Media(media) => media.text_len(),
            NodeKind::Anim(anim) => {
                let labels = anim.labels.iter().map(count).sum::<usize>();
                labels + anim.frames.iter().map(Media::text_len).sum::<usize>()
            }
            NodeKind::Separator | NodeKind::Box { .. } => 0,
        }
    }

    /// 节点中表格的单元格数，计入页面的单元格总量。
    pub(crate) fn cell_count(&self) -> usize {
        match self {
            NodeKind::Typeset(typeset) => typeset.cells,
            _ => 0,
        }
    }
}

/// 标签组的焦点键：有标识时为标识，否则为 [`URL_KEY`]、[`PATH_KEY`] 加上节点在树中的位置。
pub(crate) fn tabs_key<'a>(id: Option<&'a Arc<str>>, path: &[u16]) -> Cow<'a, str> {
    match id {
        Some(id) => Cow::Borrowed(id),
        None => {
            let mut key = format!("{URL_KEY}{PATH_KEY}");
            for (i, at) in path.iter().enumerate() {
                if i > 0 {
                    key.push('.');
                }
                key.push_str(&at.to_string());
            }
            Cow::Owned(key)
        }
    }
}

/// `winc/update` 没有生效的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UpdateError {
    /// 页面中没有这个标识。
    Missing,
    /// 替换后页面会超出节点、层数、文字或控件的上限，值为新节点的节点数。
    TooLarge(usize),
}

/// 页面的内容：顶层节点、标识索引、散列和版本号。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PageTree {
    /// 顶层的节点，自上而下排列。
    pub roots: Vec<PageNode>,
    /// 全部顶层节点的散列合在一起的散列。
    pub hash: u64,
    /// 内容的版本号，每棵新的或改过的树各不相同，布局据此判断是否重排。
    pub revision: u64,
    /// 内容中是否有动画节点（含未显示的标签页中的），没有时不必为播放做任何事。
    pub animated: bool,
    /// 全部播放控件的标识，含未显示的子节点。
    pub players: Vec<Arc<str>>,
    /// 各标识所在的位置：从顶层起每一层的序号。
    ids: HashMap<Arc<str>, Box<[u16]>>,
}

impl PageTree {
    /// 由顶层节点创建内容，标识须已去重。
    pub(crate) fn new(roots: Vec<PageNode>) -> Self {
        let mut tree = Self {
            roots,
            hash: 0,
            revision: 0,
            animated: false,
            players: Vec::new(),
            ids: HashMap::new(),
        };
        tree.finish();
        tree
    }

    /// 内容变化之后重新算出散列、重建标识索引并取新的版本号。
    fn finish(&mut self) {
        let mut hasher = DefaultHasher::new();
        self.roots.hash(&mut hasher);
        self.hash = hasher.finish();
        self.ids.clear();
        let mut path = Vec::new();
        self.players.clear();
        index(&self.roots, &mut path, &mut self.ids, &mut self.players);
        self.animated = has_anim(&self.roots);
        self.revision = next_revision();
    }

    /// 按标识在索引中查找节点。
    pub(crate) fn find(&self, id: &str) -> Option<&PageNode> {
        node_at(&self.roots, self.ids.get(id)?)
    }

    /// 标识是否属于指定的子树。
    pub(in crate::app::plugins) fn under(&self, root: &str, id: &str) -> bool {
        self.ids
            .get(root)
            .is_some_and(|path| self.ids.get(id).is_some_and(|p| p.starts_with(path)))
    }

    /// 是否有标识为 `id` 的节点。
    pub(crate) fn contains(&self, id: &str) -> bool {
        self.ids.contains_key(id)
    }

    /// 把标识为 `id` 的节点换成 `node`，`node` 为 `None` 时去掉它。
    ///
    /// 没有标识的新节点沿用 `id`。新节点中与页面其余部分重复的标识被去掉，沿途各层的散列
    /// 随之更新。替换后超出页面上限时不做改动。
    ///
    /// # Errors
    ///
    /// 页面中没有这个标识，或替换后超出上限时返回原因。
    pub(crate) fn update(&mut self, id: &str, node: Option<PageNode>) -> Result<(), UpdateError> {
        let path: Vec<u16> = self.ids.get(id).ok_or(UpdateError::Missing)?.to_vec();
        let node = match node {
            Some(mut node) => {
                let mut taken: HashSet<Arc<str>> = self.ids.keys().cloned().collect();
                if let Some(old) = node_at(&self.roots, &path) {
                    forget_ids(old, &mut taken);
                }
                if node.id.as_ref().is_some_and(|own| taken.contains(own)) {
                    node.id = None;
                }
                let own = Arc::clone(node.id.get_or_insert_with(|| Arc::from(id)));
                taken.insert(own);
                strip_ids(&mut node, &taken);
                node.rehash();
                Some(node)
            }
            None => None,
        };
        let size = node
            .as_ref()
            .map_or(0, |node| count_nodes(std::slice::from_ref(node)));
        let added = node.is_some();
        let old = replace_at(&mut self.roots, &path, node).ok_or(UpdateError::Missing)?;
        if added && !within_limits(&self.roots) {
            replace_at(&mut self.roots, &path, Some(old));
            return Err(UpdateError::TooLarge(size));
        }
        self.finish();
        Ok(())
    }
}

/// 把 `nodes` 中各标识的位置记入 `ids`，`path` 为 `nodes` 所在的位置。
fn index(
    nodes: &[PageNode],
    path: &mut Vec<u16>,
    ids: &mut HashMap<Arc<str>, Box<[u16]>>,
    players: &mut Vec<Arc<str>>,
) {
    for (at, node) in nodes.iter().enumerate() {
        path.push(at as u16);
        if let Some(id) = &node.id {
            if matches!(node.kind, NodeKind::Control(_, Widget::Play { .. })) {
                players.push(id.clone());
            }
            ids.entry(Arc::clone(id))
                .or_insert_with(|| path.as_slice().into());
        }
        index(node.children(), path, ids, players);
        path.pop();
    }
}

/// `nodes` 及其子节点中是否有动画节点。
fn has_anim(nodes: &[PageNode]) -> bool {
    (nodes.iter()).any(|node| matches!(node.kind, NodeKind::Anim(_)) || has_anim(node.children()))
}

/// 位置 `path` 上的节点。
fn node_at<'a>(nodes: &'a [PageNode], path: &[u16]) -> Option<&'a PageNode> {
    let (&first, rest) = path.split_first()?;
    let node = nodes.get(usize::from(first))?;
    match rest.is_empty() {
        true => Some(node),
        false => node_at(node.children(), rest),
    }
}

/// 把位置 `path` 上的节点换成 `node`（为 `None` 时去掉），沿途各层重新计算散列，返回原来的
/// 节点。没有这个位置时不做改动。
fn replace_at(nodes: &mut Vec<PageNode>, path: &[u16], node: Option<PageNode>) -> Option<PageNode> {
    let (&first, rest) = path.split_first()?;
    let at = usize::from(first);
    if rest.is_empty() {
        if at >= nodes.len() {
            return None;
        }
        return Some(match node {
            Some(node) => std::mem::replace(&mut nodes[at], node),
            None => nodes.remove(at),
        });
    }
    let parent = nodes.get_mut(at)?;
    let old = replace_at(parent.children_mut()?, rest, node);
    parent.rehash();
    old
}

/// 从 `taken` 中去掉 `node` 及其子节点的标识。
fn forget_ids(node: &PageNode, taken: &mut HashSet<Arc<str>>) {
    if let Some(id) = &node.id {
        taken.remove(id);
    }
    for child in node.children() {
        forget_ids(child, taken);
    }
}

/// 去掉 `node` 的子节点中已在 `taken` 中的标识并重新计算受影响的散列，返回是否有改动。
fn strip_ids(node: &mut PageNode, taken: &HashSet<Arc<str>>) -> bool {
    let mut changed = false;
    if let Some(children) = node.children_mut() {
        for child in children {
            let mut dropped = child.id.as_ref().is_some_and(|id| taken.contains(id));
            if dropped {
                child.id = None;
            }
            dropped |= strip_ids(child, taken);
            if dropped {
                child.rehash();
                changed = true;
            }
        }
    }
    changed
}

/// `nodes` 及其子节点的节点数。
pub(crate) fn count_nodes(nodes: &[PageNode]) -> usize {
    (nodes.iter())
        .map(|node| 1 + count_nodes(node.children()))
        .sum()
}

/// 页面是否在节点数、层数、文字总量、控件数和输入框数的上限之内，输入框标识是否不重复。
fn within_limits(roots: &[PageNode]) -> bool {
    /// 已经数过的量。
    #[derive(Default)]
    struct Tally<'a> {
        nodes: usize,
        text: usize,
        cells: usize,
        controls: usize,
        inputs: HashSet<&'a str>,
    }
    fn walk<'a>(nodes: &'a [PageNode], depth: usize, tally: &mut Tally<'a>) -> bool {
        for node in nodes {
            if matches!(node.kind, NodeKind::Control(..) | NodeKind::Input { .. })
                && node.id.is_none()
            {
                return false;
            }
            tally.nodes += 1;
            tally.text += node.kind.text_len();
            tally.cells += node.kind.cell_count();
            tally.controls += usize::from(node.kind.is_control());
            if let NodeKind::Input { id, .. } = &node.kind
                && (node.id.as_deref() != Some(id) || !tally.inputs.insert(id))
            {
                return false;
            }
            let container = node.kind.is_container();
            if container && (depth >= MAX_DEPTH || !walk(node.children(), depth + 1, tally)) {
                return false;
            }
        }
        true
    }
    let mut tally = Tally::default();
    walk(roots, 0, &mut tally)
        && tally.nodes <= MAX_NODES
        && tally.text <= MAX_PAGE_TEXT
        && tally.cells <= MAX_PAGE_CELLS
        && tally.controls <= MAX_CONTROLS
        && tally.inputs.len() <= MAX_INPUTS
}

#[cfg(test)]
mod tests;
