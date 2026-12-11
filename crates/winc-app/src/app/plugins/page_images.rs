//! 插件页面中的图片：按内容散列缓存解码结果，在后台线程解码和按显示大小绘制，释放屏幕之外
//! 的数据，要用时从保留的字节重新解码。
//!
//! 排版只需要图片的宽高，绘制只需要显示大小的像素。图片的槽位按内容散列命名，不同插件、不同
//! 页面、不同节点中相同的图片共用一个槽位，矢量图的 `currentColor` 在解析时定下，槽位名里
//! 带着颜色。

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};

use winc_editor::DocumentId;
use winc_preview::image::{self, Picture, Pixels};
use winc_preview::svg;
use winc_typeset::ImageSlot;

use crate::app::plugins::pages::{Blob, MAX_PIXELS, MediaSource};
use crate::app::preview::images::system_glyphs;
use crate::app::{App, UserEvent};
use crate::winc::WindowProxy;

/// 每张图保留的不同显示大小的数量。
const SIZES: usize = 4;
/// 同时提交的解码和绘制任务总数。
const JOBS: usize = 4;

/// 图片的槽位名：位图只取决于内容，矢量图还取决于 `currentColor` 的颜色 `tint`。
fn slot_path(blob: &Blob, tint: [u8; 4]) -> PathBuf {
    match blob.mime == "image/svg+xml" {
        true => PathBuf::from(format!(
            "winc-page-image/{:016x}-{:08x}",
            blob.hash,
            u32::from_be_bytes(tint)
        )),
        false => PathBuf::from(format!("winc-page-image/{:016x}", blob.hash)),
    }
}

/// 一个槽位的来源：解码用的字节，以及矢量图的 `currentColor`。
#[derive(Debug, Clone)]
struct Source {
    /// 图片的字节。
    blob: Blob,
    /// 矢量图的 `currentColor`（RGBA）。
    tint: [u8; 4],
}

impl Source {
    /// 图片按内容和前景色生成的槽位名。
    fn path(&self) -> PathBuf {
        slot_path(&self.blob, self.tint)
    }
}

/// 后台任务的结果。
enum Done {
    /// 槽位、解码结果。
    Loaded(PathBuf, Result<Arc<Picture>, String>),
    /// 槽位、按显示大小（物理像素）绘制的像素。
    Drawn(PathBuf, Arc<Pixels>),
    /// 槽位、未能绘制的大小：重新解码失败。
    Undrawn(PathBuf, (u32, u32)),
}

/// 插件页面中图片的槽位和后台解码。
pub(crate) struct PageImages {
    /// 各槽位，排版引擎直接使用。
    slots: HashMap<PathBuf, ImageSlot>,
    /// 各槽位的来源，释放解码结果后据此重新解码。
    sources: HashMap<PathBuf, Source>,
    /// 槽位读取完成（成功或失败）时更换的版本号，布局据此判断图片节点是否要重排。
    revision: u64,
    /// 当前布局中需要尺寸的图片，按文档登记。
    layouts: HashMap<DocumentId, HashSet<PathBuf>>,
    docs: HashSet<DocumentId>,
    shown: HashMap<PathBuf, Vec<(u32, u32)>>,
    /// 上帧显示、刚加载或不再参与排版的图片，只有这些槽位需要核对。
    release: HashSet<PathBuf>,
    wanted: HashSet<PathBuf>,
    /// 等待解码的槽位。绘制当前可见的图片优先。
    queue: VecDeque<PathBuf>,
    /// 已交给后台的解码任务。
    loading: HashSet<PathBuf>,
    jobs: usize,
    sender: mpsc::Sender<Done>,
    receiver: mpsc::Receiver<Done>,
}

impl std::fmt::Debug for PageImages {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PageImages")
            .field("slots", &self.slots.len())
            .field("revision", &self.revision)
            .finish_non_exhaustive()
    }
}

impl Default for PageImages {
    fn default() -> Self {
        let (sender, receiver) = mpsc::channel();
        Self {
            slots: HashMap::new(),
            sources: HashMap::new(),
            revision: 0,
            layouts: HashMap::new(),
            docs: HashSet::new(),
            shown: HashMap::new(),
            release: HashSet::new(),
            wanted: HashSet::new(),
            queue: VecDeque::new(),
            loading: HashSet::new(),
            jobs: 0,
            sender,
            receiver,
        }
    }
}

/// 解码 `source` 中的图片。
fn decode(source: &Source) -> Result<Picture, String> {
    if source.blob.mime == "image/svg+xml" {
        let text = std::str::from_utf8(&source.blob.bytes).map_err(|e| e.to_string())?;
        return svg::load_tinted(text, None, Some(system_glyphs()), source.tint);
    }
    image::load_bytes_within(&source.blob.bytes, MAX_PIXELS)
}

