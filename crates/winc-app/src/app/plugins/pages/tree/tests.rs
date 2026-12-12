use super::*;

fn text(id: Option<&str>, value: &str) -> PageNode {
    PageNode::new(id.map(Arc::from), NodeKind::Text(value.into()))
}

fn column(id: Option<&str>, children: Vec<PageNode>) -> PageNode {
    let kind = NodeKind::Box {
        activate: false,
        row: false,
        gap: None,
        card: None,
        max_height: None,
        anchor_end: false,
        children: children.into(),
    };
    PageNode::new(id.map(Arc::from), kind)
}

/// 按标识替换嵌套的节点：新节点沿用标识，其中与页面其余部分重复的标识被去掉，沿途的散列与
/// 直接创建同样内容的树相同，没有改动的顶层节点散列不变。
#[test]
fn update_replaces_a_nested_node_and_drops_duplicate_ids() {
    let mut tree = PageTree::new(vec![
        text(Some("head"), "Title"),
        column(
            Some("out"),
            vec![text(Some("line"), "old"), text(None, "keep")],
        ),
    ]);
    let (top, first, revision) = (tree.hash(), tree.roots[0].hash, tree.revision);
    let new = column(
        None,
        vec![text(Some("head"), "dup"), text(Some("fresh"), "new")],
    );
    tree.update("line", Some(new)).unwrap();

    let replaced = &tree.roots[1].children()[0];
    assert_eq!(replaced.id.as_deref(), Some("line"));
    assert_eq!(replaced.children()[0].id, None);
    assert!(tree.contains("fresh") && tree.contains("head"));
    assert_eq!(tree.roots[0].hash, first);
    assert_ne!(tree.hash(), top);
    assert!(tree.revision > revision);
    let expected = PageTree::new(vec![
        text(Some("head"), "Title"),
        column(
            Some("out"),
            vec![
                column(
                    Some("line"),
                    vec![text(None, "dup"), text(Some("fresh"), "new")],
                ),
                text(None, "keep"),
            ],
        ),
    ]);
    assert_eq!(tree.hash(), expected.hash());
    assert_eq!(tree.roots, expected.roots);

    tree.update("fresh", None).unwrap();
    assert!(!tree.contains("fresh"));
    assert_eq!(tree.roots[1].children()[0].children().len(), 1);
    assert_eq!(tree.update("fresh", None), Err(UpdateError::Missing));
}
