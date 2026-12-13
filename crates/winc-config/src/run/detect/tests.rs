//! `detect` 的测试：覆盖各语言的命令和证据要求、工作区、名字校验、同名和数量上限。

use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

/// 新建空的临时目录；用例并行运行且名字可能相同，用序号区分。
fn temporary(name: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let serial = NEXT.fetch_add(1, Ordering::Relaxed);
    let process = std::process::id();
    let root = std::env::temp_dir().join(format!("winc-detect-{name}-{process}-{serial}"));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn commands(root: &Path) -> Vec<String> {
    detect_commands(root).into_iter().map(|(_, c)| c).collect()
}

/// 在 `files`（路径，内容）组成的项目里识别命令。
fn commands_in(name: &str, files: &[(&str, &str)]) -> Vec<String> {
    let root = temporary(name);
    for (file, text) in files {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let found = commands(&root);
    std::fs::remove_dir_all(&root).unwrap();
    found
}

/// 含 shell 特殊字符的名字不会拼进命令。
#[test]
fn unsafe_names_are_skipped() {
    let scripts = r#"{"scripts": {"ok": "x", "a;rm -rf": "x", "$(evil)": "x", "-flag": "x"}}"#;
    assert_eq!(
        commands_in("unsafe", &[("package.json", scripts)]),
        ["npm run ok"]
    );
    let makefile = "a b:\n\ttrue\n`evil`:\n\ttrue\nfine:\n\ttrue\n";
    assert_eq!(
        commands_in("unsafe-make", &[("Makefile", makefile)]),
        ["make fine"]
    );
    assert!(safe_name("api:check"));
    assert!(!safe_name(""));
}
