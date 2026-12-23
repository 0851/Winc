//! 小容量热定义缓存（LRU）：缓存近期按需检索得到的跨文件定义位置，重复跳转耗时降至 0 ms。
//!
//! 只保存最近查询的少量符号（默认上限 [`DEFAULT_CAPACITY`] 条），内存占用可忽略不计；
//! 当文件被修改或目录监视通知文件变更时，按文件路径精准失效相关条目。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// 默认最多缓存的符号查询条目数（取自调参：常驻内存 < 1 MB，足够覆盖一次开发会话的热点符号）。
pub const DEFAULT_CAPACITY: usize = 2048;

/// 缓存键：工作区根目录、语言标识、被查找的符号名（不区分大小写语言按小写存）。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CacheKey {
    /// 工作区根目录。
    pub root: PathBuf,
    /// 发起查找文件的语言标识。
    pub language_id: String,
    /// 查找的符号名（不区分大小写语言存为小写）。
    pub name: String,
}

impl CacheKey {
    /// 构造缓存键；`ignore_case` 为真时将符号名归一化为小写。
    pub fn new(root: PathBuf, language_id: &str, name: &str, ignore_case: bool) -> Self {
        Self {
            root,
            language_id: language_id.to_owned(),
            name: if ignore_case {
                name.to_lowercase()
            } else {
                name.to_owned()
            },
        }
    }
}

/// 缓存中的单处定义位置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedLocation {
    /// 目标文件绝对路径。
    pub path: PathBuf,
    /// 相对工作区根目录的路径，用于列表展示。
    pub relative: String,
    /// 定义所在行号（从 0 起）。
    pub line: usize,
    /// 符号名在该行的列偏移（从 0 起）。
    pub col: Option<usize>,
    /// 去掉行首空白后的代码预览行。
    pub preview: String,
}

struct Entry {
    locations: Vec<CachedLocation>,
    tick: u64,
}

/// 有容量上限的热定义 LRU 缓存。
pub struct DefinitionCache {
    capacity: usize,
    tick: u64,
    entries: HashMap<CacheKey, Entry>,
}

impl Default for DefinitionCache {
    fn default() -> Self {
        Self::with_capacity(DEFAULT_CAPACITY)
    }
}

impl DefinitionCache {
    /// 创建容量上限为 `capacity` 的缓存。
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            tick: 0,
            entries: HashMap::new(),
        }
    }

    /// 命中时刷新活跃度并返回缓存的位置列表。
    pub fn get(&mut self, key: &CacheKey) -> Option<Vec<CachedLocation>> {
        self.tick = self.tick.wrapping_add(1);
        let entry = self.entries.get_mut(key)?;
        entry.tick = self.tick;
        Some(entry.locations.clone())
    }

    /// 写入一条定义结果；超限时淘汰最久未使用的条目。空列表不写入。
    pub fn insert(&mut self, key: CacheKey, locations: Vec<CachedLocation>) {
        if locations.is_empty() {
            return;
        }
        self.tick = self.tick.wrapping_add(1);
        if !self.entries.contains_key(&key)
            && self.entries.len() >= self.capacity
            && let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.tick)
                .map(|(k, _)| k.clone())
        {
            self.entries.remove(&oldest);
        }
        self.entries.insert(
            key,
            Entry {
                locations,
                tick: self.tick,
            },
        );
    }

    /// 按变更的文件或目录路径精准失效命中的缓存条目。
    pub fn invalidate_paths(&mut self, paths: &[PathBuf]) {
        if paths.is_empty() || self.entries.is_empty() {
            return;
        }
        self.entries.retain(|_, entry| {
            !entry.locations.iter().any(|loc| {
                paths
                    .iter()
                    .any(|changed| loc.path == *changed || loc.path.starts_with(changed))
            })
        });
    }

    /// 按单个文件路径失效相关条目。
    pub fn invalidate_path(&mut self, path: &Path) {
        if self.entries.is_empty() {
            return;
        }
        self.entries.retain(|_, entry| {
            !entry
                .locations
                .iter()
                .any(|loc| loc.path == path || loc.path.starts_with(path))
        });
    }

    /// 清空全部缓存（全量 rescan 或切换工作区时调用）。
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// 当前缓存条目数。
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 缓存是否为空。
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loc(path: &str, line: usize) -> CachedLocation {
        CachedLocation {
            path: PathBuf::from(path),
            relative: path.to_owned(),
            line,
            col: Some(0),
            preview: format!("fn item_{line}()"),
        }
    }

    #[test]
    fn lru_evicts_least_recently_used_and_invalidates_by_path() {
        let mut cache = DefinitionCache::with_capacity(2);
        let root = PathBuf::from("/proj");
        let k1 = CacheKey::new(root.clone(), "rust", "alpha", false);
        let k2 = CacheKey::new(root.clone(), "rust", "beta", false);
        let k3 = CacheKey::new(root.clone(), "rust", "gamma", false);

        cache.insert(k1.clone(), vec![loc("/proj/a.rs", 1)]);
        cache.insert(k2.clone(), vec![loc("/proj/b.rs", 2)]);
        // 刷新 k1 活跃度，使 k2 成为最久未使用项。
        assert!(cache.get(&k1).is_some());
        cache.insert(k3.clone(), vec![loc("/proj/c.rs", 3)]);

        assert!(cache.get(&k1).is_some());
        assert!(cache.get(&k2).is_none());
        assert!(cache.get(&k3).is_some());

        // 按路径精准失效：只清除引用 `/proj/a.rs` 的条目。
        cache.invalidate_path(Path::new("/proj/a.rs"));
        assert!(cache.get(&k1).is_none());
        assert!(cache.get(&k3).is_some());
    }
}
