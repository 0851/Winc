//! 与文本一起载入的文件标识不随冲突检测更新。

use super::*;

/// 从磁盘读出的内容。
pub(super) struct Loaded {
    pub(super) text: Content,
    pub(super) encoding: Encoding,
    pub(super) line_ending: LineEnding,
    pub(super) mtime: Option<Stamp>,
    pub(super) len: u64,
    pub(super) origin: Option<Arc<charset::EscapeOrigin>>,
    pub(super) source: Option<Source>,
}

/// 本机沿用文档规范路径，远端另存打开时解析出的路径。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Source {
    remote: Option<Arc<Path>>,
    inode: Option<(u64, u64)>,
}

impl Source {
    pub(super) fn opened(opened: &winc_backend::fs::Opened) -> Self {
        Self::new(opened.remote_source().map(Arc::from), &opened.metadata)
    }

    pub(super) fn new(remote: Option<Arc<Path>>, metadata: &winc_backend::fs::Metadata) -> Self {
        Self {
            remote,
            inode: metadata.unix.map(|u| (u.dev, u.ino)),
        }
    }
}

impl Document {
    /// 返回文本载入或成功写入时对应的路径及可用的设备号和文件号。
    pub fn file_source(&self) -> Option<(&Path, Option<(u64, u64)>)> {
        let source = self.source.as_ref()?;
        Some((
            source.remote.as_deref().or(self.path.as_deref())?,
            source.inode,
        ))
    }

    pub(super) fn written_source(&mut self, metadata: &winc_backend::fs::Metadata) {
        let remote = self
            .path
            .as_deref()
            .filter(|p| winc_backend::is_remote(p))
            .map(|path| {
                self.source
                    .as_ref()
                    .and_then(|s| s.remote.clone())
                    .unwrap_or_else(|| Arc::from(path))
            });
        self.source = Some(Source::new(remote, metadata));
    }
}
