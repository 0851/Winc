//! 页面节点的读取：校验插件给出的节点树，按上限截取，标识去重。在读取线程中调用。

use std::collections::HashSet;
use std::sync::Arc;

use winc_config::Json;

mod controls;
mod media;
mod typeset;

pub(in crate::app::plugins) use media::{decode, image_mime, valid_key};

use super::messages::{MAX_TEXT, clip, openable, plain, valid_id};
use crate::app::plugins::pages::controls::{HIGH, InputKind};
use crate::app::plugins::pages::{
    LinkTarget, MAX_CODE_TEXT, MAX_CONTROLS, MAX_DEPTH, MAX_FIELD_TEXT, MAX_INPUTS, MAX_NODES,
    MAX_PAGE_CELLS, MAX_PAGE_TEXT, NodeKind, PageNode, RichText, Span, SpanColor, SpanStyle, Tone,
    URL_KEY,
};
use crate::theme::ANSI_KEYS;

/// 一条消息中最多检查的节点数，无效节点和嵌套的节点也计入。
const MAX_SCANNED: usize = 4 * MAX_NODES;
/// 节点标识最多的字符数，更长的标识被忽略。
pub(super) const MAX_ID: usize = 128;
/// 段落最多保留的字符数。
const MAX_RICH: usize = 100_000;
/// 一个段落最多的文字段数。
const MAX_SPANS: usize = 10_000;
/// 悬停提示最多保留的字符数。
const MAX_TOOLTIP: usize = 500;
/// 代码块的语言标识最多保留的字符数。
const MAX_LANGUAGE: usize = 32;
/// 列表最多的项数，更长的列表被忽略。
const MAX_LIST_ITEMS: usize = 100;
/// 标签组最多的子节点数，更多的子节点被略去。
const MAX_TABS: usize = 64;
/// 容器子节点之间间距的上限（逻辑像素）。
const MAX_GAP: f64 = 64.0;

/// 读取节点时的计数：各项上限剩余的量和已用过的标识。
#[derive(Debug)]
pub(super) struct Reader {
    /// 还可以保留的文字字符数。
    text: usize,
    /// 还可以保留的表格单元格数。
    cells: usize,
    /// 已保留的节点数。
    nodes: usize,
    /// 已检查的节点数。
    scanned: usize,
    /// 已保留的控件数。
    controls: usize,
    /// 已保留的输入框标识。
    inputs: HashSet<String>,
    /// 已用过的节点标识。
    ids: HashSet<Arc<str>>,
    /// 因无效或超出上限而没有保留的节点数。
    pub(super) dropped: usize,
}

impl Reader {
    /// 各项上限都未使用的计数。
    pub(super) fn new() -> Self {
        Self {
            text: MAX_PAGE_TEXT,
            cells: MAX_PAGE_CELLS,
            nodes: 0,
            scanned: 0,
            controls: 0,
            inputs: HashSet::new(),
            ids: HashSet::new(),
            dropped: 0,
        }
    }

    /// 读取 `items` 中的节点，`depth` 为它们外面的容器层数。无效的节点、超出输入框和控件数
    /// 上限或标识重复的输入框、放不进页面文字总量的节点被略去，保留的节点总数不超过
    /// [`MAX_NODES`]。
    pub(super) fn list(&mut self, items: &[Json], depth: usize) -> Vec<PageNode> {
        let mut kept = Vec::new();
        for item in items {
            if self.scanned >= MAX_SCANNED || self.nodes >= MAX_NODES {
                break;
            }
            self.scanned += 1;
            if let Some(node) = self.node(item, depth, None) {
                kept.push(node);
            }
        }
        self.dropped += items.len() - kept.len();
        kept
    }

    /// 读取一个节点，`depth` 为它外面的容器层数。无效或超出上限时为 `None`。
    pub(super) fn node(
        &mut self,
        item: &Json,
        depth: usize,
        inherited: Option<&str>,
    ) -> Option<PageNode> {
        let id = match item.get("id") {
            Some(value) => value.as_str(),
            None => inherited,
        }
        .filter(|id| {
            !id.is_empty() && id.chars().nth(MAX_ID).is_none() && !id.starts_with(URL_KEY)
        });
        let mut kind = kind(item, id)?;
        if kind.is_container() && depth >= MAX_DEPTH {
            return None;
        }
        if matches!(kind, NodeKind::Control(..) | NodeKind::Input { .. }) {
            let id = id?;
            if id.ends_with(HIGH) || self.ids.contains(id) {
                return None;
            }
        }
        let control = kind.is_control();
        if control && self.controls >= MAX_CONTROLS {
            return None;
        }
        if let NodeKind::Input { id, .. } = &kind
            && (self.inputs.len() >= MAX_INPUTS || self.inputs.contains(id))
        {
            return None;
        }
        let (text, cells) = (
            self.text.checked_sub(kind.text_len())?,
            self.cells.checked_sub(kind.cell_count())?,
        );
        (self.text, self.cells) = (text, cells);
        if let NodeKind::Input { id, .. } = &kind {
            self.inputs.insert(id.clone());
        }
        self.controls += usize::from(control);
        self.nodes += 1;
        let id = id
            .map(Arc::<str>::from)
            .filter(|id| self.ids.insert(Arc::clone(id)));
        let items = (item.get("children").and_then(Json::as_array)).unwrap_or(&[]);
        match &mut kind {
            NodeKind::Box { children, .. } => *children = self.list(items, depth + 1),
            NodeKind::Tabs { children, .. } => {
                let shown = &items[..items.len().min(MAX_TABS)];
                *children = self.list(shown, depth + 1);
                self.dropped += items.len() - shown.len();
            }
            _ => {}
        }
        Some(PageNode::new(id, kind))
    }
}

