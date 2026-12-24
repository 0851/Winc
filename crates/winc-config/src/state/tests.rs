//! [`State`] 的测试：多进程读改写、容错读入、徽章颜色、现场与工具选择的记录。

use super::*;

#[test]
fn several_windows_keep_each_others_changes() {
    let dir = std::env::temp_dir().join(format!("winc-state-merge-{}", std::process::id()));
    let path = dir.join("state.json");
    let (x, y) = (Path::new("/p/x"), Path::new("/p/y"));

    // 模拟两个进程先后读改写同一个文件：第一个记下 X 的现场与书签，第二个打开 Y。
    let (_, ok) = State::update(&path, &State::default(), |s| s.remember(x));
    ok.unwrap();
    let (_, ok) = State::update(&path, &State::default(), |s| {
        s.set_session(Session {
            folder: x.to_path_buf(),
            bookmarks: vec![(x.join("a.rs"), vec![3])],
            ..Session::default()
        });
    });
    ok.unwrap();
    let (_, ok) = State::update(&path, &State::default(), |s| {
        s.remember(y);
        s.last = Some(y.to_path_buf());
    });
    ok.unwrap();

    // 每次写入前重新读取，因此两次修改都保留在文件中。
    let state = State::load_from(&path);
    assert_eq!(state.recent, [y, x]);
    assert_eq!(state.session_for(x).unwrap().bookmarks.len(), 1);
    assert_eq!(state.last.as_deref(), Some(y));
    let _ = std::fs::remove_dir_all(&dir);
}

/// 状态文件读不出来时不写回空状态；内容损坏时留一份副本，在内存中的状态上重建。
#[test]
fn an_unreadable_or_damaged_file_is_not_overwritten_with_an_empty_state() {
    let dir = std::env::temp_dir().join(format!("winc-state-damaged-{}", std::process::id()));
    let path = dir.join("state.json");
    let (x, y) = (Path::new("/p/x"), Path::new("/p/y"));
    let mut current = State::default();
    current.remember(x);

    // 路径上是一个目录：读取失败（不是「不存在」），不写回，返回在内存状态上修改的结果。
    std::fs::create_dir_all(&path).unwrap();
    assert!(State::read(&path).is_err());
    let (state, result) = State::update(&path, &current, |s| s.remember(y));
    assert!(result.is_err());
    assert_eq!(state.recent, [y, x]);
    assert!(path.is_dir());
    std::fs::remove_dir(&path).unwrap();

    // 没有文件、空文件：从空状态开始。
    assert_eq!(State::read(&path).unwrap(), None);
    std::fs::write(&path, "\n").unwrap();
    assert_eq!(State::read(&path).unwrap(), None);

    // 内容损坏：原文件留作副本，写入的是内存中的状态加上这次修改。
    std::fs::write(&path, "{\"recent\": [\"/p/old\"").unwrap();
    let invalid = State::read(&path).unwrap_err();
    assert_eq!(invalid.kind(), std::io::ErrorKind::InvalidData);
    let (state, result) = State::update(&path, &current, |s| s.remember(y));
    result.unwrap();
    assert_eq!(state.recent, [y, x]);
    assert_eq!(State::read(&path).unwrap().unwrap().recent, [y, x]);
    let kept = std::fs::read_to_string(path.with_extension("damaged")).unwrap();
    assert!(kept.contains("/p/old"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn editor_placement_is_optional_and_bad_placement_keeps_the_shells() {
    let parse = |placement: &str| {
        let text = format!(
            r#"{{"session":{{"folder":"/p","files":[],"terminal":{{
            "tabs":["/p","/p/src"],"names":["one","two"],"shells":["/bin/sh","/bin/bash"],
            "groups":[{{"tabs":1,"share":0.5,"editor":{placement}}},{{"tabs":1,"share":1}}]
        }}}}}}"#
        );
        State::parse(&text)
            .session_for(Path::new("/p"))
            .unwrap()
            .terminal
            .clone()
            .unwrap()
    };
    let expected = TerminalEditor {
        pane: 1,
        tab: 2,
        active: false,
    };
    assert_eq!(
        parse(r#"{"pane":1,"tab":2}"#).groups[0].editor,
        Some(expected)
    );
    for bad in [
        r#"{"pane":-1,"tab":0}"#,
        r#"{"pane":1.5,"tab":0}"#,
        r#"{"pane":0,"tab":-1}"#,
        r#"{"pane":0,"tab":0.5}"#,
        r#"{"pane":1e100,"tab":0}"#,
        r#"{"pane":0}"#,
        r#"{"pane":0,"tab":0,"active":"yes"}"#,
        "null",
    ] {
        let terminal = parse(bad);
        assert_eq!(
            terminal.tabs,
            [PathBuf::from("/p"), PathBuf::from("/p/src")]
        );
        assert_eq!(terminal.names, ["one", "two"]);
        assert_eq!(terminal.shells, ["/bin/sh", "/bin/bash"]);
        assert_eq!(terminal.groups.len(), 2);
        assert_eq!(terminal.groups[0].editor, None, "{bad}");
    }
}

