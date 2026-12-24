//! 本地文件与目录增量修改历史：文件与目录改动录制、左侧历史面板、时间线标签页、与本地并排 Diff 及单文件/目录恢复。
//!
//! 记录 Winc 内部改动（保存、自动保存、格式化保存、新建、重命名、移动、复制、删除、全局替换与历史
//! 恢复），并可按 `localHistory.trackExternalChanges` 开关追踪外部程序触发的磁盘修改；严格遵循工作区
//! 排除规则、`.gitignore` 与存储目录自排除；总开关默认关闭，关闭时不创建任何历史目录，零磁盘开销。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use cpui_render::Rect;
use winc_config::Config;
use winc_editor::diff_view::{DiffBanner, DiffSide, DiffView};
use winc_editor::{Changes, DocumentId, display_name, rules_for};
use winc_history::{
    ChangeSource, DeleteSnapshot, DirRevisionSummary, FileEventKind, FileHistoryEntry,
    HistoryFilter, HistoryOp, HistoryQuery, HistorySettings, HistoryStore, LocalDiffKind,
    LocalTreeDiffEntry, normalize_rel_path,
};
use winc_i18n::t;
use winit::keyboard::{Key, NamedKey};

use super::*;
use crate::app::workspace::outline::{OUTLINE_HEADER, OUTLINE_MIN};
use crate::field::TextField;

/// 本地历史时间线单行高度（逻辑像素，标签页与滚轮共用）。
pub(crate) const LOCAL_HISTORY_ROW_H: f32 = 34.0;

/// 左侧文件面板本地历史分节的默认展开高度（逻辑像素）。
const PANEL_DEFAULT_HEIGHT: f32 = 176.0;
/// 左侧文件面板本地历史分节列表最小高度（逻辑像素）。
const PANEL_MIN_HEIGHT: f32 = 72.0;
/// 左侧文件面板分节底部留白（逻辑像素）。
const PANEL_BOTTOM_PAD: f32 = 4.0;
/// 为文件树保留的最小高度（逻辑像素）。
const TREE_MIN_KEEP: f32 = winc_theme::TREE_ROW * 3.0;

/// 左侧文件面板「本地历史」分节上的可点击目标。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalHistoryPanelTarget {
    /// 分节标题行（点击折叠/展开）。
    Header,
    /// 标题行右侧「打开完整历史」按钮。
    OpenFull,
    /// 时间线第 `usize` 项（单击直接与当前本地内容对比）。
    Row(usize),
    /// 行内「与当前内容对比」按钮。
    RowCompare(usize),
    /// 行内「回退到此版本」按钮。
    RowRestore(usize),
}

/// 左侧文件面板底部的「本地历史」分节状态。
pub(crate) struct LocalHistoryPanelState {
    /// 是否折叠（默认展开，在启用本地历史时可见）。
    pub collapsed: bool,
    /// 展开时列表高度（逻辑像素）。
    pub height: f32,
    /// 列表纵向滚动偏移（逻辑像素）。
    pub scroll: f32,
    /// 当前面板聚焦的工作区根与作用域（自动跟随活动文件或文件树选中项）。
    pub scope: Option<(PathBuf, LocalHistoryScope)>,
    /// 标题栏展示的目标名称（文件名或目录名）。
    pub target_name: String,
    /// 单文件历史时间线（倒序）。
    pub file_entries: Vec<FileHistoryEntry>,
    /// 目录历史时间线（倒序）。
    pub dir_revisions: Vec<DirRevisionSummary>,
    /// 当前选中行下标。
    pub selected: Option<usize>,
    /// 数据版本号（任意写入/配置变化递增，用于轻量按需刷新）。
    pub generation: u64,
    /// 上次同步时的数据版本号。
    synced_gen: u64,
}

impl Default for LocalHistoryPanelState {
    fn default() -> Self {
        Self {
            collapsed: false,
            height: PANEL_DEFAULT_HEIGHT,
            scroll: 0.0,
            scope: None,
            target_name: String::new(),
            file_entries: Vec::new(),
            dir_revisions: Vec::new(),
            selected: None,
            generation: 1,
            synced_gen: 0,
        }
    }
}

impl LocalHistoryPanelState {
    /// 当前展示的条数。
    pub fn len(&self) -> usize {
        match &self.scope {
            Some((_, LocalHistoryScope::File { .. })) => self.file_entries.len(),
            Some((_, LocalHistoryScope::Dir { .. })) => self.dir_revisions.len(),
            None => 0,
        }
    }
}

/// 本地历史视图的作用域：单文件或目录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalHistoryScope {
    /// 单文件历史（工作区相对 POSIX 路径）。
    File {
        /// 相对于工作区根的 POSIX 路径。
        rel_path: String,
    },
    /// 目录历史（空字符串表示整个工作区根目录）。
    Dir {
        /// 相对于工作区根的 POSIX 目录路径。
        rel_path: String,
    },
}

/// 本地历史视图右侧面板展示的模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalHistoryMode {
    /// 查看所选修订的详细变更。
    RevisionChanges,
    /// 将所选时间点与当前本地磁盘文件/目录逐项对比。
    CompareWithLocal,
}

/// 本地历史标签页中可点击的目标。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalHistoryTarget {
    /// 过滤输入框。
    FilterInput,
    /// 「该次变更」模式页签。
    ModeChanges,
    /// 「与当前本地对比」模式页签。
    ModeCompareLocal,
    /// 「与本地对比」操作按钮。
    ActionDiffLocal,
    /// 「与上一版对比」操作按钮（单文件视图）。
    ActionDiffPrev,
    /// 「添加标签」按钮。
    ActionLabel,
    /// 「恢复此版本」或「回滚此目录」按钮。
    ActionRestore,
    /// 左侧时间线中的第 `usize` 项。
    TimelineRow(usize),
    /// 右侧变更或本地差异列表中的第 `usize` 项。
    DetailRow(usize),
    /// 右侧单条已删/修改项的快捷恢复按钮。
    DetailRestore(usize),
}

/// 单帧绘制时记录的本地历史交互命中区域。
#[derive(Debug, Default)]
pub struct LocalHistoryHits {
    /// 可点击目标与对应矩形。
    pub items: Vec<(Rect, LocalHistoryTarget)>,
    /// 左侧列表可视区域（用于滚轮分发）。
    pub left_area: Rect,
    /// 右侧详情可视区域（用于滚轮分发）。
    pub right_area: Rect,
}

/// 一个打开的本地历史标签页状态。
pub struct LocalHistoryTab {
    /// 所属本地工作区根目录。
    pub workspace_root: PathBuf,
    /// 查询范围（单文件或目录）。
    pub scope: LocalHistoryScope,
    /// 右侧展示模式。
    pub mode: LocalHistoryMode,
    /// 搜索过滤输入框。
    pub filter: TextField,
    /// 过滤输入框是否处于输入焦点。
    pub filter_focused: bool,
    /// 正在输入的手动标签输入框（点击「添加标签」时展开）。
    pub label_input: Option<TextField>,
    /// 单文件历史列表（倒序）。
    pub file_entries: Vec<FileHistoryEntry>,
    /// 目录历史列表（倒序）。
    pub dir_revisions: Vec<DirRevisionSummary>,
    /// 当前左侧选中的时间线行下标。
    pub selected: usize,
    /// 目录模式下所选时间点与当前本地磁盘的对比结果。
    pub local_diff: Vec<LocalTreeDiffEntry>,
    /// 右侧选中的详情行下标。
    pub right_selected: Option<usize>,
    /// 左侧列表滚动偏移（逻辑像素）。
    pub left_scroll: f32,
    /// 右侧列表滚动偏移（逻辑像素）。
    pub right_scroll: f32,
}

impl LocalHistoryTab {
    /// 返回当前列表总条数。
    pub fn len(&self) -> usize {
        match self.scope {
            LocalHistoryScope::File { .. } => self.file_entries.len(),
            LocalHistoryScope::Dir { .. } => self.dir_revisions.len(),
        }
    }

    /// 返回当前选中的单文件历史记录。
    pub fn selected_file(&self) -> Option<&FileHistoryEntry> {
        match self.scope {
            LocalHistoryScope::File { .. } => self.file_entries.get(self.selected),
            LocalHistoryScope::Dir { .. } => None,
        }
    }

    /// 返回当前选中的目录修订摘要。
    pub fn selected_dir(&self) -> Option<&DirRevisionSummary> {
        match self.scope {
            LocalHistoryScope::Dir { .. } => self.dir_revisions.get(self.selected),
            LocalHistoryScope::File { .. } => None,
        }
    }
}

/// 应用层持有的本地修改历史状态。
#[derive(Default)]
pub(crate) struct LocalHistoryState {
    /// 已打开的本机工作区存储实例（键为规范化工作区根目录）。
    stores: HashMap<PathBuf, HistoryStore>,
    /// 缓存的工作区项目配置（由 `apply_exclude` 与配置变更事件刷新，避免在右键与保存热路径重复读盘）。
    project_configs: HashMap<PathBuf, Option<Config>>,
    /// 各本地历史标签页状态（键为 `DocumentId`）。
    pub(crate) tabs: HashMap<DocumentId, LocalHistoryTab>,
    /// 已打开本机文件的首次保存前基线内容缓存（保证首次保存也能立即对比与还原）。
    baselines: HashMap<PathBuf, String>,
    /// 本次保存前经过自动格式化并改写过内容的文档集合（落盘成功后标记为 `ChangeSource::Format`）。
    formatted_saves: HashSet<DocumentId>,
    /// 本次会话已执行过一次后台清理的工作区集合。
    gc_done: HashSet<PathBuf>,
    /// 最近一帧绘制记录的标签页命中区域。
    pub(crate) hits: LocalHistoryHits,
    /// 左侧文件面板底部的本地历史分节状态。
    pub(crate) panel: LocalHistoryPanelState,
}

impl LocalHistoryState {
    /// 更新工作区 `root` 的项目配置缓存并递增面板刷新代次。
    pub(crate) fn set_project_config(&mut self, root: &Path, config: Option<Config>) {
        self.project_configs.insert(root.to_path_buf(), config);
        self.panel.generation = self.panel.generation.wrapping_add(1);
    }

    /// 标记历史内容已发生变化，驱动左侧面板按需刷新。
    pub(crate) fn mark_dirty(&mut self) {
        self.panel.generation = self.panel.generation.wrapping_add(1);
    }
}

impl App {
    /// 返回当前活动标签是否为本地历史标签。
    pub(in crate::app) fn local_history_active(&self) -> bool {
        self.editor.active().is_some_and(|doc| doc.local_history)
    }

    /// 计算工作区 `root` 生效的本地历史设置（项目配置覆盖全局配置，优先读取内存缓存）。
    pub(in crate::app) fn local_history_settings(&self, root: &Path) -> HistorySettings {
        let cached;
        let project = if winc_backend::is_remote(root) {
            self.remote_project(root)
        } else if let Some(entry) = self.local_history.project_configs.get(root) {
            entry.as_ref()
        } else {
            cached = Config::load_project(root).and_then(|(cfg, _)| cfg);
            cached.as_ref()
        };
        HistorySettings::from_config(&self.config, project)
    }