/// 读取链接的去向：有 `url` 时只接受网页和邮件地址，否则读取 `id`。
fn link_target(item: &Json) -> Option<LinkTarget> {
    if let Some(url) = item.get("url") {
        let url = url.as_str()?;
        return openable(url).then(|| LinkTarget::Url(url.to_owned()));
    }
    let id = item.get("id")?.as_str()?;
    valid_id(id).then(|| LinkTarget::Click(id.to_owned()))
}

/// 读取 `item` 的布尔字段 `key`，只有 `true` 为真。
fn flag(item: &Json, key: &str) -> bool {
    item.get(key).and_then(Json::as_bool) == Some(true)
}

/// 读取 `item` 的色调字段 `tone`，没有或名称未知时为 `None`。
fn tone(item: &Json) -> Option<Tone> {
    item.get("tone")
        .and_then(Json::as_str)
        .and_then(Tone::parse)
}

/// 读取一个节点的种类和内容，容器的子节点留空。类型未知或缺少必需的字段时为 `None`。
fn kind(item: &Json, id: Option<&str>) -> Option<NodeKind> {
    let kind = item.get("type")?.as_str()?;
    let text = || item.get("text")?.as_str().map(|text| clip(text, MAX_TEXT));
    match kind {
        "heading" => Some(NodeKind::Heading(text()?)),
        "text" => text_kind(item),
        "separator" => Some(NodeKind::Separator),
        "markdown" => typeset::markdown(item),
        "math" => typeset::math(item),
        "table" => typeset::table(item),
        "image" => media::image(item),
        "svg" => media::svg(item),
        "animation" => media::animation(item),
        "code" => {
            let language = (item.get("language").and_then(Json::as_str))
                .map_or_else(String::new, |language| clip(language, MAX_LANGUAGE));
            if !flag(item, "editable") {
                return Some(NodeKind::Code {
                    text: text()?,
                    language,
                });
            }
            Some(NodeKind::Input {
                id: id?.to_owned(),
                kind: InputKind::Text,
                language: Some(language.into()),
                caption: controls::caption(item),
                value: clip(item.get("text")?.as_str()?, MAX_CODE_TEXT),
                placeholder: String::new(),
                multiline: true,
            })
        }
        "link" => {
            let target = link_target(item)?;
            let label = match &target {
                LinkTarget::Url(label) | LinkTarget::Click(label) => label,
            };
            Some(NodeKind::Link {
                text: text().unwrap_or_else(|| clip(label, MAX_TEXT)),
                target,
            })
        }
        "list" => {
            let items = item.get("items")?.as_array()?;
            if items.is_empty() || items.len() > MAX_LIST_ITEMS {
                return None;
            }
            let items = (items.iter())
                .map(|item| item.as_str().map(|text| clip(text, MAX_TEXT)))
                .collect::<Option<Vec<_>>>()?;
            Some(NodeKind::List {
                items,
                ordered: flag(item, "ordered"),
            })
        }
        "progress" => {
            let value = item.get("value")?.as_number()?;
            if value.is_nan() {
                return None;
            }
            Some(NodeKind::Progress {
                permille: (value.clamp(0.0, 1.0) * 1000.0).round() as u16,
                text: text().unwrap_or_default(),
                tone: tone(item),
            })
        }
        "button" => {
            let id = id?;
            if !valid_id(id) {
                return None;
            }
            let tooltip = (item.get("tooltip").and_then(Json::as_str))
                .map(|tip| plain(tip, MAX_TOOLTIP, true))
                .filter(|tip| !tip.trim().is_empty());
            Some(NodeKind::Button {
                id: id.to_owned(),
                text: text().unwrap_or_else(|| id.to_owned()),
                primary: flag(item, "primary"),
                disabled: flag(item, "disabled"),
                tooltip,
            })
        }
        "checkbox" | "select" | "slider" | "play" => controls::read(item, kind),
        "input" => {
            let id = id?;
            let kind = controls::input_kind(item)?;
            let multiline = flag(item, "multiline") && kind == InputKind::Text;
            let field = |key, max, multiline| {
                (item.get(key).and_then(Json::as_str))
                    .map_or_else(String::new, |text| plain(text, max, multiline))
            };
            Some(NodeKind::Input {
                kind,
                language: None,
                caption: controls::caption(item),
                id: id.to_owned(),
                value: field("value", MAX_FIELD_TEXT, multiline),
                placeholder: field("placeholder", MAX_TEXT, false),
                multiline,
            })
        }
        "box" => {
            if (item.get("children")).is_some_and(|children| children.as_array().is_none()) {
                return None;
            }
            let gap = match item.get("gap") {
                None | Some(Json::Null) => None,
                Some(gap) => Some(gap.as_number().filter(|gap| gap.is_finite())?),
            };
            Some(NodeKind::Box {
                row: item.get("direction").and_then(Json::as_str) == Some("row"),
                gap: gap.map(|gap| gap.clamp(0.0, MAX_GAP).round() as u16),
                children: Vec::new(),
            })
        }
        "tabs" => {
            let accordion = match item.get("kind").and_then(Json::as_str) {
                None | Some("tabs") => false,
                Some("accordion") => true,
                Some(_) => return None,
            };
            item.get("children")?.as_array()?;
            let titles = (item.get("titles").and_then(Json::as_array)).unwrap_or(&[]);
            let titles = (titles.iter().take(MAX_TABS))
                .map(|title| {
                    title
                        .as_str()
                        .map_or_else(String::new, |t| plain(t, MAX_TEXT, false))
                })
                .collect();
            let selected = match item.get("selected") {
                None | Some(Json::Null) => None,
                Some(Json::Number(n)) if n.fract() == 0.0 && *n >= 0.0 => {
                    Some(n.min(f64::from(u16::MAX)) as u16)
                }
                Some(_) => return None,
            };
            Some(NodeKind::Tabs {
                accordion,
                titles,
                selected,
                children: Vec::new(),
            })
        }
        _ => None,
    }
}

