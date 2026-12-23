//! 附加目录的测试：添加和移除、文件树的顶层行、菜单、相对路径、随会话恢复。

use super::*;

/// 回归：不带参数启动时恢复上次打开的目录，现场中附加的目录同样加回来；退出时记下的现场仍有这些
/// 目录，不会在下一次启动后丢失。
#[test]
fn added_folders_come_back_when_the_last_folder_is_restored_at_launch() {
    let main = sample_folder("folders-launch-main");
    let other = sample_folder("folders-launch-other");
    let (main, other) = (
        winc_config::files::canonicalize(&main).unwrap(),
        winc_config::files::canonicalize(&other).unwrap(),
    );
    let mut state = winc_config::State::default();
    state.set_session(winc_config::Session {
        folder: main.clone(),
        folders: vec![other.clone()],
        ..winc_config::Session::default()
    });
    state.last = Some(main.clone());

    // 与启动时相同：事件循环建立之前打开目录、恢复标签，再建窗口的 `App`。
    let mut editor = Editor::default();
    let session = state.last_session().unwrap();
    assert!(crate::open_session_folder(&mut editor, session));
    crate::app::restore_at_launch(&mut editor, Some(session), None);
    let mut app = App::for_test(editor, Config::default());
    app.state = state;
    app.restore_launch_group();
    assert_eq!(app.editor.root(), Some(main.as_path()));
    assert_eq!(app.extra_folders(), std::slice::from_ref(&other));

    app.remember_session();
    let saved = app.state.session_for(&main).unwrap();
    assert_eq!(saved.folders, std::slice::from_ref(&other));

    let _ = std::fs::remove_dir_all(&main);
    let _ = std::fs::remove_dir_all(&other);
}

/// 仓库名按所在目录的项目配置名显示：根目录、附加目录本身和其中的子目录都适用。
#[test]
fn repositories_in_extra_folders_use_the_configured_folder_name() {
    let main = winc_config::files::canonicalize(sample_folder("folders-name-main")).unwrap();
    let docs = winc_config::files::canonicalize(sample_folder("folders-name-docs")).unwrap();
    let plain = winc_config::files::canonicalize(sample_folder("folders-name-plain")).unwrap();
    let file = main.join("team.winc-project");
    let text = "{\n    \"folders\": [\n        { \"path\": \".\", \"name\": \"主仓库\" },\n        { \"path\": \"../folders-name-docs\", \"name\": \"文档\" },\n        { \"path\": \"../folders-name-plain\" }\n    ]\n}\n";
    std::fs::write(&file, text).unwrap();
    let mut app = blank_app(false);
    app.open_from_outside(&file);
    app.git.repositories = vec![
        main.clone(),
        main.join("inner"),
        docs.clone(),
        docs.join("app"),
        plain.clone(),
        plain.join("app"),
    ];
    assert_eq!(app.git_repository_name(0), "主仓库");
    assert_eq!(app.git_repository_name(1), "inner");
    assert_eq!(app.git_repository_name(2), "文档");
    assert_eq!(app.git_repository_name(3), "文档/app");
    assert_eq!(app.git_repository_name(4), "folders-name-plain");
    assert_eq!(app.git_repository_name(5), "folders-name-plain/app");

    for dir in [&main, &docs, &plain] {
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[test]
fn a_relative_folder_restores_its_session_only_when_opened_alone() {
    use crate::cli::{Args, Diff, Target};

    let mut args = Args {
        targets: vec![Target::path(".".into())],
        ..Default::default()
    };
    let mut editor = Editor::default();
    crate::open_targets(&mut editor, &args);
    let folder = editor.root().unwrap().to_owned();
    let mut state = winc_config::State::default();
    state.set_session(winc_config::Session {
        folder: folder.clone(),
        ..Default::default()
    });
    assert_eq!(crate::launch_home(&state, &args), Some(folder.clone()));
    args.targets[0].path = folder;
    args.diffs.push(Diff {
        left: "a".into(),
        right: "b".into(),
    });
    assert!(crate::launch_home(&state, &args).is_none());
}
