//! 三层通用引用路径解析器、零配置项目清单识别与多语言导入提取器。
//!
//! 路径解析按「内存文件表优先（零 `stat`）→ 工作区后缀兜底 → 仅本地且工作区外回退文件系统」
//! 三层执行，兼顾冷启动开销、SSH/WSL 远端延迟与多语言别名兼容：
//!
//! 1. **零配置自动发现**：轻量解析 `tsconfig.json` / `jsconfig.json`（`baseUrl`、`paths`）、
//!    `go.mod`（模块前缀）、`Cargo.toml`（包与 workspace 成员）、`pyproject.toml`（源码根目录）。
//! 2. **通用可配置规则**：合并 `.winc/config.json` 与用户 `config.json` 中的 `navigation.aliases`、
//!    `navigation.roots`、`navigation.extensions`。
//! 3. **工作区文件表后缀兜底**：复用 [`FileIndex`]，不触发磁盘 `stat`，按共享父目录深度排序。

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ropey::Rope;
use winc_config::Json;
use winc_syntax::{FileAssociations, Language};

use super::goto::{self, TargetPos};
use crate::workspace::picker::FileIndex;

/// 导入提取时从文件顶部最多扫描的行数（覆盖绝大部分文件的导入区，耗时 `< 0.1 ms`）。
const MAX_IMPORT_SCAN_LINES: usize = 300;

/// 单条路径别名规则，支持前缀（`@/` → `src/`）与通配（`@/*` → `src/*`）两种写法。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AliasRule {
    /// 去掉尾部 `*` 后的匹配前缀。
    pub prefix: String,
    /// 展开目标列表（相对工作区根目录，`/` 分隔，已去掉尾部 `*`）。
    pub targets: Vec<String>,
    /// 是否为通配/前缀匹配；为 `false` 时仅精确匹配 `prefix`。
    pub wildcard: bool,
}

impl AliasRule {
    /// 由配置写法 `(alias, targets)` 构造别名规则。
    pub fn from_config(alias: &str, targets: Vec<String>) -> Option<Self> {
        let alias = alias.trim().replace('\\', "/");
        if alias.is_empty() {
            return None;
        }
        let allow_empty_target = alias.ends_with('*') || alias.ends_with('/');
        let (prefix, wildcard) = if let Some(stem) = alias.strip_suffix('*') {
            (stem.to_owned(), true)
        } else {
            // 非 `*` 时，既允许精确匹配也允许作为 `alias/...` 前缀匹配。
            (alias, true)
        };
        let cleaned: Vec<String> = targets
            .into_iter()
            .map(|t| {
                let t = t.trim().replace('\\', "/");
                let t = t.strip_suffix('*').unwrap_or(&t);
                clean_relative(t.trim_start_matches("./"))
            })
            .filter(|t| !t.is_empty() || allow_empty_target)
            .collect();
        if cleaned.is_empty() {
            return None;
        }
        Some(Self {
            prefix,
            targets: cleaned,
            wildcard,
        })
    }

    /// 若 `spec` 命中此别名规则，返回展开后的所有相对路径候选。
    pub fn expand(&self, spec: &str) -> Vec<String> {
        let rest = if self.prefix.is_empty() {
            if self.wildcard {
                spec
            } else {
                return Vec::new();
            }
        } else if let Some(tail) = spec.strip_prefix(&self.prefix) {
            // 前缀不以 `/` 结尾时，后继必须为空或以 `/` 开头，避免 `@app` 误匹配 `@apple/x`。
            if !self.prefix.ends_with('/') && !tail.is_empty() && !tail.starts_with('/') {
                return Vec::new();
            }
            tail.trim_start_matches('/')
        } else {
            return Vec::new();
        };
        self.targets
            .iter()
            .map(|target| {
                let base = target.trim_end_matches('/');
                if base.is_empty() {
                    clean_relative(rest)
                } else if rest.is_empty() {
                    base.to_owned()
                } else {
                    clean_relative(&format!("{base}/{rest}"))
                }
            })
            .collect()
    }
}

/// 工作区的合并路径解析规则（项目配置 + 用户配置 + 自动发现的项目清单）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectRules {
    /// 规则所属的工作区根目录；用于第三层本机文件系统兜底时解析相对工作区根的别名与 `roots`。
    pub root: Option<PathBuf>,
    /// 路径别名规则，按前缀长度从长到短排序。
    pub aliases: Vec<AliasRule>,
    /// 模块/头文件查找根目录（相对工作区根目录，`/` 分隔）。
    pub roots: Vec<String>,
    /// 额外尝试的扩展名（统一带前导 `.`）。
    pub extensions: Vec<String>,
    /// `go.mod` 中声明的 Go 模块路径（如 `github.com/org/repo`）。
    pub go_module: Option<String>,
    /// Rust workspace/package 的 `(crate_ident, src_relative_dir)` 映射。
    pub rust_crates: Vec<(String, String)>,
}

impl ProjectRules {
    /// 从用户配置与项目配置构造规则（项目配置优先于用户配置）。
    pub fn from_configs(
        project_aliases: &BTreeMap<String, String>,
        project_roots: &[String],
        project_extensions: &[String],
        user_aliases: &BTreeMap<String, String>,
        user_roots: &[String],
        user_extensions: &[String],
    ) -> Self {
        let mut rules = Self::default();
        let mut merged_aliases: BTreeMap<&str, &str> = BTreeMap::new();
        for (k, v) in user_aliases {
            merged_aliases.insert(k.as_str(), v.as_str());
        }
        for (k, v) in project_aliases {
            merged_aliases.insert(k.as_str(), v.as_str());
        }
        for (alias, target) in merged_aliases {
            if let Some(rule) = AliasRule::from_config(alias, vec![target.to_owned()]) {
                rules.aliases.push(rule);
            }
        }
        for root in project_roots.iter().chain(user_roots.iter()) {
            rules.push_root(root);
        }
        for ext in project_extensions.iter().chain(user_extensions.iter()) {
            rules.push_extension(ext);
        }
        rules.sort_aliases();
        rules
    }

    /// 合并另一份低优先级的自动发现规则（如 `tsconfig.json`、`go.mod`）。
    pub fn extend_from(&mut self, other: ProjectRules) {
        for rule in other.aliases {
            if !self
                .aliases
                .iter()
                .any(|existing| existing.prefix == rule.prefix)
            {
                self.aliases.push(rule);
            }
        }
        for root in other.roots {
            self.push_root(&root);
        }
        for ext in other.extensions {
            self.push_extension(&ext);
        }
        if self.go_module.is_none() {
            self.go_module = other.go_module;
        }
        for (name, dir) in other.rust_crates {
            if !self.rust_crates.iter().any(|(n, _)| n == &name) {
                self.rust_crates.push((name, dir));
            }
        }
        self.sort_aliases();
    }

    /// 规范并去重地追加一个模块根目录。
    pub fn push_root(&mut self, root: &str) {
        let cleaned = clean_relative(root.trim().replace('\\', "/").trim_matches('/'));
        if !cleaned.is_empty() && !self.roots.iter().any(|r| r == &cleaned) {
            self.roots.push(cleaned);
        }
    }

