//! 提交视图中的历史面板：当前分支的提交历史、当前文件的文件历史、编辑器中选中行的行历史。
//!
//! 三个面板各自独立，可以同时展开：分支历史、文件历史、行历史分别由设置中的「提交历史」
//! 「文件历史」「行历史」开关控制（默认为否）。开启了文件历史和行历史后，跟随编辑器的活动
//! 文件与光标所在的行（有选区时为选中的行）自动打开、更新，文件不在仓库中时自动收起，光标
//! 不随当前选中的仓库变化。每个面板都可以
//! 点击标题收起、展开，拖动上沿的分隔线调整高度，双击分隔线恢复自动高度。
//!
//! 尚未推送、尚未拉取的提交带有标记。悬停显示提交的详情卡片，点击在预览标签中依次显示该提交的
//! 全部更改，双击在日志中选中该提交，右键弹出提交菜单。行数多于露出的行数时在组内滚动；滚动到
//! 末尾时继续读取更早的提交，直到读完整个历史。提交在后台读取，`HEAD`、上游或引用变化后重新
//! 读取。

use std::collections::{HashMap, HashSet};

use winc_core::Lines;
use winc_editor::diff_view::{DiffBanner, DiffSide, DiffView};
use winc_editor::git::recent::{Recent, Side};
use winc_editor::git::{Commit, LogQuery, LogStream};

use super::*;
use crate::app::git::diffs::checked_text;
use crate::app::git::log::head_line;
use crate::app::scroll::ScrollTarget;
use crate::app::{Hover, NoticeKind};

mod card;
pub(crate) use card::{CardState, CommitCard};

/// 第一批读取的提交数（个），也是第一批之后每批的起点。
///
/// 一组展开时露出约 8 行，先列最近的这些，滚动到末尾时再继续读取。
const HISTORY_BATCH: usize = 100;

/// 多仓库树形提交历史中每个仓库第一批读取的提交数（个）：兼顾直接展示各仓库近期提交，
/// 又避免单个仓库过多提交把下方其他仓库挤出视野。
const MULTI_HISTORY_BATCH: usize = 10;

/// 多仓库树形提交历史中点击某仓库「加载更早的提交」后下一次读取的最小批量（个）。
const MULTI_HISTORY_MORE_BATCH: usize = 50;

/// 一批最多读取的提交数（个）：之后每批翻倍，翻很长的历史时后台往返更少。
const MAX_HISTORY_BATCH: usize = 2000;

/// 提交历史一组展开时最多露出的行数（行），更多的行在组内滚动。
///
/// 取自调参：展开时连同标题约 225 逻辑像素，在 800 逻辑像素高的侧栏中不超过三分之一，
/// 改动列表仍占主要的高度。
pub(crate) const HISTORY_ROWS: usize = 8;

/// 提交视图底部各组给上方的改动列表至少留出的高度（逻辑像素）：四行。
///
/// 侧栏较矮（窗口矮、下方有 Git 面板、改动和储藏多）时历史先让出高度，组内露出的行变少；
/// 改动是提交视图的主要内容，取自调参：四行足够看出有哪些改动并滚动查看。
pub(crate) const HISTORY_LIST_KEEP: f32 = 4.0 * COMMIT_ROW;

pub use winc_layout::HistorySlot;

/// 提交历史面板显示的是哪种历史。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryMode {
    /// 当前分支与上游的提交历史（默认）。
    Branch,
    /// 文件历史：只看改过 `path` 的提交（越过改名继续往前找）。
    File(PathBuf),
    /// 行历史：只看改过 `path` 的 `start`–`end` 行（从 1 起，含两端）的提交。
    Lines {
        /// 文件的绝对路径。
        path: PathBuf,
        /// 第一行（从 1 起）。
        start: usize,
        /// 最后一行（从 1 起）。
        end: usize,
    },
}

impl HistoryMode {
    /// 此模式对应的面板。
    fn slot(&self) -> HistorySlot {
        match self {
            Self::Branch => HistorySlot::Branch,
            Self::File(_) => HistorySlot::File,
            Self::Lines { .. } => HistorySlot::Lines,
        }
    }
}

/// 在提交历史树中展开一条提交时，最多直接显示的提交信息行数。
pub(crate) const HISTORY_DETAIL_MESSAGE_LINES: usize = 6;

/// 在提交历史树中展开一条提交时，最多直接列出的改动文件个数，其余合并到「还有 N 个文件」。
pub(crate) const HISTORY_DETAIL_MAX_FILES: usize = 20;

/// 将提交说明拆分为树形详情展示用的非空行，超出上限时截断。
pub(crate) fn history_detail_message_lines(message: &str) -> Vec<&str> {
    message
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.trim().is_empty())
        .take(HISTORY_DETAIL_MESSAGE_LINES)
        .collect()
}

/// 提交历史一组中可点击的位置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryTarget {
    /// 标题：收起或展开。
    Title,
    /// 悬停标题时右端的「在日志中显示」：打开日志。
    Log,
    /// 悬停标题时右端的「×」：关闭文件历史、行历史面板。
    Clear,
    /// 多仓库提交历史树中的仓库标题行（`GitState::repositories` 的下标）：展开或收起该仓库。
    Repo(usize),
    /// 多仓库提交历史树中悬停仓库标题行时右端的「在日志中显示」：打开该仓库日志。
    RepoLog(usize),
    /// 第几个提交（`Recent::commits` 的下标）：展开或收起该提交的树形详情，双击在日志中选中。
    Commit(usize),
    /// 多仓库提交历史树中第 `repo` 个仓库的第 `i` 个提交：展开或收起详情，双击在日志中选中。
    RepoCommit(usize, usize),
    /// 展开提交详情中的「修改内容」汇总行或「还有 N 个文件」行：在主编辑区查看完整提交更改。
    DetailAll { repo: Option<usize>, commit: usize },
    /// 展开提交详情中的某一个修改文件：在差异预览标签中打开该文件的具体差异。
    DetailFile {
        repo: Option<usize>,
        commit: usize,
        file: usize,
    },
    /// 最后一行「加载更早的提交」：继续读取更早的提交。
    More,
    /// 多仓库提交历史树中第 `repo` 个仓库的「加载更早的提交」。
    RepoMore(usize),
}

/// 提交历史一组展开时标题下面的一行。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HistoryLine {
    /// 多仓库提交历史树中的仓库标题行（`GitState::repositories` 的下标）。
    Repo(usize),
    /// 第几个提交（`Recent::commits` 的下标）。
    Commit(usize),
    /// 多仓库提交历史树中第 `repo` 个仓库的第 `i` 个提交。
    RepoCommit(usize, usize),
    /// 展开提交详情：修改人、提交时间与短提交号。
    DetailAuthor { repo: Option<usize>, commit: usize },
    /// 展开提交详情：提交信息的第 `line` 行。
    DetailMessage {
        repo: Option<usize>,
        commit: usize,
        line: usize,
    },
    /// 展开提交详情：修改内容汇总（文件数、增删行数），点击查看完整提交更改。
    DetailSummary { repo: Option<usize>, commit: usize },
    /// 展开提交详情：第 `file` 个改动文件，点击打开该文件差异。
    DetailFile {
        repo: Option<usize>,
        commit: usize,
        file: usize,
    },
    /// 展开提交详情：未直接列出的剩余改动文件提示，点击查看完整提交更改。
    DetailMoreFiles {
        repo: Option<usize>,
        commit: usize,
        rest: usize,
    },
    /// 展开提交详情：正在读取改动文件或读取失败/无改动文件。
    DetailStatus {
        repo: Option<usize>,
        commit: usize,
        failed: bool,
    },
    /// 可能还有更早的提交：读取下一批。
    More,
    /// 多仓库提交历史树中第 `repo` 个仓库可能还有更早的提交：读取下一批。
    RepoMore(usize),
}

/// 读取提交历史的依据，任何一项变化时重新读取。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct HistoryKey {
    /// 哪个历史面板。
    slot: HistorySlot,
    /// 仓库的根目录。
    root: PathBuf,
    /// `HEAD` 指向的提交号。
    head: String,
    /// 当前分支的上游（`origin/main`）和它指向的提交号；没有上游、文件历史或行历史时为 `None`。
    upstream: Option<(String, String)>,
    /// 其他仓库缺少本地分支缓存时记录的 `(ahead, behind)`，用于感知远程同步变化。
    sync: (u32, u32),
    /// 引用的版本：分支、标签变化时加 1。
    refs: u64,
    /// 显示的是哪种历史。
    mode: HistoryMode,
}

/// 读取提交历史的依据，与 [`HistoryKey`] 的各项对应。
///
/// 文件历史和行历史按文件所在的仓库读取：那可能是仓库列表中的其他仓库，不是当前仓库。
#[derive(Debug, Clone)]
struct Basis {
    slot: HistorySlot,
    root: PathBuf,
    head: String,
    upstream: Option<(String, String)>,
    sync: (u32, u32),
    mode: HistoryMode,
}

impl Basis {
    /// 是否与按引用版本 `refs` 记下的依据 `key` 相同。
    fn matches(&self, key: &HistoryKey, refs: u64) -> bool {
        key.slot == self.slot
            && key.root == self.root
            && key.head == self.head
            && key.upstream == self.upstream
            && key.sync == self.sync
            && key.refs == refs
            && key.mode == self.mode
    }

    /// 返回引用版本为 `refs` 时的依据。
    fn key(&self, refs: u64) -> HistoryKey {
        HistoryKey {
            slot: self.slot,
            root: self.root.clone(),
            head: self.head.clone(),
            upstream: self.upstream.clone(),
            sync: self.sync,
            refs,
            mode: self.mode.clone(),
        }
    }
}

/// 后台读取的一批提交历史。
pub(super) struct HistoryPage {
    /// 这一批提交（`--date-order`，接在已列出的提交后面）；失败时为原因。
    result: Result<Vec<Commit>, String>,
    /// 还有更早的提交时用来继续读取的流。
    stream: Option<LogStream>,
    /// 是否可能还有更早的提交。
    more: bool,
}

/// 后台读取提交历史的结果。
pub(super) enum HistoryOutcome {
    /// 按 `HistoryKey` 读取到的一批提交。
    Page(Box<HistoryKey>, HistoryPage),
    /// 多仓库树形提交历史中按 `HistoryKey` 读取到单个仓库的一批提交，附带解析出的上游分支名。
    RepoPage(Box<HistoryKey>, Option<String>, HistoryPage),
    /// 读取到的完整提交说明，复制到剪贴板。
    Message(Result<String, String>),
    /// 读取到的提交（提交号）的详情，用于悬停时的卡片。
    Card(String, Result<CommitCard, String>),
    /// 行历史中提交 `oid` 对那几行的改动，用于在预览标签中打开差异；`result` 为 `Ok(None)`
    /// 表示提交没有改这几行，改为打开整个提交的更改。
    LineDiff {
        request: u64,
        root: PathBuf,
        oid: String,
        parent: Option<String>,
        subject: String,
        title: String,
        result: Result<Option<Box<DiffView>>, String>,
    },
}

