//! `Brackets` 的测试：跨行配对、嵌套层级、查询接口、忽略字符串与注释，以及增量更新。

use ropey::Rope;

use super::*;
use crate::{Highlighter, detect};

const TAB: usize = 4;

fn parse_context(
    language: &'static Language,
    revision: u64,
    first_changed_line: usize,
) -> ParseContext {
    ParseContext {
        language,
        tab_width: TAB,
        revision,
        first_changed_line,
        reuse: None,
        budget: usize::MAX,
    }
}

fn parse(language: &'static Language, text: &str) -> Brackets {
    let rope = Rope::from_str(text);
    let mut highlighter = Highlighter::new(language);
    let mut brackets = Brackets::new(language, TAB);
    assert!(!brackets.update(&rope, &parse_context(language, 1, 0), &mut highlighter));
    brackets
}

fn rust(text: &str) -> Brackets {
    parse(detect("a.rs"), text)
}

fn pos(line: usize, col: usize) -> BracketPosition {
    BracketPosition { line, col }
}

#[test]
fn pairs_brackets_across_lines_with_levels() {
    let brackets = rust("fn main() {\n    let v = vec![1, 2];\n}\n");
    let summary: Vec<_> = brackets
        .parsed()
        .iter()
        .map(|b| (b.position, b.ch, b.open, b.level, b.pair))
        .collect();
    assert_eq!(
        summary,
        [
            (pos(0, 7), '(', true, 0, Some(pos(0, 8))),
            (pos(0, 8), ')', false, 0, Some(pos(0, 7))),
            (pos(0, 10), '{', true, 0, Some(pos(2, 0))),
            (pos(1, 16), '[', true, 1, Some(pos(1, 21))),
            (pos(1, 21), ']', false, 1, Some(pos(1, 16))),
            (pos(2, 0), '}', false, 0, Some(pos(0, 10))),
        ]
    );
    assert_eq!((brackets.revision(), brackets.pending()), (1, false));
}

#[test]
fn queries_report_enclosing_opening_and_multiline_pairs() {
    let brackets = rust("fn main() {\n    let v = vec![1, 2];\n}\n");
    assert_eq!(brackets.enclosing(0).count(), 0);

    let enclosing: Vec<u32> = brackets.enclosing(1).collect();
    assert_eq!(enclosing.len(), 1);
    let guide = brackets.guide(enclosing[0]).unwrap();
    assert_eq!((guide.open, guide.close), (pos(0, 10), pos(2, 0)));
    assert_eq!((guide.level, guide.single_line), (0, false));
    assert!(!guide.open_aligned());
    assert!(guide.close_aligned());

    let open = brackets.innermost_pair_at(1, 17).expect("cursor inside []");
    let guide = brackets.guide(open).unwrap();
    assert_eq!((guide.open, guide.close), (pos(1, 16), pos(1, 21)));
    assert!(guide.single_line);
    assert!(guide.open_aligned());
    assert!(!guide.close_aligned());

    assert_eq!(
        brackets.innermost_pair_at(1, 15),
        Some(enclosing[0]),
        "光标在 [ 之前时属于外层花括号"
    );

    let multiline: Vec<_> = brackets
        .pairs_in(0..3)
        .into_iter()
        .map(|guide| guide.open)
        .collect();
    assert_eq!(multiline, [pos(0, 10)]);
    let spanning: Vec<_> = brackets
        .pairs_in(1..2)
        .into_iter()
        .map(|guide| guide.open)
        .collect();
    assert_eq!(spanning, [pos(0, 10)]);

    // 未配对的外层开括号只参与层级，不生成引导线。
    let unclosed = rust("(\n    f();\n");
    assert!(unclosed.pairs_in(1..2).is_empty());

    // 单行嵌套时取最内层、级别最高的括号对。
    let nested = rust("foo(bar(1))\n");
    let open = nested.innermost_pair_at(0, 9).unwrap();
    let guide = nested.guide(open).unwrap();
    assert_eq!((guide.open.col, guide.close.col), (7, 9));
    assert_eq!(nested.innermost_pair_at(0, 0), None);
    assert!(brackets.pairs_in(2..2).is_empty());

    let opened: Vec<_> = brackets
        .opening_on(0)
        .map(|open| brackets.guide(open).unwrap().open)
        .collect();
    assert_eq!(opened, [pos(0, 7), pos(0, 10)]);
    assert!(brackets.opening_on(3).next().is_none());

    let line: Vec<_> = brackets.line_brackets(0).collect();
    assert_eq!(line, [(7, 0, true), (8, 0, true), (10, 0, true)]);
    assert_eq!(brackets.line_brackets(3).count(), 0);

    assert_eq!(brackets.indent(0), Some(0));
    assert_eq!(brackets.indent(1), Some(4));
    assert_eq!(brackets.indent(2), Some(0));
    assert_eq!(brackets.indent(3), None);
}

