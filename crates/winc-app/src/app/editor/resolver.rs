//! 工作区级导航规则缓存、按需热定义 LRU 缓存与 ctags `tags` 懒加载器。
//!
//! 职责：
//! - 合并用户配置、项目 `.winc/config.json` 与自动发现的常见项目清单（`tsconfig.json`、
//!   `jsconfig.json`、`go.mod`、`Cargo.toml`、`pyproject.toml`）生成 [`ProjectRules`] 并按工作区缓存；
//! - 维护小容量 [`DefinitionCache`]，配合目录监视和文档保存按路径精准失效；
//! - 对本机工作区按需懒加载有序 `tags` 文件，供 `O(log N)` 二分查找使用；远端工作区不在界面线程访问网络。

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use winc_config::Config;
use winc_editor::cache::DefinitionCache;
use winc_editor::ctags::{self, TagEntry};
use winc_editor::resolve::{
    ProjectRules, parse_cargo_toml, parse_go_mod, parse_pyproject_toml, parse_tsconfig,
};

use super::*;

/// 懒加载本机 `tags` 文件的体积上限（32 MB），防止超大生成文件占用过多堆内存。
const MAX_TAGS_BYTES: u64 = 32 * 1024 * 1024;
/// 最多扫描的 Rust workspace 子 crate `Cargo.toml` 数。
const MAX_WORKSPACE_CARGO: usize = 64;

/// 导航解析器的状态与缓存，挂在 [`Jumps`] 上。
#[derive(Default)]
pub(crate) struct NavigationResolver {
    /// 按工作区根目录缓存的合并路径解析规则（支持 `&self` 悬停时懒加载）。
    rules: RefCell<HashMap<PathBuf, ProjectRules>>,
    /// 近期跨文件定义查询的小容量 LRU 缓存。
    pub(in crate::app) def_cache: DefinitionCache,
    /// 本机工作区根目录下 `tags` 文件的懒加载缓存（`None` 表示不存在或超过体积上限）。
    tags: RefCell<HashMap<PathBuf, Option<Vec<u8>>>>,
}

impl NavigationResolver {
    /// 清空规则缓存（配置或项目清单变更时调用）。
    pub(in crate::app) fn clear_rules(&self) {
        self.rules.borrow_mut().clear();
    }

    /// 清空全部缓存（切换工作区或目录监视触发全量重扫时调用）。
    pub(in crate::app) fn clear_all(&mut self) {
        self.rules.borrow_mut().clear();
        self.tags.borrow_mut().clear();
        self.def_cache.clear();
    }
}

impl App {
    /// 返回当前文档所属工作区（或无工作区时仅用户配置）的合并路径解析规则。
    pub(in crate::app) fn navigation_rules(&self, doc_path: Option<&Path>) -> ProjectRules {
        let root = self.navigation_root_for(doc_path);
        let Some(root) = root else {
            return ProjectRules::from_configs(
                &Default::default(),
                &[],
                &[],
                &self.config.navigation_aliases,
                &self.config.navigation_roots,
                &self.config.navigation_extensions,
            );
        };
        if let Some(cached) = self.jumps.resolver.rules.borrow().get(&root) {
            return cached.clone();
        }
        let built = self.build_navigation_rules(&root);
        // 后台 FileIndex 仍在首次冷扫描时，子 crate Cargo.toml 尚未收录完整，本次直接返回不写入缓存。
        if self.overlays.picker.index.is_ready() {
            self.jumps
                .resolver
                .rules
                .borrow_mut()
                .insert(root, built.clone());
        }
        built
    }

    /// 返回 `doc_path` 所属的工作区根目录（支持附加目录），未匹配时退回主根目录。
    pub(in crate::app) fn navigation_root_for(&self, doc_path: Option<&Path>) -> Option<PathBuf> {
        if let Some(path) = doc_path {
            for folder in self.extra_folders() {
                if path.starts_with(&folder) {
                    return Some(folder);
                }
            }
            if let Some(root) = self.editor.root()
                && path.starts_with(root)
            {
                return Some(root.to_path_buf());
            }
        }
        self.editor.root().map(Path::to_path_buf)
    }

