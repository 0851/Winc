//! 本地历史核心存储引擎：事务记录、文件与目录历史查询、时间点树重建、本地 Diff 与恢复。

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use winc_core::diff::line_hunks;

use crate::delta::{self, content_hash, split_lines_exact};
use crate::filter::{HistoryFilter, SkipReason, normalize_rel_path};
use crate::journal::{self, ChangeSource, HistoryOp, Revision, path_in_dir, rebase_dir_prefix};

/// 历史存储目录的进程级独占写锁。
///
/// 持有该锁期间其他进程无法同时写入同一历史目录；释放锁或进程退出时由操作系统自动回收。
#[derive(Debug)]
pub struct HistoryLock {
    _file: File,
}

impl HistoryLock {
    /// 尝试获取历史存储目录 `storage_root` 的非阻塞独占锁；已被其他实例占用时返回 `Ok(None)`。
    ///
    /// # Errors
    ///
    /// 创建目录或锁文件失败时返回错误。
    pub fn try_acquire(storage_root: &Path) -> io::Result<Option<Self>> {
        fs::create_dir_all(storage_root)?;
        let lock_path = storage_root.join("lock");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self { _file: file })),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(err)) => Err(err),
        }
    }
}

/// 内存中跟踪的单个活动文件状态。
#[derive(Debug, Clone)]
struct ActiveFileState {
    file_id: u64,
    latest_version: Option<u32>,
    last_hash: Option<u64>,
}

/// 单文件历史时间线中的一条记录（按时间倒序展示）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileHistoryEntry {
    /// 对应的日志修订编号。
    pub rev_id: u64,
    /// 毫秒时间戳。
    pub timestamp_ms: u64,
    /// 变更来源。
    pub source: ChangeSource,
    /// 修订标签（含后续通过 `LabelUpdated` 更新后的最新标签）。
    pub label: Option<String>,
    /// 跨重命名稳定的文件标识。
    pub file_id: u64,
    /// 当时的相对路径。
    pub path: String,
    /// 该版本在 `.delta` 中的版本号（删除/重命名/跳过内容时可能指向最后一个可用版本或 `None`）。
    pub version: Option<u32>,
    /// 上一版本号（便于直接查看本次修改的增量差异）。
    pub prev_version: Option<u32>,
    /// 新增行数。
    pub added_lines: u32,
    /// 删除行数。
    pub removed_lines: u32,
    /// 操作类型说明。
    pub kind: FileEventKind,
    /// 若内容未记录增量的原因。
    pub skip: Option<SkipReason>,
}

/// 单文件历史记录的事件种类。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileEventKind {
    /// 首次修改前捕获的初始基线（用于恢复到第一次保存前的原始内容）。
    InitialBaseline,
    /// 新建文件。
    Created,
    /// 修改保存。
    Modified,
    /// 删除文件。
    Deleted,
    /// 重命名或移动（记录来源路径）。
    Renamed {
        /// 原相对路径。
        from: String,
    },
}

/// 目录历史时间线中的一条修订摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirRevisionSummary {
    /// 修订编号。
    pub rev_id: u64,
    /// 毫秒时间戳。
    pub timestamp_ms: u64,
    /// 变更来源。
    pub source: ChangeSource,
    /// 生效的标签。
    pub label: Option<String>,
    /// 落在当前查询目录范围内的操作列表。
    pub ops: Vec<HistoryOp>,
}

/// 目录或文件历史的搜索过滤条件。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HistoryQuery {
    /// 关键词（不区分大小写匹配路径、标签或来源名）。
    pub text: String,
    /// 按来源类型精确过滤。
    pub source: Option<ChangeSource>,
}

/// 某一修订时间点下的目录虚拟快照。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TreeSnapshot {
    /// 相对路径 -> `(file_id, latest_version)`。
    pub files: BTreeMap<String, (u64, Option<u32>)>,
    /// 该时间点存在的相对目录路径集合。
    pub dirs: BTreeSet<String>,
}

/// 历史时间点与当前本地磁盘的差异类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalDiffKind {
    /// 文件在历史点与本地均存在，但内容不同。
    Modified,
    /// 文件在历史点之后于本地新增。
    AddedLocally,
    /// 文件在历史点存在，但当前本地已删除。
    DeletedLocally,
    /// 目录在历史点之后于本地新增。
    DirAddedLocally,
    /// 目录在历史点存在，但当前本地已删除。
    DirDeletedLocally,
}

/// 目录时间点与当前本地磁盘对比的单条差异项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalTreeDiffEntry {
    /// 相对于工作区根的 POSIX 路径。
    pub path: String,
    /// 差异类型。
    pub kind: LocalDiffKind,
    /// 若该文件在历史点存在，记录其 `(file_id, version)` 以便直接打开 Diff 或找回。
    pub history_ref: Option<(u64, Option<u32>)>,
}

/// 单文件历史版本与当前本地磁盘文件的差异结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalFileDiff {
    /// 历史版本的完整文本。
    pub history_text: String,
    /// 当前本地文件内容（本地文件已删除时为 `None`）。
    pub local_text: Option<String>,
    /// 两者内容是否完全一致。
    pub identical: bool,
    /// 历史版相对本地版的新增/删除行统计（`(added_in_local, removed_from_history)`）。
    pub stats: (u32, u32),
}

/// 目录批量回滚计划中的单项动作。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirRestoreAction {
    /// 创建缺失目录。
    CreateDir {
        /// 相对路径。
        path: String,
    },
    /// 恢复或重建文件到历史版本内容。
    WriteFile {
        /// 相对路径。
        path: String,
        /// 历史文件标识。
        file_id: u64,
        /// 历史版本号。
        version: u32,
        /// 当前本地是否缺失（`true` 表示找回已删文件，`false` 表示覆盖本地修改）。
        recreate: bool,
    },
    /// 删除历史点之后在本地新增的文件。
    DeleteLocalFile {
        /// 相对路径。
        path: String,
    },
    /// 删除历史点之后在本地新增的空目录。
    DeleteLocalDir {
        /// 相对路径。
        path: String,
    },
}

/// 目录批量回滚前的确认计划。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirRestorePlan {
    /// 目标修订编号。
    pub rev_id: u64,
    /// 目标目录相对路径（空字符串表示工作区根）。
    pub dir_rel: String,
    /// 待执行动作列表。
    pub actions: Vec<DirRestoreAction>,
}

/// 删除前捕获的待删路径快照（文件和子目录）。
#[derive(Debug, Clone, Default)]
pub struct DeleteSnapshot {
    /// 待删文件：`(rel_path, bytes)`。
    pub files: Vec<(String, Vec<u8>)>,
    /// 待删目录相对路径列表（子目录在前，父目录在后）。
    pub dirs: Vec<String>,
}

/// 单个本地工作区的修改历史存储实例。
pub struct HistoryStore {
    workspace_root: PathBuf,
    storage_root: PathBuf,
    revisions: Vec<Revision>,
    /// 修订编号 -> 生效标签（合并 `LabelUpdated` 后的最新值）。
    effective_labels: HashMap<u64, String>,
    next_rev_id: u64,
    next_file_id: u64,
    /// 当前活动路径 -> 文件状态。
    active_files: BTreeMap<String, ActiveFileState>,
    /// 最近一次见到的 `path -> file_id`（包括已删除路径，用于找回被删文件的历史）。
    last_file_id_by_path: HashMap<String, u64>,
    /// `file_id ->` 最新写入的版本号（不随删除重置，确保同 `file_id` 版本号单调递增）。
    file_latest_version: HashMap<u64, u32>,
    /// 可选进程写锁；首次落盘时按需获取。
    lock: Option<HistoryLock>,
}

impl HistoryStore {
    /// 打开或准备一个工作区的历史存储实例。
    ///
    /// 若存储目录尚未存在，不会提前在磁盘创建任何目录或文件（延迟到第一条实际记录写入时创建）。
    ///
    /// # Errors
    ///
    /// 已有日志文件损坏无法读取文件头时返回错误。
    pub fn open(workspace_root: PathBuf, storage_root: PathBuf) -> io::Result<Self> {
        let mut store = Self {
            workspace_root,
            storage_root,
            revisions: Vec::new(),
            effective_labels: HashMap::new(),
            next_rev_id: 1,
            next_file_id: 1,
            active_files: BTreeMap::new(),
            last_file_id_by_path: HashMap::new(),
            file_latest_version: HashMap::new(),
            lock: None,
        };
        store.reload()?;
        Ok(store)
    }

    /// 返回工作区根目录。
    pub fn workspace_root(&self) -> &Path {
        &self.workspace_root
    }

    /// 返回当前生效的历史存储根目录。
    pub fn storage_root(&self) -> &Path {
        &self.storage_root
    }

