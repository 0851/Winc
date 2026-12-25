//! 仓库列表的来源与用户的改动：自动查找到的仓库、读状态时发现的嵌套仓库、手动添加和从列表中
//! 移除的仓库。
//!
//! 自动查找见 [`App::git_discover`] 和 [`App::git_scan_repositories`]。用户的改动按目录记在
//! 现场中（[`winc_config::SessionRepositories`]），再次打开目录时沿用：移除的仓库不再自动加入，
//! 手动添加的仓库即使查找不到也列出。

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::PoisonError;

use winc_editor::git;
use winc_i18n::t;

use super::*;

/// 在后台查找所在仓库的结果：（查找时打开的目录，查找的位置，所在仓库的根目录，不在仓库中时为
/// `None`）。
pub(super) type FoundRoot = (PathBuf, PathBuf, Option<PathBuf>);

/// 按字面消去绝对路径 `path` 中的 `.` 和 `..`，不访问文件系统：同一个仓库不因输入的写法不同而
/// 记成两个路径。
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => _ = out.pop(),
            other => out.push(other),
        }
    }
    out
}

/// 将 `path` 解析为规范路径用于等价比较：若叶目录刚被删除（如失效的工作树），回退到最深
/// 存在的祖先目录做规范化后再拼回后缀，保证符号链接工作区下仍能准确匹配。
fn resolve_canonical(path: &Path) -> PathBuf {
    if let Ok(real) = winc_config::files::canonicalize(path) {
        return real;
    }
    let mut missing = Vec::new();
    let mut cur = path;
    while let Some(parent) = cur.parent() {
        if let Some(name) = cur.file_name() {
            missing.push(name.to_os_string());
        }
        if let Ok(mut real) = winc_config::files::canonicalize(parent) {
            for part in missing.into_iter().rev() {
                real.push(part);
            }
            return real;
        }
        cur = parent;
    }
    lexical(path)
}

/// 一个工作区目录生效的 `git.ignoredRepositories` 规则（用户配置与项目配置合并后的结果）。
#[derive(Clone, Default)]
pub(in crate::app) struct IgnoredRepositories {
    patterns: Vec<String>,
    absolute: Vec<PathBuf>,
    rules: Option<winc_editor::Rules>,
}

impl IgnoredRepositories {
    /// 编译一组忽略模式，返回规则与无法理解的写法。
    pub(in crate::app) fn compile(folder: &Path, patterns: Vec<String>) -> (Self, Vec<String>) {
        let mut absolute = Vec::new();
        let mut relative = Vec::new();
        for pattern in patterns.iter().map(|p| p.trim()).filter(|p| !p.is_empty()) {
            let path = Path::new(pattern);
            if path.is_absolute() {
                absolute.push(lexical(path));
            } else {
                relative.push(pattern.to_owned());
            }
        }
        let (rules, invalid) = if relative.is_empty() {
            (None, Vec::new())
        } else {
            let (rules, invalid) = winc_editor::Rules::compile(folder, &relative);
            (Some(rules), invalid)
        };
        (
            Self {
                patterns,
                absolute,
                rules,
            },
            invalid,
        )
    }

    /// 仓库路径 `repo` 是否命中规则（按目录匹配，命中其任一工作区内上级目录时也忽略）。
    fn matches(&self, folder: &Path, repo: &Path) -> bool {
        if self
            .absolute
            .iter()
            .any(|path| repo == path || repo.starts_with(path))
        {
            return true;
        }
        let Some(rules) = &self.rules else {
            return false;
        };
        repo.starts_with(folder) && rules.excludes_path(folder, repo, true)
    }

    pub(in crate::app) fn patterns(&self) -> &[String] {
        &self.patterns
    }
}