    /// 规范并去重地追加一个扩展名（补全前导 `.`）。
    pub fn push_extension(&mut self, ext: &str) {
        let ext = ext.trim();
        if ext.is_empty() {
            return;
        }
        let normalized = if ext.starts_with('.') {
            ext.to_owned()
        } else {
            format!(".{ext}")
        };
        if !self
            .extensions
            .iter()
            .any(|e| e.eq_ignore_ascii_case(&normalized))
        {
            self.extensions.push(normalized);
        }
    }

    fn sort_aliases(&mut self) {
        self.aliases.sort_by(|a, b| {
            b.prefix
                .len()
                .cmp(&a.prefix.len())
                .then_with(|| a.prefix.cmp(&b.prefix))
        });
    }
}

/// 解析 `tsconfig.json` / `jsconfig.json`（支持 JSONC 注释与尾逗号）中的 `baseUrl` 与 `paths`。
pub fn parse_tsconfig(text: &str, config_dir: &str) -> ProjectRules {
    let mut rules = ProjectRules::default();
    let Some((root, _)) = Json::parse_jsonc(text) else {
        return rules;
    };
    let Some(options) = root
        .as_object()
        .and_then(|o| o.get("compilerOptions"))
        .and_then(Json::as_object)
    else {
        return rules;
    };
    let config_dir = clean_relative(config_dir.trim_matches('/'));
    let base_url = options
        .get("baseUrl")
        .and_then(Json::as_str)
        .map(|base| join_relative(&config_dir, base))
        .unwrap_or_else(|| config_dir.clone());
    if !base_url.is_empty() {
        rules.push_root(&base_url);
    }
    if let Some(paths) = options.get("paths").and_then(Json::as_object) {
        for (alias, targets) in paths {
            let Some(arr) = targets.as_array() else {
                continue;
            };
            let expanded: Vec<String> = arr
                .iter()
                .filter_map(Json::as_str)
                .map(|t| {
                    let has_star = t.ends_with('*');
                    let body = t.strip_suffix('*').unwrap_or(t);
                    let joined = join_relative(&base_url, body);
                    if has_star {
                        format!("{joined}*")
                    } else {
                        joined
                    }
                })
                .collect();
            if let Some(rule) = AliasRule::from_config(alias, expanded) {
                rules.aliases.push(rule);
            }
        }
    }
    rules.sort_aliases();
    rules
}

/// 解析 `go.mod` 中的 `module <path>` 声明。
pub fn parse_go_mod(text: &str) -> Option<String> {
    for line in text.lines() {
        let code = line.split("//").next().unwrap_or_default().trim();
        if let Some(rest) = code.strip_prefix("module")
            && rest.starts_with(char::is_whitespace)
        {
            let module = rest.trim().trim_matches('"');
            if !module.is_empty() {
                return Some(module.to_owned());
            }
        }
    }
    None
}

/// 解析 `Cargo.toml` 中的 `[package] name`（以及简单的 `src` 根位置），返回 `(crate_ident, src_dir)`。
pub fn parse_cargo_toml(text: &str, manifest_dir: &str) -> Option<(String, String)> {
    let mut in_package = false;
    for line in text.lines() {
        let code = line.split('#').next().unwrap_or_default().trim();
        if code.starts_with('[') && code.ends_with(']') {
            in_package = code == "[package]";
            continue;
        }
        if in_package
            && let Some((key, value)) = code.split_once('=')
            && key.trim() == "name"
        {
            let name = value.trim().trim_matches(['"', '\'']);
            if !name.is_empty() {
                let ident = name.replace('-', "_");
                let src = join_relative(manifest_dir, "src");
                return Some((ident, src));
            }
        }
    }
    None
}

/// 解析 `pyproject.toml` 中常见的源码根（`src`、`pythonpath`、`where`）。
pub fn parse_pyproject_toml(text: &str) -> Vec<String> {
    let mut roots = Vec::new();
    for line in text.lines() {
        let code = line.split('#').next().unwrap_or_default().trim();
        if let Some((key, val)) = code.split_once('=') {
            let key = key.trim();
            if matches!(key, "pythonpath" | "where" | "src" | "extraPaths") {
                for segment in val.split(['[', ']', ',', '"', '\'']) {
                    let s = clean_relative(segment.trim());
                    if !s.is_empty() && !s.contains(' ') && !roots.contains(&s) {
                        roots.push(s);
                    }
                }
            }
        }
    }
    roots
}

/// 引用路径解析后的目标：完整文件路径，以及可选的行号/列号/范围。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedTarget {
    /// 目标文件的完整路径。
    pub path: PathBuf,
    /// 引用末尾附带的行号、列号或范围（如 `:42:7`、`#L10-L20`）。
    pub pos: Option<TargetPos>,
}

/// 三层通用路径解析：将代码/文本中的引用 `raw` 解析为目标文件与可选位置。
///
/// - 第一层：基于 [`FileIndex`] 内存有序表做相对路径、别名、模块前缀、根目录、扩展名与目录入口探测（零 `stat`）。
/// - 第二层：基于 [`FileIndex::find_by_suffix`] 做工作区后缀兜底，按共享父目录深度排序（零 `stat`）。
/// - 第三层：仅当 `allow_fs_fallback` 为真（本机工作区）且内存表未命中时，回退 `winc_backend::fs::is_file`
///   （覆盖被 `.gitignore` 忽略的文件或工作区外的绝对路径）。
pub fn resolve_reference(
    raw: &str,
    from_file: &Path,
    language_id: &str,
    rules: &ProjectRules,
    index: &FileIndex,
    allow_fs_fallback: bool,
) -> Option<ResolvedTarget> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.contains("://")
        || trimmed.starts_with("mailto:")
        || trimmed.starts_with("data:")
        || trimmed.starts_with('#')
    {
        return None;
    }

    let (base_raw, pos) = goto::split_position(trimmed);
    let base_raw = base_raw.split('?').next().unwrap_or(base_raw).trim();
    if base_raw.is_empty() {
        return None;
    }

    let from_rel = index.relative_of(from_file);
    let from_dir_rel = from_rel.as_deref().map(parent_rel).unwrap_or("");
    let extensions = candidate_extensions(language_id, &rules.extensions);
    let index_files = index_names(language_id);
    let is_scss = matches!(language_id, "scss" | "sass" | "css" | "less");

    // 1. 第一层：基于内存 FileIndex 探测相对路径、别名、语言模块语法与 roots（零 stat）。
    let normalized_candidates = expand_candidates(
        base_raw,
        from_rel.as_deref(),
        from_dir_rel,
        language_id,
        rules,
    );

    if !index.is_empty() {
        for cand in &normalized_candidates {
            if let Some(path) = probe_in_index(index, cand, &extensions, index_files, is_scss) {
                return Some(ResolvedTarget { path, pos });
            }
        }

        // 2. 第二层：工作区 FileIndex 单遍后缀兜底（零 stat；仅对带路径特征的候选触发）。
        let suffix_bases = suffix_candidates(base_raw, language_id, rules);
        if !suffix_bases.is_empty()
            && let Some(path) = probe_suffix_in_index(
                index,
                &suffix_bases,
                from_rel.as_deref(),
                &extensions,
                index_files,
                is_scss,
            )
        {
            return Some(ResolvedTarget { path, pos });
        }
    }

    // 3. 第三层：仅本机允许文件系统兜底（如绝对路径或被 .gitignore 忽略的依赖目录文件）。
    if allow_fs_fallback
        && !winc_backend::is_remote(from_file)
        && let Some(path) = probe_local_fs(
            base_raw,
            from_file,
            rules.root.as_deref().or_else(|| index.root()),
            !index.is_empty(),
            rules,
            &extensions,
            index_files,
            is_scss,
        )
    {
        return Some(ResolvedTarget { path, pos });
    }

    None
}

