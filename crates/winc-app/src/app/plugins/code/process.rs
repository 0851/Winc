//! 进程的启动、消息的收发、意外退出与空闲回收。

use std::path::Path;

use winc_lsp::{Ended, Incoming, Launch};

use super::messages::{self, Inbound, Parsed, Reason, Request};
use super::place::{self, FileRef};
use super::{targets, *};
use crate::app::plugins::logs::stamped;
use crate::app::plugins::pages::PluginPage;

/// 核对编辑权限时各自检查的页面数与文档数上限。
pub(super) const MAX_TABS: usize = 1024;

/// 协议版本。
const PROTOCOL: f64 = 1.0;

/// 返回各值都是字符串的参数对象。
pub(super) fn params<const N: usize>(pairs: [(&str, &str); N]) -> Json {
    Json::object(pairs.map(|(key, value)| (key, Json::String(value.to_owned()))))
}

#[cfg(test)]
mod tests;

/// 后台启动进程的结果。
pub(crate) struct CodeStarted {
    plugin: String,
    /// 发起启动时的序号。
    generation: u64,
}

impl std::fmt::Debug for CodeStarted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CodeStarted")
            .field("plugin", &self.plugin)
            .finish_non_exhaustive()
    }
}

/// 展开 `word` 中的 `${plugin:dir}`。命令先拆成词再代入，插件目录含空格时仍是一个参数。
fn expand(word: &str, folder: &Path) -> String {
    word.replace("${plugin:dir}", &folder.to_string_lossy())
}

/// 返回程序 `program` 的路径：写成路径的原样使用，其余在用户 shell 的 `PATH` 中查找。
pub(super) fn program_path(
    shell: &winc_editor::shell::Shell,
    program: &str,
) -> Result<PathBuf, String> {
    #[cfg(windows)]
    let name = winc_config::plugin::windows_program(program);
    #[cfg(windows)]
    let program = name.as_ref();
    let names_path = program.contains('/') || (cfg!(windows) && program.contains(['\\', ':']));
    if names_path {
        return Ok(PathBuf::from(program));
    }
    let found = if cfg!(windows) {
        shell.find_exact(program)
    } else {
        shell.find(program)
    };
    found.ok_or_else(|| t!("settings-plugin-code-program-missing", program = program))
}

/// 按 `launch` 启动进程，`wake` 在有消息到达时调用。要等待用户 shell 的环境，在后台线程调用。
fn launch_process(
    shell: &winc_editor::shell::Shell,
    launch: &CodeLaunch,
    cancelled: impl Fn() -> bool,
    wake: impl Fn() + Send + Sync + 'static,
) -> Result<Peer<Parsed>, String> {
    let (program, args) = (launch.words.split_first())
        .ok_or_else(|| t!("settings-plugin-code-program-missing", program = ""))?;
    let path = program_path(shell, &expand(program, &launch.folder))?;
    let mut command = shell.command(&path);
    command
        .args(args.iter().map(|arg| expand(arg, &launch.folder)))
        .current_dir(&launch.folder);
    if cancelled() {
        return Err(String::new());
    }
    Peer::start_with(
        Launch::Command(command),
        messages::MAX_MESSAGE,
        messages::decode,
        wake,
    )
    .map_err(|error| error.to_string())
}

/// 返回标准错误末尾的最后一行有内容的文字，过长时截短。
fn last_line(tail: &str) -> String {
    let line = (tail.lines().rev())
        .map(str::trim)
        .find(|line| !line.is_empty());
    line.map_or_else(String::new, |line| match line.char_indices().nth(200) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line.to_owned(),
    })
}

impl Process {
    /// 按序恢复页面后再投递启动期间的操作。写入队列暂满时保留当前位置。
    fn flush_startup(
        &mut self,
        pages: &super::super::pages::PluginPages,
        now: Instant,
    ) -> Option<Instant> {
        for _ in 0..BATCH {
            let body = if let Some(&id) = self.reopen.front() {
                let Some(page) = pages.get(id).filter(|page| !page.detached()) else {
                    self.reopen.pop_front();
                    continue;
                };
                messages::notification("winc/pageOpened", targets::opened_params(page))
            } else {
                self.queue.front()?.clone()
            };
            let bytes = body.len();
            if !self.enqueue(bytes, now, move || body) {
                let since = *self.stalled.get_or_insert(now);
                if now.saturating_duration_since(since) >= EXIT_GRACE {
                    self.phase = Phase::Failed;
                    return None;
                }
                return Some(now + documents::RETRY);
            }
            self.stalled = None;
            if self.reopen.pop_front().is_none() {
                self.queue.pop_front();
                self.queued_bytes -= bytes;
            }
        }
        Some(now)
    }
}

