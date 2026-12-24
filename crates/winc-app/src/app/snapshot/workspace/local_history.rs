//! 本地文件与目录修改历史（Local History）的端到端测试：
//!
//! 覆盖总开关默认关闭、通过设置界面开启、默认项目内隐藏目录 `.winc-history` 自动从文件树与排除规则隐藏、
//! 自定义相对/绝对存储目录、仅录制 Winc 内部操作（不录制外部磁盘修改）、遵循 `.gitignore` 与自定义排除规则、
//! 单文件增量历史 + 与本地并排 `DiffView` + 一键恢复、以及目录级增删改重命名历史 + 标签过滤 + 与本地目录树 Diff +
//! 目录批量回滚的完整用户链路。

use std::time::{Duration, Instant};

use winc_editor::{Document, EntryKind, rules_for};
use winc_history::{LocalDiffKind, resolve_storage_root};
use winc_i18n::t;
use winc_keymap::Action;

use super::*;
use crate::app::local_history::LocalHistoryMode;

fn wait_loaded(app: &mut App) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while app.editor.active().is_some_and(Document::is_pending) {
        assert!(Instant::now() < deadline, "读取文件超时");
        std::thread::sleep(Duration::from_millis(5));
        app.poll_loads();
    }
}

fn wait_file_work(app: &mut App) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while app.file_work_pending() || !app.disk.saves.running.is_empty() {
        assert!(Instant::now() < deadline, "后台文件操作超时");
        std::thread::sleep(Duration::from_millis(5));
        app.poll_saves();
        app.poll_file_work();
    }
}

