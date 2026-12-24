//! 分段正向行级增量引擎的单元测试。

use std::path::PathBuf;

use super::*;

fn temp_delta_path(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("winc-history-delta-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{name}.delta"));
    let _ = std::fs::remove_file(&path);
    path
}

#[test]
fn split_lines_exact_is_lossless_for_all_line_endings() {
    for sample in [
        "",
        "single line without newline",
        "a\nb\nc\n",
        "a\r\nb\r\nc",
        "mixed\nline\r\nendings\rfinal",
        "\n\n\r\n\r",
        "中文第一行\n🚀第二行\r\n最后一行",
    ] {
        let lines = split_lines_exact(sample);
        assert_eq!(lines.concat(), sample);
    }
}

#[test]
fn encode_and_apply_delta_round_trips_edge_cases() {
    let pairs = [
        ("", "hello\nworld\n"),
        ("hello\nworld\n", ""),
        ("a\nb\nc\n", "a\nB\nc\n"),
        ("a\r\nb\r\n", "a\r\nb\r\nc"),
        ("line1\nline2", "line1\nline2\n"),
        ("a\nb\nc\n", "a\r\nb\r\nc\r\n"),
        ("a\r\nb\r\nc\r\n", "a\nb\nc\n"),
        ("same\ncontent\n", "same\ncontent\n"),
        (
            "fn main() {\n    let x = 1;\n    println!(\"{x}\");\n}\n",
            "fn main() {\n    let x = 42;\n    let y = x + 1;\n    println!(\"{x}, {y}\");\n}\n",
        ),
    ];

    for (old, new) in pairs {
        let (delta, _, _) = encode_delta(old, new);
        let restored = apply_delta(old, &delta).unwrap();
        assert_eq!(restored, new);
    }
}

#[test]
fn chunked_keyframes_reconstruct_all_80_versions_and_store_incrementally() {
    let path = temp_delta_path("chunked_80");
    let mut versions = Vec::new();
    let mut body: String = (0..120)
        .map(|i| format!("let value_{i} = \"initial_payload_{i}\";\n"))
        .collect();

    let first = append_version(&path, 1, None, &body).unwrap();
    assert!(first.is_keyframe);
    assert_eq!(first.version, 1);
    versions.push(body.clone());

    let size_after_base = std::fs::metadata(&path).unwrap().len();

    for rev in 2..=80u64 {
        let prev = body.clone();
        body.push_str(&format!("// edit rev {rev}\n"));
        let res = append_version(&path, rev, Some(&prev), &body).unwrap();
        assert_eq!(res.version, rev as u32);
        assert_eq!(res.added_lines, 1);
        assert_eq!(res.removed_lines, 0);
        versions.push(body.clone());
    }

    let metas = list_frames(&path).unwrap();
    assert_eq!(metas.len(), 80);
    // 至少触发了多个基线检查点（间隔 KEYFRAME_INTERVAL = 32）。
    let keyframe_count = metas.iter().filter(|m| !m.is_delta).count();
    assert!(
        keyframe_count >= 3,
        "expected >= 3 keyframes, got {keyframe_count}"
    );
    // 绝大多数帧是增量帧，磁盘总大小远小于 80 份全量副本之和。
    let total_raw: u64 = versions.iter().map(|v| v.len() as u64).sum();
    let disk_size = std::fs::metadata(&path).unwrap().len();
    assert!(
        disk_size < total_raw / 4,
        "delta file ({disk_size}) should be much smaller than raw snapshots ({total_raw}); base was {size_after_base}"
    );

    // 每一个历史版本都能精确重建。
    for (idx, expected) in versions.iter().enumerate() {
        let ver = (idx + 1) as u32;
        let reconstructed = reconstruct_version(&path, ver).unwrap();
        assert_eq!(&reconstructed, expected, "mismatch at version {ver}");
    }

    let _ = std::fs::remove_file(&path);
}

#[test]
fn recovers_from_truncated_trailing_frame_on_crash() {
    let path = temp_delta_path("crash_recovery");
    let v1 = "alpha\nbeta\ngamma\n";
    let v2 = "alpha\nbeta-2\ngamma\n";
    let v3 = "alpha\nbeta-2\ngamma\ndelta\n";

    append_version(&path, 1, None, v1).unwrap();
    append_version(&path, 2, Some(v1), v2).unwrap();

    // 模拟崩溃导致的半截尾帧脏字节。
    {
        let mut f = OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(b"FRM1\x01corrupted-tail-bytes").unwrap();
        f.flush().unwrap();
    }

    // 仍能读出前两版，且继续追加第 3 版会自动修复截断残帧。
    assert_eq!(list_frames(&path).unwrap().len(), 2);
    assert_eq!(reconstruct_version(&path, 1).unwrap(), v1);
    assert_eq!(reconstruct_version(&path, 2).unwrap(), v2);

    let res = append_version(&path, 3, Some(v2), v3).unwrap();
    assert_eq!(res.version, 3);
    assert_eq!(reconstruct_version(&path, 3).unwrap(), v3);

    let _ = std::fs::remove_file(&path);
}

#[test]
fn compact_from_version_rebases_and_keeps_all_surviving_versions_readable() {
    let path = temp_delta_path("compact");
    let mut prev = String::new();
    let mut texts = Vec::new();
    for i in 1..=10u32 {
        let next = format!("{prev}line {i}\n");
        append_version(
            &path,
            u64::from(i),
            if i == 1 { None } else { Some(&prev) },
            &next,
        )
        .unwrap();
        texts.push(next.clone());
        prev = next;
    }

    assert!(compact_from_version(&path, 6).unwrap());
    let metas = list_frames(&path).unwrap();
    assert_eq!(metas.len(), 5);
    assert_eq!(metas[0].version, 6);
    assert!(
        !metas[0].is_delta,
        "first kept version must be rebased to Base"
    );

    for v in 6..=10u32 {
        assert_eq!(
            reconstruct_version(&path, v).unwrap(),
            texts[(v - 1) as usize]
        );
    }
    assert!(reconstruct_version(&path, 5).is_err());

    let _ = std::fs::remove_file(&path);
}