impl App {
    /// 确保插件 `plugin` 的进程在运行：没有时在后台启动，返回是否新启动了进程。
    ///
    /// 新启动时插件已打开的页面回到启动中的状态，并依次排入 `winc/pageOpened`。`force` 为真时
    /// 不理会近期意外退出的次数，用于用户明确要求重新启动。
    ///
    /// # Errors
    ///
    /// 插件不可用，或近期意外退出过多而不再自动启动时返回说明。
    pub(in crate::app) fn code_activate(
        &mut self,
        plugin: &str,
        force: bool,
    ) -> Result<bool, String> {
        let name = self.plugin_display_name(plugin);
        let unavailable = || t!("settings-plugin-code-unavailable", name = name.as_str());
        let launch = (self.contributions())
            .and_then(|all| all.code.get(plugin))
            .map(|code| code.launch.clone())
            .ok_or_else(unavailable)?;
        let proxy = self.link.proxy.clone().ok_or_else(unavailable)?;
        let shell = self.format.formatter.shell().clone();
        let now = Instant::now();
        let plugins = self.plugins.as_mut().ok_or_else(unavailable)?;
        if let Some(process) = plugins.code.running.get_mut(plugin) {
            if matches!(process.phase, Phase::Starting | Phase::Running) {
                process.activity = now;
                return Ok(false);
            }
            self.code_log(plugin, &stamped(t!("plugin-log-stopped")));
            self.code_remove(plugin, false);
        }
        let plugins = self.plugins.as_mut().ok_or_else(unavailable)?;
        let crashes = &mut plugins.code.crashes;
        if force {
            crashes.retain(|(id, _)| id != plugin);
        } else if crashes
            .iter()
            .filter(|(id, at)| id == plugin && now.saturating_duration_since(*at) < EXIT_WINDOW)
            .count()
            >= EXIT_LIMIT
        {
            return Err(t!("settings-plugin-code-loop", name = name));
        }
        let generation = self.plugin_command_runs.running.next_run();
        let command = launch.words.join(" ");
        let pending = Arc::new(std::sync::OnceLock::new());
        let weak = Arc::downgrade(&pending);
        let mut process = Process::new(now);
        process.generation = generation;
        process.launch = Some(pending);
        process.command.clone_from(&command);
        let mut retitled = std::collections::BTreeSet::new();
        for page in plugins.pages.of_plugin_mut(plugin) {
            self.preview.pages.forget(page.doc);
            page.state = PageState::Starting;
            retitled.insert(page.page.clone());
            process.reopen.push_back(page.doc);
        }
        plugins.code.begin(self.editor.root(), plugin, process);
        let started = t!("plugin-log-code-started", command = command);
        self.start_plugin_log(plugin, generation, &started);
        let id = plugin.to_owned();
        winc_editor::background::spawn_blocking(move || {
            let wake = {
                let (proxy, id) = (proxy.clone(), id.clone());
                move || {
                    let _ = proxy.send_event(UserEvent::CodePlugin(id.clone()));
                }
            };
            if weak.strong_count() == 0 {
                return;
            }
            let result = launch_process(&shell, &launch, || weak.strong_count() == 0, wake);
            let Some(slot) = weak.upgrade() else { return };
            let _ = slot.set(result);
            drop(slot);
            let started = CodeStarted {
                plugin: id,
                generation,
            };
            let _ = proxy.send_event(UserEvent::CodePluginStarted(Box::new(started)));
        });
        // 上一个进程用 `winc/setTitle` 改过的标题不再适用，新进程启动时恢复清单中的标题。
        for page in retitled {
            self.code_set_title(plugin, &page, None, "");
        }
        self.request_redraw();
        Ok(true)
    }

    /// 排入或发出给插件 `plugin` 的通知 `method`。插件没有进程时不做什么。
    pub(in crate::app) fn code_send(&mut self, plugin: &str, method: &str, params: Json) {
        let process = self
            .plugins
            .as_mut()
            .and_then(|p| p.code.running.get_mut(plugin));
        if let Some(process) = process {
            process.send(messages::notification(method, params), Instant::now());
        }
    }

    /// 把插件 `plugin` 的全部页面显示为已停止，说明为 `message`。
    pub(in crate::app) fn code_fail_pages(&mut self, plugin: &str, message: &str) {
        let Some(plugins) = self.plugins.as_mut() else {
            return;
        };
        let mut any = false;
        for page in plugins.pages.of_plugin_mut(plugin) {
            self.preview.pages.forget(page.doc);
            page.state = PageState::Failed(message.to_owned());
            any = true;
        }
        if any {
            self.request_redraw();
        }
    }

    /// 报告插件 `plugin` 的进程出了问题：有页面时显示在页面上，没有页面时显示错误通知，
    /// 通知可以打开插件的输出记录。
    pub(super) fn code_failed(&mut self, plugin: &str, message: &str) {
        let shown = (self.plugins.as_ref()).is_some_and(|p| p.pages.any_of(plugin));
        if shown {
            self.code_fail_pages(plugin, message);
            return;
        }
        let action = Some(NoticeAction::PluginLog(plugin.to_owned()));
        self.notify_optional(NoticeKind::Error, message, None, action);
    }

    /// 在插件 `plugin` 的输出记录中写入最近一次启动的各行 `text`。从未启动过时不做什么。
    pub(super) fn code_log(&mut self, plugin: &str, text: &str) {
        let process = (self.plugins.as_ref()).and_then(|p| p.code.running.get(plugin));
        let Some((run, command)) = process
            .filter(|process| process.generation != 0)
            .map(|process| (process.generation, process.command.clone()))
        else {
            return;
        };
        self.write_plugin_log(plugin, run, &command, (text, false));
    }

