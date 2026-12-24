//! 追加写变更日志的单元测试。

use std::path::PathBuf;

use super::*;

fn temp_journal(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("winc-history-journal-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{name}.log"));
    let _ = std::fs::remove_file(&path);
    path
}

#[test]
fn append_read_and_crash_recovery_round_trip() {
    let path = temp_journal("round_trip");
    let rev1 = Revision {
        rev_id: 1,
        timestamp_ms: 1_700_000_000_000,
        source: ChangeSource::Create,
        label: Some("init".into()),
        ops: vec![
            HistoryOp::DirCreated { path: "src".into() },
            HistoryOp::FileCreated {
                file_id: 1,
                path: "src/main.rs".into(),
                version: Some(1),
                added_lines: 3,
                skip: None,
            },
        ],
    };
    let rev2 = Revision {
        rev_id: 2,
        timestamp_ms: 1_700_000_005_000,
        source: ChangeSource::Save,
        label: None,
        ops: vec![
            HistoryOp::FileModified {
                file_id: 1,
                path: "src/main.rs".into(),
                prev_version: Some(1),
                version: Some(2),
                added_lines: 2,
                removed_lines: 1,
                skip: None,
            },
            HistoryOp::FileRenamed {
                file_id: 1,
                from: "src/main.rs".into(),
                to: "src/app.rs".into(),
            },
            HistoryOp::DirRenamed {
                from: "src".into(),
                to: "core".into(),
            },
            HistoryOp::FileDeleted {
                file_id: 1,
                path: "core/app.rs".into(),
                last_version: Some(2),
            },
            HistoryOp::DirDeleted {
                path: "core".into(),
            },
            HistoryOp::LabelUpdated {
                target_rev_id: 1,
                label: "checkpoint".into(),
            },
        ],
    };

    append_revision(&path, &rev1).unwrap();
    append_revision(&path, &rev2).unwrap();
    assert_eq!(read_all(&path).unwrap(), vec![rev1.clone(), rev2.clone()]);

    // 写入损坏尾帧，模拟异常退出。
    {
        let mut f = OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(b"REV1\x99\x00\x00\x00partial").unwrap();
    }
    assert_eq!(read_all(&path).unwrap(), vec![rev1.clone(), rev2.clone()]);

    // 继续追加新记录会自动截断残帧。
    let rev3 = Revision {
        rev_id: 3,
        timestamp_ms: 1_700_000_010_000,
        source: ChangeSource::Label,
        label: Some("after-crash".into()),
        ops: Vec::new(),
    };
    append_revision(&path, &rev3).unwrap();
    assert_eq!(read_all(&path).unwrap(), vec![rev1, rev2, rev3]);

    let _ = std::fs::remove_file(&path);
}

#[test]
fn dir_scope_and_prefix_rebasing_work_accurately() {
    assert!(path_in_dir("src/a.rs", ""));
    assert!(path_in_dir("src/a.rs", "src"));
    assert!(path_in_dir("src", "src"));
    assert!(!path_in_dir("src2/a.rs", "src"));

    assert_eq!(
        rebase_dir_prefix("src/sub/a.rs", "src", "crates/app"),
        Some("crates/app/sub/a.rs".into())
    );
    assert_eq!(rebase_dir_prefix("src", "src", "lib"), Some("lib".into()));
    assert_eq!(rebase_dir_prefix("src2/a.rs", "src", "lib"), None);
}
