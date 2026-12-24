//! 提交视图中贮藏列表的测试。

use super::*;
use crate::app::StashLine;
use crate::app::scroll::ScrollTarget;

#[test]
fn stashes_are_grouped_by_repository_when_showing_all_repositories() {
    let Some((mut app, a, b)) = super::others::two_repositories("git-stash-multi-repo", false)
    else {
        return;
    };
    // 当前仓库与其他仓库各有一条储藏。
    git_in(&a, &["stash", "push", "-u", "-qm", "current repo stash"]);
    git_in(&b, &["stash", "push", "-u", "-qm", "other repo stash"]);
    app.state.commit_all_repositories = Some(true);
    app.git_refresh();
    app.run_action(Action::ShowCommit);
    history_wait(&mut app, |app| {
        app.git.stashes.len() == 1
            && app
                .git
                .other_stashes
                .get(&b)
                .is_some_and(|stashes| stashes.len() == 1)
    });
    paint(&mut app);

    // 储藏面板出现并显示两个仓库的总数；展开面板。
    let (head, _) = app
        .hits
        .commit
        .iter()
        .find(|(_, target)| *target == CommitTarget::Stashes)
        .copied()
        .unwrap();
    click(&mut app, (head.x + 12.0, head.y + head.h / 2.0));
    app.git.commit.stashes.motion = None;
    paint(&mut app);

    let b_repo = app
        .git
        .repositories
        .iter()
        .position(|root| root == &b)
        .unwrap();
    let lines = app.stash_lines();
    assert!(
        matches!(
            lines.first(),
            Some(StashLine::Repo {
                repo: None,
                open: true,
                count: 1
            })
        ),
        "当前仓库应排在最前并单独成节：{lines:?}"
    );
    assert!(lines.iter().any(|line| matches!(line, StashLine::Stash(0))));
    assert!(lines.iter().any(|line| matches!(
        line,
        StashLine::Repo {
            repo: Some(repo),
            open: true,
            count: 1
        } if *repo == b_repo
    )));
    assert!(lines.iter().any(|line| matches!(
        line,
        StashLine::OtherStash { repo, index: 0 } if *repo == b_repo
    )));

    // 点击另一个仓库的储藏行：预览标签记录所在仓库，其文件列在这一行下面。
    let (other_row, _) = app
        .hits
        .commit
        .iter()
        .find(|(_, target)| *target == CommitTarget::OtherStash(b_repo, 0))
        .copied()
        .unwrap();
    click(
        &mut app,
        (other_row.x + 12.0, other_row.y + other_row.h / 2.0),
    );
    history_wait(&mut app, |app| {
        app.listed_peek().is_some_and(|view| {
            view.root.as_deref() == Some(b.as_path())
                && app
                    .git
                    .other_stashes
                    .get(&b)
                    .is_some_and(|stashes| stashes.first().is_some_and(|s| s.oid == view.oid))
        })
    });
    app.git.commit.stashes.motion = None;
    paint(&mut app);
    assert!(
        app.hits
            .commit
            .iter()
            .any(|(_, target)| *target == CommitTarget::StashFile(0)),
        "另一个仓库的储藏文件应列在行下面并可命中"
    );

    // 点击仓库分节标题折叠这一节，该仓库的储藏行随之隐藏。
    let (repo_head, _) = app
        .hits
        .commit
        .iter()
        .find(|(_, target)| *target == CommitTarget::StashRepo(Some(b_repo)))
        .copied()
        .unwrap();
    click(
        &mut app,
        (repo_head.x + 12.0, repo_head.y + repo_head.h / 2.0),
    );
    let folded = app.stash_lines();
    assert!(folded.iter().any(|line| matches!(
        line,
        StashLine::Repo {
            repo: Some(repo),
            open: false,
            count: 1
        } if *repo == b_repo
    )));
    assert!(
        !folded
            .iter()
            .any(|line| matches!(line, StashLine::OtherStash { .. })),
        "折叠后不应再列出该仓库的储藏"
    );
    let _ = std::fs::remove_dir_all(a.parent().unwrap());
}