    /// 后台启动完成：连接进程，发出 `winc/initialize` 和启动前排入的消息。
    pub(in crate::app) fn code_started(&mut self, started: CodeStarted) {
        let CodeStarted { plugin, generation } = started;
        let Some(process) = self
            .plugins
            .as_mut()
            .and_then(|p| p.code.running.get_mut(&plugin))
        else {
            return;
        };
        if process.generation != generation || process.phase != Phase::Starting {
            return;
        }
        let Some(result) = process
            .launch
            .take()
            .and_then(Arc::into_inner)
            .and_then(std::sync::OnceLock::into_inner)
        else {
            return;
        };
        let now = Instant::now();
        let settings = (self.contributions())
            .and_then(|all| all.code.get(&plugin))
            .map(|code| code.settings.clone());
        let name = self.plugin_display_name(&plugin);
        let root = self.editor.root();
        let workspace = place::place(root);
        // 工作区所在主机的连接不正常时，紧接着 `winc/initialize` 告知进程。
        let link = (root.and_then(winc_backend::locate))
            .map(|at| (workspace::Link::of(&at.target), at.target))
            .filter(|(link, _)| !matches!(link, workspace::Link::Connected(_)));
        let Some(plugins) = self.plugins.as_mut() else {
            return;
        };
        let Some(process) = plugins.code.running.get_mut(&plugin) else {
            return;
        };
        let failed = result.is_err();
        let message = match (result, settings) {
            (Ok(peer), Some(settings)) => {
                let hello = Json::object([
                    ("protocol", Json::Number(PROTOCOL)),
                    ("version", Json::String(winc_version::VERSION.to_owned())),
                    ("capabilities", messages::capabilities()),
                    ("plugin", Json::String(plugin.clone())),
                    (
                        "locale",
                        Json::String(crate::current_locale().tag().to_owned()),
                    ),
                    ("settings", settings.clone()),
                    ("workspace", workspace),
                ]);
                let hello = messages::notification("winc/initialize", hello);
                let ready = peer.send(hello)
                    && link.is_none_or(|(link, target)| {
                        peer.send(workspace::connection_changed(&target, link))
                    });
                if !ready {
                    self.code_transport_failed(&plugin);
                    return;
                }
                process.peer = Some(peer);
                process.phase = Phase::Running;
                process.settings = settings;
                process.activity = now;
                process.flush_startup(&plugins.pages, now);

                if self.plugins.as_ref().is_some_and(|p| {
                    p.active
                        .code
                        .get(&plugin)
                        .is_some_and(|c| !c.documents.is_empty())
                }) {
                    self.editor.watch_plugin_documents(true);
                }
                self.code_wake(&plugin);
                return;
            }
            (Ok(_), None) => {
                t!("settings-plugin-code-unavailable", name = name)
            }
            (Err(reason), _) => {
                t!(
                    "settings-plugin-code-start-failed",
                    name = name,
                    reason = reason
                )
            }
        };
        self.code_log(&plugin, &stamped(&message));
        self.code_remove(&plugin, failed);
        self.code_failed(&plugin, &message);
    }

    /// 应答插件 `plugin` 在工作线程上执行完的请求，再取出并处理它已发来的消息，一次至多
    /// [`BATCH`] 条，还有剩余时再唤醒一次。有消息在等待读取全文时不取新消息，等待结束后由
    /// [`App::code_tick`] 接着处理。
    pub(in crate::app) fn code_wake(&mut self, plugin: &str) {
        self.code_take_replies(plugin);
        self.code_take_diffs(plugin);
        self.code_take_openings(plugin);
        let mut items = Vec::new();
        let process = (self.plugins.as_ref()).and_then(|p| p.code.running.get(plugin));
        let Some(process) = process.filter(|p| p.backlog.is_empty()) else {
            return;
        };
        let generation = process.generation;
        let Some(peer) = process.peer.as_ref() else {
            return;
        };
        let more = peer.drain(BATCH, &mut items);
        // 连续的标准错误行合成一次写入记录。
        let mut stderr = String::new();
        let mut changed = Vec::new();
        for item in items {
            if !matches!(&item, Incoming::Message(parsed) if matches!(parsed.inbound, Inbound::Update { .. }))
            {
                self.finish_updates(&mut changed);
            }
            let current = self
                .plugins
                .as_ref()
                .and_then(|p| p.code.running.get(plugin));
            let Some(process) = current.filter(|p| p.generation == generation) else {
                return;
            };
            if process.phase != Phase::Running {
                if matches!(process.phase, Phase::Exiting(_))
                    && let Incoming::Exited(code) = item
                {
                    self.code_exited(plugin, code);
                    return;
                }
                if matches!(process.phase, Phase::Exiting(_)) {
                    continue;
                }
                return;
            }
            if let Incoming::Stderr(line) = &item {
                if !stderr.is_empty() {
                    stderr.push('\n');
                }
                stderr.push_str(line);
                continue;
            }
            if !stderr.is_empty() {
                self.code_log(plugin, &std::mem::take(&mut stderr));
            }
            match item {
                Incoming::Message(parsed) => self.dispatch_inbound(plugin, parsed, &mut changed),
                Incoming::Skipped(length) => {
                    self.code_invalid(plugin, &Reason::Skipped(length));
                }
                Incoming::Exited(code) => return self.code_exited(plugin, code),
                Incoming::Stderr(_) => {}
            }
        }
        self.finish_updates(&mut changed);
        if !stderr.is_empty() {
            self.code_log(plugin, &stderr);
        }
        if more && let Some(proxy) = &self.link.proxy {
            let _ = proxy.send_event(UserEvent::CodePlugin(plugin.to_owned()));
        }
    }

    /// 处理插件 `plugin` 发来的一条已解析的消息。无效的消息只计数。`winc/getEditor`
    /// 要等到 [`READ_RATE`] 允许时才处理，在它之后收到的消息依次排在它后面。
    #[cfg(test)]
    pub(super) fn code_inbound(&mut self, plugin: &str, inbound: Parsed) {
        let mut changed = Vec::new();
        self.dispatch_inbound(plugin, inbound, &mut changed);
        self.finish_updates(&mut changed);
    }

