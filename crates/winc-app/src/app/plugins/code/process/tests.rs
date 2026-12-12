//! 进程消息的投递、顺序与退出。

use super::*;

const ID: &str = "acme.a";

fn running() -> App {
    let mut app = App::for_test(Editor::default(), Config::default());
    app.plugins = Some(Box::default());
    app.code_fake_start(ID, "test");
    app
}

fn process(app: &mut App) -> &mut Process {
    app.plugins
        .as_mut()
        .unwrap()
        .code
        .running
        .get_mut(ID)
        .unwrap()
}

/// 在远端工作区收到的命令不能在切换后的本机启动。
#[test]
fn queued_run_cannot_move_to_local_host() {
    let mut app = running();
    let target = winc_backend::Target::new("example").unwrap();
    let root = winc_backend::virtual_path(&target, b"/project");
    let code = &mut app.plugins.as_mut().unwrap().code;
    code.running.clear();
    let mut peer = Process::new(Instant::now());
    peer.phase = Phase::Running;
    code.begin(Some(&root), ID, peer);
    let request = messages::decode(
        r#"{"jsonrpc":"2.0","id":1,"method":"winc/run","params":{"argv":["unused"]}}"#.into(),
        &code.source,
    );
    app.code_watch_host();
    app.code_fake_sent(ID);
    app.code_inbound(ID, request);
    let (code, reason) = host::lost();
    assert_eq!(
        app.code_fake_sent(ID),
        [messages::error_response(Json::Number(1.0), code, &reason)]
    );
    assert!(process(&mut app).jobs.is_empty());
}

#[cfg(unix)]
fn echo() -> (Peer<Parsed>, std::sync::mpsc::Receiver<()>) {
    let (tx, rx) = std::sync::mpsc::channel();
    let peer = Peer::start_with(
        Launch::Command(std::process::Command::new("cat")),
        messages::MAX_MESSAGE,
        |body| messages::decode(body, &workspace::Workspace::default()),
        move || {
            let _ = tx.send(());
        },
    )
    .unwrap();
    (peer, rx)
}
