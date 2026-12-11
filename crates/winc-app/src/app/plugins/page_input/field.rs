//! 插件页面上的输入框：键盘焦点、按键、改动的合并发送与提交。

use winit::event::KeyEvent;

use super::super::pages::{MAX_FIELD_TEXT, PageField};
use super::*;
use crate::app::input::keyboard::EditorKey;

/// 文字超过 [`MAX_FIELD_TEXT`] 个字符时去掉光标前多出的字符。
///
/// 先撤销刚才的修改，再把去掉多余字符后的文字作为一步修改写入，撤销记录中不留下超长的文字。
fn clip_field(field: &mut TextField) {
    let text = field.text();
    if text.len() <= MAX_FIELD_TEXT {
        return;
    }
    let excess = text.chars().count().saturating_sub(MAX_FIELD_TEXT);
    if excess == 0 {
        return;
    }
    let caret = field.caret();
    let start = (text[..caret].char_indices().rev())
        .nth(excess - 1)
        .map_or(0, |(at, _)| at);
    let joined = format!("{}{}", &text[..start], &text[caret..]);
    let clipped: String = joined.chars().take(MAX_FIELD_TEXT).collect();
    field.undo();
    field.set_text(&clipped);
    field.set_caret(start.min(clipped.len()), false);
}

impl App {
    /// 键盘作用的插件页面（见 [`App::keyboard_page`]）上焦点所在的输入框，焦点不在输入框上时
    /// 返回 `None`。
    pub(in crate::app) fn focused_page_field(&mut self) -> Option<&mut PageField> {
        let doc = self.keyboard_page()?;
        self.plugin_page_mut(doc)?.focused_input()
    }

    /// 键盘作用的插件页面上是否有焦点所在的输入框。
    fn page_field_shown(&self) -> bool {
        let Some(doc) = self.keyboard_page() else {
            return false;
        };
        self.plugin_page(doc).is_some_and(|page| {
            let focus = page.focus.as_deref();
            focus.is_some_and(|focus| {
                page.inputs
                    .iter()
                    .any(|input| input.id == focus && !input.disabled)
            })
        })
    }

    /// 把页面 `doc` 的焦点交给输入框 `id`，键盘输入进入输入框。
    pub(in crate::app) fn focus_page_field(&mut self, doc: DocumentId, id: String) {
        let typing = self.focus == Focus::PageField;
        let Some(page) = self.plugin_page_mut(doc) else {
            return;
        };
        if !page
            .inputs
            .iter()
            .any(|input| input.id == id && !input.disabled)
        {
            return;
        }
        let moved = page.focus.as_deref() != Some(id.as_str());
        page.focus = Some(id);
        if let Some(plugins) = self.plugins.as_mut() {
            plugins.pages.typing = Some(doc);
        }
        if moved || !typing {
            self.ime.field_preedit.clear();
        }
        self.set_focus(Focus::PageField);
    }

    /// 页面 `doc` 的焦点离开输入框：收起它的选区，去掉页面焦点，键盘输入回到页面（见
    /// [`App::page_home_focus`]）。焦点不在输入框上时不改变页面焦点。
    pub(in crate::app) fn leave_page_field(&mut self, doc: DocumentId) {
        if let Some(page) = self.plugin_page_mut(doc)
            && let Some(input) = page.focused_input()
        {
            let caret = input.field.caret();
            input.field.set_caret(caret, false);
            page.focus = None;
        }
        if self.focus == Focus::PageField {
            self.ime.field_preedit.clear();
            self.set_focus(self.page_home_focus(doc));
        }
    }

    /// 处理键盘焦点在页面输入框中时的按键 `event`：先由 [`Self::page_field_key`] 处理，其余
    /// 交给输入框。输入框已不在页面上时键盘输入回到页面，按键交给页面所在的编辑区或侧栏页面。
    pub(in crate::app) fn on_key_page_field(&mut self, event: &KeyEvent, base: &str, cmd: bool) {
        if !self.page_field_shown() {
            let home =
                (self.keyboard_page()).map_or(Focus::Editor, |doc| self.page_home_focus(doc));
            self.set_focus(home);
            match home {
                Focus::SidebarPage => self.on_key_sidebar_page(event),
                _ => self.on_key_editor(&EditorKey::of(event), cmd),
            }
            return;
        }
        if !self.page_field_key(&event.logical_key, cmd) {
            self.on_key_field(event, base, cmd);
        }
    }