    /// 节点替换会销毁输入框时，先提交其中正在组字的内容。
    fn replaces_composition(&self, plugin: &str, message: &Inbound) -> bool {
        if !self.page_composing() {
            return false;
        }
        let Some(open) = self.keyboard_page().and_then(|doc| self.plugin_page(doc)) else {
            return false;
        };
        let (Some(focus), PageState::Ready(old)) = (&open.focus, &open.state) else {
            return false;
        };
        let target = |page: &str, tab: Option<u64>| {
            open.plugin == plugin && open.page == page && tab.is_none_or(|id| id == open.doc.0)
        };
        match message {
            Inbound::Render {
                page, tab, tree, ..
            } => target(page, *tab) && !tree.contains(focus),
            Inbound::Update { page, tab, id, .. } => target(page, *tab) && old.under(id, focus),
            Inbound::SetInput { page, tab, id, .. } => target(page, *tab) && id == focus,
            _ => false,
        }
    }

    fn dispatch_inbound(
        &mut self,
        plugin: &str,
        mut parsed: Parsed,
        changed: &mut Vec<DocumentId>,
    ) {
        let now = Instant::now();
        if let Some(process) = (self.plugins.as_mut()).and_then(|p| p.code.running.get_mut(plugin))
        {
            process.activity = now;
            let reads = matches!(
                &parsed.inbound,
                Inbound::Call {
                    request: Ok(Request::GetEditor { .. }),
                    ..
                }
            );
            if !process.backlog.is_empty() || (reads && now < process.read_ready) {
                process.backlog.push_back(parsed);
                return;
            }
        }
        if let Inbound::Call {
            id,
            method,
            request: Ok(request),
        } = &parsed.inbound
        {
            let target = match request {
                Request::GetEditor { .. } => self.code_document().map(|doc| doc.id),
                Request::ApplyEdit(edit) => Some(DocumentId(edit.document)),
                _ => None,
            };
            if let Some(document) = target {
                let Some(plugins) = self.plugins.as_mut() else {
                    return;
                };
                let Some(process) = plugins.code.running.get_mut(plugin) else {
                    return;
                };
                let grants = plugins
                    .active
                    .code
                    .get(plugin)
                    .map_or(&[][..], |c| &c.grants);
                if let Some(doc) = self.editor.document(document) {
                    match scope::Check::permitted(
                        &mut parsed.check,
                        grants,
                        self.editor.root(),
                        doc,
                    ) {
                        None => {
                            process.read_ready = process.read_ready.max(now + documents::RETRY);
                            process.backlog.push_back(parsed);
                            return;
                        }
                        Some(false) => {
                            return self.code_answer(
                                plugin,
                                id.clone(),
                                method,
                                Err(host::denied()),
                            );
                        }
                        Some(true) => {}
                    }
                }
            }
        }
        let Parsed {
            inbound, received, ..
        } = parsed;
        if matches!(
            inbound,
            Inbound::Render { .. }
                | Inbound::Update { .. }
                | Inbound::SetInput { .. }
                | Inbound::Dirty { .. }
        ) {
            if self.replaces_composition(plugin, &inbound) {
                self.prepare_page_save();
            } else {
                self.flush_page_inputs();
            }
            if self
                .plugins
                .as_ref()
                .and_then(|p| p.code.running.get(plugin))
                .is_some_and(|process| process.phase == Phase::Failed)
            {
                return;
            }
        }
        match inbound {
            Inbound::Render {
                page,
                tab,
                tree,
                dropped,
            } => {
                self.code_log_dropped(plugin, &page, dropped);
                self.code_render(plugin, (&page, tab), tree);
            }
            Inbound::Update {
                page,
                tab,
                id,
                node,
            } => {
                self.code_update(plugin, (&page, tab), &id, node.map(|n| *n), changed);
            }
            Inbound::PutImage { key, blob } => self.code_put_image(plugin, &key, blob),
            Inbound::Notify { message, error } => self.code_notify(plugin, &message, error),
            Inbound::SetTitle { page, tab, title } => {
                self.code_set_title(plugin, &page, tab, &title);
            }
            Inbound::SetInput {
                page,
                tab,
                id,
                value,
            } => self.code_set_input(plugin, (&page, tab), &id, &value),
            Inbound::Dirty {
                page,
                tab,
                dirty,
                version,
                edits,
            } => self.page_dirty(plugin, &page, DocumentId(tab), dirty, version, edits),
            Inbound::PageReply { id, success } => self.page_reply(plugin, id, success, received),
            Inbound::SetStatus(update) => self.code_set_status(plugin, update),
            Inbound::SetFileMarks(update) => self.code_set_file_marks(plugin, update),
            Inbound::SetLineMarks(update) => self.code_set_line_marks(plugin, update),
            Inbound::SetColors {
                document,
                revision,
                lines,
                tokens,
                dropped,
            } => self.code_set_colors(plugin, (document, revision), lines, tokens, dropped),
            Inbound::OpenUrl { url } => self.code_open_url(plugin, &url, received),
            Inbound::OpenFile {
                file,
                line,
                column,
                text,
            } => self.code_open_file(plugin, &file, (line, column), text, received),
            Inbound::Request { id, method } => {
                let text = t!("plugin-log-code-request", method = method);
                self.code_log(plugin, &text);
                let process = self
                    .plugins
                    .as_mut()
                    .and_then(|p| p.code.running.get_mut(plugin));
                if let Some(process) = process {
                    process.send(messages::method_not_found(id), now);
                }
            }
            Inbound::Call {
                id,
                method,
                request,
            } => self.code_request(plugin, id, method, request, received),
            Inbound::Oversized(id, reason) => {
                if let Some(process) = self
                    .plugins
                    .as_mut()
                    .and_then(|p| p.code.running.get_mut(plugin))
                {
                    let size = id.as_str().map_or(0, str::len) + 256;
                    process.send_with(size, now, move || {
                        messages::error_response(id, host::TOO_LARGE, "Message too large")
                    });
                }
                self.code_invalid(plugin, &reason);
            }
            Inbound::Invalid(reason) => self.code_invalid(plugin, &reason),
        }
    }

