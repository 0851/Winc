//! 导航与键位的测试：命令面板（⇧⌘P）、转到定义（F12）、查找引用（⇧F12）、转到符号（⌘F12、⇧⌘O）、
//! 后退与前进、快捷键、编辑命令，以及粘滞滚动。

use super::*;
use crate::app::editor::definition::PlacesKind;

/// 将光标放在当前文档中 `word` 第 `nth` 次出现（从 0 起）的位置，偏移为词首之后 1 个字符。
fn caret_on(app: &mut App, word: &str, nth: usize) {
    let text = app
        .editor
        .active()
        .unwrap()
        .text_range(0, usize::MAX)
        .unwrap();
    let at = text.match_indices(word).nth(nth).unwrap().0;
    let pos = text[..at].chars().count() + 1;
    app.select(pos, pos);
}

fn active_name(app: &App) -> String {
    app.editor.active().unwrap().name().into_owned()
}

#[test]
fn a_member_call_goes_to_the_receiver_type_not_the_same_name_here() {
    let dir = winc_config::files::canonicalize(sample_folder("definition-receiver")).unwrap();
    let controller = "class LoginController {
    private final LoginService loginService;
    private final AuditLog audit;
    private final Clock clock;

    public Result loginVerify(String token) {
        audit.record(token);
        clock.record(token);
        return Help.ok(loginService.loginVerify(token), this.loginVerify(token));
    }

    void record(String token) {
    }
}
";
    for (name, text) in [
        ("LoginController.java", controller),
        (
            "LoginService.java",
            "interface LoginService {\n    Token loginVerify(String token);\n}\n",
        ),
        (
            "LoginServiceImpl.java",
            "class LoginServiceImpl implements LoginService {\n    public Token loginVerify(String token) {\n        return null;\n    }\n}\n",
        ),
        (
            "Recorder.java",
            "class Recorder {\n    public void record(String token) {\n    }\n}\n",
        ),
    ] {
        std::fs::write(dir.join(name), text).unwrap();
    }
    let mut app = app_with(&dir, false);
    let open = |app: &mut App| app.open_path(&dir.join("LoginController.java"));
    let listed = |app: &App| -> Vec<(String, usize)> {
        let places = app.overlays.picker.places.as_ref().unwrap();
        assert_eq!(places.kind, PlacesKind::Definitions);
        places
            .items
            .iter()
            .map(|p| (p.relative.clone(), p.line))
            .collect()
    };

    // 接收者的类型是 `LoginService`：只列出以该类型命名的文件，接口中的声明在前；
    // 不列出本类中的同名方法。
    open(&mut app);
    caret_on(&mut app, "loginVerify", 1);
    app.go_to_definition();
    assert_eq!(
        listed(&app),
        [
            ("LoginService.java".to_owned(), 1),
            ("LoginServiceImpl.java".to_owned(), 1),
        ]
    );
    app.close_picker();

    // `this.` 之后的调用仍然跳到本类中的方法。
    caret_on(&mut app, "loginVerify", 2);
    app.go_to_definition();
    assert_eq!(active_name(&app), "LoginController.java");
    let doc = app.editor.active().unwrap();
    assert_eq!(doc.text().pos_to_line_col(doc.selection.from()).0, 5);

    // 没有以接收者类型命名的文件：本类和其他文件中的同名方法一并列出，本类在前。
    caret_on(&mut app, "record", 0);
    app.go_to_definition();
    assert_eq!(
        listed(&app),
        [
            ("LoginController.java".to_owned(), 11),
            ("Recorder.java".to_owned(), 1),
        ]
    );
    app.close_picker();
    let _ = std::fs::remove_dir_all(&dir);
}

