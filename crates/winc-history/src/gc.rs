//! 后台历史清理（GC）：按保留天数与存储空间上限裁剪旧修订、重基增量帧并删除孤立对象。

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashSet};
use std::io;
use std::path::Path;

use crate::delta;
use crate::journal::{self, HistoryOp, Revision};
use crate::store::HistoryStore;

/// 一次历史清理执行后的统计信息。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GcStats {
    /// 被淘汰的修订条数。
    pub pruned_revisions: usize,
    /// 被裁剪（重基）的增量对象文件数。
    pub compacted_objects: usize,
    /// 被彻底删除的孤立增量对象文件数。
    pub removed_objects: usize,
    /// 清理后的存储目录总大小（字节）。
    pub total_bytes_after: u64,
}

impl HistoryStore {
    /// 按 `retention_days`（天，`0` 不限）与 `max_size_mb`（MiB，`0` 不限）执行历史清理。
    ///
    /// 清理保证：
    /// - 所有被保留的修订所引用的文件版本号，通过 [`delta::compact_from_version`] 重基首个保留
    ///   帧为 `Base`，确保任何保留版本都可 100% 完整重建；
    /// - 不再被任何保留修订引用的 `.delta` 文件会被自动删除以释放磁盘空间。
    ///
    /// # Errors
    ///
    /// 日志重写或增量对象重基过程中发生磁盘错误时返回错误。
    pub fn run_gc(
        &mut self,
        retention_days: u32,
        max_size_mb: u32,
        now_ms: u64,
    ) -> io::Result<GcStats> {
        self.run_gc_with_budget_bytes(
            retention_days,
            u64::from(max_size_mb).saturating_mul(1024 * 1024),
            now_ms,
        )
    }

    /// 同 [`Self::run_gc`]，容量上限直接以字节指定（便于精确控制与测试）。
    ///
    /// # Errors
    ///
    /// 磁盘读写失败时返回错误。
    pub fn run_gc_with_budget_bytes(
        &mut self,
        retention_days: u32,
        max_bytes: u64,
        now_ms: u64,
    ) -> io::Result<GcStats> {
        if !self.storage_root().exists() {
            return Ok(GcStats::default());
        }

        let original_count = self.revisions().len();
        let mut kept: Vec<Revision> = self.revisions().to_vec();

        // 1. 按保留天数淘汰过期修订。
        if retention_days > 0 {
            let retention_ms = u64::from(retention_days).saturating_mul(86_400_000);
            let cutoff = now_ms.saturating_sub(retention_ms);
            kept.retain(|rev| rev.timestamp_ms >= cutoff);
        }

        let mut stats = GcStats::default();
        if kept.len() < original_count {
            stats.pruned_revisions += original_count - kept.len();
            self.apply_pruned_revisions(&kept, &mut stats)?;
        }

        // 2. 若仍超出容量上限，从最旧修订开始批量淘汰，直到总字节数落入预算或无修订可删。
        if max_bytes > 0 {
            let mut total = dir_size_bytes(self.storage_root())?;
            while total > max_bytes && !kept.is_empty() {
                let drop_count = (kept.len() / 4).max(1);
                kept.drain(0..drop_count);
                stats.pruned_revisions += drop_count;
                self.apply_pruned_revisions(&kept, &mut stats)?;
                let next_total = dir_size_bytes(self.storage_root())?;
                if next_total >= total {
                    break;
                }
                total = next_total;
            }
        }

        stats.total_bytes_after = dir_size_bytes(self.storage_root())?;
        Ok(stats)
    }

    fn apply_pruned_revisions(&mut self, kept: &[Revision], stats: &mut GcStats) -> io::Result<()> {
        // 统计每个 file_id 在保留修订中引用的最小版本号。
        let mut min_versions: BTreeMap<u64, u32> = BTreeMap::new();
        let mut referenced_files: HashSet<u64> = HashSet::new();

        for rev in kept {
            for op in &rev.ops {
                match *op {
                    HistoryOp::FileCreated {
                        file_id, version, ..
                    } => {
                        referenced_files.insert(file_id);
                        if let Some(v) = version {
                            min_versions
                                .entry(file_id)
                                .and_modify(|m| *m = (*m).min(v))
                                .or_insert(v);
                        }
                    }
                    HistoryOp::FileModified {
                        file_id,
                        prev_version,
                        version,
                        ..
                    } => {
                        referenced_files.insert(file_id);
                        for v in [prev_version, version].into_iter().flatten() {
                            min_versions
                                .entry(file_id)
                                .and_modify(|m| *m = (*m).min(v))
                                .or_insert(v);
                        }
                    }
                    HistoryOp::FileDeleted {
                        file_id,
                        last_version,
                        ..
                    } => {
                        referenced_files.insert(file_id);
                        if let Some(v) = last_version {
                            min_versions
                                .entry(file_id)
                                .and_modify(|m| *m = (*m).min(v))
                                .or_insert(v);
                        }
                    }
                    HistoryOp::FileRenamed { file_id, .. } => {
                        referenced_files.insert(file_id);
                    }
                    _ => {}
                }
            }
        }

        // 重写 journal.log 并清理/裁剪 objects/ 目录下的 `.delta` 文件。
        journal::rewrite_all(&self.journal_path(), kept)?;

        let objects_dir = self.objects_dir();
        if objects_dir.is_dir() {
            for shard_entry in std::fs::read_dir(&objects_dir)? {
                let shard_entry = shard_entry?;
                let shard_path = shard_entry.path();
                if !shard_path.is_dir() {
                    continue;
                }
                for obj_entry in std::fs::read_dir(&shard_path)? {
                    let obj_entry = obj_entry?;
                    let obj_path = obj_entry.path();
                    if obj_path.extension().and_then(|e| e.to_str()) != Some("delta") {
                        continue;
                    }
                    let Some(stem) = obj_path.file_stem().and_then(|s| s.to_str()) else {
                        continue;
                    };
                    let Ok(file_id) = u64::from_str_radix(stem, 16) else {
                        continue;
                    };
                    if !referenced_files.contains(&file_id) {
                        if std::fs::remove_file(&obj_path).is_ok() {
                            stats.removed_objects += 1;
                        }
                    } else if let Some(&min_v) = min_versions.get(&file_id) {
                        match delta::compact_from_version(&obj_path, min_v) {
                            Ok(true) => stats.compacted_objects += 1,
                            Ok(false) => {
                                if std::fs::remove_file(&obj_path).is_ok() {
                                    stats.removed_objects += 1;
                                }
                            }
                            Err(_) => {}
                        }
                    }
                }
            }
        }

        self.reload()?;
        Ok(())
    }
}

/// 递归计算目录占用的总字节数。
///
/// # Errors
///
/// 遍历目录或读取文件元数据失败时返回错误。
pub fn dir_size_bytes(dir: &Path) -> io::Result<u64> {
    if !dir.exists() {
        return Ok(0);
    }
    let mut total = 0u64;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        for entry in std::fs::read_dir(&current)? {
            let entry = entry?;
            let meta = entry.metadata()?;
            if meta.is_dir() {
                stack.push(entry.path());
            } else {
                total = total.saturating_add(meta.len());
            }
        }
    }
    Ok(total)
}
