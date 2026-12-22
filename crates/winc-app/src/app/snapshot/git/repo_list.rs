//! 仓库列表的测试：嵌套的仓库、手动添加、从列表中移除，以及附加目录中的仓库。

use std::time::{Duration, Instant};

use super::*;

/// 在 `dir` 下建一个只有 `src/main.rs` 的仓库，返回它经过符号链接解析后的路径。
fn repo_at(dir: &Path) -> Option<PathBuf> {
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();
    make_repo(dir).then(|| winc_config::files::canonicalize(dir).unwrap())
}

/// 打开 `dir` 并开启 Git，只查找一层子目录；git 不可用时返回 `None`。
fn open_shallow(dir: &Path) -> Option<App> {
    let mut app = app_with(dir, false);
    app.config.repository_scan_depth = Some(1);
    app.settings_toggle(Setting::GitModule);
    if git_unusable(&app) {
        return None;
    }
    settle(&mut app, |app| !app.git_scanning());
    Some(app)
}

/// 收取后台结果，直到 `done` 成立或超时。
fn settle(app: &mut App, done: impl Fn(&App) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        app.poll_git();
        if done(app) || Instant::now() > deadline {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn an_unreachable_repository_keeps_its_draft() {
    let mut app = blank_app(false);
    let target = winc_backend::Target::new("git-unreachable").unwrap();
    let root = winc_backend::virtual_path(&target, b"/project");
    app.editor.open_folder_later(&root).unwrap();
    app.config.git_enabled = Some(true);
    app.git.repositories.push(root.clone());
    app.git.root = Some(root.clone());
    app.git.commit.message.set_text("写了一半");

    app.git_rediscover();
    settle(&mut app, |app| !app.git_scanning());
    assert!(!app.git_scanning(), "background scan should finish");
    assert_eq!(app.git.repositories, std::slice::from_ref(&root));
    assert_eq!(app.git.root, Some(root));
    assert_eq!(app.git.commit.message.text(), "写了一半");
}

#[test]
fn nested_repositories_join_the_list_and_are_not_the_parent_s_changes() {
    let dir = search_folder("git-repo-list-nested");
    let Some(outer) = repo_at(&dir) else {
        return;
    };
    // 外层仓库提交以后才建的内层仓库：外层只把它看作一个未跟踪的目录。
    let Some(inner) = repo_at(&dir.join("libs/inner")) else {
        return;
    };
    let Some(mut app) = open_shallow(&outer) else {
        return;
    };
    // 只查找一层时找不到 `libs/inner`：它由读外层仓库的状态时发现。
    settle(&mut app, |app| app.git.repositories.contains(&inner));
    assert_eq!(app.git.repositories, [outer.clone(), inner.clone()]);
    assert_eq!(app.git.root.as_ref(), Some(&outer));
    let status = app.git.status.as_ref().unwrap();
    assert_eq!(status.nested, std::slice::from_ref(&inner));
    let entries = status.entries.iter();
    assert!(entries.clone().all(|e| !e.path.starts_with(&inner)));
    assert!(entries.clone().any(|e| e.path.ends_with("src/new.rs")));

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn nested_repo_supports_tree_git_submenu_pull_and_log_switching() {
    use crate::app::input::context_menu::{MenuCommand, MenuEntry, MenuTarget};

    let dir = search_folder("git-repo-list-actions");
    let remote_dir = search_folder("git-repo-list-actions-remote");
    let Some(outer) = repo_at(&dir) else {
        return;
    };
    let inner_dir = dir.join("libs/inner");
    let Some(inner) = repo_at(&inner_dir) else {
        return;
    };
    // 给子仓建一个本地裸远程并推进一个新提交，验证在主仓视角下可直接拉取子仓。
    let bare = remote_dir.join("inner-remote.git");
    git_in(
        &remote_dir,
        &["init", "--bare", "-b", "main", bare.to_str().unwrap()],
    );
    git_in(&inner, &["remote", "add", "origin", bare.to_str().unwrap()]);
    git_in(&inner, &["push", "-u", "origin", "HEAD"]);
    let clone = remote_dir.join("inner-other");
    git_in(
        &remote_dir,
        &["clone", bare.to_str().unwrap(), clone.to_str().unwrap()],
    );
    git_in(&clone, &["config", "user.name", "Test"]);
    git_in(&clone, &["config", "user.email", "test@example.com"]);
    git_in(&clone, &["config", "commit.gpgsign", "false"]);
    std::fs::write(clone.join("pulled.txt"), "from upstream\n").unwrap();
    git_in(&clone, &["add", "pulled.txt"]);
    git_in(&clone, &["commit", "-m", "upstream commit"]);
    git_in(&clone, &["push"]);

    let Some(mut app) = open_shallow(&outer) else {
        return;
    };
    settle(&mut app, |app| app.git.repositories.contains(&inner));
    assert_eq!(app.git.root.as_ref(), Some(&outer));

    // 文件树右键子仓及其子目录：提供 Git 子菜单，含拉取/获取/推送/显示 Git 日志。
    let inner_src = inner.join("src");
    app.open_context_menu(MenuTarget::Tree(Some(inner_src.clone())), (20.0, 20.0));
    let entries = &app.overlays.context_menu.as_ref().unwrap().entries;
    let git_items = entries
        .iter()
        .find_map(|e| match e {
            MenuEntry::Submenu(title, items) if title == winc_i18n::t!("menu-git") => Some(items),
            _ => None,
        })
        .expect("Git submenu should appear on nested repo directory");
    let has = |cmd: MenuCommand| {
        git_items
            .iter()
            .any(|e| matches!(e, MenuEntry::Item(c, true) if *c == cmd))
    };
    assert!(has(MenuCommand::GitPull));
    assert!(has(MenuCommand::GitFetch));
    assert!(has(MenuCommand::GitPush));
    assert!(has(MenuCommand::GitAction(Action::GitShowLog)));
    app.overlays.context_menu = None;

    // 直接对子仓子目录执行「拉取」，无需先切当前仓库。
    app.run_tree_command(MenuCommand::GitPull, Some(inner_src));
    settle(&mut app, |app| app.git.branch.running.is_none());
    assert!(
        inner.join("pulled.txt").exists(),
        "sub-repo pull should fast-forward pulled.txt"
    );
    assert_eq!(app.git.root.as_ref(), Some(&outer));

    // 多仓库时 Git 日志提供仓库下拉，可从主仓直接切到子仓看日志。
    app.git_show_log();
    use crate::app::git::log::{LogPill, LogTarget};
    app.press_log(LogTarget::Filter(LogPill::Repo));
    app.picker_accept(); // 全部仓库
    assert!(app.log_view().unwrap().repositories.is_empty());
    app.reload_log(app.log_doc().unwrap().id); // 后台刷新不应丢失尚未应用的勾选。
    app.apply_log_choices();
    assert_eq!(app.log_view().unwrap().repositories, app.git.repositories);
    app.git_show_log_for(inner.clone());
    assert_eq!(app.git.root.as_ref(), Some(&inner));
    assert!(app.log_view().unwrap().repositories.is_empty());
    assert_eq!(app.active_log_root(), Some(inner.as_path()));

    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::remove_dir_all(&remote_dir).unwrap();
}

#[test]
fn nested_repo_ignored_by_parent_uses_its_own_gitignore_boundary() {
    let dir = search_folder("git-repo-list-ignored-boundary");
    let Some(outer) = repo_at(&dir) else {
        return;
    };
    std::fs::write(outer.join(".gitignore"), "/inner/\n/tmp/\n").unwrap();
    git_in(&outer, &["add", ".gitignore"]);
    git_in(&outer, &["commit", "-m", "ignore inner and tmp"]);
    std::fs::create_dir_all(outer.join("tmp")).unwrap();
    std::fs::write(outer.join("tmp/junk.txt"), "ignored\n").unwrap();

    let Some(inner) = repo_at(&outer.join("inner")) else {
        return;
    };
    std::fs::write(inner.join(".gitignore"), "/target/\n").unwrap();
    git_in(&inner, &["add", ".gitignore"]);
    git_in(&inner, &["commit", "-m", "ignore target"]);
    std::fs::create_dir_all(inner.join("target")).unwrap();
    std::fs::write(inner.join("target/out.bin"), "ignored\n").unwrap();

    let Some(mut app) = open_shallow(&outer) else {
        return;
    };
    settle(&mut app, |app| {
        app.git.repositories.contains(&inner) && app.git.summaries_version() > 0
    });
    assert_eq!(app.git.root.as_ref(), Some(&outer));

    let outer_tmp = outer.join("tmp/junk.txt");
    let inner_src = inner.join("src/main.rs");
    let inner_target = inner.join("target/out.bin");

    // 主仓为活动仓库时：父仓 .gitignore 不穿透进独立子仓，子仓按自己的 .gitignore 灰显。
    assert!(!app.git.is_ignored(&inner));
    assert!(!app.git.is_ignored(&inner_src));
    assert!(app.git.is_ignored(&inner_target));
    assert!(app.git.is_ignored(&outer_tmp));

    // 切换活动仓库到子仓后，主仓和子仓各自的忽略状态仍保持正确。
    app.git_set_root(Some(inner.clone()));
    settle(&mut app, |app| app.git.status.is_some());
    assert!(!app.git.is_ignored(&inner));
    assert!(!app.git.is_ignored(&inner_src));
    assert!(app.git.is_ignored(&inner_target));
    assert!(app.git.is_ignored(&outer_tmp));

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn renaming_a_repository_invalidates_stale_menu_caches_and_log_follow() {
    let dir = search_folder("git-repo-list-rename-cleanup");
    let Some(repo_a) = repo_at(&dir.join("a")) else {
        return;
    };
    let Some(repo_b) = repo_at(&dir.join("b")) else {
        return;
    };
    std::fs::write(repo_a.join("untracked.txt"), "hi\n").unwrap();

    let Some(mut app) = open_shallow(&dir) else {
        return;
    };
    settle(&mut app, |app| {
        app.git.repositories.contains(&repo_a)
            && app.git.repositories.contains(&repo_b)
            && app.git.status.is_some()
    });
    app.git_set_root(Some(repo_a.clone()));
    settle(&mut app, |app| app.git.status.is_some());

    // 模拟打开了仓库 A 的分支菜单与文件历史标签。
    app.overlays.context_menu = Some(crate::app::input::context_menu::ContextMenu {
        log_root: None,
        target: MenuTarget::BranchOps(0),
        entries: Vec::new(),
        branches: Vec::new(),
        stashes: Vec::new(),
        recent: Vec::new(),
        popup: None,
    });
    app.git_file_history(&repo_a.join("src/main.rs"));

    // 外部把仓库 A 重命名为 C 后触发重新发现。
    let repo_c = dir.join("c");
    std::fs::rename(&repo_a, &repo_c).unwrap();
    app.git_rediscover();
    settle(&mut app, |app| !app.git_scanning());

    // P1：旧仓库的分支菜单已关闭，不会在切换后的新仓库执行操作。
    assert!(app.overlays.context_menu.is_none());
    assert_ne!(app.git.root.as_ref(), Some(&repo_a));
    assert!(!app.git.repositories.contains(&repo_a));

    // P2：旧仓库的 summaries 缓存已清理，原路径新建普通目录后不会残留旧仓库的文件树标记。
    std::fs::create_dir_all(&repo_a).unwrap();
    assert_eq!(app.git.change_of(&repo_a), None);

    // P2：在旧文件历史标签上触发 follow_log_root 不会重新激活已消失的仓库 A。
    app.follow_log_root();
    assert_ne!(app.git.root.as_ref(), Some(&repo_a));

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn multi_repo_push_dialog_and_batch_fetch_work_across_repositories() {
    use crate::app::git::form::FormKind;
    use winc_layout::DialogPart;

    let dir = search_folder("git-multi-repo-push-fetch");
    let remotes = dir.join("_remotes");
    std::fs::create_dir_all(&remotes).unwrap();

    let setup = |name: &str| -> Option<(PathBuf, PathBuf)> {
        let repo = repo_at(&dir.join(name))?;
        let bare = remotes.join(format!("{name}.git"));
        git_in(&remotes, &["init", "--bare", bare.to_str().unwrap()]);
        git_in(&repo, &["remote", "add", "origin", bare.to_str().unwrap()]);
        let branch = String::from_utf8(
            std::process::Command::new("git")
                .args(["-C", repo.to_str().unwrap(), "branch", "--show-current"])
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();
        let branch = branch.trim().to_owned();
        git_in(&repo, &["push", "-u", "origin", &branch]);
        Some((repo, bare))
    };

    let Some((frontend, frontend_bare)) = setup("frontend") else {
        return;
    };
    let Some((backend, backend_bare)) = setup("backend") else {
        return;
    };
    let Some((docs, _docs_bare)) = setup("docs") else {
        return;
    };

    // frontend 领先 1 个提交，backend 领先 2 个提交，docs 与远程一致。
    std::fs::write(frontend.join("ui.txt"), "v1\n").unwrap();
    git_in(&frontend, &["add", "ui.txt"]);
    git_in(&frontend, &["commit", "-m", "feat: web dashboard"]);

    std::fs::write(backend.join("api.txt"), "v1\n").unwrap();
    git_in(&backend, &["add", "api.txt"]);
    git_in(&backend, &["commit", "-m", "feat: add user api"]);
    std::fs::write(backend.join("auth.txt"), "v2\n").unwrap();
    git_in(&backend, &["add", "auth.txt"]);
    git_in(&backend, &["commit", "-m", "fix: token expiry"]);

    let Some(mut app) = open_shallow(&dir) else {
        return;
    };
    settle(&mut app, |app| {
        app.git.repositories.contains(&frontend)
            && app.git.repositories.contains(&backend)
            && app.git.repositories.contains(&docs)
            && app.git.status.is_some()
    });
    app.git_set_root(Some(frontend.clone()));
    settle(&mut app, |app| {
        app.git.status.is_some() && !app.git.branches.is_empty() && !app.git.remotes.is_empty()
    });

    // 打开多仓库选择器：顶部应显示全局操作栏（拉取/推送/获取/新建分支/新建工作树）与各仓库状态。
    app.switch_location(true);
    assert!(app.picker_has_actions());
    shoot_if_asked(&mut app, "ui-2558-repo-picker");
    app.close_picker();

    // 打开多仓库「推送提交」对话框：应统一列出全部 3 个仓库（有待推提交的排前面并默认勾选）。
    app.push_to();
    settle(&mut app, |app| app.overlays.form_dialog.is_some());
    {
        let dialog = app.overlays.form_dialog.as_ref().unwrap();
        let FormKind::Transfer(form) = &dialog.kind else {
            panic!("expected transfer form");
        };
        assert!(form.is_multi_push());
        assert_eq!(form.repos.len(), 3);
        let checked_names: Vec<&str> = form
            .repos
            .iter()
            .filter(|r| r.checked)
            .map(|r| r.name.as_str())
            .collect();
        assert!(checked_names.contains(&"frontend"));
        assert!(checked_names.contains(&"backend"));
        assert_eq!(form.checked_repo_count(), 2);
        let docs_entry = form.repos.iter().find(|r| r.name == "docs").unwrap();
        assert!(!docs_entry.checked);
        assert_eq!(docs_entry.commits.total, 0);
    }
    shoot_if_asked(&mut app, "ui-2558-multi-repo-push");

    // 取消勾选再重新勾选第一个仓库。
    let layout = app.dialog_layout();
    let repo0 = layout
        .options
        .iter()
        .find(|(p, _)| *p == DialogPart::PushRepo(0))
        .unwrap()
        .1;
    app.click_form_dialog(repo0.x + 8.0, repo0.y + repo0.h / 2.0);
    {
        let FormKind::Transfer(form) = &app.overlays.form_dialog.as_ref().unwrap().kind else {
            panic!("expected transfer form");
        };
        assert!(!form.repos[0].checked);
        assert_eq!(form.checked_repo_count(), 1);
    }
    app.click_form_dialog(repo0.x + 8.0, repo0.y + repo0.h / 2.0);

    // 确认推送：frontend 和 backend 应同步推送至各自远程。
    app.submit_form_dialog();
    settle(&mut app, |app| {
        app.overlays.form_dialog.is_none() && app.git.branch.running.is_none()
    });
    let head_of = |path: &Path| {
        String::from_utf8(
            std::process::Command::new("git")
                .args(["-C", path.to_str().unwrap(), "rev-parse", "HEAD"])
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap()
        .trim()
        .to_owned()
    };
    assert_eq!(head_of(&frontend), head_of(&frontend_bare));
    assert_eq!(head_of(&backend), head_of(&backend_bare));

    // 在另一个克隆中向 backend 远程推入新提交，然后在 frontend 激活状态下执行全局 GitFetch，
    // backend 的远程跟踪分支应同步更新。
    let other_clone = dir.join("_backend_clone");
    git_in(
        &dir,
        &[
            "clone",
            "-q",
            backend_bare.to_str().unwrap(),
            other_clone.to_str().unwrap(),
        ],
    );
    git_in(&other_clone, &["config", "user.name", "Test"]);
    git_in(&other_clone, &["config", "user.email", "test@example.com"]);
    std::fs::write(other_clone.join("remote.txt"), "from remote\n").unwrap();
    git_in(&other_clone, &["add", "remote.txt"]);
    git_in(&other_clone, &["commit", "-m", "feat: remote update"]);
    git_in(&other_clone, &["push", "-q"]);
    let expected_remote_head = head_of(&other_clone);

    app.run_branch_command(MenuCommand::GitFetch);
    settle(&mut app, |app| app.git.branch.running.is_none());

    let fetched_oid = String::from_utf8(
        std::process::Command::new("git")
            .args(["-C", backend.to_str().unwrap(), "rev-parse", "@{upstream}"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_owned();
    assert_eq!(fetched_oid, expected_remote_head);

    std::fs::remove_dir_all(&dir).unwrap();
}