#[test]
fn plugin_sources_ignore_invalid_urls_and_commits() {
    let text = r#"{
        "pluginSources": {
            "acme.ok": {
                "url": "https://example.com/plugin.git",
                "commit": "0123456789abcdef0123456789abcdef01234567"
            },
            "acme.cjk": {
                "url": "https://example.com/插件",
                "commit": "0123456789abcdef0123456789abcdef01234567"
            },
            "acme.http": {
                "url": "http://example.com/plugin.git",
                "commit": "0123456789abcdef0123456789abcdef01234567"
            },
            "acme.secret": {
                "url": "https://user:token@example.com/plugin.git",
                "commit": "0123456789abcdef0123456789abcdef01234567"
            },
            "acme.file": {
                "url": "file:///tmp/plugin",
                "commit": "0123456789abcdef0123456789abcdef01234567"
            },
            "acme.badcommit": {
                "url": "https://example.com/plugin.git",
                "commit": "not-a-hash"
            }
        }
    }"#;
    let state = State::parse(text);
    assert_eq!(
        state.plugin_source("acme.ok"),
        Some(&PluginSource {
            registry: None,
            url: "https://example.com/plugin.git".into(),
            commit: "0123456789abcdef0123456789abcdef01234567".into(),
            path: None,
        })
    );
    for id in ["acme.http", "acme.secret", "acme.file", "acme.badcommit"] {
        assert_eq!(state.plugin_source(id), None, "{id}");
    }
    assert!(state.has_plugin_source_url("https://example.com/plugin.git"));
    assert!(state.has_plugin_source_url("https://EXAMPLE.COM/plugin"));
    assert!(state.has_plugin_source_url("https://example.com/plugin.git/"));
    assert!(state.has_plugin_source_url("https://example.com/插件"));
    assert!(state.has_plugin_source_url("https://EXAMPLE.COM/插件.GIT/"));
    assert!(!state.has_plugin_source_url("https://example.com/other.git"));
    assert!(!state.has_plugin_source_url("https://example.com/其他插件"));
    // GitHub 的所有者和仓库名不区分大小写，其他主机的路径区分。
    let source = |url: &str| PluginSource {
        registry: None,
        url: url.into(),
        commit: "0123456789abcdef0123456789abcdef01234567".into(),
        path: None,
    };
    assert!(
        source("https://github.com/Acme/Plugins")
            .same_repository("https://GitHub.com/acme/plugins.git")
    );
    assert!(
        !source("https://example.com/Acme/Plugins")
            .same_repository("https://example.com/acme/plugins")
    );
}

#[test]
fn approved_plugins_round_trip_empty_permissions() {
    let mut state = State::default();
    state.approve_plugin("acme.theme", "1.0.0", &[]);
    let parsed = State::parse(&state.to_json());
    assert_eq!(
        parsed.plugin_grants("acme.theme", "1.0.0", &[]),
        Some(&[][..])
    );
    assert_eq!(parsed.plugin_grants("acme.theme", "1.1.0", &[]), None);
}

/// 版本变化后再次批准时，仍声明的已撤销权限保持撤销，新声明的权限被授予。
#[test]
fn approving_again_keeps_revoked_permissions() {
    use crate::plugin::Permission;
    let (git, make) = (
        Permission::Program("git".into()),
        Permission::Program("make".into()),
    );
    let mut state = State::default();
    let first = std::slice::from_ref(&git);
    state.approve_plugin("acme.cpp", "1.0.0", first);
    state.set_plugin_grant("acme.cpp", "1.0.0", first, &git, false);
    let declared = [git.clone(), make.clone()];
    state.approve_plugin("acme.cpp", "1.1.0", &declared);
    assert_eq!(
        state.plugin_grants("acme.cpp", "1.1.0", &declared),
        Some(&[make][..])
    );
}

