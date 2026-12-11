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

/// 达到无效消息上限后，队列中的后续渲染不能恢复已停止的页面。
#[test]
fn stopped_generation_abandons_deferred_render() {
    let mut app = running();
    let (page, _) = app.open_plugin_page(ID, "main", "A").unwrap();
    let process = process(&mut app);
    process.ignored = IGNORED_LIMIT;
    process.backlog.push_back(messages::parse("invalid"));
    process.backlog.push_back(messages::parse(
        r#"{"jsonrpc":"2.0","method":"winc/render","params":{"page":"main","nodes":[]}}"#,
    ));
    assert_eq!(app.code_resume(ID), None);
    assert!(matches!(
        app.plugin_page(page).unwrap().state,
        PageState::Failed(_)
    ));
    assert!(app.plugins.as_ref().unwrap().code.running.is_empty());
}

#[cfg(unix)]
fn echo() -> (Peer<Parsed>, std::sync::mpsc::Receiver<()>) {
    let (tx, rx) = std::sync::mpsc::channel();
    let peer = Peer::start_with(
        Launch::Command(std::process::Command::new("cat")),
        messages::MAX_MESSAGE,
        messages::decode,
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

/// 延迟读取完成后从管道取出下一条全文请求，必须保留新的唤醒时刻。
#[cfg(unix)]
#[test]
fn resume_returns_the_next_reads_deadline() {
    let mut app = running();
    let id = app.editor.allocate_id();
    app.editor
        .insert_document(winc_editor::Document::from_text(id, &"x".repeat(2 << 20)));
    let read = r#"{"jsonrpc":"2.0","method":"winc/getEditor","id":3}"#;
    let (peer, wakes) = echo();
    assert!(peer.send(read.into()));
    wakes.recv_timeout(Duration::from_secs(2)).unwrap();
    let p = process(&mut app);
    p.peer = Some(peer);
    p.backlog.push_back(messages::parse(read));
    let wake = app.code_resume(ID);
    let p = process(&mut app);
    assert_eq!(p.backlog.len(), 1);
    assert_eq!(wake, Some(p.read_ready));
}
