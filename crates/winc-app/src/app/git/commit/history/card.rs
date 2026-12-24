//! 提交历史中悬停或展开一个提交时的详情：完整的说明和改动的文件列表在后台读取，按提交号缓存。

use winc_editor::git::CommitFile;

use super::*;

/// 一个提交详情的读取状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CardState {
    /// 正在后台读取。
    Loading,
    /// 读取完成。
    Ready(CommitCard),
    /// 读取失败；不再重新读取，直到换了仓库。
    Failed,
}

/// 后台读取到的提交详情内容（悬停详情卡片与树内展开共用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CommitCard {
    /// 完整的提交说明。
    pub(crate) message: String,
    /// 改动的文件列表（含增删行数与变更类型）。
    pub(crate) files: Vec<CommitFile>,
    /// 增加的行数；二进制文件不计。
    pub(crate) added: usize,
    /// 删除的行数；二进制文件不计。
    pub(crate) removed: usize,
}

impl CommitCard {
    /// 返回用于在提交历史树中展示的非空提交信息行（最多 `HISTORY_DETAIL_MESSAGE_LINES` 行）。
    pub(crate) fn message_lines(&self) -> Vec<&str> {
        history_detail_message_lines(&self.message)
    }
}

impl App {
    /// 若提交 `oid` 尚未读取详情，立即发起后台读取（完整说明 + 改动文件列表）。
    pub(super) fn ensure_history_card(
        &mut self,
        root: PathBuf,
        oid: String,
        parent: Option<String>,
    ) {
        if self.git.commit.histories.cards.contains_key(&oid) {
            return;
        }
        self.git
            .commit
            .histories
            .cards
            .insert(oid.clone(), CardState::Loading);
        let sender = self.git.commit.results.0.clone();
        self.spawn_git(UserEvent::GitCommit, move |tool| {
            let cancel = winc_editor::format::Cancel::default();
            let card = tool.as_ref().map_err(unusable).and_then(|git| {
                let message = git.commit_message(&root, &oid, &cancel)?;
                let files = git.commit_files(&root, parent.as_deref(), &oid, &cancel)?;
                let lines = files.iter().filter_map(|f| f.lines);
                let (added, removed) = lines.fold((0, 0), |(a, r), (x, y)| (a + x, r + y));
                Ok(CommitCard {
                    message,
                    files,
                    added,
                    removed,
                })
            });
            let _ = sender.send(Outcome::History(HistoryOutcome::Card(oid, card)));
        });
    }

    /// 每帧绘制之前调用：鼠标停在一个提交上、该提交的详情尚未读取时在后台读取。
    pub(super) fn track_history_card(&mut self) {
        let Hover::Commit(CommitTarget::History(
            slot,
            target @ (HistoryTarget::Commit(_) | HistoryTarget::RepoCommit(..)),
        )) = self.pointer.hover
        else {
            return;
        };
        let Some((root, commit, _)) = self.history_commit_target(slot, target) else {
            return;
        };
        let (oid, parent) = (commit.oid.clone(), commit.parents.first().cloned());
        self.ensure_history_card(root, oid, parent);
    }

    /// 收到提交 `oid` 的详情：记下；若某面板正展开查看该提交，刷新对应面板版本以即时渲染详情行。
    pub(in crate::app) fn history_card_arrived(
        &mut self,
        oid: String,
        card: Result<CommitCard, String>,
    ) {
        let state = card.map_or(CardState::Failed, CardState::Ready);
        self.git.commit.histories.cards.insert(oid.clone(), state);
        for slot in HistorySlot::ALL {
            let panel = self.git.commit.histories.get_mut(slot);
            if panel.expanded_commits.iter().any(|(_, id)| id == &oid) {
                panel.version += 1;
            }
        }
    }

    /// `slot` 面板中指定提交目标的详情读取状态；尚未开始读取时为 `None`。
    pub(crate) fn history_card(
        &self,
        slot: HistorySlot,
        target: HistoryTarget,
    ) -> Option<&CardState> {
        let (_, commit, _) = self.history_commit_target(slot, target)?;
        self.git.commit.histories.cards.get(&commit.oid)
    }

    /// 按提交号直接获取已缓存的详情读取状态。
    pub(crate) fn history_card_by_oid(&self, oid: &str) -> Option<&CardState> {
        self.git.commit.histories.cards.get(oid)
    }
}