#[test]
fn plugin_inputs_round_trip_and_limit_to_fifty_projects() {
    let mut state = State::default();
    let project_a = PathBuf::from("/work/alpha");
    let project_b = PathBuf::from("/work/beta");
    let warn = Json::Array(vec![Json::String("-Wall".into())]);
    state.remember_plugin_inputs(
        Some(&project_a),
        "acme.cpp",
        BTreeMap::from([
            ("output".into(), Json::String("build/main".into())),
            ("jobs".into(), Json::Number(8.0)),
            ("debug".into(), Json::Bool(true)),
            ("warn".into(), warn.clone()),
        ]),
        false,
    );
    state.remember_plugin_inputs(
        None,
        "acme.cpp",
        BTreeMap::from([("target".into(), Json::String("standalone".into()))]),
        false,
    );
    state.remember_plugin_inputs(
        Some(&project_a),
        "acme.cpp",
        BTreeMap::from([("std".into(), Json::String("c++20".into()))]),
        false,
    );

    let parsed = State::parse(&state.to_json());
    let saved_a = parsed.plugin_inputs(Some(&project_a), "acme.cpp").unwrap();
    assert_eq!(
        saved_a.get("output"),
        Some(&Json::String("build/main".into()))
    );
    assert_eq!(saved_a.get("jobs"), Some(&Json::Number(8.0)));
    assert_eq!(saved_a.get("debug"), Some(&Json::Bool(true)));
    assert_eq!(saved_a.get("warn"), Some(&warn));
    assert_eq!(saved_a.get("std"), Some(&Json::String("c++20".into())));
    assert_eq!(
        parsed
            .plugin_inputs(None, "acme.cpp")
            .and_then(|map| map.get("target")),
        Some(&Json::String("standalone".into()))
    );

    // 超过 50 个项目时按最近使用顺序淘汰最旧的项目。
    let mut lru = State::default();
    for i in 0..=MAX_PLUGIN_INPUT_PROJECTS {
        let dir = PathBuf::from(format!("/work/p{i}"));
        lru.remember_plugin_inputs(
            Some(&dir),
            "acme.cpp",
            BTreeMap::from([("target".into(), Json::String(format!("t{i}")))]),
            true,
        );
    }
    let parsed_lru = State::parse(&lru.to_json());
    assert!(
        parsed_lru
            .plugin_inputs(Some(Path::new("/work/p0")), "acme.cpp")
            .is_none()
    );
    assert!(
        parsed_lru
            .plugin_inputs(Some(Path::new("/work/p1")), "acme.cpp")
            .is_some()
    );
    assert!(
        parsed_lru
            .plugin_inputs(
                Some(Path::new(&format!("/work/p{MAX_PLUGIN_INPUT_PROJECTS}"))),
                "acme.cpp"
            )
            .is_some()
    );

    // 重新访问旧项目后再新增项目，被访问的旧项目不会被淘汰。
    lru.touch_plugin_inputs(Some(Path::new("/work/p1")));
    lru.remember_plugin_inputs(
        Some(&project_b),
        "acme.cpp",
        BTreeMap::from([("target".into(), Json::String("beta".into()))]),
        true,
    );
    assert!(
        lru.plugin_inputs(Some(Path::new("/work/p1")), "acme.cpp")
            .is_some()
    );
    assert!(
        lru.plugin_inputs(Some(Path::new("/work/p2")), "acme.cpp")
            .is_none()
    );

    lru.forget_plugin_inputs(Some(&project_b), "acme.cpp");
    assert!(lru.plugin_inputs(Some(&project_b), "acme.cpp").is_none());

    // 空的记住值表示该项目已确认过输入，写回后仍然保留。
    lru.remember_plugin_inputs(Some(&project_b), "acme.cpp", BTreeMap::new(), true);
    let confirmed = State::parse(&lru.to_json());
    assert_eq!(
        confirmed.plugin_inputs(Some(&project_b), "acme.cpp"),
        Some(&BTreeMap::new())
    );

    // 容错读取忽略非法插件标识、非法键和非法值类型。
    let dirty = r#"{
        "pluginInputs": [
            {
                "project": "/work/clean",
                "plugins": {
                    "BadID": { "ok": "x" },
                    "acme.cpp": {
                        "ok": "hello",
                        "1bad": "no",
                        "nested": { "a": 1 },
                        "flag": false,
                        "count": 4
                    }
                }
            },
            "ignored"
        ]
    }"#;
    let tolerant = State::parse(dirty);
    let values = tolerant
        .plugin_inputs(Some(Path::new("/work/clean")), "acme.cpp")
        .unwrap();
    assert_eq!(values.len(), 3);
    assert_eq!(values.get("ok"), Some(&Json::String("hello".into())));
    assert_eq!(values.get("flag"), Some(&Json::Bool(false)));
    assert_eq!(values.get("count"), Some(&Json::Number(4.0)));
}

