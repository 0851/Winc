//! 按分隔符分列的表格（CSV、TSV）的着色：每一列一种颜色，循环使用 [`COLUMN_KINDS`]，分隔符
//! 颜色较淡（[`TokenKind::Separator`]）。
//!
//! 按原文排布时由 [`column_tokens`] 生成词法单元；按列对齐时由应用层逐字符着色，使用同样的类别。

use winc_core::text::Fields;

use crate::{Token, TokenKind};

/// 各列依次使用的着色类别，超过 6 列时从头循环。
pub const COLUMN_KINDS: [TokenKind; 6] = [
    TokenKind::Text,
    TokenKind::Keyword,
    TokenKind::String,
    TokenKind::Function,
    TokenKind::Number,
    TokenKind::Builtin,
];

/// 为以 `separator` 分列的一行 `chars` 着色，结果写入 `tokens`（先清空）。
///
/// 第 `i` 列（从 0 起）按 `COLUMN_KINDS[i % 6]` 着色，分隔符按 [`TokenKind::Separator`] 着色。
/// 分列规则和 `open`（这一行开头所在的引号内字段）见 [`Fields`]，与按列对齐相同。
pub fn column_tokens(
    chars: &[char],
    separator: char,
    open: Option<usize>,
    tokens: &mut Vec<Token>,
) {
    tokens.clear();
    let (mut at, mut start) = (Fields::new(open), 0);
    let push = |tokens: &mut Vec<Token>, start: usize, end: usize, kind: TokenKind| {
        if end > start {
            tokens.push(Token { start, end, kind });
        }
    };
    for (i, &c) in chars.iter().enumerate() {
        let field = at.field;
        if at.separates(c, separator) {
            push(tokens, start, i, COLUMN_KINDS[field % COLUMN_KINDS.len()]);
            push(tokens, i, i + 1, TokenKind::Separator);
            start = i + 1;
        }
    }
    push(
        tokens,
        start,
        chars.len(),
        COLUMN_KINDS[at.field % COLUMN_KINDS.len()],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 把行首不在引号内的一行按 `separator` 分列，返回各段文本及其类别。
    fn kinds(line: &str, separator: char) -> Vec<(String, TokenKind)> {
        kinds_from(line, separator, None)
    }

    /// 同 [`kinds`]，`open` 是行首所在的引号内字段。
    fn kinds_from(line: &str, separator: char, open: Option<usize>) -> Vec<(String, TokenKind)> {
        let chars: Vec<char> = line.chars().collect();
        let mut tokens = Vec::new();
        column_tokens(&chars, separator, open, &mut tokens);
        tokens
            .into_iter()
            .map(|token| {
                (
                    chars[token.start..token.end].iter().collect::<String>(),
                    token.kind,
                )
            })
            .collect()
    }

    /// 生成 `(文本, 类别)` 的期望值，简写。
    fn want(text: &str, kind: TokenKind) -> (String, TokenKind) {
        (text.to_owned(), kind)
    }

    #[test]
    fn fields_cycle_through_the_column_kinds() {
        assert_eq!(
            kinds("a,b,c,d,e,f,g", ','),
            [
                want("a", TokenKind::Text),
                want(",", TokenKind::Separator),
                want("b", TokenKind::Keyword),
                want(",", TokenKind::Separator),
                want("c", TokenKind::String),
                want(",", TokenKind::Separator),
                want("d", TokenKind::Function),
                want(",", TokenKind::Separator),
                want("e", TokenKind::Number),
                want(",", TokenKind::Separator),
                want("f", TokenKind::Builtin),
                want(",", TokenKind::Separator),
                want("g", TokenKind::Text),
            ]
        );
    }

    #[test]
    fn quoted_separators_stay_inside_the_field() {
        assert_eq!(
            kinds("\"a, b\",c", ','),
            [
                want("\"a, b\"", TokenKind::Text),
                want(",", TokenKind::Separator),
                want("c", TokenKind::Keyword),
            ]
        );
        // 未闭合的引号让这一行余下的文字都属于该字段。
        assert_eq!(kinds("\"a,b", ','), [want("\"a,b", TokenKind::Text)]);
        // 下一行从该字段接着分列，引号闭合之前的分隔符仍不分列。
        assert_eq!(
            kinds_from("c,d\",e", ',', Some(1)),
            [
                want("c,d\"", TokenKind::Keyword),
                want(",", TokenKind::Separator),
                want("e", TokenKind::String),
            ]
        );
    }

    #[test]
    fn empty_fields_and_trailing_separators_emit_no_empty_tokens() {
        assert!(kinds("", ',').is_empty());
        assert_eq!(kinds(",", ','), [want(",", TokenKind::Separator)]);
        assert_eq!(
            kinds("a,,b", ','),
            [
                want("a", TokenKind::Text),
                want(",", TokenKind::Separator),
                want(",", TokenKind::Separator),
                want("b", TokenKind::String),
            ]
        );
        assert_eq!(
            kinds("a;b", ';'),
            [
                want("a", TokenKind::Text),
                want(";", TokenKind::Separator),
                want("b", TokenKind::Keyword),
            ]
        );
    }

    #[test]
    fn doubled_quotes_and_mid_field_quotes_toggle_quoted_state() {
        assert_eq!(
            kinds("\"a\"\"b,c\",d", ','),
            [
                want("\"a\"\"b,c\"", TokenKind::Text),
                want(",", TokenKind::Separator),
                want("d", TokenKind::Keyword),
            ]
        );
        // 字段中间的引号也会开启引号状态，直到行尾都没有再出现引号时不分列。
        assert_eq!(kinds("a\"b,c", ','), [want("a\"b,c", TokenKind::Text)]);
    }

    #[test]
    fn unicode_fields_keep_char_ranges() {
        assert_eq!(
            kinds("中文,🙂a,第三", ','),
            [
                want("中文", TokenKind::Text),
                want(",", TokenKind::Separator),
                want("🙂a", TokenKind::Keyword),
                want(",", TokenKind::Separator),
                want("第三", TokenKind::String),
            ]
        );
        let chars: Vec<char> = "中文,🙂a".chars().collect();
        let mut tokens = Vec::new();
        column_tokens(&chars, ',', None, &mut tokens);
        assert_eq!(
            tokens,
            [
                Token {
                    start: 0,
                    end: 2,
                    kind: TokenKind::Text,
                },
                Token {
                    start: 2,
                    end: 3,
                    kind: TokenKind::Separator,
                },
                Token {
                    start: 3,
                    end: 5,
                    kind: TokenKind::Keyword,
                },
            ]
        );
    }

    #[test]
    fn tokens_are_cleared_before_the_line_is_scanned() {
        let chars: Vec<char> = "a,b".chars().collect();
        let mut tokens = vec![Token {
            start: 0,
            end: 1,
            kind: TokenKind::Comment,
        }];
        column_tokens(&chars, ',', None, &mut tokens);
        assert_eq!(
            tokens,
            [
                Token {
                    start: 0,
                    end: 1,
                    kind: TokenKind::Text,
                },
                Token {
                    start: 1,
                    end: 2,
                    kind: TokenKind::Separator,
                },
                Token {
                    start: 2,
                    end: 3,
                    kind: TokenKind::Keyword,
                },
            ]
        );
    }
}
