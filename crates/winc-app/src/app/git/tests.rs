//! 深层查找结果的测试：只在结果仍属于当前这次查找时收下并结束查找。

use super::*;

/// 查找还没有结果时 `poll_git` 不清 `scan_running`：扫描仍在进行，可以继续取消和等待。
#[test]
fn polling_without_a_result_keeps_the_running_scan() {
    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );
    app.git.scan_running = Some(Cancel::default());
    app.git_take_scan();
    assert!(app.git_scanning());
}

/// 重新查找后，旧任务的结果按代数丢弃，既不加入仓库，也不清掉当前查找的 `scan_running`。
#[test]
fn stale_scan_results_are_discarded_without_ending_the_current_scan() {
    let dir = std::env::temp_dir().join(format!("winc-git-scan-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dir = winc_config::files::canonicalize(&dir).unwrap();
    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );
    app.config.git_enabled = Some(true);
    app.editor.open_folder(&dir).unwrap();
    app.git.scan_serial = 2;
    app.git.scan_running = Some(Cancel::default());
    let repo = dir.join("repo");
    *app.git
        .scanned
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some(ScannedRepositories {
        dir: dir.clone(),
        serial: 1,
        session: app.session_key(),
        found: vec![repo.clone()],
        missing: Vec::new(),
    });
    app.git_take_scan();
    assert!(app.git_scanning());
    assert!(app.git.repositories.is_empty());

    // 当前这次查找的结果现场已不符：结束这次查找，也不加入仓库。
    *app.git
        .scanned
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some(ScannedRepositories {
        dir: dir.clone(),
        serial: 2,
        session: Some(PathBuf::from("/elsewhere")),
        found: vec![repo],
        missing: Vec::new(),
    });
    app.git_take_scan();
    assert!(!app.git_scanning());
    assert!(app.git.repositories.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

/// 手动添加的仓库在后台查找时核对后加入列表；重新开始查找会取消上一次查找。
#[test]
fn a_new_scan_cancels_the_previous_one_and_adopts_manual_repositories() {
    let dir = std::env::temp_dir().join(format!("winc-git-scan-added-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dir = winc_config::files::canonicalize(&dir).unwrap();
    // 只要 `.git/HEAD` 是文件就算仓库（见 `winc_editor::git::is_repository`）。
    let added = dir.join("manual");
    std::fs::create_dir_all(added.join(".git")).unwrap();
    std::fs::write(added.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();

    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );
    app.config.git_enabled = Some(true);
    app.editor.open_folder(&dir).unwrap();
    app.git.edits.added.push(added.clone());
    let previous = Cancel::default();
    app.git.scan_running = Some(previous.clone());
    app.git_scan_repositories();
    assert!(previous.is_cancelled(), "重新开始查找应取消上一次查找");
    assert!(app.git.repositories.contains(&added));
    let _ = std::fs::remove_dir_all(&dir);
}

/// 查找结束前又报告了变化、而当前仓库已经消失时，查找结束后重新开始查找。
#[test]
fn a_scan_requested_while_dirty_restarts_when_the_repository_is_gone() {
    let dir = std::env::temp_dir().join(format!("winc-git-scan-again-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dir = winc_config::files::canonicalize(&dir).unwrap();

    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );
    app.config.git_enabled = Some(true);
    app.editor.open_folder(&dir).unwrap();
    // 当前没有仓库；查找进行期间又收到一次请求，应在收下这次扫描后重启。
    app.git.scan_serial = 1;
    app.git.scan_running = Some(Cancel::default());
    app.git_find_first();
    assert_eq!(app.git.scan_again, Some(true));
    *app.git
        .scanned
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some(ScannedRepositories {
        dir: dir.clone(),
        serial: 1,
        session: app.session_key(),
        found: Vec::new(),
        missing: Vec::new(),
    });
    app.git_take_scan();
    assert!(app.git.scan_serial > 1, "查找结束后应重新开始一次查找");
    assert!(app.git.root.is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

/// 打开仓库日志时当前分支还在读取：先记下等分支的标签；分支还没读到再打开仍在等，
/// 不再等分支后再打开时唤醒它，按默认分支开始读取。
#[test]
fn a_repository_log_opened_while_branches_load_waits_for_them() {
    let dir = std::env::temp_dir().join(format!("winc-git-log-wait-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join(".git")).unwrap();
    std::fs::write(dir.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    let dir = winc_config::files::canonicalize(&dir).unwrap();

    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );
    app.config.git_enabled = Some(true);
    app.editor.open_folder(&dir).unwrap();
    app.git.root = Some(dir.clone());
    // 模拟刚切换仓库：分支还没读到，仓库状态也还没读回。
    app.git.branches.clear();
    app.git.status = None;
    app.git.refs_wanted = true;
    app.git.running = Some(Cancel::default());

    app.git_show_log();
    let id = app.log_doc().expect("应打开日志标签").id;
    assert!(app.git.log.loading(id, app.log_view().unwrap()));

    // 分支还没读到：再次显示已有的日志标签仍在等。
    app.git_show_log();
    assert!(app.git.log.loading(id, app.log_view().unwrap()));

    // 分支读到了（不再等待）：再次显示时唤醒这个标签，按默认分支开始读取。
    app.git.running = None;
    app.git_show_log();
    assert!(!app.git.log.loading(id, app.log_view().unwrap()));

    let _ = std::fs::remove_dir_all(&dir);
}
