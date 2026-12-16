//! 用户亲手交给插件的文件：放到页面上的文件和文件选择对话框选中的文件。
//!
//! 这些文件不受清单中文件权限范围的限制，但进程只能读取其中确切的路径，不能写入，也不能读取
//! 同一目录下的其他文件。授权随进程结束而失效。

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use super::*;

/// 一次放下或一次选择最多交给插件的文件数。
pub(in crate::app::plugins) const MAX_PATHS: usize = 32;
/// 一个进程同时持有读取授权的文件数，超过时放弃最早的。
pub(super) const MAX_GRANTED: usize = 256;
/// 一次粘贴最多交给插件的图片文件数。
pub(in crate::app::plugins) const MAX_PASTED: usize = 8;

/// 进程可以读取的用户文件。
#[derive(Debug, Default)]
pub(super) struct UserFiles {
    paths: VecDeque<PathBuf>,
}

impl UserFiles {
    /// 授权读取 `paths`，已授权的路径不重复登记。
    pub(super) fn grant(&mut self, paths: &[PathBuf]) {
        for path in paths {
            if !self.paths.contains(path) {
                self.paths.push_back(path.clone());
            }
        }
        while self.paths.len() > MAX_GRANTED {
            self.paths.pop_front();
        }
    }

    /// `path` 是否是授权过的某个文件，只比较完整路径。
    pub(super) fn allows(&self, path: &Path) -> bool {
        self.paths.iter().any(|granted| granted == path)
    }
}

/// 在 `paths` 中保留本机的、路径为有效文字的普通文件，至多 [`MAX_PATHS`] 个。
pub(in crate::app::plugins) fn usable(paths: &[PathBuf]) -> Vec<PathBuf> {
    paths
        .iter()
        .filter(|path| {
            path.is_absolute()
                && path.to_str().is_some_and(|text| !text.contains('\0'))
                && !winc_backend::is_remote(path)
                && winc_backend::fs::is_file(path)
        })
        .take(MAX_PATHS)
        .cloned()
        .collect()
}

impl App {
    /// 授权插件 `plugin` 读取 `paths`，返回这些路径的文字，供发给插件。进程不在运行时不授权。
    pub(in crate::app::plugins) fn code_grant_files(
        &mut self,
        plugin: &str,
        paths: &[PathBuf],
    ) -> Vec<String> {
        let Some(process) = (self.plugins.as_mut()).and_then(|p| p.code.running.get_mut(plugin))
        else {
            return Vec::new();
        };
        process.files.grant(paths);
        paths
            .iter()
            .filter_map(|path| path.to_str().map(str::to_owned))
            .collect()
    }

    /// 插件 `plugin` 是否被用户授权读取 `path`。
    pub(super) fn code_user_file(&self, plugin: &str, path: &Path) -> bool {
        (self.plugins.as_ref())
            .and_then(|p| p.code.running.get(plugin))
            .is_some_and(|process| process.files.allows(path))
    }
}