    /// 页面输入框自己处理的按键 `key`，返回是否已处理。
    ///
    /// `Tab` 和 `⇧Tab` 把焦点移到下一个和上一个可聚焦的节点，`Esc` 离开输入框。单行输入框中
    /// 回车提交，多行输入框中回车换行，`⌘↩`（macOS 以外为 `Ctrl+↩`）提交。
    pub(in crate::app) fn page_field_key(&mut self, key: &Key, cmd: bool) -> bool {
        let Some(doc) = self.keyboard_page() else {
            return false;
        };
        let multiline = (self.focused_page_field()).is_some_and(|input| input.field.is_multiline());
        match key {
            Key::Named(dir @ (NamedKey::ArrowUp | NamedKey::ArrowDown)) if !cmd => {
                use super::super::pages::controls::InputKind;
                let Some(input) = self.focused_page_field() else {
                    return false;
                };
                let up = *dir == NamedKey::ArrowUp;
                let text = input.field.text();
                let number = if text.is_empty() { "0" } else { text };
                let value = match input.kind {
                    InputKind::Int => number
                        .parse::<i64>()
                        .ok()
                        .and_then(|n| n.checked_add(if up { 1 } else { -1 }))
                        .map(|n| n.to_string()),
                    InputKind::Float => number
                        .parse::<f64>()
                        .ok()
                        .filter(|n| n.is_finite())
                        .map(|n| (n + if up { 1.0 } else { -1.0 }).to_string()),
                    _ => return false,
                };
                // 保留尚未输入完整或超出范围的数值。
                let Some(value) = value.filter(|value| value != text) else {
                    return true;
                };
                input.field.set_text(&value);
                input.field.set_caret(value.len(), false);
                self.page_field_edited();
            }
            Key::Named(NamedKey::Tab) if !cmd => {
                let back = self.pointer.modifiers.shift_key();
                self.move_page_focus(doc, back);
            }
            Key::Named(NamedKey::Escape) => self.leave_page_field(doc),
            Key::Named(NamedKey::Enter) if multiline && !cmd => {
                self.edit_field(|field| field.insert("\n"));
            }
            Key::Named(NamedKey::Enter) => self.submit_page_field(doc),
            _ => return false,
        }
        self.request_redraw();
        true
    }

    /// 页面输入框的文字变了：超出上限时截去多余的字符，记下改动，留待合并发送。
    pub(in crate::app) fn page_field_edited(&mut self) {
        let Some(input) = self.focused_page_field() else {
            return;
        };
        clip_field(&mut input.field);
        input.changed = true;
        if let Some(plugins) = self.plugins.as_mut() {
            plugins.pages.pending = true;
        }
    }

    /// 发出各页面尚未发出的改动：每个输入框一条 `winc/input`，带最新的文字，每个控件的每个
    /// 属性一条 `winc/change`，带最新的值。没有尚未发出的改动时立即返回。
    pub(in crate::app) fn flush_page_inputs(&mut self) {
        let Some(plugins) = (self.plugins.as_mut()).filter(|plugins| plugins.pages.pending) else {
            return;
        };
        let values = plugins.pages.take_value_changes();
        let changes = plugins.pages.take_changes();
        for (doc, plugin, page, id, value) in changes {
            self.page_tab_event(&plugin, &page, Some(doc), PageEvent::Input { id, value });
        }
        for (doc, plugin, page, event) in values {
            self.page_tab_event(&plugin, &page, Some(doc), event);
        }
    }

    /// 提交页面 `doc` 中焦点所在的输入框：尚未发出的改动先发出，再发出 `winc/submit`。
    fn submit_page_field(&mut self, doc: DocumentId) {
        let Some(page) = self.plugin_page_mut(doc) else {
            return;
        };
        let (plugin, name) = (page.plugin.clone(), page.page.clone());
        let Some(input) = page.focused_input() else {
            return;
        };
        let (id, value) = (input.id.clone(), input.field.text().to_owned());
        if std::mem::take(&mut input.changed) {
            let event = PageEvent::Input {
                id: id.clone(),
                value: value.clone(),
            };
            self.page_tab_event(&plugin, &name, Some(doc), event);
        }
        self.page_tab_event(&plugin, &name, Some(doc), PageEvent::Submit { id, value });
    }

    /// 让页面 `doc` 的输入框与内容对应（见 [`super::super::pages::PluginPage::sync_inputs`]），
    /// 并核对焦点。
    ///
    /// 键盘输入在这个页面的输入框中而输入框已不在内容中时，键盘输入回到页面。键盘输入不在
    /// 这个页面的输入框中而页面焦点仍在输入框上时，页面焦点离开输入框。
    pub(crate) fn sync_page_inputs(&mut self, doc: DocumentId) {
        let typing = self.focus == Focus::PageField && self.keyboard_page() == Some(doc);
        let home = self.page_home_focus(doc);
        let Some(page) = self.plugin_page_mut(doc) else {
            return;
        };
        page.sync_inputs();
        let on_input = match page.focused_input() {
            Some(input) if !typing => {
                let caret = input.field.caret();
                input.field.set_caret(caret, false);
                true
            }
            found => found.is_some(),
        };
        if on_input && !typing {
            page.focus = None;
        }
        if typing && !on_input {
            self.ime.field_preedit.clear();
            self.set_focus(home);
        }
    }
}
