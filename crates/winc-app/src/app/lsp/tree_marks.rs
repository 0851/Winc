//! 文件树中的 LSP 错误标记：汇总含错误（`Severity::Error`）的文件路径并向上冒泡到各级父目录。
//!
//! 参照 `git/tree_marks.rs` 的做法，按 `(Hub 诊断版本, 本窗口诊断版本)` 惰性缓存，绘制文件树时
//! 逐行 O(1) 查询，没有运行中的 LSP 或诊断未变化时不重新汇总。

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use winc_lsp::Severity;

use crate::app::App;

/// 缓存的文件树错误路径集合（含文件及冒泡到的父目录）。
#[derive(Default)]
pub(super) struct TreeMarks {
    /// 换算时的（共享 Hub 诊断版本，本窗口诊断版本）。
    built_for: RefCell<Option<(u64, u64)>>,
    errors: RefCell<HashSet<PathBuf>>,
}

impl App {
    /// 返回文件树中 `path`（文件或其后代目录）是否包含 LSP 错误。
    pub(crate) fn tree_has_error(&self, path: &Path) -> bool {
        let hub_rev = self.lsp_hub().borrow().diagnostics_revision();
        let local_rev = self.lsp.diagnostics_revision;
        let cache = &self.lsp.tree_marks;
        if hub_rev == 0 && local_rev == 0 {
            if !cache.errors.borrow().is_empty() {
                cache.errors.borrow_mut().clear();
                *cache.built_for.borrow_mut() = Some((0, 0));
            }
            return false;
        }
        let fresh = cache
            .built_for
            .borrow()
            .is_some_and(|key| key == (hub_rev, local_rev));
        if !fresh {
            let built = self.build_tree_errors();
            *cache.errors.borrow_mut() = built;
            *cache.built_for.borrow_mut() = Some((hub_rev, local_rev));
        }
        cache.errors.borrow().contains(path)
    }

    /// 汇总当前窗口所有运行中 LSP 服务器的错误文件（含已打开文档与未打开的后台诊断文件），
    /// 并向上冒泡到父目录。
    fn build_tree_errors(&self) -> HashSet<PathBuf> {
        let mut files = HashSet::new();
        let mut listed = HashSet::new();
        let hub = self.lsp_hub();
        let hub = hub.borrow();
        let owner = self.lsp_owner();

        for (key, server) in hub.servers() {
            if server.caps.is_none() || server.stopping || !hub.uses(key, owner) {
                continue;
            }
            let documents = self.lsp.sessions.get(key).map(|s| &s.documents);
            for diagnostics in server.diagnostics.values() {
                if hub
                    .owner(key, &diagnostics.uri)
                    .is_some_and(|(o, _)| o != owner)
                {
                    continue;
                }
                let open = (documents.into_iter().flatten())
                    .find(|(_, sent)| sent.uri == diagnostics.uri)
                    .and_then(|(&id, _)| self.editor.document(id))
                    .filter(|doc| doc.lsp_attached());
                if let Some((doc, path)) = open.and_then(|doc| Some((doc, doc.path.clone()?))) {
                    if !listed.insert(doc.id) {
                        continue;
                    }
                    if has_error(doc.lsp_diagnostics(0..usize::MAX).map(|(_, d)| d)) {
                        files.insert(path);
                    }
                } else if has_error(diagnostics.items.iter())
                    && let Some(path) = winc_editor::shell::lsp_path(&key.root, &diagnostics.uri)
                {
                    files.insert(path);
                }
            }
        }
        drop(hub);

        // 也纳入已打开且带有 LSP 诊断但尚未同步进 `server.diagnostics` 的文档。
        for doc in self.editor.documents.iter().filter(|d| d.lsp_attached()) {
            let Some(path) = &doc.path else { continue };
            if !listed.insert(doc.id) {
                continue;
            }
            if has_error(doc.lsp_diagnostics(0..usize::MAX).map(|(_, d)| d)) {
                files.insert(path.clone());
            }
        }

        let roots: Vec<&Path> = self
            .editor
            .workspace
            .as_ref()
            .map(|ws| ws.folders().collect())
            .unwrap_or_default();
        bubble_errors(files, &roots)
    }
}

fn has_error<'a>(mut items: impl Iterator<Item = &'a winc_lsp::Diagnostic>) -> bool {
    items.any(|item| item.severity == Some(Severity::Error))
}

/// 将含错误的文件路径向上冒泡到各级父目录，最多到对应的工作区根目录（含）。
fn bubble_errors(files: HashSet<PathBuf>, roots: &[&Path]) -> HashSet<PathBuf> {
    let mut marks = HashSet::with_capacity(files.len() * 2);
    for path in files {
        let stop = roots.iter().copied().find(|root| path.starts_with(root));
        for ancestor in path.ancestors().skip(1) {
            if let Some(root) = stop
                && !ancestor.starts_with(root)
            {
                break;
            }
            marks.insert(ancestor.to_path_buf());
            if stop == Some(ancestor) {
                break;
            }
        }
        marks.insert(path);
    }
    marks
}