    /// 为本地工作区 `root` 构建历史路径与内容过滤器。
    pub(in crate::app) fn local_history_filter(
        &self,
        root: &Path,
        settings: &HistorySettings,
    ) -> HistoryFilter {
        let storage_root = settings.resolve_storage_root(root);
        let (_, rules) = rules_for(root);
        let ws_patterns = rules.patterns();
        HistoryFilter::new(
            root.to_path_buf(),
            storage_root,
            settings.respect_gitignore,
            settings.max_file_size_kb,
            ws_patterns,
            &settings.exclude,
        )
    }

    /// 当本地历史存储目录或开关变更时，清空已缓存的存储句柄并刷新所有已打开的本地历史标签与左侧面板。
    pub(in crate::app) fn local_history_config_changed(&mut self) {
        self.local_history.stores.clear();
        self.local_history.gc_done.clear();
        self.local_history.mark_dirty();
        let tab_ids: Vec<DocumentId> = self.local_history.tabs.keys().copied().collect();
        for id in tab_ids {
            self.local_history_refresh_tab(id);
        }
        self.relayout();
    }

    /// 返回 `path` 所属的本机工作区根目录及相对路径；远端路径或不属于已打开目录时返回 `None`。
    fn local_workspace_rel(&self, path: &Path) -> Option<(PathBuf, String)> {
        if winc_backend::is_remote(path) {
            return None;
        }
        let root = self.folder_root(path)?;
        if winc_backend::is_remote(&root) {
            return None;
        }
        let rel = path.strip_prefix(&root).ok()?;
        Some((root, normalize_rel_path(rel)))
    }

    /// 打开或获取本机工作区 `root` 的 [`HistoryStore`]，并在配置存储路径变化时自动重新打开。
    fn ensure_local_history_store(
        &mut self,
        root: &Path,
        settings: &HistorySettings,
    ) -> Option<&mut HistoryStore> {
        let expected_storage = settings.resolve_storage_root(root);
        let need_open = self
            .local_history
            .stores
            .get(root)
            .is_none_or(|store| store.storage_root() != expected_storage);
        if need_open {
            match HistoryStore::open(root.to_path_buf(), expected_storage) {
                Ok(mut store) => {
                    if self.local_history.gc_done.insert(root.to_path_buf())
                        && (settings.retention_days > 0 || settings.max_size_mb > 0)
                    {
                        let now = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map_or(0, |d| d.as_millis() as u64);
                        let _ = store.run_gc(settings.retention_days, settings.max_size_mb, now);
                    }
                    self.local_history.stores.insert(root.to_path_buf(), store);
                }
                Err(_) => return None,
            }
        }
        self.local_history.stores.get_mut(root)
    }

    /// 打开文档时缓存初始磁盘内容基线，使首次保存即可立即与修改前做 Diff 与还原。
    pub(in crate::app) fn local_history_note_opened(&mut self, id: DocumentId) {
        let Some((path, text)) = self.editor.document(id).and_then(|doc| {
            let path = doc.path.clone()?;
            if doc.is_dirty() || doc.readonly || doc.is_large() || winc_backend::is_remote(&path) {
                return None;
            }
            let rope = doc.text().rope()?;
            Some((path, rope.to_string()))
        }) else {
            return;
        };
        let Some((root, rel)) = self.local_workspace_rel(&path) else {
            return;
        };
        let settings = self.local_history_settings(&root);
        if !settings.enabled {
            return;
        }
        let filter = self.local_history_filter(&root, &settings);
        if filter.should_ignore_rel(&rel, false) || filter.check_content(text.as_bytes()).is_err() {
            return;
        }
        self.local_history.baselines.entry(path).or_insert(text);
    }

    /// 标记文档 `id` 在本次保存前经过了自动格式化并改写内容。
    pub(in crate::app) fn local_history_mark_formatted_save(&mut self, id: DocumentId) {
        self.local_history.formatted_saves.insert(id);
    }

    /// 清除文档 `id` 的格式化保存待记录标记（保存失败或取消时调用）。
    pub(in crate::app) fn local_history_clear_formatted_save(&mut self, id: DocumentId) {
        self.local_history.formatted_saves.remove(&id);
    }

    /// 关闭标签时清理对应的本地历史标签状态及基线缓存。
    pub(in crate::app) fn local_history_tab_closed(&mut self, id: DocumentId, path: Option<&Path>) {
        self.local_history.tabs.remove(&id);
        self.local_history.formatted_saves.remove(&id);
        if let Some(path) = path {
            let still_open = self
                .editor
                .documents
                .iter()
                .any(|d| d.id != id && d.path.as_deref() == Some(path));
            if !still_open {
                self.local_history.baselines.remove(path);
            }
        }
    }

    /// 在文档即将写盘保存前调用：若开启历史前该文档已变脏而尚未缓存基线，从当前磁盘兜底读取旧版本作为修改前基线。
    pub(in crate::app) fn local_history_prepare_save(&mut self, id: DocumentId) {
        let Some(path) = self.editor.document(id).and_then(|doc| {
            let path = doc.path.clone()?;
            if doc.is_large() || winc_backend::is_remote(&path) {
                return None;
            }
            Some(path)
        }) else {
            return;
        };
        if self.local_history.baselines.contains_key(&path) {
            return;
        }
        let Some((root, rel)) = self.local_workspace_rel(&path) else {
            return;
        };
        let settings = self.local_history_settings(&root);
        if !settings.enabled {
            return;
        }
        let filter = self.local_history_filter(&root, &settings);
        if filter.should_ignore_rel(&rel, false) {
            return;
        }
        let tracked = self
            .ensure_local_history_store(&root, &settings)
            .is_some_and(|store| store.is_tracked(&rel));
        if tracked {
            return;
        }
        if let Ok(bytes) = winc_backend::fs::read(&path)
            && let Ok(text) = filter.check_content(&bytes)
        {
            self.local_history.baselines.insert(path, text.to_owned());
        }
    }

    /// 内部保存文档成功后记录一条文件增量历史。
    pub(in crate::app) fn local_history_document_saved(
        &mut self,
        id: DocumentId,
        source: ChangeSource,
    ) {
        let formatted = self.local_history.formatted_saves.remove(&id);
        let source = if formatted && source == ChangeSource::Save {
            ChangeSource::Format
        } else {
            source
        };
        let Some((path, text)) = self.editor.document(id).and_then(|doc| {
            let path = doc.path.clone()?;
            if winc_backend::is_remote(&path) || doc.is_large() {
                return None;
            }
            let rope = doc.text().rope()?;
            Some((path, rope.to_string()))
        }) else {
            return;
        };
        let Some((root, rel)) = self.local_workspace_rel(&path) else {
            return;
        };
        let settings = self.local_history_settings(&root);
        if !settings.enabled {
            return;
        }
        let filter = self.local_history_filter(&root, &settings);
        if filter.should_ignore_rel(&rel, false) {
            return;
        }
        let baseline = self.local_history.baselines.remove(&path);
        if let Some(store) = self.ensure_local_history_store(&root, &settings) {
            let _ = store.record_file_save(&rel, baseline.as_deref(), &text, source, &filter);
        }
        self.refresh_open_local_history_for(&root);
    }

    /// 内部新建文件或目录后记录历史。
    pub(in crate::app) fn local_history_entry_created(&mut self, path: &Path, is_dir: bool) {
        let Some((root, rel)) = self.local_workspace_rel(path) else {
            return;
        };
        let settings = self.local_history_settings(&root);
        if !settings.enabled {
            return;
        }
        let filter = self.local_history_filter(&root, &settings);
        if filter.should_ignore_rel(&rel, is_dir) {
            return;
        }
        if is_dir {
            if let Some(store) = self.ensure_local_history_store(&root, &settings) {
                let _ = store.record_dir_created(&rel, ChangeSource::Create, &filter);
            }
        } else {
            let bytes = winc_backend::fs::read(path).unwrap_or_default();
            if let Some(store) = self.ensure_local_history_store(&root, &settings) {
                let _ = store.record_file_created(&rel, &bytes, ChangeSource::Create, &filter);
            }
        }
        self.refresh_open_local_history_for(&root);
    }

    /// 内部重命名或移动文件/目录后记录历史（保持 `file_id` 不变）。
    pub(in crate::app) fn local_history_renamed(
        &mut self,
        from: &Path,
        to: &Path,
        source: ChangeSource,
    ) {
        let Some((root_from, rel_from)) = self.local_workspace_rel(from) else {
            return;
        };
        let Some((root_to, rel_to)) = self.local_workspace_rel(to) else {
            return;
        };
        if root_from != root_to {
            return;
        }
        let settings = self.local_history_settings(&root_to);
        if !settings.enabled {
            return;
        }
        let is_dir = winc_backend::fs::metadata(to).is_ok_and(|m| m.is_dir());
        let filter = self.local_history_filter(&root_to, &settings);
        if let Some(baseline) = self.local_history.baselines.remove(from) {
            self.local_history
                .baselines
                .insert(to.to_path_buf(), baseline);
        }
        if let Some(store) = self.ensure_local_history_store(&root_to, &settings) {
            let _ = store.record_rename(&rel_from, &rel_to, is_dir, source, &filter);
        }
        self.refresh_open_local_history_for(&root_to);
    }

    /// 删除操作真正执行前按工作区捕获待删文件/目录快照，供删除成功后写入可恢复历史。
    pub(in crate::app) fn local_history_capture_before_delete(
        &self,
        paths: &[PathBuf],
    ) -> Vec<(PathBuf, DeleteSnapshot)> {
        let mut by_root: HashMap<PathBuf, Vec<PathBuf>> = HashMap::new();
        for path in paths {
            if let Some((root, _)) = self.local_workspace_rel(path) {
                by_root.entry(root).or_default().push(path.clone());
            }
        }
        let mut snapshots = Vec::new();
        for (root, targets) in by_root {
            let settings = self.local_history_settings(&root);
            if !settings.enabled {
                continue;
            }
            let filter = self.local_history_filter(&root, &settings);
            let snap = HistoryStore::capture_before_delete(&root, &targets, &filter);
            if !snap.files.is_empty() || !snap.dirs.is_empty() {
                snapshots.push((root, snap));
            }
        }
        snapshots
    }

