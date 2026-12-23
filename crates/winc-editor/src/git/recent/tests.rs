//! 提交历史的分批读取与提交图的测试。

use super::*;
use crate::git::{Commit, Ref};

fn commit(oid: &str, parent: Option<&str>, subject: &str) -> Commit {
    Commit {
        oid: oid.to_owned(),
        parents: parent.into_iter().map(str::to_owned).collect(),
        author: "t".into(),
        email: "t@t".into(),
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

/// 文件历史、行历史只列出提交，不画提交图，也不标尚未推送、尚未拉取。
#[test]
fn plain_history_has_no_graph_or_push_marks() {
    let commits = vec![commit("a", None, "first"), commit("b", Some("a"), "second")];
    let recent = Recent::plain(commits.clone(), true);
    assert_eq!(recent.commits, commits);
    assert!(recent.graph.is_empty());
    assert_eq!(recent.sides, vec![Side::Both, Side::Both]);
    assert!(recent.more);

    // 接上更早的一批：图仍为空，位置逐个补齐，是否还有更多按新的一批算。
    let mut recent = Recent::plain(commits, true);
    recent.append_plain(vec![commit("c", Some("b"), "third")], false);
    assert_eq!(recent.commits.len(), 3);
    assert!(recent.graph.is_empty());
    assert_eq!(recent.sides, vec![Side::Both; 3]);
    assert!(!recent.more);
}

/// 分支历史接上更早的一批时，提交图按全部提交重新算：新接的提交连到已有的父提交。
#[test]
fn appending_history_rebuilds_the_graph_and_sides() {
    let a = commit("a", None, "first");
    let mut b = commit("b", Some("a"), "second");
    b.refs = vec![Ref::Head("main".into())];
    let mut recent = Recent::new(vec![b], None, true);
    assert_eq!(recent.graph.len(), 1);
    assert_eq!(recent.sides, vec![Side::Both]);
    assert!(recent.more);

    recent.append(vec![a], None, false);
    assert_eq!(recent.commits.len(), 2);
    assert_eq!(recent.graph.len(), 2);
    assert_eq!(recent.sides, vec![Side::Both, Side::Both]);
    // 第二条连向第一条：画图的车道数仍为 1。
    assert_eq!(recent.graph[1].width, 1);
    assert!(!recent.more);
}
