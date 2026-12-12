use super::*;

fn blob(len: usize, seed: u8) -> Blob {
    Blob::new(vec![seed; len], "image/png")
}

fn used(keys: &[&str]) -> Usage {
    Usage {
        counts: keys.iter().map(|&name| (Arc::from(name), 1)).collect(),
        ..Usage::default()
    }
}

/// 超过上限时先按放入的先后清除没有页面引用的图片，被引用的保留。全部被引用而仍放不下时
/// 拒绝，图片库和版本号都不变，同名的旧图片仍在。
#[test]
fn budget_evicts_the_oldest_unused_images_then_refuses() {
    let mut assets = Assets::with_budget(100 + 3 * overhead("a"));
    assert!(assets.put("a", blob(40, 1), 0, &mut used(&[])).is_ok());
    assert!(assets.put("b", blob(40, 2), 0, &mut used(&[])).is_ok());
    assert!(assets.put("c", blob(10, 3), 0, &mut used(&[])).is_ok());

    // 放入新条目需要腾出空间，最早放入且没被引用的 `a` 被清除，被引用的 `b` 保留。
    assert!(assets.put("d", blob(40, 4), 0, &mut used(&["b"])).is_ok());
    assert!(assets.get("a").is_none());
    assert!(["b", "c", "d"].iter().all(|key| assets.get(key).is_some()));

    // 全部被引用时放不下新的图片，也放不下同名的更大的替换。
    let before = assets.revision();
    // 即使可以清除一部分图片，容量仍然不足时也不改变图片库。
    assert_eq!(
        assets.put("e", blob(60, 5), 0, &mut used(&["b", "d"])),
        Err(Refused)
    );
    assert!(assets.get("c").is_some());
    let all = ["b", "c", "d"];
    assert_eq!(
        assets.put("e", blob(60, 5), 0, &mut used(&all)),
        Err(Refused)
    );
    assert_eq!(
        assets.put("b", blob(90, 6), 0, &mut used(&all)),
        Err(Refused)
    );
    assert_eq!(assets.revision(), before);
    assert_eq!(assets.get("b").map(|blob| blob.bytes.len()), Some(40));
    assert!(assets.get("e").is_none());

    // 同名的替换先退还旧图片的字节，不必清除别的图片。
    assert!(assets.put("b", blob(50, 7), 0, &mut used(&all)).is_ok());
    assert_eq!(assets.get("b").map(|blob| blob.bytes.len()), Some(50));
    assert!(assets.get("c").is_some() && assets.get("d").is_some());
}
