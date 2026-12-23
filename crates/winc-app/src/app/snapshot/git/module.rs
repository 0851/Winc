//! Git 模块整体的测试：开关、文件树装饰、上下文栏、视图切换、切换目录与损坏的仓库。

use super::*;

/// 仓库 `root` 的日志标签（`path` 为真时是文件历史）；没有打开时为 `None`。
fn log_in<'a>(app: &'a App, root: &Path, path: bool) -> Option<&'a winc_editor::git::log::LogView> {
    let docs = app.editor.documents.iter();
    let mut views = docs.filter_map(|d| d.log.as_deref());
    views.find(|v| v.query.path.is_some() == path && v.root.as_deref() == Some(root))
}

/// 每个仓库的 Git 日志是各自的标签：换仓库时打开那个仓库的日志，原仓库的日志留在原处；
/// 文件历史留在它的仓库，切到它时跟回去。
#[test]
fn each_repository_keeps_its_own_log_tab() {
    let dir = search_folder("git-log-repositories");
    let (a, b) = (dir.join("a"), dir.join("b"));
    for repo in [&a, &b] {
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/main.rs"), "fn main() {}\n").unwrap();
        if !make_repo(repo) {
            return;
        }
    }
    for (repo, subject) in [(&a, "in a"), (&b, "in b")] {
        git_in(repo, &["commit", "-q", "--allow-empty", "-m", subject]);
    }
    let mut app = app_with(&dir, false);
    app.config.repository_scan_depth = Some(1);
    app.settings_toggle(Setting::GitModule);
    if git_unusable(&app) {
        return;
    }
    let dir = app.editor.root().unwrap().to_path_buf();
    let (a, b) = (dir.join("a"), dir.join("b"));
    assert_eq!(app.git.root.as_ref(), Some(&a));

    let settle = |app: &mut App, done: &dyn Fn(&App) -> bool| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline && !done(app) {
            paint(app);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };
    let subject = |app: &App, root: &Path, path: bool| {
        log_in(app, root, path)
            .and_then(|v| v.commits.first())
            .map(|c| c.subject.clone())
    };

    app.open_log_history(&a.join("src/main.rs"), None);
    settle(&mut app, &|app| {
        log_in(app, &a, true).is_some_and(|v| !v.commits.is_empty())
    });
    app.run_action(Action::GitShowLog);
    settle(&mut app, &|app| {
        log_in(app, &a, false).is_some_and(|v| !v.commits.is_empty())
    });
    assert_eq!(app.active_log_root(), Some(a.as_path()));
    assert_eq!(subject(&app, &a, false).as_deref(), Some("in a"));
    app.git.log.filter.set_text("in");
    if let Some(view) = app.editor.active_mut().and_then(|d| d.log.as_deref_mut()) {
        view.query.text = "in".into();
    }

    // 在项目列表里换到 b：为 b 打开新的日志标签（默认全部分支并定位到 HEAD），
    // a 的日志标签留在原处，内容和筛选都保留。
    app.git_switch_repository(1);
    settle(&mut app, &|app| {
        app.git.root.as_ref() == Some(&b)
            && app.active_log_root() == Some(b.as_path())
            && subject(app, &b, false).as_deref() == Some("in b")
    });
    assert_eq!(subject(&app, &a, false).as_deref(), Some("in a"));
    assert_eq!(log_in(&app, &a, false).unwrap().query.text, "in");
    let main = log_in(&app, &b, false).unwrap();
    assert_eq!(main.root.as_ref(), Some(&b));
    assert_eq!(subject(&app, &b, false).as_deref(), Some("in b"));
    assert!(main.query.branches.is_empty());
    assert!(main.query.text.is_empty());
    // 选中的是 b 的 `HEAD`，不是之前在 a 里选中的。
    let head = main.details.as_ref().map(|d| d.oid.as_str());
    assert_eq!(head, main.commits.first().map(|c| c.oid.as_str()));
    assert_eq!(app.git.log.filter.text(), "");
    // a 和 b 的日志标签标题不同，文件历史标签也在。
    let title = |app: &App, root: &Path| {
        app.editor
            .documents
            .iter()
            .find(|d| {
                d.log
                    .as_deref()
                    .is_some_and(|v| v.query.path.is_none() && v.root.as_deref() == Some(root))
            })
            .and_then(|d| d.title.clone())
    };
    let (title_a, title_b) = (title(&app, &a).unwrap(), title(&app, &b).unwrap());
    assert!(title_a.ends_with('a'), "{title_a}");
    assert!(title_b.ends_with('b'), "{title_b}");
    assert_ne!(title_a, title_b);
    let count = app
        .editor
        .documents
        .iter()
        .filter(|d| d.log.is_some())
        .count();
    assert_eq!(count, 3);

    // 文件历史仍是 a 的，切到它时当前仓库跟回 a；两个仓库的仓库日志标签都还在。
    assert_eq!(
        log_in(&app, &a, true).and_then(|v| v.root.as_deref()),
        Some(a.as_path())
    );
    let mut docs = app.editor.documents.iter();
    let history = docs.position(|d| d.log.as_deref().is_some_and(|v| v.query.path.is_some()));
    app.editor.active = history;
    app.git_follow_active();
    assert_eq!(app.git.root.as_ref(), Some(&a));
    settle(&mut app, &|app| {
        subject(app, &a, true).as_deref() == Some("first")
    });
    assert_eq!(subject(&app, &a, true).as_deref(), Some("first"));
    assert_eq!(subject(&app, &a, false).as_deref(), Some("in a"));
    assert_eq!(subject(&app, &b, false).as_deref(), Some("in b"));

    // 另一个仓库里同名文件的历史占用同一个标签时，换成那个文件的；两个仓库的日志标签仍在。
    app.git_switch_repository(1);
    app.open_log_history(&b.join("src/main.rs"), None);
    settle(&mut app, &|app| {
        log_in(app, &b, true).is_some_and(|v| !v.commits.is_empty())
    });
    assert_eq!(
        log_in(&app, &b, true).and_then(|v| v.root.as_deref()),
        Some(b.as_path())
    );
    assert!(log_in(&app, &a, true).is_none());
    let count = app
        .editor
        .documents
        .iter()
        .filter(|d| d.log.is_some())
        .count();
    assert_eq!(count, 3);

    // 切回 a 的日志标签时当前仓库跟回 a，筛选文字换成它自己的。
    let a_log = app
        .editor
        .documents
        .iter()
        .find(|d| {
            d.log
                .as_deref()
                .is_some_and(|v| v.query.path.is_none() && v.root.as_deref() == Some(a.as_path()))
        })
        .map(|d| d.id)
        .unwrap();
    app.editor.active = app.editor.index_of(a_log);
    app.git_follow_active();
    assert_eq!(app.git.root.as_ref(), Some(&a));
    paint(&mut app);
    assert_eq!(app.active_log_root(), Some(a.as_path()));
    assert_eq!(app.git.log.filter.text(), "in");

    std::fs::remove_dir_all(&dir).unwrap();
}
/// 截图：每个主题各一张，左侧提交视图、右侧带语法高亮的 Rust 差异（三种改动齐全），
/// 光标与选区在右侧。
#[test]
#[ignore]
fn shoot_themes() {
    const BEFORE: &str = "use std::collections::HashMap;\n\n/// 按名字查用户的缓存。\n#[derive(Debug, Default)]\npub struct Cache {\n    users: HashMap<String, u32>,\n    hits: usize,\n}\n\nimpl Cache {\n    pub fn get(&mut self, name: &str) -> Option<u32> {\n        // 先查缓存\n        let id = self.users.get(name).copied();\n        if id.is_some() {\n            self.hits += 1;\n        }\n        id\n    }\n\n    pub fn clear(&mut self) {\n        self.users.clear();\n    }\n}\n";
    let after = BEFORE
        .replace(
            "hits: usize,\n",
            "hits: usize,\n    misses: usize,\n    limit: Option<usize>,\n",
        )
        .replace(
            "            self.hits += 1;\n",
            "            self.hits += 1;\n        } else {\n            self.misses += 1;\n",
        )
        .replace(
            "    pub fn clear(&mut self) {\n        self.users.clear();\n    }\n",
            "",
        );
    let themes = Themes::built_in();
    for dark in [false, true] {
        for theme in themes.list(dark) {
            let name = theme.id.as_ref();
            let dir = search_folder(&format!("theme-{name}"));
            std::fs::write(dir.join("src/main.rs"), BEFORE).unwrap();
            if !make_repo(&dir) {
                return;
            }
            std::fs::write(dir.join("src/main.rs"), &after).unwrap();
            std::fs::write(dir.join("src/new.rs"), "pub fn new() {}\n").unwrap();
            let mut app = app_with(&dir, dark);
            if dark {
                app.config.dark_theme = Some(name.to_owned());
            } else {
                app.config.light_theme = Some(name.to_owned());
            }
            app.set_theme(if dark {
                winit::window::Theme::Dark
            } else {
                winit::window::Theme::Light
            });
            app.settings_toggle(Setting::GitModule);
            app.run_action(Action::ShowCommit);
            app.edit_field(|f| f.insert("缓存记下没命中的次数"));
            let main = app.editor.root().unwrap().join("src/main.rs");
            let index = app
                .git
                .status
                .as_ref()
                .unwrap()
                .entries
                .iter()
                .position(|e| e.path == main);
            paint(&mut app);
            app.press_commit(CommitTarget::File(index.unwrap()));
            // 在右侧双击选中一个词，光标位于右侧。
            paint(&mut app);
            let view = app.editor.active().unwrap().diff.as_deref().unwrap();
            let parts = app.diff_parts(view);
            let lh = app.fonts.line_height;
            let at = (
                parts.panes[RIGHT].text.x
                    + crate::app::diff::DIFF_TEXT_PAD
                    + app.metrics.cell * 13.3,
                parts.body.y + lh * 12.5,
            );
            double_click(&mut app, at);
            shoot(&mut app, &format!("theme-{name}"));
            // 文件视图加编辑区：文件树与代码并排。
            app.set_sidebar_view(winc_layout::SidebarView::Files);
            app.open_path(&dir.join("src/main.rs"));
            app.focus = Focus::Editor;
            shoot(&mut app, &format!("theme-{name}-editor"));
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

/// 切换目录：旧仓库的分支操作与写了一半的提交信息不带入新目录；旧仓库晚到的结果只在状态栏
/// 提示一句，不在当前目录打开差异，也不改动当前状态。
#[test]
fn switching_folders_leaves_the_old_repos_work_behind() {
    let Some((mut app, root)) = git_app("git-switch-away", false) else {
        return;
    };
    app.git.commit.message.set_text("写了一半");
    app.git.commit.amend = true;
    app.git.branch.running = Some("拉取".into());

    let other = search_folder("git-switch-target");
    app.open_path(&other);
    assert_ne!(app.git.root.as_deref(), Some(root.as_path()));
    assert!(app.git.branch.running.is_none());
    assert_eq!(app.git.commit.message.text(), "");
    assert!(!app.git.commit.amend);

    // 旧仓库的拉取完成：在状态栏说明在哪个目录完成；当前目录正在进行的操作不受影响。
    app.git.branch.running = Some("推送".into());
    app.pulled_in(&root);
    assert_eq!(app.git.branch.running.as_deref(), Some("推送"));
    let name = winc_editor::display_name(&root).into_owned();
    assert_eq!(
        app.status.message.as_deref(),
        Some(format!("已在「{name}」中拉取").as_str())
    );
    // 旧仓库的差异晚到了：不开标签，也不提示。
    app.status.message = None;
    let tabs = app.editor.documents.len();
    app.diff_failed_in(&root, &root.join("src/main.rs"));
    assert_eq!(app.editor.documents.len(), tabs);
    assert!(app.status.message.is_none());

    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&other);
}

/// 建一个放着多个仓库的目录：`a`、`group/b`、`group/deep/c`，打开它并等后台查找完成。
fn nested_repositories(name: &str) -> Option<(App, PathBuf)> {
    let dir = search_folder(name);
    for repo in ["a", "group/b", "group/deep/c"] {
        let repo = dir.join(repo);
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/main.rs"), "fn main() {}\n").unwrap();
        if !make_repo(&repo) {
            return None;
        }
    }
    let mut app = app_with(&dir, false);
    app.settings_toggle(Setting::GitModule);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.git.repositories.len() < 3 && std::time::Instant::now() < deadline {
        app.poll_git();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    Some((app, dir))
}

#[test]
fn drafts_stay_with_their_location() {
    let Some((mut app, dir)) = nested_repositories("git-location-drafts") else {
        return;
    };
    app.run_action(Action::ShowCommit);
    // 只显示当前仓库时各位置各有一份草稿。
    if app.commit_all_repositories() {
        app.toggle_all_repositories();
    }
    app.git.commit.message.set_text("a 的草稿");
    app.git_switch_repository(1);
    assert_eq!(app.git.commit.message.text(), "");
    app.git.commit.message.set_text("b 的草稿");
    app.git_switch_repository(0);
    assert_eq!(app.git.commit.message.text(), "a 的草稿");
    app.git_switch_repository(1);
    assert_eq!(app.git.commit.message.text(), "b 的草稿");
    // 显示全部仓库时各仓库一起提交，共用一条提交信息：换仓库时仍然留着。
    app.toggle_all_repositories();
    app.git_switch_repository(0);
    assert_eq!(app.git.commit.message.text(), "b 的草稿");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// 修改 `git.path` 后忘掉之前查到的 `git`，重新查找并刷新仓库状态。
#[test]
fn changing_the_git_program_looks_it_up_again_and_refreshes() {
    let Some((mut app, root)) = git_app("git-program-change", false) else {
        return;
    };
    let oid = app
        .git
        .status
        .as_ref()
        .and_then(|status| status.oid.clone());
    assert!(oid.is_some());

    app.set_git_path(Some(git_program().display().to_string()));
    git_wait(&mut app, |app| {
        app.git.problem.is_none() && app.git.status.is_some()
    });
    assert_eq!(app.git.status.as_ref().and_then(|s| s.oid.clone()), oid);

    app.set_git_path(None);
    git_wait(&mut app, |app| {
        app.git.problem.is_none() && app.git.status.is_some()
    });
    assert_eq!(app.git.status.as_ref().and_then(|s| s.oid.clone()), oid);

    let _ = std::fs::remove_dir_all(&root);
}

/// 打开的目录里有多个仓库时，普通文件（没有日志标签）所在的仓库会随切换标签而跟随。
#[test]
fn following_a_plain_file_uses_its_repository() {
    let dir = search_folder("git-follow-plain");
    let (a, b) = (dir.join("a"), dir.join("b"));
    for repo in [&a, &b] {
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/main.rs"), "fn main() {}\n").unwrap();
        if !make_repo(repo) {
            return;
        }
    }
    let mut app = app_with(&dir, false);
    app.config.repository_scan_depth = Some(1);
    app.settings_toggle(Setting::GitModule);
    if git_unusable(&app) {
        return;
    }
    let dir = app.editor.root().unwrap().to_path_buf();
    let (a, b) = (dir.join("a"), dir.join("b"));
    git_wait(&mut app, |app| {
        app.git.repositories.len() >= 2 && app.git.root.as_ref() == Some(&a)
    });

    // 打开 b 里的普通文件（没有日志标签）并切换过去：当前仓库跟到 b。
    app.open_path(&b.join("src/main.rs"));
    app.git_follow_active();
    assert_eq!(app.git.root.as_ref(), Some(&b));

    // 切回 a 里的普通文件：仓库跟回 a。
    app.open_path(&a.join("src/main.rs"));
    app.git_follow_active();
    assert_eq!(app.git.root.as_ref(), Some(&a));

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 跟随目录只接受打开的目录和附加目录里的仓库：目录外、不是仓库、已从列表移除的仓库都不换。
#[test]
fn following_a_directory_only_switches_to_a_workspace_repository() {
    let workspace = sample_folder("git-follow-root");
    let repo = workspace.join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/main.rs"), "fn main() {}\n").unwrap();
    if !make_repo(&repo) {
        return;
    }
    std::fs::create_dir_all(workspace.join("plain")).unwrap();
    let mut app = app_with(&workspace, false);
    app.settings_toggle(Setting::GitModule);
    if git_unusable(&app) {
        return;
    }
    let root = app.git.root.clone().unwrap();
    assert_eq!(root, repo);

    // 打开的目录之外：不换。
    let outside = search_folder("git-follow-outside");
    app.git_follow_dir(&outside);
    assert_eq!(app.git.root.as_deref(), Some(root.as_path()));

    // 打开的目录里不是仓库的位置：不换。
    app.git_follow_dir(&workspace.join("plain"));
    assert_eq!(app.git.root.as_deref(), Some(root.as_path()));

    // 已从列表移除的仓库：不因打开其中的文件而回来，也不换过去。
    app.git.edits.removed.push(root.clone());
    app.git_follow_dir(&root.join("src"));
    assert_eq!(app.git.root.as_deref(), Some(root.as_path()));
    app.git.edits.removed.clear();

    // 模块关闭时不跟随。
    app.settings_toggle(Setting::GitModule);
    let before = app.git.root.clone();
    app.git_follow_dir(&root.join("src"));
    assert_eq!(app.git.root, before);

    let _ = std::fs::remove_dir_all(&workspace);
    let _ = std::fs::remove_dir_all(&outside);
}

/// 附加目录里的仓库同样会被跟随：切换过去并加入仓库列表。
#[test]
fn following_a_directory_in_an_extra_folder_switches_to_its_repository() {
    let main = sample_folder("git-follow-extra-main");
    let docs = sample_folder("git-follow-extra-docs");
    let repo = docs.join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/main.rs"), "fn main() {}\n").unwrap();
    if !make_repo(&repo) {
        return;
    }
    let mut app = app_with(&main, false);
    app.settings_toggle(Setting::GitModule);
    if git_unusable(&app) {
        return;
    }
    app.editor
        .workspace
        .as_mut()
        .unwrap()
        .add_folder(&docs)
        .unwrap();
    app.git_follow_dir(&repo.join("src"));
    assert_eq!(app.git.root.as_deref(), Some(repo.as_path()));
    assert!(app.git.repositories.contains(&repo));

    let _ = std::fs::remove_dir_all(&main);
    let _ = std::fs::remove_dir_all(&docs);
}

/// 文件树里选中一个仓库中的路径时，「显示日志」打开的是那个仓库的日志；写法不同的根目录经
/// 文档路径规整后同样认作仓库根，不是仓库的目录不打开。
#[test]
fn showing_the_log_from_a_tree_row_uses_that_repository() {
    let dir = search_folder("git-log-tree-row");
    let repo = dir.join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/main.rs"), "fn main() {}\n").unwrap();
    if !make_repo(&repo) {
        return;
    }
    let mut app = app_with(&dir, false);
    app.settings_toggle(Setting::GitModule);
    if git_unusable(&app) {
        return;
    }
    let repo = app.git.root.clone().unwrap();
    assert_eq!(repo, dir.join("repo"));
    assert_eq!(app.git_root_at(&repo), Some(repo.clone()));
    assert_eq!(app.git_root_at(&repo.join("src/..")), Some(repo.clone()));
    assert_eq!(app.git_root_at(&dir), None);

    paint(&mut app);
    let row = row_of(&app, "repo");
    app.editor.workspace.as_mut().unwrap().select(Some(row));
    app.focus = Focus::Tree;
    assert!(app.run_action(Action::GitShowLog));
    assert_eq!(app.active_log_root(), Some(repo.as_path()));

    let _ = std::fs::remove_dir_all(&dir);
}

/// 当前仓库消失时提交视图退回文件树，焦点从提交视图移出：没有打开的标签时回到文件树，
/// 打开了文件时回到编辑区。
#[test]
fn losing_the_repository_leaves_the_commit_view() {
    let Some((mut app, root)) = git_app("git-root-gone-commit-view", false) else {
        return;
    };
    app.set_sidebar_view(SidebarView::Commit);
    app.focus = Focus::CommitMessage;
    app.git_set_root(None);
    assert_eq!(app.panels.sidebar.view, SidebarView::Files);
    assert_eq!(app.focus, Focus::Tree);

    app.git_set_root(Some(root.clone()));
    app.open_path(&root.join("src/main.rs"));
    app.set_sidebar_view(SidebarView::Commit);
    app.focus = Focus::CommitList;
    app.git_set_root(None);
    assert_eq!(app.panels.sidebar.view, SidebarView::Files);
    assert_eq!(app.focus, Focus::Editor);

    let _ = std::fs::remove_dir_all(&root);
}