#[test]
fn brackets_in_strings_and_comments_are_ignored() {
    let brackets = rust("let s = \"(\"; // )\n/* { */\nfoo(1);\n");
    assert_eq!(brackets.line_brackets(0).count(), 0);
    assert_eq!(brackets.line_brackets(1).count(), 0);
    let line: Vec<_> = brackets.line_brackets(2).collect();
    assert_eq!(line, [(3, 0, true), (5, 0, true)]);
}

#[test]
fn unmatched_brackets_have_no_partner_or_guide() {
    let brackets = rust("(\n");
    let parsed = brackets.parsed();
    assert_eq!(parsed.len(), 1);
    assert_eq!(
        (
            parsed[0].position,
            parsed[0].ch,
            parsed[0].open,
            parsed[0].pair
        ),
        (pos(0, 0), '(', true, None)
    );
    let open = brackets.opening_on(0).next().unwrap();
    assert!(brackets.guide(open).is_none());
    assert!(brackets.guide(open + 100).is_none());
    assert!(brackets.innermost_pair_at(0, 1).is_none());

    let brackets = rust(")\n");
    let parsed = brackets.parsed();
    assert_eq!(parsed.len(), 1);
    assert_eq!(
        (
            parsed[0].position,
            parsed[0].ch,
            parsed[0].open,
            parsed[0].pair
        ),
        (pos(0, 0), ')', false, None)
    );
    assert!(brackets.guide(0).is_none());
}

#[test]
fn nested_brackets_on_one_line_get_increasing_levels() {
    let brackets = rust("let _ = { [ (1) ] };\n");
    let summary: Vec<_> = brackets
        .parsed()
        .iter()
        .map(|b| (b.position.col, b.ch, b.level, b.pair.is_some()))
        .collect();
    assert_eq!(
        summary,
        [
            (8, '{', 0, true),
            (10, '[', 1, true),
            (12, '(', 2, true),
            (14, ')', 2, true),
            (16, ']', 1, true),
            (18, '}', 0, true),
        ]
    );
    assert!(brackets.pairs_in(0..3).is_empty());
}

#[test]
fn edits_reuse_the_unchanged_suffix_and_match_a_fresh_parse() {
    let language = detect("a.rs");
    let mut highlighter = Highlighter::new(language);
    let mut brackets = Brackets::new(language, TAB);
    let mut text = Rope::from_str("fn a() {\n    f();\n}\n");
    assert!(!brackets.update(&text, &parse_context(language, 1, 0), &mut highlighter));

    text = Rope::from_str("fn a() {\n    f();\n    g(1);\n}\n");
    assert!(!brackets.update(&text, &parse_context(language, 2, 1), &mut highlighter));
    assert_eq!(brackets.revision(), 2);

    let fresh = rust("fn a() {\n    f();\n    g(1);\n}\n");
    assert_eq!(brackets.parsed(), fresh.parsed());
    assert_eq!(brackets.pairs_in(0..4), fresh.pairs_in(0..4));
}

