//! 文档视图由标签、节点和进程代次共同持有，按可见范围请求不可变快照。

mod geometry;
mod input;
mod scheduler;
mod text;
mod tiles;
mod wire;

use super::*;
use crate::app::plugins::pages::{DocumentSpec, NodeKind, PluginPage};
use geometry::{Book, Port};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    mpsc,
};
use tiles::{Cache, Demand, Raster};
use wire::{Answer, Lease};

const FILE: usize = 256 << 20;
const PAGES: usize = 4096;
const SIDE: f64 = 1_000_000.;
const PIXEL: u32 = 131072;
const TILE: u32 = 512;
const INLINE: u32 = 256;
const LAYER: usize = 524288;
const TEXT: usize = 262144;
const CLUSTERS: usize = 65536;
const LINKS: usize = 4096;
const PARALLEL: u8 = 4;

fn number(n: u64) -> Json {
    Json::Number(n as f64)
}
fn string(s: &str) -> Json {
    Json::String(s.into())
}
fn includes(v: &Json, name: &str) -> bool {
    v.as_array()
        .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(name)))
}

/// 只向专用图像提供者声明其图像节点要求的批注能力。
pub(super) fn capability(images: bool) -> Json {
    let mut features = vec![string("text"), string("links")];
    if images {
        features.push(string("annotations"))
    }
    Json::object([
        ("version", number(1)),
        ("features", Json::Array(features)),
        (
            "formats",
            Json::Array(vec![string("rgbaFile"), string("rgbaBase64")]),
        ),
        (
            "limits",
            Json::object([
                ("pages", number(PAGES as u64)),
                ("pageSide", Json::Number(SIDE)),
                ("pixelSide", number(PIXEL.into())),
                ("tileSide", number(TILE.into())),
                ("inlineTileSide", number(INLINE.into())),
                ("tileRequests", number(PARALLEL.into())),
                ("layerBytes", number(LAYER as u64)),
                ("pageTextBytes", number(TEXT as u64)),
                ("pageClusters", number(CLUSTERS as u64)),
                ("pageLinks", number(LINKS as u64)),
                ("fileBytes", number(FILE as u64)),
            ]),
        ),
    ])
}

/// 校验节点并选择双方支持的传输格式。
pub(super) fn declaration(v: &Json) -> Option<DocumentSpec> {
    if v.get("version") != Some(&number(1)) || v.get("children").is_some() {
        return None;
    }
    let formats = v.get("formats")?;
    let file = includes(formats, "rgbaFile");
    if !file && !includes(formats, "rgbaBase64") {
        return None;
    }
    for list in [Some(formats), v.get("features")].into_iter().flatten() {
        if !list.as_array()?.iter().all(|v| v.as_str().is_some()) {
            return None;
        }
    }
    let has = |name| v.get("features").is_some_and(|v| includes(v, name));
    let height = match v.get("height") {
        None => None,
        h => Some(messages::integer(h, 96., 4096.)? as u16),
    };
    let parallel = match v.get("maxTileRequests") {
        None => PARALLEL,
        n => messages::integer(n, 1., messages::MAX_INTEGER)?.min(PARALLEL.into()) as u8,
    };
    Some(DocumentSpec {
        file,
        height,
        parallel,
        text: has("text"),
        links: has("links"),
    })
}

fn serial() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

struct Mount {
    plugin: Arc<str>,
    launch: u64,
    doc: DocumentId,
    id: Arc<str>,
    view: u64,
    snapshot: u64,
    spec: DocumentSpec,
    book: Option<Book>,
    failed: bool,
    retired: bool,
    alive: Arc<()>,
    port: Port,
    raster: Raster,
    visible: Vec<usize>,
    seen: bool,
    shown: bool,
    text: text::State,
}

impl Mount {
    fn matches(&self, page: &PluginPage) -> bool {
        let PageState::Ready(tree) = &page.state else {
            return false;
        };
        !self.retired
            && !page.detached()
            && page.plugin == *self.plugin
            && tree.find(&self.id).is_some_and(
                |node| matches!(node.kind,NodeKind::DocumentView(spec) if spec==self.spec),
            )
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Layout,
    Tile(Demand),
    Layer(text::Key),
}

enum Stage {
    Preparing,
    Sent,
    Decoding,
}

struct Job {
    token: u64,
    view: u64,
    plugin: Arc<str>,
    launch: u64,
    id: u64,
    kind: Kind,
    stage: Stage,
    cancelled: bool,
    lease: Option<Lease>,
    source: Option<(PathBuf, workspace::Receipt)>,
    until: Instant,
}

enum Done {
    Prepared(Lease),
    Decoded(Answer),
    Failed,
}

/// 同一窗口内的调度额度与缓存由全部可见视口共享。
pub(super) struct Views {
    mounts: Vec<Mount>,
    jobs: Vec<Job>,
    cache: Cache,
    layers: text::Layers,
    tx: mpsc::Sender<(u64, Done)>,
    rx: mpsc::Receiver<(u64, Done)>,
    work: Option<text::Work>,
    focus: Option<u64>,
    drag: Option<input::Gesture>,
}

impl std::fmt::Debug for Views {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Views")
            .field("mounts", &self.mounts.len())
            .field("jobs", &self.jobs.len())
            .finish()
    }
}

