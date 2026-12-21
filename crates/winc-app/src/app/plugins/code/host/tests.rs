//! 文件页的宿主写入资格和路径迁移。

use super::*;

#[test]
fn pending_write_cannot_replace_a_moved_dirty_page() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let from = root.join("a.csv");
    let to = root.join("b.csv");
    let other = root.join("export.csv");
    fs::create_new(&from, b"original\n").unwrap();
    let mut app = App::for_test(Editor::default(), Config::default());
    app.plugins = Some(Box::default());
    let plugin = "acme.a";
    app.code_fake_start(plugin, "test");
    app.code_fake_file_page(plugin, "grid", &["*.csv"]);
    let (tab, _) = app
        .open_page_tab(plugin, "grid", Some(&from), "grid")
        .unwrap();
    app.page_dirty(plugin, "grid", tab, true, (None, None), None);
    let pending = PageFile::write(&app, plugin, &to, None, Instant::now()).unwrap();
    let unrelated = PageFile::write(&app, plugin, &other, None, Instant::now()).unwrap();
    std::fs::rename(&from, &to).unwrap();
    app.page_files_moved(&from, &to);
    assert_eq!(app.plugin_page_file(tab), Some(to.as_path()));
    let access = fs::FileAccess {
        root: None,
        limit: 1024,
        session: None,
        deadline: Instant::now() + FILE_TIMEOUT,
        cancelled: &|| false,
    };
    assert_eq!(
        pending
            .bytes(&to, Some(b"export\n"), &access)
            .unwrap_err()
            .0,
        CONFLICT
    );
    unrelated.bytes(&other, Some(b"export\n"), &access).unwrap();
    assert!(app.editor.document(tab).unwrap().is_dirty());
    assert_eq!(fs::read(&to).unwrap(), b"original\n");
    assert_eq!(fs::read(&other).unwrap(), b"export\n");
}

#[test]
fn moved_source_revokes_an_issued_save_as() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let from = root.join("a.csv");
    let moved = root.join("renamed.csv");
    let copy = root.join("copy.csv");
    fs::create_new(&from, b"original\n").unwrap();
    let mut app = App::for_test(Editor::default(), Config::default());
    app.plugins = Some(Box::default());
    let plugin = "acme.a";
    app.code_fake_start(plugin, "test");
    app.code_fake_file_page(plugin, "grid", &["*.csv"]);
    let (tab, _) = app
        .open_page_tab(plugin, "grid", Some(&from), "grid")
        .unwrap();
    app.page_dirty(plugin, "grid", tab, true, (None, None), None);
    app.save_page(tab, Some(copy.clone()), None);
    let save = Json::parse(&app.code_fake_sent(plugin).pop().unwrap()).unwrap();
    let token = save
        .get("params")
        .unwrap()
        .get("saveToken")
        .unwrap()
        .as_str()
        .unwrap();
    let pending = PageFile::write(&app, plugin, &copy, Some(token), Instant::now()).unwrap();
    let destination = fs::Destination::rename(&from, moved.clone(), false).unwrap();
    app.renamed_on_disk(&from, &destination);
    assert!(PageFile::write(&app, plugin, &copy, Some(token), Instant::now()).is_err());
    let access = fs::FileAccess {
        root: None,
        limit: 1024,
        session: None,
        deadline: Instant::now() + FILE_TIMEOUT,
        cancelled: &|| false,
    };
    assert!(pending.bytes(&copy, Some(b"saved\n"), &access).is_err());
    app.page_reply(
        plugin,
        save.get("id").unwrap().as_number().unwrap() as u64,
        true,
        Instant::now(),
    );
    assert_eq!(app.plugin_page_file(tab), Some(moved.as_path()));
    assert!(app.editor.document(tab).unwrap().is_dirty());
    assert_eq!(fs::read(moved).unwrap(), b"original\n");
    assert!(!copy.exists());
}