    /// 把无效消息的原因 `reason` 写入插件 `plugin` 的输出记录并计数。
    pub(super) fn code_invalid(&mut self, plugin: &str, reason: &Reason) {
        let text = t!("plugin-log-code-invalid", reason = reason.text());
        self.code_log(plugin, &text);
        self.code_ignored(plugin);
    }

    /// 记下用户刚操作了插件 `plugin`：此后 [`INTERACTION_WINDOW`] 内允许它打开一次地址或文件，
    /// [`EDIT_WINDOW`] 内允许它修改一次文档。
    pub(in crate::app) fn code_interacted(&mut self, plugin: &str) {
        let Some(plugins) = self.plugins.as_mut() else {
            return;
        };
        let Some(process) = plugins.code.running.get_mut(plugin) else {
            return;
        };
        let now = Instant::now();
        // 当前文档始终计入，其他文档和文件页面只核对有限数量。
        let files: std::collections::HashSet<_> = plugins
            .pages
            .iter()
            .take(MAX_TABS)
            .filter(|page| page.plugin == plugin)
            .filter_map(|page| page.file.as_deref())
            .collect();
        let mut documents: Vec<_> = self.editor.active().map(|doc| doc.id).into_iter().collect();
        if !files.is_empty() {
            documents.extend(
                self.editor
                    .documents
                    .iter()
                    .take(MAX_TABS)
                    .filter_map(|doc| files.contains(doc.path.as_deref()?).then_some(doc.id)),
            );
        }
        process.interaction = Some(now);
        process.edit_grant = Some((now, documents));
    }

    /// 取用插件 `plugin` 的用户操作，方法 `method` 因此被允许时返回真。
    ///
    /// 不被允许时把原因写入输出记录并计数。
    pub(super) fn code_allowed(
        &mut self,
        plugin: &str,
        method: &'static str,
        received: Instant,
    ) -> bool {
        let process = (self.plugins.as_mut()).and_then(|p| p.code.running.get_mut(plugin));
        if process.is_some_and(|process| process.take_interaction(received)) {
            return true;
        }
        self.code_invalid(plugin, &Reason::NoInteraction(method));
        false
    }

    /// 把插件 `plugin` 的页面 `page` 在编号为 `tab` 的标签（为 `None` 时每个标签）上的标题设为
    /// `title`，空串恢复默认的标题：文件页面为文件名，其余为清单中的标题。
    fn code_set_title(&mut self, plugin: &str, page: &str, tab: Option<u64>, title: &str) {
        let Some(plugins) = self.plugins.as_mut() else {
            return;
        };
        let docs: Vec<_> = (plugins.pages.of_plugin_mut(plugin))
            .filter(|open| open.page == page && tab.is_none_or(|tab| open.doc.0 == tab))
            .map(|open| (open.doc, open.file.clone()))
            .collect();
        let mut changed = false;
        for (doc, file) in docs {
            let title = match title {
                "" => self.code_page_title(plugin, page, file.as_deref()),
                title => title.to_owned(),
            };
            let Some(doc) = self.editor.document_mut(doc) else {
                continue;
            };
            if doc.title.as_deref() != Some(title.as_str()) {
                doc.title = Some(title);
                changed = true;
            }
        }
        if changed {
            self.request_redraw();
        }
    }

    /// 用系统默认应用打开插件 `plugin` 请求的地址 `url`。
    fn code_open_url(&mut self, plugin: &str, url: &str, received: Instant) {
        if !self.code_allowed(plugin, "winc/openUrl", received) {
            return;
        }
        if let Err(error) = crate::system::open_url(url) {
            let text = t!(
                "plugin-log-code-open-failed",
                target = url,
                error = error.to_string()
            );
            self.code_log(plugin, &text);
        }
    }

    /// 在编辑器中打开插件 `plugin` 请求的文件 `file`，读好之后跳到 `line` 和 `column`（从 1 起）。
    ///
    /// 本机的相对路径相对于本机的工作区根目录。远端的位置须在本窗口工作区所在、连接可用的主机上。
    /// `text` 为真时总在文本编辑器中打开，否则按文件树中打开的方式打开：由插件页面打开的文件
    /// 在页面中打开，不跳到指定的位置。
    fn code_open_file(
        &mut self,
        plugin: &str,
        file: &FileRef,
        (line, column): (Option<usize>, Option<usize>),
        text: bool,
        received: Instant,
    ) {
        let reached = match file {
            FileRef::Local(path) => {
                let joined = match self.editor.root() {
                    Some(root) if !winc_backend::is_remote(root) => root.join(path),
                    _ => PathBuf::from(path),
                };
                Some(joined)
                    .filter(|local| local.is_absolute() && !winc_backend::is_remote(local))
                    .ok_or_else(|| place::Unreachable::NotLocal(path.clone()))
            }
            FileRef::Remote { .. } => self.code_reach(file),
        };
        let path = match reached {
            Ok(path) => path,
            Err(error) => {
                let text = t!("plugin-log-code-open-unreachable", reason = error.text());
                self.code_log(plugin, &text);
                return;
            }
        };
        if !self.code_allowed(plugin, "winc/openFile", received) {
            return;
        }
        match self.code_file_root(plugin) {
            Err((_, reason)) => return self.code_log(plugin, &reason),
            Ok(Some(root)) => {
                return self.code_open_scoped(plugin, root, path, (line, column), text);
            }
            Ok(None) => {}
        }
        if !self.may_be_file(&path) {
            let shown =
                winc_backend::display(&path).unwrap_or_else(|| path.to_string_lossy().into_owned());
            let text = t!("plugin-log-code-not-file", target = shown);
            self.code_log(plugin, &text);
            return;
        }
        let page = !text
            && self.open_in_file_page(&path, false, super::super::file_pages::OpenOrigin::Plugin);
        if !page {
            if let Some(line) = line {
                let column = column.unwrap_or(1);
                self.open_path_then(&path, move |app| app.jump_to(line - 1, column - 1, 0));
            } else {
                self.open_text_path(&path);
            }
        }
        self.request_redraw();
    }

