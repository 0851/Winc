//! 输入法组字、提交及候选窗的定位。

use winit::dpi::{LogicalPosition, LogicalSize};
use winit::event::Ime;

use super::*;

/// 空组字事件可能先于提交到达，保留接收位置直至提交或下一次组字。
#[derive(PartialEq, Eq)]
enum Recipient {
    Editor(Option<winc_editor::DocumentId>),
    Diff(winc_editor::DocumentId, Option<std::path::PathBuf>),
    Combined(winc_editor::DocumentId, Option<u32>),
    PluginInput(Option<u64>),
    Page(Option<winc_editor::DocumentId>, Option<u64>),
    Terminal(Option<u16>),
    Other(Focus),
}

impl App {
    fn ime_recipient(&mut self) -> Recipient {
        match self.focus {
            Focus::Editor if self.combined_active() => {
                let Some(tab) = self.combined_tab() else {
                    return Recipient::Editor(None);
                };
                let section = tab.current.and_then(|i| tab.sections.get(i));
                Recipient::Combined(tab.doc, section.map(|section| section.id))
            }
            Focus::Editor => match self.editor.active() {
                Some(doc) => match doc.diff.as_deref() {
                    Some(view) => Recipient::Diff(doc.id, view.new.path.clone()),
                    None => Recipient::Editor(Some(doc.id)),
                },
                None => Recipient::Editor(None),
            },
            Focus::PluginInput => Recipient::PluginInput(
                self.overlays
                    .plugin_input
                    .as_ref()
                    .map(|dialog| dialog.instance),
            ),
            Focus::PageField => Recipient::Page(
                self.keyboard_page(),
                self.focused_page_field().map(|field| field.revision),
            ),
            Focus::Terminal => Recipient::Terminal(self.terminal.tab().map(|tab| tab.id)),
            focus => Recipient::Other(focus),
        }
    }

    /// 同一输入框的后台粘贴完成后，保留已经开始的组字。换过控件的提交仍会被拒绝。
    pub(in crate::app) fn advance_page_ime(
        &mut self,
        doc: winc_editor::DocumentId,
        before: u64,
        after: u64,
    ) {
        if self.ime.recipient == Some(Recipient::Page(Some(doc), Some(before))) {
            self.ime.recipient = Some(Recipient::Page(Some(doc), Some(after)));
        }
    }

    /// 处理输入法事件 `ime`。
    ///
    /// 组字文字和光标暂存用于显示，提交时核对接收位置。
    pub(in crate::app) fn on_ime(&mut self, ime: Ime) {
        if self.focus == Focus::Editor
            && self.preview_has_focus()
            && matches!(ime, Ime::Preedit(..) | Ime::Commit(_))
        {
            return;
        }
        match &ime {
            Ime::Preedit(text, _) if !text.is_empty() => {
                let recipient = self.ime_recipient();
                if self.ime.preedit.is_empty() && self.ime.field_preedit.is_empty() {
                    self.ime.recipient = Some(recipient);
                } else if self.ime.recipient.as_ref() != Some(&recipient) {
                    return;
                }
            }
            Ime::Commit(_) => {
                if let Some(owner) = self.ime.recipient.take()
                    && owner != self.ime_recipient()
                {
                    self.ime.preedit.clear();
                    self.ime.field_preedit.clear();
                    self.request_redraw();
                    return;
                }
            }
            Ime::Disabled => self.ime.recipient = None,
            _ => {}
        }
        if matches!(ime, Ime::Preedit(..) | Ime::Commit(_)) {
            if self.plugins.is_some() {
                self.keyboard_page_interaction();
            }
            self.dismiss_hover_card();
            self.dismiss_lsp_hover();
        }
        // 输入法每次启用时清除此前告知的候选窗位置（Wayland 上窗口获得键盘焦点即重新启用），
        // 下一帧重新告知。
        if matches!(ime, Ime::Enabled) {
            self.ime.last_area = None;
        }
        // 窗口内的提示框拦截按键时，输入法的文字同样不交给它下面的编辑区和输入框。
        if self.overlays.alert.is_some() {
            self.ime.preedit.clear();
            self.ime.field_preedit.clear();
            return;
        }
        match ime {
            // 组字文字只属于焦点所在的一处，另一处的清空。
            Ime::Preedit(text, cursor) => {
                self.ime.preedit_cursor = cursor.map(|(_, end)| end);
                if self.focus.is_field() {
                    self.ime.field_preedit = text;
                    self.ime.preedit.clear();
                } else {
                    // 尚未在预览上点击就开始组字时，预览同样显示光标和组字文字。
                    if !text.is_empty() && self.focus == Focus::Editor && self.markdown_live() {
                        self.start_live_editing();
                    }
                    self.ime.preedit = text;
                    self.ime.field_preedit.clear();
                }
            }
            Ime::Commit(text) => {
                self.ime.preedit.clear();
                self.ime.field_preedit.clear();
                self.commit_text(text);
            }
            Ime::Disabled => {
                self.ime.preedit.clear();
                self.ime.field_preedit.clear();
            }
            Ime::Enabled => {}
        }

        self.request_redraw();
    }

    /// 原生字符检视器输入不属于任何组字，不能消费迟到提交的接收者。
    #[cfg(target_os = "macos")]
    pub(in crate::app) fn insert_native_text(&mut self, text: String) {
        if self.overlays.alert.is_some()
            || (self.focus == Focus::Editor && self.preview_has_focus())
            || !self.takes_text()
        {
            return;
        }
        if self.plugins.is_some() {
            self.keyboard_page_interaction();
        }
        self.dismiss_hover_card();
        self.dismiss_lsp_hover();
        self.commit_text(text);
        self.request_redraw();
    }

