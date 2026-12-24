//! 直接启动程序的请求共用的参数读取和权限核对：`winc/run` 与 `winc/openTerminal`。

use winc_config::Json;
use winc_config::plugin::{Permission, permits_direct};

use super::host::MAX_ARGS;
use super::messages::Reason;

/// 读取 `params` 中的程序和参数 `argv`：1 到 [`MAX_ARGS`] 个字符串，程序名不为空。
pub(super) fn read(params: &Json, method: &'static str) -> Result<Vec<String>, Reason> {
    let bad = || Reason::BadParams {
        method,
        field: "argv",
    };
    let argv = (params.get("argv").and_then(Json::as_array))
        .filter(|argv| (1..=MAX_ARGS).contains(&argv.len()))
        .ok_or_else(bad)?;
    (argv.iter())
        .map(|arg| arg.as_str().map(str::to_owned))
        .collect::<Option<Vec<_>>>()
        .filter(|argv| !argv[0].is_empty())
        .ok_or_else(bad)
}

/// 已批准的权限 `grants` 是否允许不经 shell 直接启动 `argv`。
///
/// 请求的各项均为原文，含目录变量的启动方式不能当作相对路径执行，因此不能授权这里的请求。
pub(super) fn permitted(grants: &[Permission], argv: &[String], windows: bool) -> bool {
    grants.iter().any(|grant| {
        if let Permission::Invocation { command, args } = grant
            && std::iter::once(command)
                .chain(args)
                .any(|word| word.contains("${plugin:dir}"))
        {
            return false;
        }
        permits_direct(std::slice::from_ref(grant), &argv[0], &argv[1..], windows)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Json {
        Json::parse(text).unwrap()
    }

    #[test]
    fn argv_requests_need_a_nonempty_program_of_strings() {
        assert_eq!(
            read(&parse(r#"{"argv":["zig","fmt"]}"#), "winc/run").unwrap(),
            ["zig", "fmt"]
        );
        for bad in [
            r#"{"argv":[]}"#,
            r#"{"argv":[""]}"#,
            r#"{"argv":["zig",5]}"#,
            r#"{"argv":"zig"}"#,
            r#"{"argv":["zig","",1]}"#,
        ] {
            assert!(read(&parse(bad), "winc/run").is_err(), "{bad}");
        }
        let many = format!(
            r#"{{"argv":[{}]}}"#,
            (0..=MAX_ARGS)
                .map(|_| "\"a\"")
                .collect::<Vec<_>>()
                .join(",")
        );
        assert!(read(&parse(&many), "winc/run").is_err());
    }

    #[test]
    fn direct_invocations_match_argv_and_ignore_plugin_dir_grants() {
        let words = |items: &[&str]| {
            items
                .iter()
                .map(|word| (*word).to_owned())
                .collect::<Vec<_>>()
        };
        let grants = [Permission::Invocation {
            command: "zig".into(),
            args: vec!["fmt".into()],
        }];
        assert!(permitted(&grants, &words(&["zig", "fmt", "a.zig"]), false));
        assert!(!permitted(&grants, &words(&["zig", "build"]), false));
        assert!(!permitted(&grants, &words(&["cargo", "fmt"]), false));

        // 带 ${plugin:dir} 的启动方式不能当作直接启动授权。
        let plugin_dir = [Permission::Invocation {
            command: "${plugin:dir}/tool".into(),
            args: Vec::new(),
        }];
        assert!(!permitted(
            &plugin_dir,
            &words(&["${plugin:dir}/tool"]),
            false
        ));

        // 只有指定程序的权限按程序名覆盖直接启动；其他权限不授权。
        let program = [Permission::Program("zig".into())];
        assert!(permitted(&program, &words(&["zig", "fmt"]), false));
        assert!(!permitted(&program, &words(&["cargo", "fmt"]), false));
        assert!(!permitted(
            &[Permission::Edit],
            &words(&["zig", "fmt"]),
            false
        ));
    }
}
