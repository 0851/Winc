//! 调试面板：辅助栏中的一个标签，上方是工具栏，下方是调用栈、变量和输出三个列表。
//!
//! 面板在开始调试时打开，关闭它不会结束会话。面板不接受键盘焦点，单步执行时焦点留在编辑区。

use cpui_render::Rect;

use super::*;
use crate::app::input::context_menu::{MenuButton, MenuTarget, menu_below};
use crate::app::workspace::aux_tabs::AuxTab;
use winc_layout::DebugPane;
use winc_theme::{BAR_HEIGHT, TREE_ROW};

/// 面板中可以点击的位置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DebugHit {
    /// 配置的名字，按下时打开选择配置的菜单。
    Choose,
    /// 开始或继续。
    Start,
    Pause,
    Step(Step),
    Restart,
    Stop,
    /// 第几个会话。
    Session(usize),
    /// 第几个线程。
    Thread(usize),
    /// 第几个栈帧。
    Frame(usize),
    /// 变量列表中的第几行。
    Variable(usize),
    /// 复制全部输出。
    CopyOutput,
}

/// 面板的状态。
pub(crate) struct DebugPanel {
    /// 辅助栏中有调试标签。
    open: bool,
    /// 标签是所在面板正在显示的一个。
    pub in_panel: bool,
    /// 用户移到右侧（`true`）或下方的辅助栏，没有移动过时在默认面板。
    pub right: Option<bool>,
    /// 各列表的滚动位置（逻辑像素），顺序同 [`DebugPane::ALL`]。
    scroll: [f32; 3],
    /// 输出停在末尾，有新的输出时跟着滚动。
    follow: bool,
}

impl Default for DebugPanel {
    fn default() -> Self {
        Self {
            open: false,
            in_panel: false,
            right: None,
            scroll: [0.0; 3],
            follow: true,
        }
    }
}

/// 变量的提示中值的最大字符数。
const TIP_CHARS: usize = 400;
/// 列表中文字离两边的距离（逻辑像素）。
pub(crate) const PANE_PAD: f32 = 12.0;
/// 列表标题的高度（逻辑像素）。
pub(crate) const PANE_TITLE: f32 = 26.0;

/// 面板各部分的位置。
#[derive(Debug, Clone, Copy)]
pub(crate) struct DebugParts {
    /// 标签栏以下的整个面板。
    pub body: Rect,
    pub toolbar: Rect,
    /// 各列表连同标题，顺序同 [`DebugPane::ALL`]。
    pub panes: [Rect; 3],
    /// 三个列表并排，面板的高大于宽时上下排列。
    pub wide: bool,
}

impl DebugParts {
    /// 返回列表 `pane` 中各行所在的区域。
    pub fn list(&self, pane: DebugPane) -> Rect {
        let pane = self.panes[pane as usize];
        Rect::new(
            pane.x,
            pane.y + PANE_TITLE,
            pane.w,
            (pane.h - PANE_TITLE).max(0.0),
        )
    }
}

impl App {
    /// 辅助栏中是否有调试标签。
    pub(crate) fn debug_tab_open(&self) -> bool {
        self.debug.panel.open && self.debug_enabled()
    }

    /// 调试标签正在显示。
    pub(crate) fn debug_tab_shown(&self) -> bool {
        self.debug.panel.in_panel
            && self.debug_tab_open()
            && (self.terminal).dock_visible(self.aux_tab_dock(AuxTab::Debug))
    }

    /// 在辅助栏中显示调试面板，焦点不进入面板。
    pub(in crate::app) fn show_debug_tab(&mut self) {
        if !self.debug_enabled() {
            return;
        }
        self.debug.panel.open = true;
        if self.debug_tab_shown() {
            return;
        }
        let focus = match self.focus {
            Focus::Terminal => Focus::Editor,
            focus => focus,
        };
        let dock = self.aux_tab_dock(AuxTab::Debug);
        self.hide_aux_tab(dock);
        self.debug.panel.in_panel = true;
        self.reveal_aux_panel(dock);
        self.set_focus(focus);
        self.relayout();
        self.request_redraw();
    }

    /// 关闭调试标签，会话继续进行。
    pub(in crate::app) fn close_debug_tab(&mut self) {
        let shown = self.debug_tab_shown();
        let dock = self.aux_tab_dock(AuxTab::Debug);
        let open = std::mem::take(&mut self.debug.panel.open);
        self.debug.panel.in_panel = false;
        if shown || open && !self.terminal.dock_has_tabs(dock) {
            self.after_aux_tab_closed(dock);
        }
    }