    /// 删除操作完成后，将实际删除成功的路径快照记入本地历史。
    pub(in crate::app) fn local_history_entries_deleted(
        &mut self,
        snapshots: Vec<(PathBuf, DeleteSnapshot)>,
        deleted: &[PathBuf],
    ) {
        if snapshots.is_empty() || deleted.is_empty() {
            return;
        }
        for (root, mut snap) in snapshots {
            let settings = self.local_history_settings(&root);
            if !settings.enabled {
                continue;
            }
            snap.files.retain(|(rel, _)| {
                let abs = root.join(rel);
                deleted.iter().any(|d| abs == *d || abs.starts_with(d))
            });
            snap.dirs.retain(|rel| {
                let abs = root.join(rel);
                deleted.iter().any(|d| abs == *d || abs.starts_with(d))
            });
            if snap.files.is_empty() && snap.dirs.is_empty() {
                continue;
            }
            let filter = self.local_history_filter(&root, &settings);
            if let Some(store) = self.ensure_local_history_store(&root, &settings) {
                let _ = store.record_delete_snapshot(&snap, ChangeSource::Delete, &filter);
            }
            self.refresh_open_local_history_for(&root);
        }
    }

    /// 内部复制/粘贴文件或目录完成后记录历史。
    pub(in crate::app) fn local_history_copied(&mut self, copies: &[PathBuf]) {
        let mut by_root: HashMap<PathBuf, Vec<PathBuf>> = HashMap::new();
        for path in copies {
            if let Some((root, _)) = self.local_workspace_rel(path) {
                by_root.entry(root).or_default().push(path.clone());
            }
        }
        for (root, paths) in by_root {
            let settings = self.local_history_settings(&root);
            if !settings.enabled {
                continue;
            }
            let filter = self.local_history_filter(&root, &settings);
            if let Some(store) = self.ensure_local_history_store(&root, &settings) {
                let _ = store.record_copied_paths(&paths, ChangeSource::Copy, &filter);
            }
            self.refresh_open_local_history_for(&root);
        }
    }

    /// 内部全局查找替换直接写出磁盘文件后记录批量修改历史。
    pub(in crate::app) fn local_history_replace_all(
        &mut self,
        changes: &[(PathBuf, String, String)],
    ) {
        let mut by_root: HashMap<PathBuf, Vec<(String, Option<String>, String)>> = HashMap::new();
        for (path, before, after) in changes {
            if let Some((root, rel)) = self.local_workspace_rel(path) {
                by_root
                    .entry(root)
                    .or_default()
                    .push((rel, Some(before.clone()), after.clone()));
            }
        }
        for (root, list) in by_root {
            let settings = self.local_history_settings(&root);
            if !settings.enabled {
                continue;
            }
            let filter = self.local_history_filter(&root, &settings);
            if let Some(store) = self.ensure_local_history_store(&root, &settings) {
                let _ = store.record_batch_modifications(
                    &list,
                    ChangeSource::ReplaceAll,
                    None,
                    &filter,
                );
            }
            self.refresh_open_local_history_for(&root);
        }
    }

    /// 收集当前工作区 `root` 内已缓存且未处于后台保存中的修改前基线（相对路径 → 旧内容）。
    fn collect_root_baselines(&self, root: &Path) -> HashMap<String, String> {
        let mut out = HashMap::new();
        for (abs, text) in &self.local_history.baselines {
            if let Ok(rel) = abs.strip_prefix(root) {
                let rel_str = normalize_rel_path(rel);
                if !rel_str.is_empty() {
                    out.insert(rel_str, text.clone());
                }
            }
        }
        out
    }

    /// 磁盘监视发现变化时，对启用了外部修改追踪的工作区记录增量历史（自动按内容哈希去重内部写入回声）。
    pub(in crate::app) fn local_history_external_changes(
        &mut self,
        changes: &Changes,
        origin: Option<&Path>,
    ) {
        if changes.is_empty() {
            return;
        }
        let mut roots: Vec<PathBuf> = Vec::new();
        if changes.rescan {
            if let Some(root) = self.editor.root()
                && !winc_backend::is_remote(root)
                && origin.is_none_or(|dir| root.starts_with(dir) || dir.starts_with(root))
            {
                roots.push(root.to_path_buf());
            }
            for extra in self.extra_folders() {
                if !winc_backend::is_remote(&extra)
                    && origin.is_none_or(|dir| extra.starts_with(dir) || dir.starts_with(&extra))
                    && !roots.contains(&extra)
                {
                    roots.push(extra);
                }
            }
            for root in roots {
                let settings = self.local_history_settings(&root);
                if !settings.enabled || !settings.track_external_changes {
                    continue;
                }
                let filter = self.local_history_filter(&root, &settings);
                let baselines = self.collect_root_baselines(&root);
                let (recorded, consumed) = self
                    .ensure_local_history_store(&root, &settings)
                    .map(|store| {
                        let ok = store
                            .record_external_rescan(&baselines, &filter)
                            .ok()
                            .flatten()
                            .is_some();
                        let consumed: Vec<String> = if ok {
                            baselines
                                .keys()
                                .filter(|rel| {
                                    store.is_tracked(rel)
                                        || !winc_backend::fs::exists(root.join(rel))
                                })
                                .cloned()
                                .collect()
                        } else {
                            Vec::new()
                        };
                        (ok, consumed)
                    })
                    .unwrap_or((false, Vec::new()));
                if recorded {
                    self.prune_consumed_baselines(&root, &consumed);
                    self.refresh_open_local_history_for(&root);
                }
            }
            return;
        }

        let mut by_root: HashMap<PathBuf, Vec<PathBuf>> = HashMap::new();
        for path in &changes.paths {
            let saving = self.editor.documents.iter().any(|d| {
                d.path.as_deref() == Some(path.as_path()) && self.disk.saves.running.contains(&d.id)
            });
            if saving {
                continue;
            }
            if let Some((root, _)) = self.local_workspace_rel(path) {
                by_root.entry(root).or_default().push(path.clone());
            }
        }

        for (root, paths) in by_root {
            let settings = self.local_history_settings(&root);
            if !settings.enabled || !settings.track_external_changes {
                continue;
            }
            let filter = self.local_history_filter(&root, &settings);
            let baselines = self.collect_root_baselines(&root);
            let (recorded, consumed) = self
                .ensure_local_history_store(&root, &settings)
                .map(|store| {
                    let ok = store
                        .record_external_paths(&paths, &baselines, &filter)
                        .ok()
                        .flatten()
                        .is_some();
                    let consumed: Vec<String> = if ok {
                        paths
                            .iter()
                            .filter_map(|p| p.strip_prefix(&root).ok().map(normalize_rel_path))
                            .filter(|rel| {
                                !rel.is_empty()
                                    && (store.is_tracked(rel)
                                        || !winc_backend::fs::exists(root.join(rel)))
                            })
                            .collect()
                    } else {
                        Vec::new()
                    };
                    (ok, consumed)
                })
                .unwrap_or((false, Vec::new()));
            if recorded {
                self.prune_consumed_baselines(&root, &consumed);
                self.refresh_open_local_history_for(&root);
            }
        }
    }

    fn prune_consumed_baselines(&mut self, root: &Path, consumed: &[String]) {
        for rel in consumed {
            self.local_history.baselines.remove(&root.join(rel));
        }
    }

    /// 打开当前活动文件的本地修改历史标签页（`Action::LocalHistory`）。
    pub(in crate::app) fn open_active_file_local_history(&mut self) {
        let Some(path) = self.editor.active().and_then(|doc| doc.path.clone()) else {
            self.open_active_folder_local_history();
            return;
        };
        self.open_local_history_for_file(&path);
    }

