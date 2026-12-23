//! `winc-emoji` 的测试：emoji 显示分类、序列拼接规则和绘制单位的切分。

use super::*;

/// 把 `units` 的结果记成可比较的字符串，序列和单个字符区分开。
fn split(text: &str) -> Vec<String> {
    units(text)
        .map(|unit| match unit {
            Unit::Char(c) => format!("char:{c}"),
            Unit::Sequence(s) => format!("seq:{s}"),
        })
        .collect()
}

#[test]
fn presentation_matches_the_emoji_presentation_ranges() {
    for c in [
        '⌚',
        '\u{231b}',
        '⏰',
        '\u{1f600}',
        '\u{1f7e0}',
        '\u{1f1e6}',
        '\u{1f9ff}',
        '\u{1fa70}',
        '\u{1faff}',
    ] {
        assert!(presentation(c), "U+{:04X} 应按 emoji 显示", c as u32);
    }
    for c in [
        '\u{2300}',
        '\u{2319}',
        '\u{231c}',
        '\u{2764}',
        '☺',
        '✔',
        '\u{2b1a}',
        '\u{2b4f}',
        '\u{1f321}',
        '\u{1f336}',
        '\u{1fb00}',
        'a',
        '0',
    ] {
        assert!(!presentation(c), "U+{:04X} 不应按 emoji 显示", c as u32);
    }
}

#[test]
fn presentation_table_is_sorted_and_matches_its_boundaries() {
    let mut previous_end: Option<u32> = None;
    for &(start, end) in PRESENTATION {
        assert!(start <= end, "范围起止颠倒：U+{start:04X}..U+{end:04X}");
        if let Some(previous) = previous_end {
            assert!(previous < start, "范围未按码点排序或重叠：U+{start:04X}");
            if previous + 1 < start {
                assert!(
                    !presentation(char::from_u32(start - 1).unwrap()),
                    "空隙末尾 U+{:04X} 不应按 emoji 显示",
                    start - 1
                );
            }
        }
        assert!(
            presentation(char::from_u32(start).unwrap()),
            "范围起点 U+{start:04X}"
        );
        assert!(
            presentation(char::from_u32(end).unwrap()),
            "范围终点 U+{end:04X}"
        );
        assert!(
            !presentation(char::from_u32(end + 1).unwrap()),
            "范围后一位 U+{:04X} 不应按 emoji 显示",
            end + 1
        );
        previous_end = Some(end);
    }
    assert_eq!(PRESENTATION.first(), Some(&(0x231A, 0x231B)));
    assert_eq!(PRESENTATION.last(), Some(&(0x1FA70, 0x1FAFF)));
    assert!(!presentation('\u{2319}'));
    assert!(!presentation('\u{1fb00}'));
}

#[test]
fn modifiers_regionals_and_pictographs_cover_their_ranges() {
    for c in ['\u{1f3fb}', '\u{1f3fd}', '\u{1f3ff}'] {
        assert!(modifier(c));
    }
    for c in ['\u{1f3fa}', '\u{1f400}', 'a'] {
        assert!(!modifier(c));
    }

    for c in ['\u{1f1e6}', '\u{1f1f0}', '\u{1f1ff}'] {
        assert!(regional(c));
    }
    for c in ['\u{1f1e5}', '\u{1f200}', 'a'] {
        assert!(!regional(c));
    }

    for c in [
        '😀',
        '❤',
        '✌',
        '⚕',
        '\u{2190}',
        '\u{2bff}',
        '\u{1f000}',
        '\u{1faff}',
    ] {
        assert!(pictographic(c), "U+{:04X} 应是图形符号", c as u32);
    }
    for c in ['\u{218f}', '\u{2c00}', '\u{1efff}', '\u{1fb00}', 'a', '中'] {
        assert!(!pictographic(c), "U+{:04X} 不应是图形符号", c as u32);
    }
}

#[test]
fn joined_requires_a_previous_character_and_a_joining_code_point() {
    assert!(!joined((None, None), VS16));
    assert!(!joined((None, Some('a')), 'b'));
    assert!(!joined((None, Some('😀')), 'b'));
}

#[test]
fn variation_selectors_follow_any_visible_character() {
    assert!(joined((None, Some('a')), VS15));
    assert!(joined((None, Some('a')), VS16));
    assert!(!joined((None, Some(' ')), VS16));
    assert!(!joined((None, Some('\t')), VS16));
    assert!(!joined((None, Some(ZWJ)), VS16));
}

#[test]
fn zero_width_joiner_follows_only_characters_that_end_an_emoji() {
    assert!(joined((None, Some('😀')), ZWJ));
    assert!(joined((None, Some(VS16)), ZWJ));
    assert!(joined((Some('❤'), Some(VS16)), ZWJ));
    assert!(joined((None, Some('\u{1f3fd}')), ZWJ));
    assert!(joined((None, Some('\u{e007f}')), ZWJ));
    assert!(!joined((None, Some('❤')), ZWJ));
    assert!(!joined((None, Some('a')), ZWJ));
}

#[test]
fn zero_width_joiner_continues_with_a_pictograph_after_an_emoji() {
    assert!(joined((Some('😀'), Some(ZWJ)), '💻'));
    assert!(!joined((Some('a'), Some(ZWJ)), '💻'));
    assert!(!joined((Some(ZWJ), Some(ZWJ)), '💻'));
    assert!(!joined((Some('😀'), Some(ZWJ)), 'a'));
}

