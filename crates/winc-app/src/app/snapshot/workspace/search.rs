//! 侧栏全局搜索面板与查找条行筛选的测试：搜索与结果行、单个与全部替换、「只显示匹配的
//! 行」、结果菜单、滚动条，以及悬停与按下的目标一致。

use super::*;
use winit::keyboard::ModifiersState;

/// 结果标签页中第 `line` 行第 `col` 个字符中点的窗口坐标。
fn editor_text_point(app: &App, line: usize, col: usize) -> (f32, f32) {
    let t = app.layout.text;
    let doc = app.editor.active().unwrap();
    let axis = app.metrics.text_x(t.x + TEXT_PAD - doc.scroll_x);
    let at = |c| axis.x(doc.col_to_x(line, c, app.editor.active_tab_width()));
    (
        (at(col) + at(col + 1)) / 2.0,
        t.y + ((line as f64 - doc.scroll_line) as f32 + 0.5) * app.fonts.line_height,
    )
}

/// 结果标签页中 `⌘`/`Ctrl` 单击分组标题或结果行、双击结果行均可跳回原始位置；编辑后映射失效。
#[test]
fn search_results_editor_jumps_back_and_drops_links_after_edit() {
    let dir = search_folder("global-results-editor-jump");
    let mut app = app_with(&dir, false);
    app.open_global_search(true);
    app.panels.global.query.set_text("let config");
    app.run_global_search();
    finish_search(&mut app);

    app.open_search_results_in_editor();
    let result_id = app.editor.active().unwrap().id;
    let text = app
        .editor
        .active()
        .unwrap()
        .text()
        .substring(0, app.editor.active().unwrap().text().end_pos());
    let header = text
        .lines()
        .position(|line| line == "src/main.rs:")
        .unwrap();
    let line = text
        .lines()
        .position(|line| {
            line.trim_start().starts_with(|c: char| c.is_ascii_digit())
                && line.contains("let config")
        })
        .unwrap();
    paint(&mut app);

    // 按住主修饰键单击分组标题：打开对应文件。
    app.pointer.modifiers = command_modifiers();
    let point = editor_text_point(&app, header, 2);
    click(&mut app, point);
    app.pointer.modifiers = ModifiersState::empty();
    assert_eq!(app.editor.active().unwrap().name(), "main.rs");

    // 按住主修饰键单击结果行：跳到原始行与列。
    app.activate_tab(app.editor.index_of(result_id).unwrap());
    paint(&mut app);
    app.pointer.modifiers = command_modifiers();
    let line_text = text.lines().nth(line).unwrap();
    let col = line_text.find("config").unwrap();
    let point = editor_text_point(&app, line, col);
    click(&mut app, point);
    app.pointer.modifiers = ModifiersState::empty();
    let doc = app.editor.active().unwrap();
    assert_eq!(doc.name(), "main.rs");
    assert_eq!(doc.text().pos_to_line_col(doc.selection.head), (1, 8));

    let double_click = |app: &mut App, point: (f32, f32)| {
        app.pointer.last_click = None;
        click(app, point);
        if let Some(last) = &mut app.pointer.last_click {
            last.at = std::time::Instant::now();
        }
        click(app, point);
    };

    // 双击结果行：同样跳到原始行与列。
    app.activate_tab(app.editor.index_of(result_id).unwrap());
    paint(&mut app);
    let point = editor_text_point(&app, line, col);
    double_click(&mut app, point);
    let doc = app.editor.active().unwrap();
    assert_eq!(doc.name(), "main.rs");
    assert_eq!(doc.text().pos_to_line_col(doc.selection.head), (1, 8));

    // 编辑结果标签页后，旧的行号映射自动失效，双击不再误跳转。
    app.activate_tab(app.editor.index_of(result_id).unwrap());
    app.run(Command::Insert("\n".into()));
    paint(&mut app);
    let shifted = editor_text_point(&app, line + 1, col);
    double_click(&mut app, shifted);
    assert_eq!(app.editor.active().unwrap().id, result_id);

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 多目录项目：搜索结果按项目目录分组显示（根目录在前、附加目录在后），组内的文件按在该目录
/// 内的路径排列；列表和树形都分组，折叠目录行收起整组。
#[test]
fn global_search_groups_results_by_project_folder() {
    let root = search_folder("global-folders-root");
    let extra = search_folder("global-folders-extra");
    std::fs::create_dir_all(extra.join("docs")).unwrap();
    std::fs::write(extra.join("docs/guide.md"), "config guide config\n").unwrap();
    let root_name = root.file_name().unwrap().to_string_lossy().into_owned();
    let extra_name = extra.file_name().unwrap().to_string_lossy().into_owned();

    let mut app = app_with(&root, false);
    paint(&mut app);
    app.add_folder(&extra);
    app.open_global_search(false);
    app.panels.global.query.set_text("config");
    app.run_global_search();
    finish_search(&mut app);

    let folder_rows = |app: &App| -> Vec<(usize, String, bool)> {
        let g = &app.panels.global;
        g.rows()
            .iter()
            .enumerate()
            .filter_map(|(i, &row)| match row {
                ResultRow::Dir(d) => Some((i, g.dir(d)?.label.clone(), g.dir(d)?.depth == 0)),
                _ => None,
            })
            .collect()
    };
    let files = |app: &App| -> Vec<(usize, PathBuf)> {
        let g = &app.panels.global;
        g.rows()
            .iter()
            .enumerate()
            .filter_map(|(i, &row)| match row {
                ResultRow::File(f) => Some((i, g.engine.results[f].path.clone())),
                _ => None,
            })
            .collect()
    };

    // 列表显示时最上面的两组是根目录和附加目录，按工作区目录顺序排列。
    let groups = folder_rows(&app);
    assert_eq!(
        groups
            .iter()
            .map(|(_, label, _)| label.as_str())
            .collect::<Vec<_>>(),
        [root_name.as_str(), extra_name.as_str()]
    );
    assert_eq!(groups[0].0, 0);
    let extra_row = groups[1].0;

    // 每个文件行都在自己目录的分组下面：根目录的文件排在附加目录行之前，附加目录的在后。
    let shown = files(&app);
    assert!(!shown.is_empty());
    assert!(shown.iter().any(|(_, p)| p.starts_with(&root)));
    assert!(shown.iter().any(|(_, p)| p.starts_with(&extra)));
    assert!(shown.iter().all(|&(i, ref p)| {
        (i < extra_row && p.starts_with(&root)) || (i > extra_row && p.starts_with(&extra))
    }));
    // 目录行右端的计数是其中的匹配总数。
    let result_matches = |app: &App, prefix: &Path| -> usize {
        (app.panels.global.engine.results.iter())
            .filter(|f| f.path.starts_with(prefix))
            .map(|f| f.matches.len())
            .sum()
    };
    assert_eq!(
        app.panels.global.dir(0).unwrap().matches,
        result_matches(&app, &root)
    );
    let extra_dir = app
        .panels
        .global
        .tree
        .as_ref()
        .unwrap()
        .dirs
        .iter()
        .position(|d| d.label == extra_name)
        .unwrap();
    assert_eq!(
        app.panels.global.dir(extra_dir).unwrap().matches,
        result_matches(&app, &extra)
    );

    // 树形显示：组内按相对该目录的路径排，附加目录的前缀不再作为组内的目录出现。
    app.toggle_search_tree();
    paint(&mut app);
    let g = &app.panels.global;
    let dirs = &g.tree.as_ref().unwrap().dirs;
    let extra_dirs: Vec<_> = dirs.iter().filter(|d| d.label == extra_name).collect();
    assert_eq!(extra_dirs.len(), 1);
    assert_eq!(extra_dirs[0].depth, 0);
    assert_eq!(extra_dirs[0].path, extra);
    let docs = dirs
        .iter()
        .find(|d| d.label == "docs")
        .expect("附加目录中的子目录");
    assert_eq!(docs.path, extra.join("docs"));
    assert_eq!(docs.depth, 1);
    assert!(
        docs.files
            .iter()
            .all(|&f| g.engine.results[f].path.starts_with(&extra))
    );

    // 折叠附加目录的目录行收起该组全部文件及其匹配。
    let extra_dir = g
        .tree
        .as_ref()
        .unwrap()
        .dirs
        .iter()
        .position(|d| d.label == extra_name)
        .unwrap();
    let extra_row = g
        .rows()
        .iter()
        .position(|&r| r == ResultRow::Dir(extra_dir))
        .unwrap();
    app.fold_result_row(extra_row, true, false);
    let g = &app.panels.global;
    assert!(g.rows().iter().all(|&row| {
        match row {
            ResultRow::File(f) | ResultRow::Match(f, _) => {
                !g.engine.results[f].path.starts_with(&extra)
            }
            ResultRow::Dir(d) => g
                .dir(d)
                .is_some_and(|d| d.path == extra || !d.path.starts_with(&extra)),
        }
    }));
    assert_eq!(g.rows()[extra_row], ResultRow::Dir(extra_dir));

    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&extra);
}

