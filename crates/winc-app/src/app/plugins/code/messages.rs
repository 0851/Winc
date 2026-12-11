//! 代码插件消息的编码与解码：校验插件发来的内容并按上限截取。

use winc_config::Json;

use crate::app::plugins::pages::PageNode;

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
/// 一条 `winc/render` 中最多检查的节点数，无效节点也计入。
const MAX_SCANNED: usize = 4 * MAX_NODES;
/// 请求的方法不存在时返回的错误码。
const METHOD_NOT_FOUND: f64 = -32601.0;

/// 插件发来的一条消息。
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Inbound {
    /// 页面 `page` 的新内容。
    Render {
        /// 插件内的页面标识。
        page: String,
        /// 通过校验并按上限截取的节点。
        nodes: Vec<PageNode>,
    },
    /// 要显示的通知。
    Notify {
        /// 截取后的通知文字。
        message: String,
        /// 是否为错误。
        error: bool,
    },
    /// 带标识的请求，值为请求的标识。Winc 不提供任何请求方法。
    Request(Json),
    /// 无法解析或不属于协议的消息。
    Invalid,
}

/// 解析插件发来的消息正文 `body`。
pub(super) fn parse(body: &str) -> Inbound {
    let Some(message) = Json::parse(body) else {
        return Inbound::Invalid;
    };
    let Some(method) = message.get("method").and_then(Json::as_str) else {
        return Inbound::Invalid;
    };
    match message.get("id") {
        None | Some(Json::Null) => {}
        Some(id @ (Json::Number(_) | Json::String(_))) => return Inbound::Request(id.clone()),
        Some(_) => return Inbound::Invalid,
    }
    let Some(params) = message.get("params") else {
        return Inbound::Invalid;
    };
    match method {
        "winc/render" => render(params).unwrap_or(Inbound::Invalid),
        "winc/notify" => notify(params).unwrap_or(Inbound::Invalid),
        _ => Inbound::Invalid,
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
fn render(params: &Json) -> Option<Inbound> {
    let page = params.get("page")?.as_str()?.to_owned();
    let items = params.get("nodes")?.as_array()?;
    let nodes = (items.iter().take(MAX_SCANNED))
        .filter_map(node)
        .take(MAX_NODES)
        .collect();
    Some(Inbound::Render { page, nodes })
}

/// 读取一个节点，类型未知或缺少必需的字段时为 `None`。
fn node(item: &Json) -> Option<PageNode> {
    let kind = item.get("type")?.as_str()?;
    let text = || item.get("text")?.as_str().map(|text| clip(text, MAX_TEXT));
    match kind {
        "heading" => Some(PageNode::Heading(text()?)),
        "text" => Some(PageNode::Text(text()?)),
        "separator" => Some(PageNode::Separator),
        "button" => {
            let id = item.get("id")?.as_str()?;
            if id.is_empty() || id.chars().nth(MAX_BUTTON_ID).is_some() {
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
fn notify(params: &Json) -> Option<Inbound> {
    let message = params.get("message")?.as_str()?.trim();
    if message.is_empty() {
        return None;
    }
    let error = params.get("level").and_then(Json::as_str) == Some("error");
    Some(Inbound::Notify {
        message: clip(message, MAX_NOTICE),
        error,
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