/// 多仓库树形提交历史中单个仓库的读取状态。
pub(crate) struct RepoHistory {
    /// 读取到的提交；尚未读取、仓库还没有提交或读取失败时为 `None`。
    pub(crate) recent: Option<Recent>,
    /// 已读取或正在读取的依据；与当前依据不同时重新读取。
    asked: Option<HistoryKey>,
    /// 是否有一次读取在后台进行；同一时刻只进行一次，结束后按最新依据补读。
    pub(crate) running: bool,
    /// 下一次到达的结果是否应整体替换旧列表（而非接在末尾）：避免刷新期间节点消失闪烁。
    replacing: bool,
    /// 继续读取更早的提交所用的 `git log`；读完或失败时为 `None`。
    stream: Option<LogStream>,
    /// 下一次继续读取时的批次大小（个）。
    batch: usize,
    /// 后台读取该仓库时确定的上游分支名，用于续读下一批时保持未推送/未拉取标记一致。
    upstream: Option<String>,
}

impl Default for RepoHistory {
    fn default() -> Self {
        Self {
            recent: None,
            asked: None,
            running: false,
            replacing: false,
            stream: None,
            batch: MULTI_HISTORY_BATCH,
            upstream: None,
        }
    }
}

/// 一个历史面板的状态。
pub(crate) struct History {
    /// 读取到的提交；尚未读取、仓库还没有提交或读取失败时为 `None`，这时不显示这一组。
    pub(crate) recent: Option<Recent>,
    /// 这个面板显示的目标；文件历史、行历史没有目标时为 `None`（不显示）。
    pub(crate) mode: Option<HistoryMode>,
    /// 已读取或正在读取的依据；与当前的依据不同时重新读取。
    asked: Option<HistoryKey>,
    /// 是否有一次读取在后台进行；同一时刻只进行一次，结束后按最新的依据补读。
    pub(crate) running: bool,
    /// 继续读取更早的提交所用的 `git log`；读完或失败时为 `None`。
    stream: Option<LogStream>,
    /// 下一次继续读取时的批次大小（个），每读一批翻倍。
    batch: usize,
    /// 引用的版本：分支、标签变化时加 1，提交上的引用随之重新读取。
    refs: u64,
    /// 展开状态、拖动高度、滚动和高度的过渡，默认展开。
    pub(crate) drawer: Drawer,
    /// 这一组是因为显示了 Git 面板才收起的：面板隐藏时重新展开；期间手动展开、收起后清除。
    pub(super) folded_for_panel: bool,
    /// `recent` 或多仓库历史的版本，每换一次加 1。
    version: u64,
    /// 绘制时记下的 `version`：之后历史换过，记下的下标就对不上了，点击不处理。
    drawn: u64,
    /// 详情卡片换到另一个提交时从原来的行滑过去：开始时相对新位置的纵向偏移（逻辑像素）和
    /// 时钟；不在滑动中时为 `None`。
    pub(crate) card_slide: Option<(f32, crate::app::animation::Clock)>,
    /// 多仓库模式下按仓库根目录保存的分支提交历史。
    pub(crate) repos: HashMap<PathBuf, RepoHistory>,
    /// 多仓库模式下各仓库独立的引用版本：单个仓库的分支、标签变化只刷新该仓库。
    repo_refs: HashMap<PathBuf, u64>,
    /// 多仓库模式下在提交历史树中被折叠的仓库根目录集合（默认全部展开）。
    pub(crate) folded_repos: HashSet<PathBuf>,
    /// 在提交历史树中已展开查看详情（修改人、提交信息与修改内容）的提交集合：`(仓库根目录, 提交号)`。
    pub(crate) expanded_commits: HashSet<(PathBuf, String)>,
}

impl History {
    fn new(slot: HistorySlot) -> History {
        History {
            recent: None,
            mode: match slot {
                HistorySlot::Branch => Some(HistoryMode::Branch),
                HistorySlot::File | HistorySlot::Lines => None,
            },
            asked: None,
            running: false,
            stream: None,
            batch: HISTORY_BATCH,
            refs: 0,
            drawer: Drawer::new(true),
            folded_for_panel: false,
            version: 0,
            drawn: 0,
            card_slide: None,
            repos: HashMap::new(),
            repo_refs: HashMap::new(),
            folded_repos: HashSet::new(),
            expanded_commits: HashSet::new(),
        }
    }

    /// 绘制完这一组后调用：记下绘制时的版本。
    pub(crate) fn hits_drawn(&mut self) {
        self.drawn = self.version;
    }

    /// 绘制时记下的各提交的下标是否仍然有效。
    pub(in crate::app) fn hits_current(&self) -> bool {
        self.drawn == self.version
    }

    /// 分支或标签变化了：下次绘制时重新读取。
    pub(in crate::app) fn outdate(&mut self) {
        self.refs += 1;
    }

    /// 返回第 `i` 个提交和它的位置。
    pub(crate) fn commit(&self, i: usize) -> Option<(&Commit, Side)> {
        let recent = self.recent.as_ref()?;
        Some((recent.commits.get(i)?, *recent.sides.get(i)?))
    }
}

/// 提交视图中三个独立的历史面板，以及悬停卡片共用的缓存和自动跟随上次见到的文件、光标与选区。
pub(crate) struct Histories {
    pub(crate) panels: [History; 3],
    /// 各提交的详情卡片，按提交号；各个面板共用。
    pub(super) cards: HashMap<String, CardState>,
    /// 上一次自动跟随的活动文件：只在切换文件时自动打开、更新文件历史面板。
    auto_file: Option<PathBuf>,
    /// 上一次自动跟随的行：只在光标所在的行（或选区）变化时自动打开、更新行历史面板。
    auto_lines: Option<(PathBuf, usize, usize)>,
}

impl Default for Histories {
    fn default() -> Self {
        Histories {
            panels: std::array::from_fn(|i| History::new(HistorySlot::ALL[i])),
            cards: HashMap::new(),
            auto_file: None,
            auto_lines: None,
        }
    }
}

impl Histories {
    pub(crate) fn get(&self, slot: HistorySlot) -> &History {
        &self.panels[slot.index()]
    }

    pub(crate) fn get_mut(&mut self, slot: HistorySlot) -> &mut History {
        &mut self.panels[slot.index()]
    }

    /// 换了当前仓库时的新状态：单仓库「提交历史」按新的当前仓库重新读取，多仓库「提交历史」树
    /// （`repos`、`folded_repos`）连同展开状态、高度一起保留；文件历史和行历史跟着文件所在的仓库，
    /// 保持不变。
    pub(super) fn switched(self) -> Histories {
        let Histories {
            mut panels,
            cards,
            auto_file,
            auto_lines,
        } = self;
        let old = std::mem::replace(&mut panels[0], History::new(HistorySlot::Branch));
        panels[0] = History {
            drawer: Drawer {
                motion: None,
                ..old.drawer
            },
            folded_for_panel: old.folded_for_panel,
            repos: old.repos,
            repo_refs: old.repo_refs,
            folded_repos: old.folded_repos,
            expanded_commits: old.expanded_commits,
            ..History::new(HistorySlot::Branch)
        };
        Histories {
            panels,
            cards,
            auto_file,
            auto_lines,
        }
    }

    /// 绘制完所有历史面板后调用：记下各面板绘制时的版本。
    pub(crate) fn hits_drawn(&mut self) {
        for panel in &mut self.panels {
            panel.hits_drawn();
        }
    }

    /// 仓库 `root` 的分支或标签变化了：单仓库与文件/行历史面板照常标记过期，多仓库树仅标记
    /// `root` 对应子树过期，不重读其余仓库。
    pub(in crate::app) fn outdate_repo(&mut self, root: &Path) {
        for panel in &mut self.panels {
            panel.outdate();
        }
        *self.panels[0]
            .repo_refs
            .entry(root.to_path_buf())
            .or_insert(0) += 1;
    }
}

/// 按 `key` 读取历史时的日志筛选条件：分支历史是当前分支与上游，文件历史只看改过该文件的提交，
/// 行历史只看改过那几行的提交。
fn history_query(key: &HistoryKey) -> LogQuery {
    match &key.mode {
        HistoryMode::Branch => {
            let mut branches = vec!["HEAD".to_owned()];
            branches.extend(key.upstream.as_ref().map(|(name, _)| name.clone()));
            LogQuery {
                branches,
                ..LogQuery::default()
            }
        }
        HistoryMode::File(path) => LogQuery {
            path: Some(path.clone()),
            ..LogQuery::default()
        },
        HistoryMode::Lines { path, start, end } => LogQuery {
            path: Some(path.clone()),
            lines: Some((*start, *end)),
            ..LogQuery::default()
        },
    }
}

impl App {
    /// `slot` 面板现在显示的历史；文件历史、行历史没有目标时为 `None`。
    pub(crate) fn history_mode(&self, slot: HistorySlot) -> Option<&HistoryMode> {
        self.git.commit.histories.get(slot).mode.as_ref()
    }

    /// `slot` 面板读取的仓库：分支历史是当前仓库，文件历史和行历史是文件所在的仓库（可能是
    /// 仓库列表中的其他仓库）。
    fn history_root(&self, slot: HistorySlot) -> Option<PathBuf> {
        match self.history_mode(slot)? {
            HistoryMode::Branch => self.git.root.clone(),
            HistoryMode::File(path) | HistoryMode::Lines { path, .. } => {
                Some(self.repo_of(path)?.0)
            }
        }
    }

    /// 提交历史面板标题的文字：查看文件或行的历史时写明是哪个文件、哪几行。
    pub(crate) fn history_group_title(&self, slot: HistorySlot) -> String {
        match self.history_mode(slot) {
            Some(HistoryMode::Branch) | None => t!("git-history-group").to_owned(),
            Some(HistoryMode::File(path)) => {
                t!(
                    "git-history-file-group",
                    name = winc_editor::display_name(path)
                )
            }
            Some(HistoryMode::Lines { path, start, end }) => {
                let name = winc_editor::display_name(path);
                let (start, end) = (start.to_string(), end.to_string());
                t!(
                    "git-history-lines-group",
                    name = name,
                    start = start,
                    end = end
                )
            }
        }
    }

    /// `slot` 面板在设置中是否开启（默认为否）。分支历史、文件历史、行历史各有开关。
    fn history_enabled(&self, slot: HistorySlot) -> bool {
        match slot {
            HistorySlot::Branch => self.config.git_commit_history == Some(true),
            HistorySlot::File => self.config.git_file_history == Some(true),
            HistorySlot::Lines => self.config.git_line_history == Some(true),
        }
    }

