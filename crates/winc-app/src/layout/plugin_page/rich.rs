//! 富文本段落的排版：按宽度折行，一段文字跨过折行处时两边保持同样的样式。等宽的段落像代码块
//! 一样按字折行。

use cpui_render::Font;

use super::code::{code_line, code_size};
use super::text_line;
use crate::app::plugins::pages::{RichText, SpanStyle, Tone, link_index};
use crate::layout::wrap::wrap_ranges;

/// 带色调的段落中文字到底色边缘的距离（逻辑像素）。
pub(crate) const TONE_PAD: f32 = 8.0;

/// 一行中样式相同的一段文字。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RichRun {
    /// 这段文字。
    pub text: String,
    /// 在段落中的起始字节。
    pub start: usize,
    /// 所属的文字段在 [`RichLines::styles`] 中的序号。
    pub span: usize,
    /// 左边距行首的距离（逻辑像素）。
    pub x: f32,
    /// 宽度（逻辑像素）。
    pub w: f32,
}

impl RichRun {
    fn blank(start: usize) -> Self {
        Self {
            text: String::new(),
            start,
            span: 0,
            x: 0.0,
            w: 0.0,
        }
    }
}

/// 排好的富文本段落。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RichLines {
    /// 各行，每行是按位置排列的文字段。
    pub lines: Vec<Vec<RichRun>>,
    /// 各文字段的样式。
    pub styles: Vec<SpanStyle>,
    /// 段落范围，绘制时只解析当前焦点的链接序号。
    scope: u64,
    /// 是否用等宽字体。
    pub mono: bool,
    /// 没有字色的文字是否用次要颜色。
    pub muted: bool,
    /// 色调。
    pub tone: Option<Tone>,
}

impl RichLines {
    /// 当前焦点对应的链接文字段。
    pub(crate) fn focused_span(&self, key: &str) -> Option<usize> {
        let index = link_index(self.scope, key)?;
        self.styles.get(index)?.link.as_ref()?;
        Some(index)
    }

    /// 正文字号为 `size` 时段落的高度（逻辑像素），含色调的留白。
    pub(crate) fn height(&self, size: f32) -> f32 {
        let pad = if self.tone.is_some() { TONE_PAD } else { 0.0 };
        self.lines.len() as f32 * rich_line(size, self.mono) + 2.0 * pad
    }
}

/// 正文字号为 `size` 时样式为 `style` 的文字的字体，`mono` 为真时用等宽字体。
pub(crate) fn rich_font(size: f32, mono: bool, style: &SpanStyle) -> Font {
    let font = match mono {
        true => Font::mono(code_size(size)),
        false => Font::ui(size),
    };
    let font = if style.bold { font.bold() } else { font };
    if style.italic { font.italic() } else { font }
}

/// 正文字号为 `size` 时段落一行的高度（逻辑像素），`mono` 为真时同代码块。
pub(crate) fn rich_line(size: f32, mono: bool) -> f32 {
    match mono {
        true => code_line(size),
        false => text_line(size),
    }
}

/// 把 `rich` 排进宽度 `width`，正文字号为 `size`。`measure` 返回一段文字在给定字体下的宽度。
pub(super) fn lay_rich(
    rich: &RichText,
    scope: u64,
    width: f32,
    size: f32,
    measure: &mut dyn FnMut(Font, &str) -> f32,
) -> RichLines {
    let pad = if rich.tone.is_some() { TONE_PAD } else { 0.0 };
    let room = (width - 2.0 * pad).max(1.0);
    let lines = match rich.mono {
        true => mono_lines(rich, room, size, measure),
        false => prose_lines(rich, room, size, measure),
    };
    let styles: Vec<SpanStyle> = rich.spans.iter().map(|span| span.style.clone()).collect();
    RichLines {
        lines,
        styles,
        scope,
        mono: rich.mono,
        muted: rich.muted,
        tone: rich.tone,
    }
}

/// 字节位置 `at` 所在的文字段的序号。
fn span_at(rich: &RichText, at: usize) -> usize {
    rich.spans.partition_point(|span| span.end <= at)
}

/// 把全文中字节范围 `start..end` 的文字按文字段分开，依次给出（段序号，起点，终点）。
fn pieces(
    rich: &RichText,
    start: usize,
    end: usize,
) -> impl Iterator<Item = (usize, usize, usize)> {
    let mut at = start;
    std::iter::from_fn(move || {
        if at >= end {
            return None;
        }
        let span = span_at(rich, at);
        let stop = rich.spans.get(span).map_or(end, |span| span.end.min(end));
        let piece = (span, at, stop);
        at = stop;
        Some(piece)
    })
}

