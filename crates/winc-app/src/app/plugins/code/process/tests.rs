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

fn file_page(app: &mut App, plugin: &str, name: &str) -> DocumentId {
    app.code_fake_file_page(plugin, "list", &["*.py"]);
    let path = std::env::temp_dir().join(name);
    let (id, _) = app
        .open_page_tab(plugin, "list", Some(&path), name)
        .unwrap();
    app.page_dirty(plugin, "list", id, false, (None, None), None);
    id
}

/// 关闭前按顺序应用两次回退到文字的粘贴。已请求保存时等待应答，避免重复询问。
#[test]
fn closing_includes_pending_pastes() {
    for save in [false, true] {
        let mut app = running();
        let doc = file_page(&mut app, ID, "pasted.py");
        app.code_message(
            ID,
            r#"{"method":"winc/render","params":{"page":"list",
            "nodes":[{"type":"input","id":"msg","images":true}]}}"#,
        );
        app.focus_page_field(doc, "msg".into());
        app.clipboard.copied_files = vec![std::env::temp_dir()];
        for value in ["one", "two"] {
            app.clipboard.copied = Some(value.into());
            app.paste();
        }
        if save {
            app.save_all();
            app.save_active();
            file_page(&mut app, ID, "other.py");
        }
        app.close_tabs(vec![doc]);
        app.wait_page_files(ID);
        assert_eq!(
            app.plugin_page(doc).unwrap().inputs[0].field.text(),
            "onetwo"
        );
        if save {
            app.code_tick(Instant::now());
            let sent = app.code_fake_sent(ID);
            let saves: Vec<_> = sent.iter().filter(|m| m.contains("winc/save")).collect();
            assert_eq!(saves.len(), 1);
            let save = Json::parse(saves[0]).unwrap();
            let version = save.get("params").unwrap().get("version").unwrap();
            assert_eq!(
                version.as_number(),
                Some(app.editor.document(doc).unwrap().revision as f64)
            );
            assert!(app.notices.top().is_none());
            assert!(app.page_request_pending(doc));
            assert!(app.closing.prompt.is_none());
        } else {
            assert_eq!(app.closing.prompt.as_ref().unwrap().dirty[0].0, doc);
        }
    }
}

/// 附件后的提交保留当时的文字，之后的输入在保存前按顺序送达。
#[test]
fn pending_paste_keeps_submit_and_save_in_order() {
    for image in [true, false] {
        let mut app = running();
        let doc = file_page(&mut app, ID, "ordered.py");
        app.code_message(
            ID,
            r#"{"method":"winc/render","params":{"page":"list",
            "nodes":[{"type":"input","id":"msg","images":true},{"type":"input","id":"other"}]}}"#,
        );
        app.focus_page_field(doc, "msg".into());
        app.insert_field_text("A");
        if image {
            app.clipboard.copied_image = Some(vec![0x89, b'P', b'N', b'G']);
        } else {
            app.clipboard.copied_files = vec![std::env::temp_dir()];
            app.clipboard.copied = Some("B".into());
        }
        app.paste();
        app.code_fake_sent(ID);
        app.page_field_key(
            &winit::keyboard::Key::Named(winit::keyboard::NamedKey::Enter),
            false,
        );
        app.insert_field_text("C");
        app.code_tick(Instant::now());
        app.focus_page_field(doc, "other".into());
        app.insert_field_text("other");
        app.flush_page_inputs();
        app.focus_page_field(doc, "msg".into());
        app.insert_field_text("D");
        app.wait_page_files(ID);
        app.save_active();
        let sent: Vec<_> = app
            .code_fake_sent(ID)
            .iter()
            .filter_map(|s| Json::parse(s))
            .collect();
        let events: Vec<_> = sent
            .iter()
            .filter_map(|m| {
                let method = m.get("method")?.as_str()?;
                let params = m.get("params")?;
                matches!(
                    method,
                    "winc/paste" | "winc/submit" | "winc/input" | "winc/save"
                )
                .then(|| {
                    (
                        method,
                        params.get("value").and_then(Json::as_str).unwrap_or(""),
                    )
                })
            })
            .collect();
        let expected = if image {
            [
                ("winc/paste", ""),
                ("winc/submit", "A"),
                ("winc/input", "AC"),
                ("winc/input", "other"),
                ("winc/input", "ACD"),
                ("winc/save", ""),
            ]
        } else {
            [
                ("winc/input", "AB"),
                ("winc/submit", "AB"),
                ("winc/input", "ABC"),
                ("winc/input", "other"),
                ("winc/input", "ABCD"),
                ("winc/save", ""),
            ]
        };
        assert_eq!(events, expected);
        assert_eq!(
            app.plugin_page(doc).unwrap().inputs[0].field.text(),
            expected[4].1
        );
    }
}

