//! 改动文件系统的操作：结果与 `std::fs` 一致。

use std::path::PathBuf;

use super::*;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir()
        .join(format!("winc-backend-change-{}", std::process::id()))
        .join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn folders_and_files_are_created_renamed_copied_and_removed() {
    let dir = scratch("basic");
    assert!(create_dir(dir.join("a/b")).is_err(), "上级目录不存在");
    create_dir_all(dir.join("a/b")).unwrap();
    create_dir_all(dir.join("a/b")).unwrap();
    create_dir(dir.join("a/c")).unwrap();

    let file = dir.join("a/b/note.txt");
    create_new(&file, b"one").unwrap();
    // 已有条目时不覆盖，内容不变。
    let error = create_new(&file, b"two").unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(&file).unwrap(), b"one");

    write(&file, "three").unwrap();
    let moved = dir.join("a/c/moved.txt");
    rename(&file, &moved).unwrap();
    assert!(!file.exists());
    assert_eq!(copy(&moved, &file).unwrap(), 5);
    assert_eq!(std::fs::read(&file).unwrap(), b"three");
    remove_file(&moved).unwrap();
    assert!(!moved.exists() && remove_file(&moved).is_err());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(unix)]
#[test]
fn links_are_copied_as_links_to_the_same_target() {
    let dir = scratch("links");
    std::fs::write(dir.join("target.txt"), "x").unwrap();
    // 相对的目标原样保留；指向不存在目标的链接同样可以复制。
    std::os::unix::fs::symlink("target.txt", dir.join("link")).unwrap();
    std::os::unix::fs::symlink("gone", dir.join("dangling")).unwrap();

    copy_symlink(dir.join("link"), dir.join("copy")).unwrap();
    copy_symlink(dir.join("dangling"), dir.join("copy2")).unwrap();
    assert_eq!(
        std::fs::read_link(dir.join("copy")).unwrap(),
        PathBuf::from("target.txt")
    );
    assert_eq!(
        std::fs::read_link(dir.join("copy2")).unwrap(),
        PathBuf::from("gone")
    );
    assert!(copy_symlink(dir.join("target.txt"), dir.join("copy3")).is_err());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(unix)]
#[test]
fn remove_all_removes_symlinks_without_touching_targets() {
    let dir = scratch("remove-links");
    let target_dir = dir.join("target-dir");
    let kept = target_dir.join("keep.txt");
    std::fs::create_dir_all(&target_dir).unwrap();
    std::fs::write(&kept, "safe").unwrap();

    let dir_link = dir.join("link-to-dir");
    let dangling = dir.join("dangling");
    std::os::unix::fs::symlink(&target_dir, &dir_link).unwrap();
    std::os::unix::fs::symlink("missing", &dangling).unwrap();

    remove_all(&dir_link).unwrap();
    remove_all(&dangling).unwrap();
    assert!(std::fs::symlink_metadata(&dir_link).is_err());
    assert!(std::fs::symlink_metadata(&dangling).is_err());
    assert_eq!(std::fs::read(&kept).unwrap(), b"safe");

    let bundle = dir.join("bundle");
    std::fs::create_dir_all(&bundle).unwrap();
    std::os::unix::fs::symlink(&target_dir, bundle.join("nested-link")).unwrap();
    std::os::unix::fs::symlink("missing", bundle.join("nested-dangling")).unwrap();
    remove_all(&bundle).unwrap();
    assert!(std::fs::symlink_metadata(&bundle).is_err());
    assert_eq!(std::fs::read(&kept).unwrap(), b"safe");

    std::fs::remove_dir_all(&dir).unwrap();
}
