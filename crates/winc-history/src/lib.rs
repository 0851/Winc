//! Winc 本地文件与目录增量修改历史引擎。
//!
//! 核心能力：
//! - **分段正向行级增量**：复用 [`winc_core::diff::line_hunks`] 仅记录每次保存的行级增量，每 32 次
//!   自动落盘检查点基线并对大载荷采用 `flate2` 自适应压缩，兼顾磁盘空间、重建速度与内存占用。
//! - **目录级与文件级历史**：追踪内部新建、保存、重命名、移动、复制、删除、全局替换和恢复操作，
//!   文件重命名与目录重命名时保留稳定 `file_id`，单文件历史不中断。
//! - **与本地实时 Diff & 恢复**：支持单文件与本地文件的差异对比与整文件恢复，以及目录任意时间点
//!   虚拟树与当前本地目录树的逐项 Diff、单文件找回和目录批量回滚。
//! - **可配置隐藏存储目录与过滤**：默认存放在项目内隐藏目录 `.winc-history`，支持配置自定义相对/绝对
//!   路径，自动排除存储目录自身并遵循 `.gitignore` 与工作区排除规则。

pub mod config;
pub mod delta;
pub mod filter;
pub mod gc;
pub mod journal;
pub mod store;

pub use config::{
    DEFAULT_MAX_FILE_SIZE_KB, DEFAULT_MAX_SIZE_MB, DEFAULT_RETENTION_DAYS, DEFAULT_STORAGE_DIR,
    HistorySettings, relative_storage_dir, resolve_storage_root, workspace_hash,
};
pub use filter::{DEFAULT_EXCLUDES, HistoryFilter, SkipReason, looks_binary, normalize_rel_path};
pub use gc::GcStats;
pub use journal::{ChangeSource, HistoryOp, Revision, path_in_dir, rebase_dir_prefix};
pub use store::{
    DeleteSnapshot, DirRestoreAction, DirRestorePlan, DirRevisionSummary, FileEventKind,
    FileHistoryEntry, HistoryLock, HistoryQuery, HistoryStore, LocalDiffKind, LocalFileDiff,
    LocalTreeDiffEntry, TreeSnapshot,
};
