//! 终端归属的测试。

use super::*;

/// 登记插件 `plugin` 的进程，它持有标识为 1、标签为 `tab` 的终端。
fn with_terminal(app: &mut App, plugin: &str, tab: u16) {
    app.code_fake_start(plugin, "test");
    let process = (app.plugins.as_mut())
        .and_then(|p| p.code.running.get_mut(plugin))
        .unwrap();
    process.terminals.last = 1;
    process.terminals.list.push(Entry {
        id: 1,
        tab,
        exit: None,
        waiting: Vec::new(),
    });
}

/// 插件不能读取、等待、结束或释放别的插件打开的终端，也收不到它们的退出通知。
#[test]
fn terminals_are_reachable_only_by_their_owner() {
    let mut app = App::for_test(Editor::default(), Config::default());
    app.plugins = Some(Box::default());
    with_terminal(&mut app, "acme.a", 7);
    app.code_fake_start("acme.b", "test");
    let methods = [
        "terminalOutput",
        "waitTerminal",
        "killTerminal",
        "releaseTerminal",
    ];
    for method in methods {
        let body =
            format!(r#"{{"jsonrpc":"2.0","id":1,"method":"winc/{method}","params":{{"id":1}}}}"#);
        app.code_message("acme.b", &body);
    }
    let sent = app.code_fake_sent("acme.b");
    assert_eq!(sent.len(), methods.len());
    assert!(sent.iter().all(|body| body.contains("-32010")));
    app.code_terminal_exited(7, Some(3), None);
    assert!(app.code_fake_sent("acme.b").is_empty());
    let sent = app.code_fake_sent("acme.a");
    assert_eq!(sent.len(), 1);
    assert!(sent[0].contains("winc/terminalExited") && sent[0].contains(r#""code":3"#));
}

/// 插件只收到程序自己的输出：Winc 写在前面的命令行不计入，即使它占多个显示行、被分在两段里。
#[test]
fn output_leaves_out_the_command_line() {
    let line = |text: &str, wrapped| Line {
        text: text.into(),
        wrapped,
        ..Line::default()
    };
    let mut read = Read {
        rpc: Json::Null,
        request: 1,
        tab: 1,
        limit: MAX_OUTPUT,
        text: String::new(),
        started: true,
        cut: false,
        banner: true,
    };
    read.push(&[line("▶ sh -c 'ls -la", true)]);
    read.push(&[line(" && echo done'", false), line("total 0", false)]);
    read.push(&[line("done", false), line("", false)]);
    assert_eq!(read.finish(), ("total 0\ndone\n".to_owned(), false));
}