    /// 在提交视图的 `slot` 面板中显示 `mode` 的历史（显式命令、右键菜单）：打开侧栏并切到
    /// 提交视图，展开这个面板并滚到最上面。`mode` 与现在相同的不重新读取。
    ///
    /// 返回是否打开：设置中关闭了对应的历史（文件历史、行历史）时不打开，提示先在设置中
    /// 开启，返回 `false`。
    pub(in crate::app) fn show_history_mode(&mut self, mode: HistoryMode) -> bool {
        let slot = mode.slot();
        if !self.history_enabled(slot) {
            let message = match slot {
                HistorySlot::File => t!("git-file-history-disabled"),
                HistorySlot::Lines => t!("git-line-history-disabled"),
                HistorySlot::Branch => t!("git-commit-history-disabled"),
            };
            self.flash(message);
            return false;
        }
        if !self.panels.sidebar.visible {
            self.set_sidebar(true);
        }
        self.set_sidebar_view(winc_layout::SidebarView::Commit);
        let history = self.git.commit.histories.get_mut(slot);
        if history.mode.as_ref() != Some(&mode) {
            history.mode = Some(mode);
            history.drawer.scroll = 0.0;
            history.version += 1;
        }
        history.folded_for_panel = false;
        let open = history.drawer.open;
        if !open {
            self.toggle_history(slot);
        }
        if self.git.status.is_none() && !self.git.commit.staging_active() {
            self.git_refresh();
        }
        self.request_redraw();
        true
    }

    /// 记下此刻自动跟随的活动文件与选中行：显式打开历史之后调用，避免下一帧自动跟随覆盖它。
    pub(in crate::app) fn note_history_context(&mut self) {
        let path = self.active_history_path();
        self.git.commit.histories.auto_file = path;
        let lines = self.active_selection_lines();
        self.git.commit.histories.auto_lines = lines;
    }

    /// 提交视图里选中了文件 `path`：自动显示它的文件历史（设置中开启了文件历史、文件在任一
    /// 已知仓库中时）。
    pub(in crate::app) fn history_preview_file(&mut self, path: &Path) {
        if !self.history_enabled(HistorySlot::File) {
            return;
        }
        let Some((_, resolved)) = self.repo_of(path) else {
            return;
        };
        self.set_history_auto(HistorySlot::File, HistoryMode::File(resolved));
    }

    /// 当前活动标签对应的文件路径：普通文件取文档路径，Git 差异标签取差异的文件，合并差异
    /// 标签取当前选中的那一段。
    fn active_history_path(&self) -> Option<PathBuf> {
        let doc = self.editor.active()?;
        if let Some(path) = &doc.path {
            return Some(path.clone());
        }
        if let Some(tab) = self.git.diff_tabs.get(&doc.id) {
            return Some(tab.path.clone());
        }
        self.combined_current_path(doc.id).map(Path::to_path_buf)
    }

    /// 文件 `path` 在所在仓库中的路径；不在任一已知仓库中时为 `None`。
    ///
    /// 文件所在的仓库不一定是当前仓库：仓库列表中的其他仓库同样适用。
    fn repo_file(&self, path: &Path) -> Option<PathBuf> {
        Some(self.repo_of(path)?.1)
    }

    /// 当前活动编辑文档中光标所在的行（有选区时为选中的那几行）在 `HEAD` 中的行范围（从 1 起，
    /// 含两端），以及文件在所在仓库中的路径；不是文件或不在仓库中时为 `None`。
    ///
    /// 没有选区时按光标所在的一行查找：行历史跟着光标走。`git log -L` 按 `HEAD` 中的行号
    /// 查找：未提交的改动先按与 `HEAD` 的差异换算（行改动由编辑器在后台更新），新加的行换成
    /// 它所在位置在 `HEAD` 中的那一行。
    fn active_selection_lines(&self) -> Option<(PathBuf, usize, usize)> {
        let index = self.editor.active?;
        let doc = &self.editor.documents[index];
        let path = doc.path.clone()?;
        let resolved = self.repo_file(&path)?;
        let text = doc.text();
        let (from, to) = (doc.selection.from(), doc.selection.to());
        let first = text.line_of(from);
        // 选区结束在下一行行首时，那一行没有被选中。
        let last = match text.line_of(to) {
            line if line > first && text.line_start(line) == to => line - 1,
            line => line,
        };
        let hunks = self.git.changes.hunks(doc.id);
        let range = (head_line(hunks, first) + 1, head_line(hunks, last) + 1);
        Some((resolved, range.0, range.1))
    }

    /// 每帧绘制提交视图之前调用：设置中开启了文件历史、行历史时，跟随活动的文件与光标
    /// （选中的行），自动打开、更新文件历史与行历史面板；关闭时清空并收起对应面板，等
    /// 设置中开启后再次跟随、打开。
    ///
    /// 活动标签不是文件（点开历史中的提交查看更改、打开日志或输出等）时不跟随：保留上次的
    /// 文件历史与行历史面板，点击历史中的提交不会把它们收起。
    fn track_history_context(&mut self) {
        let file_on = self.history_enabled(HistorySlot::File);
        let lines_on = self.history_enabled(HistorySlot::Lines);
        if !file_on {
            self.git.commit.histories.auto_file = None;
            self.clear_history_slot(HistorySlot::File);
        }
        if !lines_on {
            self.git.commit.histories.auto_lines = None;
            self.clear_history_slot(HistorySlot::Lines);
        }
        let Some(path) = self.active_history_path() else {
            return;
        };
        if file_on && self.git.commit.histories.auto_file.as_deref() != Some(path.as_path()) {
            self.git.commit.histories.auto_file = Some(path.clone());
            match self.repo_file(&path) {
                Some(path) => {
                    self.set_history_auto(HistorySlot::File, HistoryMode::File(path));
                }
                None => self.clear_history_slot(HistorySlot::File),
            }
        }
        if !lines_on {
            return;
        }
        let lines = self.active_selection_lines();
        if self.git.commit.histories.auto_lines != lines {
            self.git.commit.histories.auto_lines = lines.clone();
            match lines {
                Some((path, start, end)) => {
                    let mode = HistoryMode::Lines { path, start, end };
                    self.set_history_auto(HistorySlot::Lines, mode);
                }
                None => self.clear_history_slot(HistorySlot::Lines),
            }
        }
    }

    /// 自动跟随到一个新的目标：更新面板并展开（原来收起时立即展开）。
    fn set_history_auto(&mut self, slot: HistorySlot, mode: HistoryMode) {
        let changed = self.git.commit.histories.get(slot).mode.as_ref() != Some(&mode);
        if !changed {
            return;
        }
        let open = self.git.commit.histories.get(slot).drawer.open;
        let history = self.git.commit.histories.get_mut(slot);
        history.mode = Some(mode);
        history.drawer.scroll = 0.0;
        history.version += 1;
        history.folded_for_panel = false;
        if !open {
            self.toggle_history(slot);
        }
        self.request_redraw();
    }

    /// 清空 `slot` 面板（文件不在仓库中、没有选中行，或点标题上的「×」）：下一次自动跟随时
    /// 按新的目标重新读取。
    fn clear_history_slot(&mut self, slot: HistorySlot) {
        let history = self.git.commit.histories.get_mut(slot);
        if history.mode.is_none() && history.recent.is_none() {
            return;
        }
        history.mode = None;
        history.recent = None;
        history.stream = None;
        if !history.running {
            history.asked = None;
        }
        history.drawer.scroll = 0.0;
        history.version += 1;
        history.folded_for_panel = false;
        self.request_redraw();
    }

    /// `slot` 面板是否处于多仓库树形模式：提交历史面板且开启了多仓库「显示全部仓库」。
    pub(crate) fn history_multi_repo(&self, slot: HistorySlot) -> bool {
        slot == HistorySlot::Branch && self.commit_shows_others()
    }

    /// `slot` 面板是否有可以展示的提交历史。
    pub(crate) fn history_has_content(&self, slot: HistorySlot) -> bool {
        if self.history_multi_repo(slot) {
            if !self.history_enabled(slot) {
                return false;
            }
            let history = self.git.commit.histories.get(slot);
            return self.git.repositories.iter().any(|root| {
                history
                    .repos
                    .get(root)
                    .is_some_and(|entry| entry.recent.is_some())
            });
        }
        self.git.commit.histories.get(slot).recent.is_some()
    }

    /// 多仓库提交历史树中第 `repo` 个仓库是否折叠（默认全部展开）。
    pub(crate) fn history_repo_folded(&self, repo: usize) -> bool {
        let Some(root) = self.git.repositories.get(repo) else {
            return false;
        };
        self.git
            .commit
            .histories
            .get(HistorySlot::Branch)
            .folded_repos
            .contains(root)
    }

    /// 多仓库提交历史树中第 `repo` 个仓库已读取到的历史。
    pub(crate) fn history_repo_recent(&self, repo: usize) -> Option<&Recent> {
        let root = self.git.repositories.get(repo)?;
        self.git
            .commit
            .histories
            .get(HistorySlot::Branch)
            .repos
            .get(root)?
            .recent
            .as_ref()
    }

    /// 多仓库提交历史树中第 `repo` 个仓库是否正在后台读取。
    pub(crate) fn history_repo_running(&self, repo: usize) -> bool {
        let Some(root) = self.git.repositories.get(repo) else {
            return false;
        };
        self.git
            .commit
            .histories
            .get(HistorySlot::Branch)
            .repos
            .get(root)
            .is_some_and(|entry| entry.running)
    }

    /// 解析 `slot` 面板中指向提交的目标（单仓库 `Commit` 或多仓库树 `RepoCommit`），返回所属仓库、
    /// 提交信息和推送/拉取状态。
    pub(crate) fn history_commit_target(
        &self,
        slot: HistorySlot,
        target: HistoryTarget,
    ) -> Option<(PathBuf, &Commit, Side)> {
        match target {
            HistoryTarget::Commit(i) => {
                let (commit, side) = self.git.commit.histories.get(slot).commit(i)?;
                let root = self.history_root(slot)?;
                Some((root, commit, side))
            }
            HistoryTarget::RepoCommit(repo, i) => {
                let root = self.git.repositories.get(repo)?.clone();
                let recent = self.history_repo_recent(repo)?;
                let commit = recent.commits.get(i)?;
                let side = *recent.sides.get(i)?;
                Some((root, commit, side))
            }
            _ => None,
        }
    }

    /// 提交 `(root, oid)` 在 `slot` 面板中是否已展开树形详情。
    pub(crate) fn history_commit_expanded(
        &self,
        slot: HistorySlot,
        root: &Path,
        oid: &str,
    ) -> bool {
        self.git
            .commit
            .histories
            .get(slot)
            .expanded_commits
            .contains(&(root.to_path_buf(), oid.to_owned()))
    }

    /// 按 `(repo, commit)` 解析提交所属仓库与 `Commit` 引用，供树形详情行绘制与点击共用。
    pub(crate) fn history_detail_commit(
        &self,
        slot: HistorySlot,
        repo: Option<usize>,
        commit: usize,
    ) -> Option<(PathBuf, &Commit)> {
        let target = match repo {
            Some(repo) => HistoryTarget::RepoCommit(repo, commit),
            None => HistoryTarget::Commit(commit),
        };
        let (root, c, _) = self.history_commit_target(slot, target)?;
        Some((root, c))
    }