#[test]
fn a_small_budget_leaves_lines_pending_until_the_next_update() {
    let language = detect("a.rs");
    let text = Rope::from_str("(\n)\n(\n)\n");
    let mut brackets = Brackets::new(language, TAB);
    let mut highlighter = Highlighter::new(language);
    let context = ParseContext {
        budget: 1,
        ..parse_context(language, 1, 0)
    };
    let mut updates = 0;
    while brackets.update(&text, &context, &mut highlighter) {
        assert!(brackets.pending());
        updates += 1;
        assert!(updates < 20, "预算 1 时应在有限次更新后分析完");
    }
    assert!(updates > 0);
    assert!(!brackets.pending());
    assert_eq!(brackets.parsed(), rust("(\n)\n(\n)\n").parsed());
}

fn with_reuse(
    language: &'static Language,
    revision: u64,
    first_changed_line: usize,
    reuse: Option<usize>,
    budget: usize,
) -> ParseContext {
    ParseContext {
        reuse,
        budget,
        ..parse_context(language, revision, first_changed_line)
    }
}

#[test]
fn enclosing_reports_every_open_bracket_from_inner_to_outer() {
    let brackets = rust("{\n    [\n        x\n    ]\n}\n");
    let levels: Vec<_> = brackets
        .enclosing(2)
        .map(|open| brackets.guide(open).map(|guide| guide.open))
        .collect();
    assert_eq!(levels, [Some(pos(1, 4)), Some(pos(0, 0))]);
    assert_eq!(brackets.pairs_in(1..2).len(), 2);
}

#[test]
fn a_local_edit_reuses_the_unchanged_suffix_and_updates_columns() {
    let language = detect("a.rs");
    let mut highlighter = Highlighter::new(language);
    let mut brackets = Brackets::new(language, TAB);
    let mut text = Rope::from_str("fn main() {\n    f(a);\n}\n");
    assert!(!brackets.update(&text, &parse_context(language, 1, 0), &mut highlighter));

    // 只在第 1 行的 `f` 和 `(` 之间插入一个空格：缩进、行数和配对关系不变，未改动的后缀沿用缓存。
    text = Rope::from_str("fn main() {\n    f (a);\n}\n");
    highlighter.invalidate_edit(&text, 1, 2, 2);
    let context = with_reuse(language, 2, 1, Some(2), usize::MAX);
    assert!(!brackets.update(&text, &context, &mut highlighter));
    assert_eq!(brackets.revision(), 2);
    assert_eq!(brackets.analyzed, 1, "应只重写被影响的一行");

    let fresh = rust("fn main() {\n    f (a);\n}\n");
    assert_eq!(brackets.parsed(), fresh.parsed());
    let line: Vec<_> = brackets.line_brackets(1).collect();
    assert_eq!(line, [(6, 1, true), (8, 1, true)]);
    let open = brackets.opening_on(1).next().unwrap();
    let guide = brackets.guide(open).unwrap();
    assert_eq!(
        (guide.open_cells, guide.close_cells, guide.cells),
        (6, 8, 6)
    );
}

#[test]
fn a_local_edit_with_unchanged_brackets_keeps_the_record() {
    let language = detect("a.rs");
    let mut highlighter = Highlighter::new(language);
    let mut brackets = Brackets::new(language, TAB);
    let mut text = Rope::from_str("fn main() {\n    f(a);\n}\n");
    assert!(!brackets.update(&text, &parse_context(language, 1, 0), &mut highlighter));

    // 在闭括号之后插入空格：括号位置不变。
    text = Rope::from_str("fn main() {\n    f(a) ;\n}\n");
    highlighter.invalidate_edit(&text, 1, 2, 2);
    let context = with_reuse(language, 2, 1, Some(2), usize::MAX);
    assert!(!brackets.update(&text, &context, &mut highlighter));
    assert_eq!(
        brackets.parsed(),
        rust("fn main() {\n    f(a) ;\n}\n").parsed()
    );
}

