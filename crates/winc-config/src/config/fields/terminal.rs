//! 终端设置中按名称列出 shell 的一项。

use super::*;

/// 「名称 → 启动命令」的对象（`terminal.shells`）。命令为空的项略过，记入 `problems`。
pub(super) const SHELLS: Field = Field {
    key: "shells",
    hint: Hint::Object,
    read: |config, value, name, problems| {
        let shells = string_map(value, name, problems).unwrap_or_default();
        config.terminal_shells = (shells.into_iter())
            .map(|(shell, command)| (shell, command.trim().to_owned()))
            .filter(|(shell, command)| {
                let ok = !command.is_empty();
                if !ok {
                    let name = format!("{name}.{shell}");
                    problems.key(shell).push(t!("config-empty", name = name));
                }
                ok
            })
            .collect();
    },
    write: |config| {
        let shells = &config.terminal_shells;
        let pairs =
            (shells.iter()).map(|(shell, command)| (shell.as_str(), Json::String(command.clone())));
        (!shells.is_empty()).then(|| Json::object(pairs))
    },
};
