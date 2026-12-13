//! `keymap` 的测试：三个系统上绑定表不冲突、组合键等第二段，以及输入法接管的按键。

use super::*;

/// `keyboard.shortcuts` 中插件目标的三种写法：插件命令、命名片段和对话框。写法不对的目标单独报告。
/// 插件目标的条目不进入键位表，改动其他命令时原样写回，只在设置中改动它时才重写。
#[test]
fn plugin_targets_in_shortcuts_parse_and_stay_as_written() {
    let plugin = |id| match parse_target(id) {
        Target::Plugin(target) => Some((target.kind, target.owned_by("acme.keys"))),
        _ => None,
    };
    let command = Some((PluginTargetKind::Command, true));
    assert_eq!(plugin("acme.keys.build"), command);
    // 命令标识不含点号，最后一个点号之前都是插件标识。
    assert_eq!(
        plugin("acme.keys.build.release"),
        Some((PluginTargetKind::Command, false))
    );
    let snippet = Some((PluginTargetKind::Snippet, true));
    assert_eq!(plugin("snippet:acme.keys.Bold Wrap"), snippet);
    assert_eq!(
        plugin("dialog:acme.keys.main"),
        Some((PluginTargetKind::Dialog, true))
    );
    assert_eq!(
        plugin("dialog:other.main"),
        Some((PluginTargetKind::Dialog, false))
    );
    assert_eq!(parse_target("quickOpen"), Target::Action(Action::QuickOpen));
    assert_eq!(parse_target("noSuchCommand"), Target::Unknown);
    for bad in [
        "Acme.Build",
        "acme.",
        "snippet:acme",
        "dialog:acme.Main",
        "snippet:.x",
    ] {
        assert_eq!(parse_target(bad), Target::Malformed, "{bad}");
    }

    let mut map = std::collections::BTreeMap::new();
    map.insert("acme.keys.build".to_owned(), vec!["Ctrl+Alt+B".to_owned()]);
    map.insert(
        "snippet:acme.keys.wrap".to_owned(),
        vec!["nonsense".to_owned()],
    );
    map.insert("dialog:acme.keys.main".to_owned(), vec![]);
    map.insert("Acme.Build".to_owned(), vec!["cmd+j".to_owned()]);
    let (mut custom, problems) = Custom::from_config(&map);
    assert_eq!(problems.len(), 2, "{problems:?}");
    let preset = Custom::default().apply(Preset::Idea, Os::Mac);
    assert_eq!(custom.apply(Preset::Idea, Os::Mac), preset);
    custom.set(Action::Format, vec![]);
    let mut written = map.clone();
    written.remove("Acme.Build");
    written.insert("format".to_owned(), vec![]);
    assert_eq!(custom.to_config(Os::Mac), written);
    let b = parse_spec("ctrl+alt+b").unwrap();
    custom.release_plugin("acme.keys.build", b, Os::Mac);
    custom.set_plugin("dialog:acme.keys.main", &[b], Os::Mac);
    custom.reset_plugin("snippet:acme.keys.wrap");
    let written = custom.to_config(Os::Mac);
    assert_eq!(written["acme.keys.build"], Vec::<String>::new());
    assert_eq!(written["dialog:acme.keys.main"], ["ctrl+alt+b"]);
    assert!(!written.contains_key("snippet:acme.keys.wrap"));
}
