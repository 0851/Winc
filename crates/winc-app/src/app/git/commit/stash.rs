//! 提交视图底部的储藏：一组可以收起的行，每条储藏一行。
//! 删除全部储藏时按确认当时的提交号处理。
//!
//! 一组贴在改动列表下面，展开、收起时往上拉开、往下收回，改动列表随之变矮（`TREE_ANIMATION`）。
//!
//! 悬停时右端是「应用」和「⋯」（应用、应用并删除、删除），右键弹出同一菜单。点击一条储藏时
//! 在这一行下面完整列出它改动的文件并预览第一个（见 [`PeekView`]），储藏时一起收进去的未跟踪
//! 文件排在后面；文件列表支持树形与平铺两种显示方式。内容超出自动高度上限或用户拖动的高度时，
//! 在组内竖直滚动。

use std::collections::HashSet;
use std::rc::Rc;

use winc_editor::git::Stash;

use super::*;
use crate::app::git::log::{LogConfirmed, LogFileRow, path_tree_rows};
use peek::PeekFiles;

/// 储藏一组展开时自动高度下最多露出的行数（行），更多的行在组内滚动。
pub(crate) const STASH_ROWS: usize = 8;

/// 正在查看的储藏中排好的文件/目录各行缓存。
pub(super) type StashPeekCache = Option<(StashPeekKey, Rc<[StashLine]>)>;

/// 决定储藏文件行排布结果的键，任一项变化即重新排布。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct StashPeekKey {
    root: Option<PathBuf>,
    oid: String,
    len: usize,
    flat: bool,
    compact: bool,
    folds: u64,
}

/// 储藏一组展开时标题下面的一行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StashLine {
    /// 多仓库时储藏面板中一个仓库的标题行：仓库在 `GitState::repositories` 中的下标（`None`
    /// 为当前仓库）、是否展开与该仓库的储藏数。
    Repo {
        repo: Option<usize>,
        open: bool,
        count: usize,
    },
    /// 第几条储藏（`GitState::stashes` 的下标）。
    Stash(usize),
    /// 另一个仓库的一条储藏：仓库在 `GitState::repositories` 中的下标和该仓库储藏列表的下标。
    OtherStash { repo: usize, index: usize },
    /// 正在查看的储藏里的一个目录（树形模式）：相对仓库根目录的路径、合并后的显示名、缩进层数
    /// 与展开状态。
    Dir {
        dir: String,
        label: String,
        depth: usize,
        open: bool,
    },
    /// 正在查看的储藏里的第几个文件（`PeekView::files` 的下标）与缩进层数（平铺模式为 0）。
    File { index: usize, depth: usize },
}

/// 储藏一组上下各留的空隙（逻辑像素）：列表间隔（`SIDEBAR_LIST_GAP`）的一半。这一组上下都是
/// 分隔线，分隔线本身已经隔开了相邻区域，留半个间隔即可。
pub(crate) const STASH_GAP: f32 = SIDEBAR_LIST_GAP / 2.0;

impl App {
    /// 储藏中展开的文件是否平铺显示：切换过时按这里记下的，否则跟随提交视图的树形设置。
    pub(crate) fn stash_files_flat(&self) -> bool {
        !self
            .state
            .stash_files_tree
            .unwrap_or_else(|| self.git_commit_tree_on())
    }

    /// 在树形与平铺之间切换储藏中的文件列表，记进状态文件，并保持正在查看的文件可见。
    pub(super) fn toggle_stash_files_layout(&mut self) {
        let tree = self.stash_files_flat();
        self.update_state(move |state| state.stash_files_tree = Some(tree));
        if let Some(at) = self.listed_peek().map(|view| view.at) {
            self.reveal_stash_file(at);
        }
        let max_scroll = self.stash_max_scroll();
        self.git.commit.stashes.scroll = self.git.commit.stashes.scroll.clamp(0.0, max_scroll);
        self.request_redraw();
    }

    /// 返回储藏预览所属仓库的根目录，用于计算文件相对路径与构建目录树。
    pub(crate) fn stash_peek_root<'a>(&'a self, view: &'a PeekView) -> Option<&'a Path> {
        view.root
            .as_deref()
            .or(self.git.root.as_deref())
            .or_else(|| self.editor.root())
    }

    /// 多仓库时储藏面板是否分仓库展示：开着「显示全部仓库」且打开的目录中有多个仓库。
    pub(crate) fn stash_shows_repos(&self) -> bool {
        self.commit_shows_others()
    }

