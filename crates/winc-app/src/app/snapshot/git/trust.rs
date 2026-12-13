//! 仓库配置信任的测试：询问是否信任的提示框、提示框未能弹出时的再次询问。

use super::*;

/// 在仓库 `root` 的配置中设置凭据助手：`git` 获取、推送时会运行该命令。
fn add_credential_helper(root: &Path) {
    git_in(
        root,
        &[
            "config",
            "credential.helper",
            "store --file=.git/credentials",
        ],
    );
}

/// 回归（#570）：开启「信任所有仓库」后不再询问，获取等会运行仓库配置命令的操作照常进行；
/// 关闭后恢复询问。
#[test]
fn trusting_all_repositories_skips_the_question() {
    use crate::layout::Setting;

    let Some((mut app, root)) = git_app("git-trust-all", false) else {
        return;
    };
    add_credential_helper(&root);
    app.settings_toggle(Setting::GitTrustAllRepositories);
    assert_eq!(app.config.git_trust_all_repositories, Some(true));
    app.tick();
    assert!(app.overlays.alert.is_none());
    let git = app.git.tool.get().unwrap();
    assert!(git.known_untrusted(&root).is_none());
    assert!(git.untrusted(&root).is_none());

    app.settings_toggle(Setting::GitTrustAllRepositories);
    app.tick();
    assert!(git.untrusted(&root).is_some());
    let asked = app
        .overlays
        .alert
        .as_ref()
        .map(|a| a.message.clone())
        .unwrap();
    assert!(asked.contains("git-trust-all"), "{asked}");
    let _ = std::fs::remove_dir_all(&root);
}
