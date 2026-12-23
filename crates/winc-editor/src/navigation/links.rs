//! 文本中的链接：找出一行中某一列所在的网址、Markdown 链接或维基链接。

use std::ops::Range;

/// 链接指向哪里。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// 网址，或 Markdown 链接括号中的地址（网址、相对路径、`#标题`）。
    Address(String),
    /// 维基链接 `[[名字]]` 中的名字，可以带 `#标题`，不含 `|` 之后的显示文字。
    Wiki(String),
}

/// 一行中的一处链接。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    /// 链接在这一行中的范围（字符，从 0 起）。
    pub cols: Range<usize>,
    /// 链接指向哪里。
    pub target: Target,
}

/// 返回 `line` 中第 `col` 列（字符，从 0 起）所在的链接。
///
/// 各种文件中都识别 `http://`、`https://` 开头的网址；`markdown` 为真时还识别
/// `[文字](地址)` 和 `[[名字]]`，范围是整个写法。
pub fn link_at(line: &str, col: usize, markdown: bool) -> Option<Link> {
    let chars: Vec<char> = line.chars().collect();
    if col >= chars.len() {
        return None;
    }
    let found = (markdown.then(|| wiki_at(&chars, col)).flatten())
        .or_else(|| markdown.then(|| inline_at(&chars, col)).flatten())
        .or_else(|| url_at(&chars, col));
    found.filter(|link| match &link.target {
        Target::Address(address) | Target::Wiki(address) => !address.is_empty(),
    })
}

/// 返回 `line` 中包住第 `col` 列的引号内容；范围不含引号。
///
/// 取左侧最近的 `"`、`'` 或反引号，以及右侧与之相同的一个。内容是否为路径由调用方判断。
pub fn quoted_at(line: &str, col: usize) -> Option<Link> {
    let chars: Vec<char> = line.chars().collect();
    let open = (chars.get(..col)?.iter()).rposition(|c| matches!(c, '"' | '\'' | '`'))?;
    let close = find(&chars, col, &[chars[open]])?;
    let inner: String = chars[open + 1..close].iter().collect();
    (!inner.is_empty()).then(|| Link {
        cols: open + 1..close,
        target: Target::Address(inner),
    })
}

/// 返回 `line` 中第 `col` 列处的非引号模块/头文件引用（如 `#include <...>`、Rust `use`/`mod`、
/// Python `from ... import`/`import ...`、Java/Kotlin `import ...`、PHP `use ...`、Shell `source ...`）。
///
/// 仅在明确的导入/包含语句位置触发，不干扰普通代码里的成员访问（`service.method()` 仍交给转到定义）。
pub fn reference_at(line: &str, col: usize, language_id: &str) -> Option<Link> {
    let chars: Vec<char> = line.chars().collect();
    if col >= chars.len() {
        return None;
    }
    if let Some(link) = angle_include_at(&chars, col) {
        return Some(link);
    }
    match language_id {
        "rust" => rust_reference_at(&chars, col),
        "python" => python_reference_at(&chars, col),
        "java" | "kotlin" | "scala" => jvm_import_at(&chars, col),
        "php" => php_use_at(&chars, col),
        "shell" | "bash" | "zsh" | "fish" => shell_source_at(&chars, col),
        _ => None,
    }
}

/// 返回 `#include <path>` 或 `#import <path>` 中尖括号里的路径。
fn angle_include_at(chars: &[char], col: usize) -> Option<Link> {
    let trimmed = skip_ws(chars, 0);
    if chars.get(trimmed) != Some(&'#') {
        return None;
    }
    let dir_start = skip_ws(chars, trimmed + 1);
    let dir_end = take_while(chars, dir_start, |c| c.is_ascii_alphabetic());
    let directive: String = chars[dir_start..dir_end].iter().collect();
    if !matches!(directive.as_str(), "include" | "include_next" | "import") {
        return None;
    }
    let open = skip_ws(chars, dir_end);
    if chars.get(open) != Some(&'<') {
        return None;
    }
    let close = find(chars, open + 1, &['>'])?;
    if !(open + 1..close).contains(&col) {
        return None;
    }
    let inner: String = chars[open + 1..close].iter().collect();
    let trimmed_inner = inner.trim();
    (!trimmed_inner.is_empty()).then(|| Link {
        cols: open + 1..close,
        target: Target::Address(trimmed_inner.to_owned()),
    })
}

