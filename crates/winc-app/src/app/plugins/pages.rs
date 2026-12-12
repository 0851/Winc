//! 代码插件的页面标签：页面内容的模型和窗口中打开的页面。

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};

use winc_config::Json;
use winc_editor::DocumentId;

use super::*;

pub(crate) mod controls;
mod media;
mod shown;
mod tree;
pub(super) use tree::after_removal;
mod typeset;

use controls::{Controls, InputKind};

pub(crate) use media::{
    Anim, Blob, DEFAULT_FRAME_MS, Hotspot, MAX_BOX, MAX_FRAMES, MAX_HOTSPOTS, MAX_IMAGE,
    MAX_PIXELS, MAX_SVG, MIN_FRAME_MS, Media, MediaSource, Repeat,
};
pub(crate) use shown::{AnimState, MAX_SPAN_LINKS, PageView, link_index, link_key};
pub(crate) use tree::{
    MAX_CONTROLS, MAX_DEPTH, MAX_INPUTS, MAX_METADATA, MAX_NODES, MAX_PAGE_TEXT, NodeKind, Nodes,
    PageNode, PageTree, RichText, Span, SpanColor, SpanStyle, Tone, tabs_key,
};
pub(crate) use typeset::{
    Cell, ImageRef, MAX_CELL_TEXT, MAX_MARKDOWN, MAX_MATH, MAX_PAGE_CELLS, MAX_TABLE_CELLS,
    MAX_TABLE_COLUMNS, TableSpec, Typeset,
};

/// 网址链接的焦点键前缀。按钮和标识链接的焦点键就是插件给出的标识，标识不会以这个字符开头。
pub(crate) const URL_KEY: char = '\0';
/// 普通输入框的字符数上限。
pub(crate) const MAX_FIELD_TEXT: usize = 10_000;
/// 代码框语法着色的字符数上限。
pub(crate) const MAX_HIGHLIGHT: usize = 50_000;
/// 代码框显示的行数上限。
pub(crate) const MAX_LINES: usize = 30;
/// 可编辑代码框的字符数上限。
pub(crate) const MAX_CODE_TEXT: usize = 100_000;

/// 链接被点击时的去向。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum LinkTarget {
    /// 用系统的默认应用打开网址。
    Url(Arc<str>),
    /// 像按钮一样把标识发回插件。
    Click(Arc<str>),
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

/// 文件页面的编辑归属。脱离进程的页面只保留本地内容。
#[derive(Debug, Clone, Default)]
pub(super) enum Editing {
    #[default]
    Inactive,
    Active(Option<Arc<std::collections::HashSet<String>>>),
    Detached,
}

impl Editing {
    /// 播放进度始终是临时状态。
    pub(super) fn control(&self, id: &str, widget: Option<&controls::Widget>) -> bool {
        use controls::Widget;
        match widget {
            Some(Widget::Play { .. }) => false,
            Some(Widget::Check { .. } | Widget::Select { .. }) => self.persists(id, true),
            _ => self.persists(id, false),
        }
    }

    /// 声明了持久化控件时只记录列出的标识。
    pub(super) fn persists(&self, id: &str, default: bool) -> bool {
        match self {
            Self::Active(ids) => ids.as_ref().map_or(default, |ids| ids.contains(id)),
            Self::Detached => default,
            Self::Inactive => false,
        }
    }
}

/// 文件页面在工作线程上读写的磁盘版本。
pub(super) type DiskVersion = Arc<std::sync::Mutex<Option<winc_backend::fs::Metadata>>>;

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
    /// 文件页面的编辑状态。
    pub(super) editing: Editing,
    /// 首次读取文件时记录版本，成功写入后更新。
    pub(super) disk: Option<DiskVersion>,
    /// 同一次运行留下的页面共享停止时的图片库。
    pub(super) frozen: Option<Arc<code::assets::Assets>>,
    /// 插件最近提交的恢复文本。
    pub(in crate::app) checkpoint: Option<Arc<str>>,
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
    /// 代码框的语言，普通输入框没有语言。
    pub language: Option<Arc<str>>,
    /// 输入框创建或文字改变时更新的版本号。
    pub revision: u64,
    /// 禁用时保留文字和撤销记录。
    pub disabled: bool,
}