    /// 在插件 `plugin` 的输出记录中写下页面 `page` 有 `dropped` 个节点被丢弃，没有时不写。
    fn code_log_dropped(&mut self, plugin: &str, page: &str, dropped: usize) {
        if dropped > 0 {
            let text = t!("plugin-log-code-dropped", count = dropped, page = page);
            self.code_log(plugin, &text);
        }
    }

    /// 把 `tree` 设为插件 `plugin` 的页面 `page` 在编号为 `tab` 的标签（为 `None` 时每个标签）
    /// 中的内容，散列相同的内容不替换。只有变化的页面显示在某个窗格中时才重绘。
    fn code_render(&mut self, plugin: &str, (page, tab): (&str, Option<u64>), tree: Arc<PageTree>) {
        let Some(plugins) = self.plugins.as_mut() else {
            return;
        };
        let target = |open: &PluginPage| {
            !open.detached() && open.page == page && tab.is_none_or(|tab| open.doc.0 == tab)
        };
        // 复用内容相同的树，确保所有目标标签共用同一份图片。
        let hash = tree.hash();
        let tree = plugins
            .pages
            .iter()
            .find_map(|open| match &open.state {
                PageState::Ready(old)
                    if open.plugin == plugin && target(open) && old.hash() == hash =>
                {
                    Some(Arc::clone(old))
                }
                _ => None,
            })
            .unwrap_or(tree);
        let accounted = |open: &PluginPage| {
            target(open) || matches!(&open.state, PageState::Ready(old) if Arc::ptr_eq(old, &tree))
        };
        if tree.image_bytes() != 0
            && tree.image_bytes() + plugins.pages.retained_bytes(plugin, accounted)
                > plugins
                    .code
                    .running
                    .get(plugin)
                    .map_or(assets::MAX_ASSETS, |p| p.assets.available())
        {
            self.code_log(plugin, &t!("plugin-log-code-page-images", page = page));
            return;
        }
        let mut changed = Vec::new();
        for open in plugins
            .pages
            .of_plugin_mut(plugin)
            .filter(|open| target(open))
        {
            let patched = !open.controls.patches.is_empty();
            open.controls.rendered(&tree, None);
            if matches!(&open.state, PageState::Ready(old) if Arc::ptr_eq(old, &tree)) {
                if patched {
                    changed.push(open.doc);
                }
                continue;
            }
            if matches!(&open.state, PageState::Ready(old) if old.image_bytes() != 0) {
                self.preview.pages.forget(open.doc);
            }
            open.state = PageState::Ready(Arc::clone(&tree));
            changed.push(open.doc);
        }
        self.finish_updates(&mut changed);
    }

    /// 把插件 `plugin` 的页面 `page` 在编号为 `tab` 的标签（为 `None` 时每个标签）中标识为 `id`
    /// 的节点换成 `node`（为 `None` 时去掉）。
    ///
    /// 共用同一份内容的标签只改一次。没有这个标识或替换后超出上限时写入输出记录。
    fn code_update(
        &mut self,
        plugin: &str,
        (page, tab): (&str, Option<u64>),
        id: &str,
        node: Option<PageNode>,
        changed: &mut Vec<DocumentId>,
    ) {
        let Some(plugins) = self.plugins.as_mut() else {
            return;
        };
        let target = |open: &PluginPage| {
            !open.detached()
                && open.page == page
                && tab.is_none_or(|tab| open.doc.0 == tab)
                && matches!(&open.state, PageState::Ready(tree) if tree.contains(id))
        };
        let mut groups = std::collections::HashMap::new();
        let mut bytes = plugins.pages.retained_bytes(plugin, target);
        let mut refused = false;
        for open in plugins
            .pages
            .iter()
            .filter(|open| open.plugin == plugin && target(open))
        {
            let PageState::Ready(tree) = &open.state else {
                continue;
            };
            let (_, docs) = groups
                .entry(tree.revision)
                .or_insert_with(|| (tree.clone(), Vec::new()));
            if docs.is_empty() {
                match tree.check_update(id, node.as_ref()) {
                    Ok(total) => bytes += total,
                    Err(_) => {
                        refused = true;
                        break;
                    }
                }
            }
            docs.push(open.doc);
        }
        if refused {
            self.code_log_dropped(plugin, page, 1);
            return;
        }
        if groups.is_empty() {
            let text = t!("plugin-log-code-update-missing", id = id, page = page);
            self.code_log(plugin, &text);
            return;
        }
        if bytes
            > plugins
                .code
                .running
                .get(plugin)
                .map_or(assets::MAX_ASSETS, |p| p.assets.available())
        {
            self.code_log(plugin, &t!("plugin-log-code-page-images", page = page));
            return;
        }
        // 全部标签通过校验后释放旧引用，独占的树可原地修改。
        for open in plugins
            .pages
            .of_plugin_mut(plugin)
            .filter(|open| target(open))
        {
            open.state = PageState::Starting;
        }
        let mut node = node;
        let mut groups = groups.into_values();
        while let Some((mut tree, docs)) = groups.next() {
            let fields = tree.find(id).is_some_and(|n| n.has_inputs())
                || node.as_ref().is_some_and(|n| n.has_inputs());
            let discard_media = tree.find(id).is_some_and(|n| n.has_images());
            let removal = node.is_none().then(|| tree.tab_removal(id)).flatten();
            // 新标识与子树以外的节点重复时，替换后的根节点仍沿用原标识。
            let root = node
                .as_ref()
                .and_then(|n| n.id.clone())
                .filter(|own| !tree.contains(own) || tree.under(id, own));
            let replacement = if groups.len() == 0 {
                node.take()
            } else {
                node.clone()
            };
            let result = Arc::make_mut(&mut tree).update(id, replacement);
            for doc in docs {
                let Some(open) = plugins.pages.get_mut(doc) else {
                    continue;
                };
                open.state = PageState::Ready(Arc::clone(&tree));
                if result.is_ok() {
                    if discard_media {
                        self.preview.pages.forget(doc);
                    }
                    if let Some(removal) = &removal {
                        open.view.removed(removal);
                    }
                    open.controls
                        .rendered(&tree, Some(root.as_deref().unwrap_or(id)));
                    if fields {
                        open.sync_fields();
                    }
                    if !changed.contains(&doc) {
                        changed.push(doc);
                    }
                }
            }
        }
    }