#[test]
fn a_local_edit_falls_back_when_brackets_change_shape() {
    let cases = [
        // 缩进变化。
        (
            "fn main() {\n    f(a);\n}\n",
            "fn main() {\n        f(a);\n}\n",
            1,
            2,
        ),
        // 括号类型变化。
        (
            "fn main() {\n    f(a);\n}\n",
            "fn main() {\n    f[a];\n}\n",
            1,
            2,
        ),
        // 未配对的括号移动列。
        (
            "fn main() {\n    f(a;\n}\n",
            "fn main() {\n     f(a;\n}\n",
            1,
            2,
        ),
        // 跨行括号的开括号移动列。
        (
            "fn main() {\n    f();\n}\n",
            "fn main()  {\n    f();\n}\n",
            0,
            1,
        ),
    ];
    for (old, new, first, suffix) in cases {
        let language = detect("a.rs");
        let mut highlighter = Highlighter::new(language);
        let mut brackets = Brackets::new(language, TAB);
        let old_text = Rope::from_str(old);
        assert!(!brackets.update(&old_text, &parse_context(language, 1, 0), &mut highlighter));
        let new_text = Rope::from_str(new);
        highlighter.invalidate_edit(&new_text, first, suffix, suffix);
        let context = with_reuse(language, 2, first, Some(suffix), usize::MAX);
        assert!(!brackets.update(&new_text, &context, &mut highlighter));
        let fresh = rust(new);
        assert_eq!(brackets.parsed(), fresh.parsed(), "{new}");
    }
}

#[test]
fn local_reuse_requires_valid_bounds_and_matching_revision() {
    let language = detect("a.rs");
    let old = "fn a() {\n    f();\n}\n";
    let new = "fn a() {\n     f();\n}\n";

    // 版本号不是加一，提示不作为局部更新使用。
    let mut highlighter = Highlighter::new(language);
    let mut brackets = Brackets::new(language, TAB);
    let mut text = Rope::from_str(old);
    assert!(!brackets.update(&text, &parse_context(language, 1, 0), &mut highlighter));
    text = Rope::from_str(new);
    highlighter.invalidate_edit(&text, 1, 2, 2);
    assert!(!brackets.update(
        &text,
        &with_reuse(language, 3, 1, Some(2), usize::MAX),
        &mut highlighter
    ));
    assert_eq!(brackets.parsed(), rust(new).parsed());

    // 后缀为 0 或到达文档末尾时不能复用。
    for reuse in [Some(1), Some(4), None] {
        let mut highlighter = Highlighter::new(language);
        let mut brackets = Brackets::new(language, TAB);
        let old_text = Rope::from_str(old);
        assert!(!brackets.update(&old_text, &parse_context(language, 1, 0), &mut highlighter));
        let new_text = Rope::from_str(new);
        highlighter.invalidate_edit(&new_text, 1, 2, 2);
        let context = with_reuse(language, 2, 1, reuse, usize::MAX);
        assert!(!brackets.update(&new_text, &context, &mut highlighter));
        assert_eq!(brackets.parsed(), rust(new).parsed());
    }
}

#[test]
fn local_reuse_requires_a_complete_previous_parse() {
    let language = detect("a.rs");
    let text = Rope::from_str("fn a() {\n    f();\n}\n");

    // 从未解析过时不会尝试局部更新。
    let mut highlighter = Highlighter::new(language);
    let mut brackets = Brackets::new(language, TAB);
    assert!(!brackets.update(
        &text,
        &with_reuse(language, 1, 0, Some(1), usize::MAX),
        &mut highlighter
    ));
    assert_eq!(brackets.parsed(), rust("fn a() {\n    f();\n}\n").parsed());

    // 上次还有未分析的行时也不会局部更新。
    let mut highlighter = Highlighter::new(language);
    let mut brackets = Brackets::new(language, TAB);
    assert!(brackets.update(
        &text,
        &with_reuse(language, 1, 0, None, 1),
        &mut highlighter
    ));
    let new = Rope::from_str("fn a()  {\n    f();\n}\n");
    highlighter.invalidate_edit(&new, 0, 1, 1);
    assert!(brackets.update(
        &new,
        &with_reuse(language, 2, 0, Some(1), 1),
        &mut highlighter
    ));
    while brackets.update(
        &new,
        &with_reuse(language, 2, 0, Some(1), 10),
        &mut highlighter,
    ) {
        assert!(brackets.pending());
    }
    assert!(!brackets.pending());
    assert_eq!(brackets.parsed(), rust("fn a()  {\n    f();\n}\n").parsed());
}

