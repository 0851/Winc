//! 代码插件的页面标签：页面内容的模型和窗口中打开的页面。

use std::borrow::Cow;

use crate::view::plugin_page::CodeCell;
use winc_config::Json;
use winc_editor::DocumentId;

use super::*;

pub(crate) mod controls;
mod media;
mod shown;
mod tree;
mod typeset;

use controls::{Controls, InputKind};

pub(crate) use media::{
    Anim, Blob, DEFAULT_FRAME_MS, Hotspot, MAX_BOX, MAX_FRAMES, MAX_HOTSPOTS, MAX_IMAGE,
    MAX_PIXELS, MAX_SVG, MIN_FRAME_MS, Media, MediaSource, Repeat,
};
pub(crate) use shown::{AnimState, PageView};
pub(crate) use tree::{
    MAX_CONTROLS, MAX_DEPTH, MAX_INPUTS, MAX_NODES, MAX_PAGE_TEXT, NodeKind, PageNode, PageTree,
    RichText, Span, SpanColor, SpanStyle, Tone, UpdateError, tabs_key,
};
pub(crate) use typeset::{
    Cell, ImageRef, MAX_CELL_TEXT, MAX_MARKDOWN, MAX_MATH, MAX_PAGE_CELLS, MAX_TABLE_CELLS,
    MAX_TABLE_COLUMNS, TableSpec, Typeset,
};

/// 网址链接的焦点键前缀。按钮和标识链接的焦点键就是插件给出的标识，标识不会以这个字符开头。
pub(crate) const URL_KEY: char = '\0';
/// 普通输入框的字符数上限。
pub(crate) const MAX_FIELD_TEXT: usize = 10_000;
/// 可编辑代码框的字符数上限。
pub(crate) const MAX_CODE_TEXT: usize = 100_000;

/// 链接被点击时的去向。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum LinkTarget {
    /// 用系统的默认应用打开网址。
    Url(String),
    /// 像按钮一样把标识发回插件。
    Click(String),
}

/// 激活一个可聚焦的节点所做的事。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PageAction {
    /// 把标识发回插件。
    Click(String),
    /// 打开网址。
    Open(String),
    /// 把 Markdown 链接的地址发回插件，没有节点标识。
    ClickUrl(String),
    /// 输入框获得键盘输入。
    Field,
    /// 标签组：折叠面板打开或收起当前的子节点，标签组不做什么。
    Tabs,
    /// 由控件处理按键。
    Control,
    /// 动画：开始或暂停播放。
    Anim,
}

/// 页面的状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PageState {
    /// 插件进程正在启动，或还没有发来页面内容。
    Starting,
    /// 插件发来的页面内容，同一页面的各标签共用一份。
    Ready(Arc<PageTree>),
    /// 插件进程已退出或无法启动，值为说明文字。
    Failed(String),
}

#[cfg(test)]
impl PageState {
    /// 内容为顶层节点 `nodes` 的状态，节点的标识须已去重。
    pub(crate) fn ready(nodes: Vec<PageNode>) -> Self {
        Self::Ready(Arc::new(PageTree::new(nodes)))
    }
}

/// 窗口中打开的一个插件页面。
#[derive(Debug, Clone)]
pub(crate) struct PluginPage {
    /// 页面所在标签的文档标识。侧栏页面没有标签，值由 [`winc_editor::Editor::allocate_id`]
    /// 分配，不是任何文档的标识。
    pub doc: DocumentId,
    /// 是否为侧栏页面。
    pub sidebar: bool,
    /// 插件标识。
    pub plugin: String,
    /// 插件内的页面标识。
    pub page: String,
    /// 文件页面所示的文件（编辑器中的文档路径），不是文件页面时为 `None`。
    pub file: Option<PathBuf>,
    /// 页面的状态。
    pub state: PageState,
    /// 内容向上滚动的距离（像素）。
    pub scroll: f32,
    /// 键盘焦点所在节点的焦点键（见 [`PluginPage::focus_stops`]），内容中没有这个节点时视为
    /// 没有焦点。
    pub focus: Option<String>,
    /// 内容中各输入框的状态，与内容的对应见 [`PluginPage::sync_inputs`]。
    pub inputs: Vec<PageField>,
    /// 用户在标签组中的选择。
    pub view: PageView,
    /// 本标签的控件状态。
    pub controls: Controls,
}