impl App {
    /// 仓库 `root` 是否命中 `git.ignoredRepositories` 规则。
    pub(in crate::app) fn git_repository_ignored(&self, repo: &Path) -> bool {
        let best = self
            .git
            .ignored_repositories
            .iter()
            .filter(|(folder, _)| repo.starts_with(folder))
            .max_by_key(|(folder, _)| folder.as_os_str().len());
        if let Some((folder, rules)) = best {
            return rules.matches(folder, repo);
        }
        self.editor.root().is_some_and(|root| {
            self.git
                .ignored_repositories
                .get(root)
                .is_some_and(|rules| rules.matches(root, repo))
        })
    }

    /// 更新工作区目录 `folder` 生效的 `git.ignoredRepositories` 规则，返回规则是否变化。
    pub(in crate::app) fn set_ignored_repositories(
        &mut self,
        folder: &Path,
        project: &[String],
    ) -> bool {
        let mut patterns = self.config.git_ignored_repositories.clone();
        patterns.extend(project.iter().cloned());
        let before = self
            .git
            .ignored_repositories
            .get(folder)
            .map(IgnoredRepositories::patterns);
        if before == Some(patterns.as_slice()) || (before.is_none() && patterns.is_empty()) {
            return false;
        }
        if patterns.is_empty() {
            self.git.ignored_repositories.remove(folder);
        } else {
            let (compiled, invalid) = IgnoredRepositories::compile(folder, patterns);
            self.git
                .ignored_repositories
                .insert(folder.to_path_buf(), compiled);
            if !invalid.is_empty() {
                let patterns = invalid.join(", ");
                self.notify(
                    NoticeKind::Warning,
                    t!("workspace-exclude-invalid", patterns = patterns),
                );
            }
        }
        true
    }

    /// `git.ignoredRepositories` 变化后重新核对并扫描仓库。
    pub(in crate::app) fn git_ignored_repositories_changed(&mut self) {
        if !self.git_enabled() || self.editor.root().is_none() {
            return;
        }
        let old_root = self.git.root.clone();
        self.git_discover();
        if self
            .git
            .root
            .as_deref()
            .is_some_and(|root| self.git_repository_removed(root))
        {
            let next = self.git.repositories.first().cloned();
            self.git_set_root(next);
            if let Some(old) = &old_root {
                self.git_forget_repositories(std::slice::from_ref(old));
            }
        }
        self.git_scan_repositories();
    }

    /// 仓库 `root` 是否被用户从列表中移除或被 `git.ignoredRepositories` 忽略（手动添加优先）。
    pub(in crate::app) fn git_repository_removed(&self, root: &Path) -> bool {
        self.git.edits.removed.iter().any(|r| r == root)
            || (!self.git.edits.added.iter().any(|r| r == root)
                && self.git_repository_ignored(root))
    }

    /// 把 `found` 中尚未列出、未被移除的仓库加在列表末尾，返回是否加入了仓库。
    ///
    /// 菜单与选择器按下标引用仓库，已有仓库的下标不变。
    pub(in crate::app) fn git_adopt_repositories(
        &mut self,
        found: impl IntoIterator<Item = PathBuf>,
    ) -> bool {
        let known = self.git.repositories.len();
        for repo in found {
            if !self.git.repositories.contains(&repo) && !self.git_repository_removed(&repo) {
                self.git.repositories.push(repo);
            }
        }
        self.git.repositories.len() > known
    }

    /// 读到的各仓库状态里有嵌套的仓库（见 [`git::nested_repositories`]）时加入列表；状态没有
    /// 变化时不做处理。
    pub(in crate::app) fn adopt_nested_repositories(&mut self) {
        let seen = (self.git.generation, self.git.summaries_version());
        if self.git.nested_seen == seen {
            return;
        }
        self.git.nested_seen = seen;
        let mut nested: Vec<PathBuf> = self
            .git
            .status
            .iter()
            .flat_map(|s| s.nested.clone())
            .collect();
        {
            let summaries = self.git.summaries.lock();
            let summaries = summaries.unwrap_or_else(PoisonError::into_inner);
            // 只看列表中的仓库：移除的仓库留下的状态不再带入其中嵌套的仓库。
            let listed = self
                .git
                .repositories
                .iter()
                .filter_map(|r| summaries.get(r));
            nested.extend(listed.flat_map(|s| s.nested.iter().cloned()));
        }
        if self.git_adopt_repositories(nested) {
            self.git_read_summaries();
            self.location_picker_refreshed();
            self.request_redraw();
        }
        self.adopt_worktree_repositories();
    }

