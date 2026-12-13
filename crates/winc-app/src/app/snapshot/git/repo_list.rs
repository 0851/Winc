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