    /// 打开当前工作区或文件树选中目录的本地修改历史标签页（`Action::LocalHistoryFolder`）。
    pub(in crate::app) fn open_active_folder_local_history(&mut self) {
        let target = if self.focus == Focus::Tree
            && let Some(ws) = &self.editor.workspace
            && let Some(path) = ws.current_path()
        {
            if self.is_folder(path) {
                path.to_path_buf()
            } else {
                path.parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| ws.root.clone())
            }
        } else if let Some(root) = self.editor.root() {
            root.to_path_buf()
        } else {
            self.flash(t!("workspace-open-folder-first"));
            return;
        };
        self.open_local_history_for_dir(&target);
    }

    /// 打开指定文件 `path` 的本地历史标签页。
    pub(in crate::app) fn open_local_history_for_file(&mut self, path: &Path) {
        if winc_backend::is_remote(path) {
            self.flash(t!("workspace-local-history-remote-unsupported"));
            return;
        }
        let Some((root, rel)) = self.local_workspace_rel(path) else {
            self.flash(t!("workspace-open-folder-first"));
            return;
        };
        let settings = self.local_history_settings(&root);
        if !settings.enabled {
            self.flash(t!("workspace-local-history-disabled"));
            return;
        }
        let name = display_name(path).into_owned();
        let title = t!("workspace-local-history-title", name = name);
        let (_, id) = self.editor.show_local_history(&title);
        self.local_history.tabs.insert(
            id,
            LocalHistoryTab {
                workspace_root: root,
                scope: LocalHistoryScope::File { rel_path: rel },
                mode: LocalHistoryMode::RevisionChanges,
                filter: TextField::default(),
                filter_focused: false,
                label_input: None,
                file_entries: Vec::new(),
                dir_revisions: Vec::new(),
                selected: 0,
                local_diff: Vec::new(),
                right_selected: None,
                left_scroll: 0.0,
                right_scroll: 0.0,
            },
        );
        self.local_history_refresh_tab(id);
        self.set_focus(Focus::Editor);
        self.relayout();
        self.request_redraw();
    }

    /// 打开指定目录 `dir` 的本地历史标签页。
    pub(in crate::app) fn open_local_history_for_dir(&mut self, dir: &Path) {
        if winc_backend::is_remote(dir) {
            self.flash(t!("workspace-local-history-remote-unsupported"));
            return;
        }
        let Some((root, rel)) = self.local_workspace_rel(dir) else {
            self.flash(t!("workspace-open-folder-first"));
            return;
        };
        let settings = self.local_history_settings(&root);
        if !settings.enabled {
            self.flash(t!("workspace-local-history-disabled"));
            return;
        }
        let name = if rel.is_empty() {
            display_name(&root).into_owned()
        } else {
            rel.clone()
        };
        let title = t!("workspace-local-history-title", name = name);
        let (_, id) = self.editor.show_local_history(&title);
        self.local_history.tabs.insert(
            id,
            LocalHistoryTab {
                workspace_root: root,
                scope: LocalHistoryScope::Dir { rel_path: rel },
                mode: LocalHistoryMode::RevisionChanges,
                filter: TextField::default(),
                filter_focused: false,
                label_input: None,
                file_entries: Vec::new(),
                dir_revisions: Vec::new(),
                selected: 0,
                local_diff: Vec::new(),
                right_selected: None,
                left_scroll: 0.0,
                right_scroll: 0.0,
            },
        );
        self.local_history_refresh_tab(id);
        self.set_focus(Focus::Editor);
        self.relayout();
        self.request_redraw();
    }

    /// 为当前本地历史打开标签输入框，或在未打开历史视图时先打开当前工作区历史并进入标签输入。
    pub(in crate::app) fn local_history_put_label(&mut self) {
        if !self.local_history_active() {
            self.open_active_folder_local_history();
        }
        let Some(id) = self
            .editor
            .active()
            .filter(|d| d.local_history)
            .map(|d| d.id)
        else {
            return;
        };
        if let Some(tab) = self.local_history.tabs.get_mut(&id) {
            tab.filter_focused = false;
            let mut field = TextField::default();
            if let Some(existing) = tab
                .selected_file()
                .and_then(|e| e.label.as_deref())
                .or_else(|| tab.selected_dir().and_then(|r| r.label.as_deref()))
            {
                field.set_text(existing);
                field.select_all();
            }
            tab.label_input = Some(field);
        }
        self.request_redraw();
    }

    /// 刷新指定工作区对应的所有已打开本地历史标签页及左侧面板分节。
    fn refresh_open_local_history_for(&mut self, root: &Path) {
        self.local_history.mark_dirty();
        let ids: Vec<DocumentId> = self
            .local_history
            .tabs
            .iter()
            .filter(|(_, tab)| tab.workspace_root == root)
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            self.local_history_refresh_tab(id);
        }
    }

    /// 重新加载指定本地历史标签页的时间线与本地对比数据。
    pub(in crate::app) fn local_history_refresh_tab(&mut self, id: DocumentId) {
        let Some((root, scope, filter_text, mode, selected)) =
            self.local_history.tabs.get(&id).map(|t| {
                (
                    t.workspace_root.clone(),
                    t.scope.clone(),
                    t.filter.text().to_owned(),
                    t.mode,
                    t.selected,
                )
            })
        else {
            return;
        };
        let settings = self.local_history_settings(&root);
        let filter = self.local_history_filter(&root, &settings);
        let Some(store) = self.ensure_local_history_store(&root, &settings) else {
            return;
        };
        let _ = store.reload();

        let (file_entries, dir_revisions, clamped_selected, local_diff) = match &scope {
            LocalHistoryScope::File { rel_path } => {
                let mut entries = store.file_history(rel_path);
                let needle = filter_text.trim().to_ascii_lowercase();
                if !needle.is_empty() {
                    entries.retain(|e| {
                        e.path.to_ascii_lowercase().contains(&needle)
                            || e.source.key().contains(&needle)
                            || e.label
                                .as_deref()
                                .is_some_and(|l| l.to_ascii_lowercase().contains(&needle))
                    });
                }
                let sel = if entries.is_empty() {
                    0
                } else {
                    selected.min(entries.len() - 1)
                };
                (entries, Vec::new(), sel, Vec::new())
            }
            LocalHistoryScope::Dir { rel_path } => {
                let revs = store.dir_history(
                    rel_path,
                    &HistoryQuery {
                        text: filter_text,
                        source: None,
                    },
                );
                let sel = if revs.is_empty() {
                    0
                } else {
                    selected.min(revs.len() - 1)
                };
                let diff = if mode == LocalHistoryMode::CompareWithLocal
                    && let Some(rev) = revs.get(sel)
                {
                    store
                        .diff_dir_with_local(rev.rev_id, rel_path, &filter)
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };
                (Vec::new(), revs, sel, diff)
            }
        };

        if let Some(tab) = self.local_history.tabs.get_mut(&id) {
            tab.file_entries = file_entries;
            tab.dir_revisions = dir_revisions;
            tab.selected = clamped_selected;
            tab.local_diff = local_diff;
            if tab.right_selected.is_some_and(|idx| {
                let max_len = match (&tab.scope, tab.mode) {
                    (LocalHistoryScope::Dir { .. }, LocalHistoryMode::CompareWithLocal) => {
                        tab.local_diff.len()
                    }
                    (LocalHistoryScope::Dir { .. }, LocalHistoryMode::RevisionChanges) => {
                        tab.selected_dir().map_or(0, |r| r.ops.len())
                    }
                    _ => 0,
                };
                idx >= max_len
            }) {
                tab.right_selected = None;
            }
        }
    }

    /// 选中时间线第 `index` 行并刷新右侧本地对比。
    pub(in crate::app) fn local_history_select(&mut self, id: DocumentId, index: usize) {
        if let Some(tab) = self.local_history.tabs.get_mut(&id) {
            let count = tab.len();
            if count == 0 {
                return;
            }
            tab.selected = index.min(count - 1);
            tab.right_selected = None;
            tab.right_scroll = 0.0;
        }
        self.local_history_refresh_tab(id);
        self.request_redraw();
    }

    /// 切换目录历史标签页右侧模式（「该次变更」/「与当前本地对比」）。
    pub(in crate::app) fn local_history_set_mode(
        &mut self,
        id: DocumentId,
        mode: LocalHistoryMode,
    ) {
        if let Some(tab) = self.local_history.tabs.get_mut(&id) {
            if tab.mode == mode {
                return;
            }
            tab.mode = mode;
            tab.right_selected = None;
            tab.right_scroll = 0.0;
        }
        self.local_history_refresh_tab(id);
        self.request_redraw();
    }

    /// 设置过滤关键词并立即更新列表。
    #[cfg(test)]
    pub(in crate::app) fn local_history_set_filter(&mut self, id: DocumentId, text: &str) {
        if let Some(tab) = self.local_history.tabs.get_mut(&id) {
            tab.filter.set_text(text);
            tab.selected = 0;
            tab.left_scroll = 0.0;
        }
        self.local_history_refresh_tab(id);
        self.request_redraw();
    }

    /// 提交标签（为选中修订打标签，无选中修订时创建标签检查点）。
    pub(in crate::app) fn local_history_submit_label(&mut self, id: DocumentId, label: &str) {
        let Some((root, target_rev)) = self.local_history.tabs.get(&id).map(|tab| {
            let rev = tab
                .selected_file()
                .map(|e| e.rev_id)
                .or_else(|| tab.selected_dir().map(|r| r.rev_id));
            (tab.workspace_root.clone(), rev)
        }) else {
            return;
        };
        let settings = self.local_history_settings(&root);
        let trimmed = label.trim().to_owned();
        if let Some(store) = self.ensure_local_history_store(&root, &settings) {
            let ok = match target_rev {
                Some(rev_id) => store.set_label(rev_id, &trimmed).is_ok(),
                None if !trimmed.is_empty() => store.create_label_checkpoint(&trimmed).is_ok(),
                None => false,
            };
            if ok && !trimmed.is_empty() {
                self.flash(t!("workspace-local-history-label-saved", label = trimmed));
            }
        }
        if let Some(tab) = self.local_history.tabs.get_mut(&id) {
            tab.label_input = None;
        }
        self.local_history_refresh_tab(id);
        self.request_redraw();
    }

    /// 打开所选历史版本与当前本地文件的并排 [`DiffView`]（右侧联动本地文档并支持按块恢复）。
    pub(in crate::app) fn local_history_diff_selected_with_local(&mut self, id: DocumentId) {
        let Some(tab) = self.local_history.tabs.get(&id) else {
            return;
        };
        let root = tab.workspace_root.clone();
        match &tab.scope {
            LocalHistoryScope::File { rel_path } => {
                let Some(entry) = tab.selected_file().cloned() else {
                    return;
                };
                let Some(version) = entry.version else {
                    return;
                };
                let target_rel = rel_path.clone();
                self.local_history_open_file_diff_with_local(
                    &root,
                    entry.file_id,
                    version,
                    entry.rev_id,
                    &target_rel,
                );
            }
            LocalHistoryScope::Dir { .. } => {
                if tab.mode == LocalHistoryMode::CompareWithLocal {
                    if let Some(idx) = tab
                        .right_selected
                        .or((!tab.local_diff.is_empty()).then_some(0))
                    {
                        self.local_history_open_dir_diff_row(id, idx);
                    }
                } else {
                    self.local_history_set_mode(id, LocalHistoryMode::CompareWithLocal);
                }
            }
        }
    }

    /// 单文件历史中：打开当前选中版本与上一版本的并排 Diff。
    pub(in crate::app) fn local_history_diff_selected_with_previous(&mut self, id: DocumentId) {
        let Some((root, entry)) = self
            .local_history
            .tabs
            .get(&id)
            .and_then(|t| Some((t.workspace_root.clone(), t.selected_file()?.clone())))
        else {
            return;
        };
        let (Some(prev), Some(cur)) = (entry.prev_version, entry.version) else {
            self.local_history_diff_selected_with_local(id);
            return;
        };
        let settings = self.local_history_settings(&root);
        let Some(store) = self.ensure_local_history_store(&root, &settings) else {
            return;
        };
        let (Ok(old_text), Ok(new_text)) = (
            store.reconstruct_file(entry.file_id, prev),
            store.reconstruct_file(entry.file_id, cur),
        ) else {
            return;
        };
        let name = display_name(Path::new(&entry.path)).into_owned();
        let lang = winc_syntax::detect(&name);
        let left_title = format!("{name} (v{prev})");
        let right_title = format!("{name} (v{cur})");
        let mut view = DiffView::new_with(
            DiffSide::new(left_title, &old_text, None, lang),
            DiffSide::new(right_title, &new_text, None, lang),
            self.config.diff_indent_heuristic != Some(false),
        );
        view.snapshot_path = Some(root.join(&entry.path));
        view.banner = Some(DiffBanner {
            version: format!("#{}", entry.rev_id),
            subject: entry
                .label
                .unwrap_or_else(|| source_label(entry.source).to_owned()),
            detail: format_timestamp(entry.timestamp_ms),
        });
        let tab_title = format!("{name} (v{prev} ↔ v{cur})");
        self.editor.show_diff(&tab_title, view);
        self.apply_diff_layout();
        self.apply_diff_collapse();
        self.relayout();
        self.request_redraw();
    }

    /// 打开单文件指定历史版本 `(file_id, version)` 与当前本地文件的并排 Diff 视图。
    pub(in crate::app) fn local_history_open_file_diff_with_local(
        &mut self,
        root: &Path,
        file_id: u64,
        version: u32,
        rev_id: u64,
        rel_path: &str,
    ) {
        let settings = self.local_history_settings(root);
        let Some(store) = self.ensure_local_history_store(root, &settings) else {
            return;
        };
        let Ok(hist_text) = store.reconstruct_file(file_id, version) else {
            return;
        };
        let abs = root.join(rel_path);
        // 若本地文件已在编辑器中打开，优先直接取活动文档内存文本并建立联动，支持右侧编辑和块级恢复！
        let open_doc = self
            .editor
            .documents
            .iter()
            .find(|d| d.path.as_deref() == Some(abs.as_path()))
            .and_then(|d| Some((d.id, d.revision, d.text().rope()?.to_string())));

        let (local_text, right_rev) = match open_doc {
            Some((_, doc_rev, text)) => (text, Some(doc_rev)),
            None => {
                let text = winc_backend::fs::read_to_string(&abs).unwrap_or_default();
                (text, None)
            }
        };

        let identical = hist_text == local_text;
        let name = display_name(&abs).into_owned();
        let lang = winc_syntax::detect(&name);
        let left_title = format!(
            "{name} ({})",
            t!("workspace-local-history-history-side", rev = rev_id)
        );
        let right_title = format!("{name} ({})", t!("workspace-local-history-local-side"));
        let mut view = DiffView::new_with(
            DiffSide::new(left_title, &hist_text, None, lang),
            DiffSide::new(right_title, &local_text, None, lang),
            self.config.diff_indent_heuristic != Some(false),
        );
        view.snapshot_path = Some(abs.clone());
        // 右侧绑定当前本地文件（左侧历史保持只读），支持按块恢复与右侧联动编辑，且不暴露「复制到左侧」。
        view.new.path = Some(abs);
        view.source = right_rev;
        view.banner = Some(DiffBanner {
            version: format!("#{rev_id}"),
            subject: rel_path.to_owned(),
            detail: t!("workspace-local-history-diff-local").to_owned(),
        });

        let tab_title = format!(
            "{name} (#{rev_id} ↔ {})",
            t!("workspace-local-history-local-side")
        );
        self.editor.show_diff(&tab_title, view);
        self.apply_diff_layout();
        self.apply_diff_collapse();
        self.relayout();
        if identical {
            self.flash(t!("workspace-local-history-identical"));
        }
        self.request_redraw();
    }

    /// 打开目录历史右侧列表中的第 `row` 项差异。
    pub(in crate::app) fn local_history_open_dir_diff_row(&mut self, id: DocumentId, row: usize) {
        let Some(tab) = self.local_history.tabs.get(&id) else {
            return;
        };
        let root = tab.workspace_root.clone();
        match tab.mode {
            LocalHistoryMode::CompareWithLocal => {
                let Some(entry) = tab.local_diff.get(row).cloned() else {
                    return;
                };
                let Some(rev_id) = tab.selected_dir().map(|r| r.rev_id) else {
                    return;
                };
                match entry.kind {
                    LocalDiffKind::Modified | LocalDiffKind::DeletedLocally => {
                        if let Some((file_id, Some(version))) = entry.history_ref {
                            self.local_history_open_file_diff_with_local(
                                &root,
                                file_id,
                                version,
                                rev_id,
                                &entry.path,
                            );
                        }
                    }
                    LocalDiffKind::AddedLocally => {
                        let abs = root.join(&entry.path);
                        let local_text = winc_backend::fs::read_to_string(&abs).unwrap_or_default();
                        let name = display_name(&abs).into_owned();
                        let lang = winc_syntax::detect(&name);
                        let mut view = DiffView::new_with(
                            DiffSide::new(
                                t!("workspace-local-history-history-side", rev = rev_id),
                                "",
                                None,
                                lang,
                            ),
                            DiffSide::new(
                                format!("{name} ({})", t!("workspace-local-history-local-side")),
                                &local_text,
                                None,
                                lang,
                            ),
                            self.config.diff_indent_heuristic != Some(false),
                        );
                        view.snapshot_path = Some(abs.clone());
                        view.new.path = Some(abs);
                        self.editor
                            .show_diff(&format!("{name} (#{rev_id} ↔ Local)"), view);
                        self.apply_diff_layout();
                        self.apply_diff_collapse();
                        self.relayout();
                        self.request_redraw();
                    }
                    LocalDiffKind::DirAddedLocally | LocalDiffKind::DirDeletedLocally => {}
                }
            }
            LocalHistoryMode::RevisionChanges => {
                let Some(rev) = tab.selected_dir().cloned() else {
                    return;
                };
                let Some(op) = rev.ops.get(row).cloned() else {
                    return;
                };
                match op {
                    HistoryOp::FileModified {
                        file_id,
                        path,
                        prev_version: Some(prev),
                        version: Some(cur),
                        ..
                    } => {
                        let settings = self.local_history_settings(&root);
                        if let Some(store) = self.ensure_local_history_store(&root, &settings)
                            && let (Ok(old_text), Ok(new_text)) = (
                                store.reconstruct_file(file_id, prev),
                                store.reconstruct_file(file_id, cur),
                            )
                        {
                            let name = display_name(Path::new(&path)).into_owned();
                            let lang = winc_syntax::detect(&name);
                            let mut view = DiffView::new_with(
                                DiffSide::new(format!("{name} (v{prev})"), &old_text, None, lang),
                                DiffSide::new(format!("{name} (v{cur})"), &new_text, None, lang),
                                self.config.diff_indent_heuristic != Some(false),
                            );
                            view.snapshot_path = Some(root.join(&path));
                            self.editor
                                .show_diff(&format!("{name} (#{})", rev.rev_id), view);
                            self.apply_diff_layout();
                            self.apply_diff_collapse();
                            self.relayout();
                            self.request_redraw();
                        }
                    }
                    HistoryOp::FileCreated {
                        file_id,
                        path,
                        version: Some(ver),
                        ..
                    }
                    | HistoryOp::FileModified {
                        file_id,
                        path,
                        version: Some(ver),
                        ..
                    }
                    | HistoryOp::FileDeleted {
                        file_id,
                        path,
                        last_version: Some(ver),
                    } => {
                        self.local_history_open_file_diff_with_local(
                            &root, file_id, ver, rev.rev_id, &path,
                        );
                    }
                    _ => {}
                }
            }
        }
    }

    /// 恢复单个文件到指定 `(file_id, version)`，同步已打开文档并刷新文件树与历史视图。
    pub(in crate::app) fn local_history_restore_file_version(
        &mut self,
        root: &Path,
        file_id: u64,
        version: u32,
        rel_path: &str,
    ) -> bool {
        let settings = self.local_history_settings(root);
        let filter = self.local_history_filter(root, &settings);
        let ok = self
            .ensure_local_history_store(root, &settings)
            .is_some_and(|store| {
                store
                    .restore_file(file_id, version, rel_path, &filter)
                    .is_ok()
            });
        if !ok {
            return false;
        }
        let abs = root.join(rel_path);
        self.sync_documents(|p| p == abs);
        if let Some(ws) = &mut self.editor.workspace {
            ws.refresh_paths(std::slice::from_ref(&abs));
        }
        self.picker_touched(vec![abs]);
        self.refresh_open_local_history_for(root);
        self.flash(t!("workspace-local-history-restored", name = rel_path));
        self.request_redraw();
        true
    }

    /// 触发当前本地历史标签的恢复操作（单文件直接恢复，目录生成回滚计划并弹确认框）。
    pub(in crate::app) fn local_history_restore_selected(&mut self, id: DocumentId) {
        let Some(tab) = self.local_history.tabs.get(&id) else {
            return;
        };
        let root = tab.workspace_root.clone();
        match &tab.scope {
            LocalHistoryScope::File { rel_path } => {
                let Some(entry) = tab.selected_file().cloned() else {
                    return;
                };
                let Some(version) = entry.version else {
                    return;
                };
                let target_rel = rel_path.clone();
                self.local_history_restore_file_version(&root, entry.file_id, version, &target_rel);
            }
            LocalHistoryScope::Dir { rel_path } => {
                let Some(rev_id) = tab.selected_dir().map(|r| r.rev_id) else {
                    return;
                };
                let dir_rel = rel_path.clone();
                self.local_history_ask_restore_dir(root, dir_rel, rev_id);
            }
        }
    }

    /// 目录批量回滚前的计划计算与确认提示（无窗口的测试模式下直接执行）。
    pub(in crate::app) fn local_history_ask_restore_dir(
        &mut self,
        root: PathBuf,
        dir_rel: String,
        rev_id: u64,
    ) {
        let settings = self.local_history_settings(&root);
        let filter = self.local_history_filter(&root, &settings);
        let plan = self
            .ensure_local_history_store(&root, &settings)
            .and_then(|store| store.plan_dir_restore(rev_id, &dir_rel, &filter).ok());
        let Some(plan) = plan else {
            return;
        };
        if plan.actions.is_empty() {
            self.flash(t!("workspace-local-history-no-diff"));
            return;
        }
        let write_count = plan
            .actions
            .iter()
            .filter(|a| matches!(a, winc_history::DirRestoreAction::WriteFile { .. }))
            .count();
        let delete_count = plan
            .actions
            .iter()
            .filter(|a| matches!(a, winc_history::DirRestoreAction::DeleteLocalFile { .. }))
            .count();
        if self.window.handle.is_some() {
            let name = if dir_rel.is_empty() {
                display_name(&root).into_owned()
            } else {
                dir_rel.clone()
            };
            let message = t!("workspace-local-history-restore-dir-confirm", name = name);
            let detail = t!(
                "workspace-local-history-restore-dir-detail",
                write = write_count,
                delete = delete_count
            );
            let button = t!("workspace-local-history-restore-dir");
            self.show_confirm(&message, &detail, button, move |ok| {
                ok.then(|| UserEvent::LocalHistoryRestoreDir(root.clone(), dir_rel.clone(), rev_id))
            });
            return;
        }
        self.local_history_execute_dir_restore(&root, &dir_rel, rev_id);
    }

    /// 执行目录批量回滚并刷新文件树、已打开文档与历史标签页。
    pub(in crate::app) fn local_history_execute_dir_restore(
        &mut self,
        root: &Path,
        dir_rel: &str,
        rev_id: u64,
    ) -> usize {
        let settings = self.local_history_settings(root);
        let filter = self.local_history_filter(root, &settings);
        let count = {
            let Some(store) = self.ensure_local_history_store(root, &settings) else {
                return 0;
            };
            let Ok(plan) = store.plan_dir_restore(rev_id, dir_rel, &filter) else {
                return 0;
            };
            let count = plan.actions.len();
            if count == 0 || store.execute_dir_restore(&plan, &filter).is_err() {
                return 0;
            }
            count
        };
        let target_abs = if dir_rel.is_empty() {
            root.to_path_buf()
        } else {
            root.join(dir_rel)
        };
        self.sync_documents(|p| p.starts_with(&target_abs));
        self.rescan_tree(|_| {});
        self.picker_invalidate();
        self.refresh_open_local_history_for(root);
        let name = if dir_rel.is_empty() {
            display_name(root).into_owned()
        } else {
            dir_rel.to_owned()
        };
        self.flash(t!(
            "workspace-local-history-dir-restored",
            name = name,
            count = count
        ));
        self.request_redraw();
        count
    }

    /// 处理本地历史标签页内的鼠标左键点击，返回是否命中并消费该点击。
    pub(in crate::app) fn local_history_click(&mut self, x: f32, y: f32, double: bool) -> bool {
        let Some(id) = self
            .editor
            .active()
            .filter(|d| d.local_history)
            .map(|d| d.id)
        else {
            return false;
        };
        if !self.layout.editor.contains(x, y) {
            return false;
        }
        self.set_focus(Focus::Editor);
        let target = self
            .local_history
            .hits
            .items
            .iter()
            .rev()
            .find(|(rect, _)| rect.contains(x, y))
            .map(|(_, t)| *t);

        if let Some(tab) = self.local_history.tabs.get_mut(&id) {
            tab.filter_focused = matches!(target, Some(LocalHistoryTarget::FilterInput));
        }

        let Some(target) = target else {
            self.request_redraw();
            return true;
        };

        match target {
            LocalHistoryTarget::FilterInput => {}
            LocalHistoryTarget::ModeChanges => {
                self.local_history_set_mode(id, LocalHistoryMode::RevisionChanges);
            }
            LocalHistoryTarget::ModeCompareLocal => {
                self.local_history_set_mode(id, LocalHistoryMode::CompareWithLocal);
            }
            LocalHistoryTarget::ActionDiffLocal => {
                self.local_history_diff_selected_with_local(id);
            }
            LocalHistoryTarget::ActionDiffPrev => {
                self.local_history_diff_selected_with_previous(id);
            }
            LocalHistoryTarget::ActionLabel => {
                self.local_history_put_label();
            }
            LocalHistoryTarget::ActionRestore => {
                self.local_history_restore_selected(id);
            }
            LocalHistoryTarget::TimelineRow(row) => {
                self.local_history_select(id, row);
                if double {
                    self.local_history_diff_selected_with_local(id);
                }
            }
            LocalHistoryTarget::DetailRow(row) => {
                if let Some(tab) = self.local_history.tabs.get_mut(&id) {
                    tab.right_selected = Some(row);
                }
                self.local_history_open_dir_diff_row(id, row);
            }
            LocalHistoryTarget::DetailRestore(row) => {
                let info = self.local_history.tabs.get(&id).and_then(|tab| {
                    let entry = tab.local_diff.get(row)?;
                    let (fid, Some(ver)) = entry.history_ref? else {
                        return None;
                    };
                    Some((tab.workspace_root.clone(), fid, ver, entry.path.clone()))
                });
                if let Some((root, fid, ver, path)) = info {
                    self.local_history_restore_file_version(&root, fid, ver, &path);
                }
            }
        }
        self.request_redraw();
        true
    }

    /// 处理本地历史标签页内的滚轮滚动，并按各自内容总高度限制最大滚动位置。
    pub(in crate::app) fn local_history_scroll(&mut self, x: f32, y: f32, dy: f32) -> bool {
        let Some(id) = self
            .editor
            .active()
            .filter(|d| d.local_history)
            .map(|d| d.id)
        else {
            return false;
        };
        if !self.layout.editor.contains(x, y) {
            return false;
        }
        let left_area = self.local_history.hits.left_area;
        let right_area = self.local_history.hits.right_area;
        if let Some(tab) = self.local_history.tabs.get_mut(&id) {
            if left_area.contains(x, y) {
                let max_left = (tab.len() as f32 * LOCAL_HISTORY_ROW_H - left_area.h).max(0.0);
                tab.left_scroll = (tab.left_scroll + dy).clamp(0.0, max_left);
            } else if right_area.contains(x, y) {
                let right_count = match (&tab.scope, tab.mode) {
                    (LocalHistoryScope::Dir { .. }, LocalHistoryMode::CompareWithLocal) => {
                        tab.local_diff.len()
                    }
                    (LocalHistoryScope::Dir { .. }, LocalHistoryMode::RevisionChanges) => {
                        tab.selected_dir().map_or(0, |r| r.ops.len())
                    }
                    (LocalHistoryScope::File { .. }, _) => {
                        if tab.selected_file().is_some() {
                            4
                        } else {
                            0
                        }
                    }
                };
                let max_right = (right_count as f32 * LOCAL_HISTORY_ROW_H - right_area.h).max(0.0);
                tab.right_scroll = (tab.right_scroll + dy).clamp(0.0, max_right);
            }
        }
        self.request_redraw();
        true
    }

    /// 通用单行 `TextField` 按键编辑辅助（支持方向键、Home/End、Delete/Backspace、全选、复制、剪切、粘贴和撤销重做）。
    fn edit_text_field_key(
        &mut self,
        field: &mut TextField,
        key: &Key,
        text: Option<&str>,
        cmd: bool,
    ) -> bool {
        use crate::field::Unit;
        let shift = self.pointer.modifiers.shift_key();
        let alt = self.pointer.modifiers.alt_key();
        let word_unit = if cfg!(target_os = "macos") { alt } else { cmd };
        let unit = if word_unit { Unit::Word } else { Unit::Char };

        if cmd {
            match key {
                Key::Character(c) if c.eq_ignore_ascii_case("a") => {
                    field.select_all();
                    return true;
                }
                Key::Character(c) if c.eq_ignore_ascii_case("c") => {
                    let sel = field.selected_text().to_owned();
                    if !sel.is_empty() {
                        self.set_clipboard(sel, false);
                    }
                    return true;
                }
                Key::Character(c) if c.eq_ignore_ascii_case("x") => {
                    let sel = field.selected_text().to_owned();
                    if !sel.is_empty() {
                        self.set_clipboard(sel, false);
                        field.delete(Unit::Char, false);
                    }
                    return true;
                }
                Key::Character(c) if c.eq_ignore_ascii_case("v") => {
                    if let Some(clip) = self.clipboard_text() {
                        let single = clip.replace(['\r', '\n'], " ");
                        field.insert(&single);
                    }
                    return true;
                }
                Key::Character(c) if c.eq_ignore_ascii_case("z") => {
                    if shift {
                        field.redo();
                    } else {
                        field.undo();
                    }
                    return true;
                }
                Key::Named(NamedKey::Backspace) => {
                    field.delete(Unit::Line, false);
                    return true;
                }
                Key::Named(NamedKey::Delete) => {
                    field.delete(Unit::Line, true);
                    return true;
                }
                Key::Named(NamedKey::ArrowLeft) => {
                    field.move_to_edge(false, shift);
                    return true;
                }
                Key::Named(NamedKey::ArrowRight) => {
                    field.move_to_edge(true, shift);
                    return true;
                }
                _ => {}
            }
        }

        match key {
            Key::Named(NamedKey::ArrowLeft) => {
                field.move_caret(unit, false, shift);
                true
            }
            Key::Named(NamedKey::ArrowRight) => {
                field.move_caret(unit, true, shift);
                true
            }
            Key::Named(NamedKey::Home) => {
                field.move_to_edge(false, shift);
                true
            }
            Key::Named(NamedKey::End) => {
                field.move_to_edge(true, shift);
                true
            }
            Key::Named(NamedKey::Backspace) => {
                field.delete(unit, false);
                true
            }
            Key::Named(NamedKey::Delete) => {
                field.delete(unit, true);
                true
            }
            _ => {
                if !cmd
                    && let Some(s) = text
                    && !s.is_empty()
                    && !s.chars().any(char::is_control)
                {
                    field.insert(s);
                    return true;
                }
                false
            }
        }
    }

    /// 处理本地历史标签页的键盘事件（支持过滤输入、标签输入、上下切换、回车对比和 Tab 切视图）。
    pub(in crate::app) fn local_history_key(
        &mut self,
        key: &Key,
        text: Option<&str>,
        cmd: bool,
    ) -> bool {
        let Some(id) = self
            .editor
            .active()
            .filter(|d| d.local_history)
            .map(|d| d.id)
        else {
            return false;
        };
        let (editing_label, filter_focused) = self
            .local_history
            .tabs
            .get(&id)
            .map_or((false, false), |t| {
                (t.label_input.is_some(), t.filter_focused)
            });

        if editing_label {
            match key {
                Key::Named(NamedKey::Escape) => {
                    if let Some(tab) = self.local_history.tabs.get_mut(&id) {
                        tab.label_input = None;
                    }
                    self.request_redraw();
                    return true;
                }
                Key::Named(NamedKey::Enter) => {
                    let val = self
                        .local_history
                        .tabs
                        .get(&id)
                        .and_then(|t| t.label_input.as_ref().map(|f| f.text().to_owned()))
                        .unwrap_or_default();
                    self.local_history_submit_label(id, &val);
                    return true;
                }
                _ => {
                    if let Some(mut field) = self
                        .local_history
                        .tabs
                        .get_mut(&id)
                        .and_then(|t| t.label_input.take())
                    {
                        let changed = self.edit_text_field_key(&mut field, key, text, cmd);
                        if let Some(tab) = self.local_history.tabs.get_mut(&id) {
                            tab.label_input = Some(field);
                        }
                        if changed {
                            self.request_redraw();
                        }
                    }
                }
            }
            return true;
        }

        if filter_focused {
            match key {
                Key::Named(NamedKey::Escape) => {
                    if let Some(tab) = self.local_history.tabs.get_mut(&id) {
                        tab.filter_focused = false;
                        if !tab.filter.text().is_empty() {
                            tab.filter.set_text("");
                        }
                    }
                    self.local_history_refresh_tab(id);
                    self.request_redraw();
                    return true;
                }
                Key::Named(NamedKey::Enter) => {
                    if let Some(tab) = self.local_history.tabs.get_mut(&id) {
                        tab.filter_focused = false;
                    }
                    self.request_redraw();
                    return true;
                }
                _ => {
                    if let Some(mut field) = self
                        .local_history
                        .tabs
                        .get_mut(&id)
                        .map(|t| std::mem::take(&mut t.filter))
                    {
                        let before = field.text().to_owned();
                        let handled = self.edit_text_field_key(&mut field, key, text, cmd);
                        let changed = field.text() != before;
                        if let Some(tab) = self.local_history.tabs.get_mut(&id) {
                            tab.filter = field;
                            if changed {
                                tab.selected = 0;
                                tab.left_scroll = 0.0;
                            }
                        }
                        if changed {
                            self.local_history_refresh_tab(id);
                        }
                        if handled {
                            self.request_redraw();
                        }
                    }
                }
            }
            return true;
        }

        let Some((selected, count, is_dir, mode)) = self.local_history.tabs.get(&id).map(|t| {
            (
                t.selected,
                t.len(),
                matches!(t.scope, LocalHistoryScope::Dir { .. }),
                t.mode,
            )
        }) else {
            return false;
        };

        match key {
            Key::Named(NamedKey::ArrowUp) => {
                if count > 0 {
                    self.local_history_select(id, selected.saturating_sub(1));
                }
                true
            }
            Key::Named(NamedKey::ArrowDown) => {
                if count > 0 {
                    self.local_history_select(id, (selected + 1).min(count - 1));
                }
                true
            }
            Key::Named(NamedKey::Enter) => {
                self.local_history_diff_selected_with_local(id);
                true
            }
            Key::Named(NamedKey::Tab) if is_dir => {
                let next = match mode {
                    LocalHistoryMode::RevisionChanges => LocalHistoryMode::CompareWithLocal,
                    LocalHistoryMode::CompareWithLocal => LocalHistoryMode::RevisionChanges,
                };
                self.local_history_set_mode(id, next);
                true
            }
            Key::Character(c) if c.as_str() == "/" && !cmd => {
                if let Some(tab) = self.local_history.tabs.get_mut(&id) {
                    tab.filter_focused = true;
                }
                self.request_redraw();
                true
            }
            _ => false,
        }
    }

    // -------------------------------------------------------------------------
    // 左侧文件面板底部「本地历史」可折叠分节
    // -------------------------------------------------------------------------

    /// 左侧文件面板底部的「本地历史」分节当前是否可见。
    pub(crate) fn local_history_panel_enabled(&self) -> bool {
        if self.panels.sidebar.view != winc_layout::SidebarView::Files {
            return false;
        }
        if let Some(root) = self.editor.root()
            && !winc_backend::is_remote(root)
            && self.local_history_settings(root).enabled
        {
            return true;
        }
        self.extra_folders().into_iter().any(|extra| {
            !winc_backend::is_remote(&extra) && self.local_history_settings(&extra).enabled
        })
    }

    /// 左侧文件面板「本地历史」分节是否正在绘制（侧栏展开且高度大于 0）。
    pub(crate) fn local_history_panel_shown(&self) -> bool {
        self.layout.sidebar.right() > 0.0
            && self.layout.local_history_panel.h > OUTLINE_HEADER
            && !self.local_history.panel.collapsed
    }

    /// 侧栏大纲存在时，需要为大纲保留的最小高度（标题行，展开时外加 `OUTLINE_MIN`）。
    fn sidebar_outline_reserve(&self) -> f32 {
        if self.outline_docked() || self.config.outline == Some(false) {
            return 0.0;
        }
        if self.panels.outline.open {
            OUTLINE_HEADER + OUTLINE_MIN
        } else {
            OUTLINE_HEADER
        }
    }

    /// 在文件树区域底部切分出「本地历史」分节（位于大纲下方或直接紧贴文件树底部）。
    pub(in crate::app) fn place_local_history_panel(&mut self) {
        let enabled = self.local_history_panel_enabled();
        let outline_reserve = self.sidebar_outline_reserve();
        let l = &mut self.layout;
        l.local_history_panel = Rect::default();
        if l.tree.h <= 0.0 || !enabled {
            return;
        }
        let room = (l.tree.h - OUTLINE_HEADER - TREE_MIN_KEEP - outline_reserve).max(0.0);
        let body = if self.local_history.panel.collapsed || room <= 0.0 {
            0.0
        } else {
            self.local_history
                .panel
                .height
                .clamp(PANEL_MIN_HEIGHT.min(room), room)
        };
        let total = (OUTLINE_HEADER + body).min(l.tree.h);
        l.local_history_panel = Rect::new(l.tree.x, l.tree.bottom() - total, l.tree.w, total);
        l.tree.h -= total;
        self.local_history.panel.scroll = self
            .local_history
            .panel
            .scroll
            .clamp(0.0, self.local_history_panel_max_scroll());
    }

    /// 左侧文件面板「本地历史」分节标题行区域。
    pub(crate) fn local_history_panel_header(&self) -> Rect {
        let r = self.layout.local_history_panel;
        Rect::new(r.x, r.y, r.w, OUTLINE_HEADER.min(r.h))
    }

    /// 左侧文件面板「本地历史」分节列表区域。
    pub(crate) fn local_history_panel_list(&self) -> Rect {
        let r = self.layout.local_history_panel;
        let h = self.local_history_panel_header().h;
        Rect::new(r.x, r.y + h, r.w, (r.h - h - PANEL_BOTTOM_PAD).max(0.0))
    }

    /// 左侧文件面板「本地历史」分节上沿可拖动分隔条（展开时有效）。
    pub(crate) fn local_history_panel_divider(&self) -> Rect {
        let r = self.layout.local_history_panel;
        if self.local_history.panel.collapsed || r.h <= 0.0 || r.w <= 0.0 {
            return Rect::default();
        }
        Rect::new(r.x, r.y - 4.0, r.w, 7.0)
    }

    /// 返回侧栏「本地历史」分节上沿分隔线当前是否处于悬停或拖动状态。
    pub(crate) fn local_history_panel_divider_active(&self) -> bool {
        matches!(self.pointer.drag, Drag::LocalHistoryPanelDivider { .. })
            || self.pointer.hover == Hover::LocalHistoryPanelDivider
    }

    /// 开始拖动左侧「本地历史」分节上沿分隔条，返回起始纵坐标、当前列表高度，以及若上方大纲
    /// 处于展开状态时大纲符号列表的当前高度。
    pub(in crate::app) fn local_history_panel_drag_start(&self, y: f32) -> (f32, f32, Option<f32>) {
        let history_h = (self.layout.local_history_panel.h - OUTLINE_HEADER).max(0.0);
        let outline_h = (!self.outline_docked()
            && self.config.outline != Some(false)
            && self.panels.outline.open
            && self.layout.outline.h > OUTLINE_HEADER)
            .then(|| self.outline_list().h);
        (y, history_h, outline_h)
    }

    /// 拖动调整左侧「本地历史」分节高度；若上方大纲同步展开，则联动分配大纲与本地历史之间的高度。
    pub(in crate::app) fn drag_local_history_panel_divider(
        &mut self,
        start: f32,
        size: f32,
        outline_size: Option<f32>,
        y: f32,
    ) {
        self.local_history.panel.height = (size - (y - start)).max(PANEL_MIN_HEIGHT);
        self.relayout();
        let actual_history = (self.layout.local_history_panel.h - OUTLINE_HEADER).max(0.0);
        if let Some(start_outline) = outline_size {
            let applied = actual_history - size;
            self.panels.outline.motion = None;
            self.panels.outline.height = (start_outline - applied).max(OUTLINE_MIN);
            self.relayout();
            self.panels.outline.height = self.outline_list().h;
        }
        self.local_history.panel.height =
            (self.layout.local_history_panel.h - OUTLINE_HEADER).max(PANEL_MIN_HEIGHT);
        self.request_redraw();
    }

    /// 双击左侧「本地历史」分节上沿分隔条，恢复默认高度。
    pub(in crate::app) fn reset_local_history_panel_height(&mut self) {
        if self.local_history.panel.collapsed {
            return;
        }
        self.local_history.panel.height = PANEL_DEFAULT_HEIGHT;
        self.relayout();
        self.request_redraw();
    }

    /// 左侧「本地历史」分节最大纵向滚动位置。
    pub(in crate::app) fn local_history_panel_max_scroll(&self) -> f32 {
        let content = self.local_history.panel.len() as f32 * winc_theme::TREE_ROW;
        (content - self.local_history_panel_list().h).max(0.0)
    }

    /// 推断左侧「本地历史」分节当前应跟随的目标（工作区根、作用域及标题名）。
    fn desired_panel_scope(&self) -> Option<(PathBuf, LocalHistoryScope, String)> {
        if self.focus == Focus::Tree
            && let Some(ws) = &self.editor.workspace
            && let Some(selected) = ws.current_path()
            && let Some((root, rel)) = self.local_workspace_rel(selected)
        {
            if self.is_folder(selected) {
                let name = if rel.is_empty() {
                    display_name(&root).into_owned()
                } else {
                    display_name(selected).into_owned()
                };
                return Some((root, LocalHistoryScope::Dir { rel_path: rel }, name));
            }
            let name = display_name(selected).into_owned();
            return Some((root, LocalHistoryScope::File { rel_path: rel }, name));
        }
        if let Some(doc) = self.editor.active() {
            if let Some(path) = doc.path.as_deref()
                && let Some((root, rel)) = self.local_workspace_rel(path)
            {
                let name = display_name(path).into_owned();
                return Some((root, LocalHistoryScope::File { rel_path: rel }, name));
            }
            if doc.local_history
                && let Some(tab) = self.local_history.tabs.get(&doc.id)
            {
                let name = match &tab.scope {
                    LocalHistoryScope::File { rel_path } => {
                        display_name(&tab.workspace_root.join(rel_path)).into_owned()
                    }
                    LocalHistoryScope::Dir { rel_path } if rel_path.is_empty() => {
                        display_name(&tab.workspace_root).into_owned()
                    }
                    LocalHistoryScope::Dir { rel_path } => {
                        display_name(&tab.workspace_root.join(rel_path)).into_owned()
                    }
                };
                return Some((tab.workspace_root.clone(), tab.scope.clone(), name));
            }
            if let Some(diff) = doc.diff.as_deref()
                && let Some(path) = diff.new.path.as_deref().or(diff.old.path.as_deref())
                && let Some((root, rel)) = self.local_workspace_rel(path)
            {
                let name = display_name(path).into_owned();
                return Some((root, LocalHistoryScope::File { rel_path: rel }, name));
            }
        }
        if let Some(ws) = &self.editor.workspace
            && let Some(selected) = ws.current_path()
            && let Some((root, rel)) = self.local_workspace_rel(selected)
        {
            let name = display_name(selected).into_owned();
            let scope = if self.is_folder(selected) {
                LocalHistoryScope::Dir { rel_path: rel }
            } else {
                LocalHistoryScope::File { rel_path: rel }
            };
            return Some((root, scope, name));
        }
        if let Some(root) = self.editor.root().filter(|r| !winc_backend::is_remote(r))
            && self.local_history_settings(root).enabled
        {
            let name = display_name(root).into_owned();
            return Some((
                root.to_path_buf(),
                LocalHistoryScope::Dir {
                    rel_path: String::new(),
                },
                name,
            ));
        }
        for extra in self.extra_folders() {
            if !winc_backend::is_remote(&extra) && self.local_history_settings(&extra).enabled {
                let name = display_name(&extra).into_owned();
                return Some((
                    extra,
                    LocalHistoryScope::Dir {
                        rel_path: String::new(),
                    },
                    name,
                ));
            }
        }
        let root = self.editor.root().filter(|r| !winc_backend::is_remote(r))?;
        let name = display_name(root).into_owned();
        Some((
            root.to_path_buf(),
            LocalHistoryScope::Dir {
                rel_path: String::new(),
            },
            name,
        ))
    }

    /// 按需同步左侧「本地历史」分节的时间线数据（仅在目标或历史版本号变化时查询）。
    pub(crate) fn sync_local_history_panel(&mut self) {
        if self.layout.local_history_panel.h <= 0.0 {
            return;
        }
        let desired = self.desired_panel_scope();
        let same_scope = match (&self.local_history.panel.scope, &desired) {
            (Some((r1, s1)), Some((r2, s2, _))) => r1 == r2 && s1 == s2,
            (None, None) => true,
            _ => false,
        };
        if same_scope && self.local_history.panel.synced_gen == self.local_history.panel.generation
        {
            return;
        }
        self.local_history.panel.synced_gen = self.local_history.panel.generation;
        let Some((root, scope, name)) = desired else {
            self.local_history.panel.scope = None;
            self.local_history.panel.target_name.clear();
            self.local_history.panel.file_entries.clear();
            self.local_history.panel.dir_revisions.clear();
            self.local_history.panel.selected = None;
            return;
        };
        let settings = self.local_history_settings(&root);
        let (file_entries, dir_revisions) = if settings.enabled
            && let Some(store) = self.ensure_local_history_store(&root, &settings)
        {
            let _ = store.reload();
            match &scope {
                LocalHistoryScope::File { rel_path } => (store.file_history(rel_path), Vec::new()),
                LocalHistoryScope::Dir { rel_path } => (
                    Vec::new(),
                    store.dir_history(
                        rel_path,
                        &HistoryQuery {
                            text: String::new(),
                            source: None,
                        },
                    ),
                ),
            }
        } else {
            (Vec::new(), Vec::new())
        };
        if !same_scope {
            self.local_history.panel.selected = None;
            self.local_history.panel.scroll = 0.0;
        }
        self.local_history.panel.scope = Some((root, scope));
        self.local_history.panel.target_name = name;
        self.local_history.panel.file_entries = file_entries;
        self.local_history.panel.dir_revisions = dir_revisions;
    }

    /// 响应左侧文件面板「本地历史」分节上的点击。
    pub(in crate::app) fn press_local_history_panel(&mut self, target: LocalHistoryPanelTarget) {
        match target {
            LocalHistoryPanelTarget::Header => {
                self.local_history.panel.collapsed = !self.local_history.panel.collapsed;
                self.relayout();
                self.request_redraw();
            }
            LocalHistoryPanelTarget::OpenFull => {
                self.local_history_panel_open_full();
            }
            LocalHistoryPanelTarget::Row(row) | LocalHistoryPanelTarget::RowCompare(row) => {
                self.local_history.panel.selected = Some(row);
                self.local_history_panel_compare_row(row);
            }
            LocalHistoryPanelTarget::RowRestore(row) => {
                self.local_history.panel.selected = Some(row);
                self.local_history_panel_restore_row(row);
            }
        }
    }

    /// 在完整本地历史标签页中打开当前左侧面板聚焦的文件或目录。
    pub(in crate::app) fn local_history_panel_open_full(&mut self) {
        let Some((root, scope)) = self.local_history.panel.scope.clone() else {
            return;
        };
        match scope {
            LocalHistoryScope::File { rel_path } => {
                self.open_local_history_for_file(&root.join(rel_path));
            }
            LocalHistoryScope::Dir { rel_path } => {
                let target = if rel_path.is_empty() {
                    root
                } else {
                    root.join(rel_path)
                };
                self.open_local_history_for_dir(&target);
            }
        }
    }

    /// 从左侧面板直接将第 `row` 条历史与当前本地内容打开并排 Diff。
    pub(in crate::app) fn local_history_panel_compare_row(&mut self, row: usize) {
        let Some((root, scope)) = self.local_history.panel.scope.clone() else {
            return;
        };
        match scope {
            LocalHistoryScope::File { rel_path } => {
                let Some(entry) = self.local_history.panel.file_entries.get(row).cloned() else {
                    return;
                };
                let Some(version) = entry.version else {
                    return;
                };
                self.local_history_open_file_diff_with_local(
                    &root,
                    entry.file_id,
                    version,
                    entry.rev_id,
                    &rel_path,
                );
            }
            LocalHistoryScope::Dir { rel_path } => {
                let dir = if rel_path.is_empty() {
                    root
                } else {
                    root.join(rel_path)
                };
                self.open_local_history_for_dir(&dir);
                if let Some(id) = self
                    .editor
                    .active()
                    .filter(|d| d.local_history)
                    .map(|d| d.id)
                {
                    if let Some(tab) = self.local_history.tabs.get_mut(&id) {
                        let count = tab.len();
                        if count > 0 {
                            tab.selected = row.min(count - 1);
                        }
                        tab.mode = LocalHistoryMode::CompareWithLocal;
                    }
                    self.local_history_refresh_tab(id);
                }
            }
        }
    }

    /// 从左侧面板打开第 `row` 条单文件历史与上一版本的并排 Diff。
    pub(in crate::app) fn local_history_panel_diff_prev_row(&mut self, row: usize) {
        let Some((root, LocalHistoryScope::File { .. })) = self.local_history.panel.scope.clone()
        else {
            self.local_history_panel_compare_row(row);
            return;
        };
        let Some(entry) = self.local_history.panel.file_entries.get(row).cloned() else {
            return;
        };
        let (Some(prev), Some(cur)) = (entry.prev_version, entry.version) else {
            self.local_history_panel_compare_row(row);
            return;
        };
        let settings = self.local_history_settings(&root);
        let Some(store) = self.ensure_local_history_store(&root, &settings) else {
            return;
        };
        let (Ok(old_text), Ok(new_text)) = (
            store.reconstruct_file(entry.file_id, prev),
            store.reconstruct_file(entry.file_id, cur),
        ) else {
            return;
        };
        let name = display_name(Path::new(&entry.path)).into_owned();
        let lang = winc_syntax::detect(&name);
        let mut view = DiffView::new_with(
            DiffSide::new(format!("{name} (v{prev})"), &old_text, None, lang),
            DiffSide::new(format!("{name} (v{cur})"), &new_text, None, lang),
            self.config.diff_indent_heuristic != Some(false),
        );
        view.snapshot_path = Some(root.join(&entry.path));
        view.banner = Some(DiffBanner {
            version: format!("#{}", entry.rev_id),
            subject: entry
                .label
                .unwrap_or_else(|| source_label(entry.source).to_owned()),
            detail: format_timestamp(entry.timestamp_ms),
        });
        self.editor
            .show_diff(&format!("{name} (v{prev} ↔ v{cur})"), view);
        self.apply_diff_layout();
        self.apply_diff_collapse();
        self.relayout();
        self.request_redraw();
    }

    /// 从左侧面板直接将文件或目录回退到第 `row` 条历史版本。
    pub(in crate::app) fn local_history_panel_restore_row(&mut self, row: usize) {
        let Some((root, scope)) = self.local_history.panel.scope.clone() else {
            return;
        };
        match scope {
            LocalHistoryScope::File { rel_path } => {
                let Some(entry) = self.local_history.panel.file_entries.get(row).cloned() else {
                    return;
                };
                let Some(version) = entry.version else {
                    return;
                };
                self.local_history_restore_file_version(&root, entry.file_id, version, &rel_path);
            }
            LocalHistoryScope::Dir { rel_path } => {
                let Some(rev_id) = self
                    .local_history
                    .panel
                    .dir_revisions
                    .get(row)
                    .map(|r| r.rev_id)
                else {
                    return;
                };
                self.local_history_ask_restore_dir(root, rel_path, rev_id);
            }
        }
    }
}

