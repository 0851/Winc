//! 本地历史清理（GC）的单元测试。

use std::path::PathBuf;

use crate::filter::HistoryFilter;
use crate::journal::ChangeSource;
use crate::store::HistoryStore;

fn temp_ws(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("winc-history-gc-{}-{}", std::process::id(), name));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn retention_days_prunes_old_revisions_and_rebases_surviving_deltas() {
    let ws = temp_ws("retention");
    let storage = ws.join(".winc-history");
    let filter = HistoryFilter::new(ws.clone(), storage.clone(), true, 2048, None, &[]);
    let mut store = HistoryStore::open(ws.clone(), storage).unwrap();

    let day_ms = 86_400_000u64;
    let now = 100 * day_ms;

    // 40 天前记录的旧文件，应该被彻底清除。
    store
        .record_file_save_at(
            "old.txt",
            None,
            "old content\n",
            ChangeSource::Save,
            now - 40 * day_ms,
            &filter,
        )
        .unwrap();

    // 持续修改的 active.rs：前 3 次超过 30 天，后 2 次在 30 天内。
    store
        .record_file_save_at(
            "active.rs",
            None,
            "v1\n",
            ChangeSource::Save,
            now - 35 * day_ms,
            &filter,
        )
        .unwrap();
    store
        .record_file_save_at(
            "active.rs",
            None,
            "v1\nv2\n",
            ChangeSource::Save,
            now - 32 * day_ms,
            &filter,
        )
        .unwrap();
    store
        .record_file_save_at(
            "active.rs",
            None,
            "v1\nv2\nv3\n",
            ChangeSource::Save,
            now - 5 * day_ms,
            &filter,
        )
        .unwrap();
    store
        .record_file_save_at(
            "active.rs",
            None,
            "v1\nv2\nv3\nv4\n",
            ChangeSource::Save,
            now - day_ms,
            &filter,
        )
        .unwrap();

    let stats = store.run_gc(30, 0, now).unwrap();
    assert_eq!(stats.pruned_revisions, 3);
    assert_eq!(stats.removed_objects, 1);

    // 旧文件不再有历史；active.rs 剩余的两个版本经过重基后仍然可以 100% 精确重建。
    assert!(store.file_history("old.txt").is_empty());
    let active_hist = store.file_history("active.rs");
    assert_eq!(active_hist.len(), 2);
    assert_eq!(
        store
            .reconstruct_file(active_hist[0].file_id, active_hist[0].version.unwrap())
            .unwrap(),
        "v1\nv2\nv3\nv4\n"
    );
    assert_eq!(
        store
            .reconstruct_file(active_hist[1].file_id, active_hist[1].version.unwrap())
            .unwrap(),
        "v1\nv2\nv3\n"
    );

    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
fn budget_bytes_prunes_oldest_revisions_until_under_limit() {
    let ws = temp_ws("budget");
    let storage = ws.join(".winc-history");
    let filter = HistoryFilter::new(ws.clone(), storage.clone(), true, 2048, None, &[]);
    let mut store = HistoryStore::open(ws.clone(), storage).unwrap();

    for i in 0..12u32 {
        let name = format!("f{i}.txt");
        let body: String = (0..60)
            .map(|l| format!("file {i} unique line {l}\n"))
            .collect();
        store
            .record_file_save_at(
                &name,
                None,
                &body,
                ChangeSource::Save,
                1000 + u64::from(i),
                &filter,
            )
            .unwrap();
    }
    let before = crate::gc::dir_size_bytes(store.storage_root()).unwrap();
    let target_budget = before / 2;
    let stats = store
        .run_gc_with_budget_bytes(0, target_budget, 5000)
        .unwrap();
    assert!(stats.pruned_revisions > 0);
    assert!(stats.total_bytes_after <= target_budget);

    let _ = std::fs::remove_dir_all(&ws);
}
