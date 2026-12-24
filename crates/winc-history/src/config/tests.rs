//! 本地历史配置与路径解析的单元测试。

use super::*;

#[test]
fn default_storage_dir_resolves_inside_workspace() {
    let root = Path::new("/tmp/winc-project-a");
    let resolved = resolve_storage_root(root, DEFAULT_STORAGE_DIR);
    assert_eq!(resolved, root.join(".winc-history"));
    assert_eq!(
        relative_storage_dir(root, DEFAULT_STORAGE_DIR).as_deref(),
        Some(".winc-history")
    );
}

#[test]
fn blank_storage_dir_falls_back_to_default_hidden_dir() {
    let root = Path::new("/tmp/winc-project-b");
    assert_eq!(
        resolve_storage_root(root, "   "),
        root.join(".winc-history")
    );
}

#[test]
fn nested_relative_storage_dir_normalizes_and_blocks_traversal() {
    let root = Path::new("/tmp/winc-project-c");
    assert_eq!(
        resolve_storage_root(root, ".winc/local-history"),
        root.join(".winc").join("local-history")
    );
    assert_eq!(
        relative_storage_dir(root, ".winc/local-history").as_deref(),
        Some(".winc/local-history")
    );
    // `..` 不允许越出工作区根目录。
    let safe = resolve_storage_root(root, "../../outside");
    assert!(safe.starts_with(root));
}

#[test]
fn absolute_storage_dir_isolates_by_workspace_hash() {
    let root_a = Path::new("/tmp/winc-project-a");
    let root_b = Path::new("/tmp/winc-project-b");
    let custom = Path::new("/var/tmp/winc-shared-history");
    let path_a = resolve_storage_root(root_a, custom.to_str().unwrap());
    let path_b = resolve_storage_root(root_b, custom.to_str().unwrap());
    assert!(path_a.starts_with(custom));
    assert!(path_b.starts_with(custom));
    assert_ne!(path_a, path_b);
    assert_eq!(relative_storage_dir(root_a, custom.to_str().unwrap()), None);
}

#[test]
fn settings_from_config_prefers_project_override_and_merges_excludes() {
    let user = winc_config::Config {
        local_history_enabled: Some(false),
        local_history_storage_dir: Some(".winc-history".into()),
        local_history_retention_days: Some(14),
        local_history_exclude: Some(vec!["*.log".into()]),
        ..Default::default()
    };

    let project = winc_config::Config {
        local_history_enabled: Some(true),
        local_history_storage_dir: Some(".winc/hist".into()),
        local_history_exclude: Some(vec!["dist/**".into()]),
        ..Default::default()
    };

    let merged = HistorySettings::from_config(&user, Some(&project));
    assert!(merged.enabled);
    assert_eq!(merged.storage_dir, ".winc/hist");
    assert_eq!(merged.retention_days, 14);
    assert_eq!(merged.exclude, vec!["*.log", "dist/**"]);
}
