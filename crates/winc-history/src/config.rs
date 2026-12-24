//! 本地修改历史的配置项与存储目录解析。
//!
//! 默认将历史存放在当前项目根目录下的隐藏目录 `.winc-history` 中；当用户配置为绝对路径或
//! `~` 开头的路径时，按工作区规范路径的 FNV-1a 64 位哈希分目录隔离存放。

#[cfg(test)]
mod tests;

use std::path::{Component, Path, PathBuf};

use winc_config::files::canonicalize;
use winc_core::hash::Fnv;

/// 默认的历史存储目录名（位于打开的工作区根目录下的隐藏目录）。
pub const DEFAULT_STORAGE_DIR: &str = ".winc-history";

/// 默认保留天数（天）。`0` 表示不按时间清理。
pub const DEFAULT_RETENTION_DAYS: u32 = 30;

/// 默认单工作区历史总容量上限（MiB）。`0` 表示不按体积清理。
pub const DEFAULT_MAX_SIZE_MB: u32 = 256;

/// 默认单文件参与内容增量记录的体积上限（KiB）。`0` 表示不限。
pub const DEFAULT_MAX_FILE_SIZE_KB: u32 = 2048;

/// 本地历史的运行时配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistorySettings {
    /// 是否启用本地文件与目录修改历史（默认关闭）。
    pub enabled: bool,
    /// 历史存储目录：相对路径解析到工作区根目录下，绝对路径或 `~` 路径按工作区哈希隔离。
    pub storage_dir: String,
    /// 历史保留天数，`0` 表示不按时间淘汰。
    pub retention_days: u32,
    /// 单工作区历史存储容量上限（MiB），`0` 表示不按容量淘汰。
    pub max_size_mb: u32,
    /// 允许记录内容增量的单文件大小上限（KiB），`0` 表示不限。
    pub max_file_size_kb: u32,
    /// 是否记录外部程序触发的文件与目录修改（默认开启）。
    pub track_external_changes: bool,
    /// 是否遵循 `.gitignore` 规则过滤忽略文件（默认开启）。
    pub respect_gitignore: bool,
    /// 额外排除的 glob 模式列表（`.gitignore` 语法）。
    pub exclude: Vec<String>,
}

impl Default for HistorySettings {
    fn default() -> Self {
        Self {
            enabled: false,
            storage_dir: DEFAULT_STORAGE_DIR.to_owned(),
            retention_days: DEFAULT_RETENTION_DAYS,
            max_size_mb: DEFAULT_MAX_SIZE_MB,
            max_file_size_kb: DEFAULT_MAX_FILE_SIZE_KB,
            track_external_changes: true,
            respect_gitignore: true,
            exclude: Vec::new(),
        }
    }
}

impl HistorySettings {
    /// 从全局配置与可选项目配置合并得到当前工作区生效的本地历史设置。
    pub fn from_config(user: &winc_config::Config, project: Option<&winc_config::Config>) -> Self {
        let pick_bool = |get: fn(&winc_config::Config) -> Option<bool>, default: bool| {
            project
                .and_then(get)
                .or_else(|| get(user))
                .unwrap_or(default)
        };
        let pick_u32 = |get: fn(&winc_config::Config) -> Option<u32>, default: u32| {
            project
                .and_then(get)
                .or_else(|| get(user))
                .unwrap_or(default)
        };
        let storage_dir = project
            .and_then(|c| c.local_history_storage_dir.as_deref())
            .or(user.local_history_storage_dir.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_STORAGE_DIR)
            .to_owned();
        let mut exclude = user.local_history_exclude.clone().unwrap_or_default();
        if let Some(proj) = project.and_then(|c| c.local_history_exclude.as_ref()) {
            exclude.extend(proj.iter().cloned());
        }
        Self {
            enabled: pick_bool(|c| c.local_history_enabled, false),
            storage_dir,
            retention_days: pick_u32(|c| c.local_history_retention_days, DEFAULT_RETENTION_DAYS),
            max_size_mb: pick_u32(|c| c.local_history_max_size_mb, DEFAULT_MAX_SIZE_MB),
            max_file_size_kb: pick_u32(
                |c| c.local_history_max_file_size_kb,
                DEFAULT_MAX_FILE_SIZE_KB,
            ),
            track_external_changes: pick_bool(|c| c.local_history_track_external, true),
            respect_gitignore: pick_bool(|c| c.local_history_respect_gitignore, true),
            exclude,
        }
    }