#[test]
fn keycap_follows_digits_hash_and_star_also_through_a_variation_selector() {
    for base in ['0', '9', '#', '*'] {
        assert!(joined((None, Some(base)), KEYCAP), "{base}");
    }
    assert!(!joined((None, Some('a')), KEYCAP));
    assert!(joined((Some('1'), Some(VS16)), KEYCAP));
    assert!(!joined((Some('a'), Some(VS16)), KEYCAP));
    assert!(!joined((None, Some(VS16)), KEYCAP));
}

#[test]
fn skin_tone_modifiers_follow_pictographs_or_a_variation_selector() {
    assert!(joined((None, Some('😀')), '\u{1f3fd}'));
    assert!(joined((None, Some('✌')), '\u{1f3fd}'));
    assert!(joined((Some('❤'), Some(VS16)), '\u{1f3fd}'));
    assert!(!joined((None, Some('a')), '\u{1f3fd}'));
}

#[test]
fn tag_characters_chain_after_the_black_flag() {
    assert!(joined((None, Some('\u{1f3f4}')), '\u{e0067}'));
    assert!(joined((None, Some('\u{e0067}')), '\u{e0068}'));
    assert!(!joined((None, Some('a')), '\u{e0067}'));
    assert!(!joined((None, Some('😀')), '\u{e0067}'));
}

#[test]
fn sequence_len_counts_the_characters_of_a_single_emoji_unit() {
    assert_eq!(sequence_len("".chars()), 0);
    assert_eq!(sequence_len("a".chars()), 1);
    assert_eq!(sequence_len("ab".chars()), 1);
    assert_eq!(sequence_len("😀".chars()), 1);
    assert_eq!(sequence_len("❤".chars()), 1);
    assert_eq!(sequence_len("❤️".chars()), 2);
    assert_eq!(sequence_len("❤️a".chars()), 2);
    assert_eq!(sequence_len("👍🏽".chars()), 2);
    assert_eq!(sequence_len("1️⃣".chars()), 3);
    assert_eq!(sequence_len("👨‍👩‍👧‍👦".chars()), 7);
    assert_eq!(sequence_len("❤️‍🔥".chars()), 4);
    assert_eq!(sequence_len("🏴󠁧󠁢󠁥󠁮󠁧󠁿".chars()), 7);
    assert_eq!(sequence_len("a\u{fe0f}".chars()), 2);
}

#[test]
fn regional_indicators_pair_into_one_flag() {
    assert_eq!(sequence_len("🇨".chars()), 1);
    assert_eq!(sequence_len("🇨🇳".chars()), 2);
    assert_eq!(sequence_len("🇨🇳🇺".chars()), 2);
    assert_eq!(sequence_len("🇨🇳🇺🇸".chars()), 2);
    assert_eq!(sequence_len("🇨a".chars()), 1);
}

#[test]
fn may_join_prefilters_the_code_points_that_can_extend_a_sequence() {
    assert!(may_join('a', VS15));
    assert!(may_join('a', VS16));
    assert!(may_join('a', ZWJ));
    assert!(may_join('a', KEYCAP));
    assert!(may_join('a', '\u{1f3fd}'));
    assert!(may_join('a', '\u{e0067}'));
    assert!(may_join('🇨', '🇳'));
    assert!(may_join(ZWJ, '💻'));

    assert!(!may_join('a', 'b'));
    assert!(!may_join('😀', 'a'));
    assert!(!may_join('a', '💻'));
    assert!(!may_join('🇨', 'a'));
    assert!(!may_join('a', '🇳'));
}

#[test]
fn presents_as_emoji_uses_the_widest_rule_for_the_unit() {
    assert!(presents_as_emoji("😀"));
    assert!(presents_as_emoji("❤"));
    assert!(presents_as_emoji("❤️"));
    assert!(presents_as_emoji("🇨🇳"));
    assert!(presents_as_emoji("1️⃣"));
    assert!(presents_as_emoji("#️⃣"));

    assert!(!presents_as_emoji("a"));
    assert!(!presents_as_emoji("1"));
    assert!(!presents_as_emoji(""));
    assert!(!presents_as_emoji("❤︎"));
}

#[test]
fn ignorable_covers_variation_selectors_joiners_and_tags() {
    for c in [VS15, VS16, ZWJ, '\u{e0020}', '\u{e007f}'] {
        assert!(ignorable(c), "U+{:04X}", c as u32);
    }
    for c in ['\u{e001f}', '\u{e0080}', 'a', '😀'] {
        assert!(!ignorable(c), "U+{:04X}", c as u32);
    }
}

#[test]
fn units_keep_plain_characters_apart_and_group_emoji_sequences() {
    assert!(split("").is_empty());
    assert_eq!(split("abc"), ["char:a", "char:b", "char:c"]);
    assert_eq!(
        split("a❤️b👍🏽🇨🇳1️⃣"),
        ["char:a", "seq:❤️", "char:b", "seq:👍🏽", "seq:🇨🇳", "seq:1️⃣",]
    );
    assert_eq!(split("❤️‍🔥"), ["seq:❤️‍🔥"]);
    assert_eq!(split("👨‍👩‍👧‍👦x"), ["seq:👨‍👩‍👧‍👦", "char:x"]);
    assert_eq!(split("🇨🇳🇺🇸"), ["seq:🇨🇳", "seq:🇺🇸"]);
    assert_eq!(split("☺️"), ["seq:☺️"]);
}

#[test]
fn units_emit_a_lone_joiner_as_a_character() {
    assert_eq!(split("a\u{200d}b"), ["char:a", "char:\u{200d}", "char:b"]);
}