/// 返回 Rust 中 `use crate::a::b;`、`use super::a::{x, y};` 或 `mod helper;` 处的模块引用。
fn rust_reference_at(chars: &[char], col: usize) -> Option<Link> {
    let mut i = skip_ws(chars, 0);
    // 跳过可选的 `pub` / `pub(...)`。
    if starts_with_word(chars, i, "pub") {
        i = skip_ws(chars, i + 3);
        if chars.get(i) == Some(&'(') {
            i = find(chars, i + 1, &[')'])? + 1;
            i = skip_ws(chars, i);
        }
    }
    if starts_with_word(chars, i, "mod") {
        let name_start = skip_ws(chars, i + 3);
        let name_end = take_while(chars, name_start, is_ident_char);
        if (name_start..name_end).contains(&col) {
            let name: String = chars[name_start..name_end].iter().collect();
            return Some(Link {
                cols: name_start..name_end,
                target: Target::Address(format!("mod::{name}")),
            });
        }
        return None;
    }
    if !starts_with_word(chars, i, "use") {
        return None;
    }
    let path_start = skip_ws(chars, i + 3);
    let path_end = take_while(chars, path_start, |c| is_ident_char(c) || c == ':');
    let prefix: String = chars[path_start..path_end].iter().collect();
    let clean_prefix = prefix.trim_end_matches(':');
    if clean_prefix.is_empty() {
        return None;
    }
    if (path_start..path_end).contains(&col) {
        let end = path_start + clean_prefix.chars().count();
        if (path_start..end).contains(&col) {
            return Some(Link {
                cols: path_start..end,
                target: Target::Address(clean_prefix.to_owned()),
            });
        }
    }
    // `use crate::foo::{bar, baz as q};` 中点击花括号里的模块名 `bar`。
    if chars.get(path_end) == Some(&'{')
        && let Some(close) = find(chars, path_end + 1, &['}'])
        && (path_end + 1..close).contains(&col)
        && is_ident_char(chars[col])
    {
        let mut s = col;
        while s > path_end + 1 && is_ident_char(chars[s - 1]) {
            s -= 1;
        }
        let mut e = col + 1;
        while e < close && is_ident_char(chars[e]) {
            e += 1;
        }
        let item: String = chars[s..e].iter().collect();
        if item != "self" && item != "as" {
            return Some(Link {
                cols: s..e,
                target: Target::Address(format!("{clean_prefix}::{item}")),
            });
        }
    }
    None
}

/// 返回 Python 中 `from .pkg.sub import x` 或 `import pkg.sub` 处的模块引用。
fn python_reference_at(chars: &[char], col: usize) -> Option<Link> {
    let i = skip_ws(chars, 0);
    if starts_with_word(chars, i, "from") {
        let mod_start = skip_ws(chars, i + 4);
        let mod_end = take_while(chars, mod_start, |c| is_ident_char(c) || c == '.');
        if (mod_start..mod_end).contains(&col) {
            let spec: String = chars[mod_start..mod_end].iter().collect();
            return (!spec.is_empty()).then_some(Link {
                cols: mod_start..mod_end,
                target: Target::Address(spec),
            });
        }
        return None;
    }
    if starts_with_word(chars, i, "import") {
        let mod_start = skip_ws(chars, i + 6);
        let mod_end = take_while(chars, mod_start, |c| is_ident_char(c) || c == '.');
        if (mod_start..mod_end).contains(&col) {
            let spec: String = chars[mod_start..mod_end].iter().collect();
            return (!spec.is_empty()).then_some(Link {
                cols: mod_start..mod_end,
                target: Target::Address(spec),
            });
        }
    }
    None
}

/// 返回 Java/Kotlin/Scala 中 `import [static] com.example.Foo;` 的引用。
fn jvm_import_at(chars: &[char], col: usize) -> Option<Link> {
    let i = skip_ws(chars, 0);
    if !starts_with_word(chars, i, "import") {
        return None;
    }
    let mut start = skip_ws(chars, i + 6);
    if starts_with_word(chars, start, "static") {
        start = skip_ws(chars, start + 6);
    }
    let end = take_while(chars, start, |c| is_ident_char(c) || c == '.');
    if (start..end).contains(&col) {
        let spec: String = chars[start..end].iter().collect();
        let trimmed = spec.trim_end_matches('.');
        if !trimmed.is_empty() {
            return Some(Link {
                cols: start..start + trimmed.chars().count(),
                target: Target::Address(trimmed.to_owned()),
            });
        }
    }
    None
}