#[test]
fn local_reuse_without_an_invalidation_falls_back() {
    let language = detect("a.rs");
    let mut highlighter = Highlighter::new(language);
    let mut brackets = Brackets::new(language, TAB);
    let old_text = Rope::from_str("fn a() {\n    f();\n}\n");
    assert!(!brackets.update(&old_text, &parse_context(language, 1, 0), &mut highlighter));
    let new_text = Rope::from_str("fn a() {\n     f();\n}\n");
    // 不调用 invalidate_edit，缓存没有可修复的范围。
    let context = with_reuse(language, 2, 1, Some(2), usize::MAX);
    assert!(!brackets.update(&new_text, &context, &mut highlighter));
    assert_eq!(brackets.parsed(), rust("fn a() {\n     f();\n}\n").parsed());
}

#[test]
fn local_reuse_respects_the_budget_and_finishes_later() {
    let language = detect("a.rs");
    let mut highlighter = Highlighter::new(language);
    let mut brackets = Brackets::new(language, TAB);
    let old_text = Rope::from_str("fn a() {\n    f();\n}\n");
    assert!(!brackets.update(&old_text, &parse_context(language, 1, 0), &mut highlighter));
    let new_text = Rope::from_str("fn a() {\n     f();\n}\n");
    highlighter.invalidate_edit(&new_text, 1, 2, 2);
    let blocked = with_reuse(language, 2, 1, Some(2), 0);
    assert!(brackets.update(&new_text, &blocked, &mut highlighter));
    assert!(brackets.pending());
    let finish = with_reuse(language, 2, 1, Some(2), usize::MAX);
    assert!(!brackets.update(&new_text, &finish, &mut highlighter));
    assert!(!brackets.pending());
    assert_eq!(brackets.parsed(), rust("fn a() {\n     f();\n}\n").parsed());
}

#[test]
fn plain_text_has_no_token_cache_and_still_pairs_brackets() {
    let language = detect("a.txt");
    let mut highlighter = Highlighter::new(language);
    assert!(highlighter.cache.is_none());
    let mut brackets = Brackets::new(language, TAB);
    let text = Rope::from_str("(\n)\n");
    assert!(!brackets.update(&text, &parse_context(language, 1, 0), &mut highlighter));
    assert_eq!(brackets.parsed().len(), 2);

    // 有 reuse 提示但没有词法缓存时退回完整扫描。
    let edited = Rope::from_str(" (\n)\n");
    let context = with_reuse(language, 2, 0, Some(1), usize::MAX);
    assert!(!brackets.update(&edited, &context, &mut highlighter));
    let mut fresh_highlighter = Highlighter::new(language);
    let mut fresh = Brackets::new(language, TAB);
    assert!(!fresh.update(
        &edited,
        &parse_context(language, 1, 0),
        &mut fresh_highlighter
    ));
    assert_eq!(brackets.parsed(), fresh.parsed());
}