impl PageImages {
    /// 登记排版或绘制需要的图片，按内容去重。
    fn request(&mut self, path: PathBuf, source: Source) {
        if self.slots.contains_key(&path) {
            return;
        }
        self.slots.insert(path.clone(), ImageSlot::Loading);
        self.sources.insert(path.clone(), source);
        self.queue.push_back(path);
    }

    fn start(&mut self, proxy: Option<WindowProxy>) {
        let mut visible = self
            .shown
            .keys()
            .filter(|p| matches!(self.slots.get(*p), Some(ImageSlot::Loading)))
            .cloned();
        while self.jobs < JOBS {
            let Some(path) = visible.next().or_else(|| self.queue.pop_front()) else {
                break;
            };
            if !matches!(self.slots.get(&path), Some(ImageSlot::Loading))
                || !self.loading.insert(path.clone())
            {
                continue;
            }
            let Some(source) = self.sources.get(&path).cloned() else {
                continue;
            };
            let (sender, proxy) = (self.sender.clone(), proxy.clone());
            self.jobs += 1;
            winc_editor::background::spawn(move || {
                let result = decode(&source).map(Arc::new);
                if sender.send(Done::Loaded(path, result)).is_ok()
                    && let Some(proxy) = proxy
                {
                    let _ = proxy.send_event(UserEvent::ImageReady);
                }
            });
        }
    }

    /// 请求把槽位 `path` 的图片按 `size`（物理像素）绘制：已有这个大小的像素或正在绘制时不提交。
    /// 解码结果已经释放时先从保留的字节重新解码。
    fn request_pixels(&mut self, path: &Path, size: (u32, u32), proxy: Option<WindowProxy>) {
        let sizes = self.shown.entry(path.to_owned()).or_default();
        if sizes.len() >= SIZES || sizes.contains(&size) {
            return;
        }
        sizes.push(size);
        let Some(ImageSlot::Ready {
            picture,
            pixels,
            drawing,
            ..
        }) = self.slots.get_mut(path)
        else {
            return;
        };
        if pixels.iter().any(|p| (p.width, p.height) == size) {
            return;
        }
        self.wanted.insert(path.to_owned());
        if !drawing.is_empty() || self.jobs >= JOBS {
            return;
        }
        self.jobs += 1;
        drawing.push(size);
        let picture = picture.clone();
        let source = self.sources.get(path).cloned();
        let (sender, path) = (self.sender.clone(), path.to_path_buf());
        winc_editor::background::spawn(move || {
            let picture = match (picture, source) {
                (Some(picture), _) => Ok(picture),
                (None, Some(source)) => decode(&source).map(Arc::new),
                (None, None) => Err(String::new()),
            };
            let done = match picture {
                Ok(picture) => Done::Drawn(path, Arc::new(picture.render(size.0, size.1))),
                Err(_) => Done::Undrawn(path, size),
            };
            if sender.send(done).is_ok()
                && let Some(proxy) = proxy
            {
                let _ = proxy.send_event(UserEvent::ImageReady);
            }
        });
    }

    /// 接收后台完成的结果，返回是否有变化。
    fn poll(&mut self) -> bool {
        if self.jobs == 0 {
            return false;
        }
        let mut changed = false;
        while let Ok(done) = self.receiver.try_recv() {
            self.jobs -= 1;
            changed = true;
            match done {
                Done::Loaded(path, result) => {
                    self.loading.remove(&path);
                    // 读取期间槽位已被去掉，丢弃结果。
                    if !matches!(self.slots.get(&path), Some(ImageSlot::Loading)) {
                        continue;
                    }
                    let slot = match result {
                        Ok(picture) => ImageSlot::Ready {
                            width: picture.width,
                            height: picture.height,
                            density: picture.density,
                            picture: Some(picture),
                            pixels: Vec::new(),
                            drawing: Vec::new(),
                        },
                        Err(_) => ImageSlot::Failed,
                    };
                    if self.layouts.values().any(|paths| paths.contains(&path)) {
                        self.revision += 1;
                    }
                    self.release.insert(path.clone());
                    self.slots.insert(path, slot);
                }
                Done::Drawn(path, drawn) => {
                    if let Some(ImageSlot::Ready {
                        pixels, drawing, ..
                    }) = self.slots.get_mut(&path)
                    {
                        self.release.insert(path.clone());
                        let size = (drawn.width, drawn.height);
                        drawing.retain(|&d| d != size);
                        pixels.retain(|p| (p.width, p.height) != size);
                        pixels.insert(0, drawn);
                        pixels.truncate(SIZES);
                    }
                }
                Done::Undrawn(path, size) => {
                    if let Some(ImageSlot::Ready { drawing, .. }) = self.slots.get_mut(&path) {
                        drawing.retain(|&d| d != size);
                    }
                }
            }
        }
        changed
    }

