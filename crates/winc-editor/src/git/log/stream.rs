//! 多仓库日志以各自拓扑顺序增量合并；每个仓库只缓冲一小批提交。

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::format::Cancel;
use crate::git::{Commit, Git, LogQuery, LogStream};

/// 单仓库或多个仓库的持续读取流。丢弃或取消时结束所有子进程。
pub struct RepositoryLog(StreamKind);

enum StreamKind {
    /// 保留单仓库的读取与按提交号定位行为。
    Single(Box<LogStream>),
    /// 多个仓库按提交者时间合并，同时保持各仓库的孩子在前。
    Multiple(Vec<RepositorySource>),
}

/// 合并流中的一个仓库，每次最多预读 32 条记录。
struct RepositorySource {
    root: Arc<PathBuf>,
    stream: LogStream,
    pending: VecDeque<Commit>,
    complete: bool,
}

impl RepositorySource {
    fn refill(&mut self) -> Result<(), String> {
        if self.pending.is_empty() && !self.complete {
            let batch = self
                .stream
                .next(32)
                .map_err(|error| format!("{}: {error}", self.root.display()))?;
            self.complete = batch.len() < 32;
            self.pending.extend(batch);
        }
        Ok(())
    }
}

impl RepositoryLog {
    /// 打开所选仓库的日志；`repositories` 为空时只使用 `root`。
    ///
    /// # Errors
    ///
    /// 任一仓库无法读取或请求已取消时返回带仓库路径的错误。
    pub fn open(
        git: &Git,
        root: &Path,
        repositories: &[PathBuf],
        query: &LogQuery,
        cancel: &Cancel,
    ) -> Result<Self, String> {
        if repositories.is_empty() {
            return git
                .log_stream_cancellable(root, query, cancel)
                .map(|stream| Self(StreamKind::Single(Box::new(stream))));
        }
        let sources = repositories
            .iter()
            .map(|root| {
                Ok(RepositorySource {
                    root: Arc::new(root.clone()),
                    stream: git
                        .log_stream_cancellable(root, query, cancel)
                        .map_err(|error| format!("{}: {error}", root.display()))?,
                    pending: VecDeque::new(),
                    complete: false,
                })
            })
            .collect::<Result<_, String>>()?;
        Ok(Self(StreamKind::Multiple(sources)))
    }

    /// 读取下一批，先比较各仓库的队首；时间相同时按仓库选择顺序排列。
    ///
    /// # Errors
    ///
    /// 任一仓库读取失败时返回错误，不把缺失的仓库静默视为已读取完毕。
    pub fn next(&mut self, max: usize) -> Result<Vec<Commit>, String> {
        let sources = match &mut self.0 {
            StreamKind::Single(stream) => return stream.next(max),
            StreamKind::Multiple(sources) => sources,
        };
        let mut batch = Vec::with_capacity(max);
        for _ in 0..max {
            for source in sources.iter_mut() {
                source.refill()?;
            }
            let next = sources
                .iter()
                .enumerate()
                .filter_map(|(i, s)| Some((i, s.pending.front()?.committed)))
                .max_by(|(a, time_a), (b, time_b)| time_a.cmp(time_b).then_with(|| b.cmp(a)))
                .map(|(i, _)| i);
            let Some(i) = next else { break };
            let source = &mut sources[i];
            if let Some(mut commit) = source.pending.pop_front() {
                commit.repository = Some(Arc::clone(&source.root));
                batch.push(commit);
            }
        }
        Ok(batch)
    }

    /// 只有单仓库日志允许按提交号优先显示一条提交。
    pub fn take_pinned(&mut self) -> Option<Commit> {
        match &mut self.0 {
            StreamKind::Single(stream) => stream.take_pinned(),
            StreamKind::Multiple(_) => None,
        }
    }
}
