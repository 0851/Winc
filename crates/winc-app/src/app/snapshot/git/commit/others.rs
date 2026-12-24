//! 「显示全部仓库」的测试：文件选择和操作不改变当前仓库。

use super::*;
use winc_editor::git::Change;

/// 建一个放着两个仓库 `a`、`b` 的目录并打开，各有一个改过的文件和一个未跟踪的文件。
pub(crate) fn two_repositories(name: &str, dark: bool) -> Option<(App, PathBuf, PathBuf)> {
    let dir = search_folder(name);
    for repo in ["a", "b"] {
        let repo = dir.join(repo);
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/main.rs"), "fn main() { }\n").unwrap();
        if !make_repo(&repo) {
            return None;
        }
    }
    let mut app = app_with(&dir, dark);
    app.config.repository_scan_depth = Some(1);
    app.settings_toggle(Setting::GitModule);
    if git_unusable(&app) {
        return None;
    }
    let dir = app.editor.root().unwrap().to_path_buf();
    Some((app, dir.join("a"), dir.join("b")))
}

/// 勾选式下其他仓库的文件有勾选框，默认不勾；勾上的文件随当前仓库的一起提交，各自提交到所在
/// 的仓库，用同一条提交信息。点勾选框不切换仓库。
#[test]
fn checked_files_of_other_repositories_are_committed_alongside() {
    let Some((mut app, a, b)) = two_repositories("git-commit-other-repositories", false) else {
        return;
    };
    // 勾选式：关闭默认的暂存区布局。
    app.settings_toggle(Setting::GitStagingArea);
    app.run_action(Action::ShowCommit);
    paint(&mut app);
    assert_eq!(app.other_group_state(1, None), None);
    assert_eq!(app.other_checked_count(), 0);
    let subject = |repo: &Path| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["log", "-1", "--format=%s"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    let before = subject(&b);

    // 勾上另一个仓库改过的文件：仓库的勾选框成为部分勾选，当前仓库不变，按钮的文件数加一。
    let hit = |app: &App, t: CommitTarget| app.hits.commit.iter().find(|(_, h)| *h == t).unwrap().0;
    let own = app.commit_scope();
    let check = hit(&app, CommitTarget::OtherCheck(1, 0));
    click(&mut app, (check.x + 8.0, check.y + 8.0));
    assert_eq!(app.git.root.as_ref(), Some(&a));
    assert_eq!(app.other_group_state(1, None), Some(false));
    assert_eq!(app.other_checked_count(), 1);
    assert_ne!(app.commit_scope(), own);
    // 「提交并推送」的确认框写明另外推送哪个仓库。
    assert_eq!(app.other_commit_names(), ["b"]);

    // 仓库标题行的勾选框：全部勾上，再点一次全部取消。
    paint(&mut app);
    let group = hit(&app, CommitTarget::OtherGroupCheck(1));
    click(&mut app, (group.x + 8.0, group.y + 8.0));
    assert_eq!(app.other_group_state(1, None), Some(true));
    click(&mut app, (group.x + 8.0, group.y + 8.0));
    assert_eq!(app.other_group_state(1, None), None);
    app.press_commit(CommitTarget::OtherCheck(1, 0));

    app.git.commit.message.set_text("两个仓库一起提交");
    app.git_commit();
    assert_eq!(subject(&a), "两个仓库一起提交");
    assert_eq!(subject(&b), "两个仓库一起提交");
    assert_ne!(before, subject(&b));
    assert_eq!(app.other_checked_count(), 0);

    // 没勾的文件留在另一个仓库里，没有被提交。
    assert!(b.join("src/new.rs").exists());
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(&b)
        .args(["status", "--porcelain"])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "?? src/new.rs");
    let _ = std::fs::remove_dir_all(a.parent().unwrap());
}