#[test]
fn drop_all_stashes_confirms_the_list_and_leaves_a_new_stash() {
    let Some((mut app, root)) = git_app("git-drop-stashes", false) else {
        return;
    };
    let path = root.join("src/main.rs");
    let stash = |name: &str| {
        std::fs::write(&path, format!("{name}\n")).unwrap();
        git_in(&root, &["stash", "push", "-qm", name]);
    };
    for name in ["first", "second", "third"] {
        stash(name);
    }
    app.git_refresh();
    app.run_action(Action::ShowCommit);
    paint(&mut app);
    let (head, _) = app
        .hits
        .commit
        .iter()
        .find(|(_, target)| *target == CommitTarget::Stashes)
        .copied()
        .unwrap();
    app.on_mouse_move(head.x + 12.0, head.y + head.h / 2.0);
    paint(&mut app);
    let (button, _) = app
        .hits
        .commit
        .iter()
        .find(|(_, target)| *target == CommitTarget::StashDropAll)
        .copied()
        .unwrap();
    click(
        &mut app,
        (button.x + button.w / 2.0, button.y + button.h / 2.0),
    );
    assert_eq!(
        app.overlays.alert.as_ref().unwrap().message,
        winc_i18n::t!("git-stash-drop-all-confirm", count = 3)
    );

    git_in(&root, &["stash", "drop", "-q", "stash@{1}"]);
    stash("new");
    app.git_refresh();
    assert!(app.alert_key(&Key::Named(NamedKey::Enter), false));
    assert_eq!(app.git.stashes.len(), 1);
    assert!(app.git.stashes[0].message.ends_with("new"));

    app.confirm_drop_all_stashes();
    let other = search_folder("git-drop-stashes-other");
    assert!(make_repo(&other));
    let started = app.git.branch.started;
    app.git_set_root(Some(other));
    assert!(app.alert_key(&Key::Named(NamedKey::Enter), false));
    assert_eq!(app.git.branch.started, started);
    app.git_set_root(Some(root.clone()));
    assert_eq!(app.git.stashes.len(), 1);

    app.confirm_drop_all_stashes();
    assert!(app.alert_key(&Key::Named(NamedKey::Enter), false));
    assert!(app.git.stashes.is_empty());
}