#[test]
fn language_and_tab_width_changes_rebuild_everything() {
    let rust_language = detect("a.rs");
    let mut highlighter = Highlighter::new(rust_language);
    let mut brackets = Brackets::new(rust_language, TAB);
    let text = Rope::from_str("\t(\n)\n");
    assert!(!brackets.update(&text, &parse_context(rust_language, 1, 0), &mut highlighter));
    assert_eq!(brackets.indent(0), Some(TAB as u32));

    let wide = ParseContext {
        tab_width: 8,
        ..with_reuse(rust_language, 2, 0, Some(1), usize::MAX)
    };
    assert!(!brackets.update(&text, &wide, &mut highlighter));
    assert_eq!(brackets.indent(0), Some(8));

    let python = detect("a.py");
    let mut python_highlighter = Highlighter::new(python);
    let source = Rope::from_str("def f():\n    return 1\n");
    let context = with_reuse(python, 3, 0, Some(1), usize::MAX);
    assert!(!brackets.update(&source, &context, &mut python_highlighter));
    let mut fresh_highlighter = Highlighter::new(python);
    let mut fresh = Brackets::new(python, TAB);
    assert!(!fresh.update(
        &source,
        &parse_context(python, 1, 0),
        &mut fresh_highlighter
    ));
    assert_eq!(brackets.parsed(), fresh.parsed());
}

#[test]
fn runtime_rules_refresh_and_repeating_the_same_revision_is_a_noop() {
    let language = detect("a.d");
    let registry = crate::LanguageRegistry::new();
    let mut highlighter = registry.highlighter("d");
    let mut brackets = Brackets::new(language, TAB);
    let text = Rope::from_str("void f() {\n}\n");
    let context = parse_context(language, 1, 0);
    assert!(!brackets.update(&text, &context, &mut highlighter));
    let positions: Vec<_> = brackets
        .parsed()
        .iter()
        .map(|bracket| (bracket.position, bracket.ch, bracket.pair))
        .collect();
    assert_eq!(
        positions,
        [
            (pos(0, 6), '(', Some(pos(0, 7))),
            (pos(0, 7), ')', Some(pos(0, 6))),
            (pos(0, 9), '{', Some(pos(1, 0))),
            (pos(1, 0), '}', Some(pos(0, 9))),
        ]
    );
    // 同一版本再次更新不做任何事。
    assert!(!brackets.update(&text, &context, &mut highlighter));
    assert_eq!((brackets.revision(), brackets.pending()), (1, false));
}

#[test]
fn inserting_a_full_window_of_lines_reuses_the_suffix() {
    let language = detect("a.rs");
    let mut highlighter = Highlighter::new(language);
    let mut brackets = Brackets::new(language, TAB);
    let mut lines: Vec<String> = (0..200).map(|i| format!("let v{i} = {i};\n")).collect();
    let old_text = Rope::from_str(&lines.concat());
    assert!(!brackets.update(&old_text, &parse_context(language, 1, 0), &mut highlighter));

    for i in 0..96 {
        lines.insert(10, format!("let added{i} = {i};\n"));
    }
    let new_text = Rope::from_str(&lines.concat());
    highlighter.invalidate_edit(&new_text, 10, 10, 106);
    let context = with_reuse(language, 2, 10, Some(106), usize::MAX);
    assert!(!brackets.update(&new_text, &context, &mut highlighter));
    let mut fresh_highlighter = Highlighter::new(language);
    let mut fresh = Brackets::new(language, TAB);
    assert!(!fresh.update(
        &new_text,
        &parse_context(language, 1, 0),
        &mut fresh_highlighter
    ));
    assert_eq!(brackets.parsed(), fresh.parsed());
    assert_eq!(brackets.indent(150), fresh.indent(150));
}

