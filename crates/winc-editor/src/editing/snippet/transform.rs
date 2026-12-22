use std::sync::Arc;

use fancy_regex::{Captures, Regex, RegexBuilder};

const MAX_REGEX_BYTES: usize = 256;
const MAX_FORMAT_BYTES: usize = 1024;
const MAX_OUTPUT_BYTES: usize = 1 << 20;
const REGEX_BACKTRACK_LIMIT: usize = 10_000;
const REGEX_SIZE_LIMIT: usize = 256 << 10;

/// 在变量求值或离开制表位时执行的正则替换。
#[derive(Clone, Debug)]
pub struct Transform(Arc<Replacement>);

#[derive(Debug)]
struct Replacement {
    regex: Regex,
    format: Vec<Format>,
    global: bool,
}

#[derive(Debug)]
enum Format {
    Text(String),
    Capture(usize, Modifier),
}

#[derive(Debug)]
enum Modifier {
    Value,
    Case(Case),
    Conditional(Option<String>, Option<String>),
}

#[derive(Debug)]
enum Case {
    Upper,
    Lower,
    Capital,
    Camel,
    Pascal,
}

impl Transform {
    pub(super) fn new(regex: &str, format: &str, flags: &str) -> Option<Self> {
        if regex.len() > MAX_REGEX_BYTES || format.len() > MAX_FORMAT_BYTES {
            return None;
        }
        let modes: String = flags.chars().filter(|&ch| ch != 'g').collect();
        let pattern = if modes.is_empty() {
            regex.to_owned()
        } else {
            format!("(?{modes}){regex}")
        };
        let regex = RegexBuilder::new(&pattern)
            .backtrack_limit(REGEX_BACKTRACK_LIMIT)
            .delegate_size_limit(REGEX_SIZE_LIMIT)
            .build()
            .ok()?;
        Some(Self(Arc::new(Replacement {
            regex,
            format: Format::parse(format),
            global: flags.contains('g'),
        })))
    }

    /// 对 `value` 执行替换并返回结果（默认上限 1 MiB）。
    pub fn apply(&self, value: &str) -> String {
        self.apply_bounded(value, MAX_OUTPUT_BYTES)
    }

    /// 对 `value` 执行有界替换，输出达到 `max_bytes` 时立即截断并返回。
    pub fn apply_bounded(&self, value: &str, max_bytes: usize) -> String {
        let Replacement {
            regex,
            format,
            global,
        } = &*self.0;
        let render = |caps: Option<&Captures<'_, str>>| {
            let mut text = String::new();
            for piece in format {
                if text.len() >= max_bytes {
                    break;
                }
                match piece {
                    Format::Text(s) => push_bounded(&mut text, s, max_bytes),
                    Format::Capture(group, modifier) => {
                        let value = caps
                            .and_then(|caps| caps.get(*group))
                            .map_or("", |m| m.as_str());
                        let mut piece_text = String::new();
                        modifier.write(value, &mut piece_text);
                        push_bounded(&mut text, &piece_text, max_bytes);
                    }
                }
            }
            text
        };
        let mut out = String::new();
        let mut pos = 0;
        let mut matched = false;
        while pos <= value.len() && out.len() < max_bytes {
            let Ok(Some(caps)) = regex.captures_from_pos(value, pos) else {
                break;
            };
            let Some(m) = caps.get(0) else {
                break;
            };
            matched = true;
            push_bounded(&mut out, &value[pos..m.start()], max_bytes);
            if out.len() < max_bytes {
                push_bounded(&mut out, &render(Some(&caps)), max_bytes);
            }
            if !*global {
                pos = m.end();
                break;
            }
            if m.start() == m.end() {
                let Some(ch) = value[m.end()..].chars().next() else {
                    pos = value.len();
                    break;
                };
                push_bounded(
                    &mut out,
                    &value[m.end()..m.end() + ch.len_utf8()],
                    max_bytes,
                );
                pos = m.end() + ch.len_utf8();
            } else {
                pos = m.end();
            }
        }
        if !matched {
            if format.iter().any(|part| {
                matches!(part, Format::Capture(_, Modifier::Conditional(_, Some(s))) if !s.is_empty())
            }) {
                return render(None);
            }
            push_bounded(&mut out, value, max_bytes);
            return out;
        }
        if pos < value.len() && out.len() < max_bytes {
            push_bounded(&mut out, &value[pos..], max_bytes);
        }
        out
    }
}

fn push_bounded(out: &mut String, slice: &str, max_bytes: usize) {
    let room = max_bytes.saturating_sub(out.len());
    if room == 0 {
        return;
    }
    if slice.len() <= room {
        out.push_str(slice);
        return;
    }
    let mut end = room;
    while !slice.is_char_boundary(end) {
        end -= 1;
    }
    out.push_str(&slice[..end]);
}

