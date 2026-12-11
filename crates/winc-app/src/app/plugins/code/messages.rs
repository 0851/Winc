//! 代码插件消息的编码与解码：校验插件发来的内容并按上限截取。

use winc_config::Json;

use crate::app::plugins::pages::{LinkTarget, PageNode, URL_KEY};
use winc_i18n::t;

/// 接收的单条消息正文的字节数上限（1 MiB）。
pub(super) const MAX_MESSAGE: u64 = 1 << 20;
/// 一个页面最多保留的节点数。
pub(super) const MAX_NODES: usize = 256;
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
const METHOD_NOT_FOUND: f64 = -32601.0;
/// 页面标签标题最多保留的字符数。
const MAX_TITLE: usize = 80;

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
];

/// 返回 `winc/initialize` 中的 `capabilities`：接受的节点类型和通知。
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
        /// 去掉首尾空白并截取后的标题。
        title: String,
    },
    /// 用系统默认应用打开的地址，协议已检查。
    OpenUrl {
        /// 地址。
        url: String,
    },
    /// 在编辑器中打开的本机文件。
    OpenFile {
        /// 插件给出的路径，相对路径尚未解析。
        path: String,
        /// 从 1 起的行号。
        line: Option<usize>,
        /// 从 1 起的列号。
        column: Option<usize>,
    },
    /// 带标识的请求。Winc 不提供任何请求方法。
    Request {
        /// 请求的标识。
        id: Json,
        /// 截取后的方法名。
        method: String,
    },
    /// 无法解析或不属于协议的消息。
    Invalid(Reason),
}

/// 解析插件发来的消息正文 `body`。
pub(super) fn parse(body: &str) -> Inbound {
    parse_message(body).unwrap_or_else(Inbound::Invalid)
}

/// 解析消息正文 `body`，无效时返回原因。
fn parse_message(body: &str) -> Result<Inbound, Reason> {
    let message = Json::parse(body).ok_or(Reason::NotJson)?;
    let method = (message.get("method").and_then(Json::as_str)).ok_or(Reason::NoMethod)?;
    match message.get("id") {
        None | Some(Json::Null) => {}
        Some(id @ (Json::Number(_) | Json::String(_))) => {
            return Ok(Inbound::Request {
                id: id.clone(),
                method: clip(method, MAX_METHOD),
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
    let items = (params.get("nodes").and_then(Json::as_array)).ok_or_else(|| bad("nodes"))?;
    let nodes = read_nodes(items);
    Ok(Inbound::Render {
        page: page.to_owned(),
        dropped: items.len() - nodes.len(),
        nodes,
    })
}

/// 读取 `items` 中的节点：无效的节点和放不进页面文字总量上限的节点被略去，保留的节点数
/// 不超过 [`MAX_NODES`]。
fn read_nodes(items: &[Json]) -> Vec<PageNode> {
    let mut left = MAX_PAGE_TEXT;
    let mut fits = |node: &PageNode| match left.checked_sub(text_len(node)) {
        Some(rest) => {
            left = rest;
            true
        }
        None => false,
    };
    (items.iter().take(MAX_SCANNED))
        .filter_map(node)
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
        PageNode::Separator => 0,
    }
}

/// 按钮和链接的标识是否有效：非空，不超过 [`MAX_BUTTON_ID`] 个字符，且不以网址链接的焦点键
/// 前缀开头。
fn valid_id(id: &str) -> bool {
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
    let title = (params.get("title").and_then(Json::as_str)).ok_or_else(|| bad("title"))?;
    let title: String = title
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    Ok(Inbound::SetTitle {
        page: page.to_owned(),
        title: clip(title.trim(), MAX_TITLE),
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
    let path = (params.get("path").and_then(Json::as_str))
        .filter(|path| !path.is_empty())
        .ok_or_else(|| bad("path"))?;
    let position = |field| match params.get(field) {
        None | Some(Json::Null) => Ok(None),
        Some(Json::Number(n)) if n.fract() == 0.0 && (1.0..=f64::from(u32::MAX)).contains(n) => {
            Ok(Some(*n as usize))
        }
        Some(_) => Err(bad(field)),
    };
    Ok(Inbound::OpenFile {
        path: path.to_owned(),
        line: position("line")?,
        column: position("column")?,
    })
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

/// 返回对请求 `id` 的应答正文：方法不存在。
pub(super) fn method_not_found(id: Json) -> String {
    let error = Json::object([
        ("code", Json::Number(METHOD_NOT_FOUND)),
        ("message", Json::String("Method not found".to_owned())),
    ]);
    Json::object([
        ("jsonrpc", Json::String("2.0".to_owned())),
        ("id", id),
        ("error", error),
    ])
    .compact()
}
