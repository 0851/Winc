//! 本地历史的过滤规则：排除历史目录自身、默认排除目录、工作区排除规则、`.gitignore`、
//! 二进制文件和超大文件。

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use ignore::gitignore::{Gitignore, GitignoreBuilder};

/// 默认始终排除的目录与系统文件（与 `winc-search` 的默认排除规则保持一致）。
pub const DEFAULT_EXCLUDES: &[&str] = &[
    ".git",
    ".svn",
    ".hg",
    ".idea",
    ".DS_Store",
    "__pycache__",
    ".mypy_cache",
    ".pytest_cache",
];

/// 文件内容未写入增量的原因（仍可在目录事务中保留元信息）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    /// 二进制文件（前 8 KiB 内包含 NUL 字节或不是有效 UTF-8）。
    Binary,
    /// 文件体积超过 `max_file_size_kb` 上限。
    TooLarge,
}

impl SkipReason {
    /// 序列化为单字节编码。
    pub(crate) fn to_byte(self) -> u8 {
        match self {
            Self::Binary => 1,
            Self::TooLarge => 2,
        }
    }

    /// 从单字节编码还原。
    pub(crate) fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            1 => Some(Self::Binary),
            2 => Some(Self::TooLarge),
            _ => None,
        }
    }
}

/// 针对单个工作区的本地历史过滤器。
#[derive(Debug, Clone)]
pub struct HistoryFilter {
    /// 工作区根目录。
    workspace_root: PathBuf,
    /// 历史存储根目录（始终排除，防止递归记录）。
    storage_root: PathBuf,
    /// 若存储目录位于工作区内部，记录其规范化相对路径前缀（POSIX 风格）。
    storage_rel: Option<String>,
    /// 是否遵循 `.gitignore`。
    respect_gitignore: bool,
    /// 单文件内容增量上限（字节）；`0` 表示不限。
    max_file_bytes: usize,
    /// 编译后的自定义 + 工作区排除匹配器。
    custom_matcher: Gitignore,
}

