//! 代码插件消息的编码与解码：校验插件发来的内容并按上限截取。

use winc_config::Json;
use winc_editor::shell::PLUGIN_TEXT_LIMIT;

use super::asks::{self, Ask};
use super::diffs;
use super::host::{self, HostRequest};
use super::marks;
use super::place::{FileRef, read_file_ref};
use super::status::{self, StatusUpdate};
use crate::app::lsp::{LineToken, token_kind};
use crate::app::plugins::pages::{LinkTarget, MAX_FIELD_TEXT, PageNode, URL_KEY};
use winc_i18n::t;
use winc_syntax::Token;

/// 接收的单条消息正文的字节数上限（1 MiB）。
pub(super) const MAX_MESSAGE: u64 = 1 << 20;
/// 一个页面最多保留的节点数。
pub(super) const MAX_NODES: usize = 256;
/// 一个页面最多保留的输入框数，更多的输入框和标识重复的输入框被略去。
const MAX_INPUTS: usize = 16;
/// 标题、段落和按钮文字最多保留的字符数。
pub(super) const MAX_TEXT: usize = 2000;
/// 按钮标识最多的字符数，更长的按钮被忽略。
pub(super) const MAX_BUTTON_ID: usize = 64;
/// 通知文字最多保留的字符数。
pub(super) const MAX_NOTICE: usize = 500;
/// 网页和邮件地址最多的字符数，更长的地址不被接受。
const MAX_URL: usize = 2048;
/// 代码块的语言标识最多保留的字符数。
const MAX_LANGUAGE: usize = 32;
/// 列表最多的项数，更长的列表被忽略。
const MAX_LIST_ITEMS: usize = 100;
/// 一个页面中全部节点的文字（含列表项）合计最多保留的字符数，放不下的节点被忽略。
const MAX_PAGE_TEXT: usize = 64_000;
/// 一条 `winc/render` 中最多检查的节点数，无效节点也计入。
const MAX_SCANNED: usize = 4 * MAX_NODES;
/// 记入输出记录的方法名最多保留的字符数。
const MAX_METHOD: usize = 100;
/// 请求的方法不存在时返回的错误码。
const METHOD_NOT_FOUND: i32 = -32601;
/// 请求的参数有误时返回的错误码。
pub(super) const INVALID_PARAMS: i32 = -32602;
/// 一条 `winc/applyEdit` 中最多的修改数。
const MAX_EDITS: usize = 1000;
/// 文档标识和版本号的上限，即 `f64` 能精确表示的最大整数。
pub(super) const MAX_INTEGER: f64 = 9_007_199_254_740_991.0;
/// 页面标签标题最多保留的字符数。
pub(super) const MAX_TITLE: usize = 80;
/// `winc/setColors` 中最多的颜色段数。
const MAX_COLORS: usize = 100_000;
/// `winc/setColors` 中最多的种类数。
const MAX_COLOR_KINDS: usize = 64;

/// 页面节点的类型，与 [`node`] 接受的类型一致，在 `winc/initialize` 中告知插件。
pub(super) const NODE_TYPES: &[&str] = &[
    "heading",
    "text",
    "separator",
    "button",
    "code",
    "link",
    "list",
    "progress",
    "input",
];

/// 处理一条插件发来的通知的函数。
type Handler = fn(&Json) -> Result<Inbound, Reason>;

/// 插件发给 Winc 的通知：方法名与解析函数，在 `winc/initialize` 中告知插件。
const NOTIFICATIONS: &[(&str, Handler)] = &[
    ("winc/render", render),
    ("winc/notify", notify),
    ("winc/setTitle", set_title),
    ("winc/openUrl", open_url),
    ("winc/openFile", open_file),
    ("winc/setInput", set_input),
    ("winc/setColors", set_colors),
    ("winc/setStatus", status::set_status),
    ("winc/setFileMarks", marks::set_file_marks),
    ("winc/setLineMarks", marks::set_line_marks),
];

