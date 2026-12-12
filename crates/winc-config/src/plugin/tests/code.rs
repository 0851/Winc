//! 代码插件的 `main`、页面以及 `page:` 与 `main:` 目标。

use super::super::*;

fn manifest(permissions: &str, targets: &str) -> String {
    format!(
        r#"{{"id":"acme.tools","name":"Tools","version":"1.0.0","winc":">=0.2.0",
"permissions":{permissions},
"main":{{"command":"python3 ${{plugin:dir}}/main.py","platforms":["macos","linux"],
"documents":["rust","rust","*"]}},
"contributes":{{"pages":[{{"id":"hello","title":"Hello"}}],
"buttons":[{{"command":"page:acme.tools.hello","where":"toolbar","title":"Hello"}}{targets}],
"keybindings":[{{"command":"main:acme.tools.refresh","key":"cmd+alt+r"}}]}}}}"#
    )
}

#[test]
fn page_and_main_targets_parse_and_stay_inside_the_plugin() {
    let allowed = r#"[{"kind":"process","command":"python3","args":["${plugin:dir}/main.py"]}]"#;
    let foreign = r#",{"command":"page:other.hello","where":"toolbar","title":"X"},
{"command":"main:other.refresh","where":"toolbar","title":"X"}"#;
    let plugin = Plugin::parse(&manifest(allowed, foreign), "0.2.500").unwrap();
    let main = plugin.main.as_ref().unwrap();
    assert_eq!(main.command, "python3 ${plugin:dir}/main.py");
    assert_eq!(main.documents, ["rust", "*"]);
    let hello = Page {
        id: "hello".to_owned(),
        title: "Hello".to_owned(),
        opens: Vec::new(),
        sidebar: false,
        preview: None,
        icon: None,
    };
    assert_eq!(plugin.pages, [hello]);
    assert!(matches!(
        &plugin.buttons[..],
        [button] if matches!(&button.target, KeybindingTarget::Page(id) if id == "page:acme.tools.hello")
    ));
    assert!(matches!(
        &plugin.keybindings[..],
        [binding] if matches!(&binding.target, KeybindingTarget::Main(id) if id == "main:acme.tools.refresh")
    ));
    // 其他插件的页面和动作无法访问，只有这两个目标被去掉。
    assert_eq!(plugin.problems.len(), 2);

    let plain = manifest(r#"[{"kind":"process","command":"python3"}]"#, "");
    assert_eq!(Plugin::parse(&plain, "0.2.500").unwrap().problems.len(), 0);
}

#[test]
fn main_outside_the_permissions_invalidates_pages_and_targets() {
    let plugin = Plugin::parse(&manifest("[]", ""), "0.2.500").unwrap();
    assert!(plugin.main.is_none());
    assert!(plugin.pages.is_empty());
    assert!(plugin.buttons.is_empty() && plugin.keybindings.is_empty());
    assert_eq!(plugin.problems.len(), 4);
}
