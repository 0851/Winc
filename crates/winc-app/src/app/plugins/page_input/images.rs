//! 页面输入框和容器接收的图片与文件：粘贴的图片、放到页面上的文件。

use std::path::{Path, PathBuf};

use super::super::code::user_files::{self, MAX_PASTED};
use super::super::pages::MAX_IMAGE;
use super::*;

/// 剪贴板中的位图换成 PNG 之前允许的像素数，更大的图片不编码，免得卡住界面。
const MAX_PASTED_PIXELS: usize = 8_000_000;

/// 剪贴板中可以交给插件的图片。
enum Clip {
    /// 没有可用的图片。
    None,
    /// 各图片的类型和内容。
    Images(Vec<(&'static str, Vec<u8>)>),
    /// 有图片，但超过 [`MAX_IMAGE`] 字节。
    TooLarge,
}

/// 按文件头判断图片类型，只认 PNG 和 JPEG。
fn sniff(head: &[u8]) -> Option<&'static str> {
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if head.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else {
        None
    }
}

/// 读取图片文件 `path`，不是 PNG 或 JPEG 时为 `None`，超过上限时为 `Err`。
fn read_image(path: &Path) -> Option<Result<(&'static str, Vec<u8>), ()>> {
    let (head, _) = winc_backend::fs::read_range(path, 0, 16).ok()?;
    let mime = sniff(&head)?;
    let meta = winc_backend::fs::metadata(path).ok()?;
    if meta.len > MAX_IMAGE as u64 {
        return Some(Err(()));
    }
    let bytes = winc_backend::fs::read(path).ok()?;
    Some(Ok((mime, bytes)))
}

impl App {
    /// 剪贴板中的图片文件，没有图片文件时是剪贴板里的图片。
    fn clipboard_images(&mut self) -> Clip {
        let mut images = Vec::new();
        let mut large = false;
        let files = user_files::usable(&self.clipboard.files());
        for path in files.iter().take(MAX_PASTED) {
            match read_image(path) {
                Some(Ok(image)) => images.push(image),
                Some(Err(())) => large = true,
                None => {}
            }
        }
        if !images.is_empty() {
            return Clip::Images(images);
        }
        if large {
            return Clip::TooLarge;
        }
        if !self.clipboard.has_image() {
            return Clip::None;
        }
        let Some(image) = self.clipboard.image() else {
            return Clip::None;
        };
        if let crate::app::editor::clipboard::ClipImage::Rgba { width, height, .. } = &image
            && width.saturating_mul(*height) > MAX_PASTED_PIXELS
        {
            return Clip::TooLarge;
        }
        match image.into_png() {
            Some(png) if png.len() <= MAX_IMAGE => Clip::Images(vec![("image/png", png)]),
            Some(_) => Clip::TooLarge,
            None => Clip::None,
        }
    }

    /// 焦点输入框声明接收图片时，把剪贴板中的图片发给插件而不插入文字，返回是否已处理。
    ///
    /// 剪贴板里没有图片、或输入框没有声明时返回 `false`，由调用方照常粘贴文字。图片超过
    /// [`MAX_IMAGE`] 字节时提示并丢弃，同样算已处理。
    pub(in crate::app) fn paste_page_images(&mut self) -> bool {
        let Some(doc) = self.keyboard_page() else {
            return false;
        };
        let Some(page) = self.plugin_page(doc) else {
            return false;
        };
        let (true, Some(id)) = (page.accepts_images(), page.focus.clone()) else {
            return false;
        };
        match self.clipboard_images() {
            Clip::None => false,
            Clip::TooLarge => {
                self.notify(NoticeKind::Warning, t!("plugin-page-image-too-large"));
                true
            }
            Clip::Images(images) => {
                for (mime, data) in images {
                    let event = PageEvent::Paste {
                        id: id.clone(),
                        mime,
                        data: Arc::new(data),
                    };
                    self.send_page_event(doc, event);
                }
                true
            }
        }
    }

    /// 窗口坐标 (`x`, `y`) 处接收放下的文件的输入框或容器，返回页面和节点标识。
    pub(in crate::app) fn page_drop_at(&self, x: f32, y: f32) -> Option<(DocumentId, Arc<str>)> {
        (self.hits.page_drops.iter())
            .find(|drop| drop.rect.contains(x, y) && drop.stamp == self.page_hit_stamp(drop.doc))
            .map(|drop| (drop.doc, Arc::clone(&drop.id)))
    }

    /// 页面 `doc` 的节点 `id` 本帧的可见范围。
    pub(crate) fn page_drop_rect(&self, doc: DocumentId, id: &str) -> Option<Rect> {
        (self.hits.page_drops.iter())
            .find(|drop| drop.doc == doc && *drop.id == *id)
            .map(|drop| drop.rect)
    }

    /// 记下放到页面 `doc` 的节点 `id` 上的文件 `path`，同一次放下的各文件在
    /// [`Self::flush_page_drop`] 时一起发出。
    pub(in crate::app) fn queue_page_drop(&mut self, doc: DocumentId, id: Arc<str>, path: &Path) {
        let Some(plugins) = self.plugins.as_mut() else {
            return;
        };
        match &mut plugins.pages.drops {
            Some((queued, to, paths)) if *queued == doc && *to == id => paths.push(path.to_owned()),
            slot => {
                let old = slot.replace((doc, id, vec![path.to_owned()]));
                if let Some((doc, id, paths)) = old {
                    self.send_page_drop(doc, &id, paths);
                }
            }
        }
    }

    /// 发出尚未发出的放下的文件。
    pub(in crate::app) fn flush_page_drop(&mut self) {
        let drops = self.plugins.as_mut().and_then(|p| p.pages.drops.take());
        if let Some((doc, id, paths)) = drops {
            self.send_page_drop(doc, &id, paths);
        }
    }

    /// 把放到页面 `doc` 的节点 `id` 上的 `paths` 发给插件，其中不是本机普通文件的项略去。
    pub(in crate::app) fn send_page_drop(
        &mut self,
        doc: DocumentId,
        id: &str,
        paths: Vec<PathBuf>,
    ) {
        let paths = user_files::usable(&paths);
        if paths.is_empty() || !self.page_visible(doc) {
            return;
        }
        let event = PageEvent::Drop {
            id: id.to_owned(),
            paths,
        };
        self.send_page_event(doc, event);
    }
}
