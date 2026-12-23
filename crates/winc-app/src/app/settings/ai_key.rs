//! Git 页中的「API 密钥」：保存在系统凭据存储中，不写入配置文件。
//!
//! 凭据存储中没有密钥时使用配置文件中的 `ai.apiKey`。在设置页中保存密钥后，配置文件中的明文随之
//! 去掉；写入凭据存储失败时明文保持不变。读写在凭据线程中进行，界面只使用是否已保存的缓存。

use super::*;
use crate::app::plugins::secrets::{
    AppSecret, AppSecretChange, DOTS, SecretState, SecretsDone, note_secret_change,
};
use crate::credentials;

/// 返回请求使用的密钥：系统凭据存储中保存的优先，没有时使用配置文件中的 `configured`。
///
/// 访问系统的凭据存储，可能等待用户解锁钥匙串：应在后台线程调用。
pub(in crate::app) fn effective(configured: Option<String>) -> Option<String> {
    credentials::find_ai_api_key().or(configured)
}

/// 返回密钥 `key` 的显示文本：8 个圆点加末尾 4 个字符；不超过 8 个字符时只显示圆点。
fn masked(key: &str) -> String {
    let count = key.chars().count();
    let shown = if count > 8 { 4 } else { 0 };
    let tail: String = key.chars().skip(count - shown).collect();
    format!("{DOTS}{tail}")
}

impl App {
    /// 返回保存在系统凭据存储中的密钥的状态，不考虑配置文件中的 `ai.apiKey`。
    pub(crate) fn ai_api_key_state(&self) -> SecretState {
        self.plugin_runtime.secrets.app_state(AppSecret::AiApiKey)
    }

    /// 「API 密钥」一项显示的文字：已保存时为固定的圆点，使用配置文件中的密钥时另显示末尾几位，
    /// 都没有时返回 `None`。
    pub(crate) fn ai_api_key_text(&self) -> Option<String> {
        if self.ai_api_key_state() == SecretState::Set {
            return Some(DOTS.to_owned());
        }
        self.config.ai_api_key.as_deref().map(masked)
    }

    /// 「API 密钥」一项为空时显示的提示文字。
    pub(crate) fn ai_api_key_placeholder(&self) -> &'static str {
        let editing = matches!(&self.settings.editing, Some((s, _)) if *s == Setting::AiApiKey);
        match self.ai_api_key_state() {
            SecretState::Unavailable => t!("settings-plugin-secret-unavailable"),
            _ if editing && self.ai_api_key_text().is_some() => DOTS,
            _ => t!("settings-ai-api-key-unset"),
        }
    }

    /// 在凭据线程中查找是否已保存密钥，已经查到时使用缓存。
    pub(in crate::app) fn look_up_ai_api_key(&mut self) {
        let secrets = &mut self.plugin_runtime.secrets;
        if secrets.start_app_lookup(AppSecret::AiApiKey) {
            self.query_ai_api_key();
        }
    }

    /// 在凭据线程中查找是否已保存密钥。
    pub(in crate::app) fn query_ai_api_key(&mut self) {
        self.credential_task(|| {
            let available = credentials::available();
            let stored = available && credentials::has_ai_api_key();
            let change = AppSecretChange::None;
            SecretsDone::app(AppSecret::AiApiKey, available, stored, change)
        });
    }

    /// 提交「API 密钥」的输入：留空（`None`）表示不修改，否则在凭据线程中保存，整体替换原来的值。
    pub(super) fn commit_ai_api_key(&mut self, key: Option<String>) {
        self.settings_cancel_field();
        let Some(key) = key else {
            return;
        };
        let secrets = &mut self.plugin_runtime.secrets;
        secrets.mark_app(AppSecret::AiApiKey, true);
        self.credential_task(move || {
            let saved = credentials::save_ai_api_key(&key);
            note_secret_change();
            let stored = saved || credentials::has_ai_api_key();
            let change = if saved {
                AppSecretChange::Saved
            } else {
                AppSecretChange::Failed
            };
            SecretsDone::app(
                AppSecret::AiApiKey,
                credentials::available(),
                stored,
                change,
            )
        });
        self.ai_api_key_changed();
    }

    /// 清除密钥：在凭据线程中删除已保存的，并去掉配置文件中的 `ai.apiKey`。
    pub(super) fn clear_ai_api_key(&mut self) {
        self.settings_cancel_field();
        let secrets = &mut self.plugin_runtime.secrets;
        secrets.mark_app(AppSecret::AiApiKey, false);
        self.credential_task(|| {
            credentials::forget_ai_api_key();
            note_secret_change();
            let change = AppSecretChange::None;
            SecretsDone::app(AppSecret::AiApiKey, credentials::available(), false, change)
        });
        self.remove_configured_ai_api_key();
        self.ai_api_key_changed();
    }

    /// 凭据线程送回密钥的读写结果之后：保存成功时去掉配置文件中的明文，失败时提示，并更新界面。
    pub(in crate::app) fn ai_api_key_done(&mut self, change: AppSecretChange) {
        match change {
            AppSecretChange::None => {}
            AppSecretChange::Saved => self.remove_configured_ai_api_key(),
            AppSecretChange::Failed => {
                let title = t!("settings-ai-api-key");
                let message = t!("settings-plugin-secret-save-failed", title = title);
                self.notify(NoticeKind::Error, message);
            }
        }
        self.ai_api_key_changed();
    }

    /// 去掉配置文件中的 `ai.apiKey`；没有这一项时不写文件。
    fn remove_configured_ai_api_key(&mut self) {
        if self.config.ai_api_key.take().is_some() {
            self.save_config();
        }
    }

    /// 密钥的状态变化后，更新「清除」链接和界面。
    fn ai_api_key_changed(&mut self) {
        if self.settings.open {
            self.refresh_changed_settings();
            self.settings.cache = None;
            self.settings.scroll_base = None;
        }
        self.request_redraw();
    }
}
