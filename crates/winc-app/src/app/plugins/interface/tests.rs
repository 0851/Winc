//! 显示条件中按运行主机的系统判断的字段。

use super::*;

#[test]
fn platforms_condition_waits_for_the_remote_system_and_follows_it() {
    let plugin = Plugin::parse(
        r#"{"id":"acme.hosts","name":"Hosts","version":"1.0.0","winc":">=0.2.0",
            "contributes":{"menus":[
                {"command":"selectAll","where":["editor"],"when":{"platforms":["linux"]}},
                {"command":"selectAll","where":["editor"],
                 "when":{"platforms":["macos","linux"]}},
                {"command":"selectAll","where":["editor"],"when":{"remote":true}}
            ]}}"#,
        "0.2.500",
    )
    .unwrap();
    let conditions: Vec<_> = (plugin.menus.iter())
        .map(|menu| Conditions::new(&menu.when, true))
        .collect();
    let holds = |platform: Option<Platform>| -> Vec<bool> {
        let input = MatchInput {
            language: None,
            extension: None,
            name: None,
            windows: platform == Some(Platform::Windows),
            windows_name: None,
            root: None,
            git_hosts: None,
            remote: true,
            platform,
        };
        conditions.iter().map(|when| when.matches(&input)).collect()
    };
    // 远端主机的系统尚未识别时，只有同时列出 macOS 和 Linux 的条件成立。
    assert_eq!(holds(None), [false, true, true]);
    // 识别之后按实际的系统判断。
    assert_eq!(holds(Some(Platform::Linux)), [true, true, true]);
    assert_eq!(holds(Some(Platform::Macos)), [false, true, true]);
    assert_eq!(holds(Some(Platform::Windows)), [false, false, true]);
}