    /// 连续替换按到达顺序修改索引，在下一条其他消息之前统一核对输入、计时器和显示状态。
    fn finish_updates(&mut self, changed: &mut Vec<DocumentId>) {
        for &doc in changed.iter() {
            self.sync_page_inputs(doc);
        }
        self.code_pages_changed(changed);
        changed.clear();
    }

    /// 内容变化的页面 `changed` 中有显示在窗格或侧栏中的时重绘。
    fn code_pages_changed(&mut self, changed: &[DocumentId]) {
        if changed.is_empty() {
            return;
        }
        if let Some(plugins) = self.plugins.as_mut() {
            for &doc in changed {
                if let Some(page) = plugins.pages.get(doc) {
                    plugins.timers.sync_play(page);
                }
            }
        }
        let panes = self.editor.panes.tree.panes();
        let sidebar = self.shown_sidebar_page();
        let visible = sidebar.is_some_and(|doc| changed.contains(&doc))
            || (panes.into_iter()).any(|pane| {
                let shown = self.editor.pane_tabs(pane).1;
                shown.is_some_and(|doc| changed.contains(&doc))
            });
        if visible {
            self.request_redraw();
        }
    }

    /// 把插件 `plugin` 的页面 `page` 在编号为 `tab` 的标签（为 `None` 时每个标签）上输入框 `id`
    /// 的文字换成 `value`，没有这个输入框时写入输出记录。
    fn code_set_input(
        &mut self,
        plugin: &str,
        (page, tab): (&str, Option<u64>),
        id: &str,
        value: &str,
    ) {
        let Some(plugins) = self.plugins.as_mut() else {
            return;
        };
        let mut found = false;
        let shown =
            |open: &&mut PluginPage| open.page == page && tab.is_none_or(|tab| open.doc.0 == tab);
        for open in (plugins.pages.of_plugin_mut(plugin)).filter(shown) {
            found |= open.set_input(id, value);
        }
        if found {
            self.request_redraw();
        } else {
            let text = t!("plugin-log-code-no-input", id = id, page = page);
            self.code_log(plugin, &text);
        }
    }

    /// 显示插件 `plugin` 发来的通知，超过频率上限的通知被丢弃。
    fn code_notify(&mut self, plugin: &str, message: &str, error: bool) {
        let now = Instant::now();
        let process = self
            .plugins
            .as_mut()
            .and_then(|p| p.code.running.get_mut(plugin));
        if !process.is_some_and(|process| process.allow_notice(now)) {
            return;
        }
        let name = self.plugin_display_name(plugin);
        let kind = if error {
            NoticeKind::Error
        } else {
            NoticeKind::Info
        };
        self.notify(
            kind,
            t!(
                "settings-plugin-code-notice",
                name = name,
                message = message
            ),
        );
    }

    /// 记下插件 `plugin` 发来的一条无效消息，累计过多时停止进程。
    fn code_ignored(&mut self, plugin: &str) {
        let Some(process) = (self.plugins.as_mut()).and_then(|p| p.code.running.get_mut(plugin))
        else {
            return;
        };
        process.ignored = process.ignored.saturating_add(1);
        if process.ignored <= IGNORED_LIMIT {
            return;
        }
        let message = t!(
            "settings-plugin-code-flood",
            name = self.plugin_display_name(plugin)
        );
        self.code_log(plugin, &stamped(t!("plugin-log-code-flood")));
        self.code_remove(plugin, true);
        self.code_failed(plugin, &message);
    }

    /// 插件 `plugin` 的进程已退出，`ended` 为结束的方式。
    ///
    /// 不是应要求退出的话，记下这次退出并把插件的页面显示为已停止。
    fn code_exited(&mut self, plugin: &str, ended: Ended) {
        let Some(process) = (self.plugins.as_mut()).and_then(|p| p.code.running.get_mut(plugin))
        else {
            return;
        };
        let tail = process
            .peer
            .as_ref()
            .map(Peer::stderr_tail)
            .unwrap_or_default();
        let requested = matches!(process.phase, Phase::Exiting(_));
        if !requested && ended == Ended::Transport {
            return self.code_transport_failed(plugin);
        }
        let status = match ended {
            Ended::Code(code) => t!("plugin-log-exit-code", code = code),
            Ended::Signal(signal) => t!("plugin-log-signal", signal = signal),
            Ended::Unknown | Ended::Transport => t!("plugin-log-code-no-code").to_owned(),
        };
        let how = if requested {
            t!("plugin-log-code-exit-asked", status = status)
        } else {
            t!("plugin-log-code-exit-crashed", status = status)
        };
        self.code_log(plugin, &stamped(&how));
        self.code_remove(plugin, !requested);
        if requested {
            return;
        }
        let name = self.plugin_display_name(plugin);
        let mut message = match ended {
            Ended::Code(code) => t!("settings-plugin-code-exited", name = name, code = code),
            Ended::Signal(_) | Ended::Unknown | Ended::Transport => {
                t!("settings-plugin-code-killed", name = name)
            }
        };
        let detail = last_line(&tail);
        if !detail.is_empty() {
            message = format!("{message} {detail}");
        }
        self.code_failed(plugin, &message);
    }