/// 生成第一层探测用的工作区相对路径候选列表。
fn expand_candidates(
    spec: &str,
    from_rel: Option<&str>,
    from_dir_rel: &str,
    language_id: &str,
    rules: &ProjectRules,
) -> Vec<String> {
    let mut out = Vec::new();
    let mut push = |cand: String| {
        let cleaned = clean_relative(&cand);
        if !cleaned.is_empty() && !out.contains(&cleaned) {
            out.push(cleaned);
        }
    };

    let slashed = spec.replace('\\', "/");

    // A. Rust 专用模块语法：`mod::foo`、`crate::...`、`super::...`、`self::...`、workspace crate。
    if language_id == "rust" {
        if let Some(name) = slashed.strip_prefix("mod::") {
            if let Some(from) = from_rel {
                let file_name = from.rsplit('/').next().unwrap_or(from);
                let stem = file_name.strip_suffix(".rs").unwrap_or(file_name);
                if !matches!(stem, "lib" | "main" | "mod") {
                    push(join_relative(from_dir_rel, &format!("{stem}/{name}")));
                }
            }
            push(join_relative(from_dir_rel, name));
            return out;
        }
        if let Some(rest) = slashed.strip_prefix("crate::") {
            let crate_src = rust_crate_src(from_rel).unwrap_or("src");
            let segments: Vec<&str> = rest.split("::").filter(|s| !s.is_empty()).collect();
            if !segments.is_empty() {
                push(join_relative(crate_src, &segments.join("/")));
                if segments.len() > 1 {
                    push(join_relative(
                        crate_src,
                        &segments[..segments.len() - 1].join("/"),
                    ));
                }
            }
            return out;
        }
        if let Some(rest) = slashed.strip_prefix("super::") {
            let segments: Vec<&str> = rest.split("::").filter(|s| !s.is_empty()).collect();
            let parent_dir = parent_rel(from_dir_rel);
            for base in [from_dir_rel, parent_dir] {
                if !segments.is_empty() {
                    push(join_relative(base, &segments.join("/")));
                    if segments.len() > 1 {
                        push(join_relative(
                            base,
                            &segments[..segments.len() - 1].join("/"),
                        ));
                    }
                }
            }
            return out;
        }
        if let Some(rest) = slashed.strip_prefix("self::") {
            let segments: Vec<&str> = rest.split("::").filter(|s| !s.is_empty()).collect();
            if !segments.is_empty() {
                push(join_relative(from_dir_rel, &segments.join("/")));
                if segments.len() > 1 {
                    push(join_relative(
                        from_dir_rel,
                        &segments[..segments.len() - 1].join("/"),
                    ));
                }
            }
            return out;
        }
        if slashed.contains("::") {
            let segments: Vec<&str> = slashed.split("::").filter(|s| !s.is_empty()).collect();
            if let Some((first, tail)) = segments.split_first() {
                for (crate_ident, src_dir) in &rules.rust_crates {
                    if crate_ident == first {
                        if tail.is_empty() {
                            push(join_relative(src_dir, "lib"));
                        } else {
                            push(join_relative(src_dir, &tail.join("/")));
                            if tail.len() > 1 {
                                push(join_relative(src_dir, &tail[..tail.len() - 1].join("/")));
                            }
                        }
                    }
                }
            }
        }
    }

    // B. Python 相对导入（`.utils`、`..pkg.mod`）与点分模块（`pkg.sub.mod`）。
    if language_id == "python" && !slashed.contains('/') {
        let dots = slashed.bytes().take_while(|&b| b == b'.').count();
        if dots > 0 {
            let mut base = from_dir_rel;
            for _ in 1..dots {
                base = parent_rel(base);
            }
            let rest = slashed[dots..].replace('.', "/");
            if rest.is_empty() {
                push(base.to_owned());
            } else {
                push(join_relative(base, &rest));
            }
            return out;
        }
    }

    // C. 显式相对路径（`./`、`../`）。
    if slashed.starts_with("./") || slashed.starts_with("../") || slashed == "." || slashed == ".."
    {
        push(join_relative(from_dir_rel, &slashed));
        return out;
    }

    // D. 别名规则展开（含 `navigation.aliases` 与 `tsconfig.json` `paths`）。
    for rule in &rules.aliases {
        for expanded in rule.expand(&slashed) {
            push(expanded);
        }
    }

    // E. `go.mod` 模块前缀剥离。
    if let Some(go_mod) = &rules.go_module
        && let Some(tail) = slashed
            .strip_prefix(go_mod.as_str())
            .and_then(|s| s.strip_prefix('/'))
    {
        push(tail.to_owned());
    }

    // F. 点分模块路径（Python / Java / Kotlin / Scala）归一化为 `/`。
    let mut bases = vec![slashed.trim_start_matches('/').to_owned()];
    if matches!(language_id, "python" | "java" | "kotlin" | "scala")
        && !slashed.contains('/')
        && slashed.contains('.')
    {
        let converted = slashed.replace('.', "/");
        bases.push(converted.clone());
        if let Some((parent, _)) = converted.rsplit_once('/') {
            bases.push(parent.to_owned());
        }
    }

    // G. 相对当前文件目录、配置的 roots 以及工作区根目录。
    for base in bases {
        if !from_dir_rel.is_empty() {
            push(join_relative(from_dir_rel, &base));
        }
        for root in &rules.roots {
            push(join_relative(root, &base));
        }
        push(base);
    }

    out
}

