//! `Query` 与 `Filter` 的测试：匹配选项的映射，以及「包含」「排除」路径规则的判定。

use super::*;

fn filter(include: &str, exclude: &str) -> Filter {
    Filter::new(Path::new("/project"), include, exclude).unwrap()
}

#[test]
fn options_carry_the_matching_flags() {
    let query = Query {
        case_sensitive: true,
        whole_word: true,
        regex: true,
        ..Query::default()
    };
    let options = query.options();
    assert!(options.case_sensitive);
    assert!(options.whole_word);
    assert!(options.regex);

    let options = Query::default().options();
    assert!(!options.case_sensitive);
    assert!(!options.whole_word);
    assert!(!options.regex);
}

#[test]
fn include_patterns_filter_files_by_name_or_root_path() {
    let open = filter("", "");
    assert!(open.includes(Path::new("/project/src/main.rs")));
    assert!(open.admits(Path::new("/project/README.md")));

    let filtered = filter("src, *.rs", "");
    assert!(filtered.includes(Path::new("/project/src/main.rs")));
    assert!(filtered.includes(Path::new("/project/deep/src/tool.txt")));
    assert!(filtered.includes(Path::new("/project/docs/notes.rs")));
    assert!(!filtered.includes(Path::new("/project/README.md")));
    assert!(!filtered.includes(Path::new("/project/docs/notes.txt")));
}

#[test]
fn anchored_patterns_only_match_from_the_root() {
    let filtered = filter("/src, ./docs", "");
    assert!(filtered.includes(Path::new("/project/src/main.rs")));
    assert!(!filtered.includes(Path::new("/project/sub/src/main.rs")));
    assert!(filtered.includes(Path::new("/project/docs/guide.md")));
    assert!(!filtered.includes(Path::new("/project/sub/docs/guide.md")));
}

#[test]
fn patterns_with_a_slash_are_anchored_from_the_root() {
    let filtered = filter("src/core", "");
    assert!(filtered.includes(Path::new("/project/src/core/a.rs")));
    assert!(!filtered.includes(Path::new("/project/lib/src/core/a.rs")));
}

#[test]
fn exclude_patterns_prune_the_subtree_and_hide_files_from_admits() {
    let filtered = filter("", "*.log, target");
    assert!(filtered.includes(Path::new("/project/app.log")));
    assert!(!filtered.admits(Path::new("/project/app.log")));
    assert!(!filtered.admits(Path::new("/project/logs/app.log")));
    assert!(!filtered.admits(Path::new("/project/target/debug/app")));
    assert!(filtered.admits(Path::new("/project/src/app.rs")));

    let pruning = filtered.pruning();
    assert!(
        pruning
            .matched(Path::new("/project/target/debug/app"), false)
            .is_ignore()
    );
    assert!(
        !pruning
            .matched(Path::new("/project/src/app.rs"), false)
            .is_ignore()
    );
}

#[test]
fn admits_requires_both_inclusion_and_no_exclusion() {
    let filtered = filter("src", "src/generated");
    assert!(filtered.admits(Path::new("/project/src/main.rs")));
    assert!(!filtered.admits(Path::new("/project/tests/main.rs")));
    assert!(!filtered.admits(Path::new("/project/src/generated/api.rs")));
}

#[test]
fn lists_split_on_commas_and_ignore_blank_entries() {
    let filtered = filter(" , docs , ", " ");
    assert!(filtered.includes(Path::new("/project/docs/a.md")));
    assert!(!filtered.includes(Path::new("/project/src/a.rs")));
    assert!(filtered.admits(Path::new("/project/docs/a.md")));

    let open = filter("", " , ");
    assert!(open.admits(Path::new("/project/src/a.rs")));
}

#[test]
fn invalid_globs_report_which_group_failed() {
    let include = Filter::new(Path::new("/project"), "[z-a]", "").unwrap_err();
    assert!(!include.exclude);
    assert!(include.message.contains("[z-a]"), "{}", include.message);
    assert_eq!(include.to_string(), include.message);

    let exclude = Filter::new(Path::new("/project"), "", "[z-a]").unwrap_err();
    assert!(exclude.exclude);
    assert!(exclude.message.contains("[z-a]"), "{}", exclude.message);
    assert_eq!(exclude.to_string(), exclude.message);
}

#[test]
fn trailing_slashes_still_name_directories() {
    let filtered = filter("src/", "");
    assert!(filtered.includes(Path::new("/project/src/main.rs")));
    assert!(filtered.includes(Path::new("/project/deep/src/tool.txt")));
    assert!(!filtered.includes(Path::new("/project/README.md")));

    let rooted = filter("/src/", "");
    assert!(rooted.includes(Path::new("/project/src/main.rs")));
    assert!(!rooted.includes(Path::new("/project/sub/src/main.rs")));

    let excluded = filter("", "target/");
    assert!(!excluded.admits(Path::new("/project/target/debug/app")));
    assert!(!excluded.admits(Path::new("/project/sub/target/debug/app")));
    assert!(excluded.admits(Path::new("/project/src/app.rs")));
}

#[test]
fn anchored_exclude_only_hides_paths_below_the_root() {
    let filtered = filter("", "/generated, ./docs");
    assert!(!filtered.admits(Path::new("/project/generated/api.rs")));
    assert!(filtered.admits(Path::new("/project/sub/generated/api.rs")));
    assert!(!filtered.admits(Path::new("/project/docs/guide.md")));
    assert!(filtered.admits(Path::new("/project/sub/docs/guide.md")));

    let pruning = filtered.pruning();
    assert!(
        pruning
            .matched(Path::new("/project/generated/api.rs"), false)
            .is_ignore()
    );
    assert!(
        !pruning
            .matched(Path::new("/project/sub/generated/api.rs"), false)
            .is_ignore()
    );
}

#[test]
fn unanchored_names_match_files_as_well_as_directories() {
    let filtered = filter("src", "");
    assert!(filtered.includes(Path::new("/project/docs/src")));
    assert!(filtered.includes(Path::new("/project/src/main.rs")));
    assert!(!filtered.includes(Path::new("/project/docs/source.rs")));
}

#[cfg(windows)]
#[test]
fn windows_paths_accept_backslash_separators() {
    let filtered = filter(r"src\core, .\docs", r"target\nested");
    assert!(filtered.includes(Path::new("/project/src/core/a.rs")));
    assert!(!filtered.includes(Path::new("/project/lib/src/core/a.rs")));
    assert!(filtered.includes(Path::new("/project/docs/guide.md")));
    assert!(!filtered.admits(Path::new("/project/target/nested/a")));
    assert!(filtered.admits(Path::new("/project/sub/target/nested/a")));
}
