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

    /// 绘制期间借用布局中的坐标，前台输入框保留滚动位置和坐标的弱引用。
    pub(super) fn with_view<T>(
        &mut self,
        input: &mut PageField,
        background: bool,
        action: impl FnOnce(&mut Self, &mut PageField) -> T,
    ) -> T {
        let mut geometry = self.geometry.take().unwrap_or_default();
        let mut saved = std::mem::take(&mut input.field.view);
        if !background {
            saved.cached = Default::default();
        }
        std::mem::swap(&mut input.field.view, Arc::make_mut(&mut geometry));
        if !background {
            input.field.view.scroll = saved.scroll;
            input.field.view.follow = saved.follow;
            input.field.view.wheeled = saved.wheeled;
        }
        let result = action(self, input);
        std::mem::swap(&mut input.field.view, Arc::make_mut(&mut geometry));
        input.field.view = if background {
            saved
        } else {
            FieldView {
                cached: Arc::downgrade(&geometry),
                area: geometry.area,
                origin: geometry.origin,
                top: geometry.top,
                scroll: geometry.scroll,
                line_height: geometry.line_height,
                follow: geometry.follow,
                wheeled: geometry.wheeled,
                ..FieldView::default()
            }
        };
        self.geometry = Some(geometry);
        result
    }

    /// 不可见的输入框只保留限高所需的行数，组字时仅更新受影响的行。
    pub(super) fn measure(
        &mut self,
        app: &App,
        frame: &mut Frame<'_>,
        width: f32,
        input: &mut PageField,
        focused: bool,
        detail: bool,
    ) -> f32 {
        let code = input.language.is_some();
        let font = if code {
            Font::mono(code_size(app.fonts.ui))
        } else {
            Font::ui(app.fonts.ui)
        };
        let scale = frame.scale();
        let cell = app.metrics.cell;
        let field = &mut input.field;
        let text = if focused {
            app.ime.field_preedit.as_str()
        } else {
            ""
        };
        let preedit = (!text.is_empty()).then(|| (field.caret(), app.preedit_cursor(text), text));
        let stamp = (input.revision, width, font, scale, cell);
        let stable = self
            .measured
            .is_some_and(|(rev, w, f, s, c, _)| (rev, w, f, s, c) == stamp);
        if stable && let Some(old) = &mut self.lines {
            let previous = old
                .preedit
                .as_ref()
                .map(|(at, cursor, s)| (*at, *cursor, s.as_str()));
            if previous == preedit {
                return height(&old.wrap, code);
            }
            if detail && previous.is_none_or(|(at, _, _)| at == field.caret()) {
                rewrap_preedit(app, frame, (width, font), field, &mut old.wrap, text);
                old.preedit = preedit.map(|(at, cursor, s)| (at, cursor, s.to_owned()));
                let h = height(&old.wrap, code);
                self.measured = Some((input.revision, width, font, scale, cell, h));
                return h;
            }
        }
        let h = if detail {
            let wrap = wrap_area_field(app, frame, width, field, focused, font);
            let h = height(&wrap, code);
            self.lines = Some(Box::new(FieldLines {
                font,
                wrap,
                preedit: preedit.map(|(at, cursor, s)| (at, cursor, s.to_owned())),
            }));
            h
        } else {
            if stable
                && self.lines.is_none()
                && let Some((.., h)) = self.measured
            {
                return h;
            }
            self.lines = None;
            let limit = if code { MAX_LINES } else { FIELD_LINES.1 };
            let rows = area_rows(frame, font, width, field.text(), limit);
            rows.max(if code { 1 } else { FIELD_LINES.0 }) as f32 * AREA_LINE + 2.0 * FIELD_PAD
        };
        self.measured = Some((input.revision, width, font, scale, cell, h));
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