/// 路径是否带有明显路径特征（包含 `/` 分隔符，或末尾文件名带有合法扩展名 `.ext`）。
///
/// 用于门控第二层全仓后缀兜底与无必要的本机 `stat`，避免普通字符串字面量（如 `"main"`、
/// `"index"`、`"button"`）在按住修饰键悬停时触发全表扫描或被误识别为深层子目录中的文件链接。
fn has_path_hint(s: &str) -> bool {
    if s.contains('/') {
        return true;
    }
    let Some((stem, ext)) = s.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty()
        && !ext.is_empty()
        && ext.len() <= 12
        && ext.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// 生成第二层后缀兜底的候选尾部路径（仅保留具备明显路径特征的候选）。
fn suffix_candidates(spec: &str, language_id: &str, rules: &ProjectRules) -> Vec<String> {
    let slashed = spec.replace('\\', "/");
    let mut out = Vec::new();
    let mut push = |s: String| {
        let cleaned = clean_relative(s.trim_start_matches('/'));
        if !cleaned.is_empty() && has_path_hint(&cleaned) && !out.contains(&cleaned) {
            out.push(cleaned);
        }
    };

    if let Some(go_mod) = &rules.go_module
        && let Some(tail) = slashed
            .strip_prefix(go_mod.as_str())
            .and_then(|s| s.strip_prefix('/'))
    {
        push(tail.to_owned());
    }
    if matches!(language_id, "python" | "java" | "kotlin" | "scala")
        && !slashed.contains('/')
        && slashed.contains('.')
    {
        let converted = slashed.replace('.', "/");
        push(converted.clone());
        if let Some((parent, _)) = converted.rsplit_once('/') {
            push(parent.to_owned());
        }
    }
    let stripped = slashed.trim_start_matches("./").trim_start_matches("../");
    if !stripped.contains("::") {
        push(stripped.to_owned());
    }
    out
}

/// 在 `FileIndex` 中对相对路径 `cand` 做零 `stat` 探测（精确、TS `.js`→`.ts`、补扩展名、目录入口、SCSS partial）。
fn probe_in_index(
    index: &FileIndex,
    cand: &str,
    extensions: &[String],
    index_files: &[&str],
    is_scss: bool,
) -> Option<PathBuf> {
    if let Some(path) = index.resolve_relative(cand) {
        return Some(path);
    }
    // TypeScript ESM 常见写法：`import "./foo.js"` 指向源码 `foo.ts` / `foo.tsx`。
    for remapped in ts_esm_remaps(cand) {
        if let Some(path) = index.resolve_relative(&remapped) {
            return Some(path);
        }
    }
    for ext in extensions {
        let with_ext = format!("{cand}{ext}");
        if let Some(path) = index.resolve_relative(&with_ext) {
            return Some(path);
        }
    }
    if is_scss {
        let partial = scss_partial(cand);
        if let Some(path) = index.resolve_relative(&partial) {
            return Some(path);
        }
        for ext in extensions {
            let with_ext = format!("{partial}{ext}");
            if let Some(path) = index.resolve_relative(&with_ext) {
                return Some(path);
            }
        }
    }
    for entry in index_files {
        let joined = format!("{cand}/{entry}");
        if let Some(path) = index.resolve_relative(&joined) {
            return Some(path);
        }
    }
    None
}

/// 在 `FileIndex` 中合并所有候选后缀做单遍兜底探测（零 `stat`，只扫描内存文件表一次）。
fn probe_suffix_in_index(
    index: &FileIndex,
    suffix_bases: &[String],
    near_rel: Option<&str>,
    extensions: &[String],
    index_files: &[&str],
    is_scss: bool,
) -> Option<PathBuf> {
    let mut all = Vec::new();
    let mut push = |cand: String| {
        if !cand.is_empty() && !all.contains(&cand) {
            all.push(cand);
        }
    };
    for suffix in suffix_bases {
        push(suffix.clone());
        for remapped in ts_esm_remaps(suffix) {
            push(remapped);
        }
        for ext in extensions {
            push(format!("{suffix}{ext}"));
        }
        if is_scss {
            let partial = scss_partial(suffix);
            push(partial.clone());
            for ext in extensions {
                push(format!("{partial}{ext}"));
            }
        }
        for entry in index_files {
            push(format!("{suffix}/{entry}"));
        }
    }
    let refs: Vec<&str> = all.iter().map(String::as_str).collect();
    index.find_by_suffixes(&refs, near_rel)
}

/// 仅对本机工作区未收录在 `FileIndex` 中的文件做文件系统探测（如绝对路径或被 `.gitignore` 忽略的文件）。
#[allow(clippy::too_many_arguments)]
fn probe_local_fs(
    spec: &str,
    from_file: &Path,
    workspace_root: Option<&Path>,
    has_index: bool,
    rules: &ProjectRules,
    extensions: &[String],
    index_files: &[&str],
    is_scss: bool,
) -> Option<PathBuf> {
    let probe_path = |base: &Path| -> Option<PathBuf> {
        if winc_backend::fs::is_file(base) {
            return Some(base.to_path_buf());
        }
        let s = base.to_string_lossy();
        for remapped in ts_esm_remaps(&s) {
            let p = PathBuf::from(remapped);
            if winc_backend::fs::is_file(&p) {
                return Some(p);
            }
        }
        for ext in extensions {
            let p = PathBuf::from(format!("{s}{ext}"));
            if winc_backend::fs::is_file(&p) {
                return Some(p);
            }
        }
        if is_scss {
            let partial = scss_partial(&s);
            let p = PathBuf::from(&partial);
            if winc_backend::fs::is_file(&p) {
                return Some(p);
            }
            for ext in extensions {
                let p = PathBuf::from(format!("{partial}{ext}"));
                if winc_backend::fs::is_file(&p) {
                    return Some(p);
                }
            }
        }
        for entry in index_files {
            let p = base.join(entry);
            if winc_backend::fs::is_file(&p) {
                return Some(p);
            }
        }
        None
    };

    let raw_path = Path::new(spec);
    if raw_path.is_absolute() {
        return probe_path(raw_path);
    }

    let slashed = spec.replace('\\', "/");
    let path_like = has_path_hint(&slashed)
        || slashed.starts_with("./")
        || slashed.starts_with("../")
        || slashed == "."
        || slashed == "..";

    // 1. 相对当前文件所在目录（仅当具有路径特征或尚无内存索引时探测，避免普通字符串悬停触发大量 stat）。
    if (path_like || !has_index)
        && let Some(parent) = from_file.parent()
        && let Some(found) = probe_path(&parent.join(&slashed))
    {
        return Some(found);
    }

    // 2. 配置别名（`navigation.aliases` / `tsconfig` `paths`）按约定以工作区根目录为基准。
    let alias_base = workspace_root.or_else(|| from_file.parent());
    if let Some(base) = alias_base {
        for rule in &rules.aliases {
            for expanded in rule.expand(&slashed) {
                if let Some(found) = probe_path(&base.join(expanded)) {
                    return Some(found);
                }
            }
        }
    }

    // 3. `go.mod` 模块前缀与 `navigation.roots` / 工作区根目录（同样仅对带路径特征的引用触发）。
    if let Some(ws_root) = workspace_root {
        if let Some(go_mod) = &rules.go_module
            && let Some(tail) = slashed
                .strip_prefix(go_mod.as_str())
                .and_then(|s| s.strip_prefix('/'))
            && let Some(found) = probe_path(&ws_root.join(tail))
        {
            return Some(found);
        }
        if path_like {
            let rel = clean_relative(slashed.trim_start_matches('/'));
            if !rel.is_empty() {
                for root in &rules.roots {
                    if let Some(found) = probe_path(&ws_root.join(root).join(&rel)) {
                        return Some(found);
                    }
                }
                if let Some(found) = probe_path(&ws_root.join(&rel)) {
                    return Some(found);
                }
            }
        }
    }

    None
}

/// 若路径以 `.js`/`.mjs`/`.cjs`/`.jsx` 结尾，生成对应的 TypeScript 源码后缀候选。
fn ts_esm_remaps(path: &str) -> Vec<String> {
    let mut out = Vec::new();
    let pairs: &[(&str, &[&str])] = &[
        (".js", &[".ts", ".tsx", ".d.ts"]),
        (".jsx", &[".tsx", ".ts"]),
        (".mjs", &[".mts", ".d.mts"]),
        (".cjs", &[".cts", ".d.cts"]),
    ];
    for &(from, to) in pairs {
        if let Some(stem) = path.strip_suffix(from) {
            for ext in to {
                out.push(format!("{stem}{ext}"));
            }
        }
    }
    out
}

/// 返回 SCSS/Sass 的 `_partial` 路径写法（`dir/name` → `dir/_name`）。
fn scss_partial(path: &str) -> String {
    match path.rsplit_once('/') {
        Some((dir, name)) => format!("{dir}/_{name}"),
        None => format!("_{path}"),
    }
}

/// 根据文件相对路径推断所在 Rust crate 的 `src` 目录。
fn rust_crate_src(from_rel: Option<&str>) -> Option<&str> {
    let rel = from_rel?;
    if let Some(idx) = rel.rfind("/src/") {
        return Some(&rel[..idx + 4]);
    }
    if rel.starts_with("src/") {
        return Some("src");
    }
    None
}

/// 合并用户/项目配置的额外扩展名与语言默认扩展名。
fn candidate_extensions(language_id: &str, configured: &[String]) -> Vec<String> {
    let mut out = configured.to_vec();
    let defaults: &[&str] = match language_id {
        "typescript" | "tsx" | "javascript" | "jsx" | "vue" | "svelte" => &[
            ".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs", ".d.ts", ".json", ".vue",
            ".svelte",
        ],
        "rust" => &[".rs"],
        "python" => &[".py", ".pyi"],
        "go" => &[".go"],
        "c" | "cpp" | "objective-c" | "objective-cpp" => &[
            ".h", ".hpp", ".hh", ".hxx", ".c", ".cc", ".cpp", ".cxx", ".m", ".mm",
        ],
        "java" | "kotlin" | "scala" => &[".java", ".kt", ".kts", ".scala"],
        "ruby" => &[".rb"],
        "php" => &[".php"],
        "csharp" => &[".cs"],
        "lua" => &[".lua"],
        "css" | "scss" | "sass" | "less" => &[".scss", ".sass", ".css", ".less"],
        "markdown" | "mdx" => &[".md", ".mdx"],
        _ => &[
            ".ts", ".tsx", ".js", ".jsx", ".rs", ".py", ".go", ".h", ".hpp", ".c", ".cpp", ".java",
            ".rb", ".php", ".md", ".json",
        ],
    };
    for &ext in defaults {
        if !out
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(ext))
        {
            out.push(ext.to_owned());
        }
    }
    out
}