    /// 储藏面板中仓库 `repo` 的根目录（`None` 为当前仓库）。
    pub(crate) fn stash_repo_root(&self, repo: Option<usize>) -> Option<&Path> {
        match repo {
            None => self.git.root.as_deref(),
            Some(i) => self.git.repositories.get(i).map(PathBuf::as_path),
        }
    }

    /// 仓库 `repo`（`None` 为当前仓库）的储藏列表；其他仓库尚未读到时为 `None`。
    pub(crate) fn stash_repo_stashes(&self, repo: Option<usize>) -> Option<&[Stash]> {
        let root = self.stash_repo_root(repo)?;
        if self.git.root.as_deref() == Some(root) {
            Some(&self.git.stashes)
        } else {
            self.git.other_stashes.get(root).map(Vec::as_slice)
        }
    }

    /// 另一个仓库 `repo` 的第 `index` 条储藏。
    pub(crate) fn other_stash(&self, repo: usize, index: usize) -> Option<&Stash> {
        let root = self.git.repositories.get(repo)?;
        self.git.other_stashes.get(root)?.get(index)
    }

    /// 多仓库储藏面板中列出的储藏总数：当前仓库与其他仓库的和。
    pub(crate) fn stash_total_count(&self) -> usize {
        let mut count = self.git.stashes.len();
        if self.stash_shows_repos() {
            let current = self.git.root.as_deref();
            count += self
                .git
                .other_stashes
                .iter()
                .filter(|(root, _)| {
                    current != Some(root.as_path()) && self.git.repositories.contains(root)
                })
                .map(|(_, stashes)| stashes.len())
                .sum::<usize>();
        }
        count
    }

    /// 仓库 `repo`（`None` 为当前仓库）在储藏面板中的一节是否折叠。
    pub(crate) fn stash_repo_folded(&self, repo: Option<usize>) -> bool {
        self.stash_repo_root(repo)
            .is_some_and(|root| self.git.commit.stash_repo_folds.contains(root))
    }

    /// 点击储藏面板中仓库 `repo` 一节的标题：折叠或展开这一节。
    pub(super) fn toggle_stash_repo(&mut self, repo: Option<usize>) {
        let Some(root) = self.stash_repo_root(repo).map(Path::to_path_buf) else {
            return;
        };
        if !self.git.commit.stash_repo_folds.remove(&root) {
            self.git.commit.stash_repo_folds.insert(root);
        }
        let max_scroll = self.stash_max_scroll();
        self.git.commit.stashes.scroll = self.git.commit.stashes.scroll.clamp(0.0, max_scroll);
        self.request_redraw();
    }

    /// 在后台读取其他仓库的储藏，供多仓库储藏面板分仓库展示。结果按发起读取时的代数采用，
    /// 过期的结果在 [`App::poll_commit`] 丢弃。
    pub(in crate::app) fn refresh_other_stashes(&mut self) {
        if let Some(cancel) = self.git.other_stashes_running.take() {
            cancel.cancel();
        }
        self.git.other_stashes_serial += 1;
        let serial = self.git.other_stashes_serial;
        let current = self.git.root.clone();
        if !self.commit_shows_others() || !self.commit_shown() {
            self.git.other_stashes.clear();
            return;
        }
        let repositories = self.git.repositories.clone();
        let repos: Vec<PathBuf> = repositories
            .iter()
            .filter(|root| current.as_deref() != Some(root.as_path()))
            .cloned()
            .collect();
        self.git.other_stashes.retain(|root, _| {
            current.as_deref() != Some(root.as_path()) && repositories.contains(root)
        });
        if repos.is_empty() {
            return;
        }
        let cancel = winc_editor::format::Cancel::default();
        self.git.other_stashes_running = Some(cancel.clone());
        let sender = self.git.commit.results.0.clone();
        self.spawn_git(UserEvent::GitCommit, move |tool| {
            let Ok(git) = tool else {
                return;
            };
            for root in repos {
                if cancel.is_cancelled() {
                    return;
                }
                let stashes = git.stashes(&root, &cancel).unwrap_or_default();
                if cancel.is_cancelled() {
                    return;
                }
                let _ = sender.send(Outcome::OtherStashes(serial, root, stashes));
            }
        });
    }

