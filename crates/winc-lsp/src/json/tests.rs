//! JSON 编解码测试，覆盖转义、数组遍历和格式校验。

use super::*;

/// 验证普通字符串借用原文，带转义的 Unicode 字符串可往返编解码。
#[test]
fn borrowed_strings_and_escaped_unicode_round_trip() {
    assert!(matches!(
        Value::parse(r#""汉字🙂""#).unwrap().string(),
        Some(Cow::Borrowed("汉字🙂"))
    ));
    let value = Value::parse(r#""\ud83d\ude42\u4e2d\"\\\/\b\f\n\r\t\u0000""#).unwrap();
    let expected = "🙂中\"\\/\u{8}\u{c}\n\r\t\0";
    assert_eq!(value.string().as_deref(), Some(expected));
    let mut output = String::new();
    string(&mut output, expected);
    assert_eq!(
        Value::parse(&output).unwrap().string().as_deref(),
        Some(expected)
    );
}

/// 验证未配对的 UTF-16 代理项解码为替代字符，其后的转义仍按原样解码。
#[test]
fn lone_surrogate_escapes_decode_as_replacement_characters() {
    for (input, expected) in [
        (r#""\uD83D""#, "\u{fffd}"),
        (r#""a\uD83Db""#, "a\u{fffd}b"),
        (r#""\uD83D\u0041""#, "\u{fffd}A"),
        (r#""\uD83D\uD83D\uDE42""#, "\u{fffd}🙂"),
        (r#""\uDE42\uD83D""#, "\u{fffd}\u{fffd}"),
        (r#""\uD83D\n""#, "\u{fffd}\n"),
    ] {
        let value = Value::parse(input).unwrap_or_else(|| panic!("{input:?}"));
        assert_eq!(value.string().as_deref(), Some(expected), "{input:?}");
    }
}

/// 验证非法数值、字符串和容器被拒绝，嵌套过深时停止解析。
#[test]
fn rejects_invalid_json_and_excessive_nesting() {
    for input in [
        "",
        "  ",
        "01",
        "-.7",
        "1.",
        "1e+",
        "[1,]",
        "[1 2]",
        "[1,",
        "[1}",
        "{\"a\":1,}",
        "{1:2}",
        "{\"a\" 1}",
        "{\"a\":}",
        "{\"a\":1 \"b\":2}",
        "{\"a\":1]",
        "{\"a\"",
        "tru",
        "fals",
        "nul",
        "\"unterminated",
        r#""\x""#,
        r#""\u12""#,
        r#""abc\"#,
        r#""\uD83D\uZZZZ""#,
        r#""\🙂""#,
        "\"\n\"",
        "true false",
        "\u{c}1",
    ] {
        assert!(Value::parse(input).is_none(), "{input:?}");
    }
    assert!(Value::parse_fields("{", |_, _| {}).is_none());
    let deep = format!("{}0{}", "[".repeat(129), "]".repeat(129));
    assert!(Value::parse(&deep).is_none());
    let allowed = format!("{}0{}", "[".repeat(127), "]".repeat(127));
    assert!(Value::parse(&allowed).is_some());
    let too_deep = format!("{}0{}", "[".repeat(128), "]".repeat(128));
    assert!(Value::parse(&too_deep).is_none());
}

/// 验证未信任的原文片段被读取时，缺少引号、分隔符或值不会 panic。
#[test]
fn malformed_raw_values_report_missing_parts() {
    assert_eq!(Value("plain").string(), None);
    assert_eq!(Value("\"unterminated").string(), None);
    assert_eq!(Value(r#""\x""#).string(), None);
    assert!(Value("{1:2}").field("a").is_none());
    assert!(Value("{\"a\" 1}").field("a").is_none());
    assert!(Value("{\"a\":}").field("a").is_none());
    assert!(Value("{\"a\":1 \"b\":2}").field("b").is_none());

    let mut empty = Value("[]").array().unwrap();
    assert!(empty.next().is_none());
    let mut broken = Value("[1 2]").array().unwrap();
    assert!(broken.next().is_some());
    assert!(broken.next().is_none());

    let mut empty = Value("{}").object().unwrap();
    assert!(empty.next().is_none());
    for raw in ["{\"a\" 1}", "{\"a\":}"] {
        let mut fields = Value(raw).object().unwrap();
        assert!(fields.next().is_none(), "{raw}");
    }
    let mut broken = Value("{\"a\":1 \"b\":2}").object().unwrap();
    assert!(broken.next().is_some());
    assert!(broken.next().is_none());
    assert!(!Value("false").is_true());
}

/// 验证按名称取字段、数组遍历、对象遍历和数值解析。
#[test]
fn fields_arrays_objects_and_numbers_can_be_read() {
    let value =
        Value::parse(r#"{"a": 1, "b": {"c": [true, null, "x"]}, "d": -2.5, "e": 1e3}"#).unwrap();
    assert_eq!(value.field("a").unwrap().number::<i64>(), Some(1));
    assert_eq!(value.field("d").unwrap().number::<f64>(), Some(-2.5));
    assert_eq!(value.field("e").unwrap().number::<f64>(), Some(1000.0));
    assert!(value.field("e").unwrap().number::<u8>().is_none());
    assert!(value.field("missing").is_none());
    assert!(value.field("a").unwrap().field("a").is_none());

    let nested = value.field("b").unwrap();
    let items: Vec<_> = nested.field("c").unwrap().array().unwrap().collect();
    assert_eq!(items.len(), 3);
    assert!(items[0].is_true());
    assert!(items[1].is_null());
    assert!(!items[0].is_null());
    assert_eq!(items[2].string().as_deref(), Some("x"));
    assert_eq!(items[2].text().as_deref(), Some("x"));
    assert!(Value::parse("{}").unwrap().array().is_none());
}

/// 验证对象按出现顺序交出字段名和字段值，非对象返回 `None`。
#[test]
fn object_iteration_yields_keys_and_values_in_order() {
    let value = Value::parse(r#"{"x": "1", "y": [2,3]}"#).unwrap();
    let pairs: Vec<_> = value
        .object()
        .unwrap()
        .map(|(key, value)| {
            (
                key.string().map(|s| s.into_owned()),
                value.array().map(|items| items.count()),
            )
        })
        .collect();
    assert_eq!(
        pairs,
        [
            (Some("x".to_owned()), None),
            (Some("y".to_owned()), Some(2)),
        ]
    );
    assert!(Value::parse("[]").unwrap().object().is_none());
}

/// 验证 `parse_fields` 按顺序交出顶层对象的字段，并拒绝正文后的多余内容。
#[test]
fn parse_fields_reports_top_level_members_in_order() {
    let input = " \n{\"id\":1,\"method\":\"initialize\",\"params\":{\"capabilities\":{}}} \t";
    let mut names = Vec::new();
    let mut method = None;
    let value = Value::parse_fields(input, |key, value| {
        let name = key.string().map(|s| s.into_owned()).unwrap_or_default();
        if name == "method" {
            method = value.string().map(|s| s.into_owned());
        }
        names.push(name);
    })
    .unwrap();
    assert_eq!(names, ["id", "method", "params"]);
    assert_eq!(method.as_deref(), Some("initialize"));
    assert_eq!(value.field("id").unwrap().number::<i64>(), Some(1));
    assert!(Value::parse_fields("{} {}", |_, _| {}).is_none());
}