/// 项目文件给目录配置了显示名时，全局搜索的分组标题、文件树和新建终端菜单用同一份名字；
/// 没有配置名字的目录回退到目录名。
#[test]
fn global_search_groups_use_the_configured_folder_names() {
    let main = search_folder("global-named-main");
    let extra = search_folder("global-named-extra");
    let plain = search_folder("global-named-plain");
    let file = main.join("team.winc-project");
    let text = "{\n    \"folders\": [\n        { \"path\": \".\", \"name\": \"前端\" },\n        { \"path\": \"../global-named-extra\", \"name\": \"后端\" },\n        { \"path\": \"../global-named-plain\" }\n    ]\n}\n";
    std::fs::write(&file, text).unwrap();

    let mut app = blank_app(false);
    app.open_from_outside(&file);
    let names: Vec<String> = app
        .editor
        .workspace
        .as_ref()
        .unwrap()
        .rows()
        .iter()
        .filter(|row| row.depth == 0)
        .map(|row| row.name.clone())
        .collect();
    assert_eq!(names, ["前端", "后端", "global-named-plain"]);

    app.open_global_search(false);
    app.panels.global.query.set_text("config");
    app.run_global_search();
    finish_search(&mut app);

    let labels: Vec<String> = app
        .panels
        .global
        .rows()
        .iter()
        .filter_map(|row| match row {
            ResultRow::Dir(d) => app.panels.global.dir(*d).map(|dir| dir.label.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(labels, ["前端", "后端", "global-named-plain"]);

    // 新建终端菜单里的项目目录用同一份显示名。
    app.config.terminal_enabled = Some(true);
    let folders: Vec<String> = app
        .terminal_folder_list()
        .into_iter()
        .map(|folder| folder.name)
        .collect();
    assert_eq!(folders, ["前端", "后端", "global-named-plain"]);

    let _ = std::fs::remove_dir_all(&main);
    let _ = std::fs::remove_dir_all(&extra);
    let _ = std::fs::remove_dir_all(&plain);
}

#[test]
fn global_regex_replace_all_uses_the_same_groups_as_the_preview() {
    let dir = search_folder("global-regex-replace");
    let open = dir.join("open.txt");
    let closed = dir.join("closed.txt");
    std::fs::write(&open, "Hello World\n").unwrap();
    std::fs::write(&closed, "Hello World\n").unwrap();
    #[cfg(unix)]
    let ext = {
        let ext = dir.with_file_name("global-regex-replace-linked");
        let _ = std::fs::remove_dir_all(&ext);
        std::fs::create_dir_all(&ext).unwrap();
        std::fs::write(ext.join("linked_open.txt"), "Hello World\n").unwrap();
        std::os::unix::fs::symlink(&ext, dir.join("linked")).unwrap();
        ext
    };
    let mut app = app_with(&dir, false);
    #[cfg(unix)]
    app.open_path(&dir.join("linked/linked_open.txt"));
    app.open_path(&open);
    app.open_global_search(true);
    app.panels.global.regex = true;
    app.panels.global.query.set_text(r"(Hello)\s+(World)");
    app.panels.global.replace.set_text(r"\2 \1");
    app.run_global_search();
    finish_search(&mut app);
    let expected = if cfg!(unix) { 3 } else { 2 };
    assert_eq!(app.panels.global.engine.total(), expected);
    let preview = app.panels.global.preview().unwrap();
    assert_eq!(preview.apply("Hello World", 0..11), "World Hello");

    app.ask_replace_all();
    finish_search(&mut app);
    let doc = app.editor.active().unwrap();
    assert_eq!(doc.name(), "open.txt");
    assert_eq!(doc.text().substring(0, 100), "World Hello\n");
    assert_eq!(std::fs::read_to_string(&closed).unwrap(), "World Hello\n");
    #[cfg(unix)]
    {
        // 软链目录下已打开的文件应替换内存中的标签，而非绕过打开标签直接改写磁盘。
        let linked_doc = app
            .editor
            .documents
            .iter()
            .find(|d| d.name() == "linked_open.txt")
            .unwrap();
        assert_eq!(linked_doc.text().substring(0, 100), "World Hello\n");
        assert!(linked_doc.is_dirty());
        assert_eq!(
            std::fs::read_to_string(ext.join("linked_open.txt")).unwrap(),
            "Hello World\n"
        );
        std::fs::remove_dir_all(&ext).unwrap();
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn global_search_finds_opens_and_replaces() {
    let dir = search_folder("global");
    let mut app = app_with(&dir, false);
    paint(&mut app);

    // 点击侧栏顶部的「搜索」：侧栏切换为搜索面板，焦点在查找输入框，文件树高度变为 0。
    let (search_tab, _) = app.sidebar_tabs().nth(1).unwrap();
    app.on_mouse_move(search_tab.x + 4.0, search_tab.y + 4.0);
    assert_eq!(app.pointer.hover, Hover::ViewTab(SidebarView::Search));
    app.on_mouse_down(MouseButton::Left);
    assert_eq!(app.panels.sidebar.view, SidebarView::Search);
    assert_eq!(app.focus, Focus::GlobalQuery);
    assert_eq!(app.layout.tree.h, 0.0);

    // 输入后延迟一段时间才搜索（`due` 记录触发时间）；回车（这里直接调用）立即搜索。
    app.edit_field(|f| f.insert("config"));
    assert!(app.panels.global.due.is_some());
    app.run_global_search();
    finish_search(&mut app);
    let files: Vec<_> = app
        .panels
        .global
        .engine
        .results
        .iter()
        .map(|f| f.relative.as_str())
        .collect();
    assert_eq!(files, ["Cargo.toml", "src/config.rs", "src/main.rs"]);
    assert_eq!(app.panels.global.engine.total(), 8);
    assert_eq!(app.panels.global.rows().len(), 3 + 8);

    // 点击文件行收起其下的匹配，再次点击展开。
    let file_row = app.result_row_rect(0);
    app.on_mouse_move(file_row.x + 40.0, file_row.y + 10.0);
    app.on_mouse_down(MouseButton::Left);
    assert_eq!(app.panels.global.rows().len(), 3 + 7);
    app.on_mouse_down(MouseButton::Left);
    assert_eq!(app.panels.global.rows().len(), 3 + 8);

    // 点击一处匹配：打开文件并选中该匹配，焦点仍在结果列表。
    let index = app
        .panels
        .global
        .rows()
        .iter()
        .position(|&r| r == ResultRow::Match(1, 1))
        .unwrap();
    let row = app.result_row_rect(index);
    app.on_mouse_move(row.x + 60.0, row.y + 10.0);
    assert_eq!(app.pointer.hover, Hover::Result(index));
    app.on_mouse_down(MouseButton::Left);
    let doc = app.editor.active().unwrap();
    assert_eq!(doc.name(), "config.rs");
    let selected = doc
        .text_range(doc.selection.from(), doc.selection.to())
        .unwrap();
    assert_eq!(selected, "config");
    assert_eq!(doc.text().line_of(doc.selection.head), 2);
    assert_eq!(app.focus, Focus::Results);

    // F4 跳到下一处匹配。
    app.next_result(false);
    let doc = app.editor.active().unwrap();
    assert_eq!(
        doc.text_range(doc.selection.from(), doc.selection.to())
            .unwrap(),
        "Config"
    );

    // 从结果中移除 `Cargo.toml`（不改动文件），再全部替换：未打开的文件直接写盘，
    // 已打开的文件在文档中修改。
    let cargo = app.result_row_rect(0);
    paint(&mut app);
    let (_, dismiss) = row_actions(cargo, false);
    app.on_mouse_move(dismiss.x + 4.0, dismiss.y + 4.0);
    assert_eq!(app.pointer.hover, Hover::RowAction(0, RowAction::Dismiss));
    app.on_mouse_down(MouseButton::Left);
    assert_eq!(app.panels.global.engine.results.len(), 2);

    // 弹出确认框后结果发生变化（重新搜索后少了一处）时不替换，等待用户重新确认。
    app.panels.global.replace_open = true;
    app.panels.global.replace.set_text("settings");
    let total = app.panels.global.engine.total();
    app.replace_all_confirmed(total + 1);
    assert_eq!(app.panels.global.engine.total(), total);
    assert!(
        std::fs::read_to_string(dir.join("src/main.rs"))
            .unwrap()
            .contains("config")
    );

    // 没有窗口时不弹系统确认框，直接替换。
    app.ask_replace_all();
    finish_search(&mut app);

    assert_eq!(
        std::fs::read_to_string(dir.join("src/main.rs")).unwrap(),
        "fn main() {\n    let settings = load_settings();\n    println!(\"{settings:?}\");\n}\n"
    );
    assert!(
        std::fs::read_to_string(dir.join("Cargo.toml"))
            .unwrap()
            .contains("config-demo")
    );
    // `config.rs` 已打开：替换发生在文档中，可以撤销；尚未保存，磁盘上的文件不变。
    let config = app.editor.active().unwrap();
    assert!(config.is_dirty());
    assert!(
        config
            .text()
            .substring(0, config.text().end_pos())
            .contains("load_settings")
    );
    assert!(
        std::fs::read_to_string(dir.join("src/config.rs"))
            .unwrap()
            .contains("load_config")
    );
    // 替换后重新搜索：被移除（因而未被替换）的 `Cargo.toml` 仍有匹配，其余文件已没有匹配。
    let left: Vec<_> = app
        .panels
        .global
        .engine
        .results
        .iter()
        .map(|f| f.relative.as_str())
        .collect();
    assert_eq!(left, ["Cargo.toml"]);

    // 点击「文件」回到文件树，焦点在文件树。
    let (files_tab, _) = app.sidebar_tabs().next().unwrap();
    app.on_mouse_move(files_tab.x + 4.0, files_tab.y + 4.0);
    app.on_mouse_down(MouseButton::Left);
    assert_eq!(app.panels.sidebar.view, SidebarView::Files);
    assert_eq!(app.focus, Focus::Tree);
    assert!(app.layout.tree.h > 0.0);

    std::fs::remove_dir_all(&dir).unwrap();
}
