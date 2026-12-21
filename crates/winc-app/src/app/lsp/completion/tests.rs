use super::*;

#[test]
fn parameters_stay_by_the_name_and_types_go_to_the_right() {
    let cases = [
        // (labelDetails.detail, description, 名称旁, 靠右)
        (" any", None, "", "any"),
        ("(ctx Context) error", None, "(ctx Context)", "error"),
        ("() (int, error)", None, "()", "(int, error)"),
        ("[T any](x T) T", None, "[T any](x T)", "T"),
        (
            "<F: Fn() -> u8>(f: F): u8",
            None,
            "<F: Fn() -> u8>(f: F)",
            "u8",
        ),
        ("[]func() error", None, "", "[]func() error"),
        (
            "(alias Map) (use a::B)",
            None,
            " (alias Map) (use a::B)",
            "",
        ),
        (" = 5", Some("u8"), " = 5", "u8"),
        (" *Logger", Some("go.uber.org/zap"), "", "go.uber.org/zap"),
    ];
    for (sent, description, left, right) in cases {
        let details = CompletionLabelDetails {
            detail: Some(sent.into()),
            description: description.map(Into::into),
        };
        let shown = row_texts(Some(&details), None);
        assert_eq!((&*shown.0, &*shown.1), (left, right), "{sent:?}");
    }
}

/// 指令候选的属性值占位符只在标记语言中去掉，光标落在引号中。
#[test]
fn an_attribute_placeholder_is_dropped_only_in_markup() {
    let insert = |file| without_placeholder("v-if=\"$1\"".into(), winc_syntax::detect(file));
    assert_eq!(insert("a.vue"), ("v-if=\"\"".into(), 6));
    assert_eq!(insert("a.sh"), ("v-if=\"$1\"".into(), 9));
}

#[test]
fn map_through_keeps_moves_or_drops_ranges_around_later_edits() {
    let before = Rope::from_str("use a;\nfn mainland() {}\n");
    let now = Rope::from_str("use a;\nfn mainland(é) {}\n");
    // 插入的「é」占 2 个字节、1 个字符。
    let edit = ByteEdit {
        old: 19..19,
        new: 19..21,
    };
    let edits = [edit];
    assert_eq!(map_through(&before, &now, &edits, 0..0), Some(0..0));
    assert_eq!(map_through(&before, &now, &edits, 20..22), Some(21..23));
    assert_eq!(map_through(&before, &now, &edits, 18..20), None);
    assert_eq!(map_through(&before, &before, &[], 3..5), Some(3..5));
    assert_eq!(map_through(&before, &before, &[], 3..99), None);
}

/// 范围夹在先后两次修改之间时保留：逐次换算，只与某一次修改相交时才放弃。
#[test]
fn map_through_keeps_ranges_between_two_later_edits() {
    let before = Rope::from_str("use a;\nfn main() {}\n");
    // 先在开头插入「x」，再在 `{` 之后插入「y」（位置相对于第一次修改之后的文本）。
    let now = Rope::from_str("xuse a;\nfn main() {y}\n");
    let edits = [
        ByteEdit {
            old: 0..0,
            new: 0..1,
        },
        ByteEdit {
            old: 19..19,
            new: 19..20,
        },
    ];
    assert_eq!(map_through(&before, &now, &edits, 6..7), Some(7..8));
    assert_eq!(map_through(&before, &now, &edits, 0..1), Some(1..2));
    assert_eq!(map_through(&before, &now, &edits, 17..19), None);
}

#[test]
fn fuzzy_completion_matches_abbreviations_and_ranks_quality() {
    let score = |q: &str, raw: &str| fuzzy_score(q, &raw.to_lowercase(), raw);
    assert!(score("httr", "HttpRequest").is_some());
    assert!(score("camel", "camelCaseName").is_some());
    assert!(score("xyz", "HttpRequest").is_none());

    // 前缀匹配高于中间子串匹配，词边界（驼峰/下划线）匹配高于零散匹配。
    assert!(score("req", "request").unwrap() > score("req", "HttpRequest").unwrap());
    assert!(score("hr", "HttpRequest").unwrap() > score("hr", "anchor").unwrap());
    assert!(score("fb", "foo_bar").unwrap() > score("fb", "fxxbxx").unwrap());
}
