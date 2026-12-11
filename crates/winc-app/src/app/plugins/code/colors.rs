//! 代码插件为跟踪的文档给出的颜色，叠加在词法和语义标记的着色之上。

use std::cell::Cell;
use std::ops::Range;

use winc_editor::{Document, DocumentId};
use winc_syntax::Token;

use crate::app::lsp::{LineToken, Shift, overlay};

use super::*;

/// 一个插件为一个文档保存的颜色段数上限。
const MAX_STORED: usize = 500_000;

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

    /// 换算到文档 `doc` 当前版本的颜色。修改覆盖的行和修改开始一行中修改之后的部分没有颜色，
    /// 无法换算时为空。
    fn rebased(self, doc: &Document) -> Vec<LineToken> {
        if self.revision == doc.revision {
            return self.tokens;
        }
        let Some(shift) = self.shift(doc) else {
            return Vec::new();
        };
        (self.tokens.into_iter())
            .filter_map(|token| {
                let (line, limit) = shift.forward(token.line)?;
                (token.token.end <= limit).then_some(LineToken { line, ..token })
            })
            .collect()
    }

    /// 颜色版本中的行 `lines` 在文档 `doc` 当前文本中对应的行，含其后修改覆盖的行。无法换算时
    /// 为 `None`。
    fn forward_lines(&self, doc: &Document, lines: Range<usize>) -> Option<Range<usize>> {
        if self.revision == doc.revision || lines.is_empty() {
            return Some(lines);
        }
        let shift = self.shift(doc)?;
        let edited = shift.edited();
        let start = shift
            .forward(lines.start)
            .map_or(edited.start, |(line, _)| line);
        let end = (shift.forward(lines.end - 1)).map_or(edited.end, |(line, _)| line + 1);
        Some(start..end.max(start))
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
    /// 给出 `lines` 时只替换这些行，此前的颜色和新给的颜色都换算到当前版本后合并。
    ///
    /// 版本须是最近发给插件的版本之一，否则忽略。版本落后时颜色随其后的修改平移，修改覆盖的
    /// 行等插件处理那些修改后再给出。插件没有跟踪该文档，有种类无法识别的段，或颜色总数超过
    /// 上限时写入输出记录。
    pub(super) fn code_set_colors(
        &mut self,
        plugin: &str,
        (document, revision): (u64, u64),
        lines: Option<Range<usize>>,
        mut tokens: Vec<LineToken>,
        dropped: usize,
    ) {
        let id = DocumentId(document);
        let followed = (self.plugins.as_ref())
            .and_then(|p| p.code.running.get(plugin))
            .is_some_and(|p| p.followed.contains_key(&id));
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
        let sent = (plugins.code.running.get(plugin))
            .and_then(|process| process.followed.get(&id))
            .and_then(|followed| followed.sent.iter().find(|&&(at, _)| at == revision));
        let (Some(rope), Some(&(_, count))) = (doc.text().rope(), sent) else {
            return;
        };
        tokens.retain(|token| token.line < count && token.token.start < token.token.end);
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
        let given = Colors {
            plugin: plugin.to_owned(),
            revision,
            lines: count,
            tokens: kept,
            shift: Cell::new(None),
        };
        let list = plugins.code.colors.entry(id).or_default();
        let earlier = (list.iter().position(|colors| colors.plugin == plugin))
            .map(|index| list.swap_remove(index));
        let colors = match lines.map(|lines| given.forward_lines(doc, lines)) {
            None => given,
            Some(None) => {
                list.extend(earlier);
                return;
            }
            Some(Some(lines)) => {
                let mut tokens = earlier.map_or_else(Vec::new, |earlier| earlier.rebased(doc));
                let from = tokens.partition_point(|token| token.line < lines.start);
                let to = tokens.partition_point(|token| token.line < lines.end);
                tokens.splice(from..to, given.rebased(doc));
                Colors {
                    plugin: plugin.to_owned(),
                    revision: doc.revision,
                    lines: rope.len_lines(),
                    tokens,
                    shift: Cell::new(None),
                }
            }
        };
        let stored = colors.tokens.len();
        if (1..=MAX_STORED).contains(&stored) {
            list.push(colors);
        }
        if list.is_empty() {
            plugins.code.colors.remove(&id);
        }
        if stored > MAX_STORED {
            let text = t!("plugin-log-code-colors-too-many", count = MAX_STORED);
            self.code_log(plugin, &text);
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
