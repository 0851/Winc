//! 由已关联的语言服务器格式化或全文修复（`source.fixAll`）文档。
//!
//! 仅在未配置外部命令、也无代码插件格式化该语言时使用。请求、超时与结果应用接入统一的
//! [`Running`] 队列，手动调用与保存时自动执行共用同一套状态机。

use winc_core::Indent;
use winc_lsp::{
    Capabilities, CodeAction, Formatting, InteractiveRequest, InteractiveResponse,
    PositionEncoding, Range, Request, RequestError, Response, SyncKind, WorkspaceEdit,
};

use super::*;
use crate::app::lsp::ServerKey;
use crate::app::lsp::actions::actions_request;
use crate::app::lsp::edits::changes;
use crate::app::lsp::features::LspTaskStep;

/// 等待语言服务器应答的格式化或全文修复请求。
pub(super) struct LspCall {
    /// 任务在 `FormatState` 与 `Feature::FormatTask` 之间的唯一标识。
    pub(super) token: u64,
    /// 当前负责该请求的服务器显示名（用于状态栏与超时提示）。
    pub(super) tool: String,
    /// 应答的时限：保存时为 [`SAVE_TIMEOUT`]，手动触发为 [`TIMEOUT`]。
    pub(super) timeout: Duration,
}

impl App {
    /// 在未配置外部工具时，尝试把文档 `id`（原快照为 `sent`）的 `task`（格式化或修复）交给已就绪
    /// 且声明了对应能力的语言服务器处理；返回 `true` 表示已入队并发出请求，`false` 表示无可用服务
    /// 器、应回退到外部工具计划。
    pub(super) fn start_lsp_task(
        &mut self,
        task: Task,
        id: DocumentId,
        sent: Rope,
        save: bool,
        selection: bool,
    ) -> bool {
        let Some(doc) = self.editor.document(id) else {
            return false;
        };
        if !doc.lsp_attached() || doc.in_provisional() || (task == Task::Fix && selection) {
            return false;
        }
        // 不接收增量同步（`SyncKind::None`）的服务器仅知晓磁盘内容，存在未保存修改时不得接管，
        // 避免用旧磁盘内容的编辑覆盖用户尚未落盘的修改。
        let dirty = doc.is_dirty();
        let supported = move |caps: &Capabilities| {
            (caps.sync.change != SyncKind::None || !dirty)
                && match task {
                    Task::Format if selection => caps.interactive.range_formatting,
                    Task::Format => caps.interactive.formatting,
                    Task::Fix => caps.interactive.fix_all,
                }
        };
        let Some(tool) = self.lsp_find_in(id, |key, caps| supported(caps).then(|| key.name()))
        else {
            return false;
        };

        self.format.next_lsp_token += 1;
        let token = self.format.next_lsp_token;
        let sent_ok = match task {
            Task::Format => {
                let tab_size = self.editor.tab_width;
                self.request_lsp_format_task(id, token, LspTaskStep::Format, move |doc, caps| {
                    supported(caps).then_some(())?;
                    let rope = doc.text().rope()?;
                    let range = if selection {
                        Some(Range {
                            start: caps.encoding.position(rope, doc.selection.from())?,
                            end: caps.encoding.position(rope, doc.selection.to())?,
                        })
                    } else {
                        None
                    };
                    let options = Formatting {
                        range,
                        tab_size: doc.indent_size(tab_size),
                        insert_spaces: matches!(doc.indent(), Indent::Spaces(_)),
                    };
                    Some(Request::Interactive(InteractiveRequest::Format(options)))
                })
            }
            Task::Fix => {
                self.request_lsp_format_task(id, token, LspTaskStep::FixAll, move |doc, caps| {
                    supported(caps).then_some(())?;
                    let rope = doc.text().rope()?;
                    actions_request(doc, caps, 0..rope.len_chars(), Some("source.fixAll"), save)
                })
            }
        };
        if !sent_ok {
            return false;
        }

        let timeout = if save { SAVE_TIMEOUT } else { TIMEOUT };
        self.format.running.push(Running {
            id,
            task,
            source: RunningSource::Rope(sent),
            save,
            partial: selection,
            started: Instant::now(),
            shown: false,
            cancel: Cancel::default(),
            call: None,
            lsp: Some(LspCall {
                token,
                tool,
                timeout,
            }),
        });
        true
    }

