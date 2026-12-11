//! 插件的侧栏页面：排在侧栏视图切换中 Winc 自带的视图之后，内容与交互同标签中的页面。
//!
//! 每个窗口每个侧栏页面一份，第一次显示时登记并启动插件进程，切换到别的视图时保留，窗口关闭时
//! 告诉插件页面已关闭。插件不再提供页面时去掉它，正在显示时侧栏回到文件树。

use winc_editor::DocumentId;
use winit::event::KeyEvent;
use winit::keyboard::{Key, NamedKey};

use super::code::{PageIcon, opened_params};
use super::pages::{PageEvent, PageState, PluginPage};
use super::*;
use crate::layout::SidebarView;

/// 视图切换中插件页面图标的边长（逻辑像素）。
const VIEW_ICON_EDGE: f32 = 14.0;

impl App {
    /// 在侧栏视图 `views` 之后加上可用插件的侧栏页面，按插件标识和清单中的顺序排列。
    pub(in crate::app) fn with_plugin_views(
        &self,
        mut views: Vec<SidebarView>,
    ) -> Vec<SidebarView> {
        let Some(plugins) = self.plugins.as_ref() else {
            return views;
        };
        for (plugin, code) in &plugins.active.code {
            let sidebar = code.pages.iter().filter(|page| page.sidebar);
            let ids = sidebar.filter_map(|page| plugins.pages.view_of(plugin, &page.id));
            views.extend(ids.map(SidebarView::Plugin));
        }
        views
    }

    /// 插件的侧栏页面 `page` 及其所属的插件，按视图序号 `id` 查找，插件不再提供时为 `None`。
    fn plugin_view_page(&self, id: u32) -> Option<(&str, &code::CodePage)> {
        let plugins = self.plugins.as_ref()?;
        let (plugin, page) = plugins.pages.view(id)?;
        let code = plugins.active.code.get(plugin)?;
        let found = code
            .pages
            .iter()
            .find(|each| each.sidebar && each.id == page)?;
        Some((plugin, found))
    }

    /// 视图切换中序号为 `id` 的插件页面的悬停提示：页面标题。
    pub(crate) fn plugin_view_title(&self, id: u32) -> String {
        self.plugin_view_page(id)
            .map(|(_, page)| page.title.clone())
            .unwrap_or_default()
    }

    /// 在视图切换中以 `center` 为中心、颜色 `color` 绘制序号为 `id` 的插件页面的图标，裁剪到
    /// `clip`。没有图标或图标无法读取时绘制内置的层叠图标。
    pub(crate) fn draw_plugin_view_icon(
        &self,
        frame: &mut cpui_render::Frame<'_>,
        id: u32,
        center: (f32, f32),
        color: cpui_render::Color,
        clip: Rect,
    ) {
        let icon = self
            .plugin_view_page(id)
            .and_then(|(_, page)| page.icon.as_ref());
        let line = match icon {
            Some(PageIcon::Svg(svg)) => {
                let edge = (VIEW_ICON_EDGE * frame.scale()).round().max(1.0) as u32;
                let pixels = interface::tinted(&svg.mask(edge), color);
                let scale = VIEW_ICON_EDGE / pixels.width.max(pixels.height).max(1) as f32;
                let (w, h) = (pixels.width as f32 * scale, pixels.height as f32 * scale);
                let rect = Rect::new(center.0 - w / 2.0, center.1 - h / 2.0, w, h);
                frame.pixels_scaled(rect, pixels.width, pixels.height, &pixels.rgba, clip);
                return;
            }
            Some(PageIcon::Line(line)) => Some(*line),
            None => interface::builtin_icon("layers"),
        };
        if let Some(line) = line {
            crate::icons::menu(frame, line, center, color, clip);
        }
    }

    /// 插件 `plugin` 的页面 `page` 是否为侧栏页面。
    pub(in crate::app) fn code_page_in_sidebar(&self, plugin: &str, page: &str) -> bool {
        (self.contributions())
            .and_then(|all| all.code.get(plugin))
            .is_some_and(|code| {
                code.pages
                    .iter()
                    .any(|each| each.sidebar && each.id == page)
            })
    }

    /// 显示插件 `plugin` 的侧栏页面 `page`，见 [`App::show_plugin_view`]。
    pub(in crate::app) fn show_plugin_page_view(&mut self, plugin: &str, page: &str) {
        let id = (self.plugins.as_mut()).map(|plugins| plugins.pages.intern_view(plugin, page));
        if let Some(id) = id {
            self.show_plugin_view(id);
        }
    }

