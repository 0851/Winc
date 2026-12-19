use super::*;

/// 返回 `pattern` 转换成的正则。
fn regex(pattern: &str) -> String {
    translate(pattern, false, false).unwrap().regex
}

#[test]
fn lookarounds_and_match_bounds_use_groups() {
    assert_eq!(regex(r"foo\(bar\)\@="), "foo(?=(bar))");
    assert_eq!(regex(r"\(foo\)\@<!bar"), "(?<!(foo))bar");
    assert_eq!(regex(r"foo\zsbar\zebaz"), "(?<=foo)bar(?=baz)");
}

#[test]
fn decimal_character_escapes_reject_u32_addition_overflow() {
    for pattern in [r"\%d4294967296", r"\%d4294967299", r"[\d4294967296]"] {
        assert!(translate(pattern, false, false).is_err(), "{pattern}");
    }
}
