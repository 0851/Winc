//! 代码插件的进程：按需启动，经 JSON-RPC 收发消息。
//!
//! 每个窗口对每个插件至多运行一个进程。进程在第一次使用页面或主进程动作时才启动，没有使用
//! 过代码插件的窗口不创建线程，也不占用额外的内存。

mod asks;
mod assets;
mod base64;
mod colors;
mod diffs;
mod documents;
mod editor;
mod events;
mod host;
mod marks;
mod messages;
pub(in crate::app::plugins) mod nodes;
mod place;
mod process;
mod spec;
mod status;
mod targets;
mod workspace;

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use winc_config::Json;
use winc_lsp::Peer;

use super::pages::{PageEvent, PageNode, PageState, PageTree};
use super::*;

pub(crate) use asks::PluginPick;
pub(crate) use process::CodeStarted;
pub(in crate::app::plugins) use spec::PageIcon;
pub(in crate::app) use spec::{Blocked, CodeLaunch, CodePage, CodePlugin, CodeTarget, resolve};
pub(in crate::app::plugins) use targets::opened_params;
pub(in crate::app) use targets::{CodeProcessAction, CodeSource};

/// 没有页面也没有新动静的进程在这段时间之后被请求退出（5 分钟）。
const IDLE_EXIT: Duration = Duration::from_secs(300);
/// 请求退出后等待进程自行结束的时间，到期后终止进程（2 秒）。
const EXIT_GRACE: Duration = Duration::from_secs(2);
/// 进程意外退出的次数达到这个值后不再自动启动。
const EXIT_LIMIT: usize = 3;
/// 统计意外退出次数的时间范围（60 秒）。
const EXIT_WINDOW: Duration = Duration::from_secs(60);
/// 进程启动之前最多排队的消息数。
const MAX_QUEUED: usize = 256;
/// 每次处理插件消息的条数上限，其余留给下一轮，界面线程不会被一个插件占满。
const BATCH: usize = 64;
/// 一个插件在 [`NOTICE_WINDOW`] 内最多显示的通知数。
const NOTICE_LIMIT: usize = 5;
/// 统计通知数的时间范围（10 秒）。
const NOTICE_WINDOW: Duration = Duration::from_secs(10);
/// 进程累计发来这么多无效消息后被停止。
const IGNORED_LIMIT: u32 = 1000;
/// 用户操作插件之后，`winc/openUrl` 和 `winc/openFile` 在这段时间内有效（5 秒）。
const INTERACTION_WINDOW: Duration = Duration::from_secs(5);
/// 用户操作插件之后，`winc/applyEdit` 在这段时间内有效（30 秒）。
const EDIT_WINDOW: Duration = Duration::from_secs(30);
/// 带全文的 `winc/getEditor` 每个插件每秒至多读取的字节数。
///
/// 全文在界面线程上复制并编码成 JSON，release 构建读取 15 MiB 约需 32 ms，不加限制时一帧内的
/// 64 条读取会让界面停顿约 2 秒。读完一次之后按读到的字节数等待相应时长才处理下一次，插件持续
/// 读取时占用界面线程约 6%：16 MiB 的文档每半秒一次，100 KB 以内的文档几乎不用等待。
const READ_RATE: u64 = 32 << 20;

/// 进程所处的阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// 正在后台启动，尚未收到 `winc/initialize` 之后的任何回应。
    Starting,
    /// 已启动并收到 `winc/initialize`。
    Running,
    /// 已请求退出，值为到期终止的时刻。
    Exiting(Instant),
    /// 没有进程。
    Stopped,
}

/// 进程跟踪的一个文档的记录。
struct Followed {
    /// 发给进程时文档的语言。语言改变后文档对进程先关闭再重新打开。
    language: &'static str,
    /// 最近发给进程的版本及该版本文本的行数，用于换算插件为这些版本给出的颜色。
    sent: VecDeque<(u64, usize)>,
}