/// 按词折行：用界面字体，每段文字按自己的粗细和斜体量取宽度。
fn prose_lines(
    rich: &RichText,
    room: f32,
    size: f32,
    measure: &mut dyn FnMut(Font, &str) -> f32,
) -> Vec<Vec<RichRun>> {
    let text = rich.text.as_str();
    let mut base = 0;
    let mut width_of = |start: usize, end: usize| -> f32 {
        (pieces(rich, start, end))
            .map(|(span, from, to)| {
                measure(
                    rich_font(size, false, &rich.spans[span].style),
                    &text[from..to],
                )
            })
            .sum()
    };
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let wrapped = wrap_ranges(
            paragraph.trim_end_matches('\r'),
            room,
            |part| width_of(base + part.start, base + part.end),
            |line| base + line.start..base + line.end,
        );
        base += paragraph.len() + 1;
        for line in wrapped {
            if line.is_empty() {
                lines.push(vec![RichRun::blank(line.start)]);
                continue;
            }
            let mut pen = 0.0;
            let runs = (pieces(rich, line.start, line.end))
                .map(|(span, from, to)| {
                    let w = width_of(from, to);
                    let run = RichRun {
                        text: text[from..to].to_owned(),
                        start: from,
                        span,
                        x: pen,
                        w,
                    };
                    pen += w;
                    run
                })
                .collect();
            lines.push(runs);
        }
    }
    lines
}

/// 按字折行：ASCII 字符占一格，其余字符按实际宽度，与代码块相同。
fn mono_lines(
    rich: &RichText,
    room: f32,
    size: f32,
    measure: &mut dyn FnMut(Font, &str) -> f32,
) -> Vec<Vec<RichRun>> {
    let cell = measure(Font::mono(code_size(size)), "0");
    let mut lines = Vec::new();
    let mut start = 0;
    for paragraph in rich.text.split('\n') {
        let mut line: Vec<RichRun> = Vec::new();
        let mut pen = 0.0;
        for (at, c) in paragraph.char_indices().filter(|&(_, c)| c != '\r') {
            let span = span_at(rich, start + at);
            let w = match c.is_ascii() {
                true => cell,
                false => {
                    let style = rich.spans.get(span).map(|span| &span.style);
                    let font = rich_font(size, true, style.unwrap_or(&SpanStyle::default()));
                    measure(font, c.encode_utf8(&mut [0; 4]))
                }
            };
            if pen + w > room && pen > 0.0 {
                lines.push(std::mem::take(&mut line));
                pen = 0.0;
            }
            match line.last_mut() {
                Some(run) if run.span == span => {
                    run.text.push(c);
                    run.w += w;
                }
                _ => line.push(RichRun {
                    text: c.to_string(),
                    start: start + at,
                    span,
                    x: pen,
                    w,
                }),
            }
            pen += w;
        }
        if line.is_empty() {
            line.push(RichRun::blank(start));
        }
        lines.push(line);
        start += paragraph.len() + 1;
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::plugins::pages::Span;

    /// 每个字符宽 10 逻辑像素。
    fn measure(_: Font, text: &str) -> f32 {
        text.chars().count() as f32 * 10.0
    }

    fn rich(text: &str, plain_end: usize, mono: bool) -> RichText {
        let bold = SpanStyle {
            bold: true,
            ..SpanStyle::default()
        };
        RichText {
            text: text.into(),
            controls: Vec::new(),
            spans: vec![
                Span {
                    end: plain_end,
                    style: SpanStyle::default(),
                },
                Span {
                    end: text.len(),
                    style: bold,
                },
            ],
            mono,
            muted: false,
            tone: None,
        }
    }

    #[test]
    fn narrow_styled_url_keeps_original_byte_ranges() {
        let url = format!("https://example.org/{}", "abc".repeat(100));
        let text = format!("网址\r\n{url}");
        let lines = lay_rich(
            &rich(&text, text.len() - url.len(), false),
            0,
            25.0,
            14.0,
            &mut measure,
        );
        let runs = lines.lines[1..].iter().flatten();
        assert!(runs.clone().all(|run| run.span == 1 && run.w <= 25.0));
        assert_eq!(runs.map(|run| run.text.as_str()).collect::<String>(), url);
    }

    /// 按词折行时折到下一行的部分保持原来的样式，一行中两种样式各成一段并接着排。等宽的段落按
    /// 字折行，折行处的两边同样保持样式。
    #[test]
    fn rich_wrap_keeps_span_styles_across_breaks_and_mono_wraps_on_cells() {
        let shown = |lines: &RichLines| -> Vec<Vec<(String, usize, f32)>> {
            (lines.lines.iter())
                .map(|line| {
                    (line.iter())
                        .map(|run| (run.text.clone(), run.span, run.x))
                        .collect()
                })
                .collect()
        };
        let prose = lay_rich(&rich("ab cd ef", 3, false), 0, 50.0, 14.0, &mut measure);
        assert_eq!(
            shown(&prose),
            [
                vec![("ab ".into(), 0, 0.0), ("cd".into(), 1, 30.0)],
                vec![("ef".into(), 1, 0.0)],
            ]
        );
        let mono = lay_rich(&rich("abcdefghij", 4, true), 0, 35.0, 14.0, &mut measure);
        assert_eq!(
            shown(&mono),
            [
                vec![("abc".into(), 0, 0.0)],
                vec![("d".into(), 0, 0.0), ("ef".into(), 1, 10.0)],
                vec![("ghi".into(), 1, 0.0)],
                vec![("j".into(), 1, 0.0)],
            ]
        );
    }
}