/// 读取一条插件发来的请求的参数的函数。
type RequestHandler = fn(&Json) -> Result<Request, Reason>;

/// Winc 应答的请求：方法名与解析函数，在 `winc/initialize` 中告知插件。
const REQUESTS: &[(&str, RequestHandler)] = &[
    ("winc/getEditor", get_editor),
    ("winc/applyEdit", apply_edit),
    ("winc/run", host::run),
    ("winc/readFile", host::read_file),
    ("winc/writeFile", host::write_file),
    ("winc/showPick", asks::show_pick),
    ("winc/showInput", asks::show_input),
    ("winc/showDiff", diffs::show_diff),
];

/// 返回 `winc/initialize` 中的 `capabilities`：接受的节点类型、通知和请求。
pub(super) fn capabilities() -> Json {
    let names = |names: Vec<&str>| {
        Json::Array(
            names
                .into_iter()
                .map(|n| Json::String(n.to_owned()))
                .collect(),
        )
    };
    Json::object([
        ("nodes", names(NODE_TYPES.to_vec())),
        (
            "notifications",
            names(NOTIFICATIONS.iter().map(|(name, _)| *name).collect()),
        ),
        (
            "requests",
            names(REQUESTS.iter().map(|(name, _)| *name).collect()),
        ),
    ])
}