/// 一个插件在本窗口中的进程及其记录。
struct Process {
    /// 启动的序号，后台启动的结果据此判断是否过期。
    generation: u64,
    phase: Phase,
    /// 进程的连接，`Starting` 与 `Stopped` 阶段没有。
    peer: Option<Peer<messages::Parsed>>,
    /// 进程启动之前排入的消息，启动后在 `winc/initialize` 之后依次发出。
    queue: Vec<String>,
    /// 最近的意外退出时刻。
    exits: Vec<Instant>,
    /// 发给进程的最近一份设置值。
    settings: Json,
    /// 最近一次与进程往来的时刻。
    activity: Instant,
    /// 最近显示通知的时刻。
    notices: Vec<Instant>,
    /// 收到的无效消息数。
    ignored: u32,
    /// 最近一次启动在输出记录中的运行编号，尚未启动过时为 0。
    run: u64,
    /// 最近一次启动的命令行，供输出记录使用。
    command: String,
    /// 用户最近一次操作插件的时刻，被 `winc/openUrl` 或 `winc/openFile` 用掉后清空。
    interaction: Option<Instant>,
    /// 用户最近一次操作插件的时刻，被 `winc/applyEdit` 用掉后清空。
    edit_grant: Option<Instant>,
    /// 下一次带全文的 `winc/getEditor` 可以处理的时刻，见 [`READ_RATE`]。
    read_ready: Instant,
    /// 等待 `read_ready` 的消息，按收到的顺序排列。不为空时后来的消息也排在这里。
    backlog: VecDeque<messages::Inbound>,
    /// 进程正在跟踪的文档，跟踪以 `link` 为标识。
    followed: HashMap<DocumentId, Followed>,
    /// 跟踪 `followed` 时进程的启动序号，进程重新启动后旧的跟踪作废。
    link: u64,
    /// 打开跟踪的文档时是否自动启动进程。意外退出后为假，用户再次使用插件时恢复。
    auto: bool,
    /// 在工作线程上执行的请求，进程停止时一并结束。
    jobs: Vec<host::Job>,
    /// 已用过的请求序号。
    tokens: u64,
    /// 工作线程执行完的请求，由 [`App::code_wake`] 取走后应答。
    replies: host::Replies,
    /// 进程在状态栏上显示的文字项。
    status: Vec<status::StatusEntry>,
    /// 正在等待用户选择或输入的请求。
    asking: Option<asks::Asking>,
    /// 最近告知进程的当前文本文档，尚未告知过时为 `None`。
    active: Option<events::Active>,
    /// 进程给出的文件标记。
    marks: marks::FileMarks,
    /// 进程打开的差异标签和正在准备的差异。
    diffs: diffs::Diffs,
    /// 进程用 `winc/putImage` 送来的图片，进程停止时清空。
    assets: assets::Assets,
    /// 测试用：没有连接时发给进程的消息。
    #[cfg(test)]
    sent: Vec<String>,
}

impl std::fmt::Debug for Process {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Process")
            .field("generation", &self.generation)
            .field("phase", &self.phase)
            .finish_non_exhaustive()
    }
}

impl Process {
    fn new(now: Instant) -> Self {
        Self {
            generation: 0,
            phase: Phase::Stopped,
            peer: None,
            queue: Vec::new(),
            exits: Vec::new(),
            settings: Json::Null,
            activity: now,
            notices: Vec::new(),
            ignored: 0,
            run: 0,
            command: String::new(),
            interaction: None,
            edit_grant: None,
            read_ready: now,
            backlog: VecDeque::new(),
            followed: HashMap::new(),
            link: 0,
            auto: true,
            jobs: Vec::new(),
            tokens: 0,
            replies: host::Replies::default(),
            status: Vec::new(),
            asking: None,
            active: None,
            marks: marks::FileMarks::default(),
            diffs: diffs::Diffs::default(),
            assets: assets::Assets::default(),
            #[cfg(test)]
            sent: Vec::new(),
        }
    }

    /// 终止进程，丢弃排队的消息，结束它在工作线程上运行的程序，移去它的状态栏文字项、文件标记
    /// 和送来的图片。
    /// 等待用户的请求不再应答，面板或对话框由 [`App::code_tick`] 关闭。它打开的差异标签保持
    /// 打开，但不再属于进程。
    fn stop(&mut self) {
        self.jobs.drain(..).for_each(|job| job.cancel());
        self.peer = None;
        self.queue.clear();
        self.status.clear();
        self.asking = None;
        self.active = None;
        self.marks = marks::FileMarks::default();
        self.assets = assets::Assets::default();
        self.diffs.forget_tabs();
        self.interaction = None;
        self.edit_grant = None;
        self.backlog.clear();
        self.phase = Phase::Stopped;
    }

    /// 取用最近一次用户操作：它在 [`INTERACTION_WINDOW`] 之内时返回真，无论是否有效都已用掉。
    fn take_interaction(&mut self, now: Instant) -> bool {
        (self.interaction.take())
            .is_some_and(|at| now.saturating_duration_since(at) <= INTERACTION_WINDOW)
    }

    /// 取用最近一次用户操作的编辑许可：它在 [`EDIT_WINDOW`] 之内时返回真，无论是否有效都已用掉。
    fn take_edit_grant(&mut self, now: Instant) -> bool {
        (self.edit_grant.take()).is_some_and(|at| now.saturating_duration_since(at) <= EDIT_WINDOW)
    }

