//! `diff` 模块的测试：逐行差分的应用、位置映射、行改动报告与按块套用。

use super::*;
use crate::text::EditBuffer;
use ropey::Rope;
use std::ops::Range;

fn map_position(changes: &[Change], pos: usize) -> usize {
    map_positions(changes, &[pos])[0]
}

fn apply(old: &str, changes: &[Change]) -> String {
    let mut rope = Rope::from_str(old);
    for change in changes {
        rope.replace(
            change.start,
            change.removed.chars().count(),
            &change.inserted,
        );
    }
    rope.to_string()
}

/// xorshift 伪随机数发生器，固定种子使测试结果可复现。
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n.max(1) as u64) as usize
    }
}

#[test]
fn random_texts_round_trip() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let words = ["fn", "x", "    ", "}", "", "let a = 1;", "\t", "中"];
    let text = |rng: &mut Rng| -> String {
        (0..rng.below(30))
            .map(|_| format!("{}\n", words[rng.below(words.len())]))
            .collect()
    };
    for _ in 0..500 {
        let (old, new) = (text(&mut rng), text(&mut rng));
        let changes = line_changes(&old, &new);
        assert_eq!(apply(&old, &changes), new, "{old:?} → {new:?}");
        // 修改按从后往前的顺序排列，前后两处互不重叠。
        for pair in changes.windows(2) {
            assert!(pair[1].start + pair[1].removed.chars().count() <= pair[0].start);
        }
    }
}

#[test]
fn too_many_differences_become_one_change() {
    let old: String = (0..1500).map(|i| format!("old {i}\n")).collect();
    let new: String = (0..1500).map(|i| format!("new {i}\n")).collect();
    let changes = line_changes(&old, &new);
    assert_eq!(changes.len(), 1);
    assert_eq!(apply(&old, &changes), new);
}

#[test]
fn split_and_joined_lines_keep_the_word() {
    let old = "call(first, second, third)\n";
    let new = "call(\n    first,\n    second,\n    third,\n)\n";
    let changes = line_changes(old, new);
    let pos = old.find("second").unwrap() + 2;
    let mapped = map_position(&changes, pos);
    assert_eq!(new.chars().skip(mapped).take(4).collect::<String>(), "cond");

    let back = line_changes(new, old);
    let pos = new.find("third").unwrap();
    assert_eq!(map_position(&back, pos), old.find("third").unwrap());
}

/// 块的键与逐行比较一致：换行符写法不同的同一段改动得到相同的键；有无换行符不同、或相邻
/// 两行的内容拼接相同时得到不同的键。
#[test]
fn hunk_keys_ignore_line_ending_style() {
    let key = |old: &[&str], new: &[&str]| hunk_key(old.iter().copied(), new.iter().copied());
    assert_eq!(key(&["a\r\n"], &["b\r\n"]), key(&["a\n"], &["b\n"]));
    assert_ne!(key(&["a"], &["b\n"]), key(&["a\n"], &["b\n"]));
    assert_ne!(key(&["ab\n"], &[]), key(&["a\n", "b\n"], &[]));
}

/// 返回只跳过 `old`、`new` 所列行的 [`Pick`]。
fn skipping(old: &[usize], new: &[usize]) -> Pick {
    Pick::Lines(LineSet {
        old: old.iter().copied().collect(),
        new: new.iter().copied().collect(),
    })
}

/// 撤去选中的改动后，结果是旧文本加上没有选中的部分：整段与按行都与 [`pick_changes`] 互补；
/// 没有改动的行保持新文本中的换行符写法。
#[test]
fn drop_changes_keeps_only_the_unchosen_changes() {
    let old = "a\nb\nc\nz\ny\n";
    let new = "a\r\nB\r\nC\r\nD\r\nz\r\nY\r\n";
    let last = |o: &Range<usize>| o.start == 4;
    let drop = |pick: Pick| {
        drop_changes(
            old,
            new,
            |_, o| if last(&o) { Pick::Skip } else { pick.clone() },
        )
    };
    assert_eq!(drop(Pick::Apply), "a\r\nb\nc\nz\r\nY\r\n");
    assert_eq!(drop(Pick::Skip), new);
    // 只提交了 c 的删除和 B 的加入：撤去它们，c 回来，B 去掉。
    assert_eq!(
        drop(skipping(&[0], &[1, 2])),
        "a\r\nc\nC\r\nD\r\nz\r\nY\r\n"
    );
}

#[test]
fn pick_changes_keeps_kept_lines_apart_at_the_end_of_the_file() {
    // 旧文本末尾没有换行符，保留它之后再接新行时需要补上。
    assert_eq!(
        pick_changes("a\nb", "a\nc\n", |_, _| skipping(&[0], &[])),
        "a\nb\nc\n"
    );
    assert_eq!(
        pick_changes("a\r\nb", "a\r\nc\r\n", |_, _| skipping(&[0], &[])),
        "a\r\nb\r\nc\r\n"
    );
    // 新文本末尾没有换行符，未加入最后一行时前面的行保持原样。
    assert_eq!(
        pick_changes("a\n", "a\nb\nc", |_, _| skipping(&[], &[1])),
        "a\nb\n"
    );
}