/// 返回 PHP 中 `use App\Service\Auth;` 的引用。
fn php_use_at(chars: &[char], col: usize) -> Option<Link> {
    let i = skip_ws(chars, 0);
    if !starts_with_word(chars, i, "use") {
        return None;
    }
    let mut start = skip_ws(chars, i + 3);
    for kw in ["function", "const"] {
        if starts_with_word(chars, start, kw) {
            start = skip_ws(chars, start + kw.len());
            break;
        }
    }
    let end = take_while(chars, start, |c| is_ident_char(c) || c == '\\');
    if (start..end).contains(&col) {
        let spec: String = chars[start..end].iter().collect();
        let trimmed = spec.trim_matches('\\');
        if !trimmed.is_empty() {
            return Some(Link {
                cols: start..end,
                target: Target::Address(trimmed.to_owned()),
            });
        }
    }
    None
}

/// 返回 Shell 中 `source ./env.sh` 或 `. ./env.sh` 的非引号路径引用。
fn shell_source_at(chars: &[char], col: usize) -> Option<Link> {
    let i = skip_ws(chars, 0);
    let after = if starts_with_word(chars, i, "source") {
        skip_ws(chars, i + 6)
    } else if chars.get(i) == Some(&'.') && chars.get(i + 1).is_some_and(|c| c.is_whitespace()) {
        skip_ws(chars, i + 1)
    } else {
        return None;
    };
    if matches!(chars.get(after), Some('"' | '\'' | '`') | None) {
        return None;
    }
    let end = take_while(chars, after, |c| !c.is_whitespace() && !";&|".contains(c));
    if (after..end).contains(&col) {
        let path: String = chars[after..end].iter().collect();
        return (!path.is_empty()).then_some(Link {
            cols: after..end,
            target: Target::Address(path),
        });
    }
    None
}

fn skip_ws(chars: &[char], mut i: usize) -> usize {
    while chars.get(i).is_some_and(|c| c.is_whitespace()) {
        i += 1;
    }
    i
}

fn take_while(chars: &[char], mut i: usize, pred: impl Fn(char) -> bool) -> usize {
    while chars.get(i).is_some_and(|&c| pred(c)) {
        i += 1;
    }
    i
}

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn starts_with_word(chars: &[char], at: usize, word: &str) -> bool {
    let len = word.chars().count();
    let Some(slice) = chars.get(at..at + len) else {
        return false;
    };
    slice.iter().copied().eq(word.chars())
        && !chars.get(at + len).is_some_and(|&c| is_ident_char(c))
}

/// 返回 `chars` 中从 `from` 起第一处 `pattern` 的位置。
fn find(chars: &[char], from: usize, pattern: &[char]) -> Option<usize> {
    let tail = chars.get(from..)?;
    let at = tail.windows(pattern.len()).position(|w| w == pattern)?;
    Some(from + at)
}

/// 返回包住第 `col` 列的 `[[名字]]`。
fn wiki_at(chars: &[char], col: usize) -> Option<Link> {
    let mut from = 0;
    while let Some(open) = find(chars, from, &['[', '[']) {
        let close = find(chars, open + 2, &[']', ']'])?;
        if (open..close + 2).contains(&col) {
            let inner: String = chars[open + 2..close].iter().collect();
            let name = inner.split('|').next().unwrap_or_default().trim();
            return Some(Link {
                cols: open..close + 2,
                target: Target::Wiki(name.to_owned()),
            });
        }
        from = close + 2;
    }
    None
}