    /// 记下一次意外退出，此后不再为跟踪的文档自动启动。
    fn record_exit(&mut self, now: Instant) {
        self.exits
            .retain(|&at| now.saturating_duration_since(at) < EXIT_WINDOW);
        self.exits.push(now);
        self.auto = false;
    }

    /// 近期意外退出的次数是否已使自动启动停止。
    fn exhausted(&self, now: Instant) -> bool {
        let recent = (self.exits.iter())
            .filter(|&&at| now.saturating_duration_since(at) < EXIT_WINDOW)
            .count();
        recent >= EXIT_LIMIT
    }

    /// 发出或排入消息 `body`，没有进程时丢弃。
    fn send(&mut self, body: String, now: Instant) {
        self.activity = now;
        match (self.phase, &self.peer) {
            (Phase::Running, Some(peer)) => peer.send(body),
            (Phase::Starting, _) if self.queue.len() < MAX_QUEUED => self.queue.push(body),
            #[cfg(test)]
            (Phase::Running, None) => self.sent.push(body),
            _ => {}
        }
    }

    /// 现在是否可以显示通知，可以时记下这一次。
    fn allow_notice(&mut self, now: Instant) -> bool {
        self.notices
            .retain(|&at| now.saturating_duration_since(at) < NOTICE_WINDOW);
        if self.notices.len() >= NOTICE_LIMIT {
            return false;
        }
        self.notices.push(now);
        true
    }
}

/// 窗口中运行着的代码插件进程，键为插件标识。
#[derive(Debug, Default)]
pub(crate) struct CodeProcesses {
    running: BTreeMap<String, Process>,
    /// 已经用过的启动序号。
    generation: u64,
    /// 插件为跟踪的文档给出的颜色，每个文档按插件分开保存。
    colors: HashMap<DocumentId, Vec<colors::Colors>>,
    /// 插件为跟踪的文档给出的行标记，每个文档只保留最近给出的一份。
    line_marks: HashMap<DocumentId, marks::LineMarks>,
    /// 最近一次检查时各进程的文件标记总数，变化时重绘。
    marks_count: usize,
    /// 最近告知进程的工作区目录。
    workspace: Option<PathBuf>,
    /// 最近告知进程的工作区所在远端主机及其连接状况。
    connection: Option<(winc_backend::Target, workspace::Link)>,
    /// 已经用过的状态栏文字项序号。
    status_serial: u64,
    /// 最近一次检查时各进程的状态栏文字项总数，变化时重绘状态栏。
    status_count: usize,
}

impl App {
    /// 把插件 `plugin` 的页面 `page` 上发生的 `event` 交给插件进程，事件发生在页面最先打开的
    /// 标签中。
    pub(crate) fn plugin_page_event(&mut self, plugin: &str, page: &str, event: PageEvent) {
        let tab = (self.plugins.as_ref()).and_then(|p| p.pages.first_of(plugin, page));
        self.page_tab_event(plugin, page, tab, event);
    }

    /// 把插件 `plugin` 的页面 `page` 在标签 `tab` 中发生的 `event` 交给插件进程。消息带标签的
    /// 编号，没有标签时不带。
    pub(crate) fn page_tab_event(
        &mut self,
        plugin: &str,
        page: &str,
        tab: Option<DocumentId>,
        event: PageEvent,
    ) {
        let with_tab = |pairs: &[(&str, &str)]| {
            let mut fields: Vec<(&str, Json)> = (pairs.iter())
                .map(|&(key, value)| (key, Json::String(value.to_owned())))
                .collect();
            fields.extend(tab.map(|tab| ("tab", Json::Number(tab.0 as f64))));
            Json::object(fields)
        };
        match event {
            PageEvent::Change {
                id,
                property,
                value,
            } => {
                self.code_interacted(plugin);
                let mut params = with_tab(&[("page", page), ("id", &id), ("property", property)]);
                if let Json::Object(fields) = &mut params {
                    fields.insert("value".to_owned(), value);
                }
                self.code_send(plugin, "winc/change", params);
            }
            PageEvent::Click(id) => {
                self.code_interacted(plugin);
                let params = with_tab(&[("page", page), ("id", &id)]);
                self.code_send(plugin, "winc/click", params);
            }
            PageEvent::ClickUrl(url) => {
                self.code_interacted(plugin);
                let params = with_tab(&[("page", page), ("url", &url)]);
                self.code_send(plugin, "winc/click", params);
            }
            PageEvent::Input { id, value } => {
                let params = with_tab(&[("page", page), ("id", &id), ("value", &value)]);
                self.code_send(plugin, "winc/input", params);
            }
            PageEvent::Submit { id, value } => {
                self.code_interacted(plugin);
                let params = with_tab(&[("page", page), ("id", &id), ("value", &value)]);
                self.code_send(plugin, "winc/submit", params);
            }
            PageEvent::Closed => {
                let params = with_tab(&[("page", page)]);
                self.code_send(plugin, "winc/pageClosed", params);
            }
            PageEvent::Restart => {
                if let Err(reason) = self.code_activate(plugin, true) {
                    self.code_fail_pages(plugin, &reason);
                }
            }
        }
    }
}