    /// 确认后仅删除当前仓库此时列出的储藏。
    pub(in crate::app) fn confirm_drop_all_stashes(&mut self) {
        if self.git.stashes.is_empty() || self.git.branch.running.is_some() {
            return;
        }
        let Some(root) = self.git.root.clone() else {
            return;
        };
        let oids: Vec<_> = self
            .git
            .stashes
            .iter()
            .map(|stash| stash.oid.clone())
            .collect();
        let count = oids.len();
        self.show_confirm(
            &t!("git-stash-drop-all-confirm", count = count),
            t!("git-stash-drop-all-confirm-detail"),
            t!("git-stash-drop-confirm-button"),
            move |ok| {
                ok.then(|| {
                    UserEvent::GitLogConfirmed(
                        root.clone(),
                        LogConfirmed::DropStashes(oids.clone()),
                    )
                })
            },
        );
    }

    /// 确认后删除另一个仓库 `repo` 当前列出的全部储藏。
    pub(super) fn confirm_drop_other_stashes(&mut self, repo: usize) {
        if self.git.branch.running.is_some() {
            return;
        }
        let Some(root) = self.git.repositories.get(repo).cloned() else {
            return;
        };
        let Some(stashes) = self.git.other_stashes.get(&root).cloned() else {
            return;
        };
        if stashes.is_empty() {
            return;
        }
        let oids: Vec<_> = stashes.iter().map(|stash| stash.oid.clone()).collect();
        let count = oids.len();
        let target = root.clone();
        self.show_confirm(
            &t!("git-stash-drop-all-confirm", count = count),
            t!("git-stash-drop-all-confirm-detail"),
            t!("git-stash-drop-confirm-button"),
            move |ok| {
                ok.then(|| {
                    UserEvent::GitLogConfirmed(
                        target.clone(),
                        LogConfirmed::DropStashesIn(oids.clone()),
                    )
                })
            },
        );
    }

    /// `view` 查看的储藏是否就是仓库 `root` 中的 `stash`。
    fn peek_holds_stash(&self, view: &PeekView, root: Option<&Path>, stash: &Stash) -> bool {
        view.oid == stash.oid && self.stash_peek_root(view) == root
    }

    /// `view` 查看的储藏是否在当前展示的储藏列表中。
    fn peek_stash_listed(&self, view: &PeekView) -> bool {
        match self.stash_peek_root(view) {
            Some(root) if self.git.root.as_deref() == Some(root) => {
                self.git.stashes.iter().any(|stash| stash.oid == view.oid)
            }
            Some(root) => self
                .git
                .other_stashes
                .get(root)
                .is_some_and(|stashes| stashes.iter().any(|stash| stash.oid == view.oid)),
            None => false,
        }
    }

    /// 把正在查看的储藏 `view` 中的全部文件排成各行（树形或平铺），命中缓存时直接复用。
    fn stash_peek_lines(&self, view: &PeekView) -> Rc<[StashLine]> {
        let flat = self.stash_files_flat();
        let compact = self.config.compact_folders != Some(false);
        let root = self.stash_peek_root(view);
        let key = StashPeekKey {
            root: root.map(Path::to_path_buf),
            oid: view.oid.clone(),
            len: view.files.len(),
            flat,
            compact,
            folds: self.git.commit.stash_folds.version(),
        };
        if let Some((cached_key, cached)) = self.git.commit.stash_peek_rows.borrow().as_ref()
            && *cached_key == key
        {
            return Rc::clone(cached);
        }
        let rows: Rc<[StashLine]> = if flat {
            (0..view.files.len())
                .map(|index| StashLine::File { index, depth: 0 })
                .collect()
        } else {
            let items = view
                .files
                .iter()
                .enumerate()
                .map(|(index, (file, ..))| (index, stash_relative_path(root, &file.path)))
                .collect();
            let empty = HashSet::new();
            let folded = self.git.commit.stash_folds.of(&view.oid).unwrap_or(&empty);
            path_tree_rows(items, compact, folded)
                .into_iter()
                .map(|row| match row {
                    LogFileRow::Dir {
                        dir,
                        label,
                        depth,
                        open,
                    } => StashLine::Dir {
                        dir,
                        label,
                        depth,
                        open,
                    },
                    LogFileRow::File { index, depth } => StashLine::File { index, depth },
                })
                .collect()
        };
        *self.git.commit.stash_peek_rows.borrow_mut() = Some((key, Rc::clone(&rows)));
        rows
    }