    /// 多仓库模式下，将已知仓库的可用工作树自动并入仓库列表，使其直接与已有仓库放在一起展示并保持
    /// 一致的操作；同时移除目录已失效（`prunable`）的工作树。
    fn adopt_worktree_repositories(&mut self) {
        if self.git.repositories.len() < 2 {
            return;
        }
        let mut listed_canonical: HashMap<PathBuf, PathBuf> =
            HashMap::with_capacity(self.git.repositories.len());
        for repo in &self.git.repositories {
            listed_canonical
                .entry(resolve_canonical(repo))
                .or_insert_with(|| repo.clone());
        }
        let removed_canonical: HashSet<PathBuf> = self
            .git
            .edits
            .removed
            .iter()
            .map(|r| resolve_canonical(r))
            .collect();
        let mut candidate_canonical = HashSet::new();
        let mut candidates = Vec::new();
        let mut stale = Vec::new();
        let mut collect = |trees: &[winc_editor::git::Worktree]| {
            if trees.len() < 2 {
                return;
            }
            let resolved: Vec<(&winc_editor::git::Worktree, PathBuf)> = trees
                .iter()
                .map(|tree| (tree, resolve_canonical(&tree.path)))
                .collect();
            if !resolved
                .iter()
                .any(|(_, canon)| listed_canonical.contains_key(canon))
            {
                return;
            }
            for (tree, canon) in resolved {
                if tree.prunable {
                    if let Some(listed_path) = listed_canonical.get(&canon)
                        && !stale.contains(listed_path)
                    {
                        stale.push(listed_path.clone());
                    }
                    continue;
                }
                if tree.head.is_some()
                    && !listed_canonical.contains_key(&canon)
                    && !removed_canonical.contains(&canon)
                    && candidate_canonical.insert(canon)
                {
                    candidates.push(tree.path.clone());
                }
            }
        };
        collect(&self.git.worktrees);
        {
            let known = self
                .git
                .summary_worktrees
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for trees in known.values() {
                collect(trees);
            }
        }
        let mut changed = false;
        if !stale.is_empty() {
            self.git.repositories.retain(|repo| !stale.contains(repo));
            if self.git.root.as_ref().is_some_and(|r| stale.contains(r)) {
                let next = self.git.repositories.first().cloned();
                self.git_set_root(next);
            }
            self.git_forget_repositories(&stale);
            changed = true;
        }
        if !candidates.is_empty() && self.git_adopt_repositories(candidates.clone()) {
            let missing_status: Vec<PathBuf> = {
                let summaries = self
                    .git
                    .summaries
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                candidates
                    .into_iter()
                    .filter(|path| {
                        self.git.root.as_ref() != Some(path) && !summaries.contains_key(path)
                    })
                    .collect()
            };
            if !missing_status.is_empty() {
                self.git_reread_summaries(missing_status);
            }
            changed = true;
        }
        if changed {
            self.location_picker_refreshed();
            self.request_redraw();
        }
    }

    /// 读出窗口现场中用户对仓库列表的改动；换目录时调用。
    pub(super) fn load_repository_edits(&mut self) {
        let edits = self.current_session().map(|s| s.repositories.clone());
        self.git.edits = edits.unwrap_or_default();
    }