/// 文件树不只标记当前仓库：其他仓库的文件夹和其中有变化的文件也显示状态，移除仓库后标记消失。
#[test]
fn the_tree_marks_changes_in_repositories_other_than_the_current_one() {
    let Some((mut app, a, b)) = two_repositories("git-tree-marks-others", false) else {
        return;
    };
    app.git_refresh();
    app.git_read_summaries();
    app.poll_git();
    assert_eq!(app.git.root.as_ref(), Some(&a));
    assert_eq!(app.git.change_of(&a.join("src")), Some(Change::Modified));
    let untracked = b.join("src/new.rs");
    assert_eq!(app.git.change_of(&untracked), Some(Change::Untracked));
    assert!(app.git.change_of(&b).is_some(), "仓库的文件夹本身也标记");
    assert!(app.git.change_of(&a).is_some(), "当前仓库的文件夹也一样");

    // 即使当前仓库仍在 a，打开 b 中已修改的文件同样能在行号栏显示改动标记。
    app.run_action(Action::ShowCommit);
    app.open_path(&b.join("src/main.rs"));
    let index = app.editor.active.unwrap();
    let id = app.editor.documents[index].id;
    app.update_line_changes(index);
    app.poll_git();
    app.fresh_line_changes();
    assert_eq!(app.git.root.as_ref(), Some(&a));
    assert!(!app.git.changes.hunks(id).is_empty());

    app.remove_repository(&b);
    assert_eq!(app.git.change_of(&untracked), None);
    let _ = std::fs::remove_dir_all(a.parent().unwrap());
}

/// 两个仓库的文件相对路径完全相同，菜单只能暂存被选中仓库的文件。
#[test]
fn staging_a_selection_in_another_repository_keeps_the_current_index() {
    let Some((mut app, a, b)) = two_repositories("git-other-selection", false) else {
        return;
    };
    app.state.commit_all_repositories = Some(true);
    app.git.commit.set_staging(true);
    app.run_action(Action::ShowCommit);
    paint(&mut app);
    let point = |t| {
        let r = app.hits.commit.iter().find(|(_, hit)| *hit == t).unwrap().0;
        (r.x + r.w / 2.0, r.y + r.h / 2.0)
    };
    let current = point(CommitTarget::File(0));
    let first = point(CommitTarget::OtherFile(1, 0));
    let last = point(CommitTarget::OtherFile(1, 1));
    click(&mut app, current);
    app.pointer.modifiers = command_modifiers();
    click(&mut app, first);
    click(&mut app, last);
    assert_eq!(
        app.commit_selection(),
        [b.join("src/main.rs"), b.join("src/new.rs")]
    );
    click(&mut app, last);
    app.pointer.modifiers = winit::keyboard::ModifiersState::SHIFT;
    click(&mut app, first);
    app.pointer.modifiers = Default::default();
    right_click(&mut app, last);
    app.run_menu_command(MenuCommand::CommitCheck(true));
    git_wait(&mut app, |app| !app.git.commit.other_staging_active());
    let staged = |root: &Path| {
        let output = Command::new(git_program())
            .arg("-C")
            .arg(root)
            .args(["diff", "--cached", "--name-only"])
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap()
    };
    assert_eq!(
        staged(&b).lines().collect::<Vec<_>>(),
        ["src/main.rs", "src/new.rs"]
    );
    assert!(staged(&a).is_empty());
    assert_eq!(app.git.root.as_ref(), Some(&a));
    std::fs::remove_dir_all(a.parent().unwrap()).unwrap();
}

