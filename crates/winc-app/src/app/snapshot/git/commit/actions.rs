//! 改动列表各行行尾的按钮：同一套顺序、目录的回滚，以及其他仓库的行就地操作、不切换仓库。

use super::*;

/// 返回 `git -C repo args` 的标准输出（去掉末尾的换行）。
fn git_output(repo: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim_end().to_owned()
}

/// 放弃已勾选的更改：整个勾上的文件回滚，只勾上一处改动的文件只放弃这一处，没有勾上的文件不动。
#[test]
fn discarding_the_checked_changes_keeps_the_unchecked_ones() {
    let dir = search_folder("git-discard-checked");
    if !long_repo(&dir) {
        return;
    }
    winc_backend::fs::write(dir.join("src/config.rs"), "\n").unwrap();
    let Some((mut app, root)) = open_git_app(&dir, false) else {
        return;
    };
    // 勾选式：关闭默认的暂存区布局。
    app.settings_toggle(Setting::GitStagingArea);
    let file = root.join("src/main.rs");
    app.git_preview_changes(&file);
    paint(&mut app);
    // 勾掉第二处改动（删掉 `value_50`），只放弃第一处（`value_5` 的修改）。
    app.press_diff(DiffTarget::Include(1));

    choose_in_branch_menu(&mut app, MenuCommand::CommitDiscardChecked);
    git_wait(&mut app, |app| !app.git.commit.busy);

    assert_eq!(
        git_output(&root, &["status", "--porcelain"]),
        " M src/main.rs\n?? src/new.rs"
    );
    let disk = std::fs::read_to_string(&file).unwrap();
    assert!(disk.contains("let value_5 = 5;\n") && !disk.contains("value_50"));
    // 留下的只有勾掉的那处改动：文件不再勾上。
    let status = app.git.status.clone().unwrap();
    let entry = status.entries.iter().find(|e| e.path == file).unwrap();
    assert_eq!(app.git.commit.file_state(entry), None);
    let _ = std::fs::remove_dir_all(&root);
}

/// 提交视图里文件的右键菜单列出文件历史与比较入口；执行「显示文件历史」打开只含该文件提交
/// 的历史视图（不会切到别的文件的日志）。
#[test]
fn commit_file_menu_offers_file_history_and_compare() {
    use crate::app::input::context_menu::MenuTarget;
    let Some((mut app, root)) = git_app("git-commit-file-history", false) else {
        return;
    };
    // 文件历史默认关闭：在设置中开启后菜单里的「文件历史」才打开面板。
    app.settings_toggle(Setting::GitFileHistory);
    let file = root.join("src/main.rs");
    app.run_action(Action::ShowCommit);
    paint(&mut app);
    app.open_context_menu(
        MenuTarget::CommitFile(root.clone(), vec![file.clone()]),
        (0.0, 0.0),
    );
    let commands = menu_commands(&app);
    assert!(
        commands
            .iter()
            .any(|(c, on)| *c == MenuCommand::FileHistory && *on)
    );
    assert!(
        commands
            .iter()
            .any(|(c, on)| *c == MenuCommand::CompareWithPrevious && *on)
    );
    assert!(
        commands
            .iter()
            .any(|(c, on)| *c == MenuCommand::CompareWithBranch && *on)
    );

    app.run_menu_command(MenuCommand::FileHistory);
    // 文件历史显示在 Git 侧栏的提交视图里，不打开日志标签。
    assert_eq!(app.panels.sidebar.view, winc_layout::SidebarView::Commit);
    assert_eq!(
        app.history_mode(crate::app::HistorySlot::File),
        Some(&crate::app::HistoryMode::File(file.clone()))
    );
    assert!(app.log_view().is_none());
    let slot = crate::app::HistorySlot::File;
    history_wait(&mut app, |app| {
        app.git
            .commit
            .histories
            .get(slot)
            .recent
            .as_ref()
            .is_some_and(|r| !r.commits.is_empty())
    });
    let recent = app.git.commit.histories.get(slot).recent.as_ref().unwrap();
    let subjects: Vec<&str> = recent.commits.iter().map(|c| c.subject.as_str()).collect();
    assert_eq!(subjects, ["first"]);
    assert!(recent.graph.is_empty());
    let _ = std::fs::remove_dir_all(&root);
}

/// 勾选式下，取消勾选的文件整体回滚到 HEAD 后，再次修改该文件时勾选状态恢复默认（已勾选）。
#[test]
fn rolling_back_to_head_resets_unchecked_file_state() {
    use crate::app::git::commit::RollbackTo;

    let Some((mut app, root)) = git_app("git-rollback-resets-check", false) else {
        return;
    };
    app.settings_toggle(Setting::GitStagingArea);
    app.run_action(Action::ShowCommit);
    paint(&mut app);
    let file = root.join("src/main.rs");
    let index = app
        .git
        .status
        .as_ref()
        .unwrap()
        .entries
        .iter()
        .position(|e| e.path == file)
        .unwrap();
    app.press_commit(CommitTarget::Check(index));
    let entry = &app.git.status.as_ref().unwrap().entries[index];
    assert_eq!(app.git.commit.file_state(entry), None);

    app.git_rollback(vec![file.clone()], RollbackTo::Head);
    git_wait(&mut app, |app| !app.git.commit.busy);

    let mut content = std::fs::read_to_string(&file).unwrap();
    content.push_str("\n// edited again\n");
    std::fs::write(&file, content).unwrap();
    app.git_refresh();

    let entry = app
        .git
        .status
        .as_ref()
        .unwrap()
        .entries
        .iter()
        .find(|e| e.path == file)
        .unwrap();
    assert_eq!(app.git.commit.file_state(entry), Some(true));
    let _ = std::fs::remove_dir_all(&root);
}