#[cfg(test)]
impl App {
    /// 测试用：登记插件 `plugin` 已启动 `command`，并写入输出记录的开始一行。
    pub(in crate::app) fn code_fake_start(&mut self, plugin: &str, command: &str) {
        let run = self.plugin_command_runs.running.next_run();
        if let Some(process) = self.code_fake_entry(plugin) {
            process.run = run;
            process.command = command.to_owned();
            process.phase = Phase::Running;
        }
        let started = t!("plugin-log-code-started", command = command);
        self.start_plugin_log(plugin, run, &started);
    }

    /// 测试用：取出 [`App::code_fake_start`] 登记的插件 `plugin` 此后收到的消息。
    pub(in crate::app) fn code_fake_sent(&mut self, plugin: &str) -> Vec<String> {
        (self.plugins.as_mut())
            .and_then(|plugins| plugins.code.running.get_mut(plugin))
            .map(|process| std::mem::take(&mut process.sent))
            .unwrap_or_default()
    }

    /// 测试用：停止插件 `plugin` 的进程，与进程意外退出时相同。
    pub(in crate::app) fn code_fake_stop(&mut self, plugin: &str) {
        let process = (self.plugins.as_mut()).and_then(|p| p.code.running.get_mut(plugin));
        if let Some(process) = process {
            process.stop();
        }
    }

    /// 测试用：把插件 `plugin` 下一次可以读取全文的时刻设为 `at`。
    pub(in crate::app) fn code_fake_read_ready(&mut self, plugin: &str, at: Instant) {
        let process = (self.plugins.as_mut()).and_then(|p| p.code.running.get_mut(plugin));
        if let Some(process) = process {
            process.read_ready = at;
        }
    }

    /// 测试用：把插件 `plugin` 的进程置为启动中，此后发给它的消息排入队列。
    pub(in crate::app) fn code_fake_starting(&mut self, plugin: &str) {
        if let Some(process) = self.code_fake_entry(plugin) {
            process.phase = Phase::Starting;
        }
    }

    /// 测试用：登记插件 `plugin` 的进程并记下当前的工作区，与 [`App::code_activate`] 相同。
    fn code_fake_entry(&mut self, plugin: &str) -> Option<&mut Process> {
        if let Some(plugins) = self.plugins.as_mut() {
            (plugins.code.running.entry(plugin.to_owned()))
                .or_insert_with(|| Process::new(Instant::now()));
        }
        self.code_watch_host();
        (self.plugins.as_mut()).and_then(|plugins| plugins.code.running.get_mut(plugin))
    }

    /// 测试用：登记插件 `plugin` 可用，它的主进程跟踪语言为 `documents` 的文本文档。
    pub(in crate::app) fn code_fake_documents(&mut self, plugin: &str, documents: &[&str]) {
        let code = spec::CodePlugin {
            name: Arc::from(plugin),
            launch: spec::CodeLaunch {
                folder: std::path::PathBuf::new(),
                words: vec!["python3".to_owned()],
            },
            pages: Vec::new(),
            settings: Json::Object(BTreeMap::new()),
            documents: documents.iter().map(|&each| each.to_owned()).collect(),
        };
        if let Some(plugins) = self.plugins.as_mut() {
            plugins.active.code.insert(plugin.to_owned(), code);
        }
    }

    /// 测试用：解析并处理插件 `plugin` 发来的消息正文 `body`。
    pub(in crate::app) fn code_message(&mut self, plugin: &str, body: &str) {
        self.code_inbound(plugin, messages::parse(body));
    }

    /// 测试用：取出插件 `plugin` 的进程排队的消息正文。
    pub(in crate::app) fn code_take_queued(&mut self, plugin: &str) -> Vec<String> {
        (self.plugins.as_mut())
            .and_then(|plugins| plugins.code.running.get_mut(plugin))
            .map(|process| std::mem::take(&mut process.queue))
            .unwrap_or_default()
    }
}
