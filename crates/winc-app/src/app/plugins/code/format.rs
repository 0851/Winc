//! 代码插件格式化文档：`winc/format` 请求的发出，以及应答的解读。
//!
//! 请求发出前先把文档的修改同步给插件，插件只收到它已持有版本的文档的请求。应答中的修改按
//! 请求时的全文换算，等待、时限和结果的应用见 `editor::format`。

use std::ops::Range;

use ropey::Rope;
use winc_core::Change;
use winc_editor::DocumentId;
use winc_editor::format::{FormatError, Formatted};
use winc_editor::shell::PLUGIN_TEXT_LIMIT;

use super::editor::{offset, point};
use super::messages::{MAX_EDITS, MAX_TEXT, clip, position};
use super::*;

/// 请求的方法名。
const METHOD: &str = "winc/format";

/// 发给插件的格式化请求。
pub(in crate::app) struct FormatAsk<'a> {
    /// 文档标识。
    pub(in crate::app) document: DocumentId,
    /// 请求所依据的文档版本。
    pub(in crate::app) revision: u64,
    /// 该版本的全文。
    pub(in crate::app) text: &'a Rope,
    /// 文档的语言标识。
    pub(in crate::app) language: &'a str,
    /// 只格式化的字符范围，格式化整个文档时为 `None`。
    pub(in crate::app) range: Option<Range<usize>>,
    /// 一级缩进的宽度。
    pub(in crate::app) tab_size: usize,
    /// 是否用空格缩进。
    pub(in crate::app) insert_spaces: bool,
}

/// 解读插件的应答正文 `body`，`text` 是请求时的全文。返回从后向前排列的修改，无法使用时返回
/// 写入输出记录的原因。
fn parse_reply(body: &str, text: &Rope) -> Result<Vec<Change>, String> {
    let bad = || t!("plugin-log-code-format-bad-reply", count = MAX_EDITS);
    let message = Json::parse(body).ok_or_else(bad)?;
    if let Some(error) = message.get("error") {
        let reason = error.get("message").and_then(Json::as_str).unwrap_or("");
        return Err(clip(reason, MAX_TEXT));
    }
    let items = match message.get("result") {
        None | Some(Json::Null) => return Ok(Vec::new()),
        Some(result @ Json::Object(_)) => match result.get("edits") {
            None | Some(Json::Null) => return Ok(Vec::new()),
            Some(Json::Array(items)) if items.len() <= MAX_EDITS => items,
            Some(_) => return Err(bad()),
        },
        Some(_) => return Err(bad()),
    };
    let mut edits = Vec::with_capacity(items.len());
    let mut size = 0;
    for item in items {
        let at = |key| offset(text, position(item.get(key))?);
        let inserted = item.get("text").and_then(Json::as_str);
        let (Some(start), Some(end), Some(inserted)) = (at("start"), at("end"), inserted) else {
            return Err(bad());
        };
        size += inserted.len();
        if end < start || size > PLUGIN_TEXT_LIMIT {
            return Err(bad());
        }
        edits.push((start..end, inserted));
    }
    // 同一位置的插入保持应答中的先后。
    edits.sort_by_key(|(range, _)| (range.start, range.end));
    if (edits.windows(2)).any(|pair| pair[1].0.start < pair[0].0.end) {
        return Err(bad());
    }
    let changes = (edits.into_iter().rev()).filter_map(|(range, inserted)| {
        let removed = text.slice(range.clone()).to_string();
        (removed != inserted).then(|| Change {
            start: range.start,
            removed,
            inserted: inserted.to_owned(),
        })
    });
    Ok(changes.collect())
}

impl App {
    /// 格式化语言为 `language` 的文档的代码插件：声明格式化这种语言的插件中，安装列表里的
    /// 第一个。
    pub(in crate::app) fn code_formatter(&self, language: &str) -> Option<&str> {
        let active = self.contributions()?;
        (active.code_formatters.iter())
            .find(|id| (active.code.get(*id)).is_some_and(|code| code.formats(language)))
            .map(String::as_str)
    }