#[test]
fn favorite_branches_round_trip_per_repository() {
    let mut state = State::default();
    state.favorite_branches.insert(
        PathBuf::from("/work/repo-a"),
        vec![
            (false, "main".to_owned()),
            (true, "origin/release/v1".to_owned()),
        ],
    );
    let parsed = State::parse(&state.to_json());
    assert_eq!(parsed.favorite_branches, state.favorite_branches);
}

#[test]
fn registry_rename_preserves_origin_but_transfer_does_not() {
    let mut a = PluginSource {
        url: "https://github.com/acme/tool".into(),
        commit: "1".repeat(40),
        path: None,
        registry: Some(Box::new(crate::RegistrySource {
            identity: Some((10, 20)),
            ..Default::default()
        })),
    };
    let old = a.clone();
    a.url = "https://github.com/company/tools".into();
    assert!(a.same_origin(&old));
    a.url.clone_from(&old.url);
    a.registry.as_mut().unwrap().identity = Some((30, 20));
    assert!(!a.same_origin(&old));
    a.registry.as_mut().unwrap().identity = Some((10, 21));
    assert!(!a.same_origin(&old));
}

#[test]
fn folder_alias_preserves_saved_python_search_and_bookmark_paths() {
    let mut state = State::parse(
        r#"{"sessions":[{
            "folder":"/real/project",
            "python":"/real/project/.venv/bin/python",
            "files":["/real/project-other/shared.rs"],
            "aux":{
                "tabs":[{"kind":"search"},{"kind":"bookmarks"}],
                "search":{"query":"needle","inDir":true,"dir":"/real/project/src"},
                "bookmarks":"/real/project/main.rs"
            }
        }]}"#,
    );
    let from = Path::new("/real/project");
    let to = Path::new("/linked");
    state.rename_folder(from, to);

    let state = State::parse(&state.to_json());
    assert!(state.session_for(from).is_none());
    let session = state.session_for(to).unwrap();
    assert_eq!(
        session.python.as_deref(),
        Some(Path::new("/linked/.venv/bin/python"))
    );
    assert_eq!(
        session.tabs,
        [Tab::File(PathBuf::from("/real/project-other/shared.rs"))]
    );
    let aux = session.aux.as_ref().unwrap();
    let search = aux.search.as_ref().unwrap();
    assert_eq!(search.dir.as_deref(), Some(Path::new("/linked/src")));
    assert_eq!(search.query, "needle");
    assert_eq!(aux.bookmarks.as_deref(), Some(Path::new("/linked/main.rs")));
}

#[test]
fn pane_session_rejects_fractional_indices() {
    let parse = |leaf| {
        State::parse(&format!(
            r#"{{"sessions":[{{"folder":"/project","files":["/project/a","/project/b"],"panes":{{
                "tree":{{"split":"row","share":0.5,"first":{{"pane":0}},"second":{{"pane":{leaf}}}}},
                "panes":[{{"tabs":[0,1.5,"1",null,-1],"active":0.5}},{{"tabs":[1.0],"active":1}}],
                "focused":1.5
            }}}}]}}"#
        ))
    };
    let folder = Path::new("/project");
    let state = parse("1");
    let panes = state.session_for(folder).unwrap().panes.as_ref().unwrap();
    assert_eq!(
        panes.panes,
        [
            SessionPane {
                tabs: vec![0],
                active: None
            },
            SessionPane {
                tabs: vec![1],
                active: Some(1)
            },
        ]
    );
    assert_eq!(panes.focused, 0);
    let reloaded = State::parse(&state.to_json());
    assert_eq!(
        reloaded.session_for(folder).unwrap().panes.as_ref(),
        Some(panes)
    );
    assert_eq!(parse("1.5").session_for(folder).unwrap().panes, None);
}