/// 旧版保存应答和清洁状态都不能清除尚未发送的输入，进程退出时仍要保留它。
#[test]
fn pending_edits_survive_earlier_save_and_exit() {
    for save in [false, true] {
        let mut app = running();
        let doc = file_page(&mut app, ID, "pending-edit.py");
        app.code_fake_grants(ID, &[winc_config::plugin::Permission::AllFiles]);
        app.code_message(
            ID,
            r#"{"method":"winc/render","params":{"page":"list",
            "nodes":[{"type":"input","id":"msg","images":true}]}}"#,
        );
        app.focus_page_field(doc, "msg".into());
        app.insert_field_text("A");
        app.flush_page_inputs();
        let version = app.editor.document(doc).unwrap().revision;
        let reply = save.then(|| {
            app.save_active();
            let request = app
                .code_fake_sent(ID)
                .iter()
                .filter_map(|s| Json::parse(s))
                .find(|m| m.get("method").and_then(Json::as_str) == Some("winc/save"))
                .unwrap();
            Json::object([
                ("id", request.get("id").unwrap().clone()),
                ("result", Json::Bool(true)),
            ])
        });
        app.clipboard.copied_image = Some(vec![0x89, b'P', b'N', b'G']);
        app.paste();
        app.insert_field_text("C");
        app.flush_page_inputs();
        if let Some(reply) = reply {
            app.code_message(ID, &reply.compact());
            assert!(!app.page_request_pending(doc));
        } else {
            app.page_dirty(ID, "list", doc, false, (Some(version), None), None);
        }
        assert!(app.editor.document(doc).unwrap().is_dirty());
        app.code_fake_stop(ID);
        let page = app.plugin_page(doc).unwrap();
        assert!(page.detached());
        assert_eq!(page.inputs[0].field.text(), "AC");
    }
}

/// 等待附件期间一个进程退出，其余文档仍应收到全部保存请求。
#[test]
fn save_all_survives_one_plugin_exiting() {
    let mut app = running();
    let other = "acme.b";
    app.code_fake_start(other, "test");
    let dirty = file_page(&mut app, other, "dirty.py");
    app.page_dirty(other, "list", dirty, true, (None, None), None);
    let doc = file_page(&mut app, ID, "pending.py");
    app.code_message(
        ID,
        r#"{"method":"winc/render","params":{"page":"list",
        "nodes":[{"type":"input","id":"msg","images":true}]}}"#,
    );
    app.focus_page_field(doc, "msg".into());
    app.clipboard.copied_image = Some(vec![0x89, b'P', b'N', b'G']);
    app.paste();
    app.save_all();
    app.code_fake_stop(ID);
    app.code_tick(Instant::now());
    assert!(app.page_request_pending(dirty));
    assert_eq!(
        app.notices.top().unwrap().text,
        t!("plugin-page-save-failed")
    );
}

/// 同名同内容的图片可以共享，替换和删除只影响发出消息的进程。
#[test]
fn stored_images_are_isolated_between_plugins() {
    let mut app = running();
    let other = "acme.b";
    app.code_fake_start(other, "test");
    let first = file_page(&mut app, ID, "a.py");
    let second = file_page(&mut app, other, "b.py");
    for plugin in [ID, other] {
        app.code_message(
            plugin,
            r#"{"method":"winc/putImage","params":{"key":"logo","mime":"image/png","data":"YQ=="}}"#,
        );
    }
    app.code_message(
        ID,
        r#"{"method":"winc/putImage","params":{"key":"logo","mime":"image/png","data":"Yg=="}}"#,
    );
    assert_eq!(&*app.page_asset(first, "logo").unwrap().bytes, b"b");
    app.code_message(
        ID,
        r#"{"method":"winc/putImage","params":{"key":"logo","data":null}}"#,
    );
    assert!(app.page_asset(first, "logo").is_none());
    assert_eq!(&*app.page_asset(second, "logo").unwrap().bytes, b"a");
}

