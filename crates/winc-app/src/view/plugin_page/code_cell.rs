//! 代码框的折行和语法着色。折行随文字和尺寸更新，着色只在绘制时计算。

use super::*;
use std::hash::{DefaultHasher, Hash, Hasher};
use winc_syntax::TokenKind;

/// 超过此字符数时只绘制普通文字。
const MAX_HIGHLIGHT: usize = 50_000;
/// 代码框最多显示的行数，超过后在框内滚动。
const MAX_LINES: usize = 30;

/// 文字未变时，尺寸或组字状态变化才需要重新折行。
#[derive(Debug, Clone)]
struct Layout {
    width: f32,
    font: Font,
    scale: f32,
    cell: f32,
    /// 组字起点、组字文字中的光标位置和组字文字。
    preedit: Option<(usize, Option<usize>, String)>,
    wrap: AreaWrap,
}

/// 一个代码框的排版和着色缓存。
#[derive(Debug, Clone)]
pub(crate) struct CodeCell {
    /// 语言标识，空串表示未指定。
    pub language: Arc<str>,
    layout: Option<Layout>,
    /// 当前文字的散列，修改后在下次绘制时计算。
    hash: Option<u64>,
    /// 着色所用的文字散列、语言和每个字节所属的词法类别。
    tokens: Option<(u64, Arc<str>, Vec<TokenKind>)>,
}

impl CodeCell {
    /// 创建指定语言的空缓存。
    pub(crate) fn new(language: Arc<str>) -> Self {
        Self {
            language,
            layout: None,
            hash: None,
            tokens: None,
        }
    }

    /// 文字改变后清除折行和散列，若绘制前恢复原文仍可复用着色。
    pub(crate) fn edited(&mut self) {
        self.layout = None;
        self.hash = None;
    }

    /// 组字时按临时文字折行，组字结束时恢复正文排版。
    pub(super) fn height(
        &mut self,
        app: &App,
        frame: &mut Frame<'_>,
        width: f32,
        field: &mut TextField,
        focused: bool,
    ) -> f32 {
        let font = Font::mono(code_size(app.fonts.ui));
        let scale = frame.scale();
        let cell = app.metrics.cell;
        let text = app.ime.field_preedit.as_str();
        let preedit =
            (focused && !text.is_empty()).then(|| (field.caret(), app.preedit_cursor(text), text));
        if let Some(old) = &self.layout
            && (old.width, old.font, old.scale, old.cell) == (width, font, scale, cell)
            && old
                .preedit
                .as_ref()
                .map(|(at, cursor, s)| (*at, *cursor, s.as_str()))
                == preedit
        {
            return height(&old.wrap);
        }
        let wrap = wrap_area_field(app, frame, width, field, focused, font);
        let h = height(&wrap);
        self.layout = Some(Layout {
            width,
            font,
            scale,
            cell,
            wrap,
            preedit: preedit.map(|(at, cursor, s)| (at, cursor, s.to_owned())),
        });
        h
    }

    /// 按当前主题取色，切换主题时保留词法类别。
    pub(super) fn draw(
        &mut self,
        app: &App,
        frame: &mut Frame<'_>,
        area: Rect,
        field: &mut TextField,
        focused: bool,
    ) -> Option<Rect> {
        let layout = self.layout.as_ref()?;
        let text = field.text();
        let hash = *self.hash.get_or_insert_with(|| {
            let mut hasher = DefaultHasher::new();
            text.hash(&mut hasher);
            hasher.finish()
        });
        if self
            .tokens
            .as_ref()
            .is_none_or(|(h, lang, _)| *h != hash || *lang != self.language)
        {
            self.tokens = Some((
                hash,
                Arc::clone(&self.language),
                highlight(&self.language, text),
            ));
        }
        let (_, _, kinds) = self.tokens.as_ref()?;
        let colour = |at| {
            app.palette
                .token(kinds.get(at).copied().unwrap_or(TokenKind::Text))
        };
        let style: AreaStyle<'_> = (layout.font, "", (!kinds.is_empty()).then_some(&colour));
        draw_area_field(app, frame, area, field, &layout.wrap, focused, style)
    }
}

fn height(wrap: &AreaWrap) -> f32 {
    wrap.lines().min(MAX_LINES) as f32 * AREA_LINE + 2.0 * FIELD_PAD
}

/// 将行内字符范围换算为全文的字节范围，换行符和未覆盖的字符保留普通文字颜色。
fn highlight(language: &str, text: &str) -> Vec<TokenKind> {
    let Some(language) = winc_syntax::fence(language) else {
        return Vec::new();
    };
    if text.chars().nth(MAX_HIGHLIGHT).is_some() {
        return Vec::new();
    }
    let rows = winc_syntax::highlight_block(language, text);
    let mut kinds = vec![TokenKind::Text; text.len()];
    let mut offset = 0;
    let mut bytes = Vec::new();
    for (line, tokens) in text.split('\n').zip(rows) {
        bytes.clear();
        bytes.extend(line.char_indices().map(|(at, _)| offset + at));
        offset += line.len();
        for token in tokens {
            let start = bytes.get(token.start).copied().unwrap_or(offset);
            let end = bytes.get(token.end).copied().unwrap_or(offset);
            if start < end {
                kinds[start..end].fill(token.kind);
            }
        }
        offset += 1;
    }
    kinds
}
