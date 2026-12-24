//! 项目文件的测试：打开项目、目录变化写回、另存为、从会话按项目文件恢复、无效的文件。

use super::*;
use crate::app::input::context_menu::{MenuCommand, MenuEntry, MenuTarget};
#[cfg(all(test, unix))]
use winc_pty::protocol::ToHelper;

/// 规范化后的目录 `dir`。
fn canonical(dir: PathBuf) -> PathBuf {
    winc_config::files::canonicalize(&dir).unwrap()
}

/// 项目菜单中列出的命令。
fn project_menu(app: &mut App) -> Vec<MenuCommand> {
    app.open_context_menu(MenuTarget::Project, (10.0, 10.0));
    let menu = app.overlays.context_menu.take().unwrap();
    (menu.entries.into_iter())
        .filter_map(|entry| match entry {
            MenuEntry::Item(command, _) => Some(command),
            _ => None,
        })
        .collect()
}

/// 打开项目文件：第一个目录是打开的目录，其余为附加的目录，窗口用项目文件的名字；之后增减目录
/// 写回项目文件，注释、其他内容和显示名保留。
#[test]
fn a_project_file_opens_its_folders_and_records_changes() {
    let main = canonical(sample_folder("project-main"));
    let docs = canonical(sample_folder("project-docs"));
    let extra = canonical(sample_folder("project-extra"));
    let file = main.join("team.winc-project");
    let text = "{\n    // 团队项目\n    \"folders\": [\n        { \"path\": \".\" },\n        { \"path\": \"../project-docs\", \"name\": \"文档\" }\n    ],\n    \"settings\": {}\n}\n";
    std::fs::write(&file, text).unwrap();

    let mut app = blank_app(false);
    app.open_from_outside(&file);
    assert_eq!(app.editor.root(), Some(main.as_path()));
    assert_eq!(app.extra_folders(), std::slice::from_ref(&docs));
    let workspace = app.editor.workspace.as_ref().unwrap();
    assert_eq!(workspace.project(), Some(file.as_path()));
    assert_eq!(workspace.name, "team");
    let top: Vec<_> = workspace
        .rows()
        .iter()
        .filter(|row| row.depth == 0)
        .map(|row| row.name.as_str())
        .collect();
    assert_eq!(top, ["project-main", "文档"]);
    assert!(
        app.editor
            .documents
            .iter()
            .all(|doc| doc.path.as_deref() != Some(&file))
    );

    // 项目的默认名称取自项目文件，也可以起名或另存为。
    let menu = project_menu(&mut app);
    assert!(menu.contains(&MenuCommand::SaveProjectAs));
    // 窗口内打开（文件树、快速打开）时作为文本编辑。
    app.open_path(&file);
    let active = app.editor.active().and_then(|doc| doc.path.clone());
    assert_eq!(active.as_deref(), Some(file.as_path()));
    assert!(menu.contains(&MenuCommand::RenameGroup));

    app.add_folder(&extra);
    let saved = std::fs::read_to_string(&file).unwrap();
    assert!(saved.starts_with("{\n    // 团队项目\n"), "{saved}");
    assert!(
        saved.contains("{ \"path\": \"../project-docs\", \"name\": \"文档\" },"),
        "{saved}"
    );
    assert!(
        saved.contains("{ \"path\": \"../project-extra\" }\n    ],\n    \"settings\": {}"),
        "{saved}"
    );
    // 现场和最近列表按项目文件记。
    let session = app.state.session_for(&file).unwrap();
    assert_eq!(session.project.as_deref(), Some(file.as_path()));
    assert_eq!(app.state.recent.first(), Some(&file));

    // 拖动附加顶层目录可重排顺序并写回项目文件，主目录位置与磁盘路径不变。
    let extra_row = app
        .editor
        .workspace
        .as_ref()
        .unwrap()
        .row_of(&extra)
        .unwrap();
    let docs_row = app
        .editor
        .workspace
        .as_ref()
        .unwrap()
        .row_of(&docs)
        .unwrap();
    let tree = app.layout.tree;
    let from_y = tree.y + (extra_row as f32 + 0.5) * winc_theme::TREE_ROW;
    let to_y = tree.y + (docs_row as f32 + 0.1) * winc_theme::TREE_ROW;
    let x = tree.x + 24.0;
    app.panels.tree.drag = Some(crate::app::TreeDrag::new(
        app.editor.workspace.as_ref().unwrap(),
        extra_row,
        (x, from_y),
    ));
    app.drag_tree_item(x, to_y);
    assert!(app.tree_dragging().unwrap().folder_insert.is_some());
    assert_eq!(app.tree_dragging().unwrap().target, None);
    app.release_tree_item();
    assert_eq!(app.editor.root(), Some(main.as_path()));
    assert_eq!(app.extra_folders(), [extra.clone(), docs.clone()]);
    let reordered = winc_config::read_project(&file).unwrap();
    let paths: Vec<_> = reordered
        .iter()
        .map(|f| winc_config::files::canonicalize(&f.path).unwrap())
        .collect();
    assert_eq!(paths, [main.clone(), extra.clone(), docs.clone()]);
    assert_eq!(reordered[2].name.as_deref(), Some("文档"));
    assert!(docs.is_dir() && extra.is_dir());

    // 移除到只剩打开的目录：名字仍是项目的。
    app.remove_folder(&docs);
    app.remove_folder(&extra);
    assert_eq!(app.editor.workspace.as_ref().unwrap().name, "team");
    let folders = winc_config::read_project(&file).unwrap();
    assert_eq!(folders.len(), 1);
    let _ = std::fs::remove_dir_all(&main);
    let _ = std::fs::remove_dir_all(&docs);
    let _ = std::fs::remove_dir_all(&extra);
}