/// 读取 `text` 节点：有 `spans`、`mono` 或 `tone` 时为富文本，否则为普通或次要颜色的段落。
fn text_kind(item: &Json) -> Option<NodeKind> {
    let (mono, muted, tone) = (flag(item, "mono"), flag(item, "muted"), tone(item));
    let mut rich = RichText {
        text: String::new(),
        spans: Vec::new(),
        mono,
        muted,
        tone,
    };
    if let Some(spans) = item.get("spans") {
        let mut left = MAX_RICH;
        for span in spans.as_array()?.iter().take(MAX_SPANS) {
            let (text, style) = match span {
                Json::String(text) => (text.as_str(), SpanStyle::default()),
                span => match span.get("text").and_then(Json::as_str) {
                    Some(text) => (text, span_style(span)),
                    None => continue,
                },
            };
            let piece = plain(text, left, true);
            left -= piece.chars().count();
            push_span(&mut rich, &piece, style);
            if left == 0 {
                break;
            }
        }
        return Some(NodeKind::Rich(rich));
    }
    let text = item.get("text")?.as_str()?;
    if !mono && tone.is_none() {
        let text = clip(text, MAX_RICH);
        return Some(if muted {
            NodeKind::Muted(text)
        } else {
            NodeKind::Text(text)
        });
    }
    push_span(
        &mut rich,
        &plain(text, MAX_RICH, true),
        SpanStyle::default(),
    );
    Some(NodeKind::Rich(rich))
}

/// 在 `rich` 的末尾接上样式为 `style` 的文字 `piece`，与前一段样式相同时并入前一段。
fn push_span(rich: &mut RichText, piece: &str, style: SpanStyle) {
    if piece.is_empty() {
        return;
    }
    rich.text.push_str(piece);
    let end = rich.text.len();
    match rich.spans.last_mut() {
        Some(last) if last.style == style => last.end = end,
        _ => rich.spans.push(Span { end, style }),
    }
}

/// 读取文字段的样式。
fn span_style(span: &Json) -> SpanStyle {
    let link = (span.get("link").and_then(Json::as_str)).and_then(|link| {
        if openable(link) {
            Some(LinkTarget::Url(link.to_owned()))
        } else {
            valid_id(link).then(|| LinkTarget::Click(link.to_owned()))
        }
    });
    SpanStyle {
        fg: color(span.get("fg")),
        bg: color(span.get("bg")),
        bold: flag(span, "bold"),
        italic: flag(span, "italic"),
        underline: flag(span, "underline"),
        strike: flag(span, "strike"),
        dim: flag(span, "dim"),
        link,
    }
}

/// 读取颜色：`ansi:` 加终端颜色名，或 `#rrggbb`。无法识别时为 `None`。
fn color(value: Option<&Json>) -> Option<SpanColor> {
    let text = value?.as_str()?;
    if let Some(name) = text.strip_prefix("ansi:") {
        let at = ANSI_KEYS.iter().position(|key| *key == name)?;
        return Some(SpanColor::Ansi(at as u8));
    }
    let hex = text.strip_prefix('#')?;
    if hex.len() != 6 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(hex, 16).ok().map(SpanColor::Rgb)
}