/// 空闲期限先于收件箱唤醒事件到达时，仍须处理已入队的消息。
#[cfg(unix)]
#[test]
fn queued_message_survives_idle_deadline() {
    let mut app = running();
    app.code_active_tick();
    let source = app.plugins.as_ref().unwrap().code.source.clone();
    let (wake, ready) = std::sync::mpsc::channel();
    let peer = Peer::start_with(
        Launch::Command(std::process::Command::new("/bin/cat")),
        1024,
        move |body| messages::decode(body, &source),
        move || {
            let _ = wake.send(());
        },
    )
    .unwrap();
    assert!(peer.send(r#"{"method":"winc/putImage","params":{"key":"icon","mime":"image/png","data":"YQ=="}}"#.into()));
    ready.recv_timeout(Duration::from_secs(5)).unwrap();
    let plugin = process(&mut app);
    plugin.peer = Some(peer);
    let deadline = plugin.activity + IDLE_EXIT;
    app.code_tick(deadline);
    app.code_wake(ID);
    assert!(process(&mut app).assets.get("icon").is_some());
}

/// 普通标签切换仍通知空闲插件，但只保留仍有页面的进程。
#[test]
fn editor_broadcast_does_not_keep_an_idle_plugin_alive() {
    let mut app = running();
    let other = "acme.b";
    app.code_fake_start(other, "test");
    let page = file_page(&mut app, other, "live.py");
    app.code_tick(Instant::now());
    app.code_fake_sent(ID);
    let deadline = process(&mut app).activity + IDLE_EXIT;
    app.new_file();
    app.code_tick(deadline - Duration::from_secs(1));
    assert!(
        app.code_fake_sent(ID)
            .iter()
            .any(|s| s.contains("winc/activeEditorChanged"))
    );
    assert!(process(&mut app).running());
    app.code_tick(deadline);
    app.code_tick(deadline + EXIT_GRACE);
    let code = &app.plugins.as_ref().unwrap().code;
    assert!(!code.running.contains_key(ID));
    assert!(code.running[other].running());
    assert!(app.plugin_page(page).is_some());
}

/// 退出期间保留组字提交的内容，放弃确认不涵盖脱离进程后的新输入。
#[test]
fn detached_page_edits_survive_exit_and_pending_discard() {
    use crate::app::{CloseRequest, SaveChoice};
    use winit::event::Ime;

    let mut app = running();
    let tab = file_page(&mut app, ID, "first.py");
    app.code_message(
        ID,
        r#"{"method":"winc/render","params":{"page":"list","nodes":[{"type":"input","id":"a"}]}}"#,
    );
    app.focus_page_field(tab, "a".into());
    app.on_ime(Ime::Preedit("汉".into(), None));
    app.code_message(
        ID,
        r#"{"method":"winc/render","params":{"page":"list","nodes":[]}}"#,
    );
    assert!(!process(&mut app).parked.is_empty());
    process(&mut app).drain_after_exit();
    app.on_ime(Ime::Commit("汉".into()));
    app.code_tick(Instant::now());
    app.show_code_page(ID, "list", Some(Path::new("new.py")));
    app.code_fake_stop(ID);
    let page = app.plugin_page(tab).unwrap();
    assert!(page.detached() && matches!(page.state, PageState::Ready(_)));
    assert_eq!(page.inputs[0].field.text(), "汉");

    let other = "acme.b";
    app.code_fake_start(other, "test");
    let live = file_page(&mut app, other, "live.py");
    app.page_dirty(other, "list", live, true, (None, None), None);
    app.request_close(CloseRequest::CloseFolder);
    app.answer_save_prompt(SaveChoice::Discard);
    assert!(app.page_request_pending(live));
    app.activate_tab(app.editor.index_of(tab).unwrap());
    app.focus_page_field(tab, "a".into());
    app.edit_field(|field| field.insert("字"));
    app.code_tick(Instant::now() + Duration::from_secs(3));
    assert!(
        matches!(app.closing.prompt.as_ref().unwrap().dirty.as_slice(), [(doc, _)] if *doc == tab)
    );
    assert_eq!(app.plugin_page(tab).unwrap().inputs[0].field.text(), "汉字");
}

/// 延迟的定位请求不能借用另一标签的操作，也不能把正在组字的文字送往别处。
#[test]
fn page_focus_is_bound_to_the_last_visible_tab_and_preserves_preedit() {
    use winit::event::Ime;
    use winit::keyboard::{Key, NamedKey};

    let mut app = running();
    let (first, _) = app
        .open_page_tab(ID, "list", Some(Path::new("a")), "A")
        .unwrap();
    let (second, _) = app
        .open_page_tab(ID, "list", Some(Path::new("b")), "B")
        .unwrap();
    app.code_message(ID, r#"{"method":"winc/render","params":{"page":"list","nodes":[{"type":"input","id":"a"},{"type":"code","id":"b","editable":true,"text":"内容"}]}}"#);
    let focus = r#"{"id":1,"method":"winc/focus","params":{"page":"list","id":"b","at":"start"}}"#;
    let delayed = messages::decode(focus.into(), &app.plugins.as_ref().unwrap().code.source);
    app.page_key_in(second, &Key::Named(NamedKey::Tab));
    app.apply_page_focus(second);
    app.code_inbound(ID, delayed);
    assert_eq!(app.plugin_page(second).unwrap().focus.as_deref(), Some("a"));
    app.code_message(
        ID,
        &format!(
            r#"{{"id":2,"method":"winc/reveal","params":{{"page":"list","tab":{},"id":"b"}}}}"#,
            first.0
        ),
    );
    assert!(app.plugin_page(first).unwrap().view.reveal.is_none());
    app.on_ime(Ime::Preedit("拼".into(), None));
    app.code_message(ID, focus);
    app.on_ime(Ime::Commit("拼".into()));
    assert_eq!(
        app.plugin_page(second).unwrap().inputs[0].field.text(),
        "拼"
    );
    app.page_field_key(&Key::Named(NamedKey::Escape), false);
    let sent = app.code_fake_sent(ID);
    let input = sent
        .iter()
        .position(|body| body.contains("winc/input"))
        .unwrap();
    let blur = sent
        .iter()
        .position(|body| body.contains("winc/focused") && body.contains(r#""id":null"#))
        .unwrap();
    assert!(input < blur);
    assert_eq!(
        sent.iter().filter(|body| body.contains("-32010")).count(),
        2,
        "{sent:?}"
    );
    assert_eq!(
        sent.iter().filter(|body| body.contains("-32011")).count(),
        1
    );
    app.set_focus(Focus::Terminal);
    app.code_message(ID, focus);
    assert_eq!(app.focus, Focus::Terminal);
    app.focus_page_field(second, "a".into());
    app.code_message(ID, focus);
    assert_eq!(app.focused_page_field().unwrap().id, "a");
    app.apply_page_focus(second);
    assert_eq!(app.focused_page_field().unwrap().id, "b");
    assert_eq!(app.focused_field().unwrap().caret(), 0);
    assert!(app.plugin_page(first).unwrap().focus.is_none());
}

/// 重绘和局部替换按实际文字计量，超额时保留原输入，删除后释放用量。
#[test]
fn page_retained_fields_keep_local_edits_at_the_window_limit() {
    use crate::app::plugins::pages::WINDOW_FIELD_CHARS;
    let mut app = running();
    let (doc, _) = app.open_plugin_page(ID, "list", "A").unwrap();
    app.code_message(
        ID,
        r#"{"method":"winc/render","params":{"page":"list","nodes":[
        {"type":"code","id":"c","editable":true,"text":"汉"},{"type":"input","id":"i"}]}}"#,
    );
    app.focus_page_field(doc, "c".into());
    app.insert_field_text("拼");
    let pages = &mut app.plugins.as_mut().unwrap().pages;
    assert_eq!(pages.field_chars, 2);
    // 其余标签占用剩余空间。
    pages.field_chars = WINDOW_FIELD_CHARS;
    app.code_message(
        ID,
        r#"{"method":"winc/render","params":{"page":"list","nodes":[
        {"type":"code","id":"c","editable":true,"text":""},{"type":"input","id":"i"},
        {"type":"code","id":"new","editable":true,"text":"字"}]}}"#,
    );
    app.code_message(
        ID,
        r#"{"method":"winc/setInput","params":{"page":"list","id":"i","value":"字"}}"#,
    );
    let page = app.plugin_page(doc).unwrap();
    assert_eq!(page.inputs.len(), 2);
    assert_eq!(page.inputs[0].field.text(), "拼汉");
    assert_eq!(page.inputs[1].field.text(), "");
    app.code_message(
        ID,
        r#"{"method":"winc/update","params":{"page":"list","id":"c","node":null}}"#,
    );
    app.code_message(
        ID,
        r#"{"method":"winc/setInput","params":{"page":"list","id":"i","value":"字"}}"#,
    );
    assert_eq!(app.plugin_page(doc).unwrap().inputs[0].field.text(), "字");
    assert_eq!(
        app.plugins.as_ref().unwrap().pages.field_chars,
        WINDOW_FIELD_CHARS - 1
    );
}

