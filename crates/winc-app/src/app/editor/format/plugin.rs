//! 由代码插件的主进程格式化文档：按需启动进程，发出请求，等待应答并按时限结束。

use super::*;

use crate::app::plugins::code::format::FormatAsk;

/// 交给代码插件主进程的格式化请求。
pub(super) struct PluginCall {
    /// 插件标识。
    plugin: String,
    /// 已发出时为进程的启动序号与请求序号，等待进程就绪时为 `None`。
    call: Option<(u64, u64)>,
    /// 应答的时限，从任务开始时算起，包括启动进程的时间。
    timeout: Duration,
}

impl App {
    /// 执行 `task` 时使用的代码插件：格式化时为格式化该语言的插件，修复时为 `None`。
    ///
    /// 只在项目和用户都没有为语言 `language` 设置命令时使用，由调用方检查。
    pub(super) fn plugin_formatter(&self, task: Task, language: &str) -> Option<&str> {
        (task == Task::Format)
            .then(|| self.code_formatter(language))
            .flatten()
    }

    /// 请代码插件 `plugin` 的主进程格式化文档 `id`，进程没有在运行时先启动它。`save` 为真时完成
    /// 后继续保存，`selection` 为真时只格式化文档的选区。
    ///
    /// # Errors
    ///
    /// 文档不可格式化，或插件不可用、近期意外退出过多而不再启动时返回 [`FormatError`]。
    pub(super) fn start_plugin_format(
        &mut self,
        plugin: String,
        id: DocumentId,
        save: bool,
        selection: bool,
    ) -> Result<(), FormatError> {
        let doc = self.editor.document(id).ok_or(FormatError::Cancelled)?;
        let sent = doc.format_source().map_err(FormatError::Unavailable)?;
        if !self.code_format_reaches(&plugin, id) {
            let name = self.plugin_display_name(&plugin);
            return Err(FormatError::Failed(t!(
                "format-plugin-no-access",
                name = name
            )));
        }
        self.code_activate(&plugin, false)
            .map_err(FormatError::Unavailable)?;
        let timeout = if save { SAVE_TIMEOUT } else { TIMEOUT };
        self.format.running.push(Running {
            id,
            task: Task::Format,
            source: RunningSource::Rope(sent),
            save,
            partial: selection,
            started: Instant::now(),
            shown: false,
            cancel: Cancel::default(),
            call: Some(PluginCall {
                plugin,
                call: None,
                timeout,
            }),
        });
        self.send_plugin_call(id);
        Ok(())
    }

    /// 插件进程在运行并持有文档 `id` 的当前版本时发出等待中的格式化请求，以此时的全文为准。
    /// 进程已停止时以 [`FormatError::Unavailable`] 结束。
    fn send_plugin_call(&mut self, id: DocumentId) {
        let Some(running) = self.format.running.iter().find(|r| r.id == id) else {
            return;
        };
        let partial = running.partial;
        let waiting = (running.call.as_ref()).filter(|call| call.call.is_none());
        let Some(plugin) = waiting.map(|call| call.plugin.clone()) else {
            return;
        };
        if !self.code_format_alive(&plugin) {
            let name = self.plugin_display_name(&plugin);
            let message = t!("format-plugin-not-ready", name = name);
            return self.formatting_done(id, Err(FormatError::Unavailable(message)));
        }
        let Some(doc) = self.editor.document(id) else {
            return;
        };
        let sent = match doc.format_source() {
            Ok(sent) => sent,
            Err(reason) => return self.formatting_done(id, Err(FormatError::Unavailable(reason))),
        };
        let ask = FormatAsk {
            document: id,
            revision: doc.revision,
            text: &sent,
            language: doc.highlighter.language().id,
            range: partial.then(|| doc.selection.from()..doc.selection.to()),
            tab_size: doc.indent_size(self.editor.tab_width),
            insert_spaces: matches!(doc.indent(), winc_core::Indent::Spaces(_)),
        };
        let Some(call) = self.code_format_ask(&plugin, &ask) else {
            return;
        };
        if let Some(running) = self.format.running.iter_mut().find(|r| r.id == id) {
            running.source = RunningSource::Rope(sent);
            if let Some(waiting) = &mut running.call {
                waiting.call = Some(call);
            }
        }
    }

    /// 插件 `plugin` 的请求 `call` 是等待中的格式化请求时，不再计时，返回文档和请求时的全文。
    pub(in crate::app) fn format_waiting(
        &mut self,
        plugin: &str,
        call: (u64, u64),
    ) -> Option<(DocumentId, Rope)> {
        let running = (self.format.running.iter_mut()).find(|r| {
            (r.call.as_ref()).is_some_and(|each| each.plugin == plugin && each.call == Some(call))
        })?;
        running.call = None;
        match &running.source {
            RunningSource::Rope(sent) => Some((running.id, sent.clone())),
            RunningSource::Large { .. } => None,
        }
    }

    /// 交回插件对文档 `id` 的格式化结果 `result`，由 [`App::poll_formatting`] 处理。
    pub(in crate::app) fn format_answered(
        &mut self,
        id: DocumentId,
        result: Result<Formatted, FormatError>,
    ) {
        if self
            .format
            .sender
            .send((id, result.map(FormatOutput::Rope)))
            .is_ok()
            && let Some(proxy) = &self.link.proxy
        {
            let _ = proxy.send_event(UserEvent::Formatted);
        }
    }

    /// 通知插件取消已发出、仍在等待应答的请求 `call`。
    pub(super) fn cancel_plugin_call(&mut self, call: Option<PluginCall>) {
        if let Some(PluginCall {
            plugin,
            call: Some(call),
            ..
        }) = call
        {
            self.code_completion_cancel(&plugin, call);
        }
    }

    /// 发出进程已就绪的插件请求，结束超过时限仍未应答的请求并通知插件取消，返回下一个时限。
    pub(super) fn plugin_calls_tick(&mut self, now: Instant) -> Option<Instant> {
        let waiting: Vec<DocumentId> = (self.format.running.iter())
            .filter(|r| (r.call.as_ref()).is_some_and(|call| call.call.is_none()))
            .map(|r| r.id)
            .collect();
        for id in waiting {
            self.send_plugin_call(id);
        }
        let mut next: Option<Instant> = None;
        let mut expired = Vec::new();
        for running in &mut self.format.running {
            let Some(at) = (running.call.as_ref()).map(|call| running.started + call.timeout)
            else {
                continue;
            };
            if now >= at {
                expired.extend(running.call.take().map(|call| (running.id, call)));
            } else {
                next = Some(next.map_or(at, |n| n.min(at)));
            }
        }
        for (id, call) in expired {
            let tool = self.plugin_display_name(&call.plugin);
            let count = call.timeout.as_secs();
            let error = t!("format-timeout", tool = tool.as_str(), count = count);
            self.code_format_log(&call.plugin, &error);
            self.cancel_plugin_call(Some(call));
            self.formatting_done(id, Err(FormatError::Failed(error)));
        }
        next
    }
}
