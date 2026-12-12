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

/// 增量被拒绝时保留编辑和旧版本，恢复后发送最新快照，停用后解除跟踪。
#[cfg(unix)]
#[test]
fn rejected_changes_keep_the_base_until_snapshot_delivery() {
    let mut app = running();
    app.code_fake_documents(ID, &["*"]);
    app.editor.new_untitled();
    let now = Instant::now();
    app.code_tick(now);
    app.code_fake_sent(ID);
    let doc = app.editor.active_mut().unwrap();
    let (id, base) = (doc.id, doc.revision);
    assert!(doc.replace_text_range(0..0, "a".into(), Selection::point(1)));
    let (peer, _) = echo();
    peer.close();
    let generation = process(&mut app).generation;
    process(&mut app).peer = Some(peer);
    assert!(app.code_tick(now).is_some());
    assert_eq!(process(&mut app).followed[&id].sent.back().unwrap().0, base);
    let doc = app.editor.active_mut().unwrap();
    assert!(doc.plugin_changes(generation).is_some());
    assert!(doc.replace_text_range(1..1, "b".into(), Selection::point(2)));
    let accepted = doc.revision;
    process(&mut app).peer = None;
    app.code_tick(now + Duration::from_millis(30));
    let sent = app.code_fake_sent(ID);
    let message = Json::parse(&sent[0]).unwrap();
    assert_eq!(
        message.get("params").unwrap().get("text").unwrap().as_str(),
        Some("ab")
    );
    let doc = app.editor.active_mut().unwrap();
    assert!(doc.plugin_changes(generation).is_none());
    assert!(doc.replace_text_range(2..2, "c".into(), Selection::point(3)));
    app.code_tick(now + Duration::from_millis(40));
    let sent = app.code_fake_sent(ID);
    let message = Json::parse(&sent[0]).unwrap();
    assert_eq!(
        message.get("params").unwrap().get("baseRevision"),
        Some(&Json::Number(accepted as f64))
    );
    app.receive_plugins(None);
    assert!(!app.editor.active().unwrap().plugin_attached(generation));
}