    /// 返回日志文件路径。
    pub fn journal_path(&self) -> PathBuf {
        self.storage_root.join("journal.log")
    }

    /// 返回增量对象根目录。
    pub fn objects_dir(&self) -> PathBuf {
        self.storage_root.join("objects")
    }

    /// 返回单个 `file_id` 对应的分片 `.delta` 文件路径。
    pub fn object_path(&self, file_id: u64) -> PathBuf {
        let shard = format!("{:02x}", file_id & 0xff);
        self.objects_dir()
            .join(shard)
            .join(format!("{file_id:016x}.delta"))
    }

    /// 返回全部已加载修订记录（按时间正序）。
    pub fn revisions(&self) -> &[Revision] {
        &self.revisions
    }

    /// 返回修订 `rev_id` 生效的标签。
    pub fn effective_label(&self, rev_id: u64) -> Option<&str> {
        self.effective_labels.get(&rev_id).map(String::as_str)
    }

    /// 从磁盘重新加载 `journal.log` 并重建内存索引。
    ///
    /// # Errors
    ///
    /// 读取日志失败时返回错误。
    pub fn reload(&mut self) -> io::Result<()> {
        let revisions = journal::read_all(&self.journal_path())?;
        self.revisions = revisions;
        self.rebuild_index();
        Ok(())
    }

    /// 记录一次文件保存操作（使用当前系统时间）。
    ///
    /// - `baseline_before`：若该文件尚未被历史跟踪，且提供了保存前的原始磁盘内容，自动先落一帧
    ///   `v1` 基线再写 `v1 -> v2` 增量，确保第一次保存就能立即做 Diff 和恢复。
    /// - 若内容与该文件上次记录的哈希完全一致，自动去重并返回 `Ok(None)`。
    ///
    /// # Errors
    ///
    /// 磁盘写入失败时返回错误。
    pub fn record_file_save(
        &mut self,
        rel_path: &str,
        baseline_before: Option<&str>,
        new_content: &str,
        source: ChangeSource,
        filter: &HistoryFilter,
    ) -> io::Result<Option<u64>> {
        self.record_file_save_at(
            rel_path,
            baseline_before,
            new_content,
            source,
            now_ms(),
            filter,
        )
    }

    /// 同 [`Self::record_file_save`]，允许显式传入毫秒时间戳（便于测试）。
    ///
    /// # Errors
    ///
    /// 磁盘写入失败时返回错误。
    pub fn record_file_save_at(
        &mut self,
        rel_path: &str,
        baseline_before: Option<&str>,
        new_content: &str,
        source: ChangeSource,
        timestamp_ms: u64,
        filter: &HistoryFilter,
    ) -> io::Result<Option<u64>> {
        let rel = normalize_rel_str(rel_path);
        if rel.is_empty() || filter.should_ignore_rel(&rel, false) {
            return Ok(None);
        }

        let new_bytes = new_content.as_bytes();
        let new_hash = content_hash(new_bytes);
        if let Some(existing) = self.active_files.get(&rel)
            && existing.last_hash == Some(new_hash)
        {
            return Ok(None);
        }

        self.ensure_initialized()?;
        let rev_id = self.next_rev_id;

        let op = match filter.check_content(new_bytes) {
            Err(skip) => {
                let file_id = self.ensure_file_id(&rel);
                let prev_version = self.active_files.get(&rel).and_then(|s| s.latest_version);
                HistoryOp::FileModified {
                    file_id,
                    path: rel.clone(),
                    prev_version,
                    version: None,
                    added_lines: 0,
                    removed_lines: 0,
                    skip: Some(skip),
                }
            }
            Ok(text) => {
                let existed = self.active_files.get(&rel).cloned();
                let file_id = existed
                    .as_ref()
                    .map_or_else(|| self.alloc_file_id(), |s| s.file_id);
                let obj_path = self.object_path(file_id);

                let (prev_version, res) = match existed {
                    Some(state) => {
                        let prev_text = state
                            .latest_version
                            .and_then(|v| delta::reconstruct_version(&obj_path, v).ok());
                        let res =
                            delta::append_version(&obj_path, rev_id, prev_text.as_deref(), text)?;
                        (state.latest_version, res)
                    }
                    None => {
                        // 首次跟踪已有文件时，若提供了不同的修改前内容，先记录 v1 基线，再写 v2 增量。
                        if let Some(before) = baseline_before
                            && before != text
                            && filter.check_content(before.as_bytes()).is_ok()
                        {
                            let base_res = delta::append_version(&obj_path, rev_id, None, before)?;
                            let delta_res =
                                delta::append_version(&obj_path, rev_id, Some(before), text)?;
                            (Some(base_res.version), delta_res)
                        } else {
                            let res = delta::append_version(&obj_path, rev_id, None, text)?;
                            (None, res)
                        }
                    }
                };

                self.active_files.insert(
                    rel.clone(),
                    ActiveFileState {
                        file_id,
                        latest_version: Some(res.version),
                        last_hash: Some(res.raw_hash),
                    },
                );
                self.last_file_id_by_path.insert(rel.clone(), file_id);
                self.file_latest_version.insert(file_id, res.version);

                HistoryOp::FileModified {
                    file_id,
                    path: rel,
                    prev_version,
                    version: Some(res.version),
                    added_lines: res.added_lines,
                    removed_lines: res.removed_lines,
                    skip: None,
                }
            }
        };

        self.commit_revision(rev_id, timestamp_ms, source, None, vec![op])?;
        Ok(Some(rev_id))
    }

    /// 记录一次文件创建操作。
    ///
    /// # Errors
    ///
    /// 磁盘写入失败时返回错误。
    pub fn record_file_created(
        &mut self,
        rel_path: &str,
        bytes: &[u8],
        source: ChangeSource,
        filter: &HistoryFilter,
    ) -> io::Result<Option<u64>> {
        let rel = normalize_rel_str(rel_path);
        if rel.is_empty() || filter.should_ignore_rel(&rel, false) {
            return Ok(None);
        }
        self.ensure_initialized()?;
        let rev_id = self.next_rev_id;
        let op = self.append_created_op(rev_id, &rel, bytes, filter)?;
        self.commit_revision(rev_id, now_ms(), source, None, vec![op])?;
        Ok(Some(rev_id))
    }

    /// 记录一次目录创建操作。
    ///
    /// # Errors
    ///
    /// 磁盘写入失败时返回错误。
    pub fn record_dir_created(
        &mut self,
        rel_path: &str,
        source: ChangeSource,
        filter: &HistoryFilter,
    ) -> io::Result<Option<u64>> {
        let rel = normalize_rel_str(rel_path);
        if rel.is_empty() || filter.should_ignore_rel(&rel, true) {
            return Ok(None);
        }
        self.ensure_initialized()?;
        let rev_id = self.next_rev_id;
        self.commit_revision(
            rev_id,
            now_ms(),
            source,
            None,
            vec![HistoryOp::DirCreated { path: rel }],
        )?;
        Ok(Some(rev_id))
    }

    /// 记录一次文件或目录重命名/移动操作。
    ///
    /// 文件重命名保留原有 `file_id`，单文件历史不中断；目录重命名同步迁移其下全部受跟踪子文件
    /// 的路径映射。
    ///
    /// # Errors
    ///
    /// 磁盘写入失败时返回错误。
    pub fn record_rename(
        &mut self,
        from_rel: &str,
        to_rel: &str,
        is_dir: bool,
        source: ChangeSource,
        filter: &HistoryFilter,
    ) -> io::Result<Option<u64>> {
        let from = normalize_rel_str(from_rel);
        let to = normalize_rel_str(to_rel);
        if from.is_empty() || to.is_empty() || from == to {
            return Ok(None);
        }
        let from_ignored = filter.should_ignore_rel(&from, is_dir);
        let to_ignored = filter.should_ignore_rel(&to, is_dir);
        if from_ignored && to_ignored {
            return Ok(None);
        }

        self.ensure_initialized()?;
        let rev_id = self.next_rev_id;

        let ops = if is_dir {
            let mut moved_children = Vec::new();
            let keys: Vec<String> = self
                .active_files
                .keys()
                .filter(|p| path_in_dir(p, &from))
                .cloned()
                .collect();
            for old_child in keys {
                if let Some(new_child) = rebase_dir_prefix(&old_child, &from, &to)
                    && let Some(state) = self.active_files.remove(&old_child)
                {
                    let fid = state.file_id;
                    self.active_files.insert(new_child.clone(), state);
                    self.last_file_id_by_path.insert(new_child.clone(), fid);
                    moved_children.push(HistoryOp::FileRenamed {
                        file_id: fid,
                        from: old_child,
                        to: new_child,
                    });
                }
            }
            let mut all = vec![HistoryOp::DirRenamed { from, to }];
            all.extend(moved_children);
            all
        } else {
            let file_id = if let Some(state) = self.active_files.remove(&from) {
                let fid = state.file_id;
                self.active_files.insert(to.clone(), state);
                fid
            } else {
                // 若文件之前尚未被保存过，从目标位置读一次初始内容作为基线，确保重命名后可追溯。
                let fid = self.alloc_file_id();
                let abs_to = self.workspace_root.join(&to);
                if let Ok(bytes) = fs::read(&abs_to)
                    && let Ok(text) = filter.check_content(&bytes)
                    && let Ok(res) =
                        delta::append_version(&self.object_path(fid), rev_id, None, text)
                {
                    self.active_files.insert(
                        to.clone(),
                        ActiveFileState {
                            file_id: fid,
                            latest_version: Some(res.version),
                            last_hash: Some(res.raw_hash),
                        },
                    );
                    self.file_latest_version.insert(fid, res.version);
                }
                fid
            };
            self.last_file_id_by_path.insert(to.clone(), file_id);
            vec![HistoryOp::FileRenamed { file_id, from, to }]
        };

        self.commit_revision(rev_id, now_ms(), source, None, ops)?;
        Ok(Some(rev_id))
    }