#[test]
fn disabled_by_default_creates_nothing_and_shows_disabled_hint() {
    let dir = sample_folder("lh-disabled");
    let mut app = app_with(&dir, true);
    let root = app.editor.root().unwrap().to_path_buf();
    let file = root.join("a.txt");

    app.open_path(&file);
    wait_loaded(&mut app);
    app.run(Command::Insert("// edited while disabled\n".into()));
    app.save_active();
    wait_file_work(&mut app);

    assert!(
        !root.join(".winc-history").exists(),
        "开关关闭时不应创建隐藏历史目录"
    );

    app.run_action(Action::LocalHistory);
    assert_eq!(
        app.status.message.as_deref(),
        Some(t!("workspace-local-history-disabled"))
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn toggle_switch_records_incremental_file_history_diffs_with_local_and_restores() {
    let dir = sample_folder("lh-file-e2e");
    let mut app = app_with(&dir, true);
    let root = app.editor.root().unwrap().to_path_buf();
    let file = root.join("a.txt");
    let original = std::fs::read_to_string(&file).unwrap();

    // 通过设置开关启用本地修改历史。
    app.settings_toggle(Setting::LocalHistoryEnabled);
    assert!(app.switch_on(Setting::LocalHistoryEnabled));

    // 打开文件，连续两次修改并保存（每次均为增量记录）。
    app.open_path(&file);
    wait_loaded(&mut app);

    app.run(Command::Insert("// edit 1\n".into()));
    app.save_active();
    wait_file_work(&mut app);
    let after_v1 = std::fs::read_to_string(&file).unwrap();
    assert!(after_v1.starts_with("// edit 1\n"));

    app.run(Command::Insert("// edit 2\n".into()));
    app.save_active();
    wait_file_work(&mut app);
    let after_v2 = std::fs::read_to_string(&file).unwrap();
    assert!(after_v2.contains("// edit 2\n"));

    // 默认在项目内创建隐藏目录 `.winc-history`，且该目录自动从文件树与搜索中隐藏。
    let storage = root.join(".winc-history");
    assert!(storage.is_dir());
    assert!(storage.join("journal.log").is_file());
    app.rescan_tree(|_| {});
    let ws = app.editor.workspace.as_ref().unwrap();
    assert!(
        !ws.rows().iter().any(|row| row.path == storage),
        "默认隐藏目录 .winc-history 不应出现在文件树中"
    );
    assert!(rules_for(&root).1.excludes(&storage, true));

    // 打开当前文件的本地历史标签页并离屏绘制验证无异常。
    app.run_action(Action::LocalHistory);
    let hist_doc_id = app.editor.active().unwrap().id;
    assert!(app.editor.active().unwrap().local_history);
    paint(&mut app);

    // 时间线应包含：v3 (edit 2)、v2 (edit 1)、v1 (修改前基线)。
    let entries = &app.local_history.tabs[&hist_doc_id].file_entries;
    assert_eq!(
        entries.len(),
        3,
        "应包含两次保存及首次修改前基线: {entries:?}"
    );

    // 选中最早的修改前基线（列表末尾），打开「与本地对比」并排 DiffView。
    app.local_history_select(hist_doc_id, 2);
    app.local_history_diff_selected_with_local(hist_doc_id);
    let diff_doc = app.editor.active().unwrap();
    let diff_view = diff_doc.diff.as_deref().expect("应打开并排差异视图");
    assert_eq!(diff_view.old.text.to_string(), original);
    assert_eq!(diff_view.new.text.to_string(), after_v2);
    assert!(
        diff_view.file_pair.is_none(),
        "历史对比应为左侧只读单向模式"
    );
    assert_eq!(
        diff_view.new.path.as_deref(),
        Some(file.as_path()),
        "差异右侧应绑定当前本地文件以支持按块恢复与联动编辑"
    );
    paint(&mut app);

    // 切回历史标签页并恢复该基线版本，验证磁盘文件与编辑区文档同步恢复并新增 Restore 历史。
    app.local_history_restore_selected(hist_doc_id);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
    let entries_after = &app.local_history.tabs[&hist_doc_id].file_entries;
    assert_eq!(entries_after.len(), 4);
    assert_eq!(entries_after[0].source, winc_history::ChangeSource::Restore);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn custom_storage_dir_supports_relative_hidden_and_absolute_paths() {
    let dir = sample_folder("lh-custom-dir");
    let external = std::env::temp_dir().join(format!("winc-lh-ext-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&external);

    let mut app = app_with(&dir, true);
    let root = app.editor.root().unwrap().to_path_buf();
    let file = root.join("short.rs");

    // 1. 自定义项目内相对隐藏路径 `.winc/my-hist`。
    app.settings_toggle(Setting::LocalHistoryEnabled);
    app.config.local_history_storage_dir = Some(".winc/my-hist".into());
    app.refresh_exclude();
    app.local_history_config_changed();

    app.open_path(&file);
    wait_loaded(&mut app);
    app.run(Command::Insert("// custom relative\n".into()));
    app.save_active();
    wait_file_work(&mut app);

    let custom_rel = root.join(".winc/my-hist");
    assert!(custom_rel.join("journal.log").is_file());
    assert!(!root.join(".winc-history").exists());
    assert!(
        rules_for(&root).1.excludes(&custom_rel, true),
        "自定义项目内相对隐藏目录应自动加入工作区排除规则"
    );

    // 2. 自定义绝对路径（项目外隔离存储）。
    app.config.local_history_storage_dir = Some(external.to_string_lossy().into_owned());
    app.refresh_exclude();
    app.local_history_config_changed();

    app.run(Command::Insert("// custom absolute\n".into()));
    app.save_active();
    wait_file_work(&mut app);

    let expected_ext = resolve_storage_root(&root, external.to_str().unwrap());
    assert!(expected_ext.join("journal.log").is_file());

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&external);
}

#[test]
fn respects_gitignore_exclude_filters_and_external_tracking_toggle() {
    let dir = sample_folder("lh-filter-internal");
    std::fs::write(dir.join(".gitignore"), "*.log\nignored_dir/\n").unwrap();
    std::fs::write(dir.join("debug.log"), "log v1\n").unwrap();
    std::fs::write(dir.join("secret.key"), "secret v1\n").unwrap();

    let mut app = app_with(&dir, true);
    let root = app.editor.root().unwrap().to_path_buf();
    app.config.local_history_enabled = Some(true);
    app.config.local_history_track_external = Some(false);
    app.config.local_history_respect_gitignore = Some(true);
    app.config.local_history_exclude = Some(vec!["*.key".into()]);
    app.local_history_config_changed();

    // 1. 内部编辑并保存 `.gitignore` 忽略的文件 -> 不应记录。
    let log_file = root.join("debug.log");
    app.open_path(&log_file);
    wait_loaded(&mut app);
    app.run(Command::Insert("log v2\n".into()));
    app.save_active();
    wait_file_work(&mut app);

    // 2. 内部编辑并保存 `localHistory.exclude` 排除的文件 -> 不应记录。
    let key_file = root.join("secret.key");
    app.open_path(&key_file);
    wait_loaded(&mut app);
    app.run(Command::Insert("secret v2\n".into()));
    app.save_active();
    wait_file_work(&mut app);

    // 3. 关闭外部追踪时，外部程序直接写磁盘并触发 Watcher -> 不应记录。
    let main_rs = root.join("src/main.rs");
    std::fs::write(&main_rs, "// external ignored when off\n").unwrap();
    app.apply_changes(winc_editor::Changes {
        paths: vec![main_rs.clone()],
        ..Default::default()
    });

    assert!(
        !root.join(".winc-history/journal.log").exists(),
        "忽略文件和关闭外部追踪时的外部修改均不应产生历史记录"
    );

    // 4. 开启外部追踪后，外部修改受跟踪文件正常增量记录，而外部修改 .gitignore 文件仍被过滤。
    app.settings_toggle(Setting::LocalHistoryTrackExternal);
    assert!(app.switch_on(Setting::LocalHistoryTrackExternal));
    std::fs::write(&main_rs, "// external tracked v2\n").unwrap();
    std::fs::write(&log_file, "log external ignored\n").unwrap();
    app.apply_changes(winc_editor::Changes {
        paths: vec![main_rs.clone(), log_file],
        ..Default::default()
    });

    // 5. 内部编辑并保存未忽略的普通源码文件 -> 正常记录。
    let normal = root.join("short.rs");
    app.open_path(&normal);
    wait_loaded(&mut app);
    app.run(Command::Insert("// tracked internal edit\n".into()));
    app.save_active();
    wait_file_work(&mut app);

    app.open_local_history_for_dir(&root);
    let tab_id = app.editor.active().unwrap().id;
    let revs = &app.local_history.tabs[&tab_id].dir_revisions;
    assert_eq!(revs.len(), 2);
    assert_eq!(revs[0].ops[0].primary_path(), Some("short.rs"));
    assert_eq!(revs[1].source, winc_history::ChangeSource::External);
    assert_eq!(revs[1].ops[0].primary_path(), Some("src/main.rs"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn directory_history_tracks_fs_ops_labels_local_diff_and_batch_rollback() {
    let dir = sample_folder("lh-dir-e2e");
    let mut app = app_with(&dir, true);
    let root = app.editor.root().unwrap().to_path_buf();
    app.settings_toggle(Setting::LocalHistoryEnabled);

    // 1. 修改并保存 src/main.rs。
    let main_rs = root.join("src/main.rs");
    app.open_path(&main_rs);
    wait_loaded(&mut app);
    app.run(Command::Insert("// checkpoint main\n".into()));
    app.save_active();
    wait_file_work(&mut app);
    let main_checkpoint = std::fs::read_to_string(&main_rs).unwrap();

    // 2. 通过内部文件操作在 src 下新建子目录 sub、文件 sub/mod.rs 和 helper.rs，并重命名 helper.rs -> utils.rs。
    let sub_dir = root.join("src/sub");
    std::fs::create_dir_all(&sub_dir).unwrap();
    app.local_history_entry_created(&sub_dir, true);

    let mod_rs = sub_dir.join("mod.rs");
    std::fs::write(&mod_rs, "pub fn answer() -> i32 { 42 }\n").unwrap();
    app.local_history_entry_created(&mod_rs, false);

    let helper_rs = root.join("src/helper.rs");
    std::fs::write(&helper_rs, "pub fn help() {}\n").unwrap();
    app.local_history_entry_created(&helper_rs, false);

    let utils_rs = root.join("src/utils.rs");
    std::fs::rename(&helper_rs, &utils_rs).unwrap();
    app.renamed_on_disk(
        &helper_rs,
        &winc_backend::fs::Destination::unchanged(utils_rs.clone()),
    );

    // 打开 src 目录的本地历史，给当前最新修订打标签 "stable-point"。
    let src_dir = root.join("src");
    app.open_local_history_for_dir(&src_dir);
    let dir_tab_id = app.editor.active().unwrap().id;
    app.local_history_submit_label(dir_tab_id, "stable-point");

    // 3. 在检查点之后继续改动：修改 src/main.rs、删除整个 src/sub 目录、新增 src/extra.rs。
    app.open_path(&main_rs);
    wait_loaded(&mut app);
    app.run(Command::Insert("// post-checkpoint edit\n".into()));
    app.save_active();
    wait_file_work(&mut app);

    app.delete_entries(std::slice::from_ref(&sub_dir), true);
    wait_file_work(&mut app);
    assert!(!sub_dir.exists());

    let extra_rs = src_dir.join("extra.rs");
    std::fs::write(&extra_rs, "// extra file\n").unwrap();
    app.local_history_entry_created(&extra_rs, false);

    // 4. 在目录历史标签中按标签名 "stable-point" 过滤，切到「与当前本地对比」模式并离屏绘制。
    app.local_history_set_filter(dir_tab_id, "stable-point");
    app.local_history_set_mode(dir_tab_id, LocalHistoryMode::CompareWithLocal);
    // 激活目录历史标签进行绘制。
    let hist_index = app.editor.index_of(dir_tab_id).unwrap();
    app.activate_tab(hist_index);
    paint(&mut app);

    let tab = &app.local_history.tabs[&dir_tab_id];
    assert_eq!(tab.dir_revisions.len(), 1);
    assert_eq!(tab.dir_revisions[0].label.as_deref(), Some("stable-point"));
    let diff_kinds: Vec<(&str, LocalDiffKind)> = tab
        .local_diff
        .iter()
        .map(|d| (d.path.as_str(), d.kind))
        .collect();
    assert_eq!(
        diff_kinds,
        vec![
            ("src/extra.rs", LocalDiffKind::AddedLocally),
            ("src/main.rs", LocalDiffKind::Modified),
            ("src/sub", LocalDiffKind::DirDeletedLocally),
            ("src/sub/mod.rs", LocalDiffKind::DeletedLocally),
        ]
    );

    // 5. 从本地差异列表点击打开 src/main.rs 的并排 DiffView。
    app.local_history_open_dir_diff_row(dir_tab_id, 1);
    assert!(app.editor.active().unwrap().diff.is_some());

    // 6. 执行目录级批量回滚到 "stable-point" 时间点，验证整个 src 目录精确还原。
    app.local_history_restore_selected(dir_tab_id);
    assert_eq!(std::fs::read_to_string(&main_rs).unwrap(), main_checkpoint);
    assert_eq!(
        std::fs::read_to_string(&mod_rs).unwrap(),
        "pub fn answer() -> i32 { 42 }\n"
    );
    assert!(!extra_rs.exists());
    assert!(utils_rs.exists());

    // 回滚后再次检查与 "stable-point" 的本地差异应为空。
    app.local_history_refresh_tab(dir_tab_id);
    assert!(app.local_history.tabs[&dir_tab_id].local_diff.is_empty());

    // 验证重命名后的 src/utils.rs 仍可追溯至最初 src/helper.rs 的创建历史。
    app.open_local_history_for_file(&utils_rs);
    let utils_tab_id = app.editor.active().unwrap().id;
    let utils_hist = &app.local_history.tabs[&utils_tab_id].file_entries;
    assert_eq!(utils_hist.len(), 2, "重命名文件历史应连续: {utils_hist:?}");
    let _ = EntryKind::File;

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn sidebar_local_history_panel_shows_timestamps_diffs_with_current_and_rolls_back() {
    let dir = sample_folder("lh-sidebar-panel");
    let mut app = app_with(&dir, true);
    let root = app.editor.root().unwrap().to_path_buf();
    let file = root.join("a.txt");
    let original = std::fs::read_to_string(&file).unwrap();

    // 开启开关并确保侧栏处于文件视图。
    app.settings_toggle(Setting::LocalHistoryEnabled);
    app.set_sidebar_view(winc_layout::SidebarView::Files);
    app.set_sidebar(true);

    // 打开文件，执行一次内部保存，再执行一次外部修改（触发 Watcher）。
    app.open_path(&file);
    wait_loaded(&mut app);
    app.run(Command::Insert("// step 1 internal\n".into()));
    app.save_active();
    wait_file_work(&mut app);
    let step1_text = std::fs::read_to_string(&file).unwrap();

    std::fs::write(&file, format!("// step 2 external\n{step1_text}")).unwrap();
    app.apply_changes(winc_editor::Changes {
        paths: vec![file.clone()],
        ..Default::default()
    });
    let step2_text = std::fs::read_to_string(&file).unwrap();

    // 重新布局并离屏绘制侧栏，验证左侧文件面板出现「本地历史」分节及点击命中区域。
    app.relayout();
    paint(&mut app);
    assert!(
        app.layout.local_history_panel.h > 0.0,
        "开启开关后左侧文件面板应显示本地历史分节"
    );
    assert_eq!(app.local_history.panel.len(), 3);
    assert_eq!(
        app.local_history.panel.file_entries[0].source,
        winc_history::ChangeSource::External
    );

    // 验证时间戳格式非空且可读。
    let stamp = crate::app::local_history::format_panel_timestamp(
        app.local_history.panel.file_entries[0].timestamp_ms,
    );
    assert!(!stamp.is_empty());

    // 在左侧面板点击第 1 条（step 1 internal）与当前本地内容对比，校验单向 DiffView 内容。
    app.press_local_history_panel(crate::app::LocalHistoryPanelTarget::RowCompare(1));
    let diff_view = app
        .editor
        .active()
        .and_then(|d| d.diff.as_deref())
        .expect("从左侧面板应打开与当前内容的并排对比视图");
    assert_eq!(diff_view.old.text.to_string(), step1_text);
    assert_eq!(diff_view.new.text.to_string(), step2_text);
    assert_eq!(diff_view.new.path.as_deref(), Some(file.as_path()));
    paint(&mut app);
    assert_eq!(
        app.local_history.panel.scope,
        Some((
            root.clone(),
            crate::app::local_history::LocalHistoryScope::File {
                rel_path: "a.txt".to_owned()
            }
        )),
        "打开只读并排 DiffView 后，左侧本地历史面板的作用域不应漂移"
    );

    // 在左侧面板直接点击第 2 条（修改前基线）的「回退到此版本」，验证磁盘文件精确回退到最初内容。
    app.press_local_history_panel(crate::app::LocalHistoryPanelTarget::RowRestore(2));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
    paint(&mut app);
    assert_eq!(app.local_history.panel.len(), 4);
    assert_eq!(
        app.local_history.panel.file_entries[0].source,
        winc_history::ChangeSource::Restore
    );

    // 点击面板「打开完整历史」按钮应切换到完整本地历史标签页，且面板作用域仍锁定在原文件。
    app.press_local_history_panel(crate::app::LocalHistoryPanelTarget::OpenFull);
    assert!(app.editor.active().is_some_and(|d| d.local_history));
    paint(&mut app);
    assert_eq!(
        app.local_history.panel.scope,
        Some((
            root,
            crate::app::local_history::LocalHistoryScope::File {
                rel_path: "a.txt".to_owned()
            }
        )),
        "打开完整本地历史标签后，左侧本地历史面板的作用域应保持原文件"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rescan_preserves_baselines_of_unmodified_open_files() {
    let dir = sample_folder("lh-rescan-baselines");
    let mut app = app_with(&dir, true);
    let root = app.editor.root().unwrap().to_path_buf();
    let file_a = root.join("a.txt");
    let file_b = root.join("b.txt");
    let orig_b = "original b line\n";
    std::fs::write(&file_b, orig_b).unwrap();

    app.settings_toggle(Setting::LocalHistoryEnabled);
    app.open_path(&file_a);
    wait_loaded(&mut app);
    app.open_path(&file_b);
    wait_loaded(&mut app);

    // 外部只修改 a.txt，并以 rescan 事件触发重扫；未变文件 b.txt 的修改前基线必须保留。
    std::fs::write(&file_a, "externally modified a\n").unwrap();
    app.apply_changes(winc_editor::Changes {
        rescan: true,
        ..Default::default()
    });

    // 随后再由外部修改 b.txt，仍应完整保留修改前 v1 基线与外部修改 v2。
    std::fs::write(&file_b, "externally modified b\n").unwrap();
    app.apply_changes(winc_editor::Changes {
        paths: vec![file_b.clone()],
        ..Default::default()
    });

    let settings = app.local_history_settings(&root);
    let storage = resolve_storage_root(&root, &settings.storage_dir);
    let store = winc_history::HistoryStore::open(root, storage).unwrap();
    let history_b = store.file_history("b.txt");
    assert_eq!(
        history_b.len(),
        2,
        "未变文件 b.txt 在 rescan 后仍应保留 v1 基线"
    );
    let base_ver = history_b[1].version.unwrap();
    assert_eq!(
        store
            .reconstruct_file(history_b[1].file_id, base_ver)
            .unwrap(),
        orig_b
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn extra_folder_project_config_enables_sidebar_panel() {
    let main_dir = sample_folder("lh-multi-main");
    let extra_dir = sample_folder("lh-multi-extra");
    std::fs::create_dir_all(extra_dir.join(".winc")).unwrap();
    std::fs::write(
        extra_dir.join(".winc/config.json"),
        r#"{"localHistory": {"enabled": true}}"#,
    )
    .unwrap();

    let mut app = app_with(&main_dir, true);
    app.set_sidebar_view(winc_layout::SidebarView::Files);
    app.set_sidebar(true);
    assert!(
        !app.local_history_panel_enabled(),
        "仅主目录且未开启开关时不应显示左侧本地历史分节"
    );

    app.add_folder(&extra_dir);
    app.relayout();
    paint(&mut app);
    assert!(
        app.local_history_panel_enabled(),
        "多根工作区中附加文件夹开启本地历史时应显示左侧本地历史分节"
    );
    assert!(app.layout.local_history_panel.h > 0.0);

    let _ = std::fs::remove_dir_all(&main_dir);
    let _ = std::fs::remove_dir_all(&extra_dir);
}

/// 侧栏大纲与本地历史同时展开时：
/// 1. 拖动大纲上沿分隔线应调整大纲高度、激活高亮并支持双击重置；
/// 2. 拖动大纲与本地历史之间的分隔线应联动分配两者高度，保持文件树稳定；
/// 3. 将本地历史拉到最高时，大纲仍保留最小可见列表高度而不被挤没。
#[test]
fn sidebar_outline_and_local_history_divider_resize() {
    let dir = sample_folder("lh-outline-resize");
    let mut app = app_with(&dir, true);
    app.config.local_history_enabled = Some(true);
    app.set_sidebar_view(winc_layout::SidebarView::Files);
    app.set_sidebar(true);
    app.panels.outline.open = true;
    app.panels.outline.motion = None;
    app.local_history.panel.collapsed = false;
    app.relayout();
    paint(&mut app);

    let initial_outline_h = app.outline_list().h;
    let initial_history_h = app.layout.local_history_panel.h;
    assert!(initial_outline_h > 0.0, "展开大纲后应具有可见列表高度");
    assert!(initial_history_h > 0.0, "展开本地历史后应具有可见高度");

    // 1. 悬停大纲上沿分隔线激活高亮并向上拖动增大高度。
    let div = app.outline_divider();
    assert!(div.h > 0.0, "大纲展开时应具备可拖动分隔线热区");
    let div_x = div.x + div.w / 2.0;
    let div_y = div.y + div.h / 2.0;
    app.on_mouse_move(div_x, div_y);
    assert!(
        app.outline_divider_active(),
        "悬停在大纲分隔线上应激活高亮状态"
    );
    app.on_mouse_down(MouseButton::Left);
    app.on_mouse_move(div_x, div_y - 40.0);
    app.on_mouse_up(MouseButton::Left);
    paint(&mut app);
    let grown_outline_h = app.outline_list().h;
    assert!(
        grown_outline_h > initial_outline_h + 20.0,
        "向上拖动大纲上沿应增大其高度: before={initial_outline_h}, after={grown_outline_h}"
    );

    // 2. 拖动大纲下方（本地历史上沿）分隔线向下拉：本地历史变矮、大纲联动变高，文件树保持稳定。
    let tree_h_before = app.layout.tree.h;
    let outline_before_link = app.outline_list().h;
    let history_before_link = app.layout.local_history_panel.h;
    let lh_div = app.local_history_panel_divider();
    assert!(lh_div.h > 0.0);
    let lh_x = lh_div.x + lh_div.w / 2.0;
    let lh_y = lh_div.y + lh_div.h / 2.0;
    app.on_mouse_move(lh_x, lh_y);
    assert!(
        app.local_history_panel_divider_active(),
        "悬停在本地历史分隔线上应激活高亮状态"
    );
    app.on_mouse_down(MouseButton::Left);
    app.on_mouse_move(lh_x, lh_y + 36.0);
    app.on_mouse_up(MouseButton::Left);
    paint(&mut app);
    assert!(
        app.layout.local_history_panel.h < history_before_link - 20.0,
        "向下拖动本地历史分隔线应缩小本地历史高度"
    );
    assert!(
        app.outline_list().h > outline_before_link + 20.0,
        "向下拖动本地历史分隔线应联动增大上方大纲高度"
    );
    assert!(
        (app.layout.tree.h - tree_h_before).abs() < 1.0,
        "在合法范围内联动调整大纲与本地历史时文件树高度应保持不变"
    );

    // 3. 向上大幅拖动本地历史分隔线到极限时，大纲仍保留至少 OUTLINE_MIN 的列表高度。
    let lh_div = app.local_history_panel_divider();
    let lh_y = lh_div.y + lh_div.h / 2.0;
    app.on_mouse_move(lh_x, lh_y);
    app.on_mouse_down(MouseButton::Left);
    app.on_mouse_move(lh_x, lh_y - 600.0);
    app.on_mouse_up(MouseButton::Left);
    paint(&mut app);
    assert!(
        app.outline_list().h >= crate::app::workspace::outline::OUTLINE_MIN - 1.0,
        "本地历史拉到最大时大纲仍应保留最小可见高度: got {}",
        app.outline_list().h
    );

    // 4. 双击重置本地历史与大纲高度应恢复各自默认展开高度。
    app.reset_local_history_panel_height();
    app.reset_outline_height();
    app.panels.outline.motion = None;
    app.relayout();
    assert!(
        app.outline_list().h > crate::app::workspace::outline::OUTLINE_MIN,
        "重置大纲高度后应恢复至默认展开高度: got {}",
        app.outline_list().h
    );

    let _ = std::fs::remove_dir_all(&dir);
}