#[test]
fn stash_lists_all_files_with_tree_mode_and_scrolling() {
    let Some((mut app, root)) = git_app("git-stash-tree-scroll", false) else {
        return;
    };
    let rel_files = [
        "root_a.txt",
        "src/components/alpha.js",
        "src/components/beta.js",
        "src/components/gamma.js",
        "src/components/sub/delta.js",
        "src/components/sub/epsilon.js",
        "src/utils/one.js",
        "src/utils/two.js",
        "src/utils/three.js",
        "docs/readme.md",
    ];
    for rel in rel_files {
        let full = root.join(rel);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&full, format!("content of {rel}\n")).unwrap();
    }
    git_in(&root, &["stash", "push", "-u", "-qm", "many files"]);

    app.git_refresh();
    app.run_action(Action::ShowCommit);
    paint(&mut app);

    // 展开储藏面板。
    let (head, _) = app
        .hits
        .commit
        .iter()
        .find(|(_, target)| *target == CommitTarget::Stashes)
        .copied()
        .unwrap();
    click(&mut app, (head.x + 12.0, head.y + head.h / 2.0));
    app.git.commit.stashes.motion = None;
    paint(&mut app);

    // 点击储藏加载并展开其全部文件。
    let (stash_row, _) = app
        .hits
        .commit
        .iter()
        .find(|(_, target)| *target == CommitTarget::Stash(0))
        .copied()
        .unwrap();
    click(
        &mut app,
        (stash_row.x + 12.0, stash_row.y + stash_row.h / 2.0),
    );
    // `make_repo` 自带 `src/main.rs` 与 `src/new.rs` 两处更改，加上新写入的 10 个文件共 12 个。
    let expected_files = rel_files.len() + 2;
    history_wait(&mut app, |app| {
        app.listed_peek()
            .is_some_and(|view| view.files.len() == expected_files)
    });
    app.git.commit.stashes.motion = None;
    paint(&mut app);

    // 默认平铺模式：全部 12 个文件完整列出，不再截断为 5 个 + 「还有 N 个文件」。
    assert!(app.stash_files_flat());
    let flat_lines = app.stash_lines();
    let flat_file_count = flat_lines
        .iter()
        .filter(|line| matches!(line, StashLine::File { .. }))
        .count();
    assert_eq!(flat_file_count, expected_files);
    assert_eq!(flat_lines.len(), expected_files + 1);

    // 行数超出自动高度上限时支持组内滚动和滚动条拖拽。
    let max_scroll = app.stash_max_scroll();
    assert!(max_scroll > 0.0, "应允许在储藏面板内滚动查看全部文件");
    let rows = app.stash_rows_area().unwrap();
    assert_eq!(
        app.scroll_target_at(rows.x + 20.0, rows.y + 10.0),
        ScrollTarget::CommitStashes
    );
    app.scroll_target_by(
        ScrollTarget::CommitStashes,
        (rows.x + 20.0, rows.y + 10.0),
        false,
        (0.0, -200.0),
    );
    assert!(app.git.commit.stashes.scroll > 0.0);
    // 在储藏面板右边缘拖动滚动条可把滚动位置拖回顶部。
    let bar_x = rows.right() - 2.0;
    app.on_mouse_move(bar_x, rows.bottom() - 4.0);
    app.on_mouse_down(MouseButton::Left);
    app.on_mouse_move(bar_x, rows.y + 2.0);
    app.on_mouse_up(MouseButton::Left);
    assert_eq!(app.git.commit.stashes.scroll, 0.0);
    // 再滚到底部后，最后一个文件应可见并可点击命中。
    app.scroll_target_by(
        ScrollTarget::CommitStashes,
        (rows.x + 20.0, rows.y + 10.0),
        false,
        (0.0, -400.0),
    );
    paint(&mut app);
    assert!(
        app.hits
            .commit
            .iter()
            .any(|(_, target)| *target == CommitTarget::StashFile(expected_files - 1)),
        "滚动到底部后应渲染并命中最后一个文件"
    );

    // 点击标题上的切换按钮切换到树形显示。
    let (layout_btn, _) = app
        .hits
        .commit
        .iter()
        .find(|(_, target)| *target == CommitTarget::StashLayout)
        .copied()
        .unwrap();
    click(
        &mut app,
        (
            layout_btn.x + layout_btn.w / 2.0,
            layout_btn.y + layout_btn.h / 2.0,
        ),
    );
    app.git.commit.stashes.motion = None;
    paint(&mut app);

    assert!(!app.stash_files_flat());
    assert_eq!(app.state.stash_files_tree, Some(true));
    let tree_lines = app.stash_lines();
    let tree_dirs: Vec<_> = tree_lines
        .iter()
        .enumerate()
        .filter_map(|(idx, line)| match line {
            StashLine::Dir { dir, open, .. } => Some((idx, dir.clone(), *open)),
            _ => None,
        })
        .collect();
    let tree_file_count = tree_lines
        .iter()
        .filter(|line| matches!(line, StashLine::File { .. }))
        .count();
    assert!(!tree_dirs.is_empty(), "树形模式下应包含目录节点");
    assert_eq!(
        tree_file_count, expected_files,
        "树形模式下也应列出全部文件"
    );

    // 滚动到顶部并点击第一个目录行，验证目录折叠与重新展开。
    app.git.commit.stashes.scroll = 0.0;
    paint(&mut app);
    let (first_dir_idx, first_dir_name, first_dir_open) = tree_dirs[0].clone();
    assert!(first_dir_open);
    let (dir_rect, _) = app
        .hits
        .commit
        .iter()
        .find(|(_, target)| *target == CommitTarget::StashDir(first_dir_idx))
        .copied()
        .unwrap();
    click(&mut app, (dir_rect.x + 12.0, dir_rect.y + dir_rect.h / 2.0));
    let folded_lines = app.stash_lines();
    assert!(
        folded_lines.len() < tree_lines.len(),
        "折叠目录后可见行数应减少"
    );
    assert!(folded_lines.iter().any(|line| matches!(
        line,
        StashLine::Dir { dir, open: false, .. } if dir == &first_dir_name
    )));

    // 打开该折叠目录下的某个文件时，自动展开父目录。
    let target_file = app
        .listed_peek()
        .unwrap()
        .files
        .iter()
        .position(|(file, ..)| {
            file.path
                .strip_prefix(&root)
                .is_ok_and(|rel| rel.starts_with(&first_dir_name))
        })
        .unwrap();
    app.press_commit(CommitTarget::StashFile(target_file));
    assert!(app.stash_lines().iter().any(|line| matches!(
        line,
        StashLine::Dir { dir, open: true, .. } if dir == &first_dir_name
    )));
}