    /// 储藏一组展开时标题下面的各行：全部储藏，正在看的那条下面完整列出它的文件（树形或平铺）。
    ///
    /// 多仓库时分仓库展示：当前仓库在前，其余仓库按仓库列表顺序；各节标题可以折叠。
    pub(crate) fn stash_lines(&self) -> Vec<StashLine> {
        let open = self.listed_peek();
        let mut lines = Vec::new();
        if self.stash_shows_repos() {
            if self.git.root.is_some() {
                self.push_stash_repo_lines(&mut lines, None, open);
            }
            for repo in 0..self.git.repositories.len() {
                let Some(root) = self.git.repositories.get(repo) else {
                    continue;
                };
                if self.git.root.as_deref() == Some(root.as_path()) {
                    continue;
                }
                if self.git.other_stashes.get(root).is_none_or(Vec::is_empty) {
                    continue;
                }
                self.push_stash_repo_lines(&mut lines, Some(repo), open);
            }
            return lines;
        }
        for (i, stash) in self.git.stashes.iter().enumerate() {
            lines.push(StashLine::Stash(i));
            let Some(view) =
                open.filter(|view| self.peek_holds_stash(view, self.git.root.as_deref(), stash))
            else {
                continue;
            };
            lines.extend(self.stash_peek_lines(view).iter().cloned());
        }
        lines
    }

    /// 把仓库 `repo` 的一节（标题行与其下各条储藏）加进储藏面板的各行。
    fn push_stash_repo_lines(
        &self,
        lines: &mut Vec<StashLine>,
        repo: Option<usize>,
        open: Option<&PeekView>,
    ) {
        let Some(stashes) = self.stash_repo_stashes(repo) else {
            return;
        };
        let folded = self.stash_repo_folded(repo);
        lines.push(StashLine::Repo {
            repo,
            open: !folded,
            count: stashes.len(),
        });
        if folded {
            return;
        }
        let root = self.stash_repo_root(repo);
        for (index, stash) in stashes.iter().enumerate() {
            match repo {
                Some(repo) => lines.push(StashLine::OtherStash { repo, index }),
                None => lines.push(StashLine::Stash(index)),
            }
            let Some(view) = open.filter(|view| self.peek_holds_stash(view, root, stash)) else {
                continue;
            };
            lines.extend(self.stash_peek_lines(view).iter().cloned());
        }
    }

    /// 储藏一组展开时，标题下面的总行数（[`App::stash_lines`]）。
    pub(crate) fn stash_open_rows(&self) -> usize {
        if self.stash_total_count() == 0 {
            return 0;
        }
        self.stash_lines().len()
    }

    /// 储藏一组展开时自动高度下露出的行数，不多于 [`STASH_ROWS`]。
    pub(crate) fn stash_shown_rows(&self) -> usize {
        self.stash_open_rows().min(STASH_ROWS)
    }

    /// 返回储藏一组展开时标题下面各行的高度（逻辑像素），按自动高度或用户拖动的高度。
    fn stash_span(&self) -> f32 {
        let auto = self.stash_shown_rows() as f32 * COMMIT_ROW;
        self.git
            .commit
            .stashes
            .custom_height
            .map_or(auto, |h| (h - DRAWER_CLOSED).max(0.0))
    }

    /// 储藏一组的终点高度变化（展开、收起一条储藏的文件，或在别处关闭了预览标签，文件不再列出）
    /// 时，从当前显示的高度开始过渡。每帧绘制提交视图之前调用，预览标签无论在何处关闭都能察觉。
    ///
    /// 整组出现或消失时同样过渡；仓库的状态刚读到时直接到位，见 [`App::section_clock`]。
    pub(crate) fn track_stash_height(&mut self) {
        let (settled, clock) = (self.stash_settled_height(), self.section_clock());
        self.git.commit.stashes.track(settled, clock);
        let max_scroll = self.stash_max_scroll();
        self.git.commit.stashes.scroll = self.git.commit.stashes.scroll.clamp(0.0, max_scroll);
    }

    /// 返回储藏一组的高度（逻辑像素），过渡中按时钟插值；没有储藏时为 0。
    pub(crate) fn stash_section_height(&self) -> f32 {
        (self.git.commit.stashes).height(self.stash_settled_height())
    }

