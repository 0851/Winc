//! 本地历史存储引擎（单文件、目录、重命名、删除恢复、本地 Diff、标签、锁）的单元测试。

use super::*;

fn temp_ws(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "winc-history-store-{}-{}",
        std::process::id(),
        name
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn opening_store_is_lazy_and_creates_nothing_until_first_record() {
    let ws = temp_ws("lazy");
    let storage = ws.join(".winc-history");
    let store = HistoryStore::open(ws.clone(), storage.clone()).unwrap();
    assert!(!storage.exists());
    assert!(store.revisions().is_empty());
    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn first_save_captures_baseline_and_deduplicates_noop_saves() {
    let ws = temp_ws("baseline");
    let storage = ws.join(".winc-history");
    let filter = HistoryFilter::new(ws.clone(), storage.clone(), true, 2048, None, &[]);
    let mut store = HistoryStore::open(ws.clone(), storage).unwrap();

    let rev1 = store
        .record_file_save(
            "src/lib.rs",
            Some("fn a() {}\n"),
            "fn a() { 1 }\n",
            ChangeSource::Save,
            &filter,
        )
        .unwrap();
    assert_eq!(rev1, Some(1));

    // 内容无变化的重复保存不产生冗余修订。
    let noop = store
        .record_file_save(
            "src/lib.rs",
            None,
            "fn a() { 1 }\n",
            ChangeSource::AutoSave,
            &filter,
        )
        .unwrap();
    assert_eq!(noop, None);

    // 历史包含：修改后版本 (v2) 与修改前基线 (v1)。
    let hist = store.file_history("src/lib.rs");
    assert_eq!(hist.len(), 2);
    assert_eq!(hist[0].kind, FileEventKind::Modified);
    assert_eq!(hist[0].version, Some(2));
    assert_eq!(hist[1].kind, FileEventKind::InitialBaseline);
    assert_eq!(hist[1].version, Some(1));
    assert_eq!(
        store.reconstruct_file(hist[1].file_id, 1).unwrap(),
        "fn a() {}\n"
    );
    assert_eq!(
        store.reconstruct_file(hist[0].file_id, 2).unwrap(),
        "fn a() { 1 }\n"
    );

    // 重新打开后去重状态依然生效。
    drop(store);
    let mut reopened = HistoryStore::open(ws.clone(), ws.join(".winc-history")).unwrap();
    assert_eq!(
        reopened
            .record_file_save(
                "src/lib.rs",
                None,
                "fn a() { 1 }\n",
                ChangeSource::Save,
                &filter
            )
            .unwrap(),
        None
    );

    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn file_and_dir_renames_preserve_single_file_history_continuity() {
    let ws = temp_ws("rename");
    let storage = ws.join(".winc-history");
    let filter = HistoryFilter::new(ws.clone(), storage.clone(), true, 2048, None, &[]);
    let mut store = HistoryStore::open(ws.clone(), storage).unwrap();

    store
        .record_file_created("pkg/old.rs", b"v1\n", ChangeSource::Create, &filter)
        .unwrap();
    store
        .record_file_save("pkg/old.rs", None, "v1\nv2\n", ChangeSource::Save, &filter)
        .unwrap();
    store
        .record_rename(
            "pkg/old.rs",
            "pkg/new.rs",
            false,
            ChangeSource::Rename,
            &filter,
        )
        .unwrap();
    store
        .record_rename("pkg", "core", true, ChangeSource::Move, &filter)
        .unwrap();
    store
        .record_file_save(
            "core/new.rs",
            None,
            "v1\nv2\nv3\n",
            ChangeSource::Save,
            &filter,
        )
        .unwrap();

    let hist = store.file_history("core/new.rs");
    assert_eq!(hist.len(), 5);
    assert_eq!(
        store
            .reconstruct_file(hist[0].file_id, hist[0].version.unwrap())
            .unwrap(),
        "v1\nv2\nv3\n"
    );
    assert_eq!(
        store
            .reconstruct_file(
                hist.last().unwrap().file_id,
                hist.last().unwrap().version.unwrap()
            )
            .unwrap(),
        "v1\n"
    );

    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn delete_snapshot_recovers_deleted_files_and_subtrees_and_diffs_local_directory() {
    let ws = temp_ws("dir_diff_restore");
    let storage = ws.join(".winc-history");
    fs::create_dir_all(ws.join("app/sub")).unwrap();
    fs::write(ws.join("app/a.txt"), "alpha 1\n").unwrap();
    fs::write(ws.join("app/sub/b.txt"), "beta 1\n").unwrap();
    fs::write(ws.join(".gitignore"), "ignored.tmp\n").unwrap();
    fs::write(ws.join("app/ignored.tmp"), "should not appear\n").unwrap();

    let filter = HistoryFilter::new(ws.clone(), storage.clone(), true, 2048, None, &[]);
    let mut store = HistoryStore::open(ws.clone(), storage).unwrap();

    store
        .record_dir_created("app", ChangeSource::Create, &filter)
        .unwrap();
    store
        .record_dir_created("app/sub", ChangeSource::Create, &filter)
        .unwrap();
    store
        .record_file_created("app/a.txt", b"alpha 1\n", ChangeSource::Create, &filter)
        .unwrap();
    let checkpoint_rev = store
        .record_file_created("app/sub/b.txt", b"beta 1\n", ChangeSource::Create, &filter)
        .unwrap()
        .unwrap();

    // 之后在本地：修改 a.txt，删除整个 app/sub 目录，并新增 app/extra.txt。
    fs::write(ws.join("app/a.txt"), "alpha 2\nline 2\n").unwrap();
    store
        .record_file_save(
            "app/a.txt",
            None,
            "alpha 2\nline 2\n",
            ChangeSource::Save,
            &filter,
        )
        .unwrap();

    let del_snap = HistoryStore::capture_before_delete(&ws, &[ws.join("app/sub")], &filter);
    fs::remove_dir_all(ws.join("app/sub")).unwrap();
    store
        .record_delete_snapshot(&del_snap, ChangeSource::Delete, &filter)
        .unwrap();

    fs::write(ws.join("app/extra.txt"), "extra\n").unwrap();
    store
        .record_file_created("app/extra.txt", b"extra\n", ChangeSource::Create, &filter)
        .unwrap();

    // 与 checkpoint_rev 时刻做本地目录 Diff：应精确检测出 1 修改、1 缺失文件、1 缺失目录、1 本地新增，且忽略 ignored.tmp。
    let diff = store
        .diff_dir_with_local(checkpoint_rev, "app", &filter)
        .unwrap();
    let summary: Vec<(&str, LocalDiffKind)> =
        diff.iter().map(|e| (e.path.as_str(), e.kind)).collect();
    assert_eq!(
        summary,
        vec![
            ("app/a.txt", LocalDiffKind::Modified),
            ("app/extra.txt", LocalDiffKind::AddedLocally),
            ("app/sub", LocalDiffKind::DirDeletedLocally),
            ("app/sub/b.txt", LocalDiffKind::DeletedLocally),
        ]
    );

    // 预览并执行目录批量回滚到 checkpoint_rev。
    let plan = store
        .plan_dir_restore(checkpoint_rev, "app", &filter)
        .unwrap();
    assert_eq!(plan.actions.len(), 4);
    let restore_rev = store.execute_dir_restore(&plan, &filter).unwrap();
    assert!(restore_rev.is_some());

    // 磁盘内容已完全回到 checkpoint_rev 时刻。
    assert_eq!(
        fs::read_to_string(ws.join("app/a.txt")).unwrap(),
        "alpha 1\n"
    );
    assert_eq!(
        fs::read_to_string(ws.join("app/sub/b.txt")).unwrap(),
        "beta 1\n"
    );
    assert!(!ws.join("app/extra.txt").exists());
    // 回滚后再次与 checkpoint_rev 对比应零差异。
    assert!(
        store
            .diff_dir_with_local(checkpoint_rev, "app", &filter)
            .unwrap()
            .is_empty()
    );

    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn labels_and_search_queries_filter_directory_history() {
    let ws = temp_ws("labels_query");
    let storage = ws.join(".winc-history");
    let filter = HistoryFilter::new(ws.clone(), storage.clone(), true, 2048, None, &[]);
    let mut store = HistoryStore::open(ws.clone(), storage).unwrap();

    let r1 = store
        .record_file_save(
            "src/auth.rs",
            None,
            "auth v1\n",
            ChangeSource::Save,
            &filter,
        )
        .unwrap()
        .unwrap();
    store
        .record_file_save(
            "docs/readme.md",
            None,
            "# doc\n",
            ChangeSource::AutoSave,
            &filter,
        )
        .unwrap();
    store.set_label(r1, "before refactor").unwrap();
    let cp = store.create_label_checkpoint("release-1.0").unwrap();
    assert_eq!(store.effective_label(r1), Some("before refactor"));
    assert_eq!(store.effective_label(cp), Some("release-1.0"));

    // 目录作用域过滤。
    let src_only = store.dir_history("src", &HistoryQuery::default());
    assert!(src_only.iter().any(|r| r.rev_id == r1));
    assert!(!src_only.iter().any(|r| {
        r.ops
            .iter()
            .any(|op| op.primary_path() == Some("docs/readme.md"))
    }));

    // 关键词过滤标签。
    let by_label = store.dir_history(
        "",
        &HistoryQuery {
            text: "refactor".into(),
            source: None,
        },
    );
    assert_eq!(by_label.len(), 1);
    assert_eq!(by_label[0].rev_id, r1);

    // 来源过滤。
    let by_source = store.dir_history(
        "",
        &HistoryQuery {
            text: String::new(),
            source: Some(ChangeSource::AutoSave),
        },
    );
    assert_eq!(by_source.len(), 1);

    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn single_file_diff_and_restore_work_including_deleted_target() {
    let ws = temp_ws("file_diff");
    let storage = ws.join(".winc-history");
    let filter = HistoryFilter::new(ws.clone(), storage.clone(), true, 2048, None, &[]);
    let mut store = HistoryStore::open(ws.clone(), storage).unwrap();

    fs::create_dir_all(ws.join("nested")).unwrap();
    fs::write(ws.join("nested/note.txt"), "one\ntwo\n").unwrap();
    store
        .record_file_created(
            "nested/note.txt",
            b"one\ntwo\n",
            ChangeSource::Create,
            &filter,
        )
        .unwrap();

    fs::write(ws.join("nested/note.txt"), "one\nTWO\nthree\n").unwrap();
    let hist = store.file_history("nested/note.txt");
    let fid = hist[0].file_id;
    let ver = hist[0].version.unwrap();

    let diff = store
        .diff_file_with_local(fid, ver, "nested/note.txt")
        .unwrap();
    assert!(!diff.identical);
    assert_eq!(diff.stats, (2, 1));

    // 删除文件及其上级目录后执行单文件恢复。
    fs::remove_dir_all(ws.join("nested")).unwrap();
    let diff_deleted = store
        .diff_file_with_local(fid, ver, "nested/note.txt")
        .unwrap();
    assert_eq!(diff_deleted.local_text, None);

    store
        .restore_file(fid, ver, "nested/note.txt", &filter)
        .unwrap();
    assert_eq!(
        fs::read_to_string(ws.join("nested/note.txt")).unwrap(),
        "one\ntwo\n"
    );

    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn exclusive_lock_prevents_concurrent_writer() {
    let ws = temp_ws("lock");
    let storage = ws.join(".winc-history");
    let first = HistoryLock::try_acquire(&storage).unwrap();
    assert!(first.is_some());
    let second = HistoryLock::try_acquire(&storage).unwrap();
    assert!(second.is_none());
    drop(first);
    let third = HistoryLock::try_acquire(&storage).unwrap();
    assert!(third.is_some());
    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn external_changes_record_deltas_dedup_echoes_and_restore_baselines() {
    let ws = temp_ws("external_changes");
    let storage = ws.join(".winc-history");
    fs::write(ws.join(".gitignore"), "*.log\n").unwrap();
    let filter = HistoryFilter::new(ws.clone(), storage.clone(), true, 2048, None, &[]);
    let mut store = HistoryStore::open(ws.clone(), storage).unwrap();

    // 1. 已有文件在打开后被外部修改：传入打开时基线，先落 v1 基线，再写 v2 External 增量。
    let app_rs = ws.join("app.rs");
    fs::write(&app_rs, "fn main() { println!(\"external\"); }\n").unwrap();
    let mut baselines = std::collections::HashMap::new();
    baselines.insert(
        "app.rs".to_owned(),
        "fn main() { println!(\"original\"); }\n".to_owned(),
    );
    // 同批含 .gitignore 忽略文件，应自动过滤。
    let log_file = ws.join("run.log");
    fs::write(&log_file, "ignored\n").unwrap();

    let rev = store
        .record_external_paths(&[app_rs.clone(), log_file], &baselines, &filter)
        .unwrap();
    assert!(rev.is_some());
    assert!(store.file_history("run.log").is_empty());

    let hist = store.file_history("app.rs");
    assert_eq!(hist.len(), 2);
    assert_eq!(hist[0].source, ChangeSource::External);
    assert_eq!(hist[1].kind, FileEventKind::InitialBaseline);
    assert_eq!(
        store
            .reconstruct_file(hist[1].file_id, hist[1].version.unwrap())
            .unwrap(),
        "fn main() { println!(\"original\"); }\n"
    );

    // 2. 相同内容再次触发监听（如 Winc 内部写出后的自回声）应自动去重跳过。
    let echo = store
        .record_external_paths(
            std::slice::from_ref(&app_rs),
            &std::collections::HashMap::new(),
            &filter,
        )
        .unwrap();
    assert_eq!(echo, None);

    // 3. 外部删除后可通过最后版本一键找回。
    fs::remove_file(&app_rs).unwrap();
    let del_rev = store
        .record_external_paths(
            std::slice::from_ref(&app_rs),
            &std::collections::HashMap::new(),
            &filter,
        )
        .unwrap();
    assert!(del_rev.is_some());
    let hist_after_del = store.file_history("app.rs");
    assert_eq!(hist_after_del[0].kind, FileEventKind::Deleted);
    let last_ver = hist_after_del[0].version.unwrap();
    store
        .restore_file(hist_after_del[0].file_id, last_ver, "app.rs", &filter)
        .unwrap();
    assert_eq!(
        fs::read_to_string(&app_rs).unwrap(),
        "fn main() { println!(\"external\"); }\n"
    );

    let _ = fs::remove_dir_all(&ws);
}