/// 按语言返回目录入口文件名。
fn index_names(language_id: &str) -> &'static [&'static str] {
    match language_id {
        "typescript" | "tsx" | "javascript" | "jsx" | "vue" | "svelte" => &[
            "index.ts",
            "index.tsx",
            "index.js",
            "index.jsx",
            "index.d.ts",
        ],
        "rust" => &["mod.rs", "lib.rs"],
        "python" => &["__init__.py", "__init__.pyi"],
        "lua" => &["init.lua"],
        "css" | "scss" | "sass" | "less" => &["index.scss", "_index.scss", "index.css"],
        _ => &["index.ts", "index.js", "mod.rs", "__init__.py"],
    }
}

/// 词法规范化相对路径：处理 `.`、`..` 与多余 `/`（不访问磁盘）。
pub fn clean_relative(path: &str) -> String {
    let normalized = path.replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for seg in normalized.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

/// 连接两个 `/` 分隔的相对路径并做词法规范化。
pub fn join_relative(base: &str, rel: &str) -> String {
    if base.is_empty() {
        clean_relative(rel)
    } else if rel.is_empty() {
        clean_relative(base)
    } else {
        clean_relative(&format!("{base}/{rel}"))
    }
}

fn parent_rel(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

// ============================================================================
// 多语言导入提取与按导入定向解析（用于 Layer 1 定义跳转）
// ============================================================================

/// 当前文件顶部提取出的一条导入绑定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportBinding {
    /// 导入的模块或文件路径（原样写法，交给 [`resolve_reference`] 解析）。
    pub specifier: String,
    /// 当前文件中绑定的本地符号名；为 `None` 时表示整文件/通配导入（`#include`、`use a::*` 等）。
    pub local_name: Option<String>,
    /// 目标模块中原始导出的符号名（处理 `as` 别名还原）。
    pub original_name: Option<String>,
    /// 是否为命名空间导入（`import * as ns`、Go `import ns "pkg"`、Python `import mod as ns`）。
    pub is_namespace: bool,
}

/// 由导入线索解析出的定向查找目标。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportTarget {
    /// 解析出的目标文件完整路径。
    pub path: PathBuf,
    /// 在目标文件中应查找的符号名（已自动还原 `as` 别名）。
    pub lookup_name: String,
    /// 是否明确绑定了该符号或命名空间（为 `true` 时置信度极高，命中即可直接跳转）。
    pub explicit: bool,
}

/// 提取 `text` 顶部的导入语句，用于无 LSP 时的导入感知消歧与 `as` 别名还原。
pub fn extract_imports(text: &Rope, language_id: &str) -> Vec<ImportBinding> {
    let mut lines = Vec::new();
    for slice in text.lines().take(MAX_IMPORT_SCAN_LINES) {
        let s: String = slice.chars().filter(|&c| c != '\n' && c != '\r').collect();
        lines.push(s);
    }
    match language_id {
        "typescript" | "tsx" | "javascript" | "jsx" | "vue" | "svelte" => {
            extract_js_imports(&lines)
        }
        "rust" => extract_rust_imports(&lines),
        "python" => extract_python_imports(&lines),
        "go" => extract_go_imports(&lines),
        "c" | "cpp" | "objective-c" | "objective-cpp" => extract_c_includes(&lines),
        "java" | "kotlin" | "scala" => extract_jvm_imports(&lines),
        "php" => extract_php_imports(&lines),
        _ => Vec::new(),
    }
}

/// 提取 JS/TS/JSX/TSX 的 `import`、`export ... from` 与 `require(...)`（支持多行花括号导入）。
fn extract_js_imports(lines: &[String]) -> Vec<ImportBinding> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let trimmed = lines[i].trim();
        if trimmed.starts_with("import ") || trimmed.starts_with("export ") {
            let mut stmt = trimmed.to_owned();
            // 多行 `import {\n  a,\n  b as c\n} from "..."` 合并成一条语句解析。
            let mut j = i;
            while !stmt.contains(" from ")
                && !stmt.ends_with(';')
                && !has_quote(&stmt)
                && j + 1 < lines.len()
                && j - i < 40
            {
                j += 1;
                stmt.push(' ');
                stmt.push_str(lines[j].trim());
            }
            i = j + 1;
            parse_js_import_stmt(&stmt, &mut out);
            continue;
        }
        if trimmed.contains("require(") {
            parse_js_require_stmt(trimmed, &mut out);
        }
        i += 1;
    }
    out
}