impl Format {
    fn parse(mut rest: &str) -> Vec<Self> {
        let mut parts = Vec::new();
        let mut text = String::new();
        while let Some(ch) = take(&mut rest) {
            if ch == '$'
                && let Some((capture, after)) = Self::capture(rest)
            {
                if !text.is_empty() {
                    parts.push(Self::Text(std::mem::take(&mut text)));
                }
                parts.push(capture);
                rest = after;
            } else if ch == '\\' && rest.starts_with(['\\', '$', '/', '}']) {
                text.extend(take(&mut rest));
            } else {
                text.push(ch);
            }
        }
        if !text.is_empty() {
            parts.push(Self::Text(text));
        }
        parts
    }

    fn capture(rest: &str) -> Option<(Self, &str)> {
        let (braced, mut rest) = match rest.strip_prefix('{') {
            Some(rest) => (true, rest),
            None => (false, rest),
        };
        let end = rest
            .find(|ch: char| !ch.is_ascii_digit())
            .unwrap_or(rest.len());
        let number = rest[..end].parse().ok()?;
        rest = &rest[end..];
        let modifier = if braced {
            if let Some(after) = rest.strip_prefix('}') {
                rest = after;
                Modifier::Value
            } else {
                rest = rest.strip_prefix(':')?;
                let modifier = Modifier::parse(&mut rest)?;
                rest = rest.strip_prefix('}')?;
                modifier
            }
        } else {
            Modifier::Value
        };
        Some((Self::Capture(number, modifier), rest))
    }
}

impl Modifier {
    fn parse(rest: &mut &str) -> Option<Self> {
        Some(match rest.chars().next()? {
            '/' => {
                let end = rest.find('}')?;
                let case = match &rest[1..end] {
                    "upcase" => Case::Upper,
                    "downcase" => Case::Lower,
                    "capitalize" => Case::Capital,
                    "camelcase" => Case::Camel,
                    "pascalcase" => Case::Pascal,
                    _ => return None,
                };
                *rest = &rest[end..];
                Self::Case(case)
            }
            '+' => {
                *rest = &rest[1..];
                Self::Conditional(Some(until(rest, '}')?), None)
            }
            '?' => {
                *rest = &rest[1..];
                let yes = until(rest, ':')?;
                *rest = rest.strip_prefix(':')?;
                Self::Conditional(Some(yes), Some(until(rest, '}')?))
            }
            '-' => {
                *rest = &rest[1..];
                Self::Conditional(None, Some(until(rest, '}')?))
            }
            _ => Self::Conditional(None, Some(until(rest, '}')?)),
        })
    }

    fn write(&self, value: &str, out: &mut String) {
        match self {
            Self::Value => out.push_str(value),
            Self::Conditional(_, fallback) if value.is_empty() => {
                out.push_str(fallback.as_deref().unwrap_or(""));
            }
            Self::Conditional(yes, _) => out.push_str(yes.as_deref().unwrap_or(value)),
            Self::Case(Case::Upper) => out.push_str(&value.to_uppercase()),
            Self::Case(Case::Lower) => out.push_str(&value.to_lowercase()),
            Self::Case(Case::Capital) => capitalize(value, out),
            Self::Case(case @ (Case::Camel | Case::Pascal)) => {
                let words = value
                    .split(|ch: char| !ch.is_alphabetic() && !ch.is_ascii_digit())
                    .filter(|word| !word.is_empty());
                let mut words = words.peekable();
                if words.peek().is_none() {
                    out.push_str(value);
                }
                for (i, word) in words.enumerate() {
                    if i == 0 && matches!(case, Case::Camel) {
                        let mut chars = word.chars();
                        out.extend(chars.next().into_iter().flat_map(char::to_lowercase));
                        out.push_str(chars.as_str());
                    } else {
                        capitalize(word, out);
                    }
                }
            }
        }
    }
}

fn capitalize(text: &str, out: &mut String) {
    let mut chars = text.chars();
    out.extend(chars.next().into_iter().flat_map(char::to_uppercase));
    out.push_str(chars.as_str());
}

fn take(rest: &mut &str) -> Option<char> {
    let ch = rest.chars().next()?;
    *rest = &rest[ch.len_utf8()..];
    Some(ch)
}

fn until(rest: &mut &str, end: char) -> Option<String> {
    let mut text = String::new();
    while !rest.starts_with(end) {
        let ch = take(rest)?;
        if ch == '}' {
            return None;
        }
        if ch == '\\' && rest.starts_with([end, '\\', '$', '/', '}']) {
            text.push(take(rest)?);
        } else {
            text.push(ch);
        }
    }
    Some(text)
}

#[cfg(test)]
#[test]
fn apply_bounded_caps_global_expansion_and_handles_zero_len_matches() {
    let t = Transform::new("a", "xxxxxxxxxxxxxxxxxxxx", "g").unwrap();
    let out = t.apply_bounded(&"a".repeat(200), 64);
    assert_eq!(out.len(), 64);
    let zero = Transform::new("", "y", "g").unwrap();
    let out = zero.apply_bounded("abc", 5);
    assert!(out.len() <= 5);
}
