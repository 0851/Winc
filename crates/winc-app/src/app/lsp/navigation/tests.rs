//! 定义应答在目标已打开、待加载及尚未打开时的导航测试。

use winc_config::Config;
use winc_editor::Editor;
use winc_lsp::{Location, Position, PositionEncoding, Range, Response};

use super::*;

fn definition(app: &mut App, path: &Path, range: Range) {
    let uri = winc_lsp::file_uri(path).unwrap();
    app.lsp_navigation_result(
        Goal::Definition,
        "main".into(),
        0,
        PositionEncoding::Utf16,
        Ok(Response::Definition(vec![Location {
            uri,
            range,
            selection: range,
            origin: None,
        }])),
    );
}

fn span(line: usize, start: usize, end: usize) -> Range {
    Range {
        start: Position {
            line,
            character: start,
        },
        end: Position {
            line,
            character: end,
        },
    }
}

#[test]
fn lsp_definition_loads_a_pending_target() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.rs");
    let target = dir.path().join("target.rs");
    std::fs::write(&source, "fn caller() { main(); }").unwrap();
    std::fs::write(&target, "\n".repeat(846) + "/*😀*/ fn main() {}\n").unwrap();
    let mut app = App::for_test(Editor::default(), Config::default());
    app.open_path(&source);
    let index = app.editor.open_pending(&target);
    let doc = &app.editor.documents[index];
    assert!(doc.is_pending());
    let path = doc.path.clone().unwrap();
    let id = doc.id;

    definition(&mut app, &path, span(846, 10, 14));

    let doc = app.editor.active().unwrap();
    assert_eq!(doc.id, id);
    assert!(!doc.is_pending());
    let selection = doc.selection;
    assert_eq!(doc.text().pos_to_line_col(selection.from()), (846, 9));
    assert_eq!(
        doc.text_range(selection.from(), selection.to()).unwrap(),
        "main"
    );
}

#[test]
fn lsp_definition_checks_the_target_line_after_opening_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("target.rs");
    std::fs::write(&file, "fn main() {}").unwrap();
    let path = winc_config::files::canonicalize(&file).unwrap();
    let mut app = App::for_test(Editor::default(), Config::default());

    definition(&mut app, &path, span(846, 0, 4));

    let doc = app.editor.active().unwrap();
    assert_eq!(doc.path.as_deref(), Some(path.as_path()));
    assert_eq!(doc.selection.head, 0);
}