#[test]
fn stash_files_tree_roundtrips_in_state_json() {
    let mut state = State::parse("{}");
    assert_eq!(state.stash_files_tree, None);
    assert!(!state.to_json().contains("stashFilesTree"));

    state.stash_files_tree = Some(true);
    let parsed = State::parse(&state.to_json());
    assert_eq!(parsed.stash_files_tree, Some(true));

    state.stash_files_tree = Some(false);
    let parsed = State::parse(&state.to_json());
    assert_eq!(parsed.stash_files_tree, Some(false));

    let invalid = State::parse(r#"{"stashFilesTree":"yes"}"#);
    assert_eq!(invalid.stash_files_tree, None);
}

/// 最近目录与最近文件各有独立上限：目录保留 150 条，文件保留 50 条，新记录在前。
#[test]
fn recent_folders_and_files_keep_separate_limits() {
    assert_eq!((MAX_RECENT, MAX_RECENT_FILES), (150, 50));
    let mut state = State::default();
    let folders: Vec<_> = (0..MAX_RECENT + 25)
        .map(|i| PathBuf::from(format!("/p/{i}")))
        .collect();
    for folder in &folders {
        state.remember(folder);
    }
    assert_eq!(state.recent.len(), MAX_RECENT);
    assert_eq!(state.recent.first(), folders.last());
    assert_eq!(
        state.recent.last(),
        Some(&folders[folders.len() - MAX_RECENT])
    );

    let files: Vec<_> = (0..MAX_RECENT_FILES + 25)
        .map(|i| PathBuf::from(format!("/f/{i}")))
        .collect();
    for (i, file) in files.iter().enumerate() {
        state.remember_file(file, i as u64 + 1);
    }
    assert_eq!(state.recent_files.len(), MAX_RECENT_FILES);
    assert_eq!(state.recent_files.first(), files.last());
    assert_eq!(
        state.recent_files.last(),
        Some(&files[files.len() - MAX_RECENT_FILES])
    );
}

#[test]
fn panel_sizes_and_plugin_sections_round_trip() {
    let mut state = State::default();
    state.panel_sizes = PanelSizes {
        outline: 120.5,
        terminal_height: 200.0,
        terminal_width: 0.0,
        terminal_list: 90.0,
    };
    let section = SessionSection {
        plugin: "acme.notes".into(),
        page: "notes".into(),
    };
    state.section_heights.insert(section.clone(), 80.0);
    state.set_session(Session {
        folder: PathBuf::from("/p"),
        sections: vec![section.clone()],
        ..Session::default()
    });
    let back = State::parse(&state.to_json());
    assert_eq!(back.panel_sizes, state.panel_sizes);
    assert_eq!(back.section_heights.get(&section), Some(&80.0));
    assert_eq!(
        back.session_for(Path::new("/p")).unwrap().sections,
        [section]
    );

    // 默认大小不写入；无效的高度被略去。
    assert!(!State::default().to_json().contains("panelSizes"));
    let invalid = State::parse(
        r#"{"sectionHeights":[{"plugin":"a","page":"b","height":0},
            {"plugin":"a","page":"c","height":-2},
            {"plugin":"a","page":"d","height":10},
            {"plugin":"a","height":10}]}"#,
    );
    assert_eq!(invalid.section_heights.len(), 1);
    assert!(
        invalid
            .section_heights
            .values()
            .all(|height| *height == 10.0)
    );

    // 没有 panelSizes 的旧状态：沿用现场中记下的大小。
    let legacy = State::parse(
        r#"{"sessions":[{"folder":"/p","outlineHeight":66,
            "terminal":{"height":120,"width":300,"listWidth":77},
            "aux":{"height":88,"width":99}}]}"#,
    );
    assert_eq!(
        legacy.panel_sizes,
        PanelSizes {
            outline: 66.0,
            terminal_height: 120.0,
            terminal_width: 300.0,
            terminal_list: 77.0,
        }
    );
}