fn parse_js_import_stmt(stmt: &str, out: &mut Vec<ImportBinding>) {
    let Some((head, tail)) = stmt.rsplit_once(" from ") else {
        // 副作用导入：`import "./polyfill";`
        if stmt.starts_with("import ")
            && let Some(spec) = first_quoted(stmt)
        {
            out.push(ImportBinding {
                specifier: spec,
                local_name: None,
                original_name: None,
                is_namespace: false,
            });
        }
        return;
    };
    let Some(spec) = first_quoted(tail) else {
        return;
    };
    let body = head
        .strip_prefix("import ")
        .or_else(|| head.strip_prefix("export "))
        .unwrap_or(head)
        .trim();
    let body = body.strip_prefix("type ").unwrap_or(body).trim();

    if let Some(ns) = body.strip_prefix("* as ") {
        let local = ns.split_whitespace().next().unwrap_or("");
        if !local.is_empty() {
            out.push(ImportBinding {
                specifier: spec,
                local_name: Some(local.to_owned()),
                original_name: None,
                is_namespace: true,
            });
        }
        return;
    }
    if body == "*" {
        out.push(ImportBinding {
            specifier: spec,
            local_name: None,
            original_name: None,
            is_namespace: false,
        });
        return;
    }

    // 处理 `DefaultName, { a, b as c }` 或单独的 `DefaultName` 或 `{ a, b as c }`。
    let (before_brace, in_brace) = match body.split_once('{') {
        Some((before, rest)) => (
            before.trim().trim_end_matches(',').trim(),
            rest.split('}').next(),
        ),
        None => (body, None),
    };
    if !before_brace.is_empty()
        && let Some(default_name) = before_brace.split_whitespace().next()
    {
        if let Some(ns) = before_brace.strip_prefix("* as ") {
            let local = ns.trim();
            if !local.is_empty() {
                out.push(ImportBinding {
                    specifier: spec.clone(),
                    local_name: Some(local.to_owned()),
                    original_name: None,
                    is_namespace: true,
                });
            }
        } else {
            out.push(ImportBinding {
                specifier: spec.clone(),
                local_name: Some(default_name.to_owned()),
                original_name: Some(default_name.to_owned()),
                is_namespace: false,
            });
        }
    }
    if let Some(braced) = in_brace {
        for item in braced.split(',') {
            let item = item.trim();
            let item = item.strip_prefix("type ").unwrap_or(item).trim();
            if item.is_empty() {
                continue;
            }
            if let Some((orig, alias)) = item.split_once(" as ") {
                let (orig, alias) = (orig.trim(), alias.trim());
                if !orig.is_empty() && !alias.is_empty() {
                    out.push(ImportBinding {
                        specifier: spec.clone(),
                        local_name: Some(alias.to_owned()),
                        original_name: Some(orig.to_owned()),
                        is_namespace: false,
                    });
                }
            } else if is_simple_ident(item) {
                out.push(ImportBinding {
                    specifier: spec.clone(),
                    local_name: Some(item.to_owned()),
                    original_name: Some(item.to_owned()),
                    is_namespace: false,
                });
            }
        }
    }
}

fn parse_js_require_stmt(line: &str, out: &mut Vec<ImportBinding>) {
    let Some((_, after_req)) = line.split_once("require(") else {
        return;
    };
    let Some(spec) = first_quoted(after_req) else {
        return;
    };
    let Some((lhs, _)) = line.split_once('=') else {
        out.push(ImportBinding {
            specifier: spec,
            local_name: None,
            original_name: None,
            is_namespace: false,
        });
        return;
    };
    let lhs = lhs
        .trim()
        .trim_start_matches("const ")
        .trim_start_matches("let ")
        .trim_start_matches("var ")
        .trim();
    if let Some(inner) = lhs.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
        for item in inner.split(',') {
            let item = item.trim();
            if let Some((orig, alias)) = item.split_once(':') {
                let (orig, alias) = (orig.trim(), alias.trim());
                if is_simple_ident(orig) && is_simple_ident(alias) {
                    out.push(ImportBinding {
                        specifier: spec.clone(),
                        local_name: Some(alias.to_owned()),
                        original_name: Some(orig.to_owned()),
                        is_namespace: false,
                    });
                }
            } else if is_simple_ident(item) {
                out.push(ImportBinding {
                    specifier: spec.clone(),
                    local_name: Some(item.to_owned()),
                    original_name: Some(item.to_owned()),
                    is_namespace: false,
                });
            }
        }
    } else if is_simple_ident(lhs) {
        out.push(ImportBinding {
            specifier: spec,
            local_name: Some(lhs.to_owned()),
            original_name: None,
            is_namespace: true,
        });
    }
}

/// 提取 Rust `use` 与 `mod` 声明。
fn extract_rust_imports(lines: &[String]) -> Vec<ImportBinding> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let mut trimmed = lines[i].trim().to_owned();
        if let Some(rest) = strip_rust_vis(&trimmed) {
            trimmed = rest.to_owned();
        }
        if let Some(rest) = trimmed.strip_prefix("mod ") {
            let name = rest.trim().trim_end_matches(';').trim();
            if is_simple_ident(name) {
                out.push(ImportBinding {
                    specifier: format!("mod::{name}"),
                    local_name: Some(name.to_owned()),
                    original_name: None,
                    is_namespace: true,
                });
            }
            i += 1;
            continue;
        }
        if trimmed.starts_with("use ") {
            let mut stmt = trimmed;
            let mut j = i;
            while !stmt.contains(';') && j + 1 < lines.len() && j - i < 20 {
                j += 1;
                stmt.push(' ');
                stmt.push_str(lines[j].trim());
            }
            i = j + 1;
            let body = stmt
                .strip_prefix("use ")
                .unwrap_or(&stmt)
                .split(';')
                .next()
                .unwrap_or("")
                .trim();
            parse_rust_use_body(body, &mut out);
            continue;
        }
        i += 1;
    }
    out
}

fn parse_rust_use_body(body: &str, out: &mut Vec<ImportBinding>) {
    if let Some((prefix, rest)) = body.split_once('{') {
        let prefix = prefix.trim().trim_end_matches("::");
        let inner = rest.split('}').next().unwrap_or("");
        for item in inner.split(',') {
            let item = item.trim();
            if item.is_empty() || item == "self" {
                continue;
            }
            if item == "*" {
                out.push(ImportBinding {
                    specifier: prefix.to_owned(),
                    local_name: None,
                    original_name: None,
                    is_namespace: false,
                });
            } else if let Some((orig, alias)) = item.split_once(" as ") {
                let (orig, alias) = (orig.trim(), alias.trim());
                if !orig.is_empty() && is_simple_ident(alias) {
                    out.push(ImportBinding {
                        specifier: format!("{prefix}::{orig}"),
                        local_name: Some(alias.to_owned()),
                        original_name: Some(orig.rsplit("::").next().unwrap_or(orig).to_owned()),
                        is_namespace: false,
                    });
                }
            } else {
                let leaf = item.rsplit("::").next().unwrap_or(item);
                if is_simple_ident(leaf) {
                    out.push(ImportBinding {
                        specifier: format!("{prefix}::{item}"),
                        local_name: Some(leaf.to_owned()),
                        original_name: Some(leaf.to_owned()),
                        is_namespace: false,
                    });
                }
            }
        }
        return;
    }
    if let Some(prefix) = body.strip_suffix("::*") {
        out.push(ImportBinding {
            specifier: prefix.to_owned(),
            local_name: None,
            original_name: None,
            is_namespace: false,
        });
        return;
    }
    if let Some((path, alias)) = body.split_once(" as ") {
        let (path, alias) = (path.trim(), alias.trim());
        let orig = path.rsplit("::").next().unwrap_or(path);
        if !path.is_empty() && is_simple_ident(alias) {
            out.push(ImportBinding {
                specifier: path.to_owned(),
                local_name: Some(alias.to_owned()),
                original_name: Some(orig.to_owned()),
                is_namespace: false,
            });
        }
        return;
    }
    if let Some((_, leaf)) = body.rsplit_once("::")
        && is_simple_ident(leaf)
    {
        out.push(ImportBinding {
            specifier: body.to_owned(),
            local_name: Some(leaf.to_owned()),
            original_name: Some(leaf.to_owned()),
            is_namespace: false,
        });
    }
}

fn strip_rust_vis(s: &str) -> Option<&str> {
    let rest = s.strip_prefix("pub")?;
    if rest.starts_with(char::is_whitespace) {
        return Some(rest.trim_start());
    }
    if let Some(after_paren) = rest.strip_prefix('(') {
        let (_, tail) = after_paren.split_once(')')?;
        return Some(tail.trim_start());
    }
    None
}