    /// 计算展开一条提交后的详情行数（与 [`App::push_commit_detail_lines`] 严格一致）。
    fn commit_detail_line_count(&self, commit: &Commit) -> usize {
        let state = self.git.commit.histories.cards.get(&commit.oid);
        let msg_lines = match state {
            Some(CardState::Ready(card)) => {
                history_detail_message_lines(&card.message).len().max(1)
            }
            _ => 1,
        };
        let content_lines = match state {
            Some(CardState::Ready(card)) => {
                if card.files.is_empty() {
                    1
                } else {
                    let listed = card.files.len().min(HISTORY_DETAIL_MAX_FILES);
                    let more = usize::from(card.files.len() > HISTORY_DETAIL_MAX_FILES);
                    1 + listed + more
                }
            }
            _ => 1,
        };
        // 修改人（1 行） + 提交信息（msg_lines） + 修改内容（content_lines）。
        1 + msg_lines + content_lines
    }

    /// 将已展开提交的树形详情行依次追加到 `lines`。
    fn push_commit_detail_lines(
        &self,
        lines: &mut Vec<HistoryLine>,
        repo: Option<usize>,
        commit_idx: usize,
        commit: &Commit,
    ) {
        lines.push(HistoryLine::DetailAuthor {
            repo,
            commit: commit_idx,
        });
        let state = self.git.commit.histories.cards.get(&commit.oid);
        let msg_count = match state {
            Some(CardState::Ready(card)) => {
                history_detail_message_lines(&card.message).len().max(1)
            }
            _ => 1,
        };
        for line in 0..msg_count {
            lines.push(HistoryLine::DetailMessage {
                repo,
                commit: commit_idx,
                line,
            });
        }
        match state {
            Some(CardState::Ready(card)) if card.files.is_empty() => {
                lines.push(HistoryLine::DetailStatus {
                    repo,
                    commit: commit_idx,
                    failed: false,
                });
            }
            Some(CardState::Ready(card)) => {
                lines.push(HistoryLine::DetailSummary {
                    repo,
                    commit: commit_idx,
                });
                let listed = card.files.len().min(HISTORY_DETAIL_MAX_FILES);
                for file in 0..listed {
                    lines.push(HistoryLine::DetailFile {
                        repo,
                        commit: commit_idx,
                        file,
                    });
                }
                if card.files.len() > listed {
                    lines.push(HistoryLine::DetailMoreFiles {
                        repo,
                        commit: commit_idx,
                        rest: card.files.len() - listed,
                    });
                }
            }
            Some(CardState::Failed) => {
                lines.push(HistoryLine::DetailStatus {
                    repo,
                    commit: commit_idx,
                    failed: true,
                });
            }
            _ => {
                lines.push(HistoryLine::DetailStatus {
                    repo,
                    commit: commit_idx,
                    failed: false,
                });
            }
        }
    }

    /// 返回 `slot` 面板展开时标题下面的各行：单仓库时列出各个提交及其已展开的树形详情（以及
    /// 「加载更早的提交」）；多仓库提交历史时按仓库列表顺序以树形结构列出所有有提交历史的仓库、
    /// 提交及其已展开的详情。
    pub(crate) fn history_lines(&self, slot: HistorySlot) -> Vec<HistoryLine> {
        if self.history_multi_repo(slot) {
            if !self.history_enabled(slot) {
                return Vec::new();
            }
            let history = self.git.commit.histories.get(slot);
            let mut lines = Vec::new();
            for (repo, root) in self.git.repositories.iter().enumerate() {
                let Some(recent) = history.repos.get(root).and_then(|r| r.recent.as_ref()) else {
                    continue;
                };
                lines.push(HistoryLine::Repo(repo));
                if history.folded_repos.contains(root) {
                    continue;
                }
                for (i, commit) in recent.commits.iter().enumerate() {
                    lines.push(HistoryLine::RepoCommit(repo, i));
                    if self.history_commit_expanded(slot, root, &commit.oid) {
                        self.push_commit_detail_lines(&mut lines, Some(repo), i, commit);
                    }
                }
                if recent.more {
                    lines.push(HistoryLine::RepoMore(repo));
                }
            }
            return lines;
        }
        let Some(recent) = self.git.commit.histories.get(slot).recent.as_ref() else {
            return Vec::new();
        };
        let root = self.history_root(slot);
        let mut lines = Vec::new();
        for (i, commit) in recent.commits.iter().enumerate() {
            lines.push(HistoryLine::Commit(i));
            if let Some(root) = root.as_ref()
                && self.history_commit_expanded(slot, root, &commit.oid)
            {
                self.push_commit_detail_lines(&mut lines, None, i, commit);
            }
        }
        if recent.more {
            lines.push(HistoryLine::More);
        }
        lines
    }

    /// 鼠标从提交历史的一个提交移到（或随列表滚动换到）另一个提交时，返回详情卡片是否直接换成
    /// 新提交的卡片：卡片已显示时不重新计时，从原来的行滑到新的行；否则返回 `false`。
    pub(crate) fn move_history_card(&mut self, from: Hover, to: Hover) -> bool {
        let commit = |hover| match hover {
            Hover::Commit(CommitTarget::History(
                slot,
                target @ (HistoryTarget::Commit(_) | HistoryTarget::RepoCommit(..)),
            )) => Some((slot, target)),
            _ => None,
        };
        let (Some((from_slot, from)), Some((to_slot, to))) = (commit(from), commit(to)) else {
            return false;
        };
        if !self.overlays.tooltip.shown || from_slot != to_slot {
            return false;
        }
        // 已展开树形详情的提交不再显示浮动卡片，移到此类提交时关闭卡片而非滑行保持。
        if let Some((root, commit, _)) = self.history_commit_target(to_slot, to)
            && self.history_commit_expanded(to_slot, &root, &commit.oid)
        {
            return false;
        }
        let lines = self.history_lines(to_slot);
        let row_index = |target| match target {
            HistoryTarget::RepoCommit(repo, i) => lines
                .iter()
                .position(|line| *line == HistoryLine::RepoCommit(repo, i)),
            HistoryTarget::Commit(i) => lines
                .iter()
                .position(|line| *line == HistoryLine::Commit(i)),
            _ => None,
        };
        let (Some(from_row), Some(to_row)) = (row_index(from), row_index(to)) else {
            return false;
        };
        // 各行等高、连续排列，原来那一行与新的一行相距的行数即卡片要移动的距离。
        let offset = (from_row as f32 - to_row as f32) * COMMIT_ROW;
        let slide = self.clock(crate::app::animation::HISTORY_CARD_SLIDE);
        self.git.commit.histories.get_mut(to_slot).card_slide = slide.map(|clock| (offset, clock));
        true
    }

    /// 每帧绘制提交视图之前调用：依据变化时在后台重新读取，滚动到末尾时继续读取更早的提交，
    /// 终点高度变化时开始过渡，滚动位置限制在范围内。
    pub(crate) fn track_history(&mut self) {
        self.track_history_context();
        for slot in HistorySlot::ALL {
            self.load_history(slot);
        }
        self.track_history_card();
        let clock = self.section_clock();
        for slot in HistorySlot::ALL {
            let settled = self.history_settled_height(slot);
            self.git
                .commit
                .histories
                .get_mut(slot)
                .drawer
                .track(settled, clock);
            let scroll = self.git.commit.histories.get(slot).drawer.scroll;
            self.set_pane_scroll(ScrollTarget::CommitHistory(slot), scroll);
        }
    }

    /// 当前的读取依据；没有目标、设置中关闭了对应的历史（提交历史、文件历史、行历史各有
    /// 开关）、没有仓库、尚未读到状态或还没有提交时为 `None`。
    ///
    /// 分支历史读当前仓库；文件历史和行历史读文件所在的仓库（可以是仓库列表中的其他仓库，
    /// 当前仓库没有选中它也一样）。
    fn history_basis(&self, slot: HistorySlot) -> Option<Basis> {
        let history = self.git.commit.histories.get(slot);
        let mode = history.mode.as_ref()?;
        if !self.history_enabled(slot) {
            return None;
        }
        let (root, head, upstream) = match mode {
            HistoryMode::Branch => {
                let root = self.git.root.clone()?;
                let head = self.git.status.as_ref()?.oid.clone()?;
                let upstream = self.upstream_for_branches(&self.git.branches);
                (root, head, upstream)
            }
            HistoryMode::File(path) | HistoryMode::Lines { path, .. } => {
                let (root, _) = self.repo_of(path)?;
                let head = self.repo_head(&root)?;
                (root, head, None)
            }
        };
        Some(Basis {
            slot,
            root,
            head,
            upstream,
            sync: (0, 0),
            mode: mode.clone(),
        })
    }

    /// 从分支列表里取出当前本地分支对应的上游名和远程提交号。
    fn upstream_for_branches(
        &self,
        branches: &[winc_editor::git::Branch],
    ) -> Option<(String, String)> {
        let branch = branches.iter().find(|b| b.current && !b.remote)?;
        let name = branch.upstream.as_deref()?;
        let remote = branches.iter().find(|r| r.remote && r.name == name)?;
        Some((name.to_owned(), remote.oid.clone()))
    }

    /// 多仓库提交历史树中单个仓库 `root` 的读取依据。
    fn repo_history_basis(&self, root: &Path) -> Option<Basis> {
        if !self.history_enabled(HistorySlot::Branch) {
            return None;
        }
        let head = self.repo_head(root)?;
        let (upstream, sync) = if self.git.root.as_deref() == Some(root) {
            (self.upstream_for_branches(&self.git.branches), (0, 0))
        } else {
            let upstream = self
                .git
                .kept
                .get(root)
                .and_then(|kept| self.upstream_for_branches(&kept.branches));
            let sync = if upstream.is_some() {
                (0, 0)
            } else {
                let state = self.place_state(root);
                (state.ahead, state.behind)
            };
            (upstream, sync)
        };
        Some(Basis {
            slot: HistorySlot::Branch,
            root: root.to_path_buf(),
            head,
            upstream,
            sync,
            mode: HistoryMode::Branch,
        })
    }

    /// 仓库 `root` 的 `HEAD` 提交号：当前仓库取最新的状态，其他仓库取各仓库摘要里最后一次
    /// 读到的。
    fn repo_head(&self, root: &Path) -> Option<String> {
        if self.git.root.as_deref() == Some(root) {
            return self.git.status.as_ref()?.oid.clone();
        }
        let summaries = self
            .git
            .summaries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        summaries.get(root)?.oid.clone()
    }