    /// 调整仓库列表的记录：`change` 作用于本窗口的记录和状态文件中该目录的现场，随即保存。
    ///
    /// 打开同一目录的其他窗口可能已调整过，因此在状态文件中的记录上修改，不整体覆盖。
    fn change_repository_edits(
        &mut self,
        change: impl Fn(&mut winc_config::SessionRepositories) + Clone + Send + 'static,
    ) {
        change(&mut self.git.edits);
        let Some(key) = self.session_key() else {
            return;
        };
        self.update_state(
            move |state| match state.sessions.iter_mut().find(|s| s.folder == key) {
                Some(session) => change(&mut session.repositories),
                None => {
                    let mut repositories = winc_config::SessionRepositories::default();
                    change(&mut repositories);
                    state.set_session(winc_config::Session {
                        folder: key,
                        repositories,
                        ..winc_config::Session::default()
                    });
                }
            },
        );
    }

    /// 打开「添加仓库」对话框：输入仓库中任意一个目录的路径，绝对路径或相对于打开的目录。
    pub(in crate::app) fn open_add_repository_dialog(&mut self) {
        if !self.git_enabled() || self.editor.root().is_none() {
            self.flash(t!("git-repository-add-needs-folder"));
            return;
        }
        self.show_form_dialog(
            super::form::FormKind::AddRepository,
            crate::field::TextField::default(),
            winc_layout::DialogPart::Branch,
        );
    }

    /// 把「添加仓库」对话框中输入的 `text` 换成路径：绝对路径照用，其余相对于打开的目录；远端的
    /// 目录按那台主机上的路径处理。没有打开目录时返回 `None`。
    pub(in crate::app) fn repository_input_path(&self, text: &str) -> Option<PathBuf> {
        let root = self.editor.root()?;
        let text = text.trim();
        if let Some(at) = winc_backend::locate(root) {
            let path = match text.starts_with('/') {
                true => winc_backend::virtual_path(&at.target, text.as_bytes()),
                false => winc_backend::join(root, text),
            };
            // 解析后再写回：消去其中的 `..`，在远端的根目录处不再上移。
            let at = winc_backend::locate(&path)?;
            return Some(winc_backend::virtual_path(&at.target, &at.path));
        }
        let path = Path::new(text);
        Some(lexical(&match path.is_absolute() {
            true => path.to_path_buf(),
            false => root.join(path),
        }))
    }

    /// 在后台查找 `path` 所在的仓库，结果由 [`App::git_take_added`] 加入列表。
    pub(in crate::app) fn add_repository_at(&mut self, path: PathBuf) {
        let Some(folder) = self.editor.root().map(Path::to_path_buf) else {
            return;
        };
        let slot = std::sync::Arc::clone(&self.git.added);
        self.spawn_blocking_then(UserEvent::GitStatus, move || {
            let root = git::find_root(&path);
            *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some((folder, path, root));
        });
    }

    /// 收下手动添加仓库的结果：加入列表并记下，切换到该仓库；不在仓库中时说明原因。
    pub(in crate::app) fn git_take_added(&mut self) {
        let taken = self
            .git
            .added
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        // 查找期间换了目录：结果属于原来的目录，不再加入。
        let taken = taken.filter(|(folder, ..)| self.editor.root() == Some(folder.as_path()));
        let Some((_, path, root)) = taken else {
            return;
        };
        let Some(root) = root else {
            let name = winc_editor::display_path(&path, self.editor.root());
            self.notify(
                NoticeKind::Error,
                t!("git-repository-add-not-found", path = name),
            );
            return;
        };
        let repo = root.clone();
        self.change_repository_edits(move |edits| {
            edits.removed.retain(|r| *r != repo);
            if !edits.added.contains(&repo) {
                edits.added.push(repo.clone());
            }
        });
        if self.git_adopt_repositories([root.clone()]) {
            self.git_read_summaries();
        }
        self.git_set_root(Some(root.clone()));
        self.location_picker_refreshed();
        let name = winc_editor::display_name(&root).into_owned();
        self.flash(t!("git-repository-added", name = name));
        self.request_redraw();
    }

