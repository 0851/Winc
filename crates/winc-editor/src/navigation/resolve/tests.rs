//! 三层引用路径解析、清单自动发现、多语言导入提取与语言族过滤的单元测试。

use std::collections::BTreeMap;
use std::path::PathBuf;

use ropey::Rope;

use super::*;
use crate::navigation::goto::TargetPos;

fn sample_index() -> (PathBuf, FileIndex) {
    let root = PathBuf::from("/virtual/proj");
    let index = FileIndex::from_paths(
        root.clone(),
        &[
            "src/index.ts",
            "src/utils/format.ts",
            "src/components/button/index.tsx",
            "src/styles/_theme.scss",
            "src/features/auth/login.ts",
            "src/features/auth/helper.ts",
            "src/features/billing/helper.ts",
            "crates/core/src/lib.rs",
            "crates/core/src/nav.rs",
            "crates/core/src/nav/links.rs",
            "crates/core/src/util/mod.rs",
            "pkg/net/dial.go",
            "pkg/net/conn.go",
            "include/core/config.h",
            "py/pkg/utils/__init__.py",
            "py/pkg/utils/fmt.py",
            "java/com/example/AuthService.java",
        ],
    );
    (root, index)
}

#[test]
fn resolves_relative_omitted_ext_index_ts_esm_and_line_positions() {
    let (root, index) = sample_index();
    let rules = ProjectRules::default();
    let from = root.join("src/features/auth/login.ts");

    // 省略扩展名 + 相对路径
    let hit = resolve_reference("./helper", &from, "typescript", &rules, &index, false).unwrap();
    assert_eq!(hit.path, root.join("src/features/auth/helper.ts"));
    assert_eq!(hit.pos, None);

    // 目录入口 index.tsx
    let hit = resolve_reference(
        "../../components/button",
        &from,
        "typescript",
        &rules,
        &index,
        false,
    )
    .unwrap();
    assert_eq!(hit.path, root.join("src/components/button/index.tsx"));

    // TypeScript ESM `.js` → `.ts` 映射 + `:行:列` 位置解析
    let hit = resolve_reference(
        "../../utils/format.js:42:7",
        &from,
        "typescript",
        &rules,
        &index,
        false,
    )
    .unwrap();
    assert_eq!(hit.path, root.join("src/utils/format.ts"));
    assert_eq!(hit.pos, Some(TargetPos::point(42, Some(7))));

    // `#L10-L20` 行号范围锚点
    let hit = resolve_reference(
        "./helper.ts#L10-L20",
        &from,
        "typescript",
        &rules,
        &index,
        false,
    )
    .unwrap();
    assert_eq!(hit.path, root.join("src/features/auth/helper.ts"));
    assert_eq!(
        hit.pos,
        Some(TargetPos {
            line: 10,
            col: None,
            end: Some((20, None)),
        })
    );

    // SCSS partial `_theme.scss`
    let scss_from = root.join("src/index.ts");
    let hit =
        resolve_reference("./styles/theme", &scss_from, "scss", &rules, &index, false).unwrap();
    assert_eq!(hit.path, root.join("src/styles/_theme.scss"));
}