    /// 发出页面输入框尚未发出的改动和当前文档的变化，回收没有页面、跟踪的文档和状态栏文字项
    /// 且久未往来的进程，返回下一次需要处理的时刻。没有进程时不做什么。
    pub(in crate::app) fn code_tick(&mut self, now: Instant) -> Option<Instant> {
        if self.plugins.is_none() || self.window.hidden {
            return None;
        }
        self.code_asks_tick();
        let playing = self.page_tick(now);
        self.flush_page_inputs();
        let saving = self.page_save_tick(now);
        let documents = self.code_documents_tick(now);
        self.code_watch_host();
        self.code_active_tick(now);
        self.code_status_tick();
        self.code_marks_tick();
        let plugins: &mut Plugins = self.plugins.as_mut()?;
        let mut wake = playing.into_iter().chain(documents).chain(saving).min();
        let mut failed = Vec::new();
        let mut replies = Vec::new();
        let (mut terminated, mut resume) = (Vec::new(), Vec::new());
        let mut due = |at: Instant| wake = Some(wake.map_or(at, |soon| soon.min(at)));
        for (id, process) in &mut plugins.code.running {
            if process.phase == Phase::Running
                && let Some(at) = process.flush_startup(&plugins.pages, now)
            {
                due(at);
            }
            if process.phase == Phase::Failed {
                failed.push(id.clone());
                continue;
            }
            if process.reply_wait.is_some() {
                replies.push(id.clone());
                due(now + documents::RETRY);
            }
            if !process.backlog.is_empty() {
                if now < process.read_ready {
                    due(process.read_ready);
                } else {
                    resume.push(id.clone());
                }
            }
            match process.phase {
                Phase::Running if process.idle() && !plugins.pages.any_of(id) => {
                    let idle = process.activity + IDLE_EXIT;
                    if now < idle {
                        due(idle);
                        continue;
                    }
                    if let Some(peer) = &process.peer {
                        if !peer.send(messages::notification(
                            "winc/exit",
                            Json::Object(BTreeMap::new()),
                        )) {
                            failed.push(id.clone());
                            continue;
                        }
                        peer.close();
                    }
                    process.phase = Phase::Exiting(now + EXIT_GRACE);
                    due(now + EXIT_GRACE);
                }
                Phase::Exiting(until) if now >= until => {
                    terminated.push(id.clone());
                }
                Phase::Exiting(until) => due(until),
                _ => {}
            }
        }
        for id in replies {
            self.code_take_replies(&id);
        }
        for id in terminated {
            self.code_log(&id, &stamped(t!("plugin-log-code-terminated")));
            self.code_remove(&id, false);
        }
        for id in resume {
            if let Some(at) = self.code_resume(&id) {
                wake = Some(wake.map_or(at, |soon| soon.min(at)));
            }
            if self
                .plugins
                .as_ref()
                .and_then(|p| p.code.running.get(&id))
                .is_some_and(|p| p.phase == Phase::Failed)
            {
                failed.push(id);
            }
        }
        for id in failed {
            self.code_transport_failed(&id);
        }
        let code = &mut self.plugins.as_mut()?.code;
        let crashes = &mut code.crashes;
        while crashes
            .front()
            .is_some_and(|(_, at)| now.saturating_duration_since(*at) >= EXIT_WINDOW)
        {
            crashes.pop_front();
        }
        wake.into_iter()
            .chain(crashes.front().map(|(_, at)| *at + EXIT_WINDOW))
            .min()
    }

    /// 依次处理插件 `plugin` 排队等待的消息，又遇到需要等待的读取时停下并返回可以继续的时刻。
    /// 排队的消息都处理完后接着取进程发来的新消息。
    fn code_resume(&mut self, plugin: &str) -> Option<Instant> {
        let process = (self.plugins.as_mut()).and_then(|p| p.code.running.get_mut(plugin))?;
        let generation = process.generation;
        let waiting = std::mem::take(&mut process.backlog);
        let mut changed = Vec::new();
        for inbound in waiting {
            if !matches!(inbound.inbound, Inbound::Update { .. }) {
                self.finish_updates(&mut changed);
            }
            if !self.code_dispatching(plugin, generation) {
                return None;
            }
            self.dispatch_inbound(plugin, inbound, &mut changed);
        }
        self.finish_updates(&mut changed);
        if !self.code_dispatching(plugin, generation) {
            return None;
        }
        self.code_wake(plugin);
        let plugins = self.plugins.as_ref()?;
        let process = plugins.code.running.get(plugin)?;
        if process.generation != generation || process.phase != Phase::Running {
            return None;
        }
        if !process.backlog.is_empty() {
            return Some(process.read_ready);
        }
        (process.idle() && !plugins.pages.any_of(plugin)).then_some(process.activity + IDLE_EXIT)
    }
}
