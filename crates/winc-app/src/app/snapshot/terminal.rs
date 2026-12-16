//! 终端面板的测试：与编辑区分配空间、焦点、拖动改高度、终端里生效的快捷键、多个标签、翻回滚、
//! 选字和复制、查找、绘制结果，以及（手动运行的）连上真实的辅助进程执行命令。

mod editor;
mod groups;
mod outputs;
mod run;
mod tabs;

use super::*;
use crate::app::terminal::{self, TermTab};
use winc_pty::protocol::FromHelper;

/// 本地仿真按开启 shell 集成处理时，集成脚本在 OSC 133 标记中带回的随机数。
///
/// 取 16 位十六进制字符：协议要求命令行带回集成脚本启动时收到的值，长度不影响解析，用固定值即可。
const NONCE: &str = "0123456789abcdef";

/// 打开终端面板，屏幕内容是本地终端仿真读入 `bytes` 之后的结果（不启动辅助进程）。
pub(super) fn show_terminal(app: &mut App, bytes: &str) -> winc_pty::Terminal {
    app.config.terminal_enabled = Some(true);
    app.terminal.primary.open = true;
    app.terminal.height = terminal::DEFAULT_HEIGHT;
    app.relayout();
    let term = add_tab(app, "zsh", bytes);
    app.focus = Focus::Terminal;
    term
}

/// 新开一个本地仿真的标签并切换到它，返回该仿真。
///
/// 测试用返回的仿真响应取历史行的请求，见 [`serve`]。
pub(super) fn add_tab(app: &mut App, process: &str, bytes: &str) -> winc_pty::Terminal {
    let size = app.terminal_size();
    let mut term = winc_pty::Terminal::new(usize::from(size.cols), usize::from(size.rows), 1000);
    term.resize(size);
    term.set_nonce(NONCE.into());
    term.feed(bytes.as_bytes());
    let id = app.terminal.tabs.len() as u16 + 1;
    let mut tab = TermTab::new(id, size);
    for event in term.take_events() {
        if let winc_pty::protocol::Event::Graphics(gfx) = event {
            tab.images.apply(gfx);
        }
    }
    tab.apply(term.take_frame().unwrap());
    tab.process = process.into();
    app.terminal.tabs.push(tab);
    app.terminal.active = app.terminal.tabs.len() - 1;
    term
}

pub(super) use super::click;

/// 回归：远端主机的集成脚本和 shell 列表尚未准备完时恢复终端标签。
#[cfg(unix)]
#[test]
fn restored_remote_tabs_wait_for_the_shell_setup() {
    use crate::app::remote;
    use crate::app::terminal::shells::ShellChoice;
    use std::os::unix::ffi::OsStrExt;
    use winc_pty::protocol::ToHelper;
    let dir = sample_folder("terminal-remote-setup");
    let mut app = app_with(&dir.join("short.rs"), true);
    app.config.terminal_enabled = Some(true);
    app.terminal.primary.open = true;
    app.terminal.height = terminal::DEFAULT_HEIGHT;
    let log = app.attach_recording_helper(&dir);
    let started = |app: &App| -> Vec<String> {
        let sent = app.sent_to_helper(&log);
        let commands = sent.iter().filter_map(|m| match m {
            ToHelper::Spawn { args, .. } => args.last(),
            _ => None,
        });
        commands
            .map(|command| String::from_utf8_lossy(command).into_owned())
            .collect()
    };
    let restore = |app: &mut App, host: &str| {
        let target = winc_backend::Target::new(host).unwrap();
        let folder = winc_backend::virtual_path(&target, b"/srv");
        app.terminal
            .want
            .push(folder.as_os_str().as_bytes().to_vec());
        app.terminal.want_shells = vec![Some("/usr/bin/fish".to_owned())];
        let setup = remote::Setup::begin(&target, None);
        app.relayout();
        (target, setup)
    };

    let (host, setup) = restore(&mut app, "me@setup-host");
    assert_eq!(started(&app), [""; 0]);
    assert_eq!(app.terminal.want.len(), 1);
    // 等待期间面板中有一行说明。
    let shot = |app: &mut App| {
        paint(app);
        let renderer = app.frame.renderer.as_ref().unwrap();
        renderer.snapshot().unwrap().pixels.clone()
    };
    let waiting = shot(&mut app);
    let want = std::mem::take(&mut app.terminal.want);
    assert_ne!(shot(&mut app), waiting);
    app.terminal.want = want;
    remote::set_script_root(&host, "/opt/custom server/shell");
    let fish = ShellChoice {
        name: "fish".into(),
        command: "/usr/bin/fish".into(),
    };
    remote::set_shells(&host, vec![fish]);
    drop(setup);
    app.relayout();
    let commands = started(&app);
    assert_eq!(commands.len(), 1);
    assert!(
        commands[0].contains("'/opt/custom server/shell'"),
        "{commands:?}"
    );
    assert!(commands[0].contains("/usr/bin/fish"), "{commands:?}");
    let shell = app.terminal.tab().unwrap().shell.as_deref();
    assert_eq!(shell, Some("/usr/bin/fish"));

    let (_, setup) = restore(&mut app, "me@setup-failed");
    assert_eq!(started(&app).len(), 1);
    drop(setup);
    app.relayout();
    assert_eq!(started(&app)[1], "cd '/srv' && exec $SHELL -l");
}
