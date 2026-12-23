//! 提交视图中的提交历史：当前分支与上游的提交、提交图，以及每个提交只在本地、只在上游还是
//! 两边都有。文件历史、行历史只列出提交，不画提交图，也不标尚未推送、尚未拉取。
//!
//! 提交由提交视图分批读取：先列最近的提交，滚动到末尾时继续读更早的提交，直到读完整个历史。

#[cfg(test)]
mod tests;

use std::collections::HashMap;

use winc_core::graph::{Graph, GraphRow};

use super::{Commit, Ref};

/// 一个提交相对当前分支与上游的位置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    /// 当前分支和上游都包含；没有上游时所有提交都是这一种。
    Both,
    /// 只在当前分支上，尚未推送。
    Outgoing,
    /// 只在上游，尚未拉取。
    Incoming,
}

/// 提交视图中的历史：当前分支与上游（或某个文件、某几行）的提交。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Recent {
    /// 提交，子提交在前（`git log --date-order`）。
    pub commits: Vec<Commit>,
    /// 每个提交一行的提交图，与 `commits` 一一对应；文件历史、行历史为空。
    pub graph: Vec<GraphRow>,
    /// 每个提交的位置，与 `commits` 一一对应。
    pub sides: Vec<Side>,
    /// 是否可能还有更早的提交没有读取。
    pub more: bool,
}

impl Recent {
    /// 由按 `--date-order` 排好的提交 `commits` 算出提交图和各提交的位置。
    ///
    /// `upstream` 是上游的远程分支名（`origin/main`）；`more` 表示还有更早的提交。
    pub fn new(commits: Vec<Commit>, upstream: Option<&str>, more: bool) -> Recent {
        let mut lanes = Graph::new();
        let graph = (commits.iter())
            .map(|c| lanes.push(&c.oid, &c.parents))
            .collect();
        let sides = sides(&commits, upstream);
        Recent {
            commits,
            graph,
            sides,
            more,
        }
    }

    /// 文件历史或行历史：只有提交，不画提交图，也不标尚未推送、尚未拉取。
    pub fn plain(commits: Vec<Commit>, more: bool) -> Recent {
        Recent {
            sides: vec![Side::Both; commits.len()],
            commits,
            graph: Vec::new(),
            more,
        }
    }

    /// 接上更早的一批提交：提交图和每个提交的位置按全部提交重新计算。`upstream`、`more` 的
    /// 含义同 [`Recent::new`]。
    pub fn append(&mut self, commits: Vec<Commit>, upstream: Option<&str>, more: bool) {
        self.commits.extend(commits);
        *self = Recent::new(std::mem::take(&mut self.commits), upstream, more);
    }

    /// 接上更早的一批提交（文件历史或行历史）：不画提交图，也不标尚未推送、尚未拉取。
    pub fn append_plain(&mut self, commits: Vec<Commit>, more: bool) {
        self.commits.extend(commits);
        self.more = more;
        self.sides.resize(self.commits.len(), Side::Both);
    }
}

/// 返回 `commits` 中每个提交相对 `HEAD` 与上游 `upstream` 的位置。
///
/// `commits` 按 `--date-order` 排列，子提交都在父提交之前，因此按顺序沿父提交向下标记即可得到
/// 从 `HEAD`、从上游各自能到达的提交。某一端不在列表中时，列出的提交都不能从该端到达。
fn sides(commits: &[Commit], upstream: Option<&str>) -> Vec<Side> {
    let Some(upstream) = upstream else {
        return vec![Side::Both; commits.len()];
    };
    let head = commits
        .iter()
        .position(|c| (c.refs.iter()).any(|r| matches!(r, Ref::Head(_) | Ref::Detached)));
    let remote = commits
        .iter()
        .position(|c| (c.refs.iter()).any(|r| matches!(r, Ref::Remote(name) if name == upstream)));
    let index: HashMap<&str, usize> = (commits.iter().enumerate())
        .map(|(i, c)| (c.oid.as_str(), i))
        .collect();
    let reach = |start: Option<usize>| {
        let mut reached = vec![false; commits.len()];
        let Some(start) = start else {
            return reached;
        };
        reached[start] = true;
        for i in start..commits.len() {
            if !reached[i] {
                continue;
            }
            for parent in &commits[i].parents {
                if let Some(&j) = index.get(parent.as_str()) {
                    reached[j] = true;
                }
            }
        }
        reached
    };
    let (local, remote) = (reach(head), reach(remote));
    (local.iter().zip(&remote))
        .map(|pair| match pair {
            (true, false) => Side::Outgoing,
            (false, true) => Side::Incoming,
            _ => Side::Both,
        })
        .collect()
}