/// 提取 Python `from ... import ...` 与 `import ...` 声明。
fn extract_python_imports(lines: &[String]) -> Vec<ImportBinding> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let trimmed = lines[i].split('#').next().unwrap_or("").trim();
        if let Some(rest) = trimmed.strip_prefix("from ") {
            let mut stmt = rest.to_owned();
            let mut j = i;
            if stmt.contains('(') {
                while !stmt.contains(')') && j + 1 < lines.len() && j - i < 30 {
                    j += 1;
                    stmt.push(' ');
                    stmt.push_str(lines[j].split('#').next().unwrap_or("").trim());
                }
            }
            i = j + 1;
            if let Some((module, imported)) = stmt.split_once(" import ") {
                let spec = module.trim();
                let imported = imported.trim().trim_matches(['(', ')']);
                for item in imported.split(',') {
                    let item = item.trim();
                    if item.is_empty() {
                        continue;
                    }
                    if item == "*" {
                        out.push(ImportBinding {
                            specifier: spec.to_owned(),
                            local_name: None,
                            original_name: None,
                            is_namespace: false,
                        });
                    } else if let Some((orig, alias)) = item.split_once(" as ") {
                        let (orig, alias) = (orig.trim(), alias.trim());
                        if is_simple_ident(orig) && is_simple_ident(alias) {
                            out.push(ImportBinding {
                                specifier: spec.to_owned(),
                                local_name: Some(alias.to_owned()),
                                original_name: Some(orig.to_owned()),
                                is_namespace: false,
                            });
                        }
                    } else if is_simple_ident(item) {
                        out.push(ImportBinding {
                            specifier: spec.to_owned(),
                            local_name: Some(item.to_owned()),
                            original_name: Some(item.to_owned()),
                            is_namespace: false,
                        });
                    }
                }
            }
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("import ") {
            for item in rest.split(',') {
                let item = item.trim();
                if let Some((spec, alias)) = item.split_once(" as ") {
                    let (spec, alias) = (spec.trim(), alias.trim());
                    if !spec.is_empty() && is_simple_ident(alias) {
                        out.push(ImportBinding {
                            specifier: spec.to_owned(),
                            local_name: Some(alias.to_owned()),
                            original_name: None,
                            is_namespace: true,
                        });
                    }
                } else if !item.is_empty() {
                    let leaf = item.rsplit('.').next().unwrap_or(item);
                    out.push(ImportBinding {
                        specifier: item.to_owned(),
                        local_name: Some(leaf.to_owned()),
                        original_name: None,
                        is_namespace: true,
                    });
                }
            }
        }
        i += 1;
    }
    out
}

/// 提取 Go 单行和分组 `import (...)`。
fn extract_go_imports(lines: &[String]) -> Vec<ImportBinding> {
    let mut out = Vec::new();
    let mut in_block = false;
    for line in lines {
        let code = line.split("//").next().unwrap_or("").trim();
        if code.starts_with("import (") || code == "import(" {
            in_block = true;
            continue;
        }
        if in_block {
            if code.starts_with(')') {
                in_block = false;
                continue;
            }
            parse_go_import_item(code, &mut out);
        } else if let Some(rest) = code.strip_prefix("import ") {
            parse_go_import_item(rest.trim(), &mut out);
        }
    }
    out
}

fn parse_go_import_item(item: &str, out: &mut Vec<ImportBinding>) {
    let Some(spec) = first_quoted(item) else {
        return;
    };
    let before = item.split(['"', '`']).next().unwrap_or("").trim();
    if before == "_" {
        return;
    }
    if before == "." {
        out.push(ImportBinding {
            specifier: spec,
            local_name: None,
            original_name: None,
            is_namespace: false,
        });
        return;
    }
    let pkg = if !before.is_empty() && is_simple_ident(before) {
        before.to_owned()
    } else {
        spec.rsplit('/').next().unwrap_or(&spec).to_owned()
    };
    out.push(ImportBinding {
        specifier: spec,
        local_name: Some(pkg),
        original_name: None,
        is_namespace: true,
    });
}

/// 提取 C/C++/Objective-C 的 `#include` / `#import`。
fn extract_c_includes(lines: &[String]) -> Vec<ImportBinding> {
    let mut out = Vec::new();
    for line in lines {
        let trimmed = line.trim();
        if !trimmed.starts_with('#') {
            continue;
        }
        let rest = trimmed[1..].trim_start();
        let after = rest
            .strip_prefix("include_next")
            .or_else(|| rest.strip_prefix("include"))
            .or_else(|| rest.strip_prefix("import"));
        let Some(after) = after.map(str::trim_start) else {
            continue;
        };
        let spec = if let Some(s) = after.strip_prefix('"').and_then(|r| r.split('"').next()) {
            s
        } else if let Some(s) = after.strip_prefix('<').and_then(|r| r.split('>').next()) {
            s
        } else {
            continue;
        };
        if !spec.is_empty() {
            out.push(ImportBinding {
                specifier: spec.to_owned(),
                local_name: None,
                original_name: None,
                is_namespace: false,
            });
        }
    }
    out
}

/// 提取 Java/Kotlin/Scala 的 `import`。
fn extract_jvm_imports(lines: &[String]) -> Vec<ImportBinding> {
    let mut out = Vec::new();
    for line in lines {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("import ") else {
            continue;
        };
        let rest = rest
            .trim()
            .strip_prefix("static ")
            .unwrap_or(rest.trim())
            .trim_end_matches(';')
            .trim();
        if let Some((path, alias)) = rest.split_once(" as ") {
            let (path, alias) = (path.trim(), alias.trim());
            let orig = path.rsplit('.').next().unwrap_or(path);
            if !path.is_empty() && is_simple_ident(alias) {
                out.push(ImportBinding {
                    specifier: path.to_owned(),
                    local_name: Some(alias.to_owned()),
                    original_name: Some(orig.to_owned()),
                    is_namespace: false,
                });
            }
        } else if let Some(prefix) = rest.strip_suffix(".*") {
            out.push(ImportBinding {
                specifier: prefix.to_owned(),
                local_name: None,
                original_name: None,
                is_namespace: false,
            });
        } else if let Some((_, leaf)) = rest.rsplit_once('.')
            && is_simple_ident(leaf)
        {
            out.push(ImportBinding {
                specifier: rest.to_owned(),
                local_name: Some(leaf.to_owned()),
                original_name: Some(leaf.to_owned()),
                is_namespace: false,
            });
        }
    }
    out
}

/// 提取 PHP 的 `use` 与 `require`/`include`。
fn extract_php_imports(lines: &[String]) -> Vec<ImportBinding> {
    let mut out = Vec::new();
    for line in lines {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("use ") {
            let rest = rest
                .trim()
                .strip_prefix("function ")
                .or_else(|| rest.trim().strip_prefix("const "))
                .unwrap_or(rest.trim())
                .trim_end_matches(';')
                .trim();
            if let Some((path, alias)) = rest.split_once(" as ") {
                let (path, alias) = (path.trim(), alias.trim());
                let orig = path.rsplit('\\').next().unwrap_or(path);
                out.push(ImportBinding {
                    specifier: path.to_owned(),
                    local_name: Some(alias.to_owned()),
                    original_name: Some(orig.to_owned()),
                    is_namespace: false,
                });
            } else if !rest.is_empty() {
                let leaf = rest.rsplit('\\').next().unwrap_or(rest);
                if is_simple_ident(leaf) {
                    out.push(ImportBinding {
                        specifier: rest.to_owned(),
                        local_name: Some(leaf.to_owned()),
                        original_name: Some(leaf.to_owned()),
                        is_namespace: false,
                    });
                }
            }
        } else if (trimmed.starts_with("require") || trimmed.starts_with("include"))
            && let Some(spec) = first_quoted(trimmed)
        {
            out.push(ImportBinding {
                specifier: spec,
                local_name: None,
                original_name: None,
                is_namespace: false,
            });
        }
    }
    out
}