/// 项目文件中第一项（打开的目录）配置了显示名：文件树顶层按名字显示，写回与另存为保留名字。
#[test]
fn the_first_project_folder_uses_its_configured_name() {
    let main = canonical(sample_folder("project-root-name-main"));
    let docs = canonical(sample_folder("project-root-name-docs"));
    let extra = canonical(sample_folder("project-root-name-extra"));
    let file = main.join("team.winc-project");
    let text = "{\n    \"folders\": [\n        { \"path\": \".\", \"name\": \"主目录\" },\n        { \"path\": \"../project-root-name-docs\", \"name\": \"文档\" }\n    ]\n}\n";
    std::fs::write(&file, text).unwrap();
    let mut app = blank_app(false);
    app.open_from_outside(&file);
    let workspace = app.editor.workspace.as_ref().unwrap();
    assert_eq!(workspace.folder_label(&main), Some("主目录"));
    let top: Vec<_> = workspace
        .rows()
        .iter()
        .filter(|row| row.depth == 0)
        .map(|row| row.name.as_str())
        .collect();
    assert_eq!(top, ["主目录", "文档"]);

    // 写回项目文件时保留第一项的名字。
    app.add_folder(&extra);
    let saved = winc_config::read_project(&file).unwrap();
    assert_eq!(saved[0].name.as_deref(), Some("主目录"));

    // 只改第一项的显示名后重新打开：新名字生效。
    let renamed = text.replace("\"主目录\"", "\"核心\"");
    std::fs::write(&file, renamed).unwrap();
    app.open_from_outside(&file);
    let workspace = app.editor.workspace.as_ref().unwrap();
    assert_eq!(workspace.folder_label(&main), Some("核心"));
    let row = workspace.rows().iter().find(|row| row.path == main);
    assert_eq!(row.map(|row| row.name.as_str()), Some("核心"));

    // 另存为保留第一项的显示名。
    app.save_project_as(main.join("copy"));
    let saved = winc_config::read_project(&main.join("copy.winc-project")).unwrap();
    assert_eq!(saved[0].name.as_deref(), Some("核心"));

    for dir in [&main, &docs, &extra] {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// 项目文件中只改了附加目录的显示名：再次打开该项目时更新显示名，目录列表保持不变。
#[test]
fn reopening_a_project_updates_a_renamed_folder() {
    let main = canonical(sample_folder("project-rename-main"));
    let docs = canonical(sample_folder("project-rename-docs"));
    let file = main.join("team.winc-project");
    let text = "{\n    \"folders\": [\n        { \"path\": \".\" },\n        { \"path\": \"../project-rename-docs\", \"name\": \"文档\" }\n    ]\n}\n";
    std::fs::write(&file, text).unwrap();
    let mut app = blank_app(false);
    app.open_from_outside(&file);
    let workspace = app.editor.workspace.as_ref().unwrap();
    assert_eq!(workspace.folder_label(&docs), Some("文档"));

    let renamed = text.replace("\"文档\"", "\"团队文档\"");
    std::fs::write(&file, renamed).unwrap();
    app.open_from_outside(&file);
    let workspace = app.editor.workspace.as_ref().unwrap();
    assert_eq!(workspace.extra_folders(), std::slice::from_ref(&docs));
    assert_eq!(workspace.folder_label(&docs), Some("团队文档"));
    let row = workspace.rows().iter().find(|row| row.path == docs);
    assert_eq!(row.map(|row| row.name.as_str()), Some("团队文档"));
    let saved = winc_config::read_project(&file).unwrap();
    assert_eq!(saved[1].name.as_deref(), Some("团队文档"));

    for dir in [&main, &docs] {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// 另存为新的项目文件时，附加目录的显示名一并写入新文件。
#[test]
fn saving_a_project_as_keeps_folder_names() {
    let main = canonical(sample_folder("project-save-main"));
    let docs = canonical(sample_folder("project-save-docs"));
    let file = main.join("team.winc-project");
    let text = "{\n    \"folders\": [\n        { \"path\": \".\" },\n        { \"path\": \"../project-save-docs\", \"name\": \"文档\" }\n    ]\n}\n";
    std::fs::write(&file, text).unwrap();
    let mut app = blank_app(false);
    app.open_from_outside(&file);
    app.save_project_as(main.join("copy"));
    let saved = winc_config::read_project(&main.join("copy.winc-project")).unwrap();
    assert_eq!(saved.len(), 2);
    assert_eq!(saved[0].name, None);
    assert_eq!(saved[1].name.as_deref(), Some("文档"));
    assert_eq!(
        winc_config::files::canonicalize(&saved[1].path).unwrap(),
        docs
    );

    for dir in [&main, &docs] {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// 项目文件里配置的终端在打开项目时自动新建，标签用配置的名字，工作目录按配置的目录。
///
/// 假的辅助进程是 shell 脚本，只在 Unix 上验证实际发出的启动消息；名称、目录与去重逻辑由
/// 跨平台的队列测试覆盖。
#[cfg(unix)]
#[test]
fn a_project_opens_its_configured_terminals_with_names() {
    let main = canonical(sample_folder("project-term-main"));
    let api = canonical(sample_folder("project-term-api"));
    // 显示名如果被当作相对路径，这个同名目录会成为错误的终端工作目录。
    std::fs::create_dir(main.join("后端")).unwrap();
    let file = main.join("team.winc-project");
    let text = "{\n    \"folders\": [\n        { \"path\": \".\", \"name\": \"前端\" },\n        { \"path\": \"../project-term-api\", \"name\": \"  后端  \" }\n    ],\n    \"terminals\": [\n        { \"name\": \"web\", \"folder\": \"前端\" },\n        { \"name\": \"api\", \"folder\": \"后端\" }\n    ]\n}\n";
    std::fs::write(&file, text).unwrap();

    let mut app = blank_app(false);
    app.config.terminal_enabled = Some(true);
    let log = app.attach_recording_helper(&main);
    app.open_from_outside(&file);
    paint(&mut app);
    assert_eq!(
        app.editor.workspace.as_ref().unwrap().folder_label(&api),
        Some("后端")
    );
    assert!(app.terminal.primary.open);
    assert_eq!(app.terminal.tabs.len(), 2);
    let names: Vec<_> = app
        .terminal
        .tabs
        .iter()
        .map(|tab| tab.label().to_owned())
        .collect();
    assert_eq!(names, ["web", "api"]);
    assert_eq!(app.terminal.active, 0);
    let sent = app.sent_to_helper(&log);
    let cwds: Vec<String> = (sent.iter())
        .filter_map(|message| match message {
            ToHelper::Spawn { cwd, .. } => Some(String::from_utf8_lossy(cwd).into_owned()),
            _ => None,
        })
        .collect();
    assert_eq!(
        cwds,
        [
            main.to_string_lossy().into_owned(),
            api.to_string_lossy().into_owned()
        ]
    );
    for dir in [&main, &api] {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// 终端模块关着时，项目配置的自动终端不新建。
#[test]
fn a_project_does_not_open_terminals_when_the_module_is_off() {
    let main = canonical(sample_folder("project-term-off"));
    let file = main.join("team.winc-project");
    let text = "{\n    \"folders\": [{ \"path\": \".\" }],\n    \"terminals\": [{ \"name\": \"web\", \"path\": \".\" }]\n}\n";
    std::fs::write(&file, text).unwrap();
    let mut app = blank_app(false);
    app.config.terminal_enabled = Some(false);
    app.open_from_outside(&file);
    paint(&mut app);
    assert!(!app.terminal.primary.open);
    assert!(app.terminal.tabs.is_empty());
    let _ = std::fs::remove_dir_all(&main);
}

/// 不依赖假辅助进程：配置的终端按名字和目录进入待建队列，未写名字的用目录名，已排队的不会重复。
#[test]
fn project_terminals_are_queued_with_names_and_directories() {
    let main = canonical(sample_folder("project-term-queue-main"));
    let api = canonical(sample_folder("project-term-queue-api"));
    let file = main.join("team.winc-project");
    let text = "{\n    \"folders\": [\n        { \"path\": \".\", \"name\": \"前端\" },\n        { \"path\": \"../project-term-queue-api\", \"name\": \"后端\" }\n    ],\n    \"terminals\": [\n        { \"name\": \"web\", \"folder\": \"前端\" },\n        { \"name\": \"api\", \"folder\": \"后端\" },\n        { \"folder\": \"后端\" }\n    ]\n}\n";
    std::fs::write(&file, text).unwrap();

    let mut app = blank_app(false);
    app.config.terminal_enabled = Some(true);
    app.open_from_outside(&file);
    let session = app.terminal_session_with_tabs(&[]).unwrap();
    assert_eq!(session.names, ["web", "api", ""]);
    assert_eq!(session.tabs, [main.clone(), api.clone(), api.clone()]);
    // 已排队的同名或同目录终端不会再次进入队列。
    assert!(!app.open_project_terminals());
    let after = app.terminal_session_with_tabs(&[]).unwrap();
    assert_eq!(after.tabs, session.tabs);
    assert_eq!(after.names, session.names);

    for dir in [&main, &api] {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// 其他编辑器的项目文件只读：按其中的目录打开，以文件名为这一组的名字，增减目录不改写原文件；
/// 可以另存为 Winc 的项目文件。
#[test]
fn foreign_project_files_open_read_only() {
    let main = canonical(sample_folder("project-vscode-main"));
    let docs = canonical(sample_folder("project-vscode-docs"));
    let extra = canonical(sample_folder("project-vscode-extra"));
    let file = main.join("team.code-workspace");
    let text = "{\n  // VS Code\n  \"folders\": [{ \"path\": \".\" }, { \"path\": \"../project-vscode-docs\" }],\n  \"settings\": {}\n}\n";
    std::fs::write(&file, text).unwrap();
    let mut app = blank_app(false);
    app.open_from_outside(&file);
    assert_eq!(app.editor.root(), Some(main.as_path()));
    assert_eq!(app.extra_folders(), std::slice::from_ref(&docs));
    let workspace = app.editor.workspace.as_ref().unwrap();
    assert_eq!(workspace.project(), None);
    assert_eq!(workspace.name, "team");

    app.add_folder(&extra);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
    let session = app.state.session_for(&main).unwrap();
    assert_eq!(session.folders, [docs.clone(), extra.clone()]);
    assert_eq!(session.project, None);
    app.save_project_as(main.join("team"));
    let saved = winc_config::read_project(&main.join("team.winc-project")).unwrap();
    assert_eq!(saved.len(), 3);
    for dir in [&main, &docs, &extra] {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// 上次保存的终端现场与项目配置并存：恢复的标签保留，配置里还没有的补开，按名字或工作
/// 目录判断已有的不重复建。
#[test]
fn project_terminals_are_added_on_top_of_restored_terminals() {
    let main = canonical(sample_folder("project-term-merge-main"));
    let api = canonical(sample_folder("project-term-merge-api"));
    let file = main.join("team.winc-project");
    let folders = "{\n    \"folders\": [\n        { \"path\": \".\", \"name\": \"前端\" },\n        { \"path\": \"../project-term-merge-api\", \"name\": \"后端\" }\n    ]\n}\n";
    std::fs::write(&file, folders).unwrap();

    let mut app = blank_app(false);
    app.config.terminal_enabled = Some(true);
    app.open_from_outside(&file);
    assert!(app.terminal.tabs.is_empty());

    let configured = "{\n    \"folders\": [\n        { \"path\": \".\", \"name\": \"前端\" },\n        { \"path\": \"../project-term-merge-api\", \"name\": \"后端\" }\n    ],\n    \"terminals\": [\n        { \"name\": \"web\", \"folder\": \"前端\" },\n        { \"name\": \"api\", \"folder\": \"后端\" },\n        { \"folder\": \"前端\" }\n    ]\n}\n";
    std::fs::write(&file, configured).unwrap();

    // 上次的现场只有一个没写名字的终端，在第一个目录里。
    let session = winc_config::TerminalSession {
        open: true,
        tabs: vec![main.clone()],
        ..Default::default()
    };
    app.switch_terminal(Some(&session));
    let queued = app.terminal_session_with_tabs(&[]).unwrap();
    assert_eq!(queued.names, ["", "web", "api"]);
    assert_eq!(queued.tabs, [main.clone(), main.clone(), api.clone()]);
    // 配置的终端都已开着：再调一次不重复建。
    assert!(!app.open_project_terminals());
    let after = app.terminal_session_with_tabs(&[]).unwrap();
    assert_eq!(after.names, queued.names);
    assert_eq!(after.tabs, queued.tabs);

    for dir in [&main, &api] {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// 现场恢复的标签写了名字时按名字判断：同名终端不重复建，配置里未恢复的照常补开。
#[test]
fn project_terminals_are_not_duplicated_by_name_when_restored() {
    let main = canonical(sample_folder("project-term-named-main"));
    let api = canonical(sample_folder("project-term-named-api"));
    let file = main.join("team.winc-project");
    let folders = "{\n    \"folders\": [\n        { \"path\": \".\", \"name\": \"前端\" },\n        { \"path\": \"../project-term-named-api\", \"name\": \"后端\" }\n    ]\n}\n";
    std::fs::write(&file, folders).unwrap();

    let mut app = blank_app(false);
    app.config.terminal_enabled = Some(true);
    app.open_from_outside(&file);

    let configured = "{\n    \"folders\": [\n        { \"path\": \".\", \"name\": \"前端\" },\n        { \"path\": \"../project-term-named-api\", \"name\": \"后端\" }\n    ],\n    \"terminals\": [\n        { \"name\": \"web\", \"folder\": \"前端\" },\n        { \"name\": \"api\", \"folder\": \"后端\" }\n    ]\n}\n";
    std::fs::write(&file, configured).unwrap();

    // 现场里恢复一个已改名的 web（目录不同也按名字认作同一个）。
    let session = winc_config::TerminalSession {
        open: true,
        tabs: vec![api.clone()],
        names: vec!["web".into()],
        ..Default::default()
    };
    app.switch_terminal(Some(&session));
    let queued = app.terminal_session_with_tabs(&[]).unwrap();
    assert_eq!(queued.names, ["web", "api"]);
    assert_eq!(queued.tabs, [api.clone(), api.clone()]);

    for dir in [&main, &api] {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// 项目文件列出的目录不可用时，打开项目和增减其他目录都不把它从文件中删除。
#[test]
fn unavailable_folders_stay_in_the_project_file() {
    let main = canonical(sample_folder("project-kept-main"));
    let extra = canonical(sample_folder("project-kept-extra"));
    let file = main.join("team.winc-project");
    let gone = "{ \"path\": \"../project-kept-gone\", \"name\": \"web\" }";
    let text = format!("{{\n    \"folders\": [{{ \"path\": \".\" }}, {gone}]\n}}\n");
    std::fs::write(&file, &text).unwrap();

    let mut app = blank_app(false);
    app.open_path(&main);
    app.open_from_outside(&file);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), text);

    app.add_folder(&extra);
    let saved = std::fs::read_to_string(&file).unwrap();
    assert!(saved.contains(gone), "{saved}");
    assert!(saved.contains("project-kept-extra"), "{saved}");
    for dir in [&main, &extra] {
        let _ = std::fs::remove_dir_all(dir);
    }
}
