//! 页面的定位权限只属于最近操作的页面。焦点和滚动通知不授予其他操作权限。

use super::super::pages::{NodeKind, PageAction, controls::HIGH};
use super::*;
use crate::layout::PageBars;

impl App {
    /// 只记录实际输入，程序改变焦点和惯性滚动不更新操作目标。
    pub(in crate::app) fn page_interaction(&mut self, doc: Option<DocumentId>) {
        let Some(plugins) = self.plugins.as_mut() else {
            return;
        };
        let pages = &mut plugins.pages;
        let next = doc.and_then(|doc| {
            let page = pages.get(doc)?;
            let pane = (!page.sidebar).then_some(self.editor.panes.focused);
            Some((doc, pane))
        });
        if pages.interaction.map(|(id, pane, _)| (id, pane)) != next {
            if let Some((id, ..)) = pages.interaction
                && let Some(page) = pages.get_mut(id)
            {
                page.view.reveal = None;
            }
            pages.interaction = next.map(|(doc, pane)| (doc, pane, Instant::now()));
        }
    }

    /// 只把未被浮层拦截的按键归给页面。
    pub(in crate::app) fn keyboard_page_interaction(&mut self) {
        if self
            .plugins
            .as_ref()
            .is_none_or(|p| p.pages.iter().next().is_none())
        {
            return;
        }
        let page = (matches!(
            self.focus,
            Focus::PageField | Focus::Editor | Focus::SidebarPage
        ) && !self.page_covered())
        .then(|| self.keyboard_page())
        .flatten();
        self.page_interaction(page);
    }

    /// 关闭或停止页面时撤销定位权限。
    pub(in crate::app::plugins) fn clear_page_target(&mut self, doc: DocumentId) {
        let Some(plugins) = self.plugins.as_mut() else {
            return;
        };
        if plugins.pages.interaction.is_some_and(|(id, ..)| id == doc) {
            plugins.pages.interaction = None;
        }
        if plugins
            .pages
            .reported
            .as_ref()
            .is_some_and(|(id, _)| *id == doc)
        {
            plugins.pages.reported = None;
            #[cfg(target_os = "macos")]
            if let Some(window) = &self.window.handle {
                crate::macos::publish_page_button(window, None);
            }
            self.page_notice(doc, "winc/focused", ("id", Json::Null));
        }
    }

    /// 页面被遮挡时不接受定位请求。
    fn page_covered(&self) -> bool {
        self.settings.open
            || self.modal_open()
            || self.overlays.has_dialog()
            || self.overlays.picker.open
            || (self.window.handle.is_some() && !self.window.focused)
    }

    /// 核对接收时刻、进程、标签和实际显示的子树，避免排队中的请求移动其他页面的光标。
    pub(super) fn navigate_page(
        &mut self,
        plugin: &str,
        name: &str,
        tab: Option<u64>,
        id: String,
        end: Option<bool>,
        received: Instant,
    ) -> Option<()> {
        let (doc, pane, since) = self.plugins.as_ref()?.pages.interaction?;
        let page = self.plugin_page(doc)?;
        if since > received
            || page.plugin != plugin
            || page.page != name
            || tab.is_some_and(|tab| tab != doc.0)
            || page.detached()
            || self.page_covered()
        {
            return None;
        }
        match pane {
            None if !self.sidebar_open() || self.shown_sidebar_page() != Some(doc) => return None,
            Some(pane) if pane == self.editor.panes.focused => {
                self.editor.active().filter(|d| d.id == doc)?;
            }
            Some(pane) => {
                self.editor
                    .panes
                    .others
                    .iter()
                    .find(|p| p.id == pane && p.active == Some(doc))?;
                self.panes
                    .rects
                    .iter()
                    .find(|p| p.id == pane && p.editor.w > 0.0 && p.editor.h > 0.0)?;
            }
            None => {}
        }
        let PageState::Ready(tree) = &page.state else {
            return None;
        };
        tree.visible(&id, &page.view)?;
        if let Some(end) = end {
            let action = page.action_of(&id)?;
            if self.composing_page().is_some() {
                return None;
            }
            if let Some(old) = self.keyboard_page()
                && self.focus == Focus::PageField
                && old != doc
            {
                self.leave_page_field(old);
            }
            if let Some(pane) = pane
                && pane != self.editor.panes.focused
            {
                self.focus_pane(pane);
            }
            if action == PageAction::Field {
                self.focus_page_field(doc, id.clone());
                let input = self.focused_page_field()?;
                input.field.move_to_edge(end, false);
            } else {
                self.leave_page_field(doc);
                self.set_focus(self.page_home_focus(doc));
                let page = self.plugin_page_mut(doc)?;
                page.view.selection = None;
                page.focus = Some(id.clone());
            }
            self.report_page_focus();
        }
        self.plugin_page_mut(doc)?.view.reveal = Some((id, end == Some(true)));
        self.request_redraw();
        Some(())
    }