    /// 储藏一组不在过渡中时的高度（逻辑像素），见 [`App::stash_section_height`]。
    pub(super) fn stash_settled_height(&self) -> f32 {
        if self.stash_total_count() == 0 {
            return 0.0;
        }
        if self.git.commit.stashes.open {
            self.git
                .commit
                .stashes
                .custom_height
                .unwrap_or_else(|| DRAWER_CLOSED + self.stash_shown_rows() as f32 * COMMIT_ROW)
        } else {
            DRAWER_CLOSED
        }
    }

    /// 返回储藏一组展开且不在过渡中时标题下方可用于交互和滚动的行区域；收起、过渡中或未显示时为 `None`。
    pub(crate) fn stash_rows_area(&self) -> Option<Rect> {
        let drawer = &self.git.commit.stashes;
        if !drawer.open || drawer.motion.is_some() {
            return None;
        }
        drawer_rows_area(self.commit_parts().stashes?)
    }

    /// 返回储藏一组在稳定态下的可视行高（逻辑像素）；高度尚未同步或过渡中时按目标展开高度计算。
    fn stash_viewport_height(&self) -> f32 {
        let settled = self.stash_settled_height();
        let drawer = &self.git.commit.stashes;
        let steady =
            drawer.open && drawer.motion.is_none() && (drawer.settled - settled).abs() < 0.5;
        if steady {
            self.stash_rows_area()
                .map_or_else(|| self.stash_span(), |rows| rows.h)
        } else {
            self.stash_span()
        }
    }

    /// 返回储藏一组的最大竖直滚动距离（逻辑像素）。
    ///
    /// 展开、稳定且高度已同步时按实际绘制的行区域计算；收起、过渡中或高度变化尚未同步时按目标
    /// 展开高度计算，避免过渡期间滚动位置跳回顶部或定位计算失真。
    pub(crate) fn stash_max_scroll(&self) -> f32 {
        let lines = self.stash_open_rows() as f32 * COMMIT_ROW;
        let shown = self.stash_viewport_height();
        (lines - shown.min(lines)).max(0.0)
    }

    /// 返回储藏一组标题上箭头的角度比例，见 [`Drawer::chevron`]。
    pub(crate) fn stash_chevron(&self) -> f32 {
        let settled = self.stash_settled_height();
        let span = self.stash_span();
        (self.git.commit.stashes).chevron(settled, span)
    }

    /// 点击储藏一组的标题：收起或展开，从现在的高度过渡过去。
    pub(super) fn toggle_stashes(&mut self) {
        let from = self.stash_section_height();
        let clock = self.clock(crate::app::animation::TREE_ANIMATION);
        self.git.commit.stashes.toggle(from, clock);
        self.git.commit.stashes.settled = self.stash_settled_height();
        if self.git.commit.stashes.open {
            self.refresh_other_stashes();
        }
        self.git.commit.scroll = self.git.commit.scroll.min(self.commit_max_scroll());
    }

    /// 收起或展开储藏文件树中第 `row` 行对应的目录；`recursive` 为真时连同其子目录一起切换。
    pub(super) fn toggle_stash_dir(&mut self, row: usize, recursive: bool) {
        let Some(StashLine::Dir { dir, open, .. }) = self.stash_lines().get(row).cloned() else {
            return;
        };
        let Some(view) = self.listed_peek() else {
            return;
        };
        let oid = view.oid.clone();
        if !recursive {
            self.git.commit.stash_folds.toggle(&oid, &dir);
        } else {
            let root = self.stash_peek_root(view);
            let items = view
                .files
                .iter()
                .enumerate()
                .map(|(index, (file, ..))| (index, stash_relative_path(root, &file.path)))
                .collect();
            let compact = self.config.compact_folders != Some(false);
            let all = path_tree_rows(items, compact, &HashSet::new());
            let mut next = self
                .git
                .commit
                .stash_folds
                .of(&oid)
                .cloned()
                .unwrap_or_default();
            let target = Path::new(&dir);
            for entry in all {
                let LogFileRow::Dir { dir: sub, .. } = entry else {
                    continue;
                };
                if sub == dir || Path::new(&sub).starts_with(target) {
                    if open {
                        next.insert(sub);
                    } else {
                        next.remove(&sub);
                    }
                }
            }
            self.git.commit.stash_folds.set_all(&oid, next);
        }
        let max_scroll = self.stash_max_scroll();
        self.git.commit.stashes.scroll = self.git.commit.stashes.scroll.clamp(0.0, max_scroll);
        self.request_redraw();
    }