/// 消息被忽略的原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Reason {
    /// 正文不是 JSON。
    NotJson,
    /// 没有字符串类型的 `method`。
    NoMethod,
    /// `id` 不是数字、字符串或空值。
    BadId,
    /// 没有 `params`。
    NoParams,
    /// 方法不属于协议，值为方法名。
    UnknownMethod(String),
    /// 方法 `method` 的参数中 `field` 缺失或类型不对。
    BadParams {
        method: &'static str,
        field: &'static str,
    },
    /// 帧被跳过，值为声明的正文字节数。
    Skipped(u64),
    /// `winc/openUrl` 的地址协议不是 `http`、`https` 或 `mailto`。
    UrlScheme,
    /// 方法 `method` 只在用户操作插件之后的短时间内有效，而此时没有这样的操作。
    NoInteraction(&'static str),
    /// `winc/applyEdit` 的修改超过 [`MAX_EDITS`] 处。
    TooManyEdits,
    /// `winc/applyEdit` 插入的文字合计超过 [`PLUGIN_TEXT_LIMIT`] 字节。
    EditsTooLong,
    /// `winc/applyEdit` 的修改中 `field` 所指的位置在文本之外。
    EditOutside(&'static str),
    /// `winc/applyEdit` 的修改相互重叠。
    EditsOverlap,
}

impl Reason {
    /// 返回写入输出记录的说明。
    pub(super) fn text(&self) -> String {
        match self {
            Self::NotJson => t!("plugin-log-code-not-json").to_owned(),
            Self::NoMethod => t!("plugin-log-code-no-method").to_owned(),
            Self::BadId => t!("plugin-log-code-bad-id").to_owned(),
            Self::NoParams => t!("plugin-log-code-no-params").to_owned(),
            Self::UnknownMethod(method) => {
                t!("plugin-log-code-unknown-method", method = method.as_str())
            }
            Self::BadParams { method, field } => {
                t!(
                    "plugin-log-code-bad-params",
                    method = *method,
                    field = *field
                )
            }
            Self::Skipped(length) => t!("plugin-log-code-skipped", length = *length),
            Self::UrlScheme => t!("plugin-log-code-url-scheme").to_owned(),
            Self::NoInteraction(method) => {
                t!("plugin-log-code-no-interaction", method = *method)
            }
            Self::TooManyEdits => t!("plugin-log-code-too-many-edits", count = MAX_EDITS),
            Self::EditsTooLong => t!("plugin-log-code-edits-too-long").to_owned(),
            Self::EditOutside(field) => t!("plugin-log-code-edit-outside", field = *field),
            Self::EditsOverlap => t!("plugin-log-code-edits-overlap").to_owned(),
        }
    }
}

/// 插件发来的一条消息。
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Inbound {
    /// 页面 `page` 的新内容。
    Render {
        /// 插件内的页面标识。
        page: String,
        /// 只设置这个编号的标签，`None` 时设置页面的每个标签。
        tab: Option<u64>,
        /// 通过校验并按上限截取的节点。
        nodes: Vec<PageNode>,
        /// 因无效或超出上限而没有保留的节点数。
        dropped: usize,
    },
    /// 要显示的通知。
    Notify {
        /// 截取后的通知文字。
        message: String,
        /// 是否为错误。
        error: bool,
    },
    /// 页面 `page` 的标签标题，空串表示恢复清单中的标题。
    SetTitle {
        /// 插件内的页面标识。
        page: String,
        /// 只改这个编号的标签，`None` 时改页面的每个标签。
        tab: Option<u64>,
        /// 去掉首尾空白并截取后的标题。
        title: String,
    },
    /// 用系统默认应用打开的地址，协议已检查。
    OpenUrl {
        /// 地址。
        url: String,
    },
    /// 在编辑器中打开的文件。
    OpenFile {
        /// 插件给出的位置，本机的相对路径尚未解析。
        file: FileRef,
        /// 从 1 起的行号。
        line: Option<usize>,
        /// 从 1 起的列号。
        column: Option<usize>,
        /// 是否总在文本编辑器中打开（`view` 为 `"text"`），否则按文件树中打开的方式打开。
        text: bool,
    },
    /// 把页面 `page` 上输入框 `id` 的文字换成 `value`。
    SetInput {
        /// 插件内的页面标识。
        page: String,
        /// 只改这个编号的标签，`None` 时改页面的每个标签。
        tab: Option<u64>,
        /// 输入框标识。
        id: String,
        /// 新的文字。
        value: String,
    },
    /// 插件为文档 `document` 的版本 `revision` 给出的颜色，替换它此前给出的颜色。
    SetColors {
        /// 文档标识。
        document: u64,
        /// 颜色对应的文档版本。
        revision: u64,
        /// 只替换这些行（从 0 起）的颜色，`None` 时替换全部。
        lines: Option<std::ops::Range<usize>>,
        /// 各段颜色：行号与列号从 0 起，列按字符计。
        tokens: Vec<LineToken>,
        /// 种类无法识别而被略去的段数。
        dropped: usize,
    },
    /// 设置或移去状态栏上的一个文字项。
    SetStatus(StatusUpdate),
    /// 文件的改动标记。
    SetFileMarks(marks::FileMarksUpdate),
    /// 文档中各行的改动标记。
    SetLineMarks(marks::LineMarksUpdate),
    /// 方法不在 [`REQUESTS`] 中的请求。
    Request {
        /// 请求的标识。
        id: Json,
        /// 截取后的方法名。
        method: String,
    },
    /// Winc 应答的请求。
    Call {
        /// 请求的标识，原样写回应答。
        id: Json,
        /// 方法名。
        method: &'static str,
        /// 读取的参数，有误时为原因。
        request: Result<Request, Reason>,
    },
    /// 无法解析或不属于协议的消息。
    Invalid(Reason),
}

/// 解析插件发来的消息正文 `body`。
pub(super) fn parse(body: &str) -> Inbound {
    parse_message(body).unwrap_or_else(Inbound::Invalid)
}

/// 在读取线程中解析好的一条消息。
#[derive(Debug)]
pub(super) struct Parsed {
    /// 解析结果。
    pub(super) inbound: Inbound,
    /// 正文的字节数，计入收件箱的总量上限。
    bytes: usize,
}

impl winc_lsp::Body for Parsed {
    fn bytes(&self) -> usize {
        self.bytes
    }
}

/// 解析消息正文 `body`，在读取线程中调用，界面线程只处理解析结果。
pub(super) fn decode(body: String) -> Parsed {
    Parsed {
        bytes: body.len(),
        inbound: parse(&body),
    }
}

/// 解析消息正文 `body`，无效时返回原因。
fn parse_message(body: &str) -> Result<Inbound, Reason> {
    let message = Json::parse(body).ok_or(Reason::NotJson)?;
    let method = (message.get("method").and_then(Json::as_str)).ok_or(Reason::NoMethod)?;
    match message.get("id") {
        None | Some(Json::Null) => {}
        Some(id @ (Json::Number(_) | Json::String(_))) => {
            let id = id.clone();
            let Some(&(name, handler)) = REQUESTS.iter().find(|(name, _)| *name == method) else {
                return Ok(Inbound::Request {
                    id,
                    method: clip(method, MAX_METHOD),
                });
            };
            let params = message.get("params").unwrap_or(&Json::Null);
            return Ok(Inbound::Call {
                id,
                method: name,
                request: handler(params),
            });
        }
        Some(_) => return Err(Reason::BadId),
    }
    let params = message.get("params").ok_or(Reason::NoParams)?;
    match NOTIFICATIONS.iter().find(|(name, _)| *name == method) {
        Some((_, handler)) => handler(params),
        None => Err(Reason::UnknownMethod(clip(method, MAX_METHOD))),
    }
}

/// 返回 `text` 的前 `max` 个字符。
fn clip(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => text[..end].to_owned(),
        None => text.to_owned(),
    }
}