/// 在旁边窗格转到定义：未分栏时向右拆分并在右窗格打开定义，原窗格保持调用处不动；
/// 切回左窗格再对另一符号调用时，更新右窗格而不影响左窗格。
#[test]
fn go_to_definition_beside_keeps_call_site_pane_and_updates_side_pane() {
    let dir = sample_folder("def-beside");
    let caller = dir.join("caller.rs");
    let first = dir.join("first.rs");
    let second = dir.join("second.rs");
    std::fs::write(
        &caller,
        "fn helper() {}\nfn run() {\n    alpha();\n    beta();\n    helper();\n}\n",
    )
    .unwrap();
    std::fs::write(&first, "pub fn alpha() {}\n").unwrap();
    std::fs::write(&second, "pub fn beta() {}\n").unwrap();

    let mut app = app_with(&dir, false);
    app.open_path(&caller);
    assert!(!app.editor.panes.is_split());

    // 光标放到 alpha，调用在旁边窗格转到定义。
    let text = app
        .editor
        .active()
        .unwrap()
        .text_range(0, usize::MAX)
        .unwrap();
    let alpha_pos = text.find("alpha").unwrap();
    app.select(alpha_pos, alpha_pos);
    app.go_to_definition_beside();
    app.poll_definitions();
    assert!(app.editor.panes.is_split());
    assert_eq!(
        app.editor.active().and_then(|d| d.path.as_deref()),
        Some(first.as_path())
    );

    // 切回左窗格，确认调用文件与光标位置均未改变，再对 beta 调用。
    app.cycle_pane(false);
    assert_eq!(
        app.editor.active().and_then(|d| d.path.as_deref()),
        Some(caller.as_path())
    );
    assert_eq!(app.editor.active().unwrap().selection.head, alpha_pos);

    let beta_pos = text.find("beta").unwrap();
    app.select(beta_pos, beta_pos);
    app.go_to_definition_beside();
    app.poll_definitions();
    assert_eq!(
        app.editor.active().and_then(|d| d.path.as_deref()),
        Some(second.as_path())
    );
    app.cycle_pane(false);
    assert_eq!(
        app.editor.active().and_then(|d| d.path.as_deref()),
        Some(caller.as_path())
    );
    assert_eq!(app.editor.active().unwrap().selection.head, beta_pos);

    // 已分栏（右窗格为 second.rs）时，对同文件内的 helper 调用在旁边窗格转到定义：
    // 右窗格应打开 caller.rs 并跳到 helper 定义，而不是跳进 second.rs。
    let helper_call = text.rfind("helper").unwrap();
    app.select(helper_call, helper_call);
    app.go_to_definition_beside();
    assert_eq!(
        app.editor.active().and_then(|d| d.path.as_deref()),
        Some(caller.as_path())
    );
    assert_eq!(
        app.editor
            .active()
            .unwrap()
            .text()
            .pos_to_line_col(app.editor.active().unwrap().selection.from())
            .0,
        0
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn alias_and_non_quoted_links_resolve_via_file_index_with_line_targets() {
    let dir = winc_config::files::canonicalize(sample_folder("nav-links-alias")).unwrap();
    std::fs::create_dir_all(dir.join(".winc")).unwrap();
    std::fs::create_dir_all(dir.join("src/utils")).unwrap();
    std::fs::create_dir_all(dir.join("src/shared/date")).unwrap();
    std::fs::create_dir_all(dir.join("include/core")).unwrap();

    std::fs::write(
        dir.join("tsconfig.json"),
        r#"{
            // JSONC 注释
            "compilerOptions": {
                "baseUrl": ".",
                "paths": { "@/*": ["src/*"] }
            }
        }"#,
    )
    .unwrap();
    std::fs::write(
        dir.join(".winc/config.json"),
        r#"{
            "navigation": {
                "aliases": { "~/": "src/shared/" },
                "roots": ["include"]
            }
        }"#,
    )
    .unwrap();
    std::fs::write(
        dir.join("src/utils/format.ts"),
        "export const a = 1;\nexport const b = 2;\nexport function render() { return a + b; }\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("src/shared/date/index.ts"),
        "export function today() { return '2026'; }\n",
    )
    .unwrap();
    std::fs::write(dir.join("include/core/net.h"), "void net_init(void);\n").unwrap();
    std::fs::write(dir.join("src/helper.rs"), "pub fn ping() {}\n").unwrap();
    std::fs::write(
        dir.join("src/entry.ts"),
        "import { render } from '@/utils/format';\nimport { today } from '~/date';\nconst refPos = '@/utils/format:3:17';\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("src/main.cpp"),
        "#include <core/net.h>\nint main() { return 0; }\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("src/main.rs"),
        "mod helper;\nfn main() { helper::ping(); }\n",
    )
    .unwrap();

    let mut app = app_with(&dir, false);
    app.overlays.picker.index = winc_editor::FileIndex::collect_now(&dir);

    // 1. tsconfig `@/*` 别名 + 省略 `.ts` 扩展名。
    app.open_path(&dir.join("src/entry.ts"));
    caret_on(&mut app, "@/utils/format", 0);
    assert!(app.open_link_at_caret());
    assert_eq!(
        app.editor.active().and_then(|d| d.path.as_deref()),
        Some(dir.join("src/utils/format.ts").as_path())
    );

    // 2. `.winc/config.json` 自定义 `~/` 别名 + 目录入口 `index.ts`。
    app.open_path(&dir.join("src/entry.ts"));
    caret_on(&mut app, "~/date", 0);
    assert!(app.open_link_at_caret());
    assert_eq!(
        app.editor.active().and_then(|d| d.path.as_deref()),
        Some(dir.join("src/shared/date/index.ts").as_path())
    );

    // 3. 引用末尾带 `:行:列` 跳转定位。
    app.open_path(&dir.join("src/entry.ts"));
    caret_on(&mut app, "@/utils/format:3:17", 0);
    assert!(app.open_link_at_caret());
    let active = app.editor.active().unwrap();
    assert_eq!(
        active.path.as_deref(),
        Some(dir.join("src/utils/format.ts").as_path())
    );
    assert_eq!(
        active.text().pos_to_line_col(active.selection.head),
        (2, 16)
    );

    // 4. 非引号 C/C++ `#include <core/net.h>` 经 `navigation.roots` 命中。
    app.open_path(&dir.join("src/main.cpp"));
    caret_on(&mut app, "core/net.h", 0);
    assert!(app.open_link_at_caret());
    assert_eq!(
        app.editor.active().and_then(|d| d.path.as_deref()),
        Some(dir.join("include/core/net.h").as_path())
    );

    // 5. 非引号 Rust `mod helper;` 跳转。
    app.open_path(&dir.join("src/main.rs"));
    caret_on(&mut app, "helper", 0);
    assert!(app.open_link_at_caret());
    assert_eq!(
        app.editor.active().and_then(|d| d.path.as_deref()),
        Some(dir.join("src/helper.rs").as_path())
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn import_guided_definition_resolves_as_alias_namespace_and_beats_decoys() {
    let dir = winc_config::files::canonicalize(sample_folder("nav-import-def")).unwrap();
    std::fs::create_dir_all(dir.join("src/utils")).unwrap();
    std::fs::create_dir_all(dir.join("src/decoy")).unwrap();

    std::fs::write(
        dir.join("tsconfig.json"),
        r#"{"compilerOptions":{"paths":{"@/*":["src/*"]}}}"#,
    )
    .unwrap();
    std::fs::write(
        dir.join("src/utils/math.ts"),
        "export function computeTotal(x: number) { return x * 2; }\n",
    )
    .unwrap();
    // 干扰文件：包含同名的 `computeTotal` 和与别名同名的 `calcTotal`。
    std::fs::write(
        dir.join("src/decoy/other.ts"),
        "export function computeTotal(x: number) { return 0; }\nexport function calcTotal(x: number) { return 0; }\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("src/app.ts"),
        "import { computeTotal as calcTotal } from '@/utils/math';\nimport * as mathNs from '@/utils/math';\nconst a = calcTotal(1);\nconst b = mathNs.computeTotal(2);\n",
    )
    .unwrap();

    let mut app = app_with(&dir, false);
    app.overlays.picker.index = winc_editor::FileIndex::collect_now(&dir);
    let math_path = dir.join("src/utils/math.ts");

    // 1. `calcTotal` 经 `as` 别名还原为 `computeTotal`，精准跳到 `src/utils/math.ts`，不落入干扰文件。
    app.open_path(&dir.join("src/app.ts"));
    caret_on(&mut app, "calcTotal", 1);
    app.go_to_definition();
    assert_eq!(
        app.editor.active().and_then(|d| d.path.as_deref()),
        Some(math_path.as_path())
    );
    assert!(app.overlays.picker.places.is_none());

    // 2. 命名空间访问 `mathNs.computeTotal` 同样直接定位到 `src/utils/math.ts`。
    app.open_path(&dir.join("src/app.ts"));
    caret_on(&mut app, "computeTotal", 1);
    app.go_to_definition();
    assert_eq!(
        app.editor.active().and_then(|d| d.path.as_deref()),
        Some(math_path.as_path())
    );
    assert!(app.overlays.picker.places.is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ctags_index_and_lru_cache_accelerate_cross_file_definition_and_invalidate_on_change() {
    let dir = winc_config::files::canonicalize(sample_folder("nav-ctags-cache")).unwrap();
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let target = dir.join("src/target.rs");
    let caller = dir.join("src/caller.rs");

    std::fs::write(&target, "// header\npub fn special_symbol() {}\n").unwrap();
    std::fs::write(&caller, "fn run() {\n    special_symbol();\n}\n").unwrap();
    std::fs::write(
        dir.join("tags"),
        "!_TAG_FILE_SORTED\t1\n\
special_symbol\tsrc/target.rs\t/^pub fn special_symbol() {}$/;\"\tf\tline:2\n",
    )
    .unwrap();

    let mut app = app_with(&dir, false);
    app.overlays.picker.index = winc_editor::FileIndex::collect_now(&dir);
    app.open_path(&caller);
    caret_on(&mut app, "special_symbol", 0);
    app.go_to_definition();

    let active = app.editor.active().unwrap();
    assert_eq!(active.path.as_deref(), Some(target.as_path()));
    assert_eq!(active.text().pos_to_line_col(active.selection.from()).0, 1);
    assert!(!app.jumps.resolver.def_cache.is_empty());

    // 文件变更后，LRU 缓存中涉及该文件的条目立即失效。
    app.invalidate_navigation(false, std::slice::from_ref(&target));
    assert!(app.jumps.resolver.def_cache.is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

/// 计算当前活动文档中 `word` 第 `nth` 次出现（从 0 起）内部字符正中的离屏窗口坐标。
fn point_on(app: &App, word: &str, nth: usize) -> (f32, f32) {
    let doc = app.editor.active().unwrap();
    let text = doc.text_range(0, usize::MAX).unwrap();
    let at = text.match_indices(word).nth(nth).unwrap().0;
    let pos = text[..at].chars().count() + 1;
    let (line, col) = doc.text().pos_to_line_col(pos);
    let t = app.layout.text;
    let axis = app.metrics.text_x(t.x + TEXT_PAD - doc.scroll_x);
    let x_at = |c| axis.x(doc.col_to_x(line, c, app.editor.active_tab_width()));
    (
        (x_at(col) + x_at(col + 1)) / 2.0,
        t.y + ((line as f64 - doc.scroll_line) as f32 + 0.5) * app.fonts.line_height,
    )
}

#[test]
fn cmd_click_e2e_opens_alias_links_beside_and_jumps_to_aliased_definition() {
    let dir = winc_config::files::canonicalize(sample_folder("nav-cmd-click-e2e")).unwrap();
    std::fs::create_dir_all(dir.join(".winc")).unwrap();
    std::fs::create_dir_all(dir.join("src/utils")).unwrap();
    std::fs::create_dir_all(dir.join("src/shared/date")).unwrap();
    std::fs::create_dir_all(dir.join("src/decoy")).unwrap();

    std::fs::write(
        dir.join("tsconfig.json"),
        r#"{"compilerOptions":{"paths":{"@/*":["src/*"]}}}"#,
    )
    .unwrap();
    std::fs::write(
        dir.join(".winc/config.json"),
        r#"{"navigation":{"aliases":{"~/":"src/shared/"}}}"#,
    )
    .unwrap();
    let format_ts = dir.join("src/utils/format.ts");
    let date_ts = dir.join("src/shared/date/index.ts");
    let math_ts = dir.join("src/utils/math.ts");
    let entry_ts = dir.join("src/entry.ts");

    std::fs::write(
        &format_ts,
        "export const first = 1;\nexport function render() { return first; }\n",
    )
    .unwrap();
    std::fs::write(&date_ts, "export function today() { return '2026'; }\n").unwrap();
    std::fs::write(
        &math_ts,
        "export function computeTotal(x: number) { return x * 2; }\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("src/decoy/fake.ts"),
        "export function calcTotal(x: number) { return 0; }\n",
    )
    .unwrap();
    std::fs::write(
        &entry_ts,
        "import { computeTotal as calcTotal } from '@/utils/math';\n\
const jump = '@/utils/format:2:17';\n\
const dateMod = '~/date';\n\
const res = calcTotal(42);\n",
    )
    .unwrap();

    let mut app = app_with(&dir, false);
    app.overlays.picker.index = winc_editor::FileIndex::collect_now(&dir);
    app.open_path(&entry_ts);
    app.focus = Focus::Editor;
    paint(&mut app);

    // 1. ⌘ 悬停在别名+行列引用上时识别为链接；真实 ⌘+左键点击打开目标文件并定位到第 2 行第 17 列。
    app.pointer.modifiers = command_modifiers();
    let link_pt = point_on(&app, "@/utils/format:2:17", 0);
    app.on_mouse_move(link_pt.0, link_pt.1);
    paint(&mut app);
    assert!(app.pointer.link.is_some());
    click(&mut app, link_pt);
    let active = app.editor.active().unwrap();
    assert_eq!(active.path.as_deref(), Some(format_ts.as_path()));
    assert_eq!(
        active.text().pos_to_line_col(active.selection.head),
        (1, 16)
    );

    // 2. 切回 entry.ts，真实 ⌘+左键点击经 `as` 重命名的 `calcTotal`，跳过 decoy 精准跳到 math.ts。
    app.open_path(&entry_ts);
    paint(&mut app);
    app.pointer.modifiers = command_modifiers();
    let call_pt = point_on(&app, "calcTotal", 1);
    click(&mut app, call_pt);
    assert_eq!(
        app.editor.active().and_then(|d| d.path.as_deref()),
        Some(math_ts.as_path())
    );

    // 3. 切回 entry.ts，真实 ⌘⌥+左键点击 `~/date`，在右侧新分栏打开 date/index.ts，左窗格保持 entry.ts。
    app.open_path(&entry_ts);
    paint(&mut app);
    assert!(!app.editor.panes.is_split());
    app.pointer.modifiers = command_modifiers() | winit::keyboard::ModifiersState::ALT;
    let beside_pt = point_on(&app, "~/date", 0);
    click(&mut app, beside_pt);
    assert!(app.editor.panes.is_split());
    assert_eq!(
        app.editor.active().and_then(|d| d.path.as_deref()),
        Some(date_ts.as_path())
    );
    app.cycle_pane(false);
    assert_eq!(
        app.editor.active().and_then(|d| d.path.as_deref()),
        Some(entry_ts.as_path())
    );

    // 4. 切换到新工作区目录后，旧工作区的导航规则和热定义缓存全部清空，不残留跨目录污染。
    let other_dir = winc_config::files::canonicalize(sample_folder("nav-cmd-click-other")).unwrap();
    app.open_folder(&other_dir);
    assert!(app.jumps.resolver.def_cache.is_empty());

    app.pointer.modifiers = winit::keyboard::ModifiersState::empty();
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&other_dir);
}