    /// 依据与已读取的不同时从头在后台读取；滚动到末尾时继续读取更早的提交。已有一次读取在进行
    /// 时等它结束。
    fn load_history(&mut self, slot: HistorySlot) {
        if self.history_multi_repo(slot) {
            self.load_multi_repo_history();
            return;
        }
        let refs = self.git.commit.histories.get(slot).refs;
        let same = {
            let history = self.git.commit.histories.get(slot);
            match (self.history_basis(slot), history.asked.as_ref()) {
                (None, None) => true,
                (Some(basis), Some(asked)) => basis.matches(asked, refs),
                _ => false,
            }
        };
        if same {
            let more = self
                .git
                .commit
                .histories
                .get(slot)
                .recent
                .as_ref()
                .is_some_and(|r| r.more);
            if more && !self.git.commit.histories.get(slot).running && self.history_near_end(slot) {
                self.load_more_history(slot);
            }
            return;
        }
        // 依据变了：正在进行的读取返回时按依据不符丢弃，届时下一帧再读取。
        if self.git.commit.histories.get(slot).running {
            return;
        }
        let key = self.history_basis(slot).map(|basis| basis.key(refs));
        {
            let history = self.git.commit.histories.get_mut(slot);
            history.asked = key.clone();
            history.recent = None;
            history.stream = None;
            history.batch = HISTORY_BATCH;
            history.version += 1;
        }
        if let Some(key) = key {
            self.start_history(key);
        }
    }

    /// 多仓库提交历史树：为每个仓库检查读取依据，变化的仓库独立在后台重新读取第一批提交。
    fn load_multi_repo_history(&mut self) {
        let slot = HistorySlot::Branch;
        if !self.history_enabled(slot) {
            let history = self.git.commit.histories.get_mut(slot);
            if !history.repos.is_empty() {
                history.repos.clear();
                history.version += 1;
            }
            return;
        }
        let listed: HashSet<PathBuf> = self.git.repositories.iter().cloned().collect();
        {
            let history = self.git.commit.histories.get_mut(slot);
            let before_repos = history.repos.len();
            let before_expanded = history.expanded_commits.len();
            history.repos.retain(|root, _| listed.contains(root));
            history.repo_refs.retain(|root, _| listed.contains(root));
            history.folded_repos.retain(|root| listed.contains(root));
            history
                .expanded_commits
                .retain(|(root, _)| listed.contains(root));
            if history.repos.len() != before_repos
                || history.expanded_commits.len() != before_expanded
            {
                history.version += 1;
            }
        }
        let repos = self.git.repositories.clone();
        for root in repos {
            let refs = self
                .git
                .commit
                .histories
                .get(slot)
                .repo_refs
                .get(&root)
                .copied()
                .unwrap_or(0);
            let basis = self.repo_history_basis(&root);
            let (same, running) = {
                let history = self.git.commit.histories.get(slot);
                match history.repos.get(&root) {
                    Some(entry) => {
                        let same = match (basis.as_ref(), entry.asked.as_ref()) {
                            (None, None) => true,
                            (Some(b), Some(asked)) => b.matches(asked, refs),
                            _ => false,
                        };
                        (same, entry.running)
                    }
                    None => (basis.is_none(), false),
                }
            };
            if same || running {
                continue;
            }
            let key = basis.map(|b| b.key(refs));
            {
                let history = self.git.commit.histories.get_mut(slot);
                let entry = history.repos.entry(root).or_default();
                entry.asked = key.clone();
                if key.is_none() {
                    entry.recent = None;
                    entry.replacing = false;
                } else {
                    entry.replacing = true;
                }
                entry.stream = None;
                entry.upstream = None;
                entry.batch = MULTI_HISTORY_BATCH;
                history.version += 1;
            }
            if let Some(key) = key {
                self.start_repo_history(key);
            }
        }
    }

    /// 在多仓库提交历史树中继续读取第 `repo` 个仓库更早的提交。
    fn load_more_repo_history(&mut self, repo: usize) {
        let Some(root) = self.git.repositories.get(repo).cloned() else {
            return;
        };
        let slot = HistorySlot::Branch;
        let (running, more, asked, refs) = {
            let history = self.git.commit.histories.get(slot);
            let Some(entry) = history.repos.get(&root) else {
                return;
            };
            (
                entry.running,
                entry.recent.as_ref().is_some_and(|r| r.more),
                entry.asked.clone(),
                history.repo_refs.get(&root).copied().unwrap_or(0),
            )
        };
        if running || !more {
            return;
        }
        let Some(asked) = asked else {
            return;
        };
        let Some(basis) = self.repo_history_basis(&root) else {
            return;
        };
        if !basis.matches(&asked, refs) {
            // 依据已变化（例如刚刚提交或远端引用刷新），旧流不再匹配；按新依据重新读取。
            self.load_multi_repo_history();
            return;
        }
        self.start_repo_history(asked);
    }

    /// 在后台为多仓库提交历史树中的单个仓库读取一批提交。
    fn start_repo_history(&mut self, key: HistoryKey) {
        let slot = HistorySlot::Branch;
        let (max, held, known_upstream) = {
            let history = self.git.commit.histories.get_mut(slot);
            let entry = history.repos.entry(key.root.clone()).or_default();
            entry.running = true;
            (entry.batch, entry.stream.take(), entry.upstream.clone())
        };
        let root = key.root.clone();
        let sender = self.git.commit.results.0.clone();
        self.spawn_git(UserEvent::GitCommit, move |tool| {
            let git = tool.as_ref().map_err(unusable);
            let read = git.and_then(|git| {
                let upstream = if let Some((name, _)) = &key.upstream {
                    Some(name.clone())
                } else if held.is_some() {
                    known_upstream
                } else if key.sync != (0, 0) {
                    let cancel = winc_editor::format::Cancel::default();
                    let branches = git.branches(&root, &cancel).unwrap_or_default();
                    branches
                        .iter()
                        .find(|b| b.current && !b.remote)
                        .and_then(|b| b.upstream.as_deref())
                        .filter(|name| branches.iter().any(|r| r.remote && r.name == *name))
                        .map(str::to_owned)
                } else {
                    None
                };
                let mut stream = match held {
                    Some(stream) => stream,
                    None => {
                        let mut branches = vec!["HEAD".to_owned()];
                        branches.extend(upstream.clone());
                        let query = LogQuery {
                            branches,
                            ..LogQuery::default()
                        };
                        git.log_stream(&root, &query)?
                    }
                };
                let commits = stream.next(max)?;
                let more = commits.len() >= max;
                Ok((upstream, commits, more.then_some(stream), more))
            });
            let (upstream, page) = match read {
                Ok((upstream, commits, stream, more)) => (
                    upstream,
                    HistoryPage {
                        result: Ok(commits),
                        stream,
                        more,
                    },
                ),
                Err(e) => (
                    None,
                    HistoryPage {
                        result: Err(e),
                        stream: None,
                        more: false,
                    },
                ),
            };
            let _ = sender.send(Outcome::History(HistoryOutcome::RepoPage(
                Box::new(key),
                upstream,
                page,
            )));
        });
    }

    /// 继续读取更早的提交：点击「加载更早的提交」，或在组内滚动到末尾附近。
    fn load_more_history(&mut self, slot: HistorySlot) {
        let history = self.git.commit.histories.get(slot);
        if history.running || !history.recent.as_ref().is_some_and(|r| r.more) {
            return;
        }
        let refs = history.refs;
        let Some(key) = self.history_basis(slot).map(|basis| basis.key(refs)) else {
            return;
        };
        self.start_history(key);
    }

    /// 组内是否已滚到末尾附近（还差不到一屏）：继续读取更早的提交。
    fn history_near_end(&self, slot: HistorySlot) -> bool {
        let history = self.git.commit.histories.get(slot);
        if !history.drawer.open || history.drawer.motion.is_some() {
            return false;
        }
        let Some(rows) = self.history_rows_area(slot) else {
            return false;
        };
        let max = self.history_max_scroll(slot);
        max - history.drawer.scroll <= rows.h.max(COMMIT_ROW)
    }

    /// 在后台读取 `key` 对应历史的一批提交：已有的流从上次停下的地方继续读，否则新开一个
    /// `git log`。读满一批时保留流，供之后继续读取更早的提交。
    ///
    /// 在历史所在的仓库（`key.root`）中执行：文件历史、行历史可能属于其他仓库，当前仓库
    /// 没有选中它。
    fn start_history(&mut self, key: HistoryKey) {
        let slot = key.slot;
        let history = self.git.commit.histories.get_mut(slot);
        let max = history.batch;
        let held = history.stream.take();
        history.running = true;
        let query = history_query(&key);
        let root = key.root.clone();
        let sender = self.git.commit.results.0.clone();
        self.spawn_git(UserEvent::GitCommit, move |tool| {
            let git = tool.as_ref().map_err(unusable);
            let read = git.and_then(|git| {
                let mut stream = match held {
                    Some(stream) => stream,
                    None => git.log_stream(&root, &query)?,
                };
                let commits = stream.next(max)?;
                let more = commits.len() >= max;
                Ok((commits, more.then_some(stream), more))
            });
            let page = match read {
                Ok((commits, stream, more)) => HistoryPage {
                    result: Ok(commits),
                    stream,
                    more,
                },
                Err(e) => HistoryPage {
                    result: Err(e),
                    stream: None,
                    more: false,
                },
            };
            let _ = sender.send(Outcome::History(HistoryOutcome::Page(Box::new(key), page)));
        });
    }

    /// 后台读取历史的结果到达。
    pub(super) fn history_arrived(&mut self, outcome: HistoryOutcome) {
        match outcome {
            HistoryOutcome::Page(key, page) => self.history_page_arrived(*key, page),
            HistoryOutcome::RepoPage(key, upstream, page) => {
                self.history_repo_page_arrived(*key, upstream, page)
            }
            HistoryOutcome::Message(Ok(message)) => {
                self.flash(t!("git-log-copied-message"));
                self.set_clipboard(message, false);
            }
            HistoryOutcome::Message(Err(e)) => self.notify(NoticeKind::Error, e),
            HistoryOutcome::Card(oid, card) => self.history_card_arrived(oid, card),
            HistoryOutcome::LineDiff {
                request,
                root,
                oid,
                parent,
                subject,
                title,
                result,
            } => {
                if request != self.git.preview_seq {
                    return;
                }
                match result {
                    Ok(Some(view)) => self.show_line_history_diff(title, *view),
                    Ok(None) => self.open_commit_changes(root, &oid, parent.as_deref(), &subject),
                    Err(e) => self.notify(NoticeKind::Error, e),
                }
            }
        }
        self.request_redraw();
    }

    /// 离屏测试的 Git 读取同步执行：暂时换发送端，截留真实的读取结果，之后按指定顺序走收件入口。
    #[cfg(test)]
    pub(in crate::app) fn hold_line_history_result<F>(
        &mut self,
        click: F,
    ) -> impl FnOnce(&mut App, bool) + use<F>
    where
        F: FnOnce(&mut App),
    {
        let (sender, receiver) = std::sync::mpsc::channel();
        let original = std::mem::replace(&mut self.git.commit.results.0, sender);
        click(self);
        self.git.commit.results.0 = original;
        let mut held = None;
        for outcome in receiver.try_iter() {
            if matches!(outcome, Outcome::History(HistoryOutcome::LineDiff { .. })) {
                assert!(held.replace(outcome).is_none());
            } else {
                assert!(self.git.commit.results.0.send(outcome).is_ok());
            }
        }
        let mut held = held.expect("点击应发出行历史预览结果");
        move |app: &mut App, fallback| {
            if fallback && let Outcome::History(HistoryOutcome::LineDiff { result, .. }) = &mut held
            {
                *result = Ok(None);
            }
            assert!(app.git.commit.results.0.send(held).is_ok());
            app.poll_commit();
        }
    }