    /// 返回调试面板各部分的位置。
    pub(crate) fn debug_parts(&self) -> DebugParts {
        let card = self.terminal_dock_card(self.aux_tab_dock(AuxTab::Debug));
        let top = card.y + crate::app::terminal::header_height(card);
        let body = Rect::new(card.x, top, card.w, (card.bottom() - top).max(0.0));
        let toolbar = Rect::new(body.x, body.y, body.w, BAR_HEIGHT);
        let rest = Rect::new(
            body.x,
            toolbar.bottom(),
            body.w,
            (body.h - BAR_HEIGHT).max(0.0),
        );
        let wide = rest.w > rest.h;
        let length = if wide { rest.w } else { rest.h };
        let cuts = [
            0.0,
            (length * 0.28).round(),
            (length * 0.64).round(),
            length,
        ];
        let panes = std::array::from_fn(|i| {
            let (from, size) = (cuts[i], cuts[i + 1] - cuts[i]);
            if wide {
                Rect::new(rest.x + from, rest.y, size, rest.h)
            } else {
                Rect::new(rest.x, rest.y + from, rest.w, size)
            }
        });
        DebugParts {
            body,
            toolbar,
            panes,
            wide,
        }
    }

    /// 返回 (`x`, `y`) 所在的列表，不在面板的列表上时返回 `None`。
    pub(crate) fn debug_pane_at(&self, x: f32, y: f32) -> Option<DebugPane> {
        if !self.debug_tab_shown() {
            return None;
        }
        let parts = self.debug_parts();
        (DebugPane::ALL.into_iter()).find(|&pane| parts.list(pane).contains(x, y))
    }

    /// 返回输出中一行的高度。
    pub(crate) fn console_row(&self) -> f32 {
        self.fonts.line_height
    }

    /// 返回输出中一行能显示的格数。
    pub(crate) fn console_columns(&self) -> usize {
        let width = self.debug_parts().list(DebugPane::Console).w - 2.0 * PANE_PAD;
        ((width / self.metrics.cell).floor() as usize).max(1)
    }

    /// 返回列表 `pane` 全部内容的高度（逻辑像素）。
    pub(crate) fn debug_content(&self, pane: DebugPane) -> f32 {
        match pane {
            DebugPane::Stack => self.debug_rows().len() as f32 * TREE_ROW,
            DebugPane::Variables => self.debug_nodes().len() as f32 * TREE_ROW,
            DebugPane::Console => {
                let columns = self.console_columns();
                let rows: usize = (self.debug.console.iter())
                    .map(|line| line.rows(columns))
                    .sum();
                rows as f32 * self.console_row()
            }
        }
    }

    /// 返回列表 `pane` 的最大滚动位置。
    pub(crate) fn debug_max_scroll(&self, pane: DebugPane) -> f32 {
        (self.debug_content(pane) - self.debug_parts().list(pane).h).max(0.0)
    }

    /// 返回列表 `pane` 的滚动位置，不超过内容的末尾。
    pub(crate) fn debug_scroll(&self, pane: DebugPane) -> f32 {
        let max = self.debug_max_scroll(pane);
        if pane == DebugPane::Console && self.debug.panel.follow {
            return max;
        }
        self.debug.panel.scroll[pane as usize].min(max)
    }

    /// 设置列表 `pane` 的滚动位置。
    pub(crate) fn set_debug_scroll(&mut self, pane: DebugPane, scroll: f32) {
        self.debug.panel.scroll[pane as usize] = scroll;
        if pane == DebugPane::Console {
            self.debug.panel.follow = scroll >= self.debug_max_scroll(pane) - 1.0;
        }
    }

    /// 返回调用栈列表的各行。
    pub(crate) fn debug_rows(&self) -> Vec<Row> {
        self.debug.rows()
    }

    /// 返回变量列表的各行。
    pub(crate) fn debug_nodes(&self) -> &[Node] {
        (self.debug.focused()).map_or(&[], |session| &session.nodes)
    }

    /// 列表 `pane` 的内容是否是上一次停下时的。
    pub(crate) fn debug_stale(&self, pane: DebugPane) -> bool {
        (self.debug.focused()).is_some_and(|session| match pane {
            DebugPane::Stack => session.stale,
            DebugPane::Variables => session.variables_stale(),
            DebugPane::Console => false,
        })
    }

