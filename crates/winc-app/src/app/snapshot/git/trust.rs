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
    use winc_layout::Setting;

    let Some((mut app, root)) = git_app("git-trust-all", false) else {
        return;
    };
    add_credential_helper(&root);
    app.settings_toggle(Setting::GitTrustAllRepositories);
    assert_eq!(app.config.git_trust_all_repositories, Some(true));
    app.tick();
    assert!(
        app.overlays.alert.is_none(),
        "{:?}",
        app.overlays.alert.as_ref().map(|a| (&a.message, &a.detail))
    );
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

/// 信任弹窗展示完整仓库路径；设置页可逐条撤销或清空已信任仓库，撤销后立即恢复不可信状态。
#[test]
fn trust_prompt_shows_full_path_and_settings_revokes_and_clears() {
    let Some((mut app, root)) = git_app("git-trust-revoke", false) else {
        return;
    };
    add_credential_helper(&root);
    app.git_refresh();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        app.poll_git();
        if app
            .git
            .tool
            .get()
            .and_then(|git| git.known_untrusted(&root))
            .is_some()
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let git = app.git.tool.get().unwrap();
    let risks = git
        .untrusted(&root)
        .expect("should detect credential helper");
    app.review_git_trust(&root);

    let detail = app
        .overlays
        .alert
        .as_ref()
        .map(|a| a.detail.clone())
        .expect("trust alert should open");
    assert!(
        detail.contains(&root.display().to_string()),
        "弹窗详情应包含完整仓库路径：{detail}"
    );

    // 授予信任后同步出现在设置页的已信任仓库列表中。
    app.answer_git_trust(&root, risks.fingerprint, true);
    assert_eq!(app.state.trusted_repos().len(), 1);
    assert_eq!(app.settings.listed.git_trusted_repos.len(), 1);
    assert!(git.untrusted(&root).is_none());

    // 单条撤销后立即恢复不可信。
    app.untrust_git_repo(0);
    assert!(app.state.trusted_repos().is_empty());
    assert!(app.settings.listed.git_trusted_repos.is_empty());
    assert!(git.untrusted(&root).is_some());

    // 多个仓库信任后可一键全部清除。
    let other = root.join("other-repo");
    app.answer_git_trust(&root, risks.fingerprint, true);
    app.answer_git_trust(&other, 42, true);
    assert_eq!(app.settings.listed.git_trusted_repos.len(), 2);
    app.clear_trusted_git_repos();
    assert!(app.state.trusted_repos().is_empty());
    assert!(app.settings.listed.git_trusted_repos.is_empty());
    assert!(git.untrusted(&root).is_some());

    let _ = std::fs::remove_dir_all(&root);
}

/// 在 `root` 旁另建一个设置了凭据助手的仓库，作为多根工作区里不是当前仓库的其他仓库。
fn other_repository(root: &Path, name: &str) -> PathBuf {
    let other = root.parent().unwrap_or(root).join(format!(
        "{}-{name}",
        root.file_name().unwrap().to_string_lossy()
    ));
    let _ = std::fs::remove_dir_all(&other);
    std::fs::create_dir_all(&other).unwrap();
    git_in(&other, &["init", "--quiet"]);
    add_credential_helper(&other);
    other
}

/// 回归：多根工作区里，其他仓库（不是当前仓库）同样使用状态里保存的信任。此前保存的信任只恢复给
/// 当前仓库，信任过的其他仓库暂存时仍以「请先信任此仓库」被拒绝。
#[test]
fn saved_trust_applies_to_other_repositories() {
    let Some((mut app, root)) = git_app("git-trust-others", false) else {
        return;
    };
    let other = other_repository(&root, "other");
    let git = app.git.tool.get().unwrap();
    let fingerprint = git.inspect(&other).unwrap().fingerprint;
    // 此前打开过该仓库并信任了它的配置。
    app.state.trust_repo(&other, fingerprint);
    assert!(git.known_untrusted(&other).is_some());

    app.check_git_trust();
    assert!(
        git.known_untrusted(&other).is_none() && git.untrusted(&other).is_none(),
        "保存过的信任应同样作用于其他仓库"
    );

    // 配置变化后指纹不同：重新检查（读取状态时会做）后其他仓库同样回到未信任，等待重新确认。
    git_in(
        &other,
        &["config", "credential.helper", "store --file=.git/other"],
    );
    git.inspect(&other).unwrap();
    assert!(git.untrusted(&other).is_some());

    let _ = std::fs::remove_dir_all(&other);
    let _ = std::fs::remove_dir_all(&root);
}

/// 回归：在其他仓库暂存被拒绝时，失败提示带「信任此仓库…」，可以在提示上信任该仓库；与配置无关的
/// 失败不带。
#[test]
fn refused_staging_in_other_repository_offers_trust() {
    let Some((mut app, root)) = git_app("git-trust-other-notice", false) else {
        return;
    };
    let other = other_repository(&root, "notice");
    assert!(app.git.tool.get().unwrap().untrusted(&other).is_some());

    app.other_staging_finished(Err("refused".to_owned()), &other);
    assert_eq!(
        app.notices.action(),
        Some(&crate::app::NoticeAction::TrustGitRepository(other.clone()))
    );

    app.notices.clear();
    app.other_staging_finished(Err("refused".to_owned()), &root);
    assert_eq!(app.notices.action(), None);

    let _ = std::fs::remove_dir_all(&other);
    let _ = std::fs::remove_dir_all(&root);
}