    fn commit_text(&mut self, text: String) {
        self.scroll.keyed = true;
        if self.table_filter_commit(&text) {
            return;
        }
        let focus = self.focus;
        match focus {
            focus if focus.is_field() => self.insert_field_text(&text),
            Focus::Editor if self.diff_edit_text(&text) => {}
            Focus::Editor => self.insert_typed_text(text),
            Focus::Terminal => self.terminal_commit(&text),
            _ => {}
        }
    }

    /// 空组字事件可能先于提交到达；标签在此期间也不能被换成文件页面。
    pub(in crate::app) fn awaiting_text_commit(&self, doc: winc_editor::DocumentId) -> bool {
        self.ime.recipient == Some(Recipient::Editor(Some(doc)))
    }

    pub(in crate::app) fn awaiting_page_commit(&self) -> Option<winc_editor::DocumentId> {
        let Some(Recipient::Page(Some(doc), Some(revision))) = self.ime.recipient else {
            return None;
        };
        self.current_page_field_identity()
            .and_then(|(current, rev)| (current == doc && rev == revision).then_some(current))
    }

    /// 返回输入法在组字文字 `text` 中的光标（字节偏移）。输入法要求隐藏光标，或位置不在 `text`
    /// 的字符边界上时为 `None`。
    pub(crate) fn preedit_cursor(&self, text: &str) -> Option<usize> {
        self.ime
            .preedit_cursor
            .filter(|&at| text.is_char_boundary(at))
    }

    /// 输入法正在组字的文字，只在焦点位于 `focus` 时返回。
    ///
    /// 组字文字显示在焦点所在的一处：编辑区、可编辑的预览和终端都读取同一份文字，各自只在
    /// 持有焦点时显示。
    pub(crate) fn preedit_at(&self, focus: Focus) -> &str {
        if self.focus == focus {
            &self.ime.preedit
        } else {
            ""
        }
    }

    /// 焦点所在的位置是否可以输入文字：输入框、未结束的终端，或者可以编辑文字的文档（含光标
    /// 位于差异中）。输入法只在这些位置生效。
    ///
    /// Vim 模式下只有插入模式可以输入文字：其余模式停用输入法，按键以字符送达。查找对话框处于
    /// 普通模式时同样如此。
    pub(in crate::app) fn takes_text(&self) -> bool {
        if self.table_filter_open() {
            return true;
        }
        match self.focus {
            Focus::SearchDialog | Focus::SearchMask if self.search_dialog_normal() => false,
            Focus::Terminal => self.terminal.tab().is_some_and(|t| t.ended.is_none()),
            Focus::Editor
                if self
                    .vim_mode()
                    .is_some_and(|mode| mode != winc_vim::Mode::Insert) =>
            {
                false
            }
            Focus::Editor if self.preview_has_focus() => false,
            Focus::Editor => self.editor.active().is_some_and(|doc| {
                let diff = doc.diff.as_deref();
                doc.edits_text() || diff.is_some_and(|v| v.editing || v.read_caret().is_some())
            }),
            focus => focus.is_field(),
        }
    }

    /// 让输入法的状态与焦点一致，并把候选窗的位置（`ImeState::cursor`，逻辑像素）同步给窗口。
    ///
    /// 焦点不在可以输入文字的位置时停用输入法：按键按原样送达，不进入组字，候选窗也不会出现在
    /// 上一次输入的位置。位置没有变化时不重复设置。窗口按系统的逻辑坐标接收位置，界面的逻辑
    /// 像素乘以界面缩放倍数后传入。
    pub(in crate::app) fn update_ime_area(&mut self) {
        // 等待两段组合键的第二段时同样停用：第二段的字母键不进入组字。
        let allowed = self.takes_text() && self.pending_chord.is_none();
        if self.ime.allowed != Some(allowed)
            && let Some(window) = &self.window.handle
        {
            window.set_ime_allowed(allowed);
            self.ime.allowed = Some(allowed);
            // 重新启用后再告知一次候选窗的位置。
            self.ime.last_area = None;
        }
        if !allowed && !(self.ime.preedit.is_empty() && self.ime.field_preedit.is_empty()) {
            self.ime.preedit.clear();
            self.ime.field_preedit.clear();
            self.request_redraw();
        }
        if let (Some(area), Some(window)) = (self.ime.cursor, &self.window.handle)
            && self.ime.last_area != Some(area)
        {
            self.ime.last_area = Some(area);
            let zoom = f64::from(self.zoom());
            let position = LogicalPosition::new(f64::from(area.x) * zoom, f64::from(area.y) * zoom);
            window.set_ime_cursor_area(
                position,
                LogicalSize::new(f64::from(area.w) * zoom, f64::from(area.h) * zoom),
            );
            #[cfg(windows)]
            crate::windows::set_ime_composition_position(window, position);
        }
    }
}

/// 输入法的状态：正在组字的文字，以及候选框的定位。
#[derive(Default)]
pub struct ImeState {
    recipient: Option<Recipient>,
    /// 编辑区中输入法正在组字的文字。
    pub preedit: String,
    /// 输入框中输入法正在组字的文字。
    pub field_preedit: String,
    /// 输入法在组字文字中的光标（字节偏移）。报告的是一段范围时取其终点，要求隐藏光标时
    /// 为 `None`。
    pub(crate) preedit_cursor: Option<usize>,
    /// 输入法候选框应出现的位置。
    pub(crate) cursor: Option<cpui_render::Rect>,
    /// 上一次告知窗口的候选区域。
    pub(in crate::app) last_area: Option<cpui_render::Rect>,
    /// 上一次告知窗口的输入法是否启用，尚未告知时为 `None`。
    pub(in crate::app) allowed: Option<bool>,
}