/// 页面上一个输入框的状态。
#[derive(Debug, Clone)]
pub(crate) struct PageField {
    /// 插件给出的输入框标识。
    pub id: String,
    /// 输入框的文字、光标和撤销记录。
    pub field: TextField,
    /// 文字在上次发出 `winc/input` 之后是否被用户改过。
    pub changed: bool,
    /// 文字类型。
    pub kind: InputKind,
    /// 代码框的语言、折行和着色缓存。
    pub code: Option<Box<CodeCell>>,
    /// 禁用时保留文字和撤销记录。
    pub disabled: bool,
}

impl PageField {
    /// 创建文字为 `value` 的输入框，`multiline` 为真时可以输入多行。
    fn new(
        id: &str,
        value: &str,
        multiline: bool,
        kind: InputKind,
        disabled: bool,
        language: Option<&Arc<str>>,
    ) -> Self {
        let field = if language.is_some() {
            let mut field = TextField::multiline().keeping_tabs();
            field.insert(value);
            field.set_caret(0, false);
            field.clear_undo();
            field
        } else {
            new_field(value, multiline, kind)
        };
        Self {
            id: id.to_owned(),
            field,
            code: language.map(|lang| Box::new(CodeCell::new(Arc::clone(lang)))),
            kind,
            disabled,
            changed: false,
        }
    }
}

/// 返回文字为 `text`、光标在末尾的输入框，`multiline` 为真时可以输入多行。
fn new_field(text: &str, multiline: bool, kind: InputKind) -> TextField {
    let mut field = match kind {
        InputKind::Text if multiline => TextField::multiline(),
        InputKind::Text => TextField::default(),
        InputKind::Password => TextField::masked(),
        InputKind::Int => TextField::with_filter(|c| c.is_ascii_digit() || matches!(c, '-' | '+')),
        InputKind::Float => TextField::with_filter(|c| c.is_ascii_digit() || "-+.eE".contains(c)),
    };
    field.set_text(text);
    field.set_caret(text.len(), false);
    field.clear_undo();
    field
}

impl PluginPage {
    /// 让输入框的状态与内容对应：新出现的标识按取值创建输入框，内容中已没有的标识去掉输入框。
    ///
    /// 已有的输入框保留用户的文字和撤销记录，内容中的取值只用作初始文字，插件要改写文字时用
    /// [`PluginPage::set_input`]。单行与多行切换时按现有文字重建输入框，换成单行时换行变为
    /// 空格。未显示的标签页中的输入框同样保留。作废的标签组选择一并去掉（见
    /// [`PluginPage::sync_view`]）。页面没有内容时不做什么。
    pub(crate) fn sync_inputs(&mut self) {
        self.sync_view();
        let PageState::Ready(tree) = &self.state else {
            return;
        };
        let mut nodes = Vec::new();
        collect_inputs(&tree.roots, &mut nodes);
        let listed = |id: &str| {
            (nodes.iter())
                .any(|node| matches!(node, NodeKind::Input { id: other, .. } if other == id))
        };
        self.inputs.retain(|input| listed(&input.id));
        for node in nodes {
            let NodeKind::Input {
                id,
                value,
                multiline,
                kind,
                language,
                caption,
                ..
            } = node
            else {
                continue;
            };
            let create = || {
                PageField::new(
                    id,
                    value,
                    *multiline,
                    *kind,
                    caption.disabled,
                    language.as_ref(),
                )
            };
            let Some(input) = self.inputs.iter_mut().find(|input| input.id == *id) else {
                self.inputs.push(create());
                continue;
            };
            input.disabled = caption.disabled;
            if input.code.is_some() != language.is_some() {
                *input = create();
                continue;
            }
            if let (Some(cell), Some(lang)) = (&mut input.code, language)
                && cell.language != *lang
            {
                cell.language = Arc::clone(lang);
            }
            if input.field.is_multiline() != *multiline || input.kind != *kind {
                let text = match multiline {
                    true => input.field.text().to_owned(),
                    false => input.field.text().replace('\n', " "),
                };
                input.kind = *kind;
                input.field = new_field(&text, *multiline, *kind);
            }
        }
    }

    /// 把普通输入框 `id` 的文字换成 `value`，尚未发出的改动作废。单行输入框中的换行变为
    /// 空格。标识不存在或指向代码框时返回假。
    pub(crate) fn set_input(&mut self, id: &str, value: &str) -> bool {
        let Some(input) = self
            .inputs
            .iter_mut()
            .find(|input| input.id == id && input.code.is_none())
        else {
            return false;
        };
        let value = match input.field.is_multiline() {
            true => Cow::Borrowed(value),
            false => Cow::Owned(value.replace('\n', " ")),
        };
        input.field.set_text(&value);
        input.field.set_caret(value.len(), false);
        input.changed = false;
        true
    }

