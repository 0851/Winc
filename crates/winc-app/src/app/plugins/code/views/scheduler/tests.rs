//! 在消息投递与解码完成之间插入保存确认。

use super::*;
use annotations::{History, Operation};
const PLUGIN: &str = "acme.a";

fn page() -> (App, DocumentId) {
    let mut app = App::for_test(Editor::default(), Config::default());
    app.plugins = Some(Box::default());
    app.code_fake_start(PLUGIN, "test");
    app.code_fake_file_page(PLUGIN, "list", &["*.py"]);
    let path = std::env::temp_dir().join("ink.py");
    let (doc, _) = app
        .open_page_tab(PLUGIN, "list", Some(&path), "ink")
        .unwrap();
    let node = r#"{"type":"documentView","id":"ink","height":320,"version":1,"formats":["rgbaBase64"],"features":["annotations"],"tools":[{"kind":"text"}]}"#;
    app.code_message(
        PLUGIN,
        &format!(r#"{{"method":"winc/render","params":{{"page":"list","nodes":[{{"type":"input","id":"cell"}},{node}]}}}}"#),
    );
    let spec = declaration(&Json::parse(node).unwrap(), |_| None).unwrap();
    app.paint_document(
        doc,
        &"ink".into(),
        &spec,
        (Rect::default(), Rect::default(), 1.),
        |_, _| {},
    )
    .unwrap();
    let m = &mut app.views_mut().unwrap().mounts[0];
    m.book = Book::read(
        &Json::parse(r#"{"pages":[{"width":600,"height":800}]}"#).unwrap(),
        &spec,
    );
    m.origin = Some(Default::default());
    m.edit = Some(Box::new(EditorState::new(
        spec.tools.unwrap(),
        History::default(),
        true,
    )));
    app.sync_ink(doc, 0, false);
    (app, doc)
}

fn send(app: &mut App, version: u64) -> u64 {
    let mut views = app.plugins.as_mut().unwrap().code.views.take().unwrap();
    assert!(views.start(app, 0, Kind::Edit(version, 1), Instant::now()));
    let id = views.jobs[0].id;
    app.plugins.as_mut().unwrap().code.views = Some(views);
    id
}

fn finish(app: &mut App) {
    let mut views = app.plugins.as_mut().unwrap().code.views.take().unwrap();
    let (token, done) = views.rx.recv_timeout(Duration::from_secs(5)).unwrap();
    views.complete(app, token, done);
    app.plugins.as_mut().unwrap().code.views = Some(views);
}

#[test]
fn saved_undo_stays_dirty_on_either_side_of_decode_completion() {
    for (before, delayed) in [(true, true), (false, true), (true, false), (false, false)] {
        let (mut app, doc) = page();
        app.page_dirty(PLUGIN, "list", doc, true, (Some(1), None), None);
        let e = app.views_mut().unwrap().mounts[0].edit.as_mut().unwrap();
        assert!(e.push(Operation {
            kind: "undo",
            index: 0,
            mark: None,
            delta: (0., 0.)
        }));
        let id = send(&mut app, 1);
        if before {
            app.page_dirty(PLUGIN, "list", doc, false, (Some(2), None), None);
        }
        let reply = r#"{"jsonrpc":"2.0","result":{"sequence":1,"version":2,"dirty":false,"canUndo":false,"canRedo":true,"changes":[]}}"#;
        assert!(app.view_reply(PLUGIN, id, reply.into()));
        if !before {
            app.page_dirty(PLUGIN, "list", doc, false, (Some(2), None), None);
        }
        if !delayed {
            finish(&mut app)
        }
        app.views_mut().unwrap().saved(doc, 1, &Default::default());
        app.page_dirty(PLUGIN, "list", doc, true, (Some(2), None), None);
        if delayed {
            finish(&mut app)
        }
        assert!(app.editor.document(doc).unwrap().is_dirty());
        let e = app.views().unwrap().mounts[0].edit.as_ref().unwrap();
        assert!(e.queue.is_empty() && e.history.version == 2 && e.history.dirty);
    }
}
