//! 将后台插件命令的结果和后续执行请求，以及凭据线程的结果送到各自的窗口。

use super::*;
use crate::app::plugins::background::PluginCommandFinished;
use crate::app::plugins::secrets::SecretsDone;

impl Winc {
    /// 把凭据线程的结果交给发起读写的窗口。该窗口已关闭时，仍须处理的结果（见
    /// [`SecretsDone::outlives_window`]）交给当前窗口，其余的丢弃。
    pub(super) fn secrets_done(
        &mut self,
        event_loop: &ActiveEventLoop,
        recipient: Recipient,
        done: Box<SecretsDone>,
    ) {
        let to = if done.outlives_window() && self.recipient(recipient).is_none() {
            Recipient::Active
        } else {
            recipient
        };
        if let Some(app) = self.recipient(to) {
            app.user_event(event_loop, UserEvent::PluginSecrets(done));
        }
    }

    pub(super) fn plugin_command_finished(
        &mut self,
        event_loop: &ActiveEventLoop,
        recipient: Recipient,
        mut done: Box<PluginCommandFinished>,
    ) {
        let rerun = done
            .take_save_run()
            .and_then(|key| self.shared.plugin_save_runs.borrow_mut().finished(&key));
        if let Some(app) = self.recipient(recipient) {
            app.user_event(event_loop, UserEvent::PluginCommandFinished(done));
        }
        if let Some(again) = rerun
            && let Some(app) = again.window.and_then(|key| self.by_key(key))
        {
            app.resume_plugin_save_run(again);
        }
    }
}
