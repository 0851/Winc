//! Markdown 预览的测试：各类块的排版、目录、链接和滚动。

use super::*;

/// 回归（#426）：从别的编辑器复制几百行粘贴到 Markdown 文档里，只粘贴进前面几十行。剪贴板里的
/// HTML 片段被写入的程序截短（片段范围按字符计算，内容含中文时结尾提前），转换后的代码块代替了
/// 完整的纯文本。HTML 只是纯文本的开头一段时改用纯文本；完整的照常写成代码块。
#[test]
fn a_cut_short_html_copy_pastes_the_whole_text() {
    let (mut app, dir) = live_doc("md-paste-cut", "前文\n");
    put_caret(&mut app, "前文", true);
    let lines: Vec<String> = (1..=300)
        .map(|i| format!("let x{i} = \"第{i}行\";"))
        .collect();
    let text = lines.join("\n");
    let html = |count: usize| format!("<pre>{}</pre>", lines[..count].join("\n"));
    app.clipboard.copied = Some(text.clone());
    // 截短的片段没有结束标签。
    app.clipboard.copied_html = Some(html(40).trim_end_matches("</pre>").to_owned());
    app.paste();
    assert!(doc_text(&app).ends_with(&format!("{text}\n")));
    assert!(!doc_text(&app).contains("```"));

    app.run(winc_editor::Command::Insert("\n\n".into()));
    app.clipboard.copied_html = Some(html(300));
    app.paste();
    assert!(doc_text(&app).ends_with(&format!("```\n{text}\n```\n")));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn select_all_in_code_block_selects_code_first_then_document() {
    let md = "Intro prose.\n\n```rust\nlet a = 1;\nlet b = 2;\n```\n\nMiddle prose.\n\n```rust\nlet c = 3;\n```\n";
    let (mut app, dir) = live_doc("md-select-all-code", md);
    let layout = app.preview.markdown.layout.as_ref().unwrap();
    let full = layout.text(0, layout.chars());
    let offset = full.find("let a").unwrap();
    let from = full[..offset].chars().count();
    let to = from + "let a".chars().count();

    // 选区位于第一个代码块内：第一次全选仅选中该代码块。
    app.preview.markdown.selection = Some((from, to));
    app.markdown_select_all();
    assert_eq!(
        app.markdown_selected_text().as_deref(),
        Some("let a = 1;\nlet b = 2;")
    );

    // 已全选该代码块后再次全选：扩大到整篇文档。
    app.markdown_select_all();
    let whole = app.markdown_selected_text().unwrap();
    assert!(whole.contains("Intro prose."));
    assert!(whole.contains("let c = 3;"));

    // 选区位于正文中：直接全选整篇文档。
    app.preview.markdown.selection = Some((0, 5));
    app.markdown_select_all();
    assert_eq!(app.markdown_selected_text().as_deref(), Some(full.as_str()));

    let _ = std::fs::remove_dir_all(&dir);
}

fn split_markdown() -> (App, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("split.md");
    std::fs::write(&path, "# Heading\n".repeat(80)).unwrap();
    let mut app = app_with(&path, false);
    app.set_preview_mode(PreviewMode::Split);
    app.wait_for_markdown();
    app.paint_now();
    (app, dir)
}

#[test]
fn split_markdown_clips_the_heading_above_the_body() {
    let (mut app, _dir) = split_markdown();
    let area = app.preview.markdown.area;
    let laid = app.preview.markdown.layout.as_ref().unwrap();
    let (left, pad) = (laid.left, laid.pad);
    // 将第一个标题的下边缘移至正文上方的留白中。
    app.scroll_markdown_to(laid.blocks[0].block.height + pad / 2.0);
    paint_once(&mut app);

    let image = app.frame.renderer.as_ref().unwrap().snapshot().unwrap();
    let x = (left * SCALE) as usize..((area.right() - pad) * SCALE) as usize;
    let top = (area.y * SCALE) as usize;
    let body = ((area.y + pad) * SCALE) as usize;
    let width = image.width as usize;
    let background = image.pixels[top * width + x.start];
    let ink = |y: usize| {
        image.pixels[y * width..][x.clone()]
            .iter()
            .any(|&pixel| pixel != background)
    };
    assert!(!(top..body).any(ink));
    assert!((body..body + (100.0 * SCALE) as usize).any(ink));
}

#[test]
fn split_markdown_wheel_up_from_bottom() {
    use winit::event::TouchPhase;

    let (mut app, _dir) = split_markdown();
    let source = app.layout.text;
    app.on_mouse_move(source.x + 40.0, source.y + 80.0);
    app.on_wheel_event(MouseScrollDelta::LineDelta(0.0, -100.0), TouchPhase::Moved);
    app.paint_now();
    let max = app.max_scroll_line();
    let bottom = app.preview.markdown.scroll();
    assert_eq!(app.editor.active().unwrap().scroll_line, max);

    let area = app.preview.markdown.area;
    app.on_mouse_move(area.x + area.w / 2.0, area.y + 80.0);
    app.on_wheel_event(MouseScrollDelta::LineDelta(0.0, 1.0), TouchPhase::Moved);
    let target = app.preview.markdown.scroll();
    assert!(target < bottom);
    // 按窗口绘制的方式将源代码的滚动位置对齐到像素，预览仍须保留滚轮的位移。
    app.paint_now();
    assert_eq!(app.preview.markdown.scroll(), target);
    assert!(app.editor.active().unwrap().scroll_line < max);

    app.on_wheel_event(MouseScrollDelta::LineDelta(0.0, -1.0), TouchPhase::Moved);
    app.paint_now();
    assert_eq!(bottom, app.preview.markdown.max_scroll());
    assert_eq!(app.preview.markdown.scroll(), bottom);
    assert_eq!(app.editor.active().unwrap().scroll_line, max);
}