    fn page_notice(&mut self, doc: DocumentId, method: &str, field: (&str, Json)) {
        let Some(plugins) = self.plugins.as_mut() else {
            return;
        };
        let Some(page) = plugins
            .pages
            .get(doc)
            .filter(|p| !p.detached() && matches!(p.state, PageState::Ready(_)))
        else {
            return;
        };
        let Some(process) = plugins
            .code
            .running
            .get_mut(&page.plugin)
            .filter(|p| p.running())
        else {
            return;
        };
        let params = Json::object([
            ("page", Json::String(page.page.clone())),
            ("tab", Json::Number(doc.0 as f64)),
            field,
        ]);
        process.send(messages::notification(method, params), Instant::now());
    }

    fn page_control(&self) -> Option<(DocumentId, Arc<str>)> {
        if !matches!(
            self.focus,
            Focus::Editor | Focus::PageField | Focus::SidebarPage
        ) {
            return None;
        }
        let doc = self.keyboard_page()?;
        let page = self.plugin_page(doc)?;
        let key = page.focus.as_deref()?;
        if page.detached()
            || self.settings.open
            || self.overlays.has_dialog()
            || self.overlays.picker.open
            || self.overlays.alert.is_some()
            || (self.window.handle.is_some() && !self.window.focused)
        {
            return None;
        }
        let PageState::Ready(tree) = &page.state else {
            return None;
        };
        let node = tree
            .visible(key, &page.view)
            .or_else(|| tree.visible(key.strip_suffix(HIGH)?, &page.view))?;
        if !node.kind.is_control()
            || (matches!(node.kind, NodeKind::Input { .. }) != (self.focus == Focus::PageField))
        {
            return None;
        }
        Some((doc, node.id.clone()?))
    }

    /// 控件焦点变化时才发通知，范围滑块的两个滑钮共用控件标识。
    pub(in crate::app) fn report_page_focus(&mut self) {
        let Some(plugins) = &self.plugins else { return };
        if plugins.pages.iter().next().is_none() {
            return;
        }
        let current = self.page_control();
        #[cfg(target_os = "macos")]
        if let Some(window) = &self.window.handle
            && (current.is_some() || plugins.pages.reported.is_some())
        {
            let label = current.as_ref().and_then(|(doc, id)| {
                let PageState::Ready(tree) = &plugins.pages.get(*doc)?.state else {
                    return None;
                };
                let NodeKind::Button {
                    compact: true,
                    text,
                    tooltip,
                    ..
                } = &tree.find(id)?.kind
                else {
                    return None;
                };
                Some(tooltip.as_ref().unwrap_or(text).as_str())
            });
            crate::macos::publish_page_button(window, label);
        }
        if current == plugins.pages.reported {
            return;
        }
        let Some(plugins) = &mut self.plugins else {
            return;
        };
        let old = std::mem::replace(&mut plugins.pages.reported, current.clone());
        if let Some((doc, _)) = old
            && current.as_ref().is_none_or(|(next, _)| doc != *next)
        {
            self.page_notice(doc, "winc/focused", ("id", Json::Null));
        }
        if let Some((doc, id)) = current {
            self.page_notice(doc, "winc/focused", ("id", Json::String(id.to_string())));
        }
    }

    /// 首次布局仅记录状态，跨过一屏的界线时合并短时间内的变化。
    pub(crate) fn page_scroll_state(&mut self, doc: DocumentId, near: bool, bars: &mut PageBars) {
        let Some(page) = self.plugin_page_mut(doc) else {
            return;
        };
        let Some((last, next)) = page.view.near_end else {
            page.view.near_end = Some((near, Instant::now()));
            return;
        };
        if last == near {
            return;
        }
        let now = Instant::now();
        if now < next {
            bars.schedule(next);
            return;
        }
        page.view.near_end = Some((near, now + Duration::from_millis(100)));
        self.page_notice(doc, "winc/scrolled", ("nearEnd", Json::Bool(near)));
    }
}