    /// 确保当前正在查看的储藏中第 `at` 个文件在储藏面板中可见（展开其父目录并按需滚动）。
    pub(super) fn reveal_stash_file(&mut self, at: usize) {
        if !self.git.commit.stashes.open {
            return;
        }
        let Some((oid, rel)) = self.git.commit.peek.as_ref().and_then(|view| {
            if self.git.commit.peek_folded || !self.peek_stash_listed(view) {
                return None;
            }
            let (file, ..) = view.files.get(at)?;
            let root = self.stash_peek_root(view);
            let rel = stash_relative_path(root, &file.path).to_path_buf();
            Some((view.oid.clone(), rel))
        }) else {
            return;
        };
        if !self.stash_files_flat() {
            self.git.commit.stash_folds.reveal(&oid, &rel);
        }
        let Some(row) = self
            .stash_lines()
            .iter()
            .position(|line| matches!(line, StashLine::File { index, .. } if *index == at))
        else {
            return;
        };
        let shown = self.stash_viewport_height();
        if shown <= 0.0 {
            return;
        }
        let top = row as f32 * COMMIT_ROW;
        let bottom = top + COMMIT_ROW;
        let mut scroll = self.git.commit.stashes.scroll;
        if top < scroll {
            scroll = top;
        } else if bottom > scroll + shown {
            scroll = bottom - shown;
        }
        self.git.commit.stashes.scroll = scroll.clamp(0.0, self.stash_max_scroll());
    }

    /// 在预览标签里打开第 `i` 条储藏：先在后台取它改动的文件，取回来以后打开第一个。
    ///
    /// 点击的是正在查看的储藏时不重新打开，只收起或展开它下面的文件。
    pub(super) fn show_stash(&mut self, i: usize) {
        let Some(root) = self.git.root.clone() else {
            return;
        };
        let Some(stash) = self.git.stashes.get(i).cloned() else {
            return;
        };
        self.show_stash_in(root, stash);
    }

    /// 在预览标签里打开另一个仓库 `repo` 的第 `index` 条储藏。
    pub(super) fn show_other_stash(&mut self, repo: usize, index: usize) {
        let Some(root) = self.git.repositories.get(repo).cloned() else {
            return;
        };
        let Some(stash) = self
            .git
            .other_stashes
            .get(&root)
            .and_then(|stashes| stashes.get(index))
            .cloned()
        else {
            return;
        };
        self.show_stash_in(root, stash);
    }

    /// 在预览标签里打开仓库 `root` 中的储藏 `stash`。
    fn show_stash_in(&mut self, root: PathBuf, stash: Stash) {
        if self.refold_peek(Some(&root), &stash.oid) {
            return;
        }
        let request = self.next_peek_request();
        let sender = self.git.commit.results.0.clone();
        let (oid, name) = (stash.oid.clone(), stash.name.clone());
        let place = root.clone();
        self.spawn_git(UserEvent::GitCommit, move |tool| {
            let files = tool
                .as_ref()
                .map_err(unusable)
                .and_then(|git| stash_files(git, &place, &stash));
            let _ = sender.send(Outcome::PeekFiles(request, Some(root), oid, name, files));
        });
    }
}

/// 返回文件路径 `path` 相对仓库根目录 `root` 的路径；不在根目录下时只取文件名。
fn stash_relative_path<'a>(root: Option<&Path>, path: &'a Path) -> &'a Path {
    match root.and_then(|r| path.strip_prefix(r).ok()) {
        Some(rel) => rel,
        None => path.file_name().map_or(path, Path::new),
    }
}

/// 储藏 `stash` 改动的文件，连同比较的两个版本。
///
/// 已跟踪的文件比较储藏时的 `HEAD`（第一个父提交）和储藏本身；一起收进去的未跟踪文件在第三个父
/// 提交里，左边为空。
fn stash_files(git: &winc_editor::git::Git, root: &std::path::Path, stash: &Stash) -> PeekFiles {
    let cancel = winc_editor::format::Cancel::default();
    let base = stash.parents.first().cloned();
    let tracked = git.commit_files(root, base.as_deref(), &stash.oid, &cancel)?;
    let mut files: Vec<_> = (tracked.into_iter())
        .map(|file| (file, base.clone(), stash.oid.clone()))
        .collect();
    if let Some(untracked) = stash.parents.get(2) {
        let added = git.commit_files(root, None, untracked, &cancel)?;
        files.extend(
            added
                .into_iter()
                .map(|file| (file, None, untracked.clone())),
        );
    }
    Ok(files)
}