#[test]
fn parses_tsconfig_go_mod_cargo_and_custom_aliases() {
    let (root, index) = sample_index();
    let tsconfig = r#"{
        // JSONC 注释与尾逗号
        "compilerOptions": {
            "baseUrl": ".",
            "paths": {
                "@/*": ["src/*"],
                "@ui/*": ["src/components/*"],
            }
        }
    }"#;
    let mut rules = ProjectRules::from_configs(
        &BTreeMap::from([("~/".to_owned(), "src/utils/".to_owned())]),
        &["include".to_owned()],
        &[".ts".to_owned()],
        &BTreeMap::new(),
        &[],
        &[],
    );
    rules.extend_from(parse_tsconfig(tsconfig, ""));
    rules.go_module = parse_go_mod("module github.com/acme/app\n\ngo 1.22\n");
    if let Some(entry) = parse_cargo_toml("[package]\nname = \"my-core\"\n", "crates/core") {
        rules.rust_crates.push(entry);
    }

    let from = root.join("src/features/auth/login.ts");
    assert_eq!(
        resolve_reference("@/utils/format", &from, "typescript", &rules, &index, false)
            .unwrap()
            .path,
        root.join("src/utils/format.ts")
    );
    assert_eq!(
        resolve_reference("@ui/button", &from, "typescript", &rules, &index, false)
            .unwrap()
            .path,
        root.join("src/components/button/index.tsx")
    );
    assert_eq!(
        resolve_reference("~/format", &from, "typescript", &rules, &index, false)
            .unwrap()
            .path,
        root.join("src/utils/format.ts")
    );

    // C/C++ roots: `include` → `include/core/config.h`
    let c_from = root.join("src/index.ts");
    assert_eq!(
        resolve_reference("core/config.h", &c_from, "cpp", &rules, &index, false)
            .unwrap()
            .path,
        root.join("include/core/config.h")
    );

    // Rust `mod::links` 从 `crates/core/src/nav.rs` 解析到 `crates/core/src/nav/links.rs`
    let rs_from = root.join("crates/core/src/nav.rs");
    assert_eq!(
        resolve_reference("mod::links", &rs_from, "rust", &rules, &index, false)
            .unwrap()
            .path,
        root.join("crates/core/src/nav/links.rs")
    );
    // Rust `crate::util::helper` 回退到 `crates/core/src/util/mod.rs`
    assert_eq!(
        resolve_reference(
            "crate::util::helper",
            &rs_from,
            "rust",
            &rules,
            &index,
            false
        )
        .unwrap()
        .path,
        root.join("crates/core/src/util/mod.rs")
    );
    // Rust workspace crate 引用 `my_core::nav`
    assert_eq!(
        resolve_reference("my_core::nav", &rs_from, "rust", &rules, &index, false)
            .unwrap()
            .path,
        root.join("crates/core/src/nav.rs")
    );

    // Python 相对导入与点分模块后缀兜底
    let py_from = root.join("py/pkg/utils/__init__.py");
    assert_eq!(
        resolve_reference(".fmt", &py_from, "python", &rules, &index, false)
            .unwrap()
            .path,
        root.join("py/pkg/utils/fmt.py")
    );
    assert_eq!(
        resolve_reference("pkg.utils.fmt", &py_from, "python", &rules, &index, false)
            .unwrap()
            .path,
        root.join("py/pkg/utils/fmt.py")
    );

    // Java 点分导入后缀兜底
    let java_from = root.join("java/com/example/Main.java");
    assert_eq!(
        resolve_reference(
            "com.example.AuthService",
            &java_from,
            "java",
            &rules,
            &index,
            false
        )
        .unwrap()
        .path,
        root.join("java/com/example/AuthService.java")
    );
}

#[test]
fn extracts_imports_and_resolves_as_aliases_and_namespaces() {
    let (root, index) = sample_index();
    let mut rules = ProjectRules::default();
    rules.extend_from(parse_tsconfig(
        r#"{"compilerOptions":{"paths":{"@/*":["src/*"]}}}"#,
        "",
    ));
    rules.go_module = Some("github.com/acme/app".to_owned());

    // JS/TS：多行命名导入、`as` 别名、命名空间导入
    let ts_text = Rope::from_str(
        "import {\n  renderDate as fmtDate,\n  parse,\n} from '@/utils/format';\nimport * as helperNs from './helper';\n",
    );
    let imports = extract_imports(&ts_text, "typescript");
    let from = root.join("src/features/auth/login.ts");

    let targets = resolve_import_targets(
        &imports,
        "fmtDate",
        None,
        &from,
        "typescript",
        &rules,
        &index,
        false,
    );
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].path, root.join("src/utils/format.ts"));
    assert_eq!(targets[0].lookup_name, "renderDate");
    assert!(targets[0].explicit);

    let ns_targets = resolve_import_targets(
        &imports,
        "verify",
        Some("helperNs"),
        &from,
        "typescript",
        &rules,
        &index,
        false,
    );
    assert_eq!(ns_targets.len(), 1);
    assert_eq!(ns_targets[0].path, root.join("src/features/auth/helper.ts"));
    assert_eq!(ns_targets[0].lookup_name, "verify");
    assert!(ns_targets[0].explicit);

    // Go：导入包目录展开为包内所有 `.go` 文件
    let go_text =
        Rope::from_str("package main\nimport (\n    netpkg \"github.com/acme/app/pkg/net\"\n)\n");
    let go_imports = extract_imports(&go_text, "go");
    let go_from = root.join("main.go");
    let go_targets = resolve_import_targets(
        &go_imports,
        "Dial",
        Some("netpkg"),
        &go_from,
        "go",
        &rules,
        &index,
        false,
    );
    let paths: Vec<PathBuf> = go_targets.into_iter().map(|t| t.path).collect();
    assert!(paths.contains(&root.join("pkg/net/dial.go")));
    assert!(paths.contains(&root.join("pkg/net/conn.go")));
}

