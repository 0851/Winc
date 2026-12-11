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

    app.run_open_with(&MenuTarget::Tab(text_doc), 1);
    let page = app.editor.tabs()[0].id;
    assert!(app.plugin_page(page).is_some());
    assert!(app.editor.document(text_doc).is_none());
    assert_eq!(app.editor.tab_count(), 2);

    app.run_open_with(&MenuTarget::Tab(page), 0);
    let back = &app.editor.tabs()[0];
    assert_eq!(back.path.as_deref(), Some(file.as_path()));
    assert!(app.plugin_page(page).is_none() && app.editor.tab_count() == 2);

    let back = back.id;
    let gone = ("acme.a".to_owned(), "gone".to_owned());
    app.wait_for_pages(vec![(back, Some(gone))]);
    assert_eq!(app.editor.tabs()[0].id, back);
    delete_for_test(&dir).unwrap();
}