impl PageField {
    /// 文字变化后使所有窗格的旧排版失效。
    pub(super) fn edited(&mut self) {
        self.revision = tree::next_revision();
    }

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
            language: language.cloned(),
            revision: tree::next_revision(),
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
    /// 新内容须保留正在组字的输入框、输入类型和可见性。
    pub(super) fn keeps_input(&self, tree: &PageTree) -> bool {
        let Some(id) = self.focus.as_deref() else {
            return false;
        };
        let Some(NodeKind::Input {
            caption,
            kind,
            multiline,
            language,
            ..
        }) = tree.visible(id, &self.view).map(|node| &node.kind)
        else {
            return false;
        };
        !caption.disabled
            && self.inputs.iter().any(|field| {
                field.id == id
                    && field.kind == *kind
                    && field.field.is_multiline() == *multiline
                    && field.language.is_some() == language.is_some()
            })
    }

    /// 事件是否修改持久内容。
    pub(super) fn edits(&self, event: &PageEvent) -> bool {
        match event {
            PageEvent::Input { id, .. } => self.editing.persists(id, true),
            PageEvent::Click(id) | PageEvent::Submit { id, .. } => self.editing.persists(id, false),
            PageEvent::Change { id, .. } => self.editing.control(id, self.widget(id)),
            _ => false,
        }
    }

    /// 页面内容是否只由本窗口保留。
    pub(super) fn detached(&self) -> bool {
        matches!(self.editing, Editing::Detached)
    }

    /// 让输入框的状态与内容对应：新出现的标识按取值创建输入框，内容中已没有的标识去掉输入框。
    ///
    /// 已有的输入框保留用户的文字和撤销记录，内容中的取值只用作初始文字，插件要改写文字时用
    /// [`PluginPage::set_input`]。单行与多行切换时按现有文字重建输入框，换成单行时换行变为
    /// 空格。未显示的标签页中的输入框同样保留。作废的标签组选择一并去掉（见
    /// [`PluginPage::sync_view`]）。页面没有内容时不做什么。
    pub(crate) fn sync_inputs(&mut self) {
        self.sync_view();
        self.sync_fields();
    }

