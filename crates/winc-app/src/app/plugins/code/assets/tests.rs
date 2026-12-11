use super::*;

fn blob(len: usize, seed: u8) -> Blob {
    Blob::new(vec![seed; len], "image/png")
}

fn used(keys: &[&str]) -> impl FnOnce() -> HashSet<String> {
    let keys: HashSet<String> = keys.iter().map(|key| (*key).to_owned()).collect();
    move || keys
}

/// 超过上限时先按放入的先后清除没有页面引用的图片，被引用的保留。全部被引用而仍放不下时
/// 拒绝，图片库和版本号都不变，同名的旧图片仍在。
#[test]
fn budget_evicts_the_oldest_unused_images_then_refuses() {
    let mut assets = Assets::with_budget(100);
    assert!(assets.put("a", blob(40, 1), 0, used(&[])).is_ok());
    assert!(assets.put("b", blob(40, 2), 0, used(&[])).is_ok());
    assert!(assets.put("c", blob(10, 3), 0, used(&[])).is_ok());

    // 放入 40 字节需要腾出 30 字节：最早放入且没被引用的 `a` 被清除，被引用的 `b` 保留。
    assert!(assets.put("d", blob(40, 4), 0, used(&["b"])).is_ok());
    assert!(assets.get("a").is_none());
    assert!(["b", "c", "d"].iter().all(|key| assets.get(key).is_some()));

    // 全部被引用时放不下新的图片，也放不下同名的更大的替换。
    let before = assets.revision();
    // 即使可以清除一部分图片，容量仍然不足时也不改变图片库。
    assert_eq!(
        assets.put("e", blob(60, 5), 0, used(&["b", "d"])),
        Err(Refused)
    );
    assert!(assets.get("c").is_some());
    let all = ["b", "c", "d"];
    assert_eq!(assets.put("e", blob(60, 5), 0, used(&all)), Err(Refused));
    assert_eq!(assets.put("b", blob(90, 6), 0, used(&all)), Err(Refused));
    assert_eq!(assets.revision(), before);
    assert_eq!(assets.get("b").map(|blob| blob.bytes.len()), Some(40));
    assert!(assets.get("e").is_none());

    // 同名的替换先退还旧图片的字节，不必清除别的图片。
    assert!(assets.put("b", blob(50, 7), 0, used(&all)).is_ok());
    assert_eq!(assets.get("b").map(|blob| blob.bytes.len()), Some(50));
    assert!(assets.get("c").is_some() && assets.get("d").is_some());
}

/// 内嵌位图和逐帧矢量图与图片库共用上限，移除节点后立即归还容量。
#[test]
fn inline_frames_share_the_asset_budget_until_removed() {
    let data = Json::parse(
        r#"[
        {"type":"image","mime":"image/png","data":"AQID"},
        {"type":"animation","id":"a","frames":[
            {"type":"svg","source":"<svg/>"},
            {"type":"svg","source":"<svg/>"}
        ]}
    ]"#,
    )
    .unwrap();
    let mut tree = PageTree::new(nodes::Reader::new().list(data.as_array().unwrap(), 0));
    let mut assets = Assets::with_budget(20);
    assert_eq!(tree.image_bytes(), 15);
    assets
        .put("p", blob(5, 1), tree.image_bytes(), used(&[]))
        .unwrap();
    assert_eq!(assets.available(), 15);
    assert_eq!(
        assets.put("p", blob(6, 2), tree.image_bytes(), used(&[])),
        Err(Refused)
    );
    assert_eq!(assets.available(), 15);
    tree.update("a", None).unwrap();
    assert_eq!(tree.image_bytes(), 3);
    assets
        .put("p", blob(17, 3), tree.image_bytes(), used(&[]))
        .unwrap();
    assert_eq!(assets.available(), 3);
}