/// 返回第 `line` 行 `col` 列处名字 `name` 紧邻的成员访问接收者标识符（如 `ns.foo` 中的 `ns`、`pkg::run` 中的 `pkg`）。
///
/// 与 [`super::definition::receiver_type`] 不同，这里不限制首字母大写，用于匹配小写命名空间导入。
pub fn receiver_ident(text: &Rope, line: usize, col: usize, name: &str) -> Option<String> {
    let content: Vec<char> = text.get_line(line)?.chars().collect();
    let len = name.chars().count();
    let is_name = |c: char| c.is_alphanumeric() || c == '_';
    let start = (col.saturating_sub(len)..=col.min(content.len())).find(|&at| {
        content
            .get(at..at + len)
            .is_some_and(|w| w.iter().copied().eq(name.chars()))
            && !at.checked_sub(1).is_some_and(|k| is_name(content[k]))
    })?;
    let before = &content[..start];
    let access = [".", "::", "->"].into_iter().find_map(|mark| {
        let at = before.len().checked_sub(mark.len())?;
        before[at..].iter().copied().eq(mark.chars()).then_some(at)
    })?;
    let end = match before[..access].last() {
        Some('?' | '!') => access - 1,
        _ => access,
    };
    let from = end
        - before[..end]
            .iter()
            .rev()
            .take_while(|&&c| is_name(c))
            .count();
    let ident: String = before[from..end].iter().collect();
    (!ident.is_empty()).then_some(ident)
}

/// 根据当前文件导入表，解析出针对符号 `name`（及可选成员接收者 `receiver`）的定向查找目标。
///
/// 明确匹配某条导入（含 `as` 别名与命名空间 `ns.name`）的排在前面且 `explicit = true`；
/// 通配/头文件导入（`#include`、`use a::*`）排在后面且 `explicit = false`。
#[allow(clippy::too_many_arguments)]
pub fn resolve_import_targets(
    imports: &[ImportBinding],
    name: &str,
    receiver: Option<&str>,
    from_file: &Path,
    language_id: &str,
    rules: &ProjectRules,
    index: &FileIndex,
    allow_fs_fallback: bool,
) -> Vec<ImportTarget> {
    let mut explicit = Vec::new();
    let mut wildcards = Vec::new();

    for binding in imports {
        // 1. 命名空间访问：`ns.name` / `pkg::name` / `pkg.Func`。
        if binding.is_namespace
            && let Some(recv) = receiver
            && binding.local_name.as_deref() == Some(recv)
        {
            // Go 的导入指向包目录：列出该目录下的全部 `.go` 文件。
            if language_id == "go" {
                for dir_file in resolve_go_package_files(&binding.specifier, rules, index) {
                    push_target(&mut explicit, dir_file, name, true);
                }
            }
            if let Some(resolved) = resolve_reference(
                &binding.specifier,
                from_file,
                language_id,
                rules,
                index,
                allow_fs_fallback,
            ) {
                push_target(&mut explicit, resolved.path, name, true);
            }
            continue;
        }

        // 2. 显式符号导入（含 `as` 别名还原）：`import { orig as name } from "..."`。
        if let Some(local) = binding.local_name.as_deref()
            && local == name
        {
            let lookup = binding.original_name.as_deref().unwrap_or(name);
            if let Some(resolved) = resolve_reference(
                &binding.specifier,
                from_file,
                language_id,
                rules,
                index,
                allow_fs_fallback,
            ) {
                push_target(&mut explicit, resolved.path, lookup, true);
            }
            continue;
        }

        // 3. 通配或整文件导入（`#include "a.h"`、`use crate::x::*;`）。
        if binding.local_name.is_none()
            && let Some(resolved) = resolve_reference(
                &binding.specifier,
                from_file,
                language_id,
                rules,
                index,
                allow_fs_fallback,
            )
        {
            push_target(&mut wildcards, resolved.path, name, false);
        }
    }

    explicit.extend(wildcards);
    explicit
}

/// 在 `FileIndex` 中把 Go 包路径解析为该包目录内的所有 `.go` 文件（零 `stat`）。
fn resolve_go_package_files(spec: &str, rules: &ProjectRules, index: &FileIndex) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(go_mod) = &rules.go_module
        && let Some(tail) = spec
            .strip_prefix(go_mod.as_str())
            .and_then(|s| s.strip_prefix('/'))
    {
        dirs.push(clean_relative(tail));
    }
    dirs.push(clean_relative(spec));
    for dir in dirs {
        let files: Vec<PathBuf> = index
            .files_in_dir(&dir, 64)
            .into_iter()
            .filter(|p| p.extension().is_some_and(|e| e == "go"))
            .collect();
        if !files.is_empty() {
            return files;
        }
    }
    Vec::new()
}

fn push_target(out: &mut Vec<ImportTarget>, path: PathBuf, lookup_name: &str, explicit: bool) {
    if !out
        .iter()
        .any(|t| t.path == path && t.lookup_name == lookup_name)
    {
        out.push(ImportTarget {
            path,
            lookup_name: lookup_name.to_owned(),
            explicit,
        });
    }
}

/// 返回与 `language` 同族语言的 glob 过滤串（如 `*.rs`、`*.ts,*.tsx,*.js,*.jsx`），
/// 传给 `Query::include` 让并行搜索在遍历文件阶段跳过无关语言文件；无法确定时返回空串。
pub fn related_include_glob(
    language: &'static Language,
    extra_types: Option<&FileAssociations>,
) -> String {
    // 若用户配置了自定义扩展名关联，不做扩展名过滤以免漏掉自定义后缀文件。
    if extra_types.is_some() {
        return String::new();
    }
    let mut globs: Vec<String> = Vec::new();
    for other in winc_syntax::languages() {
        if !language.is_related(other) {
            continue;
        }
        for &ext in other.extensions {
            let pattern = format!("*.{ext}");
            if !globs.contains(&pattern) {
                globs.push(pattern);
            }
        }
        for &file_name in other.file_names {
            let pattern = file_name.to_owned();
            if !globs.contains(&pattern) {
                globs.push(pattern);
            }
        }
    }
    globs.join(",")
}

fn first_quoted(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let open = bytes
        .iter()
        .position(|&b| matches!(b, b'"' | b'\'' | b'`'))?;
    let quote = bytes[open];
    let rest = &s[open + 1..];
    let close = rest.as_bytes().iter().position(|&b| b == quote)?;
    let inner = rest[..close].trim();
    (!inner.is_empty()).then(|| inner.to_owned())
}

fn has_quote(s: &str) -> bool {
    s.contains(['"', '\'', '`'])
}

fn is_simple_ident(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '$')
}