/// 返回包住第 `col` 列的 `[文字](地址)`；图片 `![说明](地址)` 的范围不含开头的 `!`。
fn inline_at(chars: &[char], col: usize) -> Option<Link> {
    let mut from = 0;
    while let Some(middle) = find(chars, from, &[']', '(']) {
        from = middle + 2;
        // 向前找与 `]` 配对的 `[`，向后找与 `(` 配对的 `)`。
        let mut depth = 0;
        let open = (0..middle).rev().find(|&i| match chars[i] {
            ']' => {
                depth += 1;
                false
            }
            '[' if depth > 0 => {
                depth -= 1;
                false
            }
            '[' => true,
            _ => false,
        });
        let mut depth = 0;
        let close = (middle + 2..chars.len()).find(|&i| match chars[i] {
            '(' => {
                depth += 1;
                false
            }
            ')' if depth > 0 => {
                depth -= 1;
                false
            }
            ')' => true,
            _ => false,
        });
        let (Some(open), Some(close)) = (open, close) else {
            continue;
        };
        if !(open..=close).contains(&col) {
            continue;
        }
        // 地址之后可以有空白和标题；尖括号中的地址可以含空格。
        let inner: String = chars[middle + 2..close].iter().collect();
        let inner = inner.trim();
        let address = match inner.strip_prefix('<') {
            Some(rest) => rest.split('>').next().unwrap_or_default(),
            None => inner.split_whitespace().next().unwrap_or_default(),
        };
        return Some(Link {
            cols: open..close + 1,
            target: Target::Address(address.to_owned()),
        });
    }
    None
}

/// 返回包住第 `col` 列的 `http://` 或 `https://` 网址。
///
/// 网址到空白、引号、尖括号、反引号或非 ASCII 字符为止；末尾的标点和没有配对的右括号不计入。
fn url_at(chars: &[char], col: usize) -> Option<Link> {
    let ends = |c: char| c.is_whitespace() || !c.is_ascii() || "\"'<>`".contains(c);
    let mut from = 0;
    while let Some(scheme) = find(chars, from, &[':', '/', '/']) {
        from = scheme + 3;
        let start = ["https", "http"].iter().find_map(|name| {
            let start = scheme.checked_sub(name.len())?;
            let word: String = chars[start..scheme].iter().collect();
            let boundary = start == 0 || !chars[start - 1].is_ascii_alphanumeric();
            (word.eq_ignore_ascii_case(name) && boundary).then_some(start)
        });
        let Some(start) = start else {
            continue;
        };
        let mut end = (scheme + 3..chars.len())
            .find(|&i| ends(chars[i]))
            .unwrap_or(chars.len());
        while end > scheme + 3 {
            let last = chars[end - 1];
            let count = |c: char| chars[start..end].iter().filter(|&&x| x == c).count();
            let extra = |open: char, close: char| last == close && count(close) > count(open);
            let unpaired = extra('(', ')') || extra('[', ']');
            if ".,;:!?*_~".contains(last) || unpaired {
                end -= 1;
            } else {
                break;
            }
        }
        if (start..end).contains(&col) && end > scheme + 3 {
            return Some(Link {
                cols: start..end,
                target: Target::Address(chars[start..end].iter().collect()),
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_angle_includes_and_language_imports() {
        let link = reference_at("#include <core/net.h>", 14, "cpp").unwrap();
        assert_eq!(link.target, Target::Address("core/net.h".to_owned()));
        assert_eq!(link.cols, 10..20);

        let link = reference_at("pub(crate) mod resolver;", 18, "rust").unwrap();
        assert_eq!(link.target, Target::Address("mod::resolver".to_owned()));
        assert_eq!(link.cols, 15..23);

        let link = reference_at("use crate::navigation::links;", 15, "rust").unwrap();
        assert_eq!(
            link.target,
            Target::Address("crate::navigation::links".to_owned())
        );

        let link = reference_at("use crate::nav::{links, resolve};", 26, "rust").unwrap();
        assert_eq!(
            link.target,
            Target::Address("crate::nav::resolve".to_owned())
        );

        let link = reference_at("from ..utils.fmt import render", 10, "python").unwrap();
        assert_eq!(link.target, Target::Address("..utils.fmt".to_owned()));

        let link = reference_at("import com.example.AuthService;", 12, "java").unwrap();
        assert_eq!(
            link.target,
            Target::Address("com.example.AuthService".to_owned())
        );

        let link = reference_at(r"use App\Service\Auth as AuthSvc;", 12, "php").unwrap();
        assert_eq!(link.target, Target::Address(r"App\Service\Auth".to_owned()));

        let link = reference_at("source ./scripts/env.sh", 10, "shell").unwrap();
        assert_eq!(link.target, Target::Address("./scripts/env.sh".to_owned()));

        // 普通成员调用不应被当作非引号文件引用。
        assert_eq!(
            reference_at("service.loginVerify(token);", 10, "java"),
            None
        );
    }
}