    /// 插件 `plugin` 的文件权限是否允许读取文档 `id`。没有路径的文档总是允许。
    pub(in crate::app) fn code_format_reaches(&self, plugin: &str, id: DocumentId) -> bool {
        let Some(path) = self.editor.document(id).map(|doc| doc.path.as_deref()) else {
            return false;
        };
        let grants = (self.contributions())
            .and_then(|active| active.code.get(plugin))
            .map_or(&[][..], |code| &code.grants);
        path.is_none_or(|path| match scope::root(grants, self.editor.root()) {
            Ok(None) => true,
            Ok(Some(dir)) => scope::inside(path, dir),
            Err(_) => false,
        })
    }

    /// 插件 `plugin` 的进程是否正在启动或在运行。
    pub(in crate::app) fn code_format_alive(&self, plugin: &str) -> bool {
        (self.plugins.as_ref())
            .and_then(|p| p.code.running.get(plugin))
            .is_some_and(|p| {
                matches!(p.phase, Phase::Starting | Phase::Running)
                    && !p.peer.as_ref().is_some_and(Peer::ended)
            })
    }

    /// 向插件 `plugin` 发出格式化请求 `ask`，返回插件进程的启动序号和请求序号。进程没有在运行、
    /// 插件没有持有文档的这一版本或无法接收时返回 `None`。
    pub(in crate::app) fn code_format_ask(
        &mut self,
        plugin: &str,
        ask: &FormatAsk<'_>,
    ) -> Option<(u64, u64)> {
        let running = (self.plugins.as_ref()).and_then(|p| p.code.running.get(plugin));
        let generation = running.filter(|p| p.running())?.generation;
        if !self.code_flush_document(plugin, ask.document, ask.revision) {
            return None;
        }
        let options = Json::object([
            ("tabSize", Json::Number(ask.tab_size as f64)),
            ("insertSpaces", Json::Bool(ask.insert_spaces)),
        ]);
        let mut fields = vec![
            ("document", Json::Number(ask.document.0 as f64)),
            ("revision", Json::Number(ask.revision as f64)),
            ("language", Json::String(ask.language.to_owned())),
            ("options", options),
        ];
        if let Some(range) = &ask.range {
            let range = Json::object([
                ("start", point(ask.text, range.start)),
                ("end", point(ask.text, range.end)),
            ]);
            fields.push(("range", range));
        }
        let process = (self.plugins.as_mut()).and_then(|p| p.code.running.get_mut(plugin))?;
        process.tokens += 1;
        let token = process.tokens;
        let body = Json::object([
            ("jsonrpc", Json::String("2.0".to_owned())),
            ("id", Json::Number(token as f64)),
            ("method", Json::String(METHOD.to_owned())),
            ("params", Json::object(fields)),
        ])
        .compact();
        process
            .send(body, Instant::now())
            .then_some((generation, token))
    }

    /// 插件 `plugin` 以 `body` 应答了请求 `id`，正文过大时为 `None`。请求是等待中的格式化请求
    /// 时把解读的结果交给格式化并返回真。
    pub(super) fn code_format_reply(&mut self, plugin: &str, id: u64, body: Option<&str>) -> bool {
        let running = (self.plugins.as_ref()).and_then(|p| p.code.running.get(plugin));
        let Some(call) = running.map(|process| (process.generation, id)) else {
            return false;
        };
        let Some((document, text)) = self.format_waiting(plugin, call) else {
            return false;
        };
        let outcome = match body {
            Some(body) => parse_reply(body, &text),
            None => Err(t!("plugin-log-code-format-bad-reply", count = MAX_EDITS)),
        };
        let result = match outcome {
            Ok(changes) => Ok(Formatted {
                lines: (changes.iter())
                    .map(|c| c.removed.lines().count().max(c.inserted.lines().count()))
                    .sum(),
                changes,
                tool: self.plugin_display_name(plugin),
            }),
            Err(reason) => {
                self.code_format_log(plugin, &reason);
                Err(FormatError::Failed(reason))
            }
        };
        self.format_answered(document, result);
        true
    }

    /// 在插件 `plugin` 的输出记录中写入格式化请求失败的原因 `reason`。
    pub(in crate::app) fn code_format_log(&mut self, plugin: &str, reason: &str) {
        let line = t!(
            "plugin-log-code-request-failed",
            method = METHOD,
            reason = reason
        );
        self.code_log(plugin, &line);
    }
}