/// 读取 `winc/render` 的参数。
fn render(params: &Json) -> Result<Inbound, Reason> {
    let bad = |field| Reason::BadParams {
        method: "winc/render",
        field,
    };
    let page = (params.get("page").and_then(Json::as_str)).ok_or_else(|| bad("page"))?;
    let tab = read_tab(params).ok_or_else(|| bad("tab"))?;
    let items = (params.get("nodes").and_then(Json::as_array)).ok_or_else(|| bad("nodes"))?;
    let nodes = read_nodes(items);
    Ok(Inbound::Render {
        page: page.to_owned(),
        tab,
        dropped: items.len() - nodes.len(),
        nodes,
    })
}

/// 读取可选的标签编号 `tab`：没有或为 `null` 时为 `Some(None)`，不是非负整数时为 `None`。
fn read_tab(params: &Json) -> Option<Option<u64>> {
    match params.get("tab") {
        None | Some(Json::Null) => Some(None),
        value => integer(value, 0.0, MAX_INTEGER).map(Some),
    }
}

/// 读取 `items` 中的节点：无效的节点、超出 [`MAX_INPUTS`] 或标识重复的输入框和放不进页面
/// 文字总量上限的节点被略去，保留的节点数不超过 [`MAX_NODES`]。
fn read_nodes(items: &[Json]) -> Vec<PageNode> {
    let mut left = MAX_PAGE_TEXT;
    let mut fits = |node: &PageNode| match left.checked_sub(text_len(node)) {
        Some(rest) => {
            left = rest;
            true
        }
        None => false,
    };
    let mut inputs: Vec<String> = Vec::new();
    let mut input_fits = |node: &PageNode| {
        let PageNode::Input { id, .. } = node else {
            return true;
        };
        if inputs.len() >= MAX_INPUTS || inputs.contains(id) {
            return false;
        }
        inputs.push(id.clone());
        true
    };
    (items.iter().take(MAX_SCANNED))
        .filter_map(node)
        .filter(|node| input_fits(node))
        .filter(|node| fits(node))
        .take(MAX_NODES)
        .collect()
}