#[test]
fn related_include_glob_covers_language_family() {
    let ts = winc_syntax::find("typescript").unwrap();
    let glob = related_include_glob(ts, None);
    assert!(glob.contains("*.ts"), "{glob}");
    assert!(glob.contains("*.tsx"), "{glob}");
    assert!(glob.contains("*.js"), "{glob}");
    assert!(!glob.contains("*.rs"), "{glob}");

    let rs = winc_syntax::find("rust").unwrap();
    assert_eq!(related_include_glob(rs, None), "*.rs");
}

#[test]
fn suffix_fallback_skips_plain_words_and_prefers_priority_in_single_pass() {
    let (root, index) = sample_index();
    let rules = ProjectRules::default();
    let from = root.join("src/features/auth/login.ts");

    // 普通单词无 `/` 也无扩展名，不应在第二层全仓后缀兜底中误匹配深层文件。
    assert_eq!(
        resolve_reference("format", &from, "typescript", &rules, &index, false),
        None
    );
    assert_eq!(
        resolve_reference("button", &from, "typescript", &rules, &index, false),
        None
    );

    // 带路径分隔符或扩展名的引用仍可命中第二层单遍后缀兜底。
    assert_eq!(
        resolve_reference("utils/format", &from, "typescript", &rules, &index, false)
            .unwrap()
            .path,
        root.join("src/utils/format.ts")
    );
    assert_eq!(
        resolve_reference("config.h", &from, "cpp", &rules, &index, false)
            .unwrap()
            .path,
        root.join("include/core/config.h")
    );

    // 单遍多后缀严格按优先级切片顺序命中。
    assert_eq!(
        index.find_by_suffixes(
            &["components/button/index.tsx", "utils/format.ts"],
            Some("src/utils/other.ts"),
        ),
        Some(root.join("src/components/button/index.tsx"))
    );
}

#[test]
fn local_fs_fallback_resolves_ignored_aliases_from_workspace_root() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("winc-resolve-local-fs-{unique}"));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("src/features/auth")).unwrap();
    std::fs::create_dir_all(root.join("src/generated")).unwrap();
    std::fs::create_dir_all(root.join("vendor/sdk")).unwrap();

    let from = root.join("src/features/auth/login.ts");
    let ignored_alias = root.join("src/generated/schema.ts");
    let ignored_root = root.join("vendor/sdk/client.ts");
    std::fs::write(&from, "export const x = 1;\n").unwrap();
    std::fs::write(&ignored_alias, "export interface Schema {}\n").unwrap();
    std::fs::write(&ignored_root, "export function dial() {}\n").unwrap();

    // 模拟 FileIndex 只收录了 login.ts，而 generated/ 与 vendor/ 被 .gitignore 忽略未收录。
    let index = FileIndex::from_paths(root.clone(), &["src/features/auth/login.ts"]);
    let mut rules = ProjectRules::from_configs(
        &BTreeMap::from([("@/".to_owned(), "src/".to_owned())]),
        &["vendor".to_owned()],
        &[],
        &BTreeMap::new(),
        &[],
        &[],
    );
    rules.root = Some(root.clone());

    assert_eq!(
        resolve_reference(
            "@/generated/schema",
            &from,
            "typescript",
            &rules,
            &index,
            true
        )
        .unwrap()
        .path,
        ignored_alias
    );
    assert_eq!(
        resolve_reference("sdk/client", &from, "typescript", &rules, &index, true)
            .unwrap()
            .path,
        ignored_root
    );

    let _ = std::fs::remove_dir_all(&root);
}