    /// 键盘焦点所在的输入框，焦点不在输入框上时返回 `None`。
    pub(crate) fn focused_input(&mut self) -> Option<&mut PageField> {
        let focus = self.focus.as_deref()?;
        self.inputs
            .iter_mut()
            .find(|input| input.id == focus && !input.disabled)
    }

    /// 焦点键为 `key` 的节点激活时所做的事，它不是显示出来的可聚焦节点时返回 `None`。
    pub(crate) fn action_of(&self, key: &str) -> Option<PageAction> {
        let stops = self.focus_stops();
        let (_, action) = stops.into_iter().find(|(other, _)| other == key)?;
        Some(action)
    }
}

/// 按文档顺序收集 `nodes` 及其子节点中的输入框，未显示的标签页中的也算。
fn collect_inputs<'a>(nodes: &'a [PageNode], out: &mut Vec<&'a NodeKind>) {
    for node in nodes {
        if matches!(node.kind, NodeKind::Input { .. }) {
            out.push(&node.kind);
        }
        collect_inputs(node.children(), out);
    }
}

/// 页面标签发给插件的事件。
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum PageEvent {
    /// 用户改动了控件 `id` 的属性 `property`，`value` 为改动后的值。
    Change {
        /// 控件标识。
        id: String,
        /// 改动的属性。
        property: &'static str,
        /// 改动后的值。
        value: Json,
    },
    /// 点击了标识为该值的按钮。
    Click(String),
    /// 点击了 Markdown 中地址为该值的链接，该地址不是网页或邮件地址。
    ClickUrl(String),
    /// 用户改动了输入框 `id` 的文字，`value` 为改动后的文字。
    Input {
        /// 输入框标识。
        id: String,
        /// 输入框的文字。
        value: String,
    },
    /// 用户在输入框 `id` 中提交了文字 `value`。
    Submit {
        /// 输入框标识。
        id: String,
        /// 输入框的文字。
        value: String,
    },
    /// 页面标签已关闭。
    Closed,
    /// 用户在插件进程停止后请求重新启动。
    Restart,
}

/// 窗口中打开的全部插件页面。
#[derive(Debug, Default)]
pub(crate) struct PluginPages {
    pages: Vec<PluginPage>,
    /// 是否有输入框或控件的改动尚未发出，见 [`PageField::changed`] 和
    /// [`PluginPages::queue_change`]。
    pub pending: bool,
    /// 最近获得键盘输入的页面输入框所在的页面，侧栏页面据此与当前标签中的页面区分。
    pub typing: Option<DocumentId>,
    /// 登记过的侧栏页面（插件，页面），下标即侧栏视图的序号，只增不减。
    views: Vec<(String, String)>,
    /// 尚未发出的控件改动：（标签，控件标识，属性，值），同一控件的同一属性只留最新的值。
    changes: Vec<(DocumentId, Arc<str>, &'static str, Json)>,
}

/// 尚未发出的一项控件改动：（标签，插件，页面，事件）。
pub(crate) type PendingChange = (DocumentId, String, String, PageEvent);

impl PluginPages {
    /// 记下标签 `doc` 中控件 `id` 的属性 `property` 改为 `value`，留待合并发送。
    pub(crate) fn queue_change(
        &mut self,
        doc: DocumentId,
        id: Arc<str>,
        property: &'static str,
        value: Json,
    ) {
        let found = (self.changes.iter_mut())
            .find(|change| change.0 == doc && change.1 == id && change.2 == property);
        match found {
            Some(change) => change.3 = value,
            None => self.changes.push((doc, id, property, value)),
        }
        self.pending = true;
    }

    /// 取出尚未发出的控件改动，标签已关闭的改动被丢弃。
    pub(crate) fn take_value_changes(&mut self) -> Vec<PendingChange> {
        let changes = std::mem::take(&mut self.changes);
        (changes.into_iter())
            .filter_map(|(doc, id, property, value)| {
                let page = self.get(doc)?;
                let event = PageEvent::Change {
                    id: id.to_string(),
                    property,
                    value,
                };
                Some((doc, page.plugin.clone(), page.page.clone(), event))
            })
            .collect()
    }