/// 多项目 Git 下，各仓库的附属工作树（包括位于工作区外的 worktree）自动并入仓库列表，直接与已有
/// 仓库放在一起展示并支持一致的勾选、提交与切换操作；底部不再重复展示独立的工作树抽屉。
#[test]
fn multi_repo_worktrees_are_listed_and_operated_like_repositories() {
    use crate::app::OtherRow;

    let Some((mut app, a, b)) = two_repositories("git-multi-repo-worktrees-inline", false) else {
        return;
    };
    let workspace = a.parent().unwrap().to_path_buf();
    let wt_parent = search_folder("git-multi-repo-worktrees-inline-ext");
    let wt_ext = wt_parent.join("b-feat");
    let wt_in = workspace.join("b-in");
    for (branch, path) in [("feat/ext", &wt_ext), ("feat/in", &wt_in)] {
        let out = Command::new(git_program())
            .arg("-C")
            .arg(&b)
            .args(["worktree", "add", "-b", branch])
            .arg(path)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{:?}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    // 外部工作树写入未提交更改；工作区内工作树保持干净。
    std::fs::write(wt_ext.join("src/main.rs"), "fn main() { /* wt */ }\n").unwrap();

    // 勾选式便于验证跨仓库及外部工作树一键提交。
    app.settings_toggle(Setting::GitStagingArea);
    app.run_action(Action::ShowCommit);
    app.git_discover();
    app.git_refresh();
    app.git_read_summaries();
    git_wait(&mut app, |app| {
        app.git.repositories.iter().any(|r| {
            winc_config::files::canonicalize(r).ok()
                == winc_config::files::canonicalize(&wt_ext).ok()
                && app.place_state(r).changes > 0
        })
    });
    paint(&mut app);

    // 外部工作树和工作区内工作树都并入仓库列表且无重复。
    let find_repo = |app: &App, target: &Path| {
        let real = winc_config::files::canonicalize(target).ok();
        app.git
            .repositories
            .iter()
            .position(|r| r == target || winc_config::files::canonicalize(r).ok() == real)
    };
    let wt_ext_idx = find_repo(&app, &wt_ext).expect("外部 worktree 应并入仓库列表");
    let wt_in_idx = find_repo(&app, &wt_in).expect("工作区内 worktree 应在仓库列表中");
    assert_eq!(app.git.repositories.len(), 4);

    // 多仓库开启「显示全部仓库」时，worktree 直接在上方仓库列表中展示，底部不重复显示工作树抽屉。
    let other_rows = app.commit_other_rows();
    assert!(other_rows.contains(&OtherRow::Repository(wt_ext_idx)));
    assert!(other_rows.contains(&OtherRow::Quiet(wt_in_idx)));
    assert_eq!(app.worktree_section_height(), 0.0);

    // 勾选外部 worktree 中的修改文件，与当前仓库 a 一起提交，操作完全一致。
    app.press_commit(CommitTarget::OtherCheck(wt_ext_idx, 0));
    assert_eq!(app.other_checked_count(), 1);
    app.git
        .commit
        .message
        .set_text("主仓与外部 worktree 一并提交");
    app.git_commit();
    let last_subject = |root: &Path| {
        let out = Command::new(git_program())
            .arg("-C")
            .arg(root)
            .args(["log", "-1", "--format=%s"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    assert_eq!(last_subject(&a), "主仓与外部 worktree 一并提交");
    assert_eq!(last_subject(&wt_ext), "主仓与外部 worktree 一并提交");

    // 点击外部 worktree 的仓库标题行直接切换当前仓库（与普通仓库一致，不换工作区目录）。
    app.press_commit(CommitTarget::OtherRepository(wt_ext_idx));
    assert_eq!(
        app.git.root.as_ref(),
        Some(&app.git.repositories[wt_ext_idx])
    );

    // 关闭「显示全部仓库」退回单仓库视图后，底部工作树抽屉按当前仓库正常显示。
    app.toggle_all_repositories();
    app.git_refresh();
    git_wait(&mut app, |app| app.git_has_worktrees());
    paint(&mut app);
    assert!(!app.commit_shows_others());
    assert!(app.worktree_section_height() > 0.0);

    let _ = std::fs::remove_dir_all(&workspace);
    let _ = std::fs::remove_dir_all(&wt_parent);
}

/// 多项目 Git 下，提交历史面板不再随点击切换只展示当前仓库，而是以树形结构同时展示全部仓库
/// （包含工作树）的提交历史，支持独立折叠、查看任意仓库提交预览、加载更早提交与右键菜单。
#[test]
fn multi_repo_commit_history_shows_all_repositories_as_a_tree() {
    use crate::app::git::commit::{HistoryLine, HistorySlot, HistoryTarget};

    let Some((mut app, a, b)) = two_repositories("git-multi-repo-history-tree", false) else {
        return;
    };
    let workspace = a.parent().unwrap().to_path_buf();
    let wt_parent = search_folder("git-multi-repo-history-tree-ext");
    let wt_ext = wt_parent.join("b-wt");
    let out = Command::new(git_program())
        .arg("-C")
        .arg(&b)
        .args(["worktree", "add", "-b", "feat/history"])
        .arg(&wt_ext)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{:?}",
        String::from_utf8_lossy(&out.stderr)
    );

    // 给外部工作树增加 11 次提交（总计 12 次），触发首批 10 条 + 「加载更早的提交」。
    for i in 1..=11 {
        let path = wt_ext.join("src/main.rs");
        std::fs::write(&path, format!("fn main() {{ /* {i} */ }}\n")).unwrap();
        let add = Command::new(git_program())
            .arg("-C")
            .arg(&wt_ext)
            .args(["add", "src/main.rs"])
            .output()
            .unwrap();
        assert!(add.status.success());
        let commit = Command::new(git_program())
            .arg("-C")
            .arg(&wt_ext)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-m",
                &format!("wt commit {i}"),
            ])
            .output()
            .unwrap();
        assert!(commit.status.success());
    }

    app.settings_toggle(Setting::GitCommitHistory);
    assert_eq!(app.config.git_commit_history, Some(true));
    app.run_action(Action::ShowCommit);
    app.git_refresh();
    app.git_read_summaries();
    git_wait(&mut app, |app| app.git.repositories.len() == 3);

    // 等待全部 3 个仓库（a、b、b-wt）的提交历史读取完成。
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        paint(&mut app);
        app.poll_commit();
        let ready = (0..app.git.repositories.len()).all(|i| app.history_repo_recent(i).is_some());
        if ready {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "等待多仓库提交历史超时"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    paint(&mut app);

    let wt_idx = app
        .git
        .repositories
        .iter()
        .position(|r| {
            winc_config::files::canonicalize(r).ok()
                == winc_config::files::canonicalize(&wt_ext).ok()
        })
        .unwrap();
    let b_idx = app.git.repositories.iter().position(|r| r == &b).unwrap();
    let a_idx = app.git.repositories.iter().position(|r| r == &a).unwrap();

    // 附属工作树能明确区分于普通仓库与主工作树，并能追踪到所属主仓库名称。
    assert!(!app.is_linked_worktree(&app.git.repositories[a_idx]));
    assert!(!app.is_linked_worktree(&app.git.repositories[b_idx]));
    assert!(app.is_linked_worktree(&app.git.repositories[wt_idx]));
    assert_eq!(
        app.linked_worktree_parent_name(&app.git.repositories[wt_idx]),
        Some(app.git_repository_name(b_idx))
    );

    // 树形结构同时展示全部 3 个仓库，且 b-wt 有 10 条提交 + 「加载更早的提交」。
    let lines = app.history_lines(HistorySlot::Branch);
    assert!(lines.contains(&HistoryLine::Repo(a_idx)));
    assert!(lines.contains(&HistoryLine::Repo(b_idx)));
    assert!(lines.contains(&HistoryLine::Repo(wt_idx)));
    assert!(lines.contains(&HistoryLine::RepoCommit(a_idx, 0)));
    assert!(lines.contains(&HistoryLine::RepoCommit(b_idx, 0)));
    assert!(lines.contains(&HistoryLine::RepoCommit(wt_idx, 0)));
    assert!(lines.contains(&HistoryLine::RepoMore(wt_idx)));
    assert_eq!(app.history_repo_recent(wt_idx).unwrap().commits.len(), 10);

    // 切换当前仓库到 b 后，提交历史树仍然完整展示所有 3 个仓库，不会切换成单个仓库。
    app.press_commit(CommitTarget::OtherRepository(b_idx));
    assert_eq!(app.git.root.as_ref(), Some(&b));
    paint(&mut app);
    let after_switch = app.history_lines(HistorySlot::Branch);
    assert!(after_switch.contains(&HistoryLine::Repo(a_idx)));
    assert!(after_switch.contains(&HistoryLine::Repo(b_idx)));
    assert!(after_switch.contains(&HistoryLine::Repo(wt_idx)));
    assert!(after_switch.contains(&HistoryLine::RepoCommit(wt_idx, 0)));

    // 点击仓库节点可独立折叠/展开该仓库的子提交。
    app.press_commit(CommitTarget::History(
        HistorySlot::Branch,
        HistoryTarget::Repo(a_idx),
    ));
    paint(&mut app);
    let folded = app.history_lines(HistorySlot::Branch);
    assert!(folded.contains(&HistoryLine::Repo(a_idx)));
    assert!(!folded.contains(&HistoryLine::RepoCommit(a_idx, 0)));
    assert!(folded.contains(&HistoryLine::RepoCommit(wt_idx, 0)));
    app.press_commit(CommitTarget::History(
        HistorySlot::Branch,
        HistoryTarget::Repo(a_idx),
    ));
    paint(&mut app);
    assert!(
        app.history_lines(HistorySlot::Branch)
            .contains(&HistoryLine::RepoCommit(a_idx, 0))
    );

    // 提交历史面板支持拖动上沿分隔线调整高度，双击恢复自动高度，收起后也可直接向上拖开。
    let branch_drawer = crate::app::CommitDrawer::History(HistorySlot::Branch);
    let before_area =
        app.commit_parts().histories[HistorySlot::Branch.index()].expect("提交历史面板应显示");
    let divider = app.commit_drawer_divider(branch_drawer);
    assert!(divider.h >= crate::app::DRAWER_TOP + 3.0);
    assert_eq!(
        app.commit_drawer_divider_at(divider.x + 12.0, divider.y + divider.h / 2.0),
        Some(branch_drawer)
    );
    app.drag_commit_drawer(
        branch_drawer,
        before_area.y,
        before_area.h,
        before_area.y - 60.0,
    );
    paint(&mut app);
    let grown = app.commit_parts().histories[HistorySlot::Branch.index()].unwrap();
    assert!((grown.h - (before_area.h + 60.0)).abs() < 0.5);
    app.reset_commit_drawer_height(branch_drawer);
    paint(&mut app);
    let reset = app.commit_parts().histories[HistorySlot::Branch.index()].unwrap();
    assert!((reset.h - before_area.h).abs() < 0.5);
    // 收起后从分隔线向上拖动应直接展开并调整到目标高度。
    app.press_commit(CommitTarget::History(
        HistorySlot::Branch,
        HistoryTarget::Title,
    ));
    paint(&mut app);
    assert!(
        !app.git
            .commit
            .histories
            .get(HistorySlot::Branch)
            .drawer
            .open
    );
    let closed_area = app.commit_parts().histories[HistorySlot::Branch.index()].unwrap();
    assert!(app.commit_drawer_divider(branch_drawer).h > 0.0);
    app.drag_commit_drawer(
        branch_drawer,
        closed_area.y,
        closed_area.h,
        closed_area.y - 120.0,
    );
    paint(&mut app);
    assert!(
        app.git
            .commit
            .histories
            .get(HistorySlot::Branch)
            .drawer
            .open
    );
    let reopened = app.commit_parts().histories[HistorySlot::Branch.index()].unwrap();
    assert!((reopened.h - (closed_area.h + 120.0)).abs() < 0.5);

    // 点击非当前仓库（b-wt）的提交行，直接在树形结构中展开修改人、提交信息与修改内容。
    let wt_oid = app.history_repo_recent(wt_idx).unwrap().commits[0]
        .oid
        .clone();
    let wt_root = app.git.repositories[wt_idx].clone();
    app.press_commit(CommitTarget::History(
        HistorySlot::Branch,
        HistoryTarget::RepoCommit(wt_idx, 0),
    ));
    assert!(app.history_commit_expanded(HistorySlot::Branch, &wt_root, &wt_oid));
    // 等待后台拉取完整提交信息与修改文件完成。
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        paint(&mut app);
        app.poll_commit();
        if matches!(
            app.history_card_by_oid(&wt_oid),
            Some(crate::app::CardState::Ready(_))
        ) {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "等待提交详情超时");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    paint(&mut app);
    let expanded_lines = app.history_lines(HistorySlot::Branch);
    assert_eq!(
        expanded_lines.len(),
        app.history_line_count(HistorySlot::Branch)
    );
    assert!(expanded_lines.contains(&HistoryLine::DetailAuthor {
        repo: Some(wt_idx),
        commit: 0,
    }));
    assert!(expanded_lines.contains(&HistoryLine::DetailMessage {
        repo: Some(wt_idx),
        commit: 0,
        line: 0,
    }));
    assert!(expanded_lines.contains(&HistoryLine::DetailSummary {
        repo: Some(wt_idx),
        commit: 0,
    }));
    assert!(expanded_lines.contains(&HistoryLine::DetailFile {
        repo: Some(wt_idx),
        commit: 0,
        file: 0,
    }));
    assert!(
        app.history_commit(HistorySlot::Branch, &wt_root, &wt_oid)
            .is_some()
    );

    // 点击修改内容中的具体文件，打开该非当前仓库提交中该文件的差异预览。
    app.press_commit(CommitTarget::History(
        HistorySlot::Branch,
        HistoryTarget::DetailFile {
            repo: Some(wt_idx),
            commit: 0,
            file: 0,
        },
    ));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        paint(&mut app);
        app.poll_commit();
        if app.editor.active().is_some_and(|d| d.diff.is_some()) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "等待单文件差异预览超时"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    // 点击「修改内容」汇总行，打开该提交的全部合并差异预览。
    app.press_commit(CommitTarget::History(
        HistorySlot::Branch,
        HistoryTarget::DetailAll {
            repo: Some(wt_idx),
            commit: 0,
        },
    ));
    let preview = app.combined_commit().expect("应打开提交更改预览");
    assert_eq!(preview.oid, wt_oid);
    assert_eq!(preview.root, wt_root);

    // 再次单击提交行收起树形详情（换到非连击位置，避免测试中短时间内被识别为双击打开日志）。
    app.pointer.mouse = (20.0, 20.0);
    app.press_commit(CommitTarget::History(
        HistorySlot::Branch,
        HistoryTarget::RepoCommit(wt_idx, 0),
    ));
    paint(&mut app);
    assert!(!app.history_commit_expanded(HistorySlot::Branch, &wt_root, &wt_oid));
    assert!(
        !app.history_lines(HistorySlot::Branch)
            .contains(&HistoryLine::DetailAuthor {
                repo: Some(wt_idx),
                commit: 0,
            })
    );

    // 点击 b-wt 的「加载更早的提交」，增量补齐该仓库剩余的 2 条提交。
    app.press_commit(CommitTarget::History(
        HistorySlot::Branch,
        HistoryTarget::RepoMore(wt_idx),
    ));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        paint(&mut app);
        app.poll_commit();
        let recent = app.history_repo_recent(wt_idx).unwrap();
        if recent.commits.len() == 12 && !recent.more {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "等待加载更早提交超时");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        !app.history_lines(HistorySlot::Branch)
            .contains(&HistoryLine::RepoMore(wt_idx))
    );

    let _ = std::fs::remove_dir_all(&workspace);
    let _ = std::fs::remove_dir_all(&wt_parent);
}
