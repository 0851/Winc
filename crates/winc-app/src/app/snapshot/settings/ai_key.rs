//! Git 页中的「API 密钥」：保存到系统凭据存储，兼容配置文件中的 `ai.apiKey`。

use super::*;
use crate::app::plugins::secrets::{AppSecretChange, DOTS, SecretsDone};
use crate::app::settings::ai_key::effective;
use crate::credentials::{self, AppSecret};

/// 配置文件中的密钥在保存新密钥之前一直有效，写入凭据存储失败时保留；保存成功后从配置文件中
/// 去掉，其他设置不变。留空提交不改变密钥，「清除」同时删除两处的密钥。
#[test]
fn saving_the_api_key_moves_it_out_of_the_config_file() {
    let dir = search_folder("settings-ai-api-key");
    let path = dir.join("config.json");
    std::fs::write(&path, r#"{"ai":{"apiKey":"sk-legacy-0123","model":"m"}}"#).unwrap();
    let mut app = app_with(&dir, false);
    app.config = Config::load_from(&path).0;
    app.store.saved_config = app.config.clone();
    app.store.config_path = Some(path.clone());
    credentials::forget_app_secret(AppSecret::AiApiKey);
    let configured = |app: &App| effective(app.config.ai_api_key.clone());
    let row = Setting::AiApiKey;

    app.open_settings();
    app.settings_show_page(SettingsPage::Git);
    assert_eq!(configured(&app).as_deref(), Some("sk-legacy-0123"));
    assert_eq!(app.ai_api_key_text(), Some(format!("{DOTS}0123")));
    assert!(app.settings.changed.contains(&row));

    let failed = SecretsDone::app(AppSecret::AiApiKey, true, false, AppSecretChange::Failed);
    app.receive_plugin_secrets(failed);
    assert_eq!(app.notices.kind(), Some(NoticeKind::Error));
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("sk-legacy-0123"));

    app.settings_start_editing(row);
    app.edit_field(|field| field.insert("sk-stored-4567"));
    app.settings_commit_field();
    assert_eq!(configured(&app).as_deref(), Some("sk-stored-4567"));
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(!text.contains("sk-"), "{text}");
    assert_eq!(Config::load_from(&path).0.ai_model.as_deref(), Some("m"));
    assert_eq!(app.ai_api_key_text().as_deref(), Some(DOTS));
    shoot_if_asked(&mut app, "settings-ai-api-key");

    app.settings_start_editing(row);
    app.settings_commit_field();
    assert_eq!(configured(&app).as_deref(), Some("sk-stored-4567"));

    // 之后又写进配置文件的密钥不覆盖已保存的，清除时一并去掉。
    app.config.ai_api_key = Some("sk-again-8901".into());
    app.save_config();
    assert_eq!(configured(&app).as_deref(), Some("sk-stored-4567"));
    app.settings_reset(row);
    assert_eq!(configured(&app), None);
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(!text.contains("sk-"), "{text}");
    assert_eq!(app.ai_api_key_text(), None);
    assert!(!app.settings.changed.contains(&row));
    delete_for_test(&dir).unwrap();
}