    /// 在删除操作真正执行前，采集待删路径（单个文件或整个目录子树）的非过滤快照，用于记录可恢复
    /// 的删除历史。
    pub fn capture_before_delete(
        workspace_root: &Path,
        targets: &[PathBuf],
        filter: &HistoryFilter,
    ) -> DeleteSnapshot {
        let mut snap = DeleteSnapshot::default();
        let mut seen_files = BTreeSet::new();
        let mut seen_dirs = BTreeSet::new();

        for target in targets {
            let Ok(rel_os) = target.strip_prefix(workspace_root) else {
                continue;
            };
            let rel = normalize_rel_path(rel_os);
            if rel.is_empty() {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(target) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                if filter.should_ignore_rel(&rel, true) {
                    continue;
                }
                collect_dir_for_delete(
                    workspace_root,
                    target,
                    &rel,
                    filter,
                    &mut snap,
                    &mut seen_files,
                    &mut seen_dirs,
                );
            } else if meta.is_file() {
                if filter.should_ignore_rel(&rel, false) || !seen_files.insert(rel.clone()) {
                    continue;
                }
                let bytes = fs::read(target).unwrap_or_default();
                snap.files.push((rel, bytes));
            }
        }
        snap
    }

    /// 基于删除前捕获的 [`DeleteSnapshot`] 记录一次删除事务（支持单文件与整棵目录子树恢复）。
    ///
    /// # Errors
    ///
    /// 磁盘写入失败时返回错误。
    pub fn record_delete_snapshot(
        &mut self,
        snapshot: &DeleteSnapshot,
        source: ChangeSource,
        filter: &HistoryFilter,
    ) -> io::Result<Option<u64>> {
        if snapshot.files.is_empty() && snapshot.dirs.is_empty() {
            return Ok(None);
        }
        self.ensure_initialized()?;
        let rev_id = self.next_rev_id;
        let mut ops = Vec::with_capacity(snapshot.files.len() + snapshot.dirs.len());

        for (rel, bytes) in &snapshot.files {
            if filter.should_ignore_rel(rel, false) {
                continue;
            }
            let existing = self.active_files.remove(rel);
            let file_id = existing
                .as_ref()
                .map_or_else(|| self.alloc_file_id(), |s| s.file_id);
            let obj_path = self.object_path(file_id);
            let last_version = match filter.check_content(bytes) {
                Ok(text) => {
                    let h = content_hash(text.as_bytes());
                    if existing.as_ref().and_then(|s| s.last_hash) == Some(h) {
                        existing.and_then(|s| s.latest_version)
                    } else {
                        let prev = existing
                            .as_ref()
                            .and_then(|s| s.latest_version)
                            .and_then(|v| delta::reconstruct_version(&obj_path, v).ok());
                        let res = delta::append_version(&obj_path, rev_id, prev.as_deref(), text)?;
                        self.file_latest_version.insert(file_id, res.version);
                        Some(res.version)
                    }
                }
                Err(_) => existing.and_then(|s| s.latest_version),
            };
            self.last_file_id_by_path.insert(rel.clone(), file_id);
            ops.push(HistoryOp::FileDeleted {
                file_id,
                path: rel.clone(),
                last_version,
            });
        }

        for dir in &snapshot.dirs {
            if !filter.should_ignore_rel(dir, true) {
                ops.push(HistoryOp::DirDeleted { path: dir.clone() });
            }
        }

        if ops.is_empty() {
            return Ok(None);
        }
        self.commit_revision(rev_id, now_ms(), source, None, ops)?;
        Ok(Some(rev_id))
    }