impl HistoryFilter {
    /// 为工作区 `workspace_root` 构建过滤器。
    ///
    /// `workspace_excludes` 为工作区生效的 `files.exclude` 规则（为空时使用 [`DEFAULT_EXCLUDES`]）；
    /// `history_excludes` 为 `localHistory.exclude` 额外规则。
    pub fn new(
        workspace_root: PathBuf,
        storage_root: PathBuf,
        respect_gitignore: bool,
        max_file_size_kb: u32,
        workspace_excludes: Option<&[String]>,
        history_excludes: &[String],
    ) -> Self {
        let storage_rel = storage_root
            .strip_prefix(&workspace_root)
            .ok()
            .map(normalize_rel_path)
            .filter(|s| !s.is_empty());

        let mut builder = GitignoreBuilder::new(&workspace_root);
        match workspace_excludes {
            Some(patterns) => {
                for pat in patterns.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
                    let _ = builder.add_line(None, pat);
                }
            }
            None => {
                for pat in DEFAULT_EXCLUDES {
                    let _ = builder.add_line(None, pat);
                }
            }
        }
        // 始终确保 `.git` 不会被记录，即使工作区覆写了 `files.exclude`。
        let _ = builder.add_line(None, ".git");
        if let Some(rel) = &storage_rel {
            let _ = builder.add_line(None, &format!("/{rel}"));
            let _ = builder.add_line(None, &format!("/{rel}/"));
        }
        for pat in history_excludes
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            let _ = builder.add_line(None, pat);
        }
        let custom_matcher = builder.build().unwrap_or_else(|_| Gitignore::empty());
        let max_file_bytes = (max_file_size_kb as usize).saturating_mul(1024);

        Self {
            workspace_root,
            storage_root,
            storage_rel,
            respect_gitignore,
            max_file_bytes,
            custom_matcher,
        }
    }

    /// 返回工作区根目录。
    pub fn workspace_root(&self) -> &Path {
        &self.workspace_root
    }

    /// 判断相对路径 `rel_path`（POSIX 风格，如 `src/main.rs`）是否应被完全过滤跳过。
    pub fn should_ignore_rel(&self, rel_path: &str, is_dir: bool) -> bool {
        let rel = rel_path.trim_matches('/');
        if rel.is_empty() {
            return false;
        }
        if let Some(storage) = &self.storage_rel
            && (rel == storage || rel.starts_with(&format!("{storage}/")))
        {
            return true;
        }

        let abs = self.workspace_root.join(rel);
        if abs == self.storage_root || abs.starts_with(&self.storage_root) {
            return true;
        }

        // 先检查每一级父目录及自身是否命中排除规则。
        if self.matches_any_ancestor(&self.custom_matcher, rel, is_dir) {
            return true;
        }

        // 按需加载从工作区根目录到目标父目录沿途的所有 `.gitignore`。
        if self.respect_gitignore
            && let Some(gi) = self.build_gitignore_chain(rel)
            && self.matches_any_ancestor(&gi, rel, is_dir)
        {
            return true;
        }

        false
    }

    /// 判断绝对路径 `abs_path` 是否应被过滤（不在工作区内同样视为过滤）。
    pub fn should_ignore_abs(&self, abs_path: &Path, is_dir: bool) -> bool {
        if abs_path == self.storage_root || abs_path.starts_with(&self.storage_root) {
            return true;
        }
        let Ok(rel) = abs_path.strip_prefix(&self.workspace_root) else {
            return true;
        };
        let rel_str = normalize_rel_path(rel);
        self.should_ignore_rel(&rel_str, is_dir)
    }

    /// 检查字节内容是否允许写入行级文本增量；若超限或为二进制返回跳过原因。
    ///
    /// # Errors
    ///
    /// 文件体积超过上限时返回 [`SkipReason::TooLarge`]，包含 NUL 字节或不是合法 UTF-8 时返回
    /// [`SkipReason::Binary`]。
    pub fn check_content<'a>(&self, bytes: &'a [u8]) -> Result<&'a str, SkipReason> {
        if self.max_file_bytes > 0 && bytes.len() > self.max_file_bytes {
            return Err(SkipReason::TooLarge);
        }
        if looks_binary(bytes) {
            return Err(SkipReason::Binary);
        }
        std::str::from_utf8(bytes).map_err(|_| SkipReason::Binary)
    }

    /// 检查 `rel` 的任意前缀祖先目录或自身是否被 `matcher` 忽略。
    fn matches_any_ancestor(&self, matcher: &Gitignore, rel: &str, is_dir: bool) -> bool {
        let segments: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();
        let mut current = self.workspace_root.clone();
        for (idx, seg) in segments.iter().enumerate() {
            current.push(seg);
            let seg_is_dir = if idx + 1 < segments.len() {
                true
            } else {
                is_dir
            };
            if matcher.matched(&current, seg_is_dir).is_ignore() {
                return true;
            }
        }
        false
    }

    /// 收集工作区根到 `rel` 所在父目录沿途的 `.gitignore` 和 `.git/info/exclude`。
    fn build_gitignore_chain(&self, rel: &str) -> Option<Gitignore> {
        let mut builder = GitignoreBuilder::new(&self.workspace_root);
        let mut added = false;

        let git_info_exclude = self
            .workspace_root
            .join(".git")
            .join("info")
            .join("exclude");
        if git_info_exclude.is_file() {
            let _ = builder.add(&git_info_exclude);
            added = true;
        }

        let mut dir = self.workspace_root.clone();
        let root_gi = dir.join(".gitignore");
        if root_gi.is_file() {
            let _ = builder.add(&root_gi);
            added = true;
        }

        let segments: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();
        for seg in segments.iter().take(segments.len().saturating_sub(1)) {
            dir.push(seg);
            let gi = dir.join(".gitignore");
            if gi.is_file() {
                let _ = builder.add(&gi);
                added = true;
            }
        }

        if !added {
            return None;
        }
        builder.build().ok()
    }
}

/// 快速判断字节切片是否为二进制内容：前 8 KiB 中出现 NUL 字节即视为二进制。
pub fn looks_binary(bytes: &[u8]) -> bool {
    let sample = &bytes[..bytes.len().min(8192)];
    sample.contains(&0)
}

/// 将相对路径规范化为以 `/` 分隔且不带前后斜杠的字符串。
pub fn normalize_rel_path(path: &Path) -> String {
    let mut parts = Vec::new();
    for comp in path.components() {
        if let std::path::Component::Normal(seg) = comp {
            parts.push(seg.to_string_lossy().into_owned());
        }
    }
    parts.join("/")
}
