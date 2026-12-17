//! 官方索引的身份、来源和版本约束。

use super::*;

#[test]
fn index_accepts_empty_and_multi_plugin_repositories() {
    assert!(
        parse_index(br#"{"schemaVersion":1,"plugins":[]}"#)
            .unwrap()
            .entries
            .is_empty()
    );
    let entries = parse_index(SAMPLE.as_bytes()).unwrap().entries;
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].description(Locale::ZhCn), "Zig 工具");
    assert_eq!(entries[0].name(Locale::ZhCn), "Zig Tools");
}

#[test]
fn index_rejects_ambiguous_identity_and_invalid_pins() {
    for (old, new) in [
        (r#""schemaVersion": 1"#, r#""schemaVersion": 2"#),
        ("nord.nord", "acme.zig"),
        ("nord.nord", "nord"),
        ("plugins/zig", "plugins/../zig"),
        ("plugins/zig", "plugins/aux"),
        ("plugins/zig", "plugins/LPT².css"),
        ("acme.zig", "con.tools"),
        ("codeload.github.com", "invalid.example"),
        ("/zip/aaa", "/zip/bbb"),
        ("acme.zig", "winc.zig"),
        ("bbbbbbbb", "bad"),
    ] {
        assert!(
            parse_index(SAMPLE.replacen(old, new, 1).as_bytes()).is_err(),
            "{old}"
        );
    }
}

#[test]
fn index_requires_a_sorted_unique_revocation_list_and_valid_replacement() {
    let lower = "c".repeat(40);
    let higher = "d".repeat(40);
    for first in [&lower, &higher] {
        let body = SAMPLE.replacen(
            r#""status": "active""#,
            &format!(r#""status":"active","blockedCommits":["{first}","{lower}"]"#),
            1,
        );
        assert!(parse_index(body.as_bytes()).is_err());
    }

    let deprecated = SAMPLE.replacen(
        r#""status": "active""#,
        r#""status": "deprecated","replacement":"missing.plugin""#,
        1,
    );
    assert!(parse_index(deprecated.as_bytes()).is_err());
}

#[test]
fn same_version_migration_requires_the_original_owner_and_a_new_commit() {
    let entry = parse_index(SAMPLE.as_bytes()).unwrap().entries.remove(0);
    let mut source = winc_config::PluginSource {
        url: entry.url(),
        commit: "c".repeat(40),
        registry: Some(Box::new(RegistrySource {
            identity: Some(entry.identity),
            ..Default::default()
        })),
        path: Some("plugins/old".into()),
    };
    assert!(entry.newer_than(&entry.version, &source));
    assert!(!entry.newer_than("2.0.0", &source));
    source.registry.as_mut().unwrap().identity = Some((entry.identity.0 + 1, entry.identity.1));
    assert!(!entry.newer_than(&entry.version, &source));
    assert!(entry.newer_than("0.9.0", &source));
    source.commit = entry.commit.clone();
    assert!(!entry.newer_than("0.9.0", &source));
}
