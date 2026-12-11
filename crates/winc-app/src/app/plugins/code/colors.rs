//! 代码插件为跟踪的文档给出的颜色，叠加在词法和语义标记的着色之上。

use std::cell::Cell;

use winc_editor::{Document, DocumentId};
use winc_syntax::Token;

use crate::app::lsp::{LineToken, Shift, overlay};

use super::*;

/// 一次换算的结果，键为颜色的版本和文档的版本。
type ShiftMemo = ((u64, u64), Option<Shift>);

/// 一个插件为一个文档给出的颜色。
#[derive(Debug)]
pub(super) struct Colors {
    /// 给出颜色的插件。
    plugin: String,
    /// 颜色对应的文档版本。
    revision: u64,
    /// 该版本文本的行数，用于换算其后修改增减的行。
    lines: usize,
    /// 按行和列排序、互不重叠的各段颜色。
    tokens: Vec<LineToken>,
    /// 最近一次换算的修改，绘制每行时复用。
    shift: Cell<Option<ShiftMemo>>,
}

impl Colors {
    /// 文档 `doc` 第 `line` 行可用的颜色。颜色的版本落后时按其后的修改平移，修改所在的行只保留
    /// 修改之前的部分，修改覆盖的行和无法换算时没有颜色。
    fn row(&self, doc: &Document, line: usize) -> &[LineToken] {
        let (line, limit) = if self.revision == doc.revision {
            (line, usize::MAX)
        } else {
            match self.shift(doc).and_then(|shift| shift.map(line)) {
                Some(mapped) => mapped,
                None => return &[],
            }
        };
        let start = self.tokens.partition_point(|token| token.line < line);
        let end = self.tokens.partition_point(|token| token.line <= line);
        let row = &self.tokens[start..end];
        &row[..row.partition_point(|token| token.token.end <= limit)]
    }

    /// 颜色的版本之后文档 `doc` 经过的修改，多处修改取覆盖各处的范围。
    fn shift(&self, doc: &Document) -> Option<Shift> {
        let key = (self.revision, doc.revision);
        if let Some((seen, shift)) = self.shift.get()
            && seen == key
        {
            return shift;
        }
        let shift = (doc.byte_span_since(self.revision))
            .and_then(|edit| Shift::new(doc.text().rope()?, &edit, self.lines));
        self.shift.set(Some((key, shift)));
        shift
    }
}

/// 去掉插件 `plugin` 为文档 `id` 给出的颜色。
pub(super) fn forget_colors(
    colors: &mut HashMap<DocumentId, Vec<Colors>>,
    id: DocumentId,
    plugin: &str,
) {
    if let Some(list) = colors.get_mut(&id) {
        list.retain(|colors| colors.plugin != plugin);
        if list.is_empty() {
            colors.remove(&id);
        }
    }
}

impl App {
    /// 以插件 `plugin` 为文档版本 `(document, revision)` 给出的 `tokens` 替换它此前给出的颜色。
    ///
    /// 版本不是文档的当前版本时忽略，插件会收到其后的改动并重新给出。插件没有跟踪该文档，或有
    /// 种类无法识别的段时写入输出记录。
    pub(super) fn code_set_colors(
        &mut self,
        plugin: &str,
        (document, revision): (u64, u64),
        mut tokens: Vec<LineToken>,
        dropped: usize,
    ) {
        let id = DocumentId(document);
        let followed = (self.plugins.as_ref())
            .and_then(|p| p.code.running.get(plugin))
            .is_some_and(|p| p.followed.contains(&id));
        if !followed || self.editor.document(id).is_none() {
            let text = t!("plugin-log-code-colors-unfollowed", document = document);
            self.code_log(plugin, &text);
            return;
        }
        if dropped > 0 {
            let text = t!("plugin-log-code-colors-dropped", count = dropped);
            self.code_log(plugin, &text);
        }
        let (Some(plugins), Some(doc)) = (self.plugins.as_mut(), self.editor.document(id)) else {
            return;
        };
        let (Some(rope), true) = (doc.text().rope(), doc.revision == revision) else {
            return;
        };
        let lines = rope.len_lines();
        tokens.retain(|token| token.line < lines && token.token.start < token.token.end);
        tokens.sort_unstable_by_key(|token| (token.line, token.token.start));
        let mut kept: Vec<LineToken> = Vec::with_capacity(tokens.len());
        for token in tokens {
            let overlaps = kept.last().is_some_and(|last: &LineToken| {
                last.line == token.line && last.token.end > token.token.start
            });
            if !overlaps {
                kept.push(token);
            }
        }
        forget_colors(&mut plugins.code.colors, id, plugin);
        if !kept.is_empty() {
            (plugins.code.colors.entry(id).or_default()).push(Colors {
                plugin: plugin.to_owned(),
                revision,
                lines,
                tokens: kept,
                shift: Cell::new(None),
            });
        }
        self.request_redraw();
    }

    /// 把插件给文档 `doc` 第 `line` 行的颜色叠加到着色结果 `tokens` 上，范围与参数同
    /// [`App::lsp_highlight_line`]。没有插件颜色时不做什么。
    pub(crate) fn plugin_highlight_line(
        &self,
        doc: &Document,
        line: usize,
        (from, len): (usize, usize),
        tokens: &mut Vec<Token>,
        merged: &mut Vec<Token>,
    ) {
        let list = (self.plugins.as_ref()).and_then(|p| p.code.colors.get(&doc.id));
        for colors in list.into_iter().flatten() {
            overlay(tokens, merged, colors.row(doc, line), from, len);
        }
    }
}