    /// 一批提交历史到达：仍是现在要的依据时接上（或换上）；依据已经变了（换仓库、切到别的历史、
    /// 引用变化）时丢弃，下一帧按新的依据从头读取。
    fn history_page_arrived(&mut self, key: HistoryKey, page: HistoryPage) {
        let slot = key.slot;
        let refs = self.git.commit.histories.get(slot).refs;
        let current = self
            .history_basis(slot)
            .is_some_and(|basis| basis.matches(&key, refs));
        if !current {
            // 这正是「asked」的那次读取（依据在此后变了）：清掉正在读取的标记，下一帧重新读取。
            // 换了仓库等原因 `asked` 已经是别的（新发出的读取），此时不能动它的标记。
            let history = self.git.commit.histories.get_mut(slot);
            if history.asked.as_ref() == Some(&key) {
                history.running = false;
                history.asked = None;
                history.recent = None;
                history.stream = None;
                history.version += 1;
            }
            return;
        }
        let history = self.git.commit.histories.get_mut(slot);
        history.running = false;
        let commits = match page.result {
            Ok(commits) => commits,
            Err(_) => {
                // 读取失败（例如超时）：停止继续读取，等依据再次变化时重试。
                history.stream = None;
                if let Some(recent) = history.recent.as_mut() {
                    recent.more = false;
                }
                return;
            }
        };
        let branch = key.mode == HistoryMode::Branch;
        let upstream = match branch {
            true => key.upstream.as_ref().map(|(name, _)| name.as_str()),
            false => None,
        };
        let more = page.more;
        match history.recent.as_mut() {
            Some(recent) if branch => recent.append(commits, upstream, more),
            Some(recent) => recent.append_plain(commits, more),
            None => {
                let recent = match branch {
                    true => Recent::new(commits, upstream, more),
                    false => Recent::plain(commits, more),
                };
                history.recent = Some(recent).filter(|r| !r.commits.is_empty());
            }
        }
        history.stream = page.stream;
        history.batch = (history.batch.saturating_mul(2)).min(MAX_HISTORY_BATCH);
        history.version += 1;
        self.prune_history_cards();
    }

    /// 多仓库提交历史树中单个仓库的一批提交到达。
    fn history_repo_page_arrived(
        &mut self,
        key: HistoryKey,
        upstream: Option<String>,
        page: HistoryPage,
    ) {
        let slot = HistorySlot::Branch;
        let refs = self
            .git
            .commit
            .histories
            .get(slot)
            .repo_refs
            .get(&key.root)
            .copied()
            .unwrap_or(0);
        let current = self.git.repositories.contains(&key.root)
            && self
                .repo_history_basis(&key.root)
                .is_some_and(|basis| basis.matches(&key, refs));
        if !current {
            let history = self.git.commit.histories.get_mut(slot);
            if let Some(entry) = history.repos.get_mut(&key.root)
                && entry.asked.as_ref() == Some(&key)
            {
                entry.running = false;
                entry.asked = None;
                entry.stream = None;
                entry.upstream = None;
                history.version += 1;
            }
            return;
        }
        let history = self.git.commit.histories.get_mut(slot);
        let entry = history.repos.entry(key.root.clone()).or_default();
        entry.running = false;
        let replacing = std::mem::take(&mut entry.replacing);
        let commits = match page.result {
            Ok(commits) => commits,
            Err(_) => {
                entry.stream = None;
                if replacing {
                    entry.recent = None;
                } else if let Some(recent) = entry.recent.as_mut() {
                    recent.more = false;
                }
                history.version += 1;
                return;
            }
        };
        entry.upstream = upstream.clone();
        let more = page.more;
        if replacing || entry.recent.is_none() {
            let recent = Recent::new(commits, upstream.as_deref(), more);
            entry.recent = Some(recent).filter(|r| !r.commits.is_empty());
        } else if let Some(recent) = entry.recent.as_mut() {
            recent.append(commits, upstream.as_deref(), more);
        }
        entry.stream = page.stream;
        entry.batch =
            (entry.batch.saturating_mul(2)).clamp(MULTI_HISTORY_MORE_BATCH, MAX_HISTORY_BATCH);
        history.version += 1;
        self.prune_history_cards();
    }

    /// 只留仍在任一面板（含多仓库提交历史树）列出的提交的详情卡片。
    fn prune_history_cards(&mut self) {
        let mut listed: HashSet<String> = HashSet::new();
        for slot in HistorySlot::ALL {
            let panel = self.git.commit.histories.get(slot);
            if let Some(recent) = panel.recent.as_ref() {
                listed.extend(recent.commits.iter().map(|c| c.oid.clone()));
            }
            for repo in panel.repos.values() {
                if let Some(recent) = repo.recent.as_ref() {
                    listed.extend(recent.commits.iter().map(|c| c.oid.clone()));
                }
            }
        }
        self.git
            .commit
            .histories
            .cards
            .retain(|oid, _| listed.contains(oid.as_str()));
    }

    /// 返回 `slot` 面板的高度（逻辑像素），过渡中按时钟插值；没有提交时为 0。
    pub(in crate::app) fn history_section_height(&self, slot: HistorySlot) -> f32 {
        let history = self.git.commit.histories.get(slot);
        history.drawer.height(self.history_settled_height(slot))
    }

    /// 返回 `slot` 面板展开时露出的行数，不多于 [`HISTORY_ROWS`]。
    pub(crate) fn history_open_rows(&self, slot: HistorySlot) -> usize {
        self.history_line_count(slot).min(HISTORY_ROWS)
    }

    /// 返回 [`App::history_lines`] 的行数，不排出各行。
    pub(crate) fn history_line_count(&self, slot: HistorySlot) -> usize {
        if self.history_multi_repo(slot) {
            if !self.history_enabled(slot) {
                return 0;
            }
            let history = self.git.commit.histories.get(slot);
            let mut total = 0;
            for root in &self.git.repositories {
                let Some(recent) = history.repos.get(root).and_then(|r| r.recent.as_ref()) else {
                    continue;
                };
                total += 1;
                if !history.folded_repos.contains(root) {
                    for commit in &recent.commits {
                        total += 1;
                        if self.history_commit_expanded(slot, root, &commit.oid) {
                            total += self.commit_detail_line_count(commit);
                        }
                    }
                    total += usize::from(recent.more);
                }
            }
            return total;
        }
        let Some(recent) = self.git.commit.histories.get(slot).recent.as_ref() else {
            return 0;
        };
        let root = self.history_root(slot);
        let mut total = 0;
        for commit in &recent.commits {
            total += 1;
            if let Some(root) = root.as_ref()
                && self.history_commit_expanded(slot, root, &commit.oid)
            {
                total += self.commit_detail_line_count(commit);
            }
        }
        total + usize::from(recent.more)
    }

    /// 返回 `slot` 面板展开时标题下面各行的高度（逻辑像素），按自动高度或用户拖动的高度。
    fn history_span(&self, slot: HistorySlot) -> f32 {
        let history = self.git.commit.histories.get(slot);
        let auto = self.history_open_rows(slot) as f32 * COMMIT_ROW;
        history
            .drawer
            .custom_height
            .map_or(auto, |h| (h - DRAWER_CLOSED).max(0.0))
    }

    /// 返回 `slot` 面板不在过渡中时的高度（逻辑像素）。
    pub(super) fn history_settled_height(&self, slot: HistorySlot) -> f32 {
        if !self.history_has_content(slot) {
            return 0.0;
        }
        let history = self.git.commit.histories.get(slot);
        if history.drawer.open {
            history
                .drawer
                .custom_height
                .unwrap_or_else(|| DRAWER_CLOSED + self.history_open_rows(slot) as f32 * COMMIT_ROW)
        } else {
            DRAWER_CLOSED
        }
    }

    /// 返回 `slot` 面板标题上箭头的角度比例，见 [`Drawer::chevron`]。
    pub(crate) fn history_chevron(&self, slot: HistorySlot) -> f32 {
        let settled = self.history_settled_height(slot);
        let span = self.history_span(slot);
        self.git
            .commit
            .histories
            .get(slot)
            .drawer
            .chevron(settled, span)
    }

    /// 返回组内最大的滚动距离（逻辑像素）：各行的总高度减去露出的高度。露出的高度取实际绘制的
    /// 行区域（用户拖动过高度时按拖动后的高度），收起和过渡中按展开时的行数算，收起的过渡中
    /// 各行不跳回顶部，再展开时停在原来的位置。
    pub(crate) fn history_max_scroll(&self, slot: HistorySlot) -> f32 {
        let lines = self.history_line_count(slot) as f32 * COMMIT_ROW;
        let history = self.git.commit.histories.get(slot);
        let shown = if history.drawer.open && history.drawer.motion.is_none() {
            self.history_rows_area(slot).map_or(0.0, |rows| rows.h)
        } else {
            self.history_span(slot)
        };
        (lines - shown.min(lines)).max(0.0)
    }

    /// 返回 `slot` 面板中各行所在的范围（标题下面、下沿留白上面）；这一组不显示时为 `None`。
    pub(crate) fn history_rows_area(&self, slot: HistorySlot) -> Option<Rect> {
        let area = self.commit_parts().histories[slot.index()]?;
        let top = area.y + DRAWER_TOP + COMMIT_ROW;
        let h = (area.bottom() - STASH_GAP - top).max(0.0);
        Some(Rect::new(area.x, top, area.w, h))
    }

    /// Git 面板显示（`open`）或隐藏了：显示时展开着的历史面板收起（完整的日志已在眼前），隐藏
    /// 时把因此收起的重新展开。手动展开、收起过的不再自动恢复。
    pub(in crate::app) fn fold_history_for_panel(&mut self, open: bool) {
        for slot in HistorySlot::ALL {
            if !self.history_has_content(slot) {
                continue;
            }
            let history = self.git.commit.histories.get(slot);
            let (drawer_open, folded) = (history.drawer.open, history.folded_for_panel);
            if open && drawer_open {
                self.toggle_history(slot);
                self.git.commit.histories.get_mut(slot).folded_for_panel = true;
            } else if !open && folded {
                if !drawer_open {
                    self.toggle_history(slot);
                }
                self.git.commit.histories.get_mut(slot).folded_for_panel = false;
            }
        }
    }

    /// 收起或展开 `slot` 面板。
    pub(super) fn toggle_history(&mut self, slot: HistorySlot) {
        let from = self.history_section_height(slot);
        let clock = self.clock(crate::app::animation::TREE_ANIMATION);
        self.git
            .commit
            .histories
            .get_mut(slot)
            .drawer
            .toggle(from, clock);
        let settled = self.history_settled_height(slot);
        self.git.commit.histories.get_mut(slot).drawer.settled = settled;
        self.git.commit.scroll = self.git.commit.scroll.min(self.commit_max_scroll());
    }

