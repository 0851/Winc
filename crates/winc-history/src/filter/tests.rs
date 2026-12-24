//! 历史过滤规则的单元测试。

use super::*;

fn temp_workspace(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "winc-history-filter-{}-{}",
        std::process::id(),
        name
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn always_excludes_storage_dir_and_git_dir() {
    let root = temp_workspace("storage");
    let storage = root.join(".winc-history");
    let filter = HistoryFilter::new(root.clone(), storage, true, 2048, None, &[]);

    assert!(filter.should_ignore_rel(".winc-history", true));
    assert!(filter.should_ignore_rel(".winc-history/journal.log", false));
    assert!(filter.should_ignore_rel(".git/HEAD", false));
    assert!(filter.should_ignore_rel(".DS_Store", false));
    assert!(!filter.should_ignore_rel("src/main.rs", false));

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn respects_nested_gitignore_and_negation() {
    let root = temp_workspace("gitignore");
    std::fs::write(root.join(".gitignore"), "target/\n*.log\n!keep.log\n").unwrap();
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("sub/.gitignore"), "generated.rs\n").unwrap();

    let storage = root.join(".winc-history");
    let filter = HistoryFilter::new(root.clone(), storage.clone(), true, 2048, None, &[]);

    assert!(filter.should_ignore_rel("target/debug/app", false));
    assert!(filter.should_ignore_rel("app.log", false));
    assert!(!filter.should_ignore_rel("keep.log", false));
    assert!(filter.should_ignore_rel("sub/generated.rs", false));
    assert!(!filter.should_ignore_rel("sub/lib.rs", false));

    // 关闭 `respect_gitignore` 后 `.gitignore` 规则不再过滤。
    let no_gi = HistoryFilter::new(root.clone(), storage, false, 2048, None, &[]);
    assert!(!no_gi.should_ignore_rel("app.log", false));
    assert!(!no_gi.should_ignore_rel("sub/generated.rs", false));

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn respects_custom_and_workspace_excludes() {
    let root = temp_workspace("custom");
    let storage = root.join(".winc/custom-hist");
    let ws_ex = vec!["node_modules".to_owned()];
    let hist_ex = vec!["*.tmp".to_owned(), "secrets/**".to_owned()];
    let filter = HistoryFilter::new(root.clone(), storage, true, 2048, Some(&ws_ex), &hist_ex);

    assert!(filter.should_ignore_rel(".winc/custom-hist/journal.log", false));
    assert!(filter.should_ignore_rel("node_modules/pkg/index.js", false));
    assert!(filter.should_ignore_rel("foo.tmp", false));
    assert!(filter.should_ignore_rel("secrets/key.pem", false));
    assert!(!filter.should_ignore_rel("src/app.rs", false));

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn checks_binary_and_file_size_limits() {
    let root = temp_workspace("content");
    let storage = root.join(".winc-history");
    let filter = HistoryFilter::new(root.clone(), storage, true, 1, None, &[]);

    assert_eq!(
        filter.check_content(b"hello\nworld\n"),
        Ok("hello\nworld\n")
    );
    assert_eq!(filter.check_content(&[1, 2, 0, 4]), Err(SkipReason::Binary));
    assert_eq!(filter.check_content(&[0xff, 0xfe]), Err(SkipReason::Binary));
    let too_big = vec![b'a'; 1025];
    assert_eq!(filter.check_content(&too_big), Err(SkipReason::TooLarge));

    let _ = std::fs::remove_dir_all(&root);
}
