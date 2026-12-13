//! 诊断的显示：概览标尺上的标记、未使用与弃用的文字样式，以及合并悬停说明和快速修复的
//! 诊断卡片。

use super::interactive::{show_actions, text};
use super::*;

/// 启动以指定模式 `mode` 运行的测试语言服务器，等到当前文档完成接入。
fn start_mode(name: &str, mode: &str) -> (App, PathBuf, PathBuf) {
    let (mut app, dir, key, trace) = server_app(name, false);
    let uri = key.args[0].to_string_lossy();
    let program = key.program.display();
    let command = format!("\"{program}\" \"{uri}\" \"{}\" {mode}", trace.display());
    app.config
        .lsp_commands
        .insert("rust".into(), vec![command.into()]);
    app.config.lsp_auto_start = Some(true);
    app.forget_lsp_probes();
    let id = app.editor.active().unwrap().id;
    app.probe_lsp(id, false);
    wait_for(&mut app, |app| app.editor.active().unwrap().lsp_attached());
    (app, dir, trace)
}

/// 返回当前文档的诊断范围和说明。
fn pulled(app: &App) -> Vec<(std::ops::Range<usize>, String)> {
    let doc = app.editor.active().unwrap();
    let items = doc.lsp_diagnostics(0..usize::MAX);
    items
        .map(|(range, item)| (range, item.message.clone()))
        .collect()
}

/// 不接收文档改动通知的服务器（`SyncKind::None`）在保存后发布携带自增版本号的诊断应正常显示，
/// 文档未修改时其工作区编辑可正常应用，存在未保存修改时拒绝应用。
#[test]
fn unsynced_servers_publish_diagnostics_and_apply_saved_edits() {
    let (mut app, dir, trace) = start_mode("lsp-nosync", "nosync");
    let id = app.editor.active().unwrap().id;
    app.lsp_saved(id);
    wait_for(&mut app, |app| {
        pulled(app) == [(3..7, "Saved problem".to_owned())]
    });

    // 文档尚未修改：服务器携带自增版本号的工作区编辑可以正常应用。
    app.jump_to(0, 7, 0);
    paint(&mut app);
    show_actions(&mut app);
    app.run_menu_command(MenuCommand::LspApplyAction(0));
    wait_for(&mut app, |app| text(app).starts_with("fn fixed("));

    // 上述编辑后文档已含未保存修改：不接收改动的服务器再次发来的编辑被拒绝。
    show_actions(&mut app);
    app.run_menu_command(MenuCommand::LspApplyAction(0));
    wait_for(&mut app, |_| {
        std::fs::read_to_string(&trace)
            .unwrap_or_default()
            .contains(r#""applied":false"#)
    });
    assert!(text(&app).starts_with("fn fixed("));
    finish_server_fixture(app, dir);
}