#[test]
fn a_deleted_dirty_page_can_recreate_only_a_missing_file() {
    for (nested, replaced, relocate) in [
        (false, false, false),
        (false, true, false),
        (true, false, false),
        (true, true, false),
        (true, false, true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("work");
        let parent = if nested {
            root.join("nested")
        } else {
            root.clone()
        };
        fs::create_dir_all(&parent).unwrap();
        let file = parent.join("grid.csv");
        fs::create_new(&file, b"old\n").unwrap();
        let mut app = App::for_test(Editor::default(), Config::default());
        app.plugins = Some(Box::default());
        let plugin = "acme.a";
        app.code_fake_start(plugin, "test");
        app.code_fake_file_page(plugin, "grid", &["*.csv"]);
        let (tab, _) = app
            .open_page_tab(plugin, "grid", Some(&file), "grid")
            .unwrap();
        let access = fs::FileAccess {
            root: None,
            limit: 1024,
            session: None,
            deadline: Instant::now() + FILE_TIMEOUT,
            cancelled: &|| false,
        };
        let read = |app: &App| {
            PageFile::read(app, plugin, &file, Some(tab))
                .unwrap()
                .bytes(&file, None, &access)
                .unwrap()
        };
        assert_eq!(read(&app), b"old\n");
        app.page_dirty(plugin, "grid", tab, true, (None, None), None);
        let removed = if nested { &parent } else { &file };
        app.delete_entries(std::slice::from_ref(removed), true);
        assert!(!file.exists());
        assert!(app.editor.document(tab).unwrap().is_dirty());
        if replaced {
            fs::create_dir_all(&parent).unwrap();
            fs::create_new(&file, b"external\n").unwrap();
            assert_eq!(read(&app), b"external\n");
        }
        let file = if relocate {
            let moved = root.with_file_name("moved");
            let destination = fs::Destination::rename(&root, moved.clone(), false).unwrap();
            app.renamed_on_disk(&root, &destination);
            moved.join("nested/grid.csv")
        } else {
            file
        };
        assert_eq!(app.plugin_page_file(tab), Some(file.as_path()));
        app.save_page(tab, None, None);
        let save = Json::parse(&app.code_fake_sent(plugin).pop().unwrap()).unwrap();
        let token = save
            .get("params")
            .unwrap()
            .get("saveToken")
            .unwrap()
            .as_str()
            .unwrap();
        let pending = PageFile::write(&app, plugin, &file, Some(token), Instant::now()).unwrap();
        let result = pending.bytes(&file, Some(b"edited\n"), &access);
        assert_eq!(result.is_err(), replaced);
        let expected: &[u8] = if replaced { b"external\n" } else { b"edited\n" };
        assert_eq!(fs::read(&file).unwrap(), expected);
        app.page_reply(
            plugin,
            save.get("id").unwrap().as_number().unwrap() as u64,
            result.is_ok(),
            Instant::now(),
        );
        assert_eq!(app.editor.document(tab).unwrap().is_dirty(), replaced);
    }
}

#[test]
fn deleting_a_clean_page_closes_it_after_cancelled_save() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().canonicalize().unwrap().join("grid.csv");
    fs::create_new(&file, b"old\n").unwrap();
    let mut app = App::for_test(Editor::default(), Config::default());
    app.plugins = Some(Box::default());
    let plugin = "acme.a";
    app.code_fake_start(plugin, "test");
    app.code_fake_file_page(plugin, "grid", &["*.csv"]);
    let (tab, _) = app
        .open_page_tab(plugin, "grid", Some(&file), "grid")
        .unwrap();
    app.page_dirty(plugin, "grid", tab, false, (None, None), None);
    assert!(!app.editor.document(tab).unwrap().is_dirty());
    app.save_page(tab, None, None);
    assert!(app.page_request_pending(tab));
    app.delete_entries(std::slice::from_ref(&file), true);
    app.code_tick(Instant::now());
    assert!(!file.exists());
    assert!(!app.page_request_pending(tab));
    assert!(app.editor.document(tab).is_none());
}