    /// 为工作区 `root` 合并项目配置、用户配置与零配置清单自动发现规则。
    fn build_navigation_rules(&self, root: &Path) -> ProjectRules {
        let remote = winc_backend::is_remote(root);
        let project_config: Option<Config> = if remote {
            self.remote_project(root).cloned()
        } else {
            Config::load_project(root).and_then(|(cfg, _)| cfg)
        };
        let mut rules = match &project_config {
            Some(proj) => ProjectRules::from_configs(
                &proj.navigation_aliases,
                &proj.navigation_roots,
                &proj.navigation_extensions,
                &self.config.navigation_aliases,
                &self.config.navigation_roots,
                &self.config.navigation_extensions,
            ),
            None => ProjectRules::from_configs(
                &Default::default(),
                &[],
                &[],
                &self.config.navigation_aliases,
                &self.config.navigation_roots,
                &self.config.navigation_extensions,
            ),
        };
        rules.root = Some(root.to_path_buf());

        // 远端目录不在界面线程上同步读取清单文件，避免网络阻塞。
        if remote {
            return rules;
        }

        // 零配置自动发现：tsconfig.json / jsconfig.json
        for name in ["tsconfig.json", "jsconfig.json"] {
            if let Ok(text) = winc_backend::fs::read_to_string(root.join(name)) {
                rules.extend_from(parse_tsconfig(&text, ""));
            }
        }
        // go.mod
        if let Ok(text) = winc_backend::fs::read_to_string(root.join("go.mod"))
            && let Some(module) = parse_go_mod(&text)
        {
            rules.go_module = Some(module);
        }
        // pyproject.toml
        if let Ok(text) = winc_backend::fs::read_to_string(root.join("pyproject.toml")) {
            for py_root in parse_pyproject_toml(&text) {
                rules.push_root(&py_root);
            }
        }
        // Cargo.toml（根目录 + FileIndex 中已收录的子 crate Cargo.toml）
        if let Ok(text) = winc_backend::fs::read_to_string(root.join("Cargo.toml"))
            && let Some(entry) = parse_cargo_toml(&text, "")
        {
            rules.rust_crates.push(entry);
        }
        let index = &self.overlays.picker.index;
        let mut scanned = 0usize;
        for i in 0..index.len() {
            if scanned >= MAX_WORKSPACE_CARGO {
                break;
            }
            let Some(file) = index.file(i) else {
                continue;
            };
            if file.name != "Cargo.toml" || !file.path.contains('/') {
                continue;
            }
            scanned += 1;
            let Some(abs) = index.absolute(i) else {
                continue;
            };
            if let Ok(text) = winc_backend::fs::read_to_string(&abs) {
                let dir_rel = file.path.rsplit_once('/').map_or("", |(d, _)| d);
                if let Some(entry) = parse_cargo_toml(&text, dir_rel)
                    && !rules.rust_crates.iter().any(|(n, _)| n == &entry.0)
                {
                    rules.rust_crates.push(entry);
                }
            }
        }
        rules
    }

    /// 在本机工作区 `root` 的 `tags` 文件中二分查找 `name`；远端工作区或无 `tags` 文件时返回空列表。
    pub(in crate::app) fn lookup_tags(
        &self,
        root: &Path,
        name: &str,
        ignore_case: bool,
    ) -> Vec<TagEntry> {
        if winc_backend::is_remote(root) {
            return Vec::new();
        }
        let mut cache = self.jumps.resolver.tags.borrow_mut();
        let entry = cache.entry(root.to_path_buf()).or_insert_with(|| {
            let path = root.join("tags");
            let meta = winc_backend::fs::metadata(&path).ok()?;
            if !meta.is_file() || meta.len == 0 || meta.len > MAX_TAGS_BYTES {
                return None;
            }
            winc_backend::fs::read(&path).ok()
        });
        entry
            .as_deref()
            .map(|bytes| ctags::lookup(bytes, name, ignore_case))
            .unwrap_or_default()
    }

    /// 目录监视或保存文件后按变化范围精准失效导航缓存。
    pub(in crate::app) fn invalidate_navigation(&mut self, rescan: bool, paths: &[PathBuf]) {
        if rescan {
            self.jumps.resolver.clear_all();
            return;
        }
        if paths.is_empty() {
            return;
        }
        self.jumps.resolver.def_cache.invalidate_paths(paths);
        if paths.iter().any(|p| is_manifest_or_config(p)) {
            self.jumps.resolver.clear_rules();
        }
        if paths
            .iter()
            .any(|p| p.file_name().is_some_and(|n| n == "tags"))
        {
            self.jumps.resolver.tags.borrow_mut().clear();
        }
    }

    /// 用户配置或项目配置变更后失效路径规则缓存。
    pub(in crate::app) fn invalidate_navigation_rules(&self) {
        self.jumps.resolver.clear_rules();
    }
}

/// 路径是否为影响路径解析规则的配置文件或项目清单。
fn is_manifest_or_config(path: &Path) -> bool {
    if path.ends_with(".winc/config.json") {
        return true;
    }
    matches!(
        path.file_name().and_then(|n| n.to_str()),
        Some("tsconfig.json" | "jsconfig.json" | "go.mod" | "Cargo.toml" | "pyproject.toml")
    )
}