    /// 把侧栏切换到序号为 `id` 的插件页面并显示侧栏，键盘焦点交给页面。页面第一次显示时登记
    /// 页面，进程已在运行时告诉进程页面已打开，没有运行时启动它。
    pub(in crate::app) fn show_plugin_view(&mut self, id: u32) {
        let Some((plugin, page)) = self
            .plugin_view_page(id)
            .map(|(plugin, page)| (plugin.to_owned(), page.id.clone()))
        else {
            return;
        };
        let existing = (self.plugins.as_ref()).and_then(|p| p.pages.sidebar(&plugin, &page));
        let opened = existing.is_none();
        let doc = match existing {
            Some(doc) => doc,
            None => {
                let doc = self.editor.allocate_id();
                let Some(plugins) = self.plugins.as_mut() else {
                    return;
                };
                plugins.pages.push_sidebar(PluginPage {
                    doc,
                    sidebar: true,
                    plugin: plugin.clone(),
                    page: page.clone(),
                    file: None,
                    state: PageState::Starting,
                    scroll: 0.0,
                    focus: None,
                    inputs: Vec::new(),
                    view: Default::default(),
                    controls: Default::default(),
                });
                doc
            }
        };
        self.set_sidebar_view(SidebarView::Plugin(id));
        if !self.panels.sidebar.visible {
            self.set_sidebar(true);
        }
        self.set_focus(Focus::SidebarPage);
        match self.code_activate(&plugin, false) {
            // 新启动的进程会收到全部已打开页面的通知，其中包括这一个。
            Ok(true) => {}
            Ok(false) if opened => {
                let params = (self.plugins.as_ref())
                    .and_then(|p| p.pages.get(doc))
                    .map(opened_params);
                if let Some(params) = params {
                    self.code_send(&plugin, "winc/pageOpened", params);
                }
            }
            Ok(false) => {}
            Err(reason) => self.code_fail_pages(&plugin, &reason),
        }
        self.code_interacted(&plugin);
        self.request_redraw();
    }

    /// 侧栏正在显示的插件页面的标识，侧栏收起或显示的不是插件页面时为 `None`。
    pub(crate) fn shown_sidebar_page(&self) -> Option<DocumentId> {
        let SidebarView::Plugin(id) = self.panels.sidebar.view else {
            return None;
        };
        if self.layout.sidebar.right() <= 0.0 {
            return None;
        }
        let pages = &self.plugins.as_ref()?.pages;
        let (plugin, page) = pages.view(id)?;
        pages.sidebar(plugin, page)
    }

    /// 侧栏页面占据的区域：侧栏中标题行以下的部分。
    pub(crate) fn sidebar_page_area(&self) -> Rect {
        let (sidebar, header) = (self.layout.sidebar, self.layout.sidebar_header);
        let h = (sidebar.bottom() - header.bottom()).max(0.0);
        Rect::new(sidebar.x, header.bottom(), sidebar.w, h)
    }

    /// 窗口坐标 (`x`, `y`) 落在侧栏正在显示的插件页面内时返回页面的标识。
    pub(in crate::app) fn sidebar_page_at(&self, x: f32, y: f32) -> Option<DocumentId> {
        let doc = self.shown_sidebar_page()?;
        self.sidebar_page_area().contains(x, y).then_some(doc)
    }

    /// 页面 `doc` 绘制的区域：侧栏页面为 [`App::sidebar_page_area`]，其余为编辑区。
    pub(in crate::app) fn page_area(&self, doc: DocumentId) -> Rect {
        match self.plugin_page(doc).is_some_and(|page| page.sidebar) {
            true => self.sidebar_page_area(),
            false => self.layout.editor,
        }
    }

    /// 页面 `doc` 不在输入框中时的键盘焦点：侧栏页面为 [`Focus::SidebarPage`]，其余为编辑区。
    pub(crate) fn page_home_focus(&self, doc: DocumentId) -> Focus {
        match self.plugin_page(doc).is_some_and(|page| page.sidebar) {
            true => Focus::SidebarPage,
            false => Focus::Editor,
        }
    }

    /// 键盘作用的插件页面：焦点在侧栏页面或它的输入框上时为侧栏中的页面，否则为当前标签中的
    /// 页面。都不是时为 `None`。
    pub(crate) fn keyboard_page(&self) -> Option<DocumentId> {
        let sidebar = self.shown_sidebar_page();
        let typing = (self.plugins.as_ref()).and_then(|plugins| plugins.pages.typing);
        let in_sidebar = match self.focus {
            Focus::SidebarPage => true,
            Focus::PageField => sidebar.is_some() && typing == sidebar,
            _ => false,
        };
        if in_sidebar {
            return sidebar;
        }
        (self.editor.active())
            .filter(|doc| page_input::is_page(doc))
            .map(|doc| doc.id)
    }

