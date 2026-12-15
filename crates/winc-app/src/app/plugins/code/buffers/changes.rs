//! 插件写入过的文件的基线：首次写入前的文字，或文件原本不存在。

use std::path::{Path, PathBuf};

/// 同时记录的文件数的上限。
pub(super) const MAX_FILES: usize = 1024;
/// 各基线的文字合计的字节数上限（128 MiB）。
pub(super) const MAX_BYTES: usize = 128 << 20;

/// 一个文件的基线。
#[derive(Debug)]
pub(super) struct Baseline {
    /// 文档路径。
    pub(super) path: PathBuf,
    /// 首次写入前的文字，文件原本不存在时为 `None`。
    pub(super) text: Option<String>,
}

/// 一个插件在本窗口中写入过、尚未保留或撤销的文件，按首次写入的先后排列。
#[derive(Debug, Default)]
pub(in crate::app::plugins::code) struct Changes {
    /// 记录基线时的工作区目录，工作区换掉之后记录作废。
    root: PathBuf,
    files: Vec<Baseline>,
    bytes: usize,
}

impl Changes {
    /// 记录属于工作区 `root`：与此前不同时先清空。
    pub(super) fn within(&mut self, root: &Path) -> &mut Self {
        if self.root != root {
            *self = Self {
                root: root.to_owned(),
                ..Self::default()
            };
        }
        self
    }

    /// 文件 `path` 的基线。
    pub(super) fn get(&self, path: &Path) -> Option<&Baseline> {
        self.files.iter().find(|baseline| baseline.path == path)
    }

    /// 全部基线。
    pub(super) fn all(&self) -> &[Baseline] {
        &self.files
    }

    /// 能否再记录一个文字为 `size` 字节的基线。
    pub(super) fn fits(&self, size: usize) -> bool {
        self.files.len() < MAX_FILES && self.bytes + size <= MAX_BYTES
    }

    /// 记录文件 `path` 的基线，已有时保留原来的。
    pub(super) fn record(&mut self, path: &Path, text: Option<String>) {
        if self.get(path).is_some() {
            return;
        }
        self.bytes += text.as_ref().map_or(0, String::len);
        self.files.push(Baseline {
            path: path.to_owned(),
            text,
        });
    }

    /// 去掉 `paths` 中各文件的基线，`paths` 为 `None` 时去掉全部。
    pub(super) fn forget(&mut self, paths: Option<&[PathBuf]>) {
        self.files
            .retain(|baseline| paths.is_some_and(|paths| !paths.contains(&baseline.path)));
        self.bytes = (self.files.iter())
            .map(|b| b.text.as_ref().map_or(0, String::len))
            .sum();
    }
}