    /// 展开或折叠多仓库提交历史树中第 `repo` 个仓库节点。
    fn toggle_history_repo(&mut self, repo: usize) {
        let Some(root) = self.git.repositories.get(repo).cloned() else {
            return;
        };
        let slot = HistorySlot::Branch;
        {
            let history = self.git.commit.histories.get_mut(slot);
            if !history.folded_repos.remove(&root) {
                history.folded_repos.insert(root);
            }
            history.version += 1;
        }
        let max = self.history_max_scroll(slot);
        let history = self.git.commit.histories.get_mut(slot);
        history.drawer.scroll = history.drawer.scroll.min(max);
    }

    /// 展开或收起提交历史树中指定提交的树形详情（修改人、提交信息与修改内容）。
    fn toggle_history_commit(
        &mut self,
        slot: HistorySlot,
        root: PathBuf,
        oid: String,
        parent: Option<String>,
    ) {
        let key = (root.clone(), oid.clone());
        let expanded = {
            let history = self.git.commit.histories.get_mut(slot);
            let inserted = if history.expanded_commits.remove(&key) {
                false
            } else {
                history.expanded_commits.insert(key);
                true
            };
            history.version += 1;
            inserted
        };
        if expanded {
            self.ensure_history_card(root, oid, parent);
        } else {
            let max = self.history_max_scroll(slot);
            let history = self.git.commit.histories.get_mut(slot);
            history.drawer.scroll = history.drawer.scroll.min(max);
        }
    }

    /// 处理 `slot` 面板中的点击。
    pub(super) fn press_history(&mut self, slot: HistorySlot, target: HistoryTarget) {
        match target {
            HistoryTarget::Title => {
                self.git.commit.histories.get_mut(slot).folded_for_panel = false;
                self.toggle_history(slot);
            }
            HistoryTarget::Log => match self.git.commit.histories.get(slot).mode.clone() {
                Some(HistoryMode::Branch) => self.git_show_log(),
                Some(HistoryMode::File(path)) => self.open_log_history(&path, None),
                Some(HistoryMode::Lines { path, start, end }) => {
                    self.open_log_history(&path, Some((start, end)));
                }
                None => {}
            },
            // 关闭文件历史、行历史面板（提交历史由设置控制，没有这个按钮）。
            HistoryTarget::Clear => {
                if slot != HistorySlot::Branch {
                    self.clear_history_slot(slot);
                }
            }
            HistoryTarget::Repo(repo) => self.toggle_history_repo(repo),
            HistoryTarget::RepoLog(repo) => {
                if let Some(root) = self.git.repositories.get(repo).cloned() {
                    self.git_show_log_for(root);
                }
            }
            HistoryTarget::Commit(_) | HistoryTarget::RepoCommit(..) => {
                let Some((root, commit, _)) = self.history_commit_target(slot, target) else {
                    return;
                };
                let (oid, subject) = (commit.oid.clone(), commit.subject.clone());
                let parent = commit.parents.first().cloned();
                let (x, y) = self.pointer.mouse;
                if self.click_count(x, y) >= 2 {
                    // 双击转到日志时也取消第一次单击发出的预览，免得它完成后抢回焦点。
                    self.git.preview_seq += 1;
                    // 日志显示的是当前仓库的提交：提交在其他仓库时先切过去。
                    if self.git.root.as_deref() != Some(root.as_path()) {
                        self.git_set_root(Some(root));
                    }
                    self.git_show_log_at(&oid);
                } else if slot == HistorySlot::Lines
                    && let Some(HistoryMode::Lines { path, start, end }) =
                        self.history_mode(slot).cloned()
                {
                    // 行历史：只显示这个提交对这几行的改动（带上下文），不打开整个提交的更改。
                    self.open_line_history_change(
                        root,
                        &oid,
                        parent.as_deref(),
                        &subject,
                        path,
                        start,
                        end,
                    );
                } else {
                    // 提交历史与文件历史：单击在树形结构中展开/折叠修改人、提交信息与修改内容。
                    self.toggle_history_commit(slot, root, oid, parent);
                }
            }
            HistoryTarget::DetailAll { repo, commit } => {
                let Some((root, commit)) = self.history_detail_commit(slot, repo, commit) else {
                    return;
                };
                let (oid, subject) = (commit.oid.clone(), commit.subject.clone());
                let parent = commit.parents.first().cloned();
                self.open_commit_changes(root, &oid, parent.as_deref(), &subject);
            }
            HistoryTarget::DetailFile { repo, commit, file } => {
                let Some((root, commit)) = self.history_detail_commit(slot, repo, commit) else {
                    return;
                };
                let oid = commit.oid.clone();
                let parent = commit.parents.first().cloned();
                let files = match self.git.commit.histories.cards.get(&oid) {
                    Some(CardState::Ready(card)) => card.files.clone(),
                    _ => return,
                };
                self.open_history_commit_file(root, oid, parent, files, file);
            }
            // 继续读取更早的提交。
            HistoryTarget::More => self.load_more_history(slot),
            HistoryTarget::RepoMore(repo) => self.load_more_repo_history(repo),
        }
        self.request_redraw();
    }

    /// 在预览标签中显示行历史里提交 `oid` 对 `path` 的 `start`–`end` 行的改动（带上下文）。
    ///
    /// 后台先查该提交在 `git log -L` 里改动的范围，再取前后几行拼成一段差异；提交没有改这几行
    /// 时退回显示整个提交的更改。
    #[allow(clippy::too_many_arguments)]
    fn open_line_history_change(
        &mut self,
        root: PathBuf,
        oid: &str,
        parent: Option<&str>,
        subject: &str,
        path: PathBuf,
        start: usize,
        end: usize,
    ) {
        let name = winc_editor::display_name(&path).into_owned();
        let title = t!(
            "git-history-lines-diff-title",
            name = name.as_str(),
            start = start,
            end = end,
            commit = crate::app::git::log::short(oid)
        );
        let (oid, parent, subject) = (
            oid.to_owned(),
            parent.map(str::to_owned),
            subject.to_owned(),
        );
        self.git.preview_seq += 1;
        let request = self.git.preview_seq;
        let sender = self.git.commit.results.0.clone();
        let indent_heuristic = self.editor.diff_indent_heuristic;
        self.spawn_git(UserEvent::GitCommit, move |tool| {
            let result = tool.as_ref().map_err(unusable).and_then(|git| {
                prepare_line_history_diff(
                    git,
                    &root,
                    &oid,
                    parent.as_deref(),
                    &subject,
                    &path,
                    start,
                    end,
                    indent_heuristic,
                )
            });
            let _ = sender.send(Outcome::History(HistoryOutcome::LineDiff {
                request,
                root,
                oid,
                parent,
                subject,
                title,
                result,
            }));
        });
    }

    /// 在提交视图的预览标签中显示行历史中一个提交对那几行的差异；再次查看时替换同一个标签。
    fn show_line_history_diff(&mut self, title: String, view: DiffView) {
        let index = self
            .editor
            .show_diff_in(self.git.commit.preview, &title, view, None);
        let id = self.editor.documents[index].id;
        // 复用工作区差异标签时，其后台刷新不能再更新这个标签。
        self.git.diff_tabs.remove(&id);
        self.git.blame.forget(id);
        self.git.commit.preview = Some(id);
        self.relayout();
        self.request_redraw();
    }

    /// 右键点在历史上时，把列表实际读取的仓库同提交号一起记入菜单。
    pub(in crate::app) fn history_context_target(&self, x: f32, y: f32) -> Option<MenuTarget> {
        let current = self.git.commit.hits_generation == self.git.generation;
        if !self.commit_shown() || !current {
            return None;
        }
        let CommitTarget::History(
            slot,
            target @ (HistoryTarget::Commit(_) | HistoryTarget::RepoCommit(..)),
        ) = winc_layout::hit(&self.hits.commit, x, y)?
        else {
            return None;
        };
        let history = self.git.commit.histories.get(slot);
        if !history.hits_current() {
            return None;
        }
        let (root, commit, _) = self.history_commit_target(slot, target)?;
        let root = match target {
            HistoryTarget::Commit(_) => history.asked.as_ref()?.root.clone(),
            HistoryTarget::RepoCommit(..) => root,
            _ => return None,
        };
        Some(MenuTarget::HistoryCommit {
            slot,
            root,
            oid: commit.oid.clone(),
        })
    }

    /// 从弹出菜单时记录的面板和仓库查找提交；面板换了仓库时旧菜单不再有效。
    pub(in crate::app) fn history_commit(
        &self,
        slot: HistorySlot,
        root: &Path,
        oid: &str,
    ) -> Option<(&Commit, Side)> {
        let history = self.git.commit.histories.get(slot);
        if self.history_multi_repo(slot) {
            let recent = history.repos.get(root)?.recent.as_ref()?;
            let i = recent.commits.iter().position(|c| c.oid == oid)?;
            return Some((recent.commits.get(i)?, *recent.sides.get(i)?));
        }
        if history.asked.as_ref()?.root.as_path() != root {
            return None;
        }
        let recent = history.recent.as_ref()?;
        let i = recent.commits.iter().position(|c| c.oid == oid)?;
        history.commit(i)
    }

    /// 在后台从菜单记录的仓库读取提交 `oid` 的完整说明，读取到后复制到剪贴板。
    pub(in crate::app) fn copy_history_message(&mut self, root: PathBuf, oid: String) {
        let sender = self.git.commit.results.0.clone();
        self.spawn_git(UserEvent::GitCommit, move |tool| {
            let cancel = winc_editor::format::Cancel::default();
            let message = tool
                .as_ref()
                .map_err(unusable)
                .and_then(|git| git.commit_message(&root, &oid, &cancel));
            let _ = sender.send(Outcome::History(HistoryOutcome::Message(message)));
        });
    }
}

/// 行历史的局部差异中，改动前后各保留的上下文行数。
const LINE_HISTORY_CONTEXT: usize = 3;

