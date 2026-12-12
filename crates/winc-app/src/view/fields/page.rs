//! 页面多行输入框按字素缓存宽度。改动处从前一显示行重排，断行重合后接回旧坐标。

use super::*;
use crate::layout::{FieldLines, FieldTail};

const BATCH: usize = 8192;

impl FieldLines {
    /// 尚未测量的输入框不持有文字或坐标。
    pub(in crate::view) fn empty(font: Font) -> Self {
        Self {
            font,
            preedit: None,
            widths: Vec::new(),
            tail: None,
            wrap: AreaWrap {
                display: String::new(),
                end: 0,
                row_starts: Vec::new(),
                preedit: 0,
                preedit_span: Default::default(),
                caret: None,
            },
        }
    }

    /// 组字区内的字节不对应正文坐标，两端的公共文字只在组字区外比较。
    pub(in crate::view) fn change(
        &mut self,
        field: &mut TextField,
        preedit: Option<(usize, Option<usize>, &str)>,
        unchanged: bool,
    ) {
        let caret = field.caret();
        let composing = preedit.map_or("", |(_, _, text)| text);
        let old = &mut self.wrap;
        let old_len = old.display.len();
        let before = self.preedit.as_ref().map_or(old_len, |p| p.0);
        let (display, common, suffix) = if unchanged && (old.preedit == 0 || before == caret) {
            // 正文未变时只替换组字片段，不比较整段文字。
            let mut display = std::mem::take(&mut old.display);
            display.replace_range(caret..caret + old.preedit, composing);
            (display, caret.min(old.end), old_len - caret - old.preedit)
        } else {
            let text = tabs_as_spaces(field.text());
            let display = format!("{}{composing}{}", &text[..caret], &text[caret..]);
            let limit = before
                .min(preedit.map_or(display.len(), |p| p.0))
                .min(old.end);
            let common = old.display.as_bytes()[..limit]
                .iter()
                .zip(display.as_bytes())
                .take_while(|(a, b)| a == b)
                .count();
            let left = self.preedit.as_ref().map_or(common, |p| p.0 + old.preedit);
            let right = preedit.map_or(common, |p| p.0 + composing.len());
            let suffix = old.display.as_bytes()[left..]
                .iter()
                .rev()
                .zip(display.as_bytes()[right..].iter().rev())
                .take_while(|(a, b)| a == b)
                .count();
            (display, common, suffix)
        };
        let mut first = old
            .row_starts
            .partition_point(|&p| p <= common)
            .saturating_sub(1);
        if first > 0 && !display[..old.row_starts[first]].ends_with('\n') {
            first -= 1;
        }
        let start = old.row_starts.get(first).copied().unwrap_or(0);
        let delta = display.len() as isize - old_len as isize;
        let view = &mut field.view;
        let after = old_len - suffix;
        let past = old
            .row_starts
            .partition_point(|&p| {
                p < after || p == after && (old.preedit > 0 || !composing.is_empty())
            })
            .max(first + 1);
        self.tail = if old.end == old_len && past < old.lines() {
            let a = view.rows.partition_point(|&r| (r as usize) < past);
            let b = view.ends.partition_point(|&(r, ..)| (r as usize) < past);
            let mut starts = old.row_starts.split_off(past);
            for p in &mut starts {
                *p = p.saturating_add_signed(delta);
            }
            Some(Box::new(FieldTail {
                first: past as u32,
                starts,
                shift: (display.len() - composing.len()) as isize
                    - (old_len - old.preedit) as isize,
                view: FieldView {
                    rows: view.rows.split_off(a),
                    stops: view.stops.split_off(a),
                    ends: view.ends.split_off(b),
                    ..Default::default()
                },
            }))
        } else {
            None
        };
        let a = view.rows.partition_point(|&r| (r as usize) < first);
        view.rows.truncate(a);
        view.stops.truncate(a);
        view.ends
            .truncate(view.ends.partition_point(|&(r, ..)| (r as usize) < first));
        old.row_starts.truncate(first);
        // 重新量取改动两侧相邻的文字，保留其余字素的字距。
        let keep = self
            .tail
            .as_ref()
            .map_or(suffix.saturating_sub(64), |tail| {
                display.len() - tail.starts[0]
            });
        self.widths.splice(
            start..old_len - keep,
            std::iter::repeat_n(-1.0, display.len() - keep - start),
        );
        old.display = display;
        old.end = start;
        old.preedit = composing.len();
        old.caret = None;
        old.preedit_span = Default::default();
        self.preedit = preedit.map(|(at, cursor, text)| (at, cursor, text.to_owned()));
    }