/// 节点中文字的字符数，列表项逐项计入。
fn text_len(node: &PageNode) -> usize {
    let count = |text: &String| text.chars().count();
    match node {
        PageNode::Heading(text) | PageNode::Text(text) | PageNode::Muted(text) => count(text),
        PageNode::Code { text, .. }
        | PageNode::Link { text, .. }
        | PageNode::Progress { text, .. }
        | PageNode::Button { text, .. } => count(text),
        PageNode::List { items, .. } => items.iter().map(count).sum(),
        // 取值另有 [`MAX_FIELD_TEXT`] 的上限，输入框数也有上限，只计入提示。
        PageNode::Input { placeholder, .. } => count(placeholder),
        PageNode::Separator => 0,
    }
}

/// 把 `text` 中的控制字符换成空格，截取前 `max` 个字符。`multiline` 为真时保留换行，`\r\n`
/// 和单独的 `\r` 都换成 `\n`。
pub(super) fn plain(text: &str, max: usize, multiline: bool) -> String {
    let mut chars = text.chars().peekable();
    let mut kept = String::new();
    for _ in 0..max {
        let Some(c) = chars.next() else {
            break;
        };
        kept.push(match c {
            '\r' if multiline => {
                chars.next_if_eq(&'\n');
                '\n'
            }
            '\n' if multiline => '\n',
            c if c.is_control() => ' ',
            c => c,
        });
    }
    kept
}

/// 按钮和链接的标识是否有效：非空，不超过 [`MAX_BUTTON_ID`] 个字符，且不以网址链接的焦点键
/// 前缀开头。
pub(super) fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.chars().nth(MAX_BUTTON_ID).is_none() && !id.starts_with(URL_KEY)
}