    /// 处理语言服务器对格式化或全文修复任务 `token` 的应答。
    pub(in crate::app) fn lsp_format_task_answered(
        &mut self,
        key: ServerKey,
        token: u64,
        step: LspTaskStep,
        encoding: PositionEncoding,
        result: Result<Response, RequestError>,
    ) {
        let Some(at) = (self.format.running.iter())
            .position(|r| r.lsp.as_ref().is_some_and(|c| c.token == token))
        else {
            return;
        };
        let tool = key.name();
        if let Some(call) = self.format.running[at].lsp.as_mut() {
            call.tool.clone_from(&tool);
        }
        let id = self.format.running[at].id;
        let task = self.format.running[at].task;
        let save = self.format.running[at].save;
        let timeout_secs = self.format.running[at]
            .lsp
            .as_ref()
            .map_or(SAVE_TIMEOUT.as_secs(), |c| c.timeout.as_secs());
        let RunningSource::Rope(sent) = &self.format.running[at].source else {
            return;
        };
        let sent = sent.clone();

        match (step, result) {
            (
                LspTaskStep::Format,
                Ok(Response::Interactive(InteractiveResponse::Format(edits))),
            ) => {
                self.format.running[at].lsp = None;
                let line_ending = self
                    .editor
                    .document(id)
                    .map_or(LineEnding::Lf, |d| d.line_ending);
                let outcome = match changes(&sent, encoding, line_ending, edits) {
                    Some(changes) => Ok(FormatOutput::Rope(formatted_from_changes(changes, tool))),
                    None => Err(lsp_task_failed(Task::Format)),
                };
                self.formatting_done(id, outcome);
            }
            (
                LspTaskStep::FixAll,
                Ok(Response::Interactive(InteractiveResponse::Actions(actions))),
            ) => {
                let can_resolve = self
                    .lsp_server_caps(&key)
                    .is_some_and(|caps| caps.interactive.resolve_action);
                let Some(action) = pick_fix_all_action(actions, can_resolve) else {
                    self.format.running[at].lsp = None;
                    let clean = Formatted {
                        changes: Vec::new(),
                        lines: 0,
                        tool,
                    };
                    self.formatting_done(id, Ok(FormatOutput::Rope(clean)));
                    return;
                };
                if action.needs_resolve() {
                    let unchanged = self
                        .editor
                        .document(id)
                        .and_then(|d| d.text().rope())
                        .is_some_and(|r| *r == sent);
                    if unchanged
                        && self.request_lsp_format_task_to(
                            id,
                            key.clone(),
                            token,
                            LspTaskStep::ResolveFixAll,
                            move |_, caps| {
                                caps.interactive.resolve_action.then(|| {
                                    Request::Interactive(InteractiveRequest::ResolveAction(
                                        Box::new(action.clone()),
                                    ))
                                })
                            },
                        )
                    {
                        return;
                    }
                    self.format.running[at].lsp = None;
                    let outcome = if !unchanged {
                        // 查询期间文档已被编辑：交由 `formatting_done` 统一判定版本变化。
                        Ok(FormatOutput::Rope(Formatted {
                            changes: Vec::new(),
                            lines: 0,
                            tool,
                        }))
                    } else {
                        Err(lsp_task_failed(Task::Fix))
                    };
                    self.formatting_done(id, outcome);
                    return;
                }
                self.apply_lsp_fix_edit(at, &key, encoding, &sent, action.edit);
            }
            (
                LspTaskStep::ResolveFixAll,
                Ok(Response::Interactive(InteractiveResponse::ResolvedAction(action))),
            ) => {
                self.apply_lsp_fix_edit(at, &key, encoding, &sent, action.edit);
            }
            (_, Err(RequestError::Closed)) if save => {
                self.format.running[at].lsp = None;
                self.formatting_done(id, Err(FormatError::Cancelled));
            }
            (_, Err(error)) => {
                self.format.running[at].lsp = None;
                let err = match error {
                    RequestError::Timeout => FormatError::Failed(t!(
                        "format-timeout",
                        tool = tool.as_str(),
                        count = timeout_secs
                    )),
                    RequestError::Server(err) if !err.message.trim().is_empty() => {
                        FormatError::Failed(err.message)
                    }
                    _ => lsp_task_failed(task),
                };
                self.formatting_done(id, Err(err));
            }
            _ => {
                self.format.running[at].lsp = None;
                self.formatting_done(id, Err(lsp_task_failed(task)));
            }
        }
    }