impl Views {
    /// 发布成功后立即标记已替换的节点，后续同名节点不能复用旧会话。
    pub(super) fn reconcile(&mut self, page: &PluginPage) {
        for m in self.mounts.iter_mut().filter(|m| m.doc == page.doc) {
            if !m.matches(page) {
                m.retired = true
            }
        }
    }
}

impl Default for Views {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            mounts: Vec::new(),
            jobs: Vec::new(),
            cache: Cache::default(),
            layers: Default::default(),
            tx,
            rx,
            work: None,
            focus: None,
            drag: None,
        }
    }
}

/// 一次裁剪绘制中可见的内容。
#[derive(Clone, Copy)]
pub(crate) enum Status {
    /// 正在准备快照。
    Loading,
    /// 已有布局。
    Ready,
    /// 无法显示快照。
    Failed,
}

/// 一次裁剪绘制中的纸张、图块或文字标记。
pub(crate) enum Paint<'a> {
    /// 纸张。
    Page,
    /// 不可变像素。
    Pixels(&'a winc_preview::image::Pixels),
    /// 选区、普通匹配或当前匹配。
    Mark(bool, bool),
}

impl App {
    fn views(&self) -> Option<&Views> {
        self.plugins.as_ref()?.code.views.as_deref()
    }
    fn views_mut(&mut self) -> Option<&mut Views> {
        self.plugins.as_mut()?.code.views.as_deref_mut()
    }

    /// 仅在首次可见时挂载，后续绘制只更新视口与可见需求。
    pub(crate) fn paint_document(
        &mut self,
        doc: DocumentId,
        id: &Arc<str>,
        spec: DocumentSpec,
        position: (Rect, Rect, f32),
        mut draw: impl FnMut(Rect, Paint<'_>),
    ) -> Option<(f32, f32, Status)> {
        let (area, clip, dpr) = position;
        let plugins = self.plugins.as_mut()?;
        let page = plugins.pages.get_mut(doc)?;
        let launch = plugins.code.running.get(&page.plugin)?.generation;
        let views = plugins.code.views.get_or_insert_with(Default::default);
        let at = views.mounts.iter().position(|m| {
            m.doc == doc && m.id == *id && m.launch == launch && m.spec == spec && !m.retired
        });
        let at = if let Some(i) = at {
            i
        } else {
            if views.mounts.len() >= 32 || page.detached() {
                return None;
            }
            let view = serial();
            views.mounts.push(Mount {
                plugin: Arc::from(page.plugin.as_str()),
                launch,
                doc,
                id: id.clone(),
                spec,
                view,
                snapshot: serial(),
                book: None,
                failed: false,
                retired: false,
                alive: Arc::new(()),
                port: Port::default(),
                raster: Raster::default(),
                visible: Vec::new(),
                seen: false,
                shown: false,
                text: Default::default(),
            });
            views.mounts.len() - 1
        };
        let m = &mut views.mounts[at];
        m.seen = true;
        let Some(book) = &m.book else {
            return Some((
                0.,
                0.,
                if m.failed {
                    Status::Failed
                } else {
                    Status::Loading
                },
            ));
        };
        m.port.clip = clip;
        m.port.dpr = dpr;
        m.port
            .sync(book, area, page.view.offset(id, m.port.max, false));
        let scroll = m.port.y as f32;
        let max = m.port.max;
        page.view.set_offset(id, scroll, max, false);
        m.raster(&mut views.cache, |_, r, p| {
            draw(r, p.map_or(Paint::Page, Paint::Pixels))
        });
        m.highlights(&mut views.layers, |r, a, b| draw(r, Paint::Mark(a, b)));
        Some((
            scroll,
            max,
            if m.failed {
                Status::Failed
            } else {
                Status::Ready
            },
        ))
    }
}
