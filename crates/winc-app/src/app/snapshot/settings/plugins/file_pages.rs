//! 插件的文件页面：由页面打开的文件、页面标签的编号和文件，以及「打开方式」的原位互换。

use super::*;
use crate::app::input::context_menu::MenuTarget;
use crate::app::plugins::pages::PageState;

fn text(value: &str) -> Json {
    Json::String(value.into())
}

/// 返回插件发给 Winc 的通知 `method` 的正文。
fn notification(method: &str, params: Json) -> String {
    let message = Json::object([
        ("jsonrpc", text("2.0")),
        ("method", text(method)),
        ("params", params),
    ]);
    message.compact()
}

/// 打开插件可用的窗口，登记插件 `acme.a` 已启动，页面 `outline` 打开 `*.py`，并写入 `tool.py`。
fn app_with_file_page(dir: &Path) -> App {
    winc_backend::fs::write(dir.join("tool.py"), b"def main():\n    pass\n").unwrap();
    let mut app = app_with(dir, false);
    app.config.plugins_enabled = Some(true);
    app.receive_plugins(Some(Arc::new(PluginCatalog::load(
        dir.join("plugins"),
        &[],
        || true,
    ))));
    app.code_fake_start("acme.a", "python3 main.py");
    app.code_fake_file_page("acme.a", "outline", &["*.py"]);
    app
}

/// 符合 `opens` 的文件在页面标签中打开，`winc/pageOpened` 带标签编号和文件路径，再次打开时
/// 切换到同一个标签。`winc/render` 只改所指的标签。带 `view: "text"` 的 `winc/openFile` 在文本
/// 编辑器中打开同一个文件，不符合的文件照常在文本编辑器中打开。
#[test]
fn a_matching_file_opens_in_its_page_and_text_view_opens_the_editor() {
    let dir = sample_folder("settings-plugin-file-page-open");
    let mut app = app_with_file_page(&dir);
    let file = dir.join("tool.py");
    app.open_path(&file);
    let doc = app.editor.active().unwrap().id;
    let page = app.plugin_page(doc).unwrap();
    assert_eq!(
        page.file.as_deref(),
        Some(app.editor.document_path(&file).as_path())
    );
    assert_eq!(
        app.editor.active().unwrap().title.as_deref(),
        Some("tool.py")
    );
    let tabs = app.editor.tab_count();
    app.open_path(&file);
    assert_eq!(
        (app.editor.tab_count(), app.editor.active().unwrap().id),
        (tabs, doc)
    );

    // 测试中没有事件循环，进程不能启动，这里直接取页面的 `winc/pageOpened`。
    app.code_fake_sent("acme.a");
    app.code_page_reopened(doc);
    let sent = app.code_fake_sent("acme.a");
    let opened = Json::parse(&sent[0]).unwrap();
    assert_eq!(opened.get("method"), Some(&text("winc/pageOpened")));
    let params = opened.get("params").unwrap();
    assert_eq!(params.get("tab"), Some(&Json::Number(doc.0 as f64)));
    assert_eq!(params.get("path"), Some(&text(&file.to_string_lossy())));
    assert_eq!(params.get("remote"), Some(&Json::Null));

    let nodes = Json::Array(vec![Json::object([
        ("type", text("text")),
        ("text", text("x")),
    ])]);
    let other = Json::Number((doc.0 + 1) as f64);
    let render = |tab: Json| {
        Json::object([
            ("page", text("outline")),
            ("tab", tab),
            ("nodes", nodes.clone()),
        ])
    };
    app.code_message("acme.a", &notification("winc/render", render(other)));
    assert!(!matches!(
        app.plugin_page(doc).unwrap().state,
        PageState::Ready(_)
    ));
    let tab = Json::Number(doc.0 as f64);
    app.code_message("acme.a", &notification("winc/render", render(tab)));
    assert!(matches!(
        app.plugin_page(doc).unwrap().state,
        PageState::Ready(_)
    ));

    let params = Json::object([
        ("path", text(&file.to_string_lossy())),
        ("view", text("text")),
    ]);
    app.code_message("acme.a", &notification("winc/openFile", params));
    let active = app.editor.active().unwrap();
    assert!(active.id != doc && active.path.as_deref() == Some(file.as_path()));

    app.open_path(&dir.join("short.rs"));
    assert!(app.plugin_page(app.editor.active().unwrap().id).is_none());
    delete_for_test(&dir).unwrap();
}

fn editable(app: &mut App, dir: &Path) -> winc_editor::DocumentId {
    app.open_path(&dir.join("tool.py"));
    let id = app.editor.active().unwrap().id;
    let tab = Json::Number(id.0 as f64);
    app.code_message(
        "acme.a",
        &notification(
            "winc/setDirty",
            Json::object([
                ("page", text("outline")),
                ("tab", tab.clone()),
                ("dirty", Json::Bool(false)),
                ("edits", Json::Array(vec![text("body"), text("remove")])),
            ]),
        ),
    );
    let input = Json::object([("type", text("input")), ("id", text("body"))]);
    app.code_message(
        "acme.a",
        &notification(
            "winc/render",
            Json::object([
                ("page", text("outline")),
                ("tab", tab),
                ("nodes", Json::Array(vec![input])),
            ]),
        ),
    );
    app.focus_page_field(id, "body".into());
    app.code_fake_sent("acme.a");
    id
}