    /// 把仓库 `root` 从列表中移除并记下：之后查找、打开其中的文件时不再加入，直到再次手动添加。
    /// 移除的是当前仓库时换到列表中的第一个仓库。
    pub(in crate::app) fn remove_repository(&mut self, root: &Path) {
        let repo = root.to_path_buf();
        self.change_repository_edits(move |edits| {
            edits.added.retain(|r| *r != repo);
            if !edits.removed.contains(&repo) {
                edits.removed.push(repo.clone());
            }
        });
        self.git.repositories.retain(|r| r != root);
        if self.git.root.as_deref() == Some(root) {
            let next = self.git.repositories.first().cloned();
            self.git_set_root(next);
        }
        // 移除的仓库不再在文件树中显示状态，关联缓存一并清理。
        self.git_forget_repositories(&[root.to_path_buf()]);
        self.location_picker_refreshed();
        let name = winc_editor::display_name(root).into_owned();
        self.flash(t!("git-repository-removed", name = name));
        self.request_redraw();
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::symlink;

    use winc_editor::git::{Head, Worktree};

    use super::*;

    #[test]
    fn adopt_worktree_repositories_matches_symlink_and_cleans_prunable() {
        let base = std::env::temp_dir().join(format!(
            "winc-repo-list-symlink-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let real_ws = base.join("real-ws");
        let link_ws = base.join("link-ws");
        let repo_a = real_ws.join("repo-a");
        let repo_b = real_ws.join("repo-b");
        let wt_live = base.join("ext-wt-live");
        let wt_dead_real = real_ws.join("wt-dead");
        std::fs::create_dir_all(&repo_a).unwrap();
        std::fs::create_dir_all(&repo_b).unwrap();
        std::fs::create_dir_all(&wt_live).unwrap();
        symlink(&real_ws, &link_ws).unwrap();

        let link_a = link_ws.join("repo-a");
        let link_b = link_ws.join("repo-b");
        let link_dead = link_ws.join("wt-dead");
        let real_b = winc_config::files::canonicalize(&repo_b).unwrap();
        let real_live = winc_config::files::canonicalize(&wt_live).unwrap();
        let real_dead = resolve_canonical(&wt_dead_real);

        let mut app = App::for_test(
            winc_editor::Editor::default(),
            winc_config::Config::default(),
        );
        app.git.root = Some(link_a.clone());
        app.git.repositories = vec![link_a.clone(), link_b.clone(), link_dead.clone()];
        {
            let mut known = app.git.summary_worktrees.lock().unwrap();
            known.insert(
                link_b.clone(),
                vec![
                    Worktree {
                        path: real_b.clone(),
                        head: Some(Head::Branch("main".into())),
                        oid: None,
                        locked: false,
                        prunable: false,
                    },
                    Worktree {
                        path: real_live.clone(),
                        head: Some(Head::Branch("feat/symlink".into())),
                        oid: None,
                        locked: false,
                        prunable: false,
                    },
                    Worktree {
                        path: real_dead,
                        head: None,
                        oid: None,
                        locked: false,
                        prunable: true,
                    },
                ],
            );
        }

        app.adopt_worktree_repositories();

        assert!(
            !app.git.repositories.contains(&link_dead),
            "目录已删除的符号链接工作树应从仓库列表中移除"
        );
        assert!(
            app.git.repositories.contains(&real_live),
            "即使主仓库按符号链接路径列出，外部附属工作树也应自动并入"
        );
        assert_eq!(
            app.git
                .repositories
                .iter()
                .filter(|r| resolve_canonical(r) == real_b)
                .count(),
            1,
            "主仓库不应因符号链接与规范路径写法不同而重复加入"
        );

        let _ = std::fs::remove_dir_all(&base);
    }
}