    /// 取出各页面输入框尚未发出的改动：（标签，插件，页面，输入框标识，文字）。
    pub(crate) fn take_changes(&mut self) -> Vec<(DocumentId, String, String, String, String)> {
        self.pending = false;
        let mut changes = Vec::new();
        for page in &mut self.pages {
            for input in page.inputs.iter_mut().filter(|input| input.changed) {
                input.changed = false;
                let text = input.field.text().to_owned();
                changes.push((
                    page.doc,
                    page.plugin.clone(),
                    page.page.clone(),
                    input.id.clone(),
                    text,
                ));
            }
        }
        changes
    }

    /// 依次返回打开着的全部页面。
    pub(crate) fn iter(&self) -> impl Iterator<Item = &PluginPage> {
        self.pages.iter()
    }

    /// 依次返回打开着的全部页面，可修改。
    pub(crate) fn iter_mut(&mut self) -> impl Iterator<Item = &mut PluginPage> {
        self.pages.iter_mut()
    }

    /// 返回标签 `doc` 中的页面。
    pub(crate) fn get(&self, doc: DocumentId) -> Option<&PluginPage> {
        self.pages.iter().find(|page| page.doc == doc)
    }

    /// 返回标签 `doc` 中的页面，可修改。
    pub(crate) fn get_mut(&mut self, doc: DocumentId) -> Option<&mut PluginPage> {
        self.pages.iter_mut().find(|page| page.doc == doc)
    }

    /// 返回插件 `plugin` 的页面 `page` 显示文件 `file` 的标签，`file` 为 `None` 时返回不显示
    /// 文件的那个标签。
    pub(crate) fn find(&self, plugin: &str, page: &str, file: Option<&Path>) -> Option<DocumentId> {
        (self.pages.iter())
            .find(|open| {
                !open.sidebar
                    && open.plugin == plugin
                    && open.page == page
                    && open.file.as_deref() == file
            })
            .map(|open| open.doc)
    }

    /// 返回插件 `plugin` 的页面 `page` 最先打开的标签。
    pub(crate) fn first_of(&self, plugin: &str, page: &str) -> Option<DocumentId> {
        (self.pages.iter())
            .find(|open| open.plugin == plugin && open.page == page)
            .map(|open| open.doc)
    }

    /// 返回插件 `plugin` 打开着的全部页面，可修改。
    pub(crate) fn of_plugin_mut<'a>(
        &'a mut self,
        plugin: &'a str,
    ) -> impl Iterator<Item = &'a mut PluginPage> + 'a {
        self.pages
            .iter_mut()
            .filter(move |page| page.plugin == plugin)
    }

    /// 插件 `plugin` 是否还有打开着的页面。
    pub(crate) fn any_of(&self, plugin: &str) -> bool {
        self.pages.iter().any(|page| page.plugin == plugin)
    }

    /// 去掉标签 `doc` 中的页面并返回它。
    pub(crate) fn remove(&mut self, doc: DocumentId) -> Option<PluginPage> {
        let index = self.pages.iter().position(|page| page.doc == doc)?;
        Some(self.pages.remove(index))
    }

    /// 加入侧栏页面 `page`。
    pub(crate) fn push_sidebar(&mut self, page: PluginPage) {
        self.pages.push(page);
    }

    /// 插件 `plugin` 的侧栏页面 `page` 的标识，尚未显示过时为 `None`。
    pub(crate) fn sidebar(&self, plugin: &str, page: &str) -> Option<DocumentId> {
        (self.pages.iter())
            .find(|open| open.sidebar && open.plugin == plugin && open.page == page)
            .map(|open| open.doc)
    }

    /// 侧栏页面（插件，页面）的视图序号，尚未登记时登记。
    pub(crate) fn intern_view(&mut self, plugin: &str, page: &str) -> u32 {
        if let Some(at) = self.view_of(plugin, page) {
            return at;
        }
        self.views.push((plugin.to_owned(), page.to_owned()));
        (self.views.len() - 1) as u32
    }

    /// 侧栏页面（插件，页面）的视图序号，尚未登记时为 `None`。
    pub(crate) fn view_of(&self, plugin: &str, page: &str) -> Option<u32> {
        (self.views.iter())
            .position(|(p, id)| p == plugin && id == page)
            .map(|at| at as u32)
    }