    /// 页面 `doc` 是否正在显示：它是当前标签，或是侧栏正在显示的页面。
    pub(in crate::app) fn page_visible(&self, doc: DocumentId) -> bool {
        self.editor.active().is_some_and(|active| active.id == doc)
            || self.shown_sidebar_page() == Some(doc)
    }

    /// 处理键盘焦点在侧栏页面上时的按键 `event`。页面不再显示时焦点回到编辑区。没有焦点节点
    /// 时 `Esc` 把焦点交回编辑区，其余按键同标签中的页面。
    pub(in crate::app) fn on_key_sidebar_page(&mut self, event: &KeyEvent) {
        let Some(doc) = self.shown_sidebar_page() else {
            self.set_focus(Focus::Editor);
            return;
        };
        let key = &event.logical_key;
        let unfocused = self
            .plugin_page(doc)
            .is_none_or(|page| page.focus.is_none());
        if unfocused && *key == Key::Named(NamedKey::Escape) {
            self.set_focus(Focus::Editor);
        } else {
            self.page_key_in(doc, key);
        }
        self.request_redraw();
    }

    /// 插件提供的页面变了：登记新的侧栏页面，去掉插件不再提供的侧栏页面。正在显示的页面被
    /// 去掉时侧栏回到文件树，键盘焦点在页面上时交给文件树。
    pub(in crate::app) fn sidebar_pages_changed(&mut self) {
        if self
            .plugins
            .as_ref()
            .and_then(|p| p.project.as_ref())
            .is_some_and(|p| !p.loaded)
        {
            return;
        }
        let mut gone = Vec::new();
        if let Some(plugins) = self.plugins.as_mut() {
            let declared: Vec<(String, String)> = (plugins.active.code.iter())
                .flat_map(|(plugin, code)| {
                    let sidebar = code.pages.iter().filter(|page| page.sidebar);
                    sidebar.map(|page| (plugin.clone(), page.id.clone()))
                })
                .collect();
            for (plugin, page) in &declared {
                plugins.pages.intern_view(plugin, page);
            }
            let kept = |open: &PluginPage| {
                (declared.iter()).any(|(plugin, page)| *plugin == open.plugin && *page == open.page)
            };
            gone = (plugins.pages.iter())
                .filter(|open| open.sidebar && !kept(open))
                .map(|open| open.doc)
                .collect();
        }
        let typing = (self.plugins.as_ref()).and_then(|plugins| plugins.pages.typing);
        let lost_focus = self.focus == Focus::SidebarPage
            || (self.focus == Focus::PageField && typing.is_some_and(|doc| gone.contains(&doc)));
        for doc in gone {
            self.close_sidebar_page(doc);
        }
        let view = self.panels.sidebar.view;
        if matches!(view, SidebarView::Plugin(_)) && !self.sidebar_views().contains(&view) {
            self.set_sidebar_view(SidebarView::Files);
            if lost_focus {
                self.set_focus(Focus::Tree);
            }
        }
    }

    /// 去掉侧栏页面 `doc`，并告诉插件页面已关闭。
    fn close_sidebar_page(&mut self, doc: DocumentId) {
        self.preview.pages.forget(doc);
        self.forget_plugin_page(doc);
    }

    /// 窗口关闭：去掉各侧栏页面，并告诉插件页面已关闭。
    pub(in crate::app) fn close_sidebar_pages(&mut self) {
        let docs: Vec<DocumentId> = (self.plugins.as_ref())
            .map(|plugins| {
                let sidebar = plugins.pages.iter().filter(|page| page.sidebar);
                sidebar.map(|page| page.doc).collect()
            })
            .unwrap_or_default();
        for doc in docs {
            self.close_sidebar_page(doc);
        }
    }

    /// 重新启动侧栏页面 `doc` 所属的插件进程。
    pub(in crate::app) fn restart_sidebar_page(&mut self, doc: DocumentId) {
        let Some(page) = self.plugin_page(doc) else {
            return;
        };
        let (plugin, page) = (page.plugin.clone(), page.page.clone());
        self.plugin_page_event(&plugin, &page, PageEvent::Restart);
    }
}