/// `url` 是否为可以打开的网页或邮件地址：`http`、`https` 或 `mailto`，不超过 [`MAX_URL`]
/// 个字符，不含控制字符。
fn openable(url: &str) -> bool {
    crate::system::openable_url(url)
        && url.chars().nth(MAX_URL).is_none()
        && !url.chars().any(char::is_control)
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

/// 读取一个节点，类型未知或缺少必需的字段时为 `None`。
fn node(item: &Json) -> Option<PageNode> {
    let kind = item.get("type")?.as_str()?;
    let text = || item.get("text")?.as_str().map(|text| clip(text, MAX_TEXT));
    match kind {
        "heading" => Some(PageNode::Heading(text()?)),
        "text" if item.get("muted").and_then(Json::as_bool) == Some(true) => {
            Some(PageNode::Muted(text()?))
        }
        "text" => Some(PageNode::Text(text()?)),
        "separator" => Some(PageNode::Separator),
        "code" => Some(PageNode::Code {
            text: text()?,
            language: (item.get("language").and_then(Json::as_str))
                .map_or_else(String::new, |language| clip(language, MAX_LANGUAGE)),
        }),
        "link" => {
            let target = link_target(item)?;
            let label = match &target {
                LinkTarget::Url(label) | LinkTarget::Click(label) => label,
            };
            Some(PageNode::Link {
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
            Some(PageNode::List {
                items,
                ordered: item.get("ordered").and_then(Json::as_bool) == Some(true),
            })
        }
        "progress" => {
            let value = item.get("value")?.as_number()?;
            if value.is_nan() {
                return None;
            }
            Some(PageNode::Progress {
                permille: (value.clamp(0.0, 1.0) * 1000.0).round() as u16,
                text: text().unwrap_or_default(),
            })
        }
        "button" => {
            let id = item.get("id")?.as_str()?;
            if !valid_id(id) {
                return None;
            }
            Some(PageNode::Button {
                id: id.to_owned(),
                text: text().unwrap_or_else(|| id.to_owned()),
                primary: item.get("primary").and_then(Json::as_bool) == Some(true),
            })
        }
        "input" => {
            let id = item.get("id")?.as_str()?;
            if !valid_id(id) {
                return None;
            }
            let multiline = item.get("multiline").and_then(Json::as_bool) == Some(true);
            let field = |key, max, multiline| {
                (item.get(key).and_then(Json::as_str))
                    .map_or_else(String::new, |text| plain(text, max, multiline))
            };
            Some(PageNode::Input {
                id: id.to_owned(),
                value: field("value", MAX_FIELD_TEXT, multiline),
                placeholder: field("placeholder", MAX_TEXT, false),
                multiline,
            })
        }
        _ => None,
    }
}

/// 读取 `winc/notify` 的参数。
fn notify(params: &Json) -> Result<Inbound, Reason> {
    let message = (params.get("message").and_then(Json::as_str))
        .map(str::trim)
        .filter(|message| !message.is_empty())
        .ok_or(Reason::BadParams {
            method: "winc/notify",
            field: "message",
        })?;
    let error = params.get("level").and_then(Json::as_str) == Some("error");
    Ok(Inbound::Notify {
        message: clip(message, MAX_NOTICE),
        error,
    })
}

/// 读取 `winc/setTitle` 的参数。
fn set_title(params: &Json) -> Result<Inbound, Reason> {
    let bad = |field| Reason::BadParams {
        method: "winc/setTitle",
        field,
    };
    let page = (params.get("page").and_then(Json::as_str)).ok_or_else(|| bad("page"))?;
    let tab = read_tab(params).ok_or_else(|| bad("tab"))?;
    let title = (params.get("title").and_then(Json::as_str)).ok_or_else(|| bad("title"))?;
    let title: String = title
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    Ok(Inbound::SetTitle {
        page: page.to_owned(),
        tab,
        title: clip(title.trim(), MAX_TITLE),
    })
}

/// 读取 `winc/setInput` 的参数。换行保留，单行输入框在使用时把换行变为空格。
fn set_input(params: &Json) -> Result<Inbound, Reason> {
    let bad = |field| Reason::BadParams {
        method: "winc/setInput",
        field,
    };
    let page = (params.get("page").and_then(Json::as_str)).ok_or_else(|| bad("page"))?;
    let tab = read_tab(params).ok_or_else(|| bad("tab"))?;
    let id = (params.get("id").and_then(Json::as_str))
        .filter(|id| valid_id(id))
        .ok_or_else(|| bad("id"))?;
    let value = (params.get("value").and_then(Json::as_str)).ok_or_else(|| bad("value"))?;
    Ok(Inbound::SetInput {
        page: page.to_owned(),
        tab,
        id: id.to_owned(),
        value: plain(value, MAX_FIELD_TEXT, true),
    })
}

/// 读取 `winc/setColors` 的参数。`data` 每四个整数为一段：行号、列号（从 1 起，列按字符计）、
/// 长度（字符）和 `kinds` 中种类的序号。种类名称与语义标记的类别相同，无法识别的种类略去。
/// 给出 `lines`（从 1 起的首行和末行，含末行）时各段都须在这些行中。
fn set_colors(params: &Json) -> Result<Inbound, Reason> {
    let bad = |field| Reason::BadParams {
        method: "winc/setColors",
        field,
    };
    let document =
        integer(params.get("document"), 0.0, MAX_INTEGER).ok_or_else(|| bad("document"))?;
    let revision =
        integer(params.get("revision"), 0.0, MAX_INTEGER).ok_or_else(|| bad("revision"))?;
    let lines = match params.get("lines") {
        None => None,
        Some(lines) => {
            let line = |key| integer(lines.get(key), 1.0, MAX_INTEGER).map(|n| n as usize);
            let range = (line("start").zip(line("end"))).filter(|(start, end)| start <= end);
            let (start, end) = range.ok_or_else(|| bad("lines"))?;
            Some(start - 1..end)
        }
    };
    let kinds = (params.get("kinds").and_then(Json::as_array))
        .filter(|kinds| kinds.len() <= MAX_COLOR_KINDS)
        .ok_or_else(|| bad("kinds"))?;
    let kinds = (kinds.iter())
        .map(|kind| kind.as_str().map(token_kind))
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| bad("kinds"))?;
    let data = (params.get("data").and_then(Json::as_array))
        .filter(|data| data.len() % 4 == 0 && data.len() / 4 <= MAX_COLORS)
        .ok_or_else(|| bad("data"))?;
    let mut tokens = Vec::with_capacity(data.len() / 4);
    let mut dropped = 0;
    for item in data.as_chunks::<4>().0 {
        let value = |index: usize, max: f64| integer(Some(&item[index]), 1.0, max);
        let (Some(line), Some(column), Some(length)) = (
            value(0, MAX_INTEGER),
            value(1, MAX_INTEGER),
            value(2, MAX_INTEGER),
        ) else {
            return Err(bad("data"));
        };
        let kind =
            integer(Some(&item[3]), 0.0, kinds.len() as f64 - 1.0).ok_or_else(|| bad("data"))?;
        let Some(kind) = kinds[kind as usize] else {
            dropped += 1;
            continue;
        };
        let start = column as usize - 1;
        if (lines.as_ref()).is_some_and(|lines| !lines.contains(&(line as usize - 1))) {
            return Err(bad("data"));
        }
        tokens.push(LineToken {
            line: line as usize - 1,
            token: Token {
                start,
                end: start.saturating_add(length as usize),
                kind,
            },
        });
    }
    Ok(Inbound::SetColors {
        document,
        revision,
        lines,
        tokens,
        dropped,
    })
}

/// 读取 `winc/openUrl` 的参数。
fn open_url(params: &Json) -> Result<Inbound, Reason> {
    let url = (params.get("url").and_then(Json::as_str)).ok_or(Reason::BadParams {
        method: "winc/openUrl",
        field: "url",
    })?;
    if !openable(url) {
        return Err(Reason::UrlScheme);
    }
    Ok(Inbound::OpenUrl {
        url: url.to_owned(),
    })
}

/// 读取 `winc/openFile` 的参数。
fn open_file(params: &Json) -> Result<Inbound, Reason> {
    let bad = |field| Reason::BadParams {
        method: "winc/openFile",
        field,
    };
    let file = read_file_ref(params, "winc/openFile", None)?;
    let position = |field| match params.get(field) {
        None | Some(Json::Null) => Ok(None),
        Some(Json::Number(n)) if n.fract() == 0.0 && (1.0..=f64::from(u32::MAX)).contains(n) => {
            Ok(Some(*n as usize))
        }
        Some(_) => Err(bad(field)),
    };
    let text = match params.get("view") {
        None | Some(Json::Null) => false,
        Some(Json::String(view)) if view == "text" => true,
        Some(_) => return Err(bad("view")),
    };
    Ok(Inbound::OpenFile {
        file,
        line: position("line")?,
        column: position("column")?,
        text,
    })
}

/// Winc 应答的请求及其参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Request {
    /// `winc/getEditor`：读取当前文本文档，`text` 为假时不带全文。
    GetEditor {
        /// 是否返回全文。
        text: bool,
    },
    /// `winc/applyEdit`：修改文本文档。
    ApplyEdit(EditRequest),
    /// 在工作线程上执行的请求。
    Host(HostRequest),
    /// 请用户选择或输入。
    Ask(Ask),
    /// `winc/showDiff`：在差异标签中比较两侧。
    Diff(diffs::DiffRequest),
}

/// `winc/applyEdit` 的参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct EditRequest {
    /// 文档在本窗口中的标识。
    pub(super) document: u64,
    /// 插件读取文档时的版本号。
    pub(super) revision: u64,
    /// 各处修改，位置均指该版本的文本，顺序任意。
    pub(super) edits: Vec<TextEdit>,
}