/// 行历史中提交 `oid` 对 `path` 的 `start`–`end` 行的改动，准备成带上下文的并排差异。
///
/// 提交没有改这几行（历史已经变了）时返回 `Ok(None)`。在后台线程调用。
#[allow(clippy::too_many_arguments)]
fn prepare_line_history_diff(
    git: &winc_editor::git::Git,
    root: &Path,
    oid: &str,
    parent: Option<&str>,
    subject: &str,
    path: &Path,
    start: usize,
    end: usize,
    indent_heuristic: bool,
) -> Result<Option<Box<DiffView>>, String> {
    let cancel = winc_editor::format::Cancel::default();
    let Some(hunk) = git.line_history_hunk(root, path, start, end, oid, &cancel)? else {
        return Ok(None);
    };
    // `git log -L` 沿改名追踪：改名前的提交里文件用的是当时的路径，要按差异两侧的路径读取。
    let new_path = root.join(&hunk.new_path);
    let old_path = hunk.old_path.as_ref().map(|path| root.join(path));
    let name = winc_editor::display_name(&new_path).into_owned();
    let read = |bytes: Option<Vec<u8>>| match bytes {
        Some(bytes) => checked_text(&bytes, &name, None).map(|(text, _)| text),
        None => Ok(String::new()),
    };
    let new_text = read(git.content_at(root, oid, &new_path, &cancel)?)?;
    let old_text = read(match (parent, old_path.as_deref()) {
        (Some(parent), Some(old_path)) => git.content_at(root, parent, old_path, &cancel)?,
        _ => None,
    })?;
    let (old_snippet, old_first) = line_hunk_snippet(&old_text, hunk.old_start, hunk.old_len);
    let (new_snippet, new_first) = line_hunk_snippet(&new_text, hunk.new_start, hunk.new_len);
    let language = winc_syntax::detect(&name);
    let old_title = match parent {
        Some(parent) => crate::app::git::log::short(parent).to_owned(),
        None => t!("git-diff-side-before-root").to_owned(),
    };
    let old_side =
        DiffSide::new(old_title, &old_snippet, None, language).with_first_line(old_first);
    let new_side = DiffSide::new(
        crate::app::git::log::short(oid),
        &new_snippet,
        None,
        language,
    )
    .with_first_line(new_first);
    let mut view = DiffView::new_with(old_side, new_side, indent_heuristic);
    view.snapshot_path = Some(path.to_path_buf());
    view.banner = Some(DiffBanner {
        version: crate::app::git::log::short(oid).to_owned(),
        subject: subject.to_owned(),
        detail: String::new(),
    });
    Ok(Some(Box::new(view)))
}

/// 从一侧的文件文字 `text` 中取出 hunk 一侧的片段：改动（`start`、`len`，见
/// [`winc_editor::git::LineHistoryHunk`]）前后各 [`LINE_HISTORY_CONTEXT`] 行。
///
/// 返回片段文字和它的第一行在该侧文件中的下标（从 0 起），用于显示真实行号。
fn line_hunk_snippet(text: &str, start: usize, len: usize) -> (String, usize) {
    if text.is_empty() {
        return (String::new(), 0);
    }
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    // 有改动行时 `start` 是第一行的行号（从 1 起）；没有改动行（纯插入）时 `start` 是插入位置
    // 之前那一行的行号，0 表示文件开头。
    let at = if len == 0 {
        start.min(lines.len())
    } else {
        start.saturating_sub(1).min(lines.len())
    };
    let from = at.saturating_sub(LINE_HISTORY_CONTEXT);
    let to = (at + len + LINE_HISTORY_CONTEXT).min(lines.len());
    (lines[from..to].concat(), from)
}

#[cfg(test)]
mod tests {
    use winc_editor::git::Commit;

    use super::*;

    fn fake_commit(oid: &str, subject: &str) -> Commit {
        Commit {
            oid: oid.into(),
            parents: Vec::new(),
            author: "tester".into(),
            email: "tester@example.com".into(),
            time: 0,
            committed: 0,
            repository: None,
            local: String::new(),
            committed_local: None,
            refs: Vec::new(),
            subject: subject.into(),
            links: None,
        }
    }

    #[test]
    fn move_history_card_skips_expanded_commit_and_cleanup_prunes_removed_repo() {
        let config = winc_config::Config {
            git_commit_history: Some(true),
            ..winc_config::Config::default()
        };
        let mut app = App::for_test(winc_editor::Editor::default(), config);
        let repo_a = PathBuf::from("/workspace/repo-a");
        let repo_b = PathBuf::from("/workspace/repo-b");
        app.git.root = Some(repo_a.clone());
        app.git.repositories = vec![repo_a.clone(), repo_b.clone()];
        let slot = HistorySlot::Branch;
        {
            let history = app.git.commit.histories.get_mut(slot);
            history.repos.insert(
                repo_a.clone(),
                RepoHistory {
                    recent: Some(Recent::new(
                        vec![
                            fake_commit("1111111", "first"),
                            fake_commit("2222222", "second"),
                        ],
                        None,
                        false,
                    )),
                    ..RepoHistory::default()
                },
            );
            history.repos.insert(
                repo_b.clone(),
                RepoHistory {
                    recent: Some(Recent::new(
                        vec![fake_commit("3333333", "beta")],
                        None,
                        false,
                    )),
                    ..RepoHistory::default()
                },
            );
            history
                .expanded_commits
                .insert((repo_a.clone(), "2222222".into()));
            history
                .expanded_commits
                .insert((repo_b.clone(), "3333333".into()));
        }

        app.overlays.tooltip.shown = true;
        let from = Hover::Commit(CommitTarget::History(slot, HistoryTarget::RepoCommit(0, 0)));
        let to_expanded =
            Hover::Commit(CommitTarget::History(slot, HistoryTarget::RepoCommit(0, 1)));
        assert!(
            !app.move_history_card(from, to_expanded),
            "移到已展开树形详情的提交时不应继续滑行保持浮动卡片"
        );

        let to_collapsed =
            Hover::Commit(CommitTarget::History(slot, HistoryTarget::RepoCommit(1, 0)));
        app.git
            .commit
            .histories
            .get_mut(slot)
            .expanded_commits
            .remove(&(repo_b.clone(), "3333333".into()));
        assert!(
            app.move_history_card(from, to_collapsed),
            "移到未展开的提交时应保持浮动卡片滑行"
        );

        // 重新标记 repo_b 展开，然后把 repo_b 从列表中移除，确认 load_multi_repo_history 同步清理。
        app.git
            .commit
            .histories
            .get_mut(slot)
            .expanded_commits
            .insert((repo_b.clone(), "3333333".into()));
        app.git.repositories = vec![repo_a.clone(), PathBuf::from("/workspace/repo-c")];
        app.load_multi_repo_history();
        assert!(
            !app.history_commit_expanded(slot, &repo_b, "3333333"),
            "已移除仓库的展开提交记录应同步清理"
        );
        assert!(app.history_commit_expanded(slot, &repo_a, "2222222"));
    }

    #[test]
    fn load_more_repo_history_reloads_when_basis_drifted_and_never_sticks_running() {
        let config = winc_config::Config {
            git_commit_history: Some(true),
            ..winc_config::Config::default()
        };
        let mut app = App::for_test(winc_editor::Editor::default(), config);
        let repo_a = PathBuf::from("/workspace/repo-a");
        let repo_b = PathBuf::from("/workspace/repo-b");
        app.git.root = Some(repo_a.clone());
        app.git.repositories = vec![repo_a.clone(), repo_b.clone()];
        app.git.status = Some(winc_editor::git::Status {
            oid: Some("aaaaaaa".into()),
            ..winc_editor::git::Status::default()
        });
        let slot = HistorySlot::Branch;

        // 1. entry.asked 为空时不应启动翻页。
        app.git.commit.histories.get_mut(slot).repos.insert(
            repo_a.clone(),
            RepoHistory {
                asked: None,
                recent: Some(Recent::new(
                    vec![fake_commit("aaaaaaa", "init")],
                    None,
                    true,
                )),
                ..RepoHistory::default()
            },
        );
        let version_before = app.git.commit.histories.get(slot).version;
        app.load_more_repo_history(0);
        {
            let history = app.git.commit.histories.get(slot);
            let entry = &history.repos[&repo_a];
            assert!(!entry.running, "缺少 asked 基线时不应启动翻页读取");
            assert!(
                entry.recent.as_ref().is_some_and(|r| r.more),
                "缺少 asked 基线时不应消耗现有翻页状态"
            );
            assert_eq!(history.version, version_before);
        }

        // 2. 模拟仓库在翻页前 HEAD 发生变化（asked 仍是旧基线）：应改由 load_multi_repo_history
        //    按新基线以替换模式重读，更新 asked 且不会卡住 running。
        let old_key = app
            .repo_history_basis(&repo_a)
            .expect("repo_a 应具备读取依据")
            .key(0);
        app.git.commit.histories.get_mut(slot).repos.insert(
            repo_a.clone(),
            RepoHistory {
                asked: Some(old_key),
                recent: Some(Recent::new(
                    vec![fake_commit("aaaaaaa", "init")],
                    None,
                    true,
                )),
                ..RepoHistory::default()
            },
        );
        app.git.status = Some(winc_editor::git::Status {
            oid: Some("bbbbbbb".into()),
            ..winc_editor::git::Status::default()
        });
        let drifted_key = app
            .repo_history_basis(&repo_a)
            .expect("repo_a 应具备最新读取依据")
            .key(0);
        app.load_more_repo_history(0);
        {
            let entry = &app.git.commit.histories.get(slot).repos[&repo_a];
            assert!(!entry.running, "重读回包后 running 应正常复位");
            assert_eq!(
                entry.asked.as_ref(),
                Some(&drifted_key),
                "重读时 asked 必须更新为最新请求 key"
            );
            assert!(
                entry.recent.is_none(),
                "依据变化后应走 replacing 重读而非保留旧基线提交列表"
            );
        }

        // 3. 模拟在途请求尚未返回时 HEAD 再次变动：回包命中 !current 时因 asked 与 key 一致，
        //    应准确复位 running 并清空 asked，绝不卡死。
        {
            let entry = app
                .git
                .commit
                .histories
                .get_mut(slot)
                .repos
                .get_mut(&repo_a)
                .unwrap();
            entry.running = true;
            entry.asked = Some(drifted_key.clone());
        }
        app.git.status = Some(winc_editor::git::Status {
            oid: Some("ccccccc".into()),
            ..winc_editor::git::Status::default()
        });
        app.history_repo_page_arrived(
            drifted_key,
            None,
            HistoryPage {
                result: Ok(vec![fake_commit("bbbbbbb", "stale")]),
                stream: None,
                more: false,
            },
        );
        {
            let entry = &app.git.commit.histories.get(slot).repos[&repo_a];
            assert!(!entry.running, "过期回包后 running 必须复位为 false");
            assert!(entry.asked.is_none(), "过期回包后 asked 应清空等待下次重读");
        }

        // 4. 基线一致时调用 load_more_repo_history，应复用 asked 直接翻页（保留已有 recent，不清空）。
        let current_key = app
            .repo_history_basis(&repo_a)
            .expect("repo_a 应具备最新读取依据")
            .key(0);
        app.git.commit.histories.get_mut(slot).repos.insert(
            repo_a.clone(),
            RepoHistory {
                asked: Some(current_key.clone()),
                recent: Some(Recent::new(
                    vec![fake_commit("ccccccc", "latest")],
                    None,
                    true,
                )),
                replacing: false,
                ..RepoHistory::default()
            },
        );
        app.load_more_repo_history(0);
        {
            let entry = &app.git.commit.histories.get(slot).repos[&repo_a];
            assert!(!entry.running, "翻页回包后 running 应复位");
            assert_eq!(entry.asked.as_ref(), Some(&current_key));
            let recent = entry
                .recent
                .as_ref()
                .expect("基线一致翻页不应走 replacing 清空已有提交");
            assert_eq!(recent.commits.len(), 1);
            assert_eq!(recent.commits[0].oid, "ccccccc");
            assert!(!recent.more, "应确实发起了翻页读取并由回包收敛 more 标记");
        }
    }
}