    /// 核对输入框的标识和类型，移除后重新出现的同名输入框使用新的初值。
    pub(super) fn sync_fields(&mut self) {
        let PageState::Ready(tree) = &self.state else {
            return;
        };
        self.inputs.retain(|input| {
            matches!(
                tree.find(&input.id).map(|n| &n.kind),
                Some(NodeKind::Input { .. })
            )
        });
        for (id, node) in tree.inputs() {
            let NodeKind::Input {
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
            let Some(input) = self.inputs.iter_mut().find(|input| input.id == id) else {
                self.inputs.push(create());
                continue;
            };
            input.disabled = caption.disabled;
            if input.language.is_some() != language.is_some() {
                *input = create();
                continue;
            }
            input.language.clone_from(language);
            if input.field.is_multiline() != *multiline || input.kind != *kind {
                let text = match multiline {
                    true => input.field.text().to_owned(),
                    false => input.field.text().replace('\n', " "),
                };
                input.kind = *kind;
                input.field = new_field(&text, *multiline, *kind);
                input.edited();
            }
        }
    }

    /// 把普通输入框 `id` 的文字换成 `value`，尚未发出的改动作废。单行输入框中的换行变为
    /// 空格。标识不存在或指向代码框时返回假。
    pub(crate) fn set_input(&mut self, id: &str, value: &str) -> bool {
        let Some(input) = self
            .inputs
            .iter_mut()
            .find(|input| input.id == id && input.language.is_none())
        else {
            return false;
        };
        let value = match input.field.is_multiline() {
            true => Cow::Borrowed(value),
            false => Cow::Owned(value.replace('\n', " ")),
        };
        if input.field.is_multiline() {
            self.view.geometry += 1;
        }
        input.field.set_text(&value);
        input.edited();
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
        let PageState::Ready(tree) = &self.state else {
            return None;
        };
        if !key.starts_with(URL_KEY) {
            let id = if tree.contains(key) {
                key
            } else {
                key.strip_suffix(controls::HIGH)?
            };
            let node = tree.visible(id, &self.view)?;
            return match &node.kind {
                NodeKind::Control(caption, widget)
                    if !caption.disabled && (id == key || widget.range()) =>
                {
                    Some(PageAction::Control)
                }
                NodeKind::Button {
                    disabled: false, ..
                }
                | NodeKind::Link { url: None, .. }
                    if id == key =>
                {
                    Some(PageAction::Click(id.into()))
                }
                NodeKind::Input { caption, .. } if !caption.disabled && id == key => {
                    Some(PageAction::Field)
                }
                NodeKind::Tabs { .. } if id == key => Some(PageAction::Tabs),
                NodeKind::Anim(_) if id == key => Some(PageAction::Anim),
                _ => None,
            };
        }
        let stops = self.focus_stops();
        let (_, action) = stops.into_iter().find(|(other, _)| other == key)?;
        Some(action)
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

/// 同一进程下的标签和内嵌图片用量，共用同一棵树时只计一次。
#[derive(Default, Debug)]
struct Directory {
    tabs: HashMap<String, BTreeSet<u64>>,
    trees: HashMap<u64, usize>,
    frozen: HashMap<u64, usize>,
    bytes: usize,
}

impl Directory {
    fn retain_assets(&mut self, assets: &code::assets::Assets) {
        let count = self.frozen.entry(assets.revision()).or_default();
        if *count == 0 {
            self.bytes += assets.bytes();
        }
        *count += 1;
    }

    fn attach(&mut self, state: &PageState) {
        if let PageState::Ready(tree) = state
            && tree.image_bytes() != 0
        {
            let count = self.trees.entry(tree.revision).or_default();
            if *count == 0 {
                self.bytes += tree.image_bytes();
            }
            *count += 1;
        }
    }

    fn detach(&mut self, state: &PageState) {
        if let PageState::Ready(tree) = state
            && let Some(count) = self.trees.get_mut(&tree.revision)
        {
            *count -= 1;
            if *count == 0 {
                self.trees.remove(&tree.revision);
                self.bytes -= tree.image_bytes();
            }
        }
    }
}

/// 窗口中打开的全部插件页面。
#[derive(Debug, Default)]
pub(crate) struct PluginPages {
    pages: Vec<PluginPage>,
    positions: HashMap<DocumentId, usize>,
    directory: HashMap<String, Directory>,
    edited: HashSet<DocumentId>,
    queued: HashMap<(DocumentId, Arc<str>, &'static str), usize>,
    /// 文件索引随页面增减，分块请求不遍历其他标签。
    files: BTreeMap<String, BTreeMap<PathBuf, std::collections::BTreeSet<u64>>>,
    /// 是否有输入框或控件的改动尚未发出，见 [`PageField::changed`] 和
    /// [`PluginPages::queue_change`]。
    pub pending: bool,
    /// 最近获得键盘输入的页面输入框所在的页面，侧栏页面据此与当前标签中的页面区分。
    pub typing: Option<DocumentId>,
    /// 按声明顺序排列的侧栏视图和各视图的页面。
    pub(super) sidebar_views: Vec<crate::layout::SidebarView>,
    /// 按视图序号查找插件标识和页面声明。
    pub(super) views: std::collections::HashMap<u32, (String, code::CodePage)>,
    /// 下一个新侧栏页面的视图序号。
    pub(super) next_view: u32,
    /// 尚未发出的控件改动：（标签，控件标识，属性，值），同一控件的同一属性只留最新的值。
    changes: Vec<(DocumentId, Arc<str>, &'static str, Json)>,
}

/// 尚未发出的一项控件改动：（标签，插件，页面，事件）。
pub(crate) type PendingChange = (DocumentId, String, String, PageEvent);

impl PluginPages {
    /// 限制本窗口同时保留的页面和恢复副本总数。
    pub(super) fn full(&self) -> bool {
        self.pages.len() >= code::MAX_PAGES
    }

    /// 登记页面，恢复的标签沿用原编号，按编号插入。
    pub(super) fn register_tab(
        &mut self,
        doc: DocumentId,
        plugin: &str,
        page: &str,
        file: Option<&Path>,
    ) {
        if let Some(file) = file {
            self.files
                .entry(plugin.to_owned())
                .or_default()
                .entry(file.to_owned())
                .or_default()
                .insert(doc.0);
        }
        self.directory
            .entry(plugin.into())
            .or_default()
            .tabs
            .entry(page.into())
            .or_default()
            .insert(doc.0);
        let index = self.pages.partition_point(|open| open.doc.0 < doc.0);
        self.pages.insert(
            index,
            PluginPage {
                doc,
                sidebar: false,
                plugin: plugin.to_owned(),
                page: page.to_owned(),
                file: file.map(Path::to_path_buf),
                editing: Editing::Inactive,
                disk: file.map(|_| DiskVersion::default()),
                frozen: None,
                checkpoint: None,
                state: PageState::Starting,
                scroll: 0.0,
                focus: None,
                inputs: Vec::new(),
                view: PageView::default(),
                controls: Controls::default(),
            },
        );
        self.reindex(index);
    }

    fn reindex(&mut self, from: usize) {
        for (i, page) in self.pages.iter().enumerate().skip(from) {
            self.positions.insert(page.doc, i);
        }
    }

    /// 记下标签 `doc` 中控件 `id` 的属性 `property` 改为 `value`，留待合并发送。
    pub(crate) fn queue_change(
        &mut self,
        doc: DocumentId,
        id: Arc<str>,
        property: &'static str,
        value: Json,
    ) {
        let position = self
            .queued
            .entry((doc, id.clone(), property))
            .or_insert(self.changes.len());
        if let Some(change) = self.changes.get_mut(*position) {
            change.3 = value;
        } else {
            self.changes.push((doc, id, property, value));
        }
        self.pending = true;
    }

    /// 只取出即将关闭的页面上的事件，其他页面继续合并。
    fn closing_events(&mut self, doc: DocumentId) -> Vec<PageEvent> {
        let mut events = Vec::new();
        if !self.pending {
            return events;
        }
        if let Some(page) = self.get_mut(doc) {
            for input in &mut page.inputs {
                if std::mem::take(&mut input.changed) {
                    events.push(PageEvent::Input {
                        id: input.id.clone(),
                        value: input.field.text().to_owned(),
                    });
                }
            }
        }
        self.changes.retain(|(owner, id, property, value)| {
            if *owner != doc {
                return true;
            }
            events.push(PageEvent::Change {
                id: id.to_string(),
                property,
                value: value.clone(),
            });
            false
        });
        self.queued.clear();
        self.queued.extend(
            self.changes
                .iter()
                .enumerate()
                .map(|(i, (doc, id, property, _))| ((*doc, id.clone(), *property), i)),
        );
        events
    }

    /// 取出尚未发出的控件改动，标签已关闭的改动被丢弃。
    pub(crate) fn take_value_changes(&mut self) -> Vec<PendingChange> {
        self.queued.clear();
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
        for doc in self.edited.drain() {
            let Some(page) = self
                .positions
                .get(&doc)
                .and_then(|&i| self.pages.get_mut(i))
            else {
                continue;
            };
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

    /// 删除标签组的子节点前，将待发送的选择换算为删除后的序号。
    pub(super) fn remap_selection(&mut self, plugin: &str, page: &str, tab: Option<u64>, id: &str) {
        if self.queued.is_empty() {
            return;
        }
        for doc in self.targets(plugin, page, tab) {
            let Some(PluginPage {
                state: PageState::Ready(tree),
                ..
            }) = self.get(doc)
            else {
                continue;
            };
            let Some((group, at, count, accordion)) = tree.tab_removal(id) else {
                continue;
            };
            if let Some(&pos) = self.queued.get(&(doc, group.into(), "selected")) {
                let value = &mut self.changes[pos].3;
                let selected = value.as_number().map(|n| n as u16);
                *value = after_removal(selected, at, count, accordion)
                    .map_or(Json::Null, |i| Json::Number(f64::from(i)));
            }
        }
    }

    /// 登记有文字变化的页面。
    pub(super) fn field_changed(&mut self, doc: DocumentId) {
        self.edited.insert(doc);
        self.pending = true;
    }

    /// 指定标签直接定位，广播只访问对应声明的标签。
    pub(super) fn targets(&self, plugin: &str, page: &str, tab: Option<u64>) -> Vec<DocumentId> {
        let Some(ids) = self.directory.get(plugin).and_then(|d| d.tabs.get(page)) else {
            return Vec::new();
        };
        let active = |id: &DocumentId| self.get(*id).is_some_and(|p| !p.detached());
        if let Some(id) = tab {
            return Some(DocumentId(id))
                .filter(|doc| ids.contains(&id) && active(doc))
                .into_iter()
                .collect();
        }
        ids.iter().copied().map(DocumentId).filter(active).collect()
    }

    /// 排除即将替换的所有引用后，其余树仍需保留的图片字节数。
    pub(super) fn retained_bytes(&self, plugin: &str, replacing: &[DocumentId]) -> usize {
        let Some(dir) = self.directory.get(plugin) else {
            return 0;
        };
        if dir.bytes == 0 || replacing.is_empty() {
            return dir.bytes;
        }
        let mut counts = HashMap::new();
        let mut kept = dir.bytes;
        for &doc in replacing {
            if let Some(PluginPage {
                state: PageState::Ready(tree),
                ..
            }) = self.get(doc)
                && tree.image_bytes() != 0
            {
                let n = counts.entry(tree.revision).or_insert(0);
                *n += 1;
                if dir.trees.get(&tree.revision) == Some(n) {
                    kept -= tree.image_bytes();
                }
            }
        }
        kept
    }

    /// 切换页面内容时同步图片用量。
    pub(super) fn install(&mut self, doc: DocumentId, state: PageState) -> Option<&mut PluginPage> {
        let at = self.index(doc)?;
        let page = &mut self.pages[at];
        let dir = self.directory.get_mut(&page.plugin)?;
        dir.detach(&page.state);
        dir.attach(&state);
        page.state = state;
        Some(page)
    }

    /// 同一次运行的图片库只计费一次，最后一个引用关闭时释放。
    pub(super) fn freeze(&mut self, doc: DocumentId, assets: Arc<code::assets::Assets>) {
        let Some(at) = self.index(doc) else { return };
        let page = &mut self.pages[at];
        let dir = self.directory.entry(page.plugin.clone()).or_default();
        dir.retain_assets(&assets);
        page.frozen = Some(assets);
    }

    /// 路径或标签次序发生变化时重建文件索引。
    pub(super) fn index_files(&mut self) {
        self.files.clear();
        self.directory.clear();
        self.positions.clear();
        self.reindex(0);
        for page in &self.pages {
            let dir = self.directory.entry(page.plugin.clone()).or_default();
            dir.tabs
                .entry(page.page.clone())
                .or_default()
                .insert(page.doc.0);
            dir.attach(&page.state);
            if let Some(assets) = &page.frozen {
                dir.retain_assets(assets);
            }
            if let Some(file) = &page.file {
                self.files
                    .entry(page.plugin.clone())
                    .or_default()
                    .entry(file.clone())
                    .or_default()
                    .insert(page.doc.0);
            }
        }
    }

    /// 未指定标签时只能为唯一的文件页面记录读取版本。
    pub(super) fn unique_file(&self, plugin: &str, file: &Path) -> bool {
        self.files
            .get(plugin)
            .and_then(|files| files.get(file))
            .is_none_or(|tabs| tabs.len() == 1)
    }

    /// 按发起请求的进程和文件位置查找页面。
    pub(super) fn file_page(&self, plugin: &str, file: &Path) -> Option<&PluginPage> {
        self.get(DocumentId(*self.files.get(plugin)?.get(file)?.first()?))
    }

    /// 停用模块时只保留脱离进程的页面。
    pub(super) fn detached_pages(self) -> Option<Self> {
        let pages: Vec<_> = self
            .pages
            .into_iter()
            .filter(PluginPage::detached)
            .collect();
        (!pages.is_empty()).then(|| {
            let mut kept = Self {
                pages,
                ..Self::default()
            };
            kept.index_files();
            kept
        })
    }

    /// 依次返回打开着的全部页面。
    pub(crate) fn iter(&self) -> impl Iterator<Item = &PluginPage> {
        self.pages.iter()
    }

    /// 依次返回打开着的全部页面，可修改。
    pub(crate) fn iter_mut(&mut self) -> impl Iterator<Item = &mut PluginPage> {
        self.pages.iter_mut()
    }

    /// 标签和侧栏页面都按文档标识的分配顺序追加。
    fn index(&self, doc: DocumentId) -> Option<usize> {
        self.positions.get(&doc).copied()
    }

    /// 返回标签 `doc` 中的页面。
    pub(crate) fn get(&self, doc: DocumentId) -> Option<&PluginPage> {
        self.pages.get(self.index(doc)?)
    }

    /// 返回标签 `doc` 中的页面，可修改。
    pub(crate) fn get_mut(&mut self, doc: DocumentId) -> Option<&mut PluginPage> {
        let index = self.index(doc)?;
        self.pages.get_mut(index)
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
    #[cfg(test)]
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
            .filter(move |page| page.plugin == plugin && !page.detached())
    }

    /// 按插件索引访问页面，包含已脱离进程但仍持有内容的标签。
    pub(super) fn of_plugin(&self, plugin: &str) -> impl Iterator<Item = &PluginPage> {
        self.directory
            .get(plugin)
            .into_iter()
            .flat_map(|d| d.tabs.values().flatten())
            .filter_map(|&id| self.get(DocumentId(id)))
    }

    /// 插件 `plugin` 是否还有打开着的页面。
    pub(crate) fn any_of(&self, plugin: &str) -> bool {
        self.of_plugin(plugin).any(|page| !page.detached())
    }

    /// 去掉标签 `doc` 中的页面并返回它。
    pub(crate) fn remove(&mut self, doc: DocumentId) -> Option<PluginPage> {
        let at = self.positions.remove(&doc)?;
        let removed = self.pages.remove(at);
        self.reindex(at);
        self.edited.remove(&doc);
        if let Some(dir) = self.directory.get_mut(&removed.plugin) {
            dir.detach(&removed.state);
            if let Some(assets) = &removed.frozen
                && let Some(count) = dir.frozen.get_mut(&assets.revision())
            {
                *count -= 1;
                if *count == 0 {
                    dir.frozen.remove(&assets.revision());
                    dir.bytes -= assets.bytes();
                }
            }
            if let Some(ids) = dir.tabs.get_mut(&removed.page) {
                ids.remove(&doc.0);
                if ids.is_empty() {
                    dir.tabs.remove(&removed.page);
                }
            }
            if dir.tabs.is_empty() {
                self.directory.remove(&removed.plugin);
            }
        }
        if let Some(path) = &removed.file
            && let Some(files) = self.files.get_mut(&removed.plugin)
            && let Some(ids) = files.get_mut(path)
        {
            ids.remove(&doc.0);
            if ids.is_empty() {
                files.remove(path);
            }
            if files.is_empty() {
                self.files.remove(&removed.plugin);
            }
        }
        Some(removed)
    }

    /// 加入侧栏页面 `page`。
    pub(crate) fn push_sidebar(&mut self, page: PluginPage) {
        self.positions.insert(page.doc, self.pages.len());
        let dir = self.directory.entry(page.plugin.clone()).or_default();
        dir.tabs
            .entry(page.page.clone())
            .or_default()
            .insert(page.doc.0);
        dir.attach(&page.state);
        self.pages.push(page);
    }

    /// 插件 `plugin` 的侧栏页面 `page` 的标识，尚未显示过时为 `None`。
    pub(crate) fn sidebar(&self, plugin: &str, page: &str) -> Option<DocumentId> {
        self.directory
            .get(plugin)?
            .tabs
            .get(page)?
            .iter()
            .copied()
            .map(DocumentId)
            .find(|&doc| self.get(doc).is_some_and(|p| p.sidebar))
    }

    /// 侧栏页面当前登记的视图序号。
    pub(super) fn view_of(&self, plugin: &str, page: &str) -> Option<u32> {
        self.views
            .iter()
            .find_map(|(&id, (owner, spec))| (owner == plugin && spec.id == page).then_some(id))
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
        let before = plugins.pages.pages.len();
        plugins
            .pages
            .pages
            .retain(|open| open.sidebar || self.editor.page_index(open.doc).is_some());
        if before != plugins.pages.pages.len() {
            plugins.pages.index_files();
        }
        let existing = plugins.pages.find(plugin, page, file);
        self.close_settings();
        let (doc, opened) = match existing.and_then(|doc| self.editor.page_index(doc)) {
            Some(index) => {
                self.activate_tab(index);
                (self.editor.documents[index].id, false)
            }
            None => {
                if self.plugins.as_ref()?.pages.full() {
                    self.notify(
                        NoticeKind::Error,
                        t!("plugin-page-limit", count = code::MAX_PAGES),
                    );
                    return None;
                }
                let index = self.editor.open_page(title);
                let doc = self.editor.documents[index].id;
                let plugins = self.plugins.as_mut()?;
                plugins.pages.register_tab(doc, plugin, page, file);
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
        let Some(plugins) = self.plugins.as_mut() else {
            return;
        };
        let Some(page) = plugins.pages.get(doc) else {
            return;
        };
        let (plugin, name) = (page.plugin.clone(), page.page.clone());
        for event in plugins.pages.closing_events(doc) {
            self.page_tab_event(&plugin, &name, Some(doc), event);
        }
        let Some(page) = self.plugins.as_mut().and_then(|p| {
            p.timers.take_players(doc);
            p.pages.remove(doc)
        }) else {
            return;
        };
        if !page.detached() {
            self.page_tab_event(&page.plugin, &page.page, Some(doc), PageEvent::Closed);
        } else if !self.plugins_enabled()
            && self
                .plugins
                .as_ref()
                .is_some_and(|p| p.pages.pages.is_empty())
        {
            self.plugins = None;
        }
    }

    /// 标签 `doc` 中的文件页面所示的文件，不是文件页面时为 `None`。
    pub(crate) fn plugin_page_file(&self, doc: DocumentId) -> Option<&Path> {
        self.plugin_page(doc)?.file.as_deref()
    }
}
