//! 日志标签所在的仓库：每个仓库的 Git 日志是各自的标签，留在打开时的仓库；文件历史也留在
//! 打开时的仓库。换当前仓库时，正在显示的仓库日志换到新仓库的日志标签。

use super::*;

impl App {
    /// 应用仓库筛选；只选择一个时沿用现有单仓库日志。
    pub(in crate::app) fn set_log_repositories(&mut self, roots: Vec<PathBuf>) {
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
        if roots.len() == 1 {
            self.git_show_log_for(root);
            return;
        }
        self.git.log.restarted(id);
        if let Some(doc) = self.log_document_mut(id) {
            set_scroll_line(doc, 0.0);
            let Some(view) = doc.log.as_deref_mut() else {
                return;
            };
            let query = std::mem::take(&mut view.query);
            view.restart(Some(root), Vec::new());
            view.query = query;
            view.query.pin = None;
            view.repositories = roots;
        }
        self.git.log.reset_navigation();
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
        // 错开提交图最常用的蓝、绿两条车道，使用完整的项目徽章调色板。
        ((index + 4) % winc_config::BADGE_COLORS) as u8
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

    /// 当前日志标签所在仓库的根目录。
    pub(crate) fn active_log_root(&self) -> Option<&Path> {
        self.log_view()?.selected_root()
    }

    /// 是否有日志标签在仓库 `root` 里。
    pub(super) fn log_open_in(&self, root: &Path) -> bool {
        let mut views = self.log_documents().filter_map(|d| d.log.as_deref());
        views.any(|v| v.roots().iter().any(|r| r == root))
    }

    /// 仓库 `root` 的 Git 日志标签是否已打开（面板或编辑区中）。
    pub(crate) fn repository_log_open(&self, root: &Path) -> bool {
        self.log_documents().any(|d| {
            d.log.as_deref().is_some_and(|v| {
                v.query.path.is_none()
                    && v.repositories.is_empty()
                    && v.root.as_deref() == Some(root)
            })
        })
    }

    /// 当前仓库换了：各日志标签留在原来的仓库；正在显示的仓库日志换到新仓库的日志标签
    /// （那个仓库的日志已打开时切过去，没有时打开新的）。文件历史留在打开时的仓库。
    ///
    /// 面板藏着时不换：面板里的标签看不见，不在后台替用户打开新标签。
    pub(in crate::app) fn follow_repository_log(&mut self) {
        if self.git.panel.docked && !(self.git.panel.open && !self.git.panel.docs.is_empty()) {
            return;
        }
        let Some(root) = self.git.root.clone() else {
            return;
        };
        let plain_log_shown = self.log_view().is_some_and(|v| {
            v.query.path.is_none()
                && v.repositories.is_empty()
                && v.root.as_deref() != Some(root.as_path())
        });
        if !plain_log_shown {
            return;
        }
        let wait = self.git.branches.is_empty();
        self.open_repository_log_tab(&root, wait);
        self.git.log.reset_navigation();
        self.sync_log_filter();
    }

    /// 当前仓库的分支读到了（或读取出错）：等着的当前仓库的日志按当前分支开始读取。
    /// 其他仓库的日志继续等各自的分支。
    pub(in crate::app) fn start_waiting_logs(&mut self) {
        let Some(root) = self.git.root.clone() else {
            return;
        };
        let waiting: Vec<DocumentId> = self.git.log.waiting_branches.iter().copied().collect();
        let ids: Vec<DocumentId> = waiting
            .into_iter()
            .filter(|id| {
                self.log_document(*id)
                    .and_then(|d| d.log.as_deref())
                    .is_some_and(|v| v.root.as_deref() == Some(root.as_path()))
            })
            .collect();
        if ids.is_empty() {
            return;
        }
        for id in ids {
            self.wake_waiting_log(id);
        }
        self.request_redraw();
    }

    /// 让等在分支上的日志 `id` 按默认分支重新读取：设上默认分支、定位到 `HEAD`。
    pub(super) fn wake_waiting_log(&mut self, id: DocumentId) {
        self.git.log.waiting_branches.remove(&id);
        self.seek_log_head(id);
        self.load_log(id);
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
                arrive::SeekTarget::Commit {
                    limit: usize::MAX,
                    key: CommitKey {
                        repository: None,
                        oid,
                    },
                },
            ));
        }
    }

    /// 要在当前日志标签的仓库里改动（签出、拣选、重置等）：它不是当前仓库时先换过去。
    ///
    /// 若该仓库已不在已知仓库列表中且无法确认其仍然存在，不再将其重新设为当前仓库。
    pub(in crate::app) fn follow_log_root(&mut self) {
        let Some(root) = self.active_log_root().map(Path::to_path_buf) else {
            return;
        };
        if Some(&root) == self.git.root.as_ref() {
            return;
        }
        let known_worktree = || {
            self.git.worktrees.iter().any(|w| w.path == root)
                || self
                    .git
                    .summary_worktrees
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .values()
                    .flatten()
                    .any(|w| w.path == root)
        };
        let known = self.git.repositories.contains(&root)
            || known_worktree()
            || (!winc_backend::is_remote(&root)
                && winc_editor::git::repository_presence(&[&root]) == [Some(true)]);
        if known {
            self.git_set_root(Some(root));
        }
    }
}

impl LogState {
    /// 正在读提交，或此日志标签在等所属仓库的 HEAD。
    pub(crate) fn loading(&self, id: DocumentId, view: &LogView) -> bool {
        view.is_loading() || self.waiting_branches.contains(&id)
    }

    fn reset_navigation(&mut self) {
        self.back.clear();
        self.forward.clear();
        self.file = None;
        self.diff_request += 1;
        self.open_first = None;
        self.refs_popover = None;
        self.text_sel = None;
    }

    /// 日志标签 `id` 换了仓库：结束它打开的 `git log`，不再在其中查找提交、查所在分支。
    pub(super) fn restarted(&mut self, id: DocumentId) {
        self.waiting_branches.remove(&id);
        self.streams.remove(&id);
        if let Some(cancel) = self.reading.remove(&id) {
            cancel.cancel();
        }
        self.seek.take_if(|(doc, _)| *doc == id);
        self.branches_due.take_if(|(doc, _)| *doc == id);
        self.refreshing.take_if(|doc| *doc == id);
    }
}