/// 退出后跳过限速中的请求，保留其后的未保存内容。
#[test]
fn exit_releases_grants_and_retains_the_queued_page_checkpoint() {
    let mut app = running();
    let (tab, _) = app
        .open_page_tab(ID, "list", Some(Path::new("a.py")), "a")
        .unwrap();
    app.code_interacted(ID);
    assert!(process(&mut app).edit_grant.is_some());
    assert!(process(&mut app).interaction.is_some());
    let now = Instant::now();
    app.code_fake_read_ready(ID, now + Duration::from_secs(60));
    app.code_message(ID, r#"{"id":1,"method":"winc/getEditor","params":{}}"#);
    app.code_message(ID, &format!(r#"{{"method":"winc/setDirty","params":{{"page":"list","tab":{},"dirty":true,"checkpoint":"新内容"}}}}"#, tab.0));
    assert_eq!(process(&mut app).backlog.len(), 2);
    process(&mut app).drain_after_exit();
    app.code_tick(now);
    assert!(process(&mut app).edit_grant.is_none());
    assert!(process(&mut app).interaction.is_none());
    assert!(app.code_fake_sent(ID).is_empty());
    app.code_fake_stop(ID);
    let page = app.plugin_page(tab).unwrap();
    assert!(page.detached());
    assert_eq!(page.checkpoint.as_deref(), Some("新内容"));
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
