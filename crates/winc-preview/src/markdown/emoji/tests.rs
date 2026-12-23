//! Markdown 里的 emoji 短码测试：替换成 emoji、保留样式段和原文对照，代码与公式中不替换。

use super::{TABLE, is_name, lookup};
use crate::markdown::{Block, Inline, Markdown, Style, parse};

fn paragraph(doc: &Markdown) -> &Inline {
    match &doc.blocks[0] {
        Block::Paragraph(inline) => inline,
        other => panic!("不是段落：{other:?}"),
    }
}

#[test]
fn shortcodes_are_replaced_with_their_emoji() {
    let doc = parse("Hello :tada: world");
    let inline = paragraph(&doc);
    assert_eq!(inline.text, "Hello 🎉 world");
    // 替换后的 emoji 对应原短码的起点，其后的文字仍对应原文。
    assert_eq!(inline.char_source_of(6), Some(6));
    assert_eq!(
        inline.char_source_of(inline.text.find('w').unwrap()),
        Some("Hello :tada: ".len())
    );
}

#[test]
fn shortcodes_accept_digits_plus_signs_and_underscores() {
    assert_eq!(paragraph(&parse(":+1:")).text, "👍");
    assert_eq!(paragraph(&parse(":100:")).text, "💯");
    assert_eq!(paragraph(&parse(":1st_place_medal:")).text, "🥇");
    assert_eq!(paragraph(&parse(":b:")).text, "🅱️");
}

#[test]
fn shortcode_names_may_contain_hyphens() {
    assert_eq!(paragraph(&parse(":-1:")).text, "👎");
    assert_eq!(paragraph(&parse(":e-mail:")).text, "📧");
}

#[test]
fn unknown_and_unclosed_shortcodes_stay_as_text() {
    for text in [
        ":xyzzy:",
        ":tada",
        "tada:",
        "::",
        ":",
        "：tada：",
        "x:xyzzy:",
    ] {
        assert_eq!(paragraph(&parse(text)).text, text, "{text}");
    }
}

#[test]
fn a_bad_shortcode_does_not_hide_a_later_one() {
    assert_eq!(paragraph(&parse("a:xyzzy:tada:")).text, "a:xyzzy🎉");
    assert_eq!(paragraph(&parse("::tada::")).text, ":🎉:");
    assert_eq!(paragraph(&parse(":tada::tada:")).text, "🎉🎉");
    assert_eq!(paragraph(&parse("x:tada:y")).text, "x🎉y");
}

#[test]
fn shortcodes_inside_code_and_math_are_not_replaced() {
    let doc = parse("`:tada:` 和 $:tada:$ 和 :tada:");
    let inline = paragraph(&doc);
    assert_eq!(inline.text, ":tada: 和 :tada: 和 🎉");
    let spans: Vec<_> = inline
        .runs()
        .map(|(range, style)| (&inline.text[range], style.flags))
        .collect();
    assert!(
        spans
            .iter()
            .any(|(text, flags)| *text == ":tada:" && flags & Style::CODE != 0),
        "{spans:?}"
    );
    assert!(
        spans
            .iter()
            .any(|(text, flags)| *text == ":tada:" && flags & Style::MATH != 0),
        "{spans:?}"
    );
}

#[test]
fn shortcode_replacement_keeps_the_style_runs() {
    let doc = parse("**:tada:** :+1: :100:");
    let inline = paragraph(&doc);
    assert_eq!(inline.text, "🎉 👍 💯");
    let spans: Vec<_> = inline
        .runs()
        .map(|(range, style)| (&inline.text[range], style.flags))
        .collect();
    assert_eq!(spans, [("🎉", Style::STRONG), (" 👍 💯", 0)]);
}

#[test]
fn multiple_replacements_shift_the_source_map_together() {
    let source = "**:tada: :100:** after :+1:";
    let doc = parse(source);
    let inline = paragraph(&doc);
    assert_eq!(inline.text, "🎉 💯 after 👍");
    let spans: Vec<_> = inline
        .runs()
        .map(|(range, style)| (&inline.text[range], style.flags))
        .collect();
    assert_eq!(spans, [("🎉 💯", Style::STRONG), (" after 👍", 0)]);

    for (shown, original) in [
        ("🎉", ":tada:"),
        ("💯", ":100:"),
        ("after", "after"),
        ("👍", ":+1:"),
    ] {
        let at = inline.text.find(shown).unwrap();
        assert_eq!(
            inline.char_source_of(at),
            Some(source.find(original).unwrap()),
            "{shown}"
        );
    }
}

#[test]
fn the_name_table_is_sorted_well_formed_and_searchable() {
    let mut previous: Option<&str> = None;
    let mut count = 0;
    for line in TABLE.lines() {
        let (name, emoji) = line.split_once('\t').expect("每行应为 名字<TAB>emoji");
        assert!(!name.is_empty(), "{line}");
        assert!(name.chars().all(is_name), "{name}");
        assert!(!emoji.is_empty(), "{name}");
        assert!(!emoji.chars().any(char::is_whitespace), "{name}");
        if let Some(previous) = previous {
            assert!(previous < name, "{previous} 应在 {name} 之前");
        }
        previous = Some(name);
        assert_eq!(lookup(name), Some(emoji), "{name}");
        count += 1;
    }
    assert!(count > 1000);
    assert_eq!(lookup("tada"), Some("🎉"));
    assert_eq!(lookup("-1"), Some("👎"));
    assert_eq!(lookup("xyzzy"), None);
    assert_eq!(lookup(""), None);
}