    /// 记录复制/粘贴到工作区的新文件和目录。
    ///
    /// # Errors
    ///
    /// 磁盘读写失败时返回错误。
    pub fn record_copied_paths(
        &mut self,
        paths: &[PathBuf],
        source: ChangeSource,
        filter: &HistoryFilter,
    ) -> io::Result<Option<u64>> {
        let mut ops = Vec::new();
        let rev_id = self.next_rev_id;
        let mut prepared_files: Vec<(String, Vec<u8>)> = Vec::new();
        let mut prepared_dirs: Vec<String> = Vec::new();

        for path in paths {
            let Ok(rel_os) = path.strip_prefix(&self.workspace_root) else {
                continue;
            };
            let rel = normalize_rel_path(rel_os);
            if rel.is_empty() {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(path) else {
                continue;
            };
            if meta.is_dir() {
                if !filter.should_ignore_rel(&rel, true) {
                    collect_created_tree(
                        &self.workspace_root,
                        path,
                        &rel,
                        filter,
                        &mut prepared_dirs,
                        &mut prepared_files,
                    );
                }
            } else if meta.is_file() && !filter.should_ignore_rel(&rel, false) {
                let bytes = fs::read(path).unwrap_or_default();
                prepared_files.push((rel, bytes));
            }
        }

        if prepared_dirs.is_empty() && prepared_files.is_empty() {
            return Ok(None);
        }
        self.ensure_initialized()?;

        for dir in prepared_dirs {
            ops.push(HistoryOp::DirCreated { path: dir });
        }
        for (rel, bytes) in prepared_files {
            ops.push(self.append_created_op(rev_id, &rel, &bytes, filter)?);
        }

        self.commit_revision(rev_id, now_ms(), source, None, ops)?;
        Ok(Some(rev_id))
    }

    /// 批量记录多文件修改（用于全局查找替换 `ReplaceAll` 等内部批量操作）。
    ///
    /// 每项为 `(rel_path, baseline_before, new_content)`。
    ///
    /// # Errors
    ///
    /// 磁盘写入失败时返回错误。
    pub fn record_batch_modifications(
        &mut self,
        changes: &[(String, Option<String>, String)],
        source: ChangeSource,
        label: Option<String>,
        filter: &HistoryFilter,
    ) -> io::Result<Option<u64>> {
        let mut ops = Vec::new();
        let rev_id = self.next_rev_id;
        let mut initialized = false;

        for (rel_raw, baseline_before, new_content) in changes {
            let rel = normalize_rel_str(rel_raw);
            if rel.is_empty() || filter.should_ignore_rel(&rel, false) {
                continue;
            }
            let new_hash = content_hash(new_content.as_bytes());
            if let Some(existing) = self.active_files.get(&rel)
                && existing.last_hash == Some(new_hash)
            {
                continue;
            }
            if !initialized {
                self.ensure_initialized()?;
                initialized = true;
            }
            match filter.check_content(new_content.as_bytes()) {
                Err(skip) => {
                    let file_id = self.ensure_file_id(&rel);
                    let prev_version = self.active_files.get(&rel).and_then(|s| s.latest_version);
                    ops.push(HistoryOp::FileModified {
                        file_id,
                        path: rel,
                        prev_version,
                        version: None,
                        added_lines: 0,
                        removed_lines: 0,
                        skip: Some(skip),
                    });
                }
                Ok(text) => {
                    let existed = self.active_files.get(&rel).cloned();
                    let file_id = existed
                        .as_ref()
                        .map_or_else(|| self.alloc_file_id(), |s| s.file_id);
                    let obj_path = self.object_path(file_id);
                    let (prev_version, res) = match existed {
                        Some(state) => {
                            let prev_text = state
                                .latest_version
                                .and_then(|v| delta::reconstruct_version(&obj_path, v).ok());
                            let res = delta::append_version(
                                &obj_path,
                                rev_id,
                                prev_text.as_deref(),
                                text,
                            )?;
                            (state.latest_version, res)
                        }
                        None => {
                            if let Some(before) = baseline_before.as_deref()
                                && before != text
                                && filter.check_content(before.as_bytes()).is_ok()
                            {
                                let base_res =
                                    delta::append_version(&obj_path, rev_id, None, before)?;
                                let delta_res =
                                    delta::append_version(&obj_path, rev_id, Some(before), text)?;
                                (Some(base_res.version), delta_res)
                            } else {
                                let res = delta::append_version(&obj_path, rev_id, None, text)?;
                                (None, res)
                            }
                        }
                    };
                    self.active_files.insert(
                        rel.clone(),
                        ActiveFileState {
                            file_id,
                            latest_version: Some(res.version),
                            last_hash: Some(res.raw_hash),
                        },
                    );
                    self.last_file_id_by_path.insert(rel.clone(), file_id);
                    self.file_latest_version.insert(file_id, res.version);
                    ops.push(HistoryOp::FileModified {
                        file_id,
                        path: rel,
                        prev_version,
                        version: Some(res.version),
                        added_lines: res.added_lines,
                        removed_lines: res.removed_lines,
                        skip: None,
                    });
                }
            }
        }

        if ops.is_empty() {
            return Ok(None);
        }
        self.commit_revision(rev_id, now_ms(), source, label, ops)?;
        Ok(Some(rev_id))
    }

    /// 返回相对路径 `rel_path` 当前是否已存在跟踪历史记录。
    pub fn is_tracked(&self, rel_path: &str) -> bool {
        let rel = normalize_rel_str(rel_path);
        self.active_files.contains_key(&rel)
    }

    /// 记录由外部程序触发的文件与目录变更（新建、修改、删除）。
    ///
    /// - 对已跟踪文件按内容 FNV-1a 哈希与最新版本比对去重，自动跳过 Winc 内部写入触发的系统监视回声。
    /// - 对已打开文档缓存的修改前基线 `baselines`（键为相对 POSIX 路径），首次外部改写时先落 v1 基线，
    ///   确保外部改动后仍可立即对比修改前内容并一键回退。
    /// - 严格遵循工作区排除规则、`.gitignore`、二进制与单文件体积上限过滤。
    ///
    /// # Errors
    ///
    /// 磁盘读写失败时返回错误。
    pub fn record_external_paths(
        &mut self,
        paths: &[PathBuf],
        baselines: &HashMap<String, String>,
        filter: &HistoryFilter,
    ) -> io::Result<Option<u64>> {
        let mut seen = BTreeSet::new();
        let mut rels = Vec::new();
        for path in paths {
            let Ok(rel_os) = path.strip_prefix(&self.workspace_root) else {
                continue;
            };
            let rel = normalize_rel_path(rel_os);
            if !rel.is_empty() && seen.insert(rel.clone()) {
                rels.push(rel);
            }
        }
        if rels.is_empty() {
            return Ok(None);
        }

        let rev_id = self.next_rev_id;
        let mut ops = Vec::new();
        let mut initialized = false;

        for rel in rels {
            let abs = self.workspace_root.join(&rel);
            match fs::symlink_metadata(&abs) {
                Ok(meta) if meta.is_file() => {
                    if filter.should_ignore_rel(&rel, false) {
                        continue;
                    }
                    let Ok(bytes) = fs::read(&abs) else {
                        continue;
                    };
                    match filter.check_content(&bytes) {
                        Ok(text) => {
                            let h = content_hash(text.as_bytes());
                            if let Some(state) = self.active_files.get(&rel)
                                && state.last_hash == Some(h)
                            {
                                continue;
                            }
                            if !initialized {
                                self.ensure_initialized()?;
                                initialized = true;
                            }
                            if let Some(state) = self.active_files.get(&rel).cloned() {
                                let obj_path = self.object_path(state.file_id);
                                let prev_text = state
                                    .latest_version
                                    .and_then(|v| delta::reconstruct_version(&obj_path, v).ok());
                                let res = delta::append_version(
                                    &obj_path,
                                    rev_id,
                                    prev_text.as_deref(),
                                    text,
                                )?;
                                self.active_files.insert(
                                    rel.clone(),
                                    ActiveFileState {
                                        file_id: state.file_id,
                                        latest_version: Some(res.version),
                                        last_hash: Some(res.raw_hash),
                                    },
                                );
                                self.last_file_id_by_path.insert(rel.clone(), state.file_id);
                                self.file_latest_version.insert(state.file_id, res.version);
                                ops.push(HistoryOp::FileModified {
                                    file_id: state.file_id,
                                    path: rel,
                                    prev_version: state.latest_version,
                                    version: Some(res.version),
                                    added_lines: res.added_lines,
                                    removed_lines: res.removed_lines,
                                    skip: None,
                                });
                            } else if let Some(before) = baselines.get(&rel)
                                && before != text
                                && filter.check_content(before.as_bytes()).is_ok()
                            {
                                let file_id = self.alloc_file_id();
                                let obj_path = self.object_path(file_id);
                                let base_res =
                                    delta::append_version(&obj_path, rev_id, None, before)?;
                                let delta_res =
                                    delta::append_version(&obj_path, rev_id, Some(before), text)?;
                                self.active_files.insert(
                                    rel.clone(),
                                    ActiveFileState {
                                        file_id,
                                        latest_version: Some(delta_res.version),
                                        last_hash: Some(delta_res.raw_hash),
                                    },
                                );
                                self.last_file_id_by_path.insert(rel.clone(), file_id);
                                self.file_latest_version.insert(file_id, delta_res.version);
                                ops.push(HistoryOp::FileModified {
                                    file_id,
                                    path: rel,
                                    prev_version: Some(base_res.version),
                                    version: Some(delta_res.version),
                                    added_lines: delta_res.added_lines,
                                    removed_lines: delta_res.removed_lines,
                                    skip: None,
                                });
                            } else {
                                let op = self.append_created_op(rev_id, &rel, &bytes, filter)?;
                                ops.push(op);
                            }
                        }
                        Err(skip) => {
                            if self.active_files.contains_key(&rel) {
                                continue;
                            }
                            if !initialized {
                                self.ensure_initialized()?;
                                initialized = true;
                            }
                            let file_id = self.alloc_file_id();
                            self.active_files.insert(
                                rel.clone(),
                                ActiveFileState {
                                    file_id,
                                    latest_version: None,
                                    last_hash: None,
                                },
                            );
                            self.last_file_id_by_path.insert(rel.clone(), file_id);
                            ops.push(HistoryOp::FileCreated {
                                file_id,
                                path: rel,
                                version: None,
                                added_lines: 0,
                                skip: Some(skip),
                            });
                        }
                    }
                }
                Ok(_) => {
                    // 目录元数据变化通常由子文件改写引起，不重复产生空目录事件。
                }
                Err(_) => {
                    if let Some(existing) = self.active_files.remove(&rel) {
                        if !initialized {
                            self.ensure_initialized()?;
                            initialized = true;
                        }
                        self.last_file_id_by_path
                            .insert(rel.clone(), existing.file_id);
                        ops.push(HistoryOp::FileDeleted {
                            file_id: existing.file_id,
                            path: rel,
                            last_version: existing.latest_version,
                        });
                    } else {
                        let prefix = format!("{rel}/");
                        let child_paths: Vec<String> = self
                            .active_files
                            .keys()
                            .filter(|p| p.starts_with(&prefix))
                            .cloned()
                            .collect();
                        if !child_paths.is_empty() {
                            if !initialized {
                                self.ensure_initialized()?;
                                initialized = true;
                            }
                            for child in child_paths {
                                if let Some(existing) = self.active_files.remove(&child) {
                                    self.last_file_id_by_path
                                        .insert(child.clone(), existing.file_id);
                                    ops.push(HistoryOp::FileDeleted {
                                        file_id: existing.file_id,
                                        path: child,
                                        last_version: existing.latest_version,
                                    });
                                }
                            }
                            if !filter.should_ignore_rel(&rel, true) {
                                ops.push(HistoryOp::DirDeleted { path: rel });
                            }
                        }
                    }
                }
            }
        }

        if ops.is_empty() {
            return Ok(None);
        }
        self.commit_revision(rev_id, now_ms(), ChangeSource::External, None, ops)?;
        Ok(Some(rev_id))
    }

    /// 监视器报告事件丢失（`rescan`）时，扫描已跟踪文件的外部修改或删除并增量记入历史。
    ///
    /// # Errors
    ///
    /// 磁盘读写失败时返回错误。
    pub fn record_external_rescan(
        &mut self,
        baselines: &HashMap<String, String>,
        filter: &HistoryFilter,
    ) -> io::Result<Option<u64>> {
        let mut paths: Vec<PathBuf> = self
            .active_files
            .keys()
            .map(|rel| self.workspace_root.join(rel))
            .collect();
        for rel in baselines.keys() {
            let abs = self.workspace_root.join(rel);
            if !paths.contains(&abs) {
                paths.push(abs);
            }
        }
        self.record_external_paths(&paths, baselines, filter)
    }

    /// 为已存在的修订 `target_rev_id` 添加或修改人工标签（纯追加写）。
    ///
    /// # Errors
    ///
    /// 目标修订不存在或写入日志失败时返回错误。
    pub fn set_label(&mut self, target_rev_id: u64, label: &str) -> io::Result<u64> {
        if !self.revisions.iter().any(|r| r.rev_id == target_rev_id) {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "target revision not found",
            ));
        }
        self.ensure_initialized()?;
        let rev_id = self.next_rev_id;
        let trimmed = label.trim().to_owned();
        let op = HistoryOp::LabelUpdated {
            target_rev_id,
            label: trimmed.clone(),
        };
        if trimmed.is_empty() {
            self.effective_labels.remove(&target_rev_id);
        } else {
            self.effective_labels.insert(target_rev_id, trimmed);
        }
        self.commit_revision(rev_id, now_ms(), ChangeSource::Label, None, vec![op])?;
        Ok(rev_id)
    }

    /// 在当前时间点追加一条人工标签检查点修订（不修改任何文件内容）。
    ///
    /// # Errors
    ///
    /// 磁盘写入失败时返回错误。
    pub fn create_label_checkpoint(&mut self, label: &str) -> io::Result<u64> {
        self.ensure_initialized()?;
        let rev_id = self.next_rev_id;
        let trimmed = label.trim().to_owned();
        let opt = (!trimmed.is_empty()).then_some(trimmed);
        self.commit_revision(rev_id, now_ms(), ChangeSource::Label, opt, Vec::new())?;
        Ok(rev_id)
    }

    /// 查询单文件（跨重命名追踪）的全部历史记录，按时间倒序返回（最新在前）。
    ///
    /// 既支持当前存在的文件，也支持已删除文件的最后路径查询。
    pub fn file_history(&self, rel_path: &str) -> Vec<FileHistoryEntry> {
        let rel = normalize_rel_str(rel_path);
        let Some(&file_id) = self
            .active_files
            .get(&rel)
            .map(|s| &s.file_id)
            .or_else(|| self.last_file_id_by_path.get(&rel))
        else {
            return Vec::new();
        };
        self.file_history_by_id(file_id)
    }

    /// 按稳定 `file_id` 查询单文件历史记录（按时间倒序）。
    pub fn file_history_by_id(&self, target_file_id: u64) -> Vec<FileHistoryEntry> {
        let mut entries = Vec::new();
        let mut saw_version_one = false;

        for rev in &self.revisions {
            let label = self.effective_label(rev.rev_id).map(ToOwned::to_owned);
            for op in &rev.ops {
                match op {
                    HistoryOp::FileCreated {
                        file_id,
                        path,
                        version,
                        added_lines,
                        skip,
                    } if *file_id == target_file_id => {
                        if *version == Some(1) {
                            saw_version_one = true;
                        }
                        entries.push(FileHistoryEntry {
                            rev_id: rev.rev_id,
                            timestamp_ms: rev.timestamp_ms,
                            source: rev.source,
                            label: label.clone(),
                            file_id: *file_id,
                            path: path.clone(),
                            version: *version,
                            prev_version: None,
                            added_lines: *added_lines,
                            removed_lines: 0,
                            kind: FileEventKind::Created,
                            skip: *skip,
                        });
                    }
                    HistoryOp::FileModified {
                        file_id,
                        path,
                        prev_version,
                        version,
                        added_lines,
                        removed_lines,
                        skip,
                    } if *file_id == target_file_id => {
                        // 如果首次修改自动捕获了 v1 修改前基线，向时间线补出一条可恢复的初始基线项。
                        if *prev_version == Some(1) && !saw_version_one {
                            saw_version_one = true;
                            entries.push(FileHistoryEntry {
                                rev_id: rev.rev_id,
                                timestamp_ms: rev.timestamp_ms,
                                source: rev.source,
                                label: None,
                                file_id: *file_id,
                                path: path.clone(),
                                version: Some(1),
                                prev_version: None,
                                added_lines: 0,
                                removed_lines: 0,
                                kind: FileEventKind::InitialBaseline,
                                skip: None,
                            });
                        }
                        if *version == Some(1) {
                            saw_version_one = true;
                        }
                        entries.push(FileHistoryEntry {
                            rev_id: rev.rev_id,
                            timestamp_ms: rev.timestamp_ms,
                            source: rev.source,
                            label: label.clone(),
                            file_id: *file_id,
                            path: path.clone(),
                            version: *version,
                            prev_version: *prev_version,
                            added_lines: *added_lines,
                            removed_lines: *removed_lines,
                            kind: FileEventKind::Modified,
                            skip: *skip,
                        });
                    }
                    HistoryOp::FileDeleted {
                        file_id,
                        path,
                        last_version,
                    } if *file_id == target_file_id => {
                        entries.push(FileHistoryEntry {
                            rev_id: rev.rev_id,
                            timestamp_ms: rev.timestamp_ms,
                            source: rev.source,
                            label: label.clone(),
                            file_id: *file_id,
                            path: path.clone(),
                            version: *last_version,
                            prev_version: None,
                            added_lines: 0,
                            removed_lines: 0,
                            kind: FileEventKind::Deleted,
                            skip: None,
                        });
                    }
                    HistoryOp::FileRenamed { file_id, from, to } if *file_id == target_file_id => {
                        let current_ver = entries.last().and_then(|e| e.version);
                        entries.push(FileHistoryEntry {
                            rev_id: rev.rev_id,
                            timestamp_ms: rev.timestamp_ms,
                            source: rev.source,
                            label: label.clone(),
                            file_id: *file_id,
                            path: to.clone(),
                            version: current_ver,
                            prev_version: None,
                            added_lines: 0,
                            removed_lines: 0,
                            kind: FileEventKind::Renamed { from: from.clone() },
                            skip: None,
                        });
                    }
                    _ => {}
                }
            }
        }

        entries.reverse();
        entries
    }

    /// 查询指定目录 `dir_rel`（空字符串表示整个工作区）的历史时间线（按时间倒序）。
    pub fn dir_history(&self, dir_rel: &str, query: &HistoryQuery) -> Vec<DirRevisionSummary> {
        let dir = normalize_rel_str(dir_rel);
        let needle = query.text.trim().to_ascii_lowercase();
        let mut out = Vec::new();

        for rev in self.revisions.iter().rev() {
            // 纯标签更新帧不单独占用目录时间线行，它已反映在目标修订的 `effective_label` 上。
            let is_label_update_only = !rev.ops.is_empty()
                && rev
                    .ops
                    .iter()
                    .all(|op| matches!(op, HistoryOp::LabelUpdated { .. }));
            if is_label_update_only {
                continue;
            }

            if let Some(wanted_source) = query.source
                && rev.source != wanted_source
            {
                continue;
            }

            let is_checkpoint = rev.source == ChangeSource::Label && rev.ops.is_empty();
            let matching_ops: Vec<HistoryOp> = rev
                .ops
                .iter()
                .filter(|op| op.matches_dir(&dir))
                .cloned()
                .collect();

            if matching_ops.is_empty() && !is_checkpoint {
                continue;
            }

            let label = self.effective_label(rev.rev_id).map(ToOwned::to_owned);
            if !needle.is_empty() {
                let label_hit = label
                    .as_deref()
                    .is_some_and(|l| l.to_ascii_lowercase().contains(&needle));
                let source_hit = rev.source.key().contains(&needle);
                let path_hit = matching_ops.iter().any(|op| match op {
                    HistoryOp::FileRenamed { from, to, .. }
                    | HistoryOp::DirRenamed { from, to } => {
                        from.to_ascii_lowercase().contains(&needle)
                            || to.to_ascii_lowercase().contains(&needle)
                    }
                    _ => op
                        .primary_path()
                        .is_some_and(|p| p.to_ascii_lowercase().contains(&needle)),
                });
                if !(label_hit || source_hit || path_hit) {
                    continue;
                }
            }

            out.push(DirRevisionSummary {
                rev_id: rev.rev_id,
                timestamp_ms: rev.timestamp_ms,
                source: rev.source,
                label,
                ops: matching_ops,
            });
        }

        out
    }

    /// 重建指定 `file_id` 在版本号 `version` 时的完整文本内容。
    ///
    /// # Errors
    ///
    /// 对象文件不存在、版本号不存在或重建校验失败时返回错误。
    pub fn reconstruct_file(&self, file_id: u64, version: u32) -> io::Result<String> {
        delta::reconstruct_version(&self.object_path(file_id), version)
    }

    /// 重建目录 `dir_rel` 在修订 `rev_id` 时刻的虚拟文件与目录树快照。
    pub fn tree_at(&self, rev_id: u64, dir_rel: &str) -> TreeSnapshot {
        let dir = normalize_rel_str(dir_rel);
        let mut files: BTreeMap<String, (u64, Option<u32>)> = BTreeMap::new();
        let mut dirs: BTreeSet<String> = BTreeSet::new();

        for rev in &self.revisions {
            if rev.rev_id > rev_id {
                break;
            }
            for op in &rev.ops {
                match op {
                    HistoryOp::FileCreated {
                        file_id,
                        path,
                        version,
                        ..
                    }
                    | HistoryOp::FileModified {
                        file_id,
                        path,
                        version,
                        ..
                    } => {
                        files.insert(path.clone(), (*file_id, *version));
                        add_parent_dirs(path, &mut dirs);
                    }
                    HistoryOp::FileDeleted { path, .. } => {
                        files.remove(path);
                    }
                    HistoryOp::FileRenamed { file_id, from, to } => {
                        let ver = files.remove(from).map(|(_, v)| v).unwrap_or(None);
                        files.insert(to.clone(), (*file_id, ver));
                        add_parent_dirs(to, &mut dirs);
                    }
                    HistoryOp::DirCreated { path } => {
                        dirs.insert(path.clone());
                        add_parent_dirs(path, &mut dirs);
                    }
                    HistoryOp::DirDeleted { path } => {
                        dirs.retain(|d| !path_in_dir(d, path));
                        files.retain(|f, _| !path_in_dir(f, path));
                    }
                    HistoryOp::DirRenamed { from, to } => {
                        let moved_dirs: Vec<String> = dirs
                            .iter()
                            .filter(|d| path_in_dir(d, from))
                            .cloned()
                            .collect();
                        for old_d in moved_dirs {
                            dirs.remove(&old_d);
                            if let Some(new_d) = rebase_dir_prefix(&old_d, from, to) {
                                dirs.insert(new_d);
                            }
                        }
                        let moved_files: Vec<(String, (u64, Option<u32>))> = files
                            .iter()
                            .filter(|(f, _)| path_in_dir(f, from))
                            .map(|(k, v)| (k.clone(), *v))
                            .collect();
                        for (old_f, val) in moved_files {
                            files.remove(&old_f);
                            if let Some(new_f) = rebase_dir_prefix(&old_f, from, to) {
                                files.insert(new_f, val);
                            }
                        }
                        dirs.insert(to.clone());
                        add_parent_dirs(to, &mut dirs);
                    }
                    HistoryOp::LabelUpdated { .. } => {}
                }
            }
        }

        // 按 `dir` 作用域裁剪输出。
        files.retain(|p, _| path_in_dir(p, &dir));
        dirs.retain(|d| d != &dir && path_in_dir(d, &dir));
        TreeSnapshot { files, dirs }
    }

    /// 对比单文件某个历史版本与当前本地磁盘文件。
    ///
    /// # Errors
    ///
    /// 重建历史版本失败或本地文件读取/解码失败时返回错误。
    pub fn diff_file_with_local(
        &self,
        file_id: u64,
        version: u32,
        rel_path: &str,
    ) -> io::Result<LocalFileDiff> {
        let history_text = self.reconstruct_file(file_id, version)?;
        let abs = self.workspace_root.join(normalize_rel_str(rel_path));
        if !abs.exists() {
            let removed = split_lines_exact(&history_text).len() as u32;
            return Ok(LocalFileDiff {
                history_text,
                local_text: None,
                identical: false,
                stats: (0, removed),
            });
        }
        let local_bytes = fs::read(&abs)?;
        let local_text = String::from_utf8(local_bytes).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidData, "local file is not valid UTF-8")
        })?;
        if history_text == local_text {
            return Ok(LocalFileDiff {
                history_text,
                local_text: Some(local_text),
                identical: true,
                stats: (0, 0),
            });
        }
        let hunks = line_hunks(&history_text, &local_text);
        let mut added = 0u32;
        let mut removed = 0u32;
        for h in hunks {
            removed = removed.saturating_add((h.old.end - h.old.start) as u32);
            added = added.saturating_add((h.new.end - h.new.start) as u32);
        }
        Ok(LocalFileDiff {
            history_text,
            local_text: Some(local_text),
            identical: false,
            stats: (added, removed),
        })
    }

    /// 对比目录 `dir_rel` 在历史时间点 `rev_id` 时的虚拟树与当前本地磁盘目录的差异。
    ///
    /// 扫描本地磁盘时严格遵循 `filter` 规则（排除历史目录自身、`.gitignore`、`files.exclude` 和
    /// `localHistory.exclude`）。
    ///
    /// # Errors
    ///
    /// 遍历本地目录或读取文件失败时返回错误。
    pub fn diff_dir_with_local(
        &self,
        rev_id: u64,
        dir_rel: &str,
        filter: &HistoryFilter,
    ) -> io::Result<Vec<LocalTreeDiffEntry>> {
        let dir = normalize_rel_str(dir_rel);
        let snap = self.tree_at(rev_id, &dir);

        let mut local_files: BTreeSet<String> = BTreeSet::new();
        let mut local_dirs: BTreeSet<String> = BTreeSet::new();
        let scan_root = if dir.is_empty() {
            self.workspace_root.clone()
        } else {
            self.workspace_root.join(&dir)
        };
        if scan_root.is_dir() {
            scan_local_tree(
                &self.workspace_root,
                &scan_root,
                filter,
                &mut local_files,
                &mut local_dirs,
            )?;
        }

        let mut entries = Vec::new();

        // 1. 检查历史快照中的每个文件。
        for (path, &(file_id, version)) in &snap.files {
            if filter.should_ignore_rel(path, false) {
                continue;
            }
            if !local_files.contains(path) {
                entries.push(LocalTreeDiffEntry {
                    path: path.clone(),
                    kind: LocalDiffKind::DeletedLocally,
                    history_ref: Some((file_id, version)),
                });
            } else if let Some(ver) = version {
                let abs = self.workspace_root.join(path);
                let local_hash = fs::read(&abs).ok().map(|b| content_hash(&b));
                let hist_hash = self
                    .reconstruct_file(file_id, ver)
                    .ok()
                    .map(|s| content_hash(s.as_bytes()));
                if local_hash != hist_hash {
                    entries.push(LocalTreeDiffEntry {
                        path: path.clone(),
                        kind: LocalDiffKind::Modified,
                        history_ref: Some((file_id, Some(ver))),
                    });
                }
            }
        }

        // 2. 检查当前本地多出的文件（仅统计曾被过滤之外的文件）。
        for local_file in &local_files {
            if !snap.files.contains_key(local_file) {
                entries.push(LocalTreeDiffEntry {
                    path: local_file.clone(),
                    kind: LocalDiffKind::AddedLocally,
                    history_ref: None,
                });
            }
        }

        // 3. 检查历史快照中存在但本地已消失的空/子目录。
        for hist_dir in &snap.dirs {
            if filter.should_ignore_rel(hist_dir, true) {
                continue;
            }
            if !local_dirs.contains(hist_dir) {
                entries.push(LocalTreeDiffEntry {
                    path: hist_dir.clone(),
                    kind: LocalDiffKind::DirDeletedLocally,
                    history_ref: None,
                });
            }
        }

        // 4. 检查本地多出的目录。
        for local_dir in &local_dirs {
            if local_dir != &dir && !snap.dirs.contains(local_dir) {
                entries.push(LocalTreeDiffEntry {
                    path: local_dir.clone(),
                    kind: LocalDiffKind::DirAddedLocally,
                    history_ref: None,
                });
            }
        }

        entries.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(entries)
    }

    /// 将单个文件恢复到 `(file_id, version)` 的内容并原子写回工作区，同时记入一条 `Restore` 历史。
    ///
    /// 若目标文件的上级目录已被删除，自动重建上级目录。
    ///
    /// # Errors
    ///
    /// 历史版本重建失败或写入工作区磁盘失败时返回错误。
    pub fn restore_file(
        &mut self,
        file_id: u64,
        version: u32,
        target_rel: &str,
        filter: &HistoryFilter,
    ) -> io::Result<Option<u64>> {
        let rel = normalize_rel_str(target_rel);
        let text = self.reconstruct_file(file_id, version)?;
        let abs = self.workspace_root.join(&rel);
        if let Some(parent) = abs.parent() {
            fs::create_dir_all(parent)?;
        }
        let baseline = fs::read_to_string(&abs).ok();
        write_atomic(&abs, text.as_bytes())?;
        self.record_file_save(
            &rel,
            baseline.as_deref(),
            &text,
            ChangeSource::Restore,
            filter,
        )
    }

    /// 为将目录 `dir_rel` 批量回滚到修订 `rev_id` 生成预览执行计划（不改动磁盘）。
    ///
    /// # Errors
    ///
    /// 扫描当前本地目录失败时返回错误。
    pub fn plan_dir_restore(
        &self,
        rev_id: u64,
        dir_rel: &str,
        filter: &HistoryFilter,
    ) -> io::Result<DirRestorePlan> {
        let dir = normalize_rel_str(dir_rel);
        let diff = self.diff_dir_with_local(rev_id, &dir, filter)?;
        let mut actions = Vec::new();

        for item in diff {
            match item.kind {
                LocalDiffKind::DirDeletedLocally => {
                    actions.push(DirRestoreAction::CreateDir { path: item.path });
                }
                LocalDiffKind::DeletedLocally => {
                    if let Some((file_id, Some(version))) = item.history_ref {
                        actions.push(DirRestoreAction::WriteFile {
                            path: item.path,
                            file_id,
                            version,
                            recreate: true,
                        });
                    }
                }
                LocalDiffKind::Modified => {
                    if let Some((file_id, Some(version))) = item.history_ref {
                        actions.push(DirRestoreAction::WriteFile {
                            path: item.path,
                            file_id,
                            version,
                            recreate: false,
                        });
                    }
                }
                LocalDiffKind::AddedLocally => {
                    actions.push(DirRestoreAction::DeleteLocalFile { path: item.path });
                }
                LocalDiffKind::DirAddedLocally => {
                    actions.push(DirRestoreAction::DeleteLocalDir { path: item.path });
                }
            }
        }

        // 目录删除按路径深度倒序，确保先删子目录再删父目录。
        actions.sort_by_key(|a| match a {
            DirRestoreAction::CreateDir { path } => (0, path.len()),
            DirRestoreAction::WriteFile { path, .. } => (1, path.len()),
            DirRestoreAction::DeleteLocalFile { path } => (2, path.len()),
            DirRestoreAction::DeleteLocalDir { path } => (3, usize::MAX - path.len()),
        });

        Ok(DirRestorePlan {
            rev_id,
            dir_rel: dir,
            actions,
        })
    }

    /// 执行 [`Self::plan_dir_restore`] 生成的目录批量回滚计划，并将全部实际变更记录为单条
    /// `ChangeSource::Restore` 历史事务。
    ///
    /// # Errors
    ///
    /// 重建历史内容、写回磁盘或记录回滚历史失败时返回错误。
    pub fn execute_dir_restore(
        &mut self,
        plan: &DirRestorePlan,
        filter: &HistoryFilter,
    ) -> io::Result<Option<u64>> {
        if plan.actions.is_empty() {
            return Ok(None);
        }
        self.ensure_initialized()?;
        let rev_id = self.next_rev_id;
        let mut ops = Vec::new();

        for action in &plan.actions {
            match action {
                DirRestoreAction::CreateDir { path } => {
                    let abs = self.workspace_root.join(path);
                    fs::create_dir_all(&abs)?;
                    ops.push(HistoryOp::DirCreated { path: path.clone() });
                }
                DirRestoreAction::WriteFile {
                    path,
                    file_id,
                    version,
                    recreate,
                } => {
                    let text = self.reconstruct_file(*file_id, *version)?;
                    let abs = self.workspace_root.join(path);
                    if let Some(parent) = abs.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    write_atomic(&abs, text.as_bytes())?;

                    if *recreate {
                        ops.push(self.append_created_op(rev_id, path, text.as_bytes(), filter)?);
                    } else {
                        let existed = self.active_files.get(path).cloned();
                        let fid = existed.as_ref().map_or(*file_id, |s| s.file_id);
                        let obj_path = self.object_path(fid);
                        let prev_ver = existed.as_ref().and_then(|s| s.latest_version);
                        let prev_text =
                            prev_ver.and_then(|v| delta::reconstruct_version(&obj_path, v).ok());
                        let res =
                            delta::append_version(&obj_path, rev_id, prev_text.as_deref(), &text)?;
                        self.active_files.insert(
                            path.clone(),
                            ActiveFileState {
                                file_id: fid,
                                latest_version: Some(res.version),
                                last_hash: Some(res.raw_hash),
                            },
                        );
                        self.last_file_id_by_path.insert(path.clone(), fid);
                        self.file_latest_version.insert(fid, res.version);
                        ops.push(HistoryOp::FileModified {
                            file_id: fid,
                            path: path.clone(),
                            prev_version: prev_ver,
                            version: Some(res.version),
                            added_lines: res.added_lines,
                            removed_lines: res.removed_lines,
                            skip: None,
                        });
                    }
                }
                DirRestoreAction::DeleteLocalFile { path } => {
                    let abs = self.workspace_root.join(path);
                    if abs.exists() {
                        let bytes = fs::read(&abs).unwrap_or_default();
                        fs::remove_file(&abs)?;
                        let existing = self.active_files.remove(path);
                        let fid = existing
                            .as_ref()
                            .map_or_else(|| self.alloc_file_id(), |s| s.file_id);
                        let obj_path = self.object_path(fid);
                        let last_version = match filter.check_content(&bytes) {
                            Ok(text) => {
                                let prev = existing
                                    .as_ref()
                                    .and_then(|s| s.latest_version)
                                    .and_then(|v| delta::reconstruct_version(&obj_path, v).ok());
                                let res = delta::append_version(
                                    &obj_path,
                                    rev_id,
                                    prev.as_deref(),
                                    text,
                                )?;
                                self.file_latest_version.insert(fid, res.version);
                                Some(res.version)
                            }
                            Err(_) => existing.and_then(|s| s.latest_version),
                        };
                        self.last_file_id_by_path.insert(path.clone(), fid);
                        ops.push(HistoryOp::FileDeleted {
                            file_id: fid,
                            path: path.clone(),
                            last_version,
                        });
                    }
                }
                DirRestoreAction::DeleteLocalDir { path } => {
                    let abs = self.workspace_root.join(path);
                    if abs.is_dir() && fs::remove_dir(&abs).is_ok() {
                        ops.push(HistoryOp::DirDeleted { path: path.clone() });
                    }
                }
            }
        }

        if ops.is_empty() {
            return Ok(None);
        }
        self.commit_revision(rev_id, now_ms(), ChangeSource::Restore, None, ops)?;
        Ok(Some(rev_id))
    }

    fn ensure_initialized(&mut self) -> io::Result<()> {
        fs::create_dir_all(&self.storage_root)?;
        if self.lock.is_none() {
            self.lock = HistoryLock::try_acquire(&self.storage_root)?;
        }
        Ok(())
    }

    fn alloc_file_id(&mut self) -> u64 {
        let id = self.next_file_id;
        self.next_file_id += 1;
        id
    }

    fn ensure_file_id(&mut self, rel: &str) -> u64 {
        if let Some(state) = self.active_files.get(rel) {
            state.file_id
        } else {
            let id = self.alloc_file_id();
            self.active_files.insert(
                rel.to_owned(),
                ActiveFileState {
                    file_id: id,
                    latest_version: None,
                    last_hash: None,
                },
            );
            self.last_file_id_by_path.insert(rel.to_owned(), id);
            id
        }
    }

    fn append_created_op(
        &mut self,
        rev_id: u64,
        rel: &str,
        bytes: &[u8],
        filter: &HistoryFilter,
    ) -> io::Result<HistoryOp> {
        let file_id = self.alloc_file_id();
        match filter.check_content(bytes) {
            Err(skip) => {
                self.active_files.insert(
                    rel.to_owned(),
                    ActiveFileState {
                        file_id,
                        latest_version: None,
                        last_hash: None,
                    },
                );
                self.last_file_id_by_path.insert(rel.to_owned(), file_id);
                Ok(HistoryOp::FileCreated {
                    file_id,
                    path: rel.to_owned(),
                    version: None,
                    added_lines: 0,
                    skip: Some(skip),
                })
            }
            Ok(text) => {
                let res = delta::append_version(&self.object_path(file_id), rev_id, None, text)?;
                self.active_files.insert(
                    rel.to_owned(),
                    ActiveFileState {
                        file_id,
                        latest_version: Some(res.version),
                        last_hash: Some(res.raw_hash),
                    },
                );
                self.last_file_id_by_path.insert(rel.to_owned(), file_id);
                self.file_latest_version.insert(file_id, res.version);
                Ok(HistoryOp::FileCreated {
                    file_id,
                    path: rel.to_owned(),
                    version: Some(res.version),
                    added_lines: res.added_lines,
                    skip: None,
                })
            }
        }
    }

    fn commit_revision(
        &mut self,
        rev_id: u64,
        timestamp_ms: u64,
        source: ChangeSource,
        label: Option<String>,
        ops: Vec<HistoryOp>,
    ) -> io::Result<()> {
        let rev = Revision {
            rev_id,
            timestamp_ms,
            source,
            label: label.clone(),
            ops,
        };
        journal::append_revision(&self.journal_path(), &rev)?;
        if let Some(lbl) = label
            && !lbl.is_empty()
        {
            self.effective_labels.insert(rev_id, lbl);
        }
        self.revisions.push(rev);
        self.next_rev_id = rev_id + 1;
        Ok(())
    }

    fn rebuild_index(&mut self) {
        self.effective_labels.clear();
        self.active_files.clear();
        self.last_file_id_by_path.clear();
        self.file_latest_version.clear();
        self.next_rev_id = 1;
        self.next_file_id = 1;

        for rev in &self.revisions {
            self.next_rev_id = self.next_rev_id.max(rev.rev_id + 1);
            if let Some(label) = &rev.label
                && !label.is_empty()
            {
                self.effective_labels.insert(rev.rev_id, label.clone());
            }
            for op in &rev.ops {
                match op {
                    HistoryOp::FileCreated {
                        file_id,
                        path,
                        version,
                        ..
                    }
                    | HistoryOp::FileModified {
                        file_id,
                        path,
                        version,
                        ..
                    } => {
                        self.next_file_id = self.next_file_id.max(*file_id + 1);
                        if let Some(v) = *version {
                            self.file_latest_version.insert(*file_id, v);
                        }
                        self.active_files.insert(
                            path.clone(),
                            ActiveFileState {
                                file_id: *file_id,
                                latest_version: *version,
                                last_hash: None,
                            },
                        );
                        self.last_file_id_by_path.insert(path.clone(), *file_id);
                    }
                    HistoryOp::FileDeleted {
                        file_id,
                        path,
                        last_version,
                    } => {
                        self.next_file_id = self.next_file_id.max(*file_id + 1);
                        if let Some(v) = *last_version {
                            self.file_latest_version.insert(*file_id, v);
                        }
                        self.active_files.remove(path);
                        self.last_file_id_by_path.insert(path.clone(), *file_id);
                    }
                    HistoryOp::FileRenamed { file_id, from, to } => {
                        self.next_file_id = self.next_file_id.max(*file_id + 1);
                        let state = self.active_files.remove(from).unwrap_or(ActiveFileState {
                            file_id: *file_id,
                            latest_version: self.file_latest_version.get(file_id).copied(),
                            last_hash: None,
                        });
                        self.active_files.insert(to.clone(), state);
                        self.last_file_id_by_path.insert(to.clone(), *file_id);
                    }
                    HistoryOp::DirRenamed { from, to } => {
                        let keys: Vec<String> = self
                            .active_files
                            .keys()
                            .filter(|p| path_in_dir(p, from))
                            .cloned()
                            .collect();
                        for old_child in keys {
                            if let Some(new_child) = rebase_dir_prefix(&old_child, from, to)
                                && let Some(state) = self.active_files.remove(&old_child)
                            {
                                let fid = state.file_id;
                                self.active_files.insert(new_child.clone(), state);
                                self.last_file_id_by_path.insert(new_child, fid);
                            }
                        }
                    }
                    HistoryOp::LabelUpdated {
                        target_rev_id,
                        label,
                    } => {
                        if label.is_empty() {
                            self.effective_labels.remove(target_rev_id);
                        } else {
                            self.effective_labels.insert(*target_rev_id, label.clone());
                        }
                    }
                    HistoryOp::DirCreated { .. } | HistoryOp::DirDeleted { .. } => {}
                }
            }
        }

        // 从 `.delta` 帧头回填每个活动文件最新版本的 `raw_hash`，避免重开工作区后重复写入无改动保存。
        let updates: Vec<(String, u64)> = self
            .active_files
            .iter()
            .filter_map(|(path, state)| {
                let ver = state.latest_version?;
                let frames = delta::list_frames(&self.object_path(state.file_id)).ok()?;
                let hash = frames.iter().find(|f| f.version == ver)?.raw_hash;
                Some((path.clone(), hash))
            })
            .collect();
        for (path, hash) in updates {
            if let Some(state) = self.active_files.get_mut(&path) {
                state.last_hash = Some(hash);
            }
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no parent"))?;
    fs::create_dir_all(parent)?;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let tmp = parent.join(format!(".{name}.winc-restore-{}.tmp", std::process::id()));
    fs::write(&tmp, bytes)?;
    if let Err(err) = winc_config::files::replace_file(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

fn normalize_rel_str(raw: &str) -> String {
    raw.replace('\\', "/")
        .split('/')
        .filter(|seg| !seg.is_empty() && *seg != ".")
        .collect::<Vec<_>>()
        .join("/")
}

fn add_parent_dirs(rel_path: &str, dirs: &mut BTreeSet<String>) {
    let mut cur = rel_path;
    while let Some((parent, _)) = cur.rsplit_once('/') {
        if parent.is_empty() {
            break;
        }
        dirs.insert(parent.to_owned());
        cur = parent;
    }
}

fn collect_dir_for_delete(
    workspace_root: &Path,
    dir_abs: &Path,
    dir_rel: &str,
    filter: &HistoryFilter,
    snap: &mut DeleteSnapshot,
    seen_files: &mut BTreeSet<String>,
    seen_dirs: &mut BTreeSet<String>,
) {
    if let Ok(read_dir) = fs::read_dir(dir_abs) {
        for entry in read_dir.flatten() {
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            let Ok(rel_os) = path.strip_prefix(workspace_root) else {
                continue;
            };
            let rel = normalize_rel_path(rel_os);
            if rel.is_empty() {
                continue;
            }
            if meta.is_dir() {
                if !filter.should_ignore_rel(&rel, true) {
                    collect_dir_for_delete(
                        workspace_root,
                        &path,
                        &rel,
                        filter,
                        snap,
                        seen_files,
                        seen_dirs,
                    );
                }
            } else if meta.is_file()
                && !filter.should_ignore_rel(&rel, false)
                && seen_files.insert(rel.clone())
            {
                let bytes = fs::read(&path).unwrap_or_default();
                snap.files.push((rel, bytes));
            }
        }
    }
    if seen_dirs.insert(dir_rel.to_owned()) {
        snap.dirs.push(dir_rel.to_owned());
    }
}

fn collect_created_tree(
    workspace_root: &Path,
    dir_abs: &Path,
    dir_rel: &str,
    filter: &HistoryFilter,
    dirs: &mut Vec<String>,
    files: &mut Vec<(String, Vec<u8>)>,
) {
    dirs.push(dir_rel.to_owned());
    if let Ok(read_dir) = fs::read_dir(dir_abs) {
        for entry in read_dir.flatten() {
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            let Ok(rel_os) = path.strip_prefix(workspace_root) else {
                continue;
            };
            let rel = normalize_rel_path(rel_os);
            if rel.is_empty() {
                continue;
            }
            if meta.is_dir() {
                if !filter.should_ignore_rel(&rel, true) {
                    collect_created_tree(workspace_root, &path, &rel, filter, dirs, files);
                }
            } else if meta.is_file() && !filter.should_ignore_rel(&rel, false) {
                let bytes = fs::read(&path).unwrap_or_default();
                files.push((rel, bytes));
            }
        }
    }
}

fn scan_local_tree(
    workspace_root: &Path,
    dir_abs: &Path,
    filter: &HistoryFilter,
    files: &mut BTreeSet<String>,
    dirs: &mut BTreeSet<String>,
) -> io::Result<()> {
    for entry in fs::read_dir(dir_abs)? {
        let entry = entry?;
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        let Ok(rel_os) = path.strip_prefix(workspace_root) else {
            continue;
        };
        let rel = normalize_rel_path(rel_os);
        if rel.is_empty() {
            continue;
        }
        if meta.is_dir() {
            if filter.should_ignore_rel(&rel, true) {
                continue;
            }
            dirs.insert(rel);
            scan_local_tree(workspace_root, &path, filter, files, dirs)?;
        } else if meta.is_file() && !filter.should_ignore_rel(&rel, false) {
            files.insert(rel);
        }
    }
    Ok(())
}
