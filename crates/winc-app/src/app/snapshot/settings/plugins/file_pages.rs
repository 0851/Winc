//! 插件的文件页面：由页面打开的文件、页面标签的编号和文件，以及「打开方式」的原位互换。

use super::*;
use crate::app::input::context_menu::MenuTarget;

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

#[test]
fn reopening_a_closed_file_page_uses_its_file_path() {
    let dir = sample_folder("restore-closed-plugin-page");
    let mut app = app_with_file_page(&dir);
    let path = dir.join("tool.py");
    app.open_path(&path);
    let closed = app.editor.active().unwrap().id;
    assert_eq!(app.plugin_page_file(closed), Some(path.as_path()));
    app.close_tabs(vec![closed]);
    assert!(app.editor.document(closed).is_none());
    app.reopen_closed();
    let reopened = app
        .editor
        .active()
        .and_then(|doc| app.plugin_page_file(doc.id));
    assert_eq!(reopened, Some(path.as_path()));
    delete_for_test(&dir).unwrap();
}

#[test]
fn reopen_preserves_the_explicit_file_page_provider() {
    let dir = sample_folder("restore-explicit-plugin-page");
    let mut app = app_with_file_page(&dir);
    let path = dir.join("tool.py");
    app.state.set_file_page_default("*.py".into(), None);
    app.open_path(&path);
    let original = app.editor.active().unwrap().id;
    assert!(app.plugin_page(original).is_none());
    app.run_open_with(&MenuTarget::Tab(original), 1);
    let closed = app.editor.active().unwrap().id;
    assert_eq!(app.plugin_page_file(closed), Some(path.as_path()));
    app.close_tabs(vec![closed]);
    app.reopen_closed();
    let reopened = app.editor.active().unwrap().id;
    assert_eq!(app.plugin_page_file(reopened), Some(path.as_path()));

    // 同一文件已在文本标签打开时，重开不会再额外打开一个文件页面标签。
    app.close_tabs(vec![reopened]);
    app.open_text_path(&path);
    let text_tab = app.editor.active().unwrap().id;
    app.open_path(&dir.join("short.rs"));
    app.reopen_closed();
    assert_eq!(app.editor.active().unwrap().id, text_tab);
    assert_eq!(app.editor.tab_count(), 2);
    delete_for_test(&dir).unwrap();
}

#[test]
fn opening_a_new_file_page_auto_saves_the_previous_tab() {
    let dir = sample_folder("first-page-auto-save");
    let mut app = app_with_file_page(&dir);
    let source = dir.join("notes.txt");
    std::fs::write(&source, b"old\n").unwrap();
    app.config.auto_save = Some(winc_config::AutoSave::OnFocusChange);
    app.open_path(&source);
    let id = app.editor.active().unwrap().id;
    app.run(winc_editor::Command::Insert("changed ".into()));
    assert!(app.editor.document(id).unwrap().is_dirty());
    app.open_path(&dir.join("tool.py"));
    assert!(app.plugin_page(app.editor.active().unwrap().id).is_some());
    app.wait_for_saves();
    assert_eq!(std::fs::read(&source).unwrap(), b"changed old\n");
    delete_for_test(&dir).unwrap();
}

#[test]
fn restoring_a_plugin_page_does_not_replace_text_during_composition() {
    use winit::event::Ime;

    let dir = sample_folder("restored-page-during-preedit");
    let mut app = app_with_file_page(&dir);
    app.open_text_path(&dir.join("tool.py"));
    let doc = app.editor.active().unwrap().id;
    assert!(app.plugin_page(doc).is_none());
    assert!(!app.editor.document(doc).unwrap().is_dirty());
    app.on_ime(Ime::Preedit("★".into(), None));
    app.on_ime(Ime::Preedit(String::new(), None));
    app.wait_for_pages([(doc, Some(("acme.a".into(), "outline".into())))]);
    assert!(app.plugin_page(doc).is_none());
    app.on_ime(Ime::Commit("★".into()));
    assert_eq!(
        app.editor
            .document(doc)
            .unwrap()
            .text_range(0, 1)
            .as_deref(),
        Some("★")
    );
    delete_for_test(&dir).unwrap();
}