#[test]
fn stash_lists_all_stashes_and_scrolls_when_many() {
    let Some((mut app, root)) = git_app("git-stash-many-scroll", false) else {
        return;
    };
    let path = root.join("src/main.rs");
    for i in 0..10 {
        std::fs::write(&path, format!("stash {i}\n")).unwrap();
        git_in(&root, &["stash", "push", "-qm", &format!("stash-{i}")]);
    }
    app.git_refresh();
    app.run_action(Action::ShowCommit);
    paint(&mut app);

    let (head, _) = app
        .hits
        .commit
        .iter()
        .find(|(_, target)| *target == CommitTarget::Stashes)
        .copied()
        .unwrap();
    click(&mut app, (head.x + 12.0, head.y + head.h / 2.0));
    app.git.commit.stashes.motion = None;
    paint(&mut app);

    let lines = app.stash_lines();
    assert_eq!(lines.len(), 10, "应列出全部 10 条储藏，不截断");
    assert!(
        app.stash_max_scroll() > 0.0,
        "储藏条数超过自动高度上限时应在组内滚动"
    );

    // 储藏数量较多（两位数）时，标题行树形/列表切换按钮在非悬停态与悬停态的横坐标应一致。
    let (layout_idle, _) = app
        .hits
        .commit
        .iter()
        .find(|(_, target)| *target == CommitTarget::StashLayout)
        .copied()
        .unwrap();
    app.on_mouse_move(head.x + 12.0, head.y + head.h / 2.0);
    paint(&mut app);
    let (layout_hover, _) = app
        .hits
        .commit
        .iter()
        .find(|(_, target)| *target == CommitTarget::StashLayout)
        .copied()
        .unwrap();
    assert!(
        (layout_idle.x - layout_hover.x).abs() < 0.5,
        "悬停标题行时树形/列表切换按钮不应水平跳动"
    );

    // 首次点击位于可视区域底部的储藏（第 7 条，索引 7）：此前无预览标签，diff 返回后应自动滚出首个文件。
    app.git.commit.stashes.scroll = 0.0;
    paint(&mut app);
    let (bottom_stash, _) = app
        .hits
        .commit
        .iter()
        .find(|(_, target)| *target == CommitTarget::Stash(7))
        .copied()
        .unwrap();
    click(
        &mut app,
        (bottom_stash.x + 12.0, bottom_stash.y + bottom_stash.h / 2.0),
    );
    history_wait(&mut app, |app| {
        app.listed_peek()
            .is_some_and(|view| view.oid == app.git.stashes[7].oid)
    });
    assert!(
        app.git.commit.stashes.scroll > 0.0,
        "首次展开底部储藏后应自动滚动使首个文件可见"
    );
    app.git.commit.stashes.motion = None;
    paint(&mut app);
    assert!(
        app.hits
            .commit
            .iter()
            .any(|(_, target)| *target == CommitTarget::StashFile(0)),
        "首次展开后首个文件应处于可见区域内并可命中"
    );

    // 面板收起动画期间不应暴露行交互区域或命中滚动条拖拽。
    let rows = app.stash_rows_area().unwrap();
    let from = app.stash_section_height();
    app.git.commit.stashes.open = false;
    app.git.commit.stashes.motion = Some((
        from,
        crate::app::animation::Clock::frozen(
            std::time::Duration::from_millis(50),
            std::time::Duration::from_millis(200),
        ),
    ));
    paint(&mut app);
    assert!(
        app.stash_rows_area().is_none(),
        "收起动画期间 stash_rows_area 应返回 None"
    );
    app.on_mouse_move(rows.right() - 2.0, rows.y + 8.0);
    app.on_mouse_down(MouseButton::Left);
    assert!(
        !matches!(
            app.pointer.drag,
            crate::app::Drag::Scrollbar {
                bar: crate::app::Scrollbar::CommitStashes,
                ..
            }
        ),
        "收起动画期间不应命中储藏滚动条拖拽"
    );
    app.on_mouse_up(MouseButton::Left);
}