/// 一处修改：把 `start` 到 `end` 之间的文字换成 `text`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TextEdit {
    /// 起点。
    pub(super) start: Position,
    /// 终点，不在起点之前。
    pub(super) end: Position,
    /// 插入的文字。
    pub(super) text: String,
}

/// 文本中的位置：行号和列号都从 1 起，列号按字符计。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Position {
    /// 行号。
    pub(super) line: usize,
    /// 列号。
    pub(super) column: usize,
}

/// 读取 `winc/getEditor` 的参数：可选的 `text` 为假时不返回全文，其余参数被忽略。
fn get_editor(params: &Json) -> Result<Request, Reason> {
    let text = match params.get("text") {
        None => true,
        Some(value) => value.as_bool().ok_or(Reason::BadParams {
            method: "winc/getEditor",
            field: "text",
        })?,
    };
    Ok(Request::GetEditor { text })
}

/// 读取 `value` 中在 `min..=max` 之内的整数。
pub(super) fn integer(value: Option<&Json>, min: f64, max: f64) -> Option<u64> {
    let n = value?.as_number()?;
    (n.fract() == 0.0 && (min..=max).contains(&n)).then_some(n as u64)
}

/// 读取 `value` 中的位置，行号或列号缺失、不是正整数时为 `None`。
fn position(value: Option<&Json>) -> Option<Position> {
    let value = value?;
    let ordinal = |key| integer(value.get(key), 1.0, f64::from(u32::MAX)).map(|n| n as usize);
    Some(Position {
        line: ordinal("line")?,
        column: ordinal("column")?,
    })
}

