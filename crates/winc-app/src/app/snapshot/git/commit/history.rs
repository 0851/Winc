//! 提交视图中的历史面板：文件历史、行历史在 Git 侧栏的提交视图中各自显示、可同时展开，
//! 自动跟随活动的文件与选中的行，拖动分隔线调整高度，滚动或点击加载全部历史。

use super::*;

use winc_core::Lines;
use winc_editor::git::recent::{Recent, Side};

use crate::app::git::commit::{HistoryLine, HistorySlot, HistoryTarget};
use crate::app::{CommitDrawer, HistoryMode};
use winc_layout::SidebarView;

/// 再提交 `count` 次对 `src/main.rs` 的改动。
fn commit_main_changes(root: &Path, count: usize) {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let git = |args: &[&str]| {
        let out = Command::new(git_program())
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    let branch = git(&["symbolic-ref", "--short", "HEAD"]);
    let head = git(&["rev-parse", "HEAD"]);
    let mut stream = String::new();
    for i in 0..count {
        let text = format!("fn main() {{\n    // {i}\n}}\n");
        let message = format!("改动 {i}");
        stream.push_str(&format!("commit refs/heads/{branch}\nmark :{}\n", i + 1));
        stream.push_str("author t <t@t> 0 +0000\ncommitter t <t@t> 0 +0000\n");
        stream.push_str(&format!("data {}\n{message}\n", message.len()));
        if i == 0 {
            stream.push_str(&format!("from {head}\n"));
        }
        stream.push_str(&format!(
            "M 100644 inline src/main.rs\ndata {}\n{text}\n",
            text.len()
        ));
    }
    let mut child = Command::new(git_program())
        .arg("-C")
        .arg(root)
        .args(["fast-import", "--quiet"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stream.as_bytes())
        .unwrap();
    assert!(child.wait().unwrap().success());
}

/// 等待 `slot` 面板的提交满足 `done`。
fn history_wait_slot(app: &mut App, slot: HistorySlot, done: impl Fn(Option<&Recent>) -> bool) {
    history_wait(app, |app| {
        done(app.git.commit.histories.get(slot).recent.as_ref())
    });
}

/// 在设置中打开文件历史和行历史（默认关闭：开启后才显示、跟随）。
fn enable_file_and_line_history(app: &mut App) {
    app.settings_toggle(Setting::GitFileHistory);
    app.settings_toggle(Setting::GitLineHistory);
    assert_eq!(app.config.git_file_history, Some(true));
    assert_eq!(app.config.git_line_history, Some(true));
}

/// 文件历史在 Git 侧栏的提交视图里显示，不打开日志标签；每批读取 100 个提交：还有更早的提交时
/// 最后一行是「加载更早的提交」，点击它或滚动到末尾都接上其余的提交，直到读完整个历史。
#[test]
fn file_history_lists_all_commits_in_sidebar_history() {
    let dir = search_folder("git-history-file-all");
    if !make_repo(&dir) {
        return;
    }
    // 再加上 100 次改动：`src/main.rs` 共 101 个提交，超过第一批读取的 100 个。
    commit_main_changes(&dir, 100);
    let Some((mut app, root)) = open_git_app(&dir, false) else {
        return;
    };
    enable_file_and_line_history(&mut app);
    let file = root.join("src/main.rs");
    app.run_action(Action::ShowCommit);
    app.git_file_history(&file);
    assert_eq!(app.panels.sidebar.view, SidebarView::Commit);
    assert_eq!(
        app.history_mode(HistorySlot::File),
        Some(&HistoryMode::File(file.clone()))
    );
    let title = app.history_group_title(HistorySlot::File);
    assert!(
        title.contains("文件历史") && title.contains("main.rs"),
        "{title}"
    );
    // 设置里没有打开「提交历史」，文件历史照样显示。
    assert_ne!(app.config.git_commit_history, Some(true));
    history_wait_slot(&mut app, HistorySlot::File, |r| {
        r.is_some_and(|r| r.commits.len() == 100 && r.more)
    });
    {
        let recent = app
            .git
            .commit
            .histories
            .get(HistorySlot::File)
            .recent
            .as_ref()
            .unwrap();
        // 文件历史不画提交图，也不标尚未推送、尚未拉取。
        assert!(recent.graph.is_empty());
        assert!(recent.sides.iter().all(|s| *s == Side::Both));
        assert_eq!(recent.commits[0].subject, "改动 99");
        assert_eq!(
            app.history_lines(HistorySlot::File).last(),
            Some(&HistoryLine::More)
        );
        // 没有打开日志标签。
        assert!(app.log_view().is_none());
    }

    // 点最后一行：继续读取更早的提交，读完后不再有更多。
    paint(&mut app);
    app.press_commit(CommitTarget::History(
        HistorySlot::File,
        HistoryTarget::More,
    ));
    history_wait_slot(&mut app, HistorySlot::File, |r| {
        r.is_some_and(|r| r.commits.len() == 101 && !r.more)
    });
    {
        let recent = app
            .git
            .commit
            .histories
            .get(HistorySlot::File)
            .recent
            .as_ref()
            .unwrap();
        assert_eq!(recent.commits.last().unwrap().subject, "first");
        assert!(recent.graph.is_empty());
        assert_eq!(app.history_lines(HistorySlot::File).len(), 101);
    }

    // 点标题上的「×」关闭文件历史面板；提交历史不受影响（设置中没打开「提交历史」）。
    paint(&mut app);
    app.press_commit(CommitTarget::History(
        HistorySlot::File,
        HistoryTarget::Clear,
    ));
    assert_eq!(app.history_mode(HistorySlot::File), None);
    paint(&mut app);
    assert!(
        app.git
            .commit
            .histories
            .get(HistorySlot::File)
            .recent
            .is_none()
    );

    // 再次进入文件历史：滚动到末尾时自动读取更早的提交，直到读完。
    app.git_file_history(&file);
    history_wait_slot(&mut app, HistorySlot::File, |r| {
        r.is_some_and(|r| r.commits.len() == 100 && r.more)
    });
    let max = app.history_max_scroll(HistorySlot::File);
    app.git
        .commit
        .histories
        .get_mut(HistorySlot::File)
        .drawer
        .scroll = max;
    paint(&mut app);
    history_wait_slot(&mut app, HistorySlot::File, |r| {
        r.is_some_and(|r| r.commits.len() == 101 && !r.more)
    });
    let _ = std::fs::remove_dir_all(&root);
}

/// 行历史只列出改过所选那几行的提交，显示在 Git 侧栏的提交视图里。
#[test]
fn line_history_lists_commits_touching_the_selected_lines() {
    let Some((mut app, root)) = history_app("git-history-lines", 40, false) else {
        return;
    };
    enable_file_and_line_history(&mut app);
    let file = root.join("src/login.rs");
    app.run_action(Action::ShowCommit);
    app.open_path(&file);
    let end = app.editor.active().unwrap().text().line_end(0);
    app.select(0, end);
    app.run_action(Action::GitSelectionHistory);
    assert_eq!(app.panels.sidebar.view, SidebarView::Commit);
    assert_eq!(
        app.history_mode(HistorySlot::Lines),
        Some(&HistoryMode::Lines {
            path: file.clone(),
            start: 1,
            end: 1,
        })
    );
    history_wait_slot(&mut app, HistorySlot::Lines, |r| {
        r.is_some_and(|r| !r.commits.is_empty())
    });
    let recent = app
        .git
        .commit
        .histories
        .get(HistorySlot::Lines)
        .recent
        .as_ref()
        .unwrap();
    let subjects: Vec<&str> = recent.commits.iter().map(|c| c.subject.as_str()).collect();
    assert_eq!(subjects, ["登录：失败三次后锁定", "登录：账号密码表单"]);
    assert_eq!(
        app.history_group_title(HistorySlot::Lines),
        "行历史 · login.rs:1–1"
    );
    assert!(recent.graph.is_empty());
    assert!(app.log_view().is_none());
    let _ = std::fs::remove_dir_all(&root);
}

/// 打开「提交历史」后，分支历史在提交历史面板中显示；文件历史面板的「×」只关闭文件历史，
/// 不影响提交历史；标题上的「在日志中显示」把同样的文件历史打开成日志标签。
#[test]
fn history_group_returns_to_commit_history_and_opens_log() {
    let Some((mut app, root)) = history_app("git-history-buttons", 40, false) else {
        return;
    };
    app.settings_toggle(Setting::GitCommitHistory);
    enable_file_and_line_history(&mut app);
    app.run_action(Action::ShowCommit);
    history_wait_slot(&mut app, HistorySlot::Branch, |r| {
        r.is_some_and(|r| r.commits.len() > 2)
    });
    assert_eq!(
        app.history_mode(HistorySlot::Branch),
        Some(&HistoryMode::Branch)
    );
    assert_eq!(app.history_group_title(HistorySlot::Branch), "提交历史");

    let file = root.join("src/login.rs");
    app.git_file_history(&file);
    history_wait_slot(&mut app, HistorySlot::File, |r| {
        r.is_some_and(|r| r.commits.len() == 2)
    });
    // 悬停标题上的「×」按钮：画出按钮和提示。
    paint(&mut app);
    app.set_hover(Hover::Commit(CommitTarget::History(
        HistorySlot::File,
        HistoryTarget::Clear,
    )));
    paint(&mut app);
    app.set_hover(Hover::None);
    app.press_commit(CommitTarget::History(
        HistorySlot::File,
        HistoryTarget::Clear,
    ));
    assert_eq!(app.history_mode(HistorySlot::File), None);
    // 提交历史面板仍然显示当前分支的提交。
    assert!(
        app.git
            .commit
            .histories
            .get(HistorySlot::Branch)
            .recent
            .as_ref()
            .is_some_and(|r| r.commits.len() > 2)
    );

    // 标题上的「在日志中显示」：打开只看这个文件的日志标签。
    app.git_file_history(&file);
    history_wait_slot(&mut app, HistorySlot::File, |r| {
        r.is_some_and(|r| r.commits.len() == 2)
    });
    paint(&mut app);
    app.press_commit(CommitTarget::History(HistorySlot::File, HistoryTarget::Log));
    assert_eq!(
        app.log_view().and_then(|v| v.query.path.clone()),
        Some(file.clone())
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// 打开文件时自动显示文件历史，光标所在的行（没有选区也一样）自动显示行历史，两个面板同时
/// 显示；清空选区后行历史仍跟着光标所在的行，切换到另一个文件后两个面板都跟着更新。
#[test]
fn selecting_file_and_lines_opens_both_histories_together() {
    let Some((mut app, root)) = history_app("git-history-auto", 40, false) else {
        return;
    };
    enable_file_and_line_history(&mut app);
    app.run_action(Action::ShowCommit);
    let file = root.join("src/login.rs");
    app.open_path(&file);
    history_wait_slot(&mut app, HistorySlot::File, |r| {
        r.is_some_and(|r| !r.commits.is_empty())
    });
    assert_eq!(
        app.history_mode(HistorySlot::File),
        Some(&HistoryMode::File(file.clone()))
    );
    // 光标停在第一行（没有选区）：行历史自动打开。
    history_wait_slot(&mut app, HistorySlot::Lines, |r| {
        r.is_some_and(|r| r.commits.len() == 2)
    });
    assert_eq!(
        app.history_mode(HistorySlot::Lines),
        Some(&HistoryMode::Lines {
            path: file.clone(),
            start: 1,
            end: 1,
        })
    );
    let parts = app.commit_parts();
    assert!(parts.histories[HistorySlot::File.index()].is_some());
    assert!(parts.histories[HistorySlot::Lines.index()].is_some());
    assert!(
        app.git
            .commit
            .histories
            .get(HistorySlot::File)
            .recent
            .as_ref()
            .is_some_and(|r| !r.commits.is_empty())
    );

    // 选中第一行：行历史不变；清空选区后光标仍在第一行，行历史不会收起。
    let end = app.editor.active().unwrap().text().line_end(0);
    app.select(0, end);
    paint(&mut app);
    app.select(0, 0);
    paint(&mut app);
    assert_eq!(
        app.history_mode(HistorySlot::Lines),
        Some(&HistoryMode::Lines {
            path: file.clone(),
            start: 1,
            end: 1,
        })
    );
    assert!(
        app.git
            .commit
            .histories
            .get(HistorySlot::Lines)
            .recent
            .as_ref()
            .is_some_and(|r| r.commits.len() == 2)
    );
    assert!(app.commit_parts().histories[HistorySlot::File.index()].is_some());

    // 切换到另一个文件：文件历史面板跟着换成新文件的历史。
    let other = root.join("src/main.rs");
    app.open_path(&other);
    paint(&mut app);
    history_wait_slot(&mut app, HistorySlot::File, |r| {
        r.is_some_and(|r| r.commits.len() > 1)
    });
    assert_eq!(
        app.history_mode(HistorySlot::File),
        Some(&HistoryMode::File(other.clone()))
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// 没有选区时行历史跟着光标所在的行：光标移到哪一行，就列出改过那一行的提交。
#[test]
fn line_history_follows_the_caret_line() {
    let dir = search_folder("git-history-caret");
    if !make_repo(&dir) {
        return;
    }
    // 两行都提交一次，再只改第二行：两行的历史不同。
    let file = dir.join("src/caret.rs");
    std::fs::write(&file, "one\ntwo\n").unwrap();
    git_in(&dir, &["add", "src/caret.rs"]);
    git_in(&dir, &["commit", "-q", "-m", "两行"]);
    std::fs::write(&file, "one\nTWO\n").unwrap();
    git_in(&dir, &["add", "src/caret.rs"]);
    git_in(&dir, &["commit", "-q", "-m", "只改第二行"]);
    let Some((mut app, root)) = open_git_app(&dir, false) else {
        return;
    };
    enable_file_and_line_history(&mut app);
    app.run_action(Action::ShowCommit);
    app.open_path(&file);
    // 光标在文件开头（第 1 行），没有选区也自动显示第 1 行的历史。
    history_wait_slot(&mut app, HistorySlot::Lines, |r| {
        r.is_some_and(|r| r.commits.len() == 1)
    });
    assert_eq!(
        app.history_mode(HistorySlot::Lines),
        Some(&HistoryMode::Lines {
            path: file.clone(),
            start: 1,
            end: 1,
        })
    );
    {
        let recent = app
            .git
            .commit
            .histories
            .get(HistorySlot::Lines)
            .recent
            .as_ref()
            .unwrap();
        assert_eq!(recent.commits[0].subject, "两行");
    }

    // 光标移到第 2 行（仍没有选区）：行历史换成改过第 2 行的提交。
    let line = app.editor.active().unwrap().text().line_start(1);
    app.select(line, line);
    paint(&mut app);
    history_wait_slot(&mut app, HistorySlot::Lines, |r| {
        r.is_some_and(|r| r.commits.len() == 2)
    });
    assert_eq!(
        app.history_mode(HistorySlot::Lines),
        Some(&HistoryMode::Lines {
            path: file.clone(),
            start: 2,
            end: 2,
        })
    );
    {
        let recent = app
            .git
            .commit
            .histories
            .get(HistorySlot::Lines)
            .recent
            .as_ref()
            .unwrap();
        let subjects: Vec<&str> = recent.commits.iter().map(|c| c.subject.as_str()).collect();
        assert_eq!(subjects, ["只改第二行", "两行"]);
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// 在提交视图的改动列表里点击选中一个文件：自动打开它的文件历史面板，不需要右键或命令。
#[test]
fn selecting_a_changed_file_in_commit_view_opens_file_history() {
    let Some((mut app, root)) = git_app("git-history-select-changed", true) else {
        return;
    };
    enable_file_and_line_history(&mut app);
    let file = root.join("src/main.rs");
    app.run_action(Action::ShowCommit);
    paint(&mut app);
    let index = app
        .git
        .status
        .as_ref()
        .unwrap()
        .entries
        .iter()
        .position(|e| e.path == file)
        .unwrap();
    app.press_commit(CommitTarget::File(index));
    assert_eq!(
        app.history_mode(HistorySlot::File),
        Some(&HistoryMode::File(file.clone()))
    );
    paint(&mut app);
    history_wait_slot(&mut app, HistorySlot::File, |r| {
        r.is_some_and(|r| !r.commits.is_empty())
    });
    assert!(app.commit_parts().histories[HistorySlot::File.index()].is_some());
    let _ = std::fs::remove_dir_all(&root);
}

/// 历史面板上沿的分隔线可以拖动改变高度，双击恢复自动高度。
#[test]
fn history_panel_can_be_resized_by_dragging_divider() {
    let Some((mut app, root)) = history_app("git-history-resize", 40, false) else {
        return;
    };
    enable_file_and_line_history(&mut app);
    app.run_action(Action::ShowCommit);
    let file = root.join("src/login.rs");
    app.open_path(&file);
    history_wait_slot(&mut app, HistorySlot::File, |r| {
        r.is_some_and(|r| r.commits.len() == 2)
    });
    paint(&mut app);
    let slot = HistorySlot::File;
    let area = app.commit_parts().histories[slot.index()].expect("文件历史面板应显示");
    let divider = app.commit_drawer_divider(CommitDrawer::History(slot));
    assert!(divider.h > 0.0);
    assert!(
        app.commit_drawer_divider_at(divider.x + 10.0, divider.y + divider.h / 2.0)
            == Some(CommitDrawer::History(slot))
    );

    // 向上拖动 60 像素：面板变高 60。
    app.drag_commit_drawer(CommitDrawer::History(slot), area.y, area.h, area.y - 60.0);
    paint(&mut app);
    let resized = app.commit_parts().histories[slot.index()].unwrap();
    assert!(
        (resized.h - (area.h + 60.0)).abs() < 0.5,
        "{resized:?} vs {area:?}"
    );

    // 双击分隔线恢复自动高度。
    app.reset_commit_drawer_height(CommitDrawer::History(slot));
    paint(&mut app);
    let reset = app.commit_parts().histories[slot.index()].unwrap();
    assert!((reset.h - area.h).abs() < 0.5, "{reset:?} vs {area:?}");

    // 同时打开行历史：拖动行历史面板，文件历史保持原来的高度。
    let end = app.editor.active().unwrap().text().line_end(0);
    app.select(0, end);
    paint(&mut app);
    let lines_slot = HistorySlot::Lines;
    history_wait_slot(&mut app, lines_slot, |r| {
        r.is_some_and(|r| r.commits.len() == 2)
    });
    paint(&mut app);
    let file_before = app.commit_parts().histories[slot.index()].expect("文件历史面板应显示");
    let lines_area = app.commit_parts().histories[lines_slot.index()].expect("行历史面板应显示");
    app.drag_commit_drawer(
        CommitDrawer::History(lines_slot),
        lines_area.y,
        lines_area.h,
        lines_area.y - 40.0,
    );
    paint(&mut app);
    let lines_after = app.commit_parts().histories[lines_slot.index()].unwrap();
    assert!(
        (lines_after.h - (lines_area.h + 40.0)).abs() < 0.5,
        "{lines_after:?} vs {lines_area:?}"
    );
    let file_after = app.commit_parts().histories[slot.index()].unwrap();
    assert!(
        (file_after.h - file_before.h).abs() < 0.5,
        "{file_after:?} vs {file_before:?}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// 当前仓库不是文件所在的仓库时，文件历史和行历史照样按文件所在的仓库自动打开、读取，
/// 不需要先选中有这个文件的仓库。
#[test]
fn file_and_line_history_follow_the_files_own_repository() {
    let Some((mut app, a, b)) = super::others::two_repositories("git-history-own-repo", false)
    else {
        return;
    };
    // 在 a 和 b 的 `src/main.rs` 各提交一次：读到 "只在 b" 才说明历史确实读的是 b，不是当前仓库 a。
    std::fs::write(a.join("src/main.rs"), "fn main() { a }\n").unwrap();
    git_in(&a, &["commit", "-q", "-am", "只在 a"]);
    std::fs::write(b.join("src/main.rs"), "fn main() { b }\n").unwrap();
    git_in(&b, &["commit", "-q", "-am", "只在 b"]);
    enable_file_and_line_history(&mut app);
    app.run_action(Action::ShowCommit);
    history_wait(&mut app, |app| {
        app.git.repositories.len() >= 2 && app.git.root.as_ref() == Some(&a)
    });
    // 打开另一个仓库 b 里的文件：提交视图开着，当前仓库仍是 a。
    let file = b.join("src/main.rs");
    app.open_path(&file);
    paint(&mut app);
    assert_eq!(app.git.root.as_ref(), Some(&a));
    history_wait_slot(&mut app, HistorySlot::File, |r| {
        r.is_some_and(|r| !r.commits.is_empty())
    });
    assert_eq!(
        app.history_mode(HistorySlot::File),
        Some(&HistoryMode::File(file.clone()))
    );
    {
        let recent = app
            .git
            .commit
            .histories
            .get(HistorySlot::File)
            .recent
            .as_ref()
            .unwrap();
        assert!(
            recent.commits.iter().any(|c| c.subject == "只在 b"),
            "{:?}",
            recent
                .commits
                .iter()
                .map(|c| &c.subject)
                .collect::<Vec<_>>()
        );
        assert!(recent.commits.iter().all(|c| c.subject != "只在 a"));
    }
    let parts = app.commit_parts();
    assert!(parts.histories[HistorySlot::File.index()].is_some());

    // 行历史同样按 b 的第 1 行读取，与当前仓库无关。
    history_wait_slot(&mut app, HistorySlot::Lines, |r| {
        r.is_some_and(|r| !r.commits.is_empty())
    });
    assert_eq!(
        app.history_mode(HistorySlot::Lines),
        Some(&HistoryMode::Lines {
            path: file.clone(),
            start: 1,
            end: 1,
        })
    );
    let _ = std::fs::remove_dir_all(a.parent().unwrap());
}

/// 右键菜单按历史记录的仓库执行：两个仓库都有同一个提交时也不能改错，读操作仍能定位原仓库。
#[test]
fn history_menu_keeps_the_clicked_repository() {
    use crate::app::git::log::menus::CommitMenuSource;

    let Some((mut app, a, b)) = super::others::two_repositories("git-history-menu-repo", false)
    else {
        return;
    };
    let revision = |root: &Path, rev: &str| {
        let output = Command::new(git_program())
            .arg("-C")
            .arg(root)
            .args(["rev-parse", rev])
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    let shared = revision(&a, "HEAD");
    assert_eq!(revision(&b, "HEAD"), shared);
    for (repo, code) in [(&a, "fn main() { a() }\n"), (&b, "fn main() { b() }\n")] {
        std::fs::write(repo.join("src/main.rs"), code).unwrap();
        git_in(repo, &["commit", "-q", "-am", "Advance history"]);
    }
    let (head_a, head_b) = (revision(&a, "HEAD"), revision(&b, "HEAD"));
    std::fs::write(a.join("src/main.rs"), "fn main() { staged() }\n").unwrap();
    git_in(&a, &["add", "src/main.rs"]);
    let index_a = revision(&a, ":src/main.rs");

    enable_file_and_line_history(&mut app);
    app.run_action(Action::ShowCommit);
    history_wait(&mut app, |app| {
        app.git.repositories.len() >= 2 && app.git.root.as_ref() == Some(&a)
    });
    let file = b.join("src/main.rs");
    app.open_path(&file);
    let open_menu = |app: &mut App, slot| {
        history_wait_slot(app, slot, |r| {
            r.is_some_and(|r| r.commits.iter().any(|c| c.oid == shared))
        });
        paint(app);
        let history = app.git.commit.histories.get(slot);
        let i = history
            .recent
            .as_ref()
            .unwrap()
            .commits
            .iter()
            .position(|c| c.oid == shared)
            .unwrap();
        let target = CommitTarget::History(slot, HistoryTarget::Commit(i));
        let (hit, _) = app.hits.commit.iter().find(|(_, h)| *h == target).unwrap();
        right_click(app, (hit.x + hit.w / 2.0, hit.y + hit.h / 2.0));
        assert_eq!(
            app.overlays.context_menu.as_ref().unwrap().target,
            MenuTarget::HistoryCommit {
                slot,
                root: b.clone(),
                oid: shared.clone()
            }
        );
    };
    for slot in [HistorySlot::File, HistorySlot::Lines] {
        open_menu(&mut app, slot);
        let commands = menu_commands(&app);
        for command in [
            MenuCommand::LogCheckout,
            MenuCommand::LogResetSoft,
            MenuCommand::LogResetMixed,
            MenuCommand::LogResetHard,
        ] {
            assert!(commands.contains(&(command, false)), "{command:?}");
        }
        assert!(commands.contains(&(MenuCommand::LogCopyPatch, true)));
        app.run_menu_command(MenuCommand::LogResetMixed);
        // 即使直接到达执行入口，也不能用其他仓库的历史去重置当前仓库。
        app.run_log_commit_command(
            MenuCommand::LogResetMixed,
            &shared,
            CommitMenuSource::History { slot, root: &b },
        );
        assert!(app.git.branch.running.is_none());
    }
    open_menu(&mut app, HistorySlot::File);
    app.run_menu_command(MenuCommand::LogShowInLog);
    history_wait(&mut app, |app| {
        app.active_log_root() == Some(b.as_path())
            && app.log_view().and_then(|view| view.selected_oid()) == Some(shared.as_str())
    });
    assert_eq!(revision(&b, "HEAD"), head_b);

    // 显式切换到 b 后仍可执行正常的仓库写操作，且只改 b。
    app.git_set_root(Some(b.clone()));
    let shows_head =
        |app: &App, oid: &str| app.git.status.as_ref().and_then(|s| s.oid.as_deref()) == Some(oid);
    git_wait(&mut app, |app| shows_head(app, &head_b));
    app.open_path(&file);
    open_menu(&mut app, HistorySlot::File);
    assert!(menu_commands(&app).contains(&(MenuCommand::LogResetSoft, true)));
    app.run_menu_command(MenuCommand::LogResetSoft);
    git_wait(&mut app, |app| {
        app.git.branch.running.is_none() && shows_head(app, &shared)
    });
    assert_eq!(revision(&b, "HEAD"), shared);
    assert_eq!(revision(&a, "HEAD"), head_a);
    assert_eq!(revision(&a, ":src/main.rs"), index_a);
    let _ = std::fs::remove_dir_all(a.parent().unwrap());
}

/// 多个仓库时默认把所有仓库列出来（暂存区布局下也一样），不必先打开「显示全部仓库」。
#[test]
fn all_repositories_are_listed_by_default() {
    let Some((mut app, a, _b)) = super::others::two_repositories("git-history-all-repos", false)
    else {
        return;
    };
    app.run_action(Action::ShowCommit);
    history_wait(&mut app, |app| {
        app.git.repositories.len() >= 2 && app.git.root.as_ref() == Some(&a)
    });
    assert!(app.git.commit.staging());
    assert!(app.commit_all_repositories());
    assert!(app.commit_shows_others());
    let rows = app.commit_other_rows();
    assert!(
        rows.contains(&crate::app::git::commit::OtherRow::Current),
        "{rows:?}"
    );
    assert!(
        rows.iter()
            .any(|r| matches!(r, crate::app::git::commit::OtherRow::Repository(1))),
        "{rows:?}"
    );
    let _ = std::fs::remove_dir_all(a.parent().unwrap());
}

/// 点击行历史中的提交：预览标签只显示该提交对那几行的改动（不是整个提交），带提交说明的横幅；
/// 打开预览标签后文件历史与行历史面板仍在，没有被收起。
#[test]
fn clicking_line_history_commit_shows_only_that_lines_diff() {
    let Some((mut app, root)) = history_app("git-history-lines-diff", 40, false) else {
        return;
    };
    enable_file_and_line_history(&mut app);
    app.run_action(Action::ShowCommit);
    let file = root.join("src/login.rs");
    app.open_path(&file);
    history_wait_slot(&mut app, HistorySlot::Lines, |r| {
        r.is_some_and(|r| r.commits.len() == 2)
    });
    history_wait_slot(&mut app, HistorySlot::File, |r| {
        r.is_some_and(|r| !r.commits.is_empty())
    });
    paint(&mut app);
    app.press_commit(CommitTarget::History(
        HistorySlot::Lines,
        HistoryTarget::Commit(0),
    ));
    history_wait(&mut app, |app| {
        app.editor.active().is_some_and(|d| d.diff.is_some())
    });
    paint(&mut app);
    let doc = app.editor.active().unwrap();
    assert!(
        doc.title
            .as_deref()
            .is_some_and(|t| t.contains("login.rs:1–1")),
        "{:?}",
        doc.title
    );
    let diff = doc.diff.as_deref().unwrap();
    // 只显示这个提交对第 1 行的改动：两侧各一行，不是整个文件，也没有其它文件。
    assert_eq!(diff.old.text.to_string(), "pub fn login() {}\n");
    assert_eq!(diff.new.text.to_string(), "pub fn login() { check(); }\n");
    assert_eq!((diff.old.first_line, diff.new.first_line), (0, 0));
    assert_eq!(
        diff.banner.as_ref().map(|b| b.subject.as_str()),
        Some("登录：失败三次后锁定")
    );
    // 文件历史和行历史面板仍在，没有被打开的预览标签清掉。
    assert_eq!(
        app.history_mode(HistorySlot::Lines),
        Some(&HistoryMode::Lines {
            path: file.clone(),
            start: 1,
            end: 1,
        })
    );
    assert_eq!(
        app.history_mode(HistorySlot::File),
        Some(&HistoryMode::File(file.clone()))
    );
    let parts = app.commit_parts();
    assert!(parts.histories[HistorySlot::File.index()].is_some());
    assert!(parts.histories[HistorySlot::Lines.index()].is_some());
    let _ = std::fs::remove_dir_all(&root);
}

/// 两个真实的预览请求反序交回时，过期局部差异及其整提交回退都不换掉最后点击的预览。
#[test]
fn line_history_preview_keeps_the_latest_click() {
    let Some((mut app, root)) = history_app("git-history-preview-order", 40, false) else {
        return;
    };
    enable_file_and_line_history(&mut app);
    app.run_action(Action::ShowCommit);
    app.open_path(&root.join("src/login.rs"));
    let slot = HistorySlot::Lines;
    history_wait_slot(&mut app, slot, |r| r.is_some_and(|r| r.commits.len() == 2));
    let history = app.git.commit.histories.get(slot);
    let expected = history.commit(1).unwrap().0.oid.clone();
    let fallback_oid = history.commit(0).unwrap().0.oid.clone();
    let click_commit = |app: &mut App, i| {
        paint(app);
        let target = CommitTarget::History(slot, HistoryTarget::Commit(i));
        let (hit, _) = app.hits.commit.iter().find(|(_, h)| *h == target).unwrap();
        click(app, (hit.x + hit.w / 2.0, hit.y + hit.h / 2.0));
    };
    let preview = |app: &App| {
        let doc = app.editor.active().unwrap();
        let diff = doc.diff.as_deref().unwrap();
        assert_eq!(
            diff.banner.as_ref().unwrap().version,
            crate::app::git::log::short(&expected)
        );
        assert_eq!(diff.new.text.to_string(), "pub fn login() {}\n");
        doc.id
    };
    for fallback in [false, true] {
        let older = app.hold_line_history_result(|app| click_commit(app, 0));
        let latest = app.hold_line_history_result(|app| click_commit(app, 1));
        latest(&mut app, false);
        let id = preview(&app);
        older(&mut app, fallback);
        assert_eq!(preview(&app), id);
    }
    let latest = app.hold_line_history_result(|app| click_commit(app, 0));
    latest(&mut app, true);
    assert_eq!(app.combined_commit().unwrap().oid, fallback_oid);
    let _ = std::fs::remove_dir_all(&root);
}

/// 行历史沿改名追踪时，改名之前的提交按当时的文件名取两侧内容：点击改名前的提交，局部差异
/// 仍显示改动前后的那几行。
#[test]
fn clicking_line_history_before_rename_shows_diff() {
    let Some((mut app, root)) = history_app("git-history-lines-rename", 40, false) else {
        return;
    };
    git_in(&root, &["mv", "src/login.rs", "src/session.rs"]);
    git_in(&root, &["commit", "-q", "-m", "重命名登录模块"]);
    enable_file_and_line_history(&mut app);
    app.run_action(Action::ShowCommit);
    let file = root.join("src/session.rs");
    app.open_path(&file);
    history_wait_slot(&mut app, HistorySlot::Lines, |r| {
        r.is_some_and(|r| r.commits.len() == 2)
    });
    paint(&mut app);
    app.press_commit(CommitTarget::History(
        HistorySlot::Lines,
        HistoryTarget::Commit(0),
    ));
    history_wait(&mut app, |app| {
        app.editor.active().is_some_and(|d| d.diff.is_some())
    });
    let doc = app.editor.active().unwrap();
    let diff = doc.diff.as_deref().unwrap();
    assert_eq!(diff.old.text.to_string(), "pub fn login() {}\n");
    assert_eq!(diff.new.text.to_string(), "pub fn login() { check(); }\n");
    let _ = std::fs::remove_dir_all(&root);
}

/// 点击文件历史中的提交（打开整个提交的更改）后，文件历史与行历史面板仍然显示。
#[test]
fn clicking_file_history_commit_keeps_history_panels() {
    let Some((mut app, root)) = history_app("git-history-file-keeps-panels", 40, false) else {
        return;
    };
    enable_file_and_line_history(&mut app);
    app.run_action(Action::ShowCommit);
    let file = root.join("src/login.rs");
    app.open_path(&file);
    history_wait_slot(&mut app, HistorySlot::File, |r| {
        r.is_some_and(|r| r.commits.len() == 2)
    });
    history_wait_slot(&mut app, HistorySlot::Lines, |r| {
        r.is_some_and(|r| r.commits.len() == 2)
    });
    paint(&mut app);
    app.press_commit(CommitTarget::History(
        HistorySlot::File,
        HistoryTarget::Commit(0),
    ));
    paint(&mut app);
    assert_eq!(
        app.history_mode(HistorySlot::File),
        Some(&HistoryMode::File(file.clone()))
    );
    assert_eq!(
        app.history_mode(HistorySlot::Lines),
        Some(&HistoryMode::Lines {
            path: file.clone(),
            start: 1,
            end: 1,
        })
    );
    let parts = app.commit_parts();
    assert!(parts.histories[HistorySlot::File.index()].is_some());
    assert!(parts.histories[HistorySlot::Lines.index()].is_some());
    let _ = std::fs::remove_dir_all(&root);
}

/// 文件历史和行历史默认关闭：设置里没开启时不自动显示，命令也只提示；在设置中开启后才跟着
/// 文件和光标打开，再次关闭后收起。
#[test]
fn file_and_line_history_are_off_by_default_until_enabled_in_settings() {
    let Some((mut app, root)) = history_app("git-history-settings-off", 40, false) else {
        return;
    };
    app.run_action(Action::ShowCommit);
    let file = root.join("src/login.rs");
    app.open_path(&file);
    paint(&mut app);
    // 默认关闭：打开文件、进入提交视图都不显示文件历史和行历史。
    assert_eq!(app.config.git_file_history, None);
    assert_eq!(app.config.git_line_history, None);
    paint(&mut app);
    assert_eq!(app.history_mode(HistorySlot::File), None);
    assert_eq!(app.history_mode(HistorySlot::Lines), None);
    assert!(
        app.git
            .commit
            .histories
            .get(HistorySlot::File)
            .recent
            .is_none()
    );
    assert!(
        app.git
            .commit
            .histories
            .get(HistorySlot::Lines)
            .recent
            .is_none()
    );
    let parts = app.commit_parts();
    assert!(parts.histories[HistorySlot::File.index()].is_none());
    assert!(parts.histories[HistorySlot::Lines.index()].is_none());

    // 显式命令：设置中没开启时不打开面板，提示先在设置中开启。
    app.status.message = None;
    app.git_file_history(&file);
    assert_eq!(app.history_mode(HistorySlot::File), None);
    assert_eq!(
        app.status.message.as_deref(),
        Some("文件历史已在设置中关闭")
    );
    app.status.message = None;
    app.git_selection_history();
    assert_eq!(app.history_mode(HistorySlot::Lines), None);
    assert_eq!(app.status.message.as_deref(), Some("行历史已在设置中关闭"));

    // 在设置中开启：文件历史、行历史跟着当前文件和光标自动打开。
    enable_file_and_line_history(&mut app);
    paint(&mut app);
    history_wait_slot(&mut app, HistorySlot::File, |r| {
        r.is_some_and(|r| r.commits.len() == 2)
    });
    history_wait_slot(&mut app, HistorySlot::Lines, |r| {
        r.is_some_and(|r| r.commits.len() == 2)
    });
    let parts = app.commit_parts();
    assert!(parts.histories[HistorySlot::File.index()].is_some());
    assert!(parts.histories[HistorySlot::Lines.index()].is_some());

    // 关掉行历史：行历史面板收起、清空，文件历史面板还在。
    app.settings_toggle(Setting::GitLineHistory);
    paint(&mut app);
    assert_eq!(app.history_mode(HistorySlot::Lines), None);
    assert!(
        app.git
            .commit
            .histories
            .get(HistorySlot::Lines)
            .recent
            .is_none()
    );
    let parts = app.commit_parts();
    assert!(parts.histories[HistorySlot::Lines.index()].is_none());
    assert!(parts.histories[HistorySlot::File.index()].is_some());

    // 再关掉文件历史：文件历史也收起。
    app.settings_toggle(Setting::GitFileHistory);
    paint(&mut app);
    assert_eq!(app.history_mode(HistorySlot::File), None);
    assert!(app.commit_parts().histories[HistorySlot::File.index()].is_none());
    let _ = std::fs::remove_dir_all(&root);
}
