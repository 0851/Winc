//! 代码插件的 `edit` 权限：经缓冲区写入工作区内的文件，以及撤销写入。

use std::time::{Duration, Instant};

use winc_config::plugin::Permission;

use super::*;

fn text(value: &str) -> Json {
    Json::String(value.into())
}

/// 向插件 `acme.a` 的进程发出请求 `method`，返回 Winc 的应答。
fn call(app: &mut App, method: &str, params: Json) -> Json {
    let message = Json::object([
        ("jsonrpc", text("2.0")),
        ("id", text("call")),
        ("method", text(method)),
        ("params", params),
    ]);
    app.code_message("acme.a", &message.compact());
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        assert!(Instant::now() < until, "等待 {method} 的应答超时");
        app.code_wake("acme.a");
        let sent = app.code_fake_sent("acme.a");
        let found = (sent.iter())
            .filter_map(|body| Json::parse(body))
            .find(|message| message.get("id") == Some(&text("call")));
        if let Some(found) = found {
            return found;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// 返回 `winc/writeFile` 的参数：写入 `path`，内容为 `content`。
fn write(path: &Path, content: &str) -> Json {
    Json::object([
        ("path", text(&path.to_string_lossy())),
        ("text", text(content)),
    ])
}

/// 应答的错误码。
fn code(reply: &Json) -> Option<f64> {
    reply.get("error")?.get("code")?.as_number()
}

/// 打开插件可用的窗口，授予 `edit` 权限。
fn app_with_edit(dir: &Path) -> App {
    let mut app = app_with(dir, false);
    app.config.plugins_enabled = Some(true);
    app.receive_plugins(Some(Arc::new(PluginCatalog::load(
        dir.join("plugins"),
        &[],
        || true,
    ))));
    app.code_fake_start("acme.a", "python3 main.py");
    app.code_fake_grants("acme.a", &[Permission::Edit]);
    app.trash = |path| winc_backend::fs::remove_all(path);
    app
}

/// 写入只能落在工作区内：`..`、指向工作区之外的符号链接和绝对路径都被拒绝，目标不被改动，
/// `.git` 目录内的路径也被拒绝且不建立目录，工作区内的写入经缓冲区保存，缺失的目录随新文件一起
/// 建立。
#[cfg(unix)]
#[test]
fn writes_stay_inside_the_workspace() {
    let dir = sample_folder("settings-plugin-edit-scope");
    let outside = sample_folder("settings-plugin-edit-outside");
    std::os::unix::fs::symlink(&outside, dir.join("link")).unwrap();
    let mut app = app_with_edit(&dir);
    let name = outside.file_name().unwrap();
    let up = dir.join("..").join(name).join("short.rs");
    let escapes = [
        outside.join("short.rs"),
        up,
        dir.join("link/short.rs"),
        dir.join("link/new/made.rs"),
    ];
    for path in escapes {
        let reply = call(&mut app, "winc/writeFile", write(&path, "changed\n"));
        assert_eq!(code(&reply), Some(-32010.0), "{}", path.display());
    }
    let kept = "fn main() {\n    println!(\"hello\");\n}\n";
    assert_eq!(
        winc_backend::fs::read_to_string(outside.join("short.rs")).unwrap(),
        kept
    );
    assert!(!outside.join("new").exists());

    let hook = dir.join(".git/hooks/pre-commit");
    let reply = call(&mut app, "winc/writeFile", write(&hook, "#!/bin/sh\n"));
    assert_eq!(code(&reply), Some(-32010.0), "{}", hook.display());
    assert!(!dir.join(".git").exists());

    let file = dir.join("short.rs");
    let reply = call(&mut app, "winc/writeFile", write(&file, "fn main() {}\n"));
    assert_eq!(reply.get("result"), Some(&Json::object::<&str>([])));
    assert_eq!(
        winc_backend::fs::read_to_string(&file).unwrap(),
        "fn main() {}\n"
    );
    let doc = app
        .editor
        .documents
        .iter()
        .find(|d| d.path.as_deref() == Some(file.as_path()));
    assert!(doc.is_some_and(|doc| {
        !doc.is_dirty()
            && doc
                .text()
                .rope()
                .is_some_and(|rope| rope == "fn main() {}\n")
    }));

    let made = dir.join("deep/er/new.txt");
    let reply = call(&mut app, "winc/writeFile", write(&made, "new\n"));
    assert!(reply.get("result").is_some(), "{}", reply.compact());
    assert_eq!(winc_backend::fs::read_to_string(&made).unwrap(), "new\n");
    delete_for_test(&dir).unwrap();
    delete_for_test(&outside).unwrap();
}

/// 撤销写入把已有的文件恢复为首次写入前的内容，缓冲区与磁盘一致，写入时新建的文件被移除，
/// 之后不再有待审阅的文件。
#[test]
fn rejecting_restores_the_baselines() {
    let dir = sample_folder("settings-plugin-edit-reject");
    let mut app = app_with_edit(&dir);
    let file = dir.join("short.rs");
    let original = "one\r\ntwo\nthree\r\n";
    winc_backend::fs::write(&file, original.as_bytes()).unwrap();
    let made = dir.join("made/new.txt");
    for (path, content) in [(&file, "one\n"), (&made, "new\n"), (&file, "two\n")] {
        let reply = call(&mut app, "winc/writeFile", write(path, content));
        assert!(reply.get("result").is_some(), "{}", reply.compact());
    }
    let reply = call(&mut app, "winc/listChanges", Json::object::<&str>([]));
    let listed = reply.get("result").unwrap().get("changes").unwrap();
    assert_eq!(listed.as_array().map(<[Json]>::len), Some(2));
    let params = Json::object([("path", text(&file.to_string_lossy()))]);
    let reply = call(&mut app, "winc/getBaseline", params);
    assert_eq!(
        reply.get("result").unwrap().get("text"),
        Some(&text(original))
    );

    let index = app
        .editor
        .documents
        .iter()
        .position(|doc| doc.path.as_ref() == Some(&file))
        .unwrap();
    app.activate_tab(index);
    app.paste_text_as("temporary".into(), true);
    app.run(Command::Undo);
    assert!(!app.editor.active().unwrap().is_dirty());
    let reply = call(&mut app, "winc/rejectChanges", Json::object::<&str>([]));
    assert_eq!(
        reply.get("result"),
        Some(&Json::object::<&str>([])),
        "{}",
        reply.compact()
    );
    assert_eq!(winc_backend::fs::read_to_string(&file).unwrap(), original);
    let doc = app
        .editor
        .documents
        .iter()
        .find(|d| d.path.as_deref() == Some(file.as_path()));
    let same = doc.is_some_and(|doc| {
        !doc.is_dirty() && doc.text().rope().is_some_and(|rope| rope == original)
    });
    assert!(same);
    assert!(!made.exists());
    assert!(
        app.editor
            .documents
            .iter()
            .all(|d| d.path.as_deref() != Some(made.as_path()))
    );
    let reply = call(&mut app, "winc/listChanges", Json::object::<&str>([]));
    let listed = reply.get("result").unwrap().get("changes").unwrap();
    assert_eq!(listed.as_array().map(<[Json]>::len), Some(0));
    delete_for_test(&dir).unwrap();
}

/// 一次撤销只处理未被改动的文件；冲突的缓冲区、磁盘内容和基线均须保留。
#[test]
fn rejecting_preserves_later_edits() {
    let dir = sample_folder("settings-plugin-edit-conflict");
    let mut app = app_with_edit(&dir);
    let existing = dir.join("short.rs");
    let made = dir.join("created.txt");
    let external = dir.join("external.txt");
    let clean = dir.join("clean.txt");
    let extra = dir.join("extra.txt");
    for path in [&existing, &made, &external, &extra, &clean] {
        let reply = call(&mut app, "winc/writeFile", write(path, "plugin"));
        assert!(reply.get("result").is_some(), "{}", reply.compact());
    }
    for path in [&existing, &made] {
        let index = app
            .editor
            .documents
            .iter()
            .position(|d| d.path.as_ref() == Some(path))
            .unwrap();
        app.activate_tab(index);
        app.paste_text_as("MANUAL".into(), true);
    }
    winc_backend::fs::write(&external, b"edited").unwrap();
    let reply = call(&mut app, "winc/rejectChanges", Json::object::<&str>([]));
    assert_eq!(code(&reply), Some(-32002.0));
    assert!(!clean.exists() && !extra.exists());
    assert_eq!(
        winc_backend::fs::read_to_string(&external).unwrap(),
        "edited"
    );
    for path in [&existing, &made] {
        let doc = app
            .editor
            .documents
            .iter()
            .find(|d| d.path.as_ref() == Some(path))
            .unwrap();
        assert!(doc.is_dirty() && doc.text().rope().unwrap().to_string().contains("MANUAL"));
        assert_eq!(winc_backend::fs::read_to_string(path).unwrap(), "plugin");
    }
    let reply = call(&mut app, "winc/listChanges", Json::object::<&str>([]));
    assert_eq!(
        reply
            .get("result")
            .unwrap()
            .get("changes")
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        3
    );
    delete_for_test(&dir).unwrap();
}