    /// 解析当前工作区 `workspace_root` 实际使用的历史存储根目录。
    pub fn resolve_storage_root(&self, workspace_root: &Path) -> PathBuf {
        resolve_storage_root(workspace_root, &self.storage_dir)
    }

    /// 如果存储目录位于 `workspace_root` 内部，返回其相对于 `workspace_root` 的 POSIX 路径
    /// （如 `.winc-history` 或 `.winc/history`），用于文件树、搜索和历史过滤器的自动排除。
    pub fn relative_exclude_pattern(&self, workspace_root: &Path) -> Option<String> {
        relative_storage_dir(workspace_root, &self.storage_dir)
    }
}

/// 计算工作区路径的 16 位十六进制 FNV-1a 哈希标识。
pub fn workspace_hash(workspace_root: &Path) -> String {
    let normalized = canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
    let text = normalized.to_string_lossy();
    let mut hasher = Fnv::new();
    hasher.write(text.as_bytes());
    let hash = hasher.finish();
    format!("{hash:016x}")
}

/// 解析历史存储目录路径。
///
/// - 空字符串或纯空白回退为默认隐藏目录 `.winc-history`。
/// - 相对路径（如 `.winc-history`、`.winc/history`）解析到 `workspace_root` 之下，并拒绝通过
///   `..` 越出工作区根目录。
/// - `~` 开头路径展开到用户主目录，并追加 `<workspace-hash>` 子目录以隔离不同工作区。
/// - 绝对路径直接追加 `<workspace-hash>` 子目录以隔离不同工作区。
pub fn resolve_storage_root(workspace_root: &Path, storage_dir: &str) -> PathBuf {
    let trimmed = storage_dir.trim();
    let configured = if trimmed.is_empty() {
        DEFAULT_STORAGE_DIR
    } else {
        trimmed
    };

    if let Some(expanded) = expand_tilde(configured) {
        return expanded.join(workspace_hash(workspace_root));
    }

    let path = Path::new(configured);
    if path.is_absolute() {
        return path.join(workspace_hash(workspace_root));
    }

    let clean = sanitize_relative(path);
    if clean.as_os_str().is_empty() {
        workspace_root.join(DEFAULT_STORAGE_DIR)
    } else {
        workspace_root.join(clean)
    }
}

/// 若历史存储目录落在 `workspace_root` 内部，返回其相对于 `workspace_root` 的 POSIX 路径。
pub fn relative_storage_dir(workspace_root: &Path, storage_dir: &str) -> Option<String> {
    let resolved = resolve_storage_root(workspace_root, storage_dir);
    let canon_root = canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
    let rel = resolved
        .strip_prefix(workspace_root)
        .or_else(|_| resolved.strip_prefix(&canon_root))
        .ok()?;
    let mut parts = Vec::new();
    for component in rel.components() {
        if let Component::Normal(seg) = component {
            parts.push(seg.to_string_lossy().into_owned());
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

/// 展开 `~`、`~/...`、`~\...` 为用户主目录路径；无法解析主目录时不展开。
fn expand_tilde(raw: &str) -> Option<PathBuf> {
    if raw == "~" {
        return home_dir();
    }
    let rest = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\"))?;
    let home = home_dir()?;
    let mut result = home;
    for part in rest.split(['/', '\\']).filter(|s| !s.is_empty()) {
        if part != "." && part != ".." {
            result.push(part);
        }
    }
    Some(result)
}

/// 读取当前用户主目录路径。
fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// 清洗相对路径，去掉 `.`、`..` 与前缀组件，避免目录穿越。
fn sanitize_relative(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        if let Component::Normal(seg) = comp {
            out.push(seg);
        }
    }
    out
}