    /// 提取并应用 `source.fixAll`（直接返回或延迟解析后）的编辑结果。
    fn apply_lsp_fix_edit(
        &mut self,
        at: usize,
        key: &ServerKey,
        encoding: PositionEncoding,
        sent: &Rope,
        edit: Option<WorkspaceEdit>,
    ) {
        let id = self.format.running[at].id;
        let tool = key.name();
        self.format.running[at].lsp = None;
        let outcome = match self.extract_fix_changes(id, key, encoding, sent, edit) {
            Some(changes) => Ok(FormatOutput::Rope(formatted_from_changes(changes, tool))),
            None => Err(lsp_task_failed(Task::Fix)),
        };
        self.formatting_done(id, outcome);
    }

    /// 从 `source.fixAll` 返回的 `WorkspaceEdit` 中提取作用于文档 `id` 原快照 `sent` 的修改；
    /// 涉及文件重命名/删除、其他文件或落后于已同步版本的编辑时拒绝。
    fn extract_fix_changes(
        &self,
        id: DocumentId,
        key: &ServerKey,
        encoding: PositionEncoding,
        sent: &Rope,
        edit: Option<WorkspaceEdit>,
    ) -> Option<Vec<Change>> {
        let Some(edit) = edit else {
            return Some(Vec::new());
        };
        let doc = self.editor.document(id)?;
        // 请求在途期间用户已修改或重载了文档：交回空修改，由 `apply_formatted` 统一按并发修改收尾，
        // 避免误报「无法应用语言服务器的修改」。
        if doc.text().rope() != Some(sent) {
            return Some(Vec::new());
        }
        if edit.resource_operations {
            return None;
        }
        if edit.documents.is_empty() {
            return Some(Vec::new());
        }
        if !edit
            .documents
            .iter()
            .all(|item| self.lsp_edit_targets_doc(key, id, &item.uri, item.version))
        {
            return None;
        }
        let line_ending = doc.line_ending;
        if edit.documents.len() == 1 {
            let only = edit.documents.into_iter().next()?;
            return changes(sent, encoding, line_ending, only.edits);
        }
        let mut scratch = sent.clone();
        for item in edit.documents {
            let step = changes(&scratch, encoding, line_ending, item.edits)?;
            for change in step {
                let end = change.start + change.removed.chars().count();
                scratch.remove(change.start..end);
                if !change.inserted.is_empty() {
                    scratch.insert(change.start, &change.inserted);
                }
            }
        }
        let (old, new) = (sent.to_string(), scratch.to_string());
        Some(if old == new {
            Vec::new()
        } else {
            winc_core::diff::line_changes(&old, &new)
        })
    }

    /// 取消仍在等待语言服务器应答的格式化/修复请求。
    pub(super) fn cancel_lsp_call(&mut self, call: Option<LspCall>) {
        if let Some(call) = call {
            let _ = self.lsp_format_task_cancel(call.token);
        }
    }