#[test]
fn inserting_lines_while_pending_keeps_the_reuse_offsets() {
    let language = detect("a.rs");
    let mut highlighter = Highlighter::new(language);
    let mut brackets = Brackets::new(language, TAB);
    let mut lines: Vec<String> = (0..200).map(|i| format!("let v{i} = {i};\n")).collect();
    let old_text = Rope::from_str(&lines.concat());
    assert!(brackets.update(
        &old_text,
        &with_reuse(language, 1, 0, None, 1),
        &mut highlighter
    ));
    assert!(brackets.pending());

    for i in 0..96 {
        lines.insert(10, format!("let added{i} = {i};\n"));
    }
    let new_text = Rope::from_str(&lines.concat());
    highlighter.invalidate_edit(&new_text, 10, 10, 106);
    let context = with_reuse(language, 2, 10, Some(106), 1);
    assert!(brackets.update(&new_text, &context, &mut highlighter));
    while brackets.update(&new_text, &context, &mut highlighter) {
        assert!(brackets.pending());
    }
    assert!(!brackets.pending());
    let mut fresh_highlighter = Highlighter::new(language);
    let mut fresh = Brackets::new(language, TAB);
    assert!(!fresh.update(
        &new_text,
        &parse_context(language, 1, 0),
        &mut fresh_highlighter
    ));
    assert_eq!(brackets.parsed(), fresh.parsed());
}

#[test]
fn edits_past_the_exact_prefix_start_at_a_window() {
    let language = detect("a.rs");
    let mut highlighter = Highlighter::new(language);
    let mut brackets = Brackets::new(language, TAB);
    let pad = " ".repeat(480);
    let mut lines: Vec<String> = (0..1200)
        .map(|i| format!("let v{i} = ({i});{pad}\n"))
        .collect();
    let old_text = Rope::from_str(&lines.concat());
    // 首次只分析一行，缓存尚未覆盖文档后半部分。
    assert!(brackets.update(
        &old_text,
        &with_reuse(language, 1, 0, None, 1),
        &mut highlighter
    ));
    assert!(brackets.pending());

    lines[1190] = format!("let v1190 =  (1190);{pad}\n");
    let new_text = Rope::from_str(&lines.concat());
    highlighter.invalidate_edit(&new_text, 1190, 1191, 1191);
    let context = parse_context(language, 2, 1190);
    assert!(!brackets.update(&new_text, &context, &mut highlighter));
    let mut fresh_highlighter = Highlighter::new(language);
    let mut fresh = Brackets::new(language, TAB);
    assert!(!fresh.update(
        &new_text,
        &parse_context(language, 1, 0),
        &mut fresh_highlighter
    ));
    assert_eq!(brackets.parsed(), fresh.parsed());
    assert_eq!(
        brackets.line_brackets(1190).collect::<Vec<_>>(),
        fresh.line_brackets(1190).collect::<Vec<_>>()
    );
}

#[test]
fn unchanged_lines_with_literal_brackets_are_revalidated() {
    let language = detect("a.rs");
    let mut highlighter = Highlighter::new(language);
    let mut brackets = Brackets::new(language, TAB);
    let old = "let s = \"(\";\n    f(a);\n}\n";
    let new = "let s = \"(\";\n        f(a);\n}\n";
    let old_text = Rope::from_str(old);
    assert!(!brackets.update(&old_text, &parse_context(language, 1, 0), &mut highlighter));
    let new_text = Rope::from_str(new);
    highlighter.invalidate_edit(&new_text, 1, 2, 2);
    let context = with_reuse(language, 2, 1, Some(2), usize::MAX);
    assert!(!brackets.update(&new_text, &context, &mut highlighter));
    assert_eq!(brackets.parsed(), rust(new).parsed());
}

#[test]
fn quoted_token_kinds_cover_comments_strings_and_escapes() {
    assert!(is_quoted(TokenKind::Comment));
    assert!(is_quoted(TokenKind::String));
    assert!(is_quoted(TokenKind::Escape));
    assert!(!is_quoted(TokenKind::Text));
}

#[test]
fn overlong_lines_emit_no_brackets() {
    let line = format!("{}(", "a".repeat(crate::MAX_LINE_CHARS + 1));
    let brackets = rust(&format!("{line}\n"));
    assert!(brackets.parsed().is_empty());
    assert_eq!(brackets.indent(0), Some(0));
    assert!(!brackets.pending());
}