/// 返回变更来源对应的本地化名称。
pub(crate) fn source_label(source: ChangeSource) -> &'static str {
    match source {
        ChangeSource::Save => t!("workspace-local-history-source-save"),
        ChangeSource::AutoSave => t!("workspace-local-history-source-auto-save"),
        ChangeSource::Format => t!("workspace-local-history-source-format"),
        ChangeSource::Create => t!("workspace-local-history-source-create"),
        ChangeSource::Delete => t!("workspace-local-history-source-delete"),
        ChangeSource::Rename => t!("workspace-local-history-source-rename"),
        ChangeSource::Move => t!("workspace-local-history-source-move"),
        ChangeSource::Copy => t!("workspace-local-history-source-copy"),
        ChangeSource::ReplaceAll => t!("workspace-local-history-source-replace-all"),
        ChangeSource::Restore => t!("workspace-local-history-source-restore"),
        ChangeSource::Label => t!("workspace-local-history-source-label"),
        ChangeSource::External => t!("workspace-local-history-source-external"),
    }
}

/// 返回本地目录差异类型对应的本地化标签。
pub(crate) fn local_diff_label(kind: LocalDiffKind) -> &'static str {
    match kind {
        LocalDiffKind::Modified => t!("workspace-local-history-diff-modified"),
        LocalDiffKind::AddedLocally => t!("workspace-local-history-diff-added-local"),
        LocalDiffKind::DeletedLocally => t!("workspace-local-history-diff-deleted-local"),
        LocalDiffKind::DirAddedLocally => t!("workspace-local-history-diff-dir-added"),
        LocalDiffKind::DirDeletedLocally => t!("workspace-local-history-diff-dir-deleted"),
    }
}

