//! 转到相关文件：切换到当前文件所在目录中主名相同的文件。
//!
//! 主名是文件名中第一个 `.` 之前的部分，开头的 `.` 不计。同目录中主名相同的文件（含当前文件）
//! 按文件名排序，打开当前文件的下一个，到末尾后回到第一个。目录在后台读取，远端主机上的目录
//! 同样适用。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use winc_editor::file_name;
use winc_i18n::t;

use super::*;

/// 后台找到的下一个相关文件，没有时为 `None`，等界面线程取走（[`App::poll_related_file`]）。
pub(crate) type Related = Arc<Mutex<Vec<Option<PathBuf>>>>;

/// 返回 `name` 的主名：第一个 `.` 之前的部分，开头的 `.` 不计。
fn base_name(name: &str) -> &str {
    let start = usize::from(name.starts_with('.'));
    name[start..]
        .find('.')
        .map_or(name, |at| &name[..start + at])
}

/// 返回 `current` 所在目录 `dir` 中，按文件名排序的相关文件里排在 `current` 之后的一个；到末尾
/// 后回到第一个。没有其他相关文件时返回 `None`。
fn next_related(dir: &Path, current: &Path) -> Option<PathBuf> {
    let name = file_name(current)?;
    let base = base_name(&name);
    let mut related: Vec<(String, PathBuf)> = winc_backend::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            let name = file_name(&path)?.into_owned();
            let file = base_name(&name) == base
                && !entry.kind.is_dir()
                && !(entry.kind.is_symlink() && winc_backend::fs::is_dir(&path));
            file.then_some((name, path))
        })
        .collect();
    related.sort();
    let at = related.iter().position(|(_, path)| path == current)?;
    let (_, next) = &related[(at + 1) % related.len()];
    (next != current).then(|| next.clone())
}

impl App {
    /// 当前活动文档是否有文件路径。
    pub(in crate::app) fn go_to_related_file_available(&self) -> bool {
        self.editor.active().is_some_and(|doc| doc.path.is_some())
    }

    /// 在后台找出当前文件的下一个相关文件，找到后打开，没有时给出提示。
    pub(in crate::app) fn go_to_related_file(&mut self) {
        let Some(path) = self.editor.active().and_then(|doc| doc.path.clone()) else {
            return;
        };
        let Some(dir) = path.parent().map(Path::to_path_buf) else {
            return;
        };
        let found = Arc::clone(&self.disk.related);
        let remote = winc_backend::is_remote(&dir);
        let job = move || {
            let target = next_related(&dir, &path);
            found
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(target);
        };
        // 远端的目录要等待网络，不占线程池中的线程。
        match remote {
            true => self.spawn_blocking_then(UserEvent::RelatedFound, job),
            false => self.spawn_then(UserEvent::RelatedFound, job),
        }
    }

    /// 收下后台找到的相关文件：打开它，没有时提示。
    pub(in crate::app) fn poll_related_file(&mut self) {
        let found = std::mem::take(
            &mut *(self.disk.related)
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        for target in found {
            match target {
                Some(target) => self.open_path(&target),
                None => self.flash(t!("editor-related-file-not-found")),
            }
        }
    }
}
