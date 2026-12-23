//! 位置换算测试，覆盖不同编码下的多代码单元字符与行尾位置。

use super::*;

/// 验证两种编码的往返换算、换行符边界和代理对内部的位置校验。
#[test]
fn encodings_round_trip_line_ends_and_unicode() {
    let text = Rope::from_str("中🙂a\r\n🦀b\r末\n");
    let all = [
        PositionEncoding::Utf32,
        PositionEncoding::Utf16,
        PositionEncoding::Utf8,
    ];
    for encoding in all {
        for offset in [0, 1, 2, 3, 5, 6, 7, 8, 9, 10] {
            let pos = encoding.position(&text, offset).unwrap();
            assert_eq!(encoding.offset(&text, pos), Some(offset));
        }
        assert_eq!(encoding.position(&text, 4), None);
        assert_eq!(
            encoding.offset(
                &text,
                Position {
                    line: 0,
                    character: 100
                }
            ),
            Some(3)
        );
        assert_eq!(
            encoding.offset(
                &text,
                Position {
                    line: 5,
                    character: 0
                }
            ),
            Some(10)
        );
    }
    assert_eq!(
        PositionEncoding::Utf16.position(&text, 2),
        Some(Position {
            line: 0,
            character: 3
        })
    );
    assert_eq!(
        PositionEncoding::Utf16.offset(
            &text,
            Position {
                line: 0,
                character: 2
            }
        ),
        None
    );
    assert_eq!(
        PositionEncoding::Utf32.position(&text, 2),
        Some(Position {
            line: 0,
            character: 2
        })
    );
    // 落在字符中间的字节列取该字符。
    let byte = |character| PositionEncoding::Utf8.offset(&text, Position { line: 0, character });
    assert_eq!((byte(2), byte(6), byte(7)), (Some(0), Some(1), Some(2)));
}

/// 生成协议位置。
fn at(line: usize, character: usize) -> Position {
    Position { line, character }
}

/// 验证范围换算检查起止顺序，列超出行尾时裁到行尾，行号超出全文时取全文末尾。
#[test]
fn ranges_require_ordered_ends_and_clamp_past_the_line_end() {
    let text = Rope::from_str("ab\r\ncd\n");
    let encodings = [
        PositionEncoding::Utf32,
        PositionEncoding::Utf16,
        PositionEncoding::Utf8,
    ];
    for encoding in encodings {
        let range = |start, end| Range { start, end };
        assert_eq!(
            encoding.char_range(&text, range(at(0, 0), at(0, 2))),
            Some(0..2)
        );
        assert_eq!(encoding.char_range(&text, range(at(0, 2), at(0, 0))), None);
        assert_eq!(
            encoding.char_range(&text, range(at(0, 1), at(1, 1))),
            Some(1..5)
        );
        // CRLF 不计入列数，列超出行尾时取行尾。
        assert_eq!(
            encoding.char_range(&text, range(at(0, 10), at(1, 10))),
            Some(2..6)
        );
        // 终点行号超出全文时取全文末尾。
        assert_eq!(
            encoding.char_range(&text, range(at(0, 0), at(99, 99))),
            Some(0..7)
        );
        assert_eq!(encoding.offset(&text, at(2, 0)), Some(7));
    }
}

/// 验证不同列编码之间通过字符偏移互相转换，代理对中间的位置不能转换。
#[test]
fn ranges_convert_between_encodings_through_character_offsets() {
    let text = Rope::from_str("a😀中\r\nz");
    let utf16 = PositionEncoding::Utf16;
    let utf8 = PositionEncoding::Utf8;
    let utf32 = PositionEncoding::Utf32;

    let shared = Range {
        start: at(0, 1),
        end: at(0, 3),
    };
    assert_eq!(utf16.char_range(&text, shared), Some(1..2));
    assert_eq!(
        utf16.convert(&text, shared, utf32),
        Some(Range {
            start: at(0, 1),
            end: at(0, 2),
        })
    );
    assert_eq!(
        utf16.convert(&text, shared, utf8),
        Some(Range {
            start: at(0, 1),
            end: at(0, 5),
        })
    );
    assert_eq!(utf16.convert(&text, shared, utf16), Some(shared));

    let bytes = Range {
        start: at(0, 1),
        end: at(0, 5),
    };
    assert_eq!(utf8.convert(&text, bytes, utf16), Some(shared));
    assert_eq!(
        utf32.convert(
            &text,
            Range {
                start: at(0, 1),
                end: at(0, 2),
            },
            utf8,
        ),
        Some(bytes)
    );

    // 落在代理对中间的列无效。
    let inside_surrogate = Range {
        start: at(0, 2),
        end: at(0, 3),
    };
    assert_eq!(utf16.convert(&text, inside_surrogate, utf32), None);
    // 同编码也要校验范围：落在代理对中间或起止顺序颠倒时返回 None。
    assert_eq!(utf16.convert(&text, inside_surrogate, utf16), None);
    let reversed = Range {
        start: at(1, 0),
        end: at(0, 0),
    };
    assert_eq!(utf16.convert(&text, reversed, utf16), None);
}

/// 验证超出全文的字符偏移、无效的 range 终点，以及跨行范围的换算。
#[test]
fn out_of_range_offsets_and_invalid_ranges_are_rejected_or_clamped() {
    let text = Rope::from_str("ab\r\ncd\n");
    for encoding in [
        PositionEncoding::Utf32,
        PositionEncoding::Utf16,
        PositionEncoding::Utf8,
    ] {
        assert_eq!(encoding.position(&text, 8), None);
        // CRLF 中间的偏移不能换算为位置。
        assert_eq!(encoding.position(&text, 3), None);
        assert_eq!(encoding.position(&text, 7), Some(at(2, 0)));
        assert_eq!(encoding.offset(&text, at(99, 99)), Some(text.len_chars()));
    }

    let unicode = Rope::from_str("a😀b\nz");
    let utf8 = PositionEncoding::Utf8;
    let utf16 = PositionEncoding::Utf16;
    let utf32 = PositionEncoding::Utf32;
    // 终点落在 UTF-16 代理对中间时整个范围无效，同编码转换也要拒绝。
    let invalid_end = Range {
        start: at(0, 0),
        end: at(0, 2),
    };
    assert_eq!(utf16.char_range(&unicode, invalid_end), None);
    assert_eq!(utf16.convert(&unicode, invalid_end, utf8), None);
    assert_eq!(utf16.convert(&unicode, invalid_end, utf16), None);

    // 列超出行尾时按行尾换算。
    let clamped = Range {
        start: at(0, 0),
        end: at(0, 99),
    };
    let line_end = Range {
        start: at(0, 0),
        end: at(0, 3),
    };
    for encoding in [utf8, utf16, utf32] {
        let expected = if encoding == utf32 { clamped } else { line_end };
        assert_eq!(encoding.convert(&unicode, clamped, utf32), Some(expected));
        // 同编码且合法的范围原样返回（包括超出行尾的列）。
        assert_eq!(encoding.convert(&unicode, clamped, encoding), Some(clamped));
    }
}
