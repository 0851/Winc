//! 日志标签所在的仓库：日志跟着当前仓库换，文件历史留在打开时的仓库。

use super::*;

impl App {
    /// 应用仓库筛选；只选择一个时沿用现有单仓库日志。
    pub(in crate::app) fn set_log_repositories(&mut self, mut roots: Vec<PathBuf>) {
        let mut seen = HashSet::new();
        roots.retain(|root| seen.insert(root.clone()));
        if roots.is_empty() {
            roots = self.git.repositories.clone();
        }
        let Some(root) = roots.first().cloned() else {
            return;
        };
        let Some(id) = self
            .log_doc()
            .filter(|d| d.log.as_ref().is_some_and(|v| v.query.path.is_none()))
            .map(|d| d.id)
        else {
            return;
        };
        if roots.len() == 1 && self.git.root.as_ref() != Some(&root) {
            let single = self.log_view().is_some_and(|v| v.repositories.is_empty());
            self.git_set_root(Some(root.clone()));
            if single {
                return;
            }
        }
        self.git.log.restarted(id);
        if let Some(view) = self.log_document_mut(id).and_then(|d| d.log.as_deref_mut()) {
            let query = view.query.clone();
            view.restart(Some(root), Vec::new());
            view.query = query;
            view.query.pin = None;
            view.repositories = if roots.len() > 1 { roots } else { Vec::new() };
        }
        self.git.log.back.clear();
        self.git.log.forward.clear();
        self.git.log.file = None;
        self.git.log.diff_request += 1;
        self.git.log.open_first = None;
        self.git.log.refs_popover = None;
        self.git.log.text_sel = None;
        if let Some(doc) = self.log_document_mut(id) {
            set_scroll_line(doc, 0.0);
        }
        self.load_log(id);
        self.relayout();
        self.request_redraw();
    }

    /// 使用工作区仓库的顺序，筛选子集时各仓库的颜色保持不变。
    pub(crate) fn log_repository_color(&self, root: &Path) -> u8 {
        let index = self
            .git
            .repositories
            .iter()
            .position(|r| r == root)
            .unwrap_or_default();
        (index % usize::from(winc_core::graph::COLORS)) as u8
    }

    /// 与仓库菜单相同的名称，仓库已从工作区移除时保留原路径。
    pub(crate) fn log_repository_name(&self, root: &Path) -> String {
        self.git
            .repositories
            .iter()
            .position(|r| r == root)
            .map_or_else(
                || root.display().to_string(),
                |i| self.git_repository_name(i),
            )
    }

    /// 当前仓库筛选的简短说明。
    pub(crate) fn log_repository_label(&self) -> String {
        let Some(view) = self.log_view() else {
            return self.git_current_repository_name();
        };
        if !view.repositories.is_empty() {
            return t!(
                "git-log-repositories-count",
                count = view.repositories.len()
            );
        }
        view.root
            .as_deref()
            .map_or_else(String::new, |root| self.log_repository_name(root))
    }

    /// 日志标签 `id` 所在仓库的根目录。
    pub(in crate::app) fn log_root(&self, id: DocumentId) -> Option<PathBuf> {
        self.log_document(id)?.log.as_deref()?.root.clone()
    }

    /// 当前日志标签所在仓库的根目录。
    pub(crate) fn active_log_root(&self) -> Option<&Path> {
        self.log_view()?.selected_root()
    }

    /// 是否有日志标签在仓库 `root` 里。
    pub(super) fn log_open_in(&self, root: &Path) -> bool {
        let mut views = self.log_documents().filter_map(|d| d.log.as_deref());
        views.any(|v| v.root.as_deref() == Some(root) || v.repositories.iter().any(|r| r == root))
    }