    /// 检查等待语言服务器的格式化/修复请求是否超时或已脱离会话，返回下一个时限。
    pub(super) fn lsp_calls_tick(&mut self, now: Instant) -> Option<Instant> {
        let mut next: Option<Instant> = None;
        let mut expired = Vec::new();
        let mut orphaned = Vec::new();
        let waiting_tokens: Vec<u64> = self
            .format
            .running
            .iter()
            .filter_map(|r| r.lsp.as_ref().map(|c| c.token))
            .filter(|&token| self.lsp_format_task_waiting(token))
            .collect();

        for running in &mut self.format.running {
            let Some(call) = running.lsp.as_ref() else {
                continue;
            };
            if !waiting_tokens.contains(&call.token) {
                orphaned.extend(
                    running
                        .lsp
                        .take()
                        .map(|_| (running.id, running.task, running.save)),
                );
                continue;
            }
            let at = running.started + call.timeout;
            if now >= at {
                expired.extend(running.lsp.take().map(|c| (running.id, c)));
            } else {
                next = Some(next.map_or(at, |n| n.min(at)));
            }
        }

        for (id, task, save) in orphaned {
            let err = if save {
                FormatError::Cancelled
            } else {
                lsp_task_failed(task)
            };
            self.formatting_done(id, Err(err));
        }
        for (id, mut call) in expired {
            if let Some(key) = self.lsp_format_task_cancel(call.token) {
                call.tool = key.name();
            }
            let count = call.timeout.as_secs();
            let error = t!("format-timeout", tool = call.tool.as_str(), count = count);
            self.formatting_done(id, Err(FormatError::Failed(error)));
        }
        next
    }
}

/// 返回语言服务器执行 `task` 失败时的统一错误。
fn lsp_task_failed(task: Task) -> FormatError {
    let message = match task {
        Task::Format => t!("lsp-format-failed"),
        Task::Fix => t!("lsp-edit-failed"),
    };
    FormatError::Failed(message.to_owned())
}

/// 从服务器返回的候选列表中挑选一条适用的 `source.fixAll` 操作：优先取总括的 `source.fixAll`，
/// 其次取第一条带编辑或支持延迟解析的 `source.fixAll.*` 子类别操作。
fn pick_fix_all_action(mut actions: Vec<CodeAction>, can_resolve: bool) -> Option<CodeAction> {
    let idx = actions
        .iter()
        .position(|a| a.is_fix_all(can_resolve) && a.kind.as_deref() == Some("source.fixAll"))
        .or_else(|| actions.iter().position(|a| a.is_fix_all(can_resolve)))?;
    Some(actions.swap_remove(idx))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn action(kind: &str, edit: bool) -> CodeAction {
        let mut action = CodeAction::default();
        action.kind = Some(kind.to_owned());
        action.edit = edit.then(|| WorkspaceEdit {
            documents: Vec::new(),
            resource_operations: false,
        });
        action
    }

    #[test]
    fn fix_all_prefers_the_general_action_over_subtypes() {
        let general = action("source.fixAll", true);
        let subtype = action("source.fixAll.eslint", true);
        let picked = pick_fix_all_action(
            vec![subtype, general.clone(), action("quickfix", true)],
            false,
        )
        .unwrap();
        assert_eq!(picked, general);
    }

    #[test]
    fn fix_all_falls_back_to_a_subtype_with_edits() {
        let subtype = action("source.fixAll.ruff", true);
        let picked =
            pick_fix_all_action(vec![action("quickfix", true), subtype.clone()], false).unwrap();
        assert_eq!(picked, subtype);
    }

    #[test]
    fn fix_all_ignores_disabled_actions_without_edits() {
        let mut disabled = action("source.fixAll", true);
        disabled.disabled = Some("server busy".to_owned());
        let without_edit = action("source.fixAll", false);
        let other = action("refactor", true);
        assert!(pick_fix_all_action(vec![disabled, without_edit, other], false).is_none());
    }
}
