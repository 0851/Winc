//! 代码框的折行和语法着色。折行随文字和尺寸更新，着色只在绘制时计算。

use super::*;
use crate::layout::{FieldLines, FieldPaint};
use winc_syntax::TokenKind;

use crate::app::plugins::pages::{MAX_HIGHLIGHT, MAX_LINES};

impl FieldPaint {
    /// 用折行后的光标行定位，先校正输入框自身的滚动量。
    pub(super) fn reveal_caret(&self, input: &mut PageField) -> Option<(f32, f32)> {
        let wrap = &self.lines.as_ref()?.wrap;
        let field = &mut input.field;
        let row = if wrap.preedit == 0 {
            field.caret_place()?.0
        } else {
            wrap.caret.unwrap_or(wrap.preedit_span.1).0
        };
        let room = height(wrap, input.language.is_some()) - 2.0 * FIELD_PAD;
        let top = row as f32 * AREA_LINE;
        let max = (wrap.lines() as f32 * AREA_LINE - room).max(0.0);
        let scroll = field
            .view
            .scroll
            .max(top + AREA_LINE - room)
            .min(top)
            .clamp(0.0, max);
        field.view.scroll = scroll;
        Some((FIELD_PAD + top - scroll, AREA_LINE))
    }

    /// 组字时按临时文字折行，组字结束时恢复正文排版。
    pub(super) fn height(
        &mut self,
        app: &App,
        frame: &mut Frame<'_>,
        width: f32,
        input: &mut PageField,
        focused: bool,
    ) -> f32 {
        let code = input.language.is_some();
        let field = &mut input.field;
        let font = if code {
            Font::mono(code_size(app.fonts.ui))
        } else {
            Font::ui(app.fonts.ui)
        };
        let scale = frame.scale();
        let cell = app.metrics.cell;
        let text = app.ime.field_preedit.as_str();
        let preedit =
            (focused && !text.is_empty()).then(|| (field.caret(), app.preedit_cursor(text), text));
        if let Some(old) = &self.lines
            && old.revision == input.revision
            && (old.width, old.font, old.scale, old.cell) == (width, font, scale, cell)
            && old
                .preedit
                .as_ref()
                .map(|(at, cursor, s)| (*at, *cursor, s.as_str()))
                == preedit
        {
            return height(&old.wrap, code);
        }
        let wrap = wrap_area_field(app, frame, width, field, focused, font);
        let h = height(&wrap, code);
        self.lines = Some(FieldLines {
            revision: input.revision,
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
        input: &mut PageField,
        placeholder: &str,
        focused: bool,
    ) -> Option<Rect> {
        let field = &mut input.field;
        let layout = self.lines.as_ref()?;
        let Some(language) = &input.language else {
            return draw_area_field(
                app,
                frame,
                area,
                field,
                &layout.wrap,
                focused,
                (layout.font, placeholder, None),
            );
        };
        if self
            .tokens
            .as_ref()
            .is_none_or(|(rev, lang, _)| *rev != input.revision || lang != language)
        {
            self.tokens = Some((
                input.revision,
                language.clone(),
                highlight(language, field.text()),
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

fn height(wrap: &AreaWrap, code: bool) -> f32 {
    let lines = if code {
        wrap.lines().min(MAX_LINES)
    } else {
        wrap.lines().clamp(FIELD_LINES.0, FIELD_LINES.1)
    };
    lines as f32 * AREA_LINE + 2.0 * FIELD_PAD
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