    /// 当前仓库换了：各个日志标签（文件历史除外）换成新仓库的日志，从头读取。新仓库的分支还没
    /// 读到时，等读到以后按当前分支读取（见 [`Self::start_waiting_logs`]）。
    pub(in crate::app) fn retarget_logs(&mut self) {
        let root = self.git.root.clone();
        let ids: Vec<DocumentId> = self
            .log_documents()
            .filter(|d| {
                (d.log.as_deref()).is_some_and(|v| {
                    v.query.path.is_none() && v.repositories.is_empty() && v.root != root
                })
            })
            .map(|d| d.id)
            .collect();
        if ids.is_empty() {
            return;
        }
        let wait = root.is_some() && self.git.branches.is_empty();
        let branches = self.default_log_branches();
        for &id in &ids {
            self.git.log.restarted(id);
            let Some(doc) = self.log_document_mut(id) else {
                continue;
            };
            set_scroll_line(doc, 0.0);
            let Some(view) = doc.log.as_deref_mut() else {
                continue;
            };
            view.restart(root.clone(), branches.clone());
            if root.is_none() {
                view.complete = true;
                view.error = Some(t!("git-not-a-repository").to_owned());
            } else if !wait {
                self.seek_log_head(id);
                self.load_log(id);
            }
        }
        let log = &mut self.git.log;
        log.waiting_branches = wait;
        log.list_waiting = Some(Instant::now() + LOADING_DELAY);
        log.back.clear();
        log.forward.clear();
        log.file = None;
        log.open_first = None;
        log.text_sel = None;
        if self.log_doc().is_some_and(|d| ids.contains(&d.id)) {
            self.git.log.filter.set_text("");
        }
        self.request_redraw();
    }

    /// 新仓库的分支读到了（或读取出错）：等着的日志按当前分支开始读取。
    pub(in crate::app) fn start_waiting_logs(&mut self) {
        if !std::mem::take(&mut self.git.log.waiting_branches) {
            return;
        }
        let root = self.git.root.clone();
        let branches = self.default_log_branches();
        let ids: Vec<DocumentId> = self
            .log_documents()
            .filter(|d| {
                (d.log.as_deref()).is_some_and(|v| {
                    v.query.path.is_none() && v.repositories.is_empty() && v.root == root
                })
            })
            .map(|d| d.id)
            .collect();
        for id in ids {
            if let Some(view) = self.log_document_mut(id).and_then(|d| d.log.as_deref_mut()) {
                view.query.branches = branches.clone();
            }
            self.seek_log_head(id);
            self.reload_log(id);
        }
        self.request_redraw();
    }

    /// 日志 `view` 是否正在读取提交，或在等新仓库的分支。
    pub(crate) fn log_loading(&self, view: &winc_editor::git::log::LogView) -> bool {
        view.is_loading()
            || (self.git.log.waiting_branches
                && view.query.path.is_none()
                && view.repositories.is_empty())
    }

    /// 新打开的日志默认显示的分支：开启「日志默认显示全部分支」时为空（全部分支），否则只看当前分支。
    pub(super) fn default_log_branches(&self) -> Vec<String> {
        if self.config.git_log_all_branches != Some(false) {
            Vec::new()
        } else {
            vec!["HEAD".to_owned()]
        }
    }

    /// 全部分支模式下自动定位到当前仓库的 `HEAD` 提交。
    pub(super) fn seek_log_head(&mut self, id: DocumentId) {
        if self.config.git_log_all_branches != Some(false)
            && let Some(oid) = self.git.status.as_ref().and_then(|s| s.oid.clone())
        {
            self.git.log.seek = Some((
                id,
                arrive::SeekTarget::Commit(CommitKey {
                    repository: None,
                    oid,
                }),
            ));
        }
    }

    /// 要在当前日志标签的仓库里改动（签出、拣选、重置等）：它不是当前仓库时先换过去。
    pub(in crate::app) fn follow_log_root(&mut self) {
        let root = self.active_log_root().map(Path::to_path_buf);
        if root.is_some() && root != self.git.root {
            self.git_set_root(root);
        }
    }
}

impl LogState {
    /// 日志标签 `id` 换了仓库：结束它打开的 `git log`，不再在其中查找提交、查所在分支。
    pub(super) fn restarted(&mut self, id: DocumentId) {
        self.streams.remove(&id);
        if let Some(cancel) = self.reading.remove(&id) {
            cancel.cancel();
        }
        if self.seek.as_ref().is_some_and(|(doc, _)| *doc == id) {
            self.seek = None;
        }
        if self.branches_due.is_some_and(|(doc, _)| doc == id) {
            self.branches_due = None;
        }
        if self.authors_of == Some(id) {
            self.authors_of = None;
        }
    }
}