/// 读取 `winc/applyEdit` 的参数。位置是否在文本之内、修改是否重叠要对照文档检查。
fn apply_edit(params: &Json) -> Result<Request, Reason> {
    let bad = |field| Reason::BadParams {
        method: "winc/applyEdit",
        field,
    };
    let document =
        integer(params.get("document"), 0.0, MAX_INTEGER).ok_or_else(|| bad("document"))?;
    let revision =
        integer(params.get("revision"), 0.0, MAX_INTEGER).ok_or_else(|| bad("revision"))?;
    let items = (params.get("edits").and_then(Json::as_array)).ok_or_else(|| bad("edits"))?;
    if items.len() > MAX_EDITS {
        return Err(Reason::TooManyEdits);
    }
    let edits = (items.iter())
        .map(|item| {
            let start = position(item.get("start")).ok_or_else(|| bad("start"))?;
            let end = (position(item.get("end")).filter(|end| *end >= start))
                .ok_or_else(|| bad("end"))?;
            let text = (item.get("text").and_then(Json::as_str)).ok_or_else(|| bad("text"))?;
            Ok(TextEdit {
                start,
                end,
                text: text.to_owned(),
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    if edits.iter().map(|edit| edit.text.len()).sum::<usize>() > PLUGIN_TEXT_LIMIT {
        return Err(Reason::EditsTooLong);
    }
    Ok(Request::ApplyEdit(EditRequest {
        document,
        revision,
        edits,
    }))
}

/// 返回通知消息 `method` 的正文。
pub(super) fn notification(method: &str, params: Json) -> String {
    Json::object([
        ("jsonrpc", Json::String("2.0".to_owned())),
        ("method", Json::String(method.to_owned())),
        ("params", params),
    ])
    .compact()
}

/// 返回对请求 `id` 的成功应答正文，结果为 `result`。
pub(super) fn response(id: Json, result: Json) -> String {
    Json::object([
        ("jsonrpc", Json::String("2.0".to_owned())),
        ("id", id),
        ("result", result),
    ])
    .compact()
}

/// 返回对请求 `id` 的错误应答正文，错误码为 `code`，说明为 `message`。
pub(super) fn error_response(id: Json, code: i32, message: &str) -> String {
    let error = Json::object([
        ("code", Json::Number(f64::from(code))),
        ("message", Json::String(message.to_owned())),
    ]);
    Json::object([
        ("jsonrpc", Json::String("2.0".to_owned())),
        ("id", id),
        ("error", error),
    ])
    .compact()
}

/// 返回对请求 `id` 的应答正文：方法不存在。
pub(super) fn method_not_found(id: Json) -> String {
    error_response(id, METHOD_NOT_FOUND, "Method not found")
}