    /// 一次只量取有变化的段落片段，续排时从尚未确定的行首开始。
    pub(in crate::view) fn advance(
        &mut self,
        frame: &mut Frame<'_>,
        width: f32,
        view: &mut FieldView,
    ) {
        let wrap = &mut self.wrap;
        let start = wrap.end;
        let rest = &wrap.display[start..];
        let batch = self
            .tail
            .as_ref()
            .and_then(|tail| tail.starts.get(1))
            .filter(|&&next| next > start)
            .map_or(BATCH, |&next| (next - start + 128).clamp(512, BATCH));
        let len = if rest.len() <= batch {
            rest.len()
        } else {
            rest.grapheme_indices(true)
                .find(|&(i, _)| i >= batch)
                .map_or(rest.len(), |(i, _)| i)
        };
        let mut stable = None;
        let mut part;
        let mut local = FieldView::default();
        {
            let shown = &rest[..len];
            let cache = &mut self.widths[start..start + len];
            measure(frame, self.font, shown, cache);
            let widths = shown.grapheme_indices(true).map(|(at, _)| cache[at]);
            let starts = self
                .tail
                .as_ref()
                .map_or(&[][..], |tail| tail.starts.as_slice());
            let mut at = starts.partition_point(|&p| p <= start);
            part = wrap_display(
                widths,
                width,
                &mut local,
                shown.to_owned(),
                (0, 0, None),
                |pos| {
                    while starts.get(at).is_some_and(|&p| p < start + pos) {
                        at += 1;
                    }
                    if starts.get(at) == Some(&(start + pos)) {
                        stable = Some(at);
                    }
                    stable.is_some()
                },
            );
            if len < rest.len() && part.lines() == 1 {
                // 单行超出批次时保留末尾字素，下一批从该边界继续。
                part.row_starts.push(len);
                if let Some(row) = local.rows.last_mut() {
                    *row = 1;
                }
                local
                    .ends
                    .push((0, len, local.stops.last().map_or(0.0, |p| p.1)));
            }
        }
        let first = wrap.lines() as u32;
        let rows = part.lines() - usize::from(stable.is_some() || len < rest.len());
        let end = start + part.row_starts.get(rows).copied().unwrap_or(len);
        wrap.row_starts
            .extend(part.row_starts[..rows].iter().map(|&p| start + p));
        let caret = self.preedit.as_ref().map_or(0, |p| p.0);
        let pl = wrap.preedit;
        let field_pos = |at| {
            if at <= caret {
                Some(at)
            } else if at <= caret + pl {
                None
            } else {
                Some(at - pl)
            }
        };
        if let Some((at, cursor, _)) = self.preedit.as_ref() {
            let place = |pos: usize| {
                if pos < start || pos > end || pos == end && end < wrap.display.len() {
                    return None;
                }
                local.row_and_x(pos - start).map(|(r, x)| (first + r, x))
            };
            if let Some(p) = place(*at) {
                wrap.preedit_span.0 = p;
            }
            if let Some(p) = place(*at + pl) {
                wrap.preedit_span.1 = p;
            }
            if let Some(p) = cursor.and_then(|offset| place(*at + offset)) {
                wrap.caret = Some(p);
            }
        }
        for (r, (p, x)) in local
            .rows
            .into_iter()
            .zip(local.stops)
            .take_while(|(r, _)| (*r as usize) < rows)
        {
            if let Some(pos) = field_pos(start + p) {
                view.rows.push(first + r);
                view.stops.push((pos, x));
            }
        }
        view.ends.extend(
            local
                .ends
                .into_iter()
                .take_while(|&(r, ..)| (r as usize) < rows)
                .filter_map(|(r, p, x)| Some((first + r, field_pos(start + p)?, x))),
        );
        wrap.end = end;
        if let Some(at) = stable
            && let Some(tail) = self.tail.take()
        {
            let old_row = tail.first + at as u32;
            let new_row = wrap.lines() as u32;
            wrap.row_starts.extend_from_slice(&tail.starts[at..]);
            let i = tail.view.rows.partition_point(|&r| r < old_row);
            let j = tail.view.ends.partition_point(|&(r, ..)| r < old_row);
            view.rows
                .extend(tail.view.rows[i..].iter().map(|&r| new_row + (r - old_row)));
            view.stops.extend(
                tail.view.stops[i..]
                    .iter()
                    .map(|&(p, x)| (p.saturating_add_signed(tail.shift), x)),
            );
            view.ends
                .extend(tail.view.ends[j..].iter().map(|&(r, p, x)| {
                    (
                        new_row + (r - old_row),
                        p.saturating_add_signed(tail.shift),
                        x,
                    )
                }));
            wrap.end = wrap.display.len();
        }
        if wrap.end == wrap.display.len() {
            self.tail = None;
        }
    }
}

fn measure(frame: &mut Frame<'_>, font: Font, text: &str, cache: &mut [f32]) {
    let mut base = 0;
    for paragraph in text.split('\n') {
        let end = base + paragraph.len();
        if end < text.len() {
            cache[end] = 0.0;
        }
        if let Some((from, _)) = paragraph
            .grapheme_indices(true)
            .find(|(at, _)| cache[base + at] < 0.0)
        {
            let to = paragraph
                .grapheme_indices(true)
                .rev()
                .find(|(at, _)| cache[base + at] < 0.0)
                .map_or(paragraph.len(), |(at, g)| at + g.len());
            let part = &paragraph[from..to];
            if part.len() == 1 {
                cache[base + from] = frame.measure(font, part);
            } else {
                let advances = frame.advances_in(font, paragraph, from..to);
                let mut i = 0;
                for (at, g) in part.grapheme_indices(true) {
                    let n = g.chars().count();
                    cache[base + from + at] = advances[i..i + n].iter().sum();
                    i += n;
                }
            }
        }
        base = end + 1;
    }
}