/// 将毫秒时间戳格式化为本机时区的时间标注（如 `今天 14:32:05`、`昨天 09:15`、`12-24 14:32` 或 `2025-12-24 14:32`）。
pub(crate) fn format_timestamp(timestamp_ms: u64) -> String {
    let secs = (timestamp_ms / 1000).try_into().unwrap_or(i64::MAX);
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
        .try_into()
        .unwrap_or(i64::MAX);
    let (y, mo, d, h, mi, s) = crate::system::local_time_at(secs);
    let (ny, nmo, nd, ..) = crate::system::local_time_at(now_secs);
    let day = crate::system::days_from_civil(i64::from(y), i64::from(mo), i64::from(d));
    let today = crate::system::days_from_civil(i64::from(ny), i64::from(nmo), i64::from(nd));
    let clock_sec = format!("{h:02}:{mi:02}:{s:02}");
    let clock = format!("{h:02}:{mi:02}");
    if day == today {
        t!("git-time-today", time = clock_sec)
    } else if day + 1 == today {
        t!("git-time-yesterday", time = clock)
    } else if y == ny {
        format!("{mo:02}-{d:02} {clock}")
    } else {
        format!("{y:04}-{mo:02}-{d:02} {clock}")
    }
}

/// 左侧窄面板使用的紧凑时间标注（如 `14:32:05`、`昨天 09:15`、`12-24 14:32`）。
pub(crate) fn format_panel_timestamp(timestamp_ms: u64) -> String {
    let secs = (timestamp_ms / 1000).try_into().unwrap_or(i64::MAX);
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
        .try_into()
        .unwrap_or(i64::MAX);
    let (y, mo, d, h, mi, s) = crate::system::local_time_at(secs);
    let (ny, nmo, nd, ..) = crate::system::local_time_at(now_secs);
    let day = crate::system::days_from_civil(i64::from(y), i64::from(mo), i64::from(d));
    let today = crate::system::days_from_civil(i64::from(ny), i64::from(nmo), i64::from(nd));
    if day == today {
        format!("{h:02}:{mi:02}:{s:02}")
    } else if day + 1 == today {
        let clock = format!("{h:02}:{mi:02}");
        t!("git-time-yesterday", time = clock)
    } else if y == ny {
        format!("{mo:02}-{d:02} {h:02}:{mi:02}")
    } else {
        format!("{y:04}-{mo:02}-{d:02}")
    }
}

/// 返回单文件事件种类的展示文字。
pub(crate) fn file_event_summary(entry: &FileHistoryEntry) -> String {
    match &entry.kind {
        FileEventKind::InitialBaseline => t!("workspace-local-history-baseline").to_owned(),
        FileEventKind::Renamed { from } => format!("{from} → {}", entry.path),
        _ => source_label(entry.source).to_owned(),
    }
}