/// 放弃普通文档后重新询问新增的页面修改，提示期间再次修改也不能撤销。
#[test]
fn discard_rechecks_new_and_revised_pages() {
    use crate::app::{CloseRequest, SaveChoice};
    let dir = sample_folder("plugin-page-discard");
    let mut app = app_with_file_page(&dir);
    let id = editable(&mut app, &dir);
    app.open_path(&dir.join("short.rs"));
    app.run(Command::Insert("x".into()));
    app.request_close(CloseRequest::CloseFolder);
    assert!(
        !app.closing
            .prompt
            .as_ref()
            .unwrap()
            .dirty
            .iter()
            .any(|d| d.0 == id)
    );
    let dirty = notification(
        "winc/setDirty",
        Json::object([
            ("page", text("outline")),
            ("tab", Json::Number(id.0 as f64)),
            ("dirty", Json::Bool(true)),
        ]),
    );
    for _ in 0..2 {
        app.code_message("acme.a", &dirty);
        app.answer_save_prompt(SaveChoice::Discard);
        assert!(
            matches!(app.closing.prompt.as_ref().unwrap().dirty.as_slice(), [(doc, _)] if *doc == id)
        );
        assert!(!app.page_request_pending(id));
    }
    app.answer_save_prompt(SaveChoice::Discard);
    assert!(app.page_request_pending(id));
    app.code_message("acme.a", &dirty);
    app.code_tick(std::time::Instant::now() + std::time::Duration::from_secs(3));
    assert!(
        matches!(app.closing.prompt.as_ref().unwrap().dirty.as_slice(), [(doc, _)] if *doc == id)
    );
    delete_for_test(&dir).unwrap();
}

/// 停用时保留本地内容，替代进程不能覆盖或保存旧页面。
#[test]
fn disabled_plugin_retains_unsaved_page_without_transferring_ownership() {
    use crate::app::SaveChoice;
    let dir = sample_folder("plugin-page-disable");
    let mut app = app_with_file_page(&dir);
    let id = editable(&mut app, &dir);
    app.edit_field(|field| field.insert("keep"));
    app.code_restart("acme.a");
    app.save_active();
    assert!(app.page_request_pending(id));
    app.config.plugins_enabled = Some(false);
    app.receive_plugins(None);
    app.config.plugins_enabled = Some(true);
    app.code_fake_start("acme.a", "python3 main.py");
    let tab = Json::Number(id.0 as f64);
    app.code_message(
        "acme.a",
        &notification(
            "winc/setDirty",
            Json::object([
                ("page", text("outline")),
                ("tab", tab),
                ("dirty", Json::Bool(false)),
                ("version", Json::Number(12.0)),
            ]),
        ),
    );
    app.code_message(
        "acme.a",
        &notification(
            "winc/render",
            Json::object([("page", text("outline")), ("nodes", Json::Array(vec![]))]),
        ),
    );
    app.save_active();
    assert!(!app.page_request_pending(id));
    assert!(app.editor.document(id).unwrap().is_dirty());
    assert_eq!(app.plugin_page(id).unwrap().inputs[0].field.text(), "keep");
    app.close_tabs(vec![id]);
    app.answer_save_prompt(SaveChoice::Discard);
    assert!(app.editor.document(id).is_none());
    delete_for_test(&dir).unwrap();
}

/// 「打开方式」把文本标签换成页面标签、再换回文本标签，标签都留在原位置。恢复的现场中要换成
/// 已不存在的页面的标签留作文本标签。
#[test]
fn open_with_swaps_in_place_and_a_missing_page_keeps_the_text_tab() {
    let dir = sample_folder("settings-plugin-file-page-swap");
    let mut app = app_with_file_page(&dir);
    let file = dir.join("tool.py");
    app.open_text_path(&file);
    app.open_path(&dir.join("short.rs"));
    let text_doc = app.editor.tabs()[0].id;
    assert_eq!(app.editor.tabs()[0].path.as_deref(), Some(file.as_path()));

    let mut back = text_doc;
    for starting in [true, false] {
        if starting {
            app.code_fake_starting("acme.a");
        } else {
            app.code_fake_start("acme.a", "python3 main.py");
        }
        app.run_open_with(&MenuTarget::Tab(back), 1);
        let page = app.editor.tabs()[0].id;
        assert!(app.plugin_page(page).is_some());
        assert!(app.editor.document(back).is_none());
        assert_eq!(app.editor.tab_count(), 2);
        assert!(app.code_fake_page_grant("acme.a", page));

        app.run_open_with(&MenuTarget::Tab(page), 0);
        let tab = &app.editor.tabs()[0];
        assert_eq!(tab.path.as_deref(), Some(file.as_path()));
        assert!(app.plugin_page(page).is_none() && app.editor.tab_count() == 2);
        back = tab.id;
    }
    let gone = ("acme.a".to_owned(), "gone".to_owned());
    app.wait_for_pages(vec![(back, Some(gone))]);
    assert_eq!(app.editor.tabs()[0].id, back);
    delete_for_test(&dir).unwrap();
}