    /// 序号为 `id` 的侧栏视图对应的插件和页面。
    pub(crate) fn view(&self, id: u32) -> Option<(&str, &str)> {
        let (plugin, page) = self.views.get(id as usize)?;
        Some((plugin, page))
    }
}

impl App {
    /// 返回标签 `doc` 中的插件页面。
    pub(crate) fn plugin_page(&self, doc: DocumentId) -> Option<&PluginPage> {
        self.plugins.as_ref()?.pages.get(doc)
    }

    /// 返回第 `index` 个标签在名字旁标注的小字，只有另有同名标签时才有：文件标签为区分所需的
    /// 上级目录，插件页面为所属插件的名称。
    pub(crate) fn tab_hint(&self, index: usize) -> Option<String> {
        let docs = self.editor.tabs();
        if let Some(folder) = crate::app::workspace::tab_names::tab_folder(docs, index) {
            return Some(folder);
        }
        let doc = docs.get(index)?;
        let page = self.plugin_page(doc.id)?;
        let name = doc.name();
        (docs
            .iter()
            .any(|other| other.id != doc.id && other.name() == name))
        .then(|| self.plugin_display_name(&page.plugin))
    }

    /// 返回标签 `doc` 中的插件页面，可修改。
    pub(crate) fn plugin_page_mut(&mut self, doc: DocumentId) -> Option<&mut PluginPage> {
        self.plugins.as_mut()?.pages.get_mut(doc)
    }

    /// 同 [`App::open_page_tab`]，打开不显示文件的页面。
    #[cfg(test)]
    pub(crate) fn open_plugin_page(
        &mut self,
        plugin: &str,
        page: &str,
        title: &str,
    ) -> Option<(DocumentId, bool)> {
        self.open_page_tab(plugin, page, None, title)
    }

    /// 打开插件 `plugin` 的页面 `page` 并切换过去，标签上显示 `title`，返回标签的文档标识和
    /// 是否新开了标签。`file` 为文件页面所示的文件（编辑器中的文档路径），每个文件一个标签，
    /// 为 `None` 时页面只有一个标签。
    ///
    /// 页面已经打开时切换到它所在的标签。新页面的状态为 [`PageState::Starting`]。插件功能
    /// 关闭时返回 `None`。
    pub(crate) fn open_page_tab(
        &mut self,
        plugin: &str,
        page: &str,
        file: Option<&Path>,
        title: &str,
    ) -> Option<(DocumentId, bool)> {
        let plugins = self.plugins.as_mut()?;
        let documents = &self.editor.documents;
        plugins
            .pages
            .pages
            .retain(|open| open.sidebar || documents.iter().any(|doc| doc.id == open.doc));
        let existing = plugins.pages.find(plugin, page, file);
        self.close_settings();
        let (doc, opened) = match existing
            .and_then(|doc| (self.editor.documents.iter()).position(|d| d.id == doc))
        {
            Some(index) => {
                self.activate_tab(index);
                (self.editor.documents[index].id, false)
            }
            None => {
                let index = self.editor.open_page(title);
                let doc = self.editor.documents[index].id;
                let plugins = self.plugins.as_mut()?;
                plugins.pages.pages.push(PluginPage {
                    doc,
                    sidebar: false,
                    plugin: plugin.to_owned(),
                    page: page.to_owned(),
                    file: file.map(Path::to_path_buf),
                    state: PageState::Starting,
                    scroll: 0.0,
                    focus: None,
                    inputs: Vec::new(),
                    view: PageView::default(),
                    controls: Controls::default(),
                });
                (doc, true)
            }
        };
        self.set_focus(Focus::Editor);
        self.relayout();
        self.request_redraw();
        Some((doc, opened))
    }

    /// 去掉标签 `doc` 中的插件页面，并告诉插件页面已关闭。插件打开的差异标签同样告诉插件。
    /// 两者都不是时不做什么。
    pub(crate) fn forget_plugin_page(&mut self, doc: DocumentId) {
        self.code_diff_closed(doc);
        let Some(page) = self.plugins.as_mut().and_then(|p| p.pages.remove(doc)) else {
            return;
        };
        self.page_tab_event(&page.plugin, &page.page, Some(doc), PageEvent::Closed);
    }

    /// 标签 `doc` 中的文件页面所示的文件，不是文件页面时为 `None`。
    pub(crate) fn plugin_page_file(&self, doc: DocumentId) -> Option<&Path> {
        self.plugin_page(doc)?.file.as_deref()
    }
}