    /// 所有窗格和侧栏都绘制完后统一释放像素，避免不同页面互相清除缓存。
    fn finish(&mut self, proxy: Option<WindowProxy>) {
        self.layouts.retain(|doc, paths| {
            if self.docs.contains(doc) {
                return true;
            }
            self.release.extend(paths.drain());
            false
        });
        self.docs.clear();
        let mut removed = false;
        for path in self.release.drain() {
            let shown = self.shown.contains_key(&path);
            if !shown && !self.layouts.values().any(|paths| paths.contains(&path)) {
                self.sources.remove(&path);
                self.slots.remove(&path);
                removed = true;
                continue;
            }
            if let Some(ImageSlot::Ready {
                picture,
                pixels,
                drawing,
                ..
            }) = self.slots.get_mut(&path)
            {
                if !shown {
                    pixels.clear();
                }
                if drawing.is_empty() && !self.wanted.contains(&path) {
                    *picture = None;
                }
            }
        }
        if removed {
            self.queue.retain(|path| self.slots.contains_key(path));
        }
        self.start(proxy);
        self.release
            .extend(self.shown.drain().map(|(path, _)| path));
        self.wanted.clear();
    }
}

impl App {
    /// 解析节点的图片引用。矢量图的前景色取页面正文颜色。
    fn page_source(&self, plugin: &str, source: &MediaSource) -> Option<Source> {
        let blob = match source {
            MediaSource::Blob(blob) => blob.clone(),
            MediaSource::Key(key, svg) => self
                .page_asset(plugin, key)
                .filter(|blob| !svg || blob.mime == "image/svg+xml")?,
        };
        let c = self.palette.text;
        let tint = [c.r, c.g, c.b, c.a].map(|v| (v * 255.0).round() as u8);
        Some(Source { blob, tint })
    }

    /// 解析排版用的图片槽位名。
    pub(crate) fn page_image_path(&self, plugin: &str, source: &MediaSource) -> Option<PathBuf> {
        Some(self.page_source(plugin, source)?.path())
    }

    /// 记录本帧显示的页面，在重排或页面重新出现后更新依赖的图片。
    pub(crate) fn page_image_layout(
        &mut self,
        plugin: &str,
        layout: &crate::layout::PageLayout,
        rebuilt: bool,
    ) {
        let Some(plugins) = self.plugins.as_mut() else {
            return;
        };
        let doc = layout.doc;
        plugins.images.docs.insert(doc);
        if !rebuilt && plugins.images.layouts.contains_key(&doc) {
            return;
        }
        let mut paths = HashSet::new();
        for block in &layout.blocks {
            for (path, source) in &block.laid.images {
                if paths.insert(path.clone())
                    && self
                        .page_image_slots()
                        .is_some_and(|slots| !slots.contains_key(path))
                {
                    self.page_frame(plugin, source);
                }
            }
        }
        if let Some(plugins) = self.plugins.as_mut() {
            let images = &mut plugins.images;
            if let Some(old) = images.layouts.insert(doc, paths)
                && let Some(current) = images.layouts.get(&doc)
            {
                images
                    .release
                    .extend(old.into_iter().filter(|path| !current.contains(path)));
            }
        }
    }

    /// 按需加载图片或动画帧，返回槽位名。
    pub(crate) fn page_frame(&mut self, plugin: &str, source: &MediaSource) -> Option<PathBuf> {
        let source = self.page_source(plugin, source)?;
        let path = source.path();
        self.plugins.as_mut()?.images.request(path.clone(), source);
        Some(path)
    }

    /// 登记本帧用到的显示尺寸，缺少像素时交给后台绘制。
    pub(crate) fn request_page_pixels(&mut self, path: &Path, size: (u32, u32)) {
        if let Some(plugins) = self.plugins.as_mut() {
            plugins
                .images
                .request_pixels(path, size, self.link.proxy.clone());
        }
    }

    /// 在全部页面绘制完毕后释放不可见的图片，更新播放中的动画。
    pub(crate) fn finish_page_frame(&mut self) {
        let Some(plugins) = self.plugins.as_mut() else {
            return;
        };
        if !plugins.images.layouts.is_empty() || !plugins.images.slots.is_empty() {
            plugins.images.finish(self.link.proxy.clone());
        }
        plugins.timers.finish(&mut plugins.pages);
    }

    /// 接收后台完成的页面图片，有变化时重绘。
    pub(crate) fn poll_page_images(&mut self) {
        if let Some(plugins) = self.plugins.as_mut()
            && plugins.images.poll()
        {
            self.request_redraw();
        }
    }

    /// 页面图片的槽位。
    pub(crate) fn page_image_slots(&self) -> Option<&HashMap<PathBuf, ImageSlot>> {
        Some(&self.plugins.as_ref()?.images.slots)
    }

    /// 排版所用图片和进程图片库的版本号。
    pub(crate) fn page_images_revision(&self, plugin: &str) -> (u64, u64) {
        (
            self.plugins.as_ref().map_or(0, |p| p.images.revision),
            self.page_assets_revision(plugin),
        )
    }
}