    /// 返回第 `index` 个会话的名字，以及它是否正在显示。
    pub(crate) fn debug_session(&self, index: usize) -> Option<(&str, bool)> {
        let session = self.debug.sessions.get(index)?;
        Some((&session.entry.config.name, self.debug.focus == index))
    }

    /// 第 `index` 个会话的程序是否停下。
    pub(crate) fn debug_session_stopped(&self, index: usize) -> bool {
        (self.debug.sessions.get(index)).is_some_and(|session| session.stopped())
    }

    /// 程序在终端中运行时，返回终端标签的名字。
    pub(crate) fn debug_terminal(&self) -> Option<String> {
        let session = self.debug.sessions.first()?;
        session.terminal.then(|| debuggee_tab(&session.entry))
    }

    /// 返回第 `index` 个线程的名字，以及它是否选中。
    pub(crate) fn debug_thread(&self, index: usize) -> Option<(&str, bool)> {
        let session = self.debug.focused()?;
        let thread = session.threads.get(index)?;
        Some((&thread.name, session.thread() == Some(thread.id)))
    }

    /// 返回第 `index` 个栈帧，以及它是否选中。
    pub(crate) fn debug_frame(&self, index: usize) -> Option<(&dap::Frame, bool)> {
        let session = self.debug.focused()?;
        Some((session.frames.get(index)?, session.frame == index))
    }

    /// 返回工具栏上配置的名字：会话进行中时是会话的配置，否则是选中的配置。
    pub(crate) fn debug_name(&self) -> Option<String> {
        if let Some(session) = self.debug.sessions.first() {
            return Some(session.entry.config.name.clone());
        }
        let mut choices = self.debug_choices();
        let index = self.debug_choice(&choices)?;
        Some(choices.swap_remove(index).config.name)
    }

    /// 返回鼠标停在 `hit` 上时的提示：按钮的名字和快捷键，或变量完整的值和类型。
    pub(crate) fn debug_tip(&self, hit: DebugHit) -> Option<String> {
        use winc_keymap::Action;
        let action = match hit {
            DebugHit::Start => Action::StartDebugging,
            DebugHit::Pause => Action::PauseDebugging,
            DebugHit::Step(Step::Over) => Action::StepOver,
            DebugHit::Step(Step::Into) => Action::StepInto,
            DebugHit::Step(Step::Out) => Action::StepOut,
            DebugHit::Restart => Action::RestartDebugging,
            DebugHit::Stop => Action::StopDebugging,
            DebugHit::Variable(index) => {
                let node = self
                    .debug_nodes()
                    .get(index)
                    .filter(|node| node.depth > 0)?;
                let mut value: String = node.value.chars().take(TIP_CHARS).collect();
                if value.len() < node.value.len() {
                    value.push('…');
                }
                return Some(match &node.kind {
                    Some(kind) => format!("{}: {kind} = {value}", node.name),
                    None => format!("{} = {value}", node.name),
                });
            }
            DebugHit::CopyOutput => return Some(t!("debug-copy-output").to_owned()),
            DebugHit::Choose | DebugHit::Session(_) | DebugHit::Thread(_) | DebugHit::Frame(_) => {
                return None;
            }
        };
        Some(winc_layout::with_key(action.title(), Some(action)))
    }

    /// 按下面板中的一处。
    pub(in crate::app) fn press_debug(&mut self, x: f32, y: f32) {
        let Some(&(rect, hit)) = (self.hits.debug.iter()).find(|(rect, _)| rect.contains(x, y))
        else {
            return;
        };
        match hit {
            DebugHit::Choose => self.reload_run_configs_then(move |app| {
                let (button, target) = (MenuButton::DebugConfigs, MenuTarget::DebugConfigs);
                app.open_button_menu(button, target, menu_below(rect));
            }),
            DebugHit::Start => self.start_debugging(),
            DebugHit::Pause => self.pause_debugging(),
            DebugHit::Step(step) => self.step_debugging(step),
            DebugHit::Restart => self.restart_debugging(),
            DebugHit::Stop => self.stop_debugging(),
            DebugHit::Session(index) => self.select_session(index),
            DebugHit::Thread(index) => self.select_thread(index),
            DebugHit::Frame(index) => {
                if self.debug_stopped() {
                    self.select_frame(index);
                }
            }
            DebugHit::Variable(index) => self.toggle_variable(index),
            DebugHit::CopyOutput => self.set_clipboard(self.debug.console_text(), false),
        }
        self.request_redraw();
    }
}
