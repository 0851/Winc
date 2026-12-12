//! 按页校验标量偏移和字素边界。逻辑顺序用于复制，视觉位置用于命中和高亮。

use super::*;
use std::collections::HashSet;
use unicode_segmentation::UnicodeSegmentation;

mod search;
pub(super) use search::{CopyJob, Query, Work};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Key {
    pub index: usize,
    pub start: usize,
    pub geometry: bool,
}

#[derive(Clone, PartialEq)]
pub(super) enum Link {
    Url(Arc<str>),
    Page(usize, f32, f32),
}

pub(super) struct Glyph {
    pub start: usize,
    pub end: usize,
    pub line: u64,
    pub bounds: Rect,
    pub vertical: bool,
    pub reverse: bool,
}

type Point = (usize, usize);
pub(super) type Selection = (Point, Point);

#[derive(Default)]
pub(super) struct State {
    pub selection: Option<Selection>,
    pub link: Option<(usize, usize, Link)>,
    pub partial: Option<(Key, Box<Layer>)>,
    unavailable: HashSet<usize>,
    pub copy: Option<CopyJob>,
    pub query: Option<Query>,
    pub urgent: Option<usize>,
    pub epoch: u64,
    pub search_id: u64,
}

#[derive(Default)]
pub(super) struct Layer {
    pub raw: String,
    pub offsets: Vec<u32>,
    pub glyphs: Vec<Glyph>,
    pub links: Vec<(Rect, Link)>,
    geometry: bool,
    next: Option<usize>,
    rounds: usize,
    bytes: usize,
    order: Vec<usize>,
    bottom: Vec<f32>,
}

fn offset(value: Option<&Json>) -> Option<usize> {
    messages::integer(value, 0., TEXT as f64).map(|v| v as usize)
}

fn coord(v: &Json) -> Option<f32> {
    v.as_number()
        .filter(|n| n.abs() <= SIDE * 2.)
        .map(|n| n as f32)
}

fn quad(v: &Json) -> Option<[f32; 8]> {
    let a = v.as_array()?;
    if a.len() != 8 {
        return None;
    }
    let mut q = [0.; 8];
    for (x, v) in q.iter_mut().zip(a) {
        *x = coord(v)?;
    }
    Some(q)
}

fn bounds(q: [f32; 8]) -> Option<Rect> {
    let (mut x, mut y, mut u, mut v) = (q[0], q[1], q[0], q[1]);
    for [a, b] in q.as_chunks::<2>().0 {
        x = x.min(*a);
        y = y.min(*b);
        u = u.max(*a);
        v = v.max(*b);
    }
    (x < u && y < v).then_some(Rect::new(x, y, u - x, v - y))
}

fn cluster(v: &[Json], q: [f32; 8]) -> Option<Rect> {
    match v {
        [_, points] => bounds(quad(points)?),
        [_, a, b] => {
            let (a, b) = (coord(a)?, coord(b)?);
            let (dx, dy) = (q[2] - q[0], q[3] - q[1]);
            let length = dx.hypot(dy);
            if length == 0. || a > b {
                return None;
            }
            let (x, y) = (dx / length, dy / length);
            bounds([
                q[0] + x * a,
                q[1] + y * a,
                q[0] + x * b,
                q[1] + y * b,
                q[6] + x * b,
                q[7] + y * b,
                q[6] + x * a,
                q[7] + y * a,
            ])
        }
        _ => None,
    }
}

impl Layer {
    /// 按标量偏移拼接分块，收到末块后建立空间索引。
    pub fn extend(&mut self, v: &Json, k: Key, pages: usize) -> Option<()> {
        if offset(v.get("start"))? != k.start || self.offsets.len() != k.start || self.rounds >= 256
        {
            return None;
        }
        self.rounds += 1;
        let text = v.get("text")?.as_str()?;
        if text.len() + self.raw.len() > TEXT {
            return None;
        }
        let base = self.raw.len();
        self.offsets
            .extend(text.char_indices().map(|(i, _)| (i + base) as u32));
        self.raw.push_str(text);
        let end = self.offsets.len();
        self.next = match v.get("next")? {
            Json::Null => None,
            n if end > k.start && offset(Some(n))? == end => Some(end),
            _ => return None,
        };
        self.geometry = k.geometry;
        if k.geometry {
            let mut last = k.start;
            for r in v.get("runs")?.as_array()? {
                let mut start = offset(r.get("start"))?;
                let limit = offset(r.get("end"))?;
                if start < last || limit > end || limit <= start {
                    return None;
                }
                let direction = r.get("direction")?.as_str()?;
                let vertical = matches!(direction, "ttb" | "btt");
                if !vertical && !matches!(direction, "ltr" | "rtl") {
                    return None;
                }
                let reverse = matches!(direction, "rtl" | "btt");
                let line = messages::integer(r.get("line"), 0., messages::MAX_INTEGER)?;
                messages::integer(r.get("level"), 0., 255.)?;
                let q = quad(r.get("quad")?)?;
                bounds(q)?;
                for c in r.get("clusters")?.as_array()? {
                    let a = c.as_array()?;
                    let end = offset(a.first())?;
                    if end <= start || end > limit || self.glyphs.len() >= CLUSTERS {
                        return None;
                    }
                    // 零宽字符保留逻辑偏移，不参与命中。
                    if let [_, a, b] = a
                        && coord(a)? == coord(b)?
                    {
                        start = end;
                        continue;
                    }
                    self.glyphs.push(Glyph {
                        start,
                        end,
                        line,
                        bounds: cluster(a, q)?,
                        vertical,
                        reverse,
                    });
                    start = end;
                }
                if start != limit {
                    return None;
                }
                last = limit;
            }
            for l in v.get("links").map_or(Some(&[][..]), Json::as_array)? {
                let (a, b) = (offset(l.get("start"))?, offset(l.get("end"))?);
                if a < k.start || a > b || b > end || self.links.len() >= LINKS {
                    return None;
                }
                let rect = bounds(quad(l.get("quad")?)?)?;
                let t = l.get("target")?;
                let link = match t.get("kind")?.as_str()? {
                    "url" => {
                        let s = t.get("url")?.as_str()?;
                        if s.chars().count() > 2048
                            || s.chars().any(char::is_control)
                            || !crate::system::openable_url(s)
                        {
                            continue;
                        }
                        self.bytes += s.len() + 32;
                        Link::Url(Arc::from(s))
                    }
                    "page" => Link::Page(
                        messages::integer(t.get("index"), 0., pages.checked_sub(1)? as f64)?
                            as usize,
                        coord(t.get("x")?)?,
                        coord(t.get("y")?)?,
                    ),
                    _ => continue,
                };
                self.links.push((rect, link));
            }
        }
        if self.cost() > 16 << 20 {
            return None;
        }
        if self.next.is_none() {
            self.offsets.push(self.raw.len() as u32);
            let mut breaks = vec![false; self.raw.len() + 1];
            for (i, _) in self.raw.grapheme_indices(true) {
                breaks[i] = true
            }
            breaks[self.raw.len()] = true;
            for g in &self.glyphs {
                if !breaks[self.byte(g.start)?] || !breaks[self.byte(g.end)?] {
                    return None;
                }
            }
            self.order = (0..self.glyphs.len()).collect();
            self.order.sort_unstable_by(|&a, &b| {
                self.glyphs[a].bounds.y.total_cmp(&self.glyphs[b].bounds.y)
            });
            let mut bottom = f32::NEG_INFINITY;
            for &i in &self.order {
                bottom = bottom.max(self.glyphs[i].bounds.bottom());
                self.bottom.push(bottom);
            }
            if self.cost() > 16 << 20 {
                return None;
            }
        }
        Some(())
    }

    fn cost(&self) -> usize {
        self.bytes
            + self.raw.capacity()
            + self.offsets.capacity() * 4
            + self.glyphs.capacity() * size_of::<Glyph>()
            + self.links.capacity() * size_of::<(Rect, Link)>()
            + self.order.capacity() * size_of::<usize>()
            + self.bottom.capacity() * 4
            + 256
    }

    /// 将逻辑标量偏移转换为字节偏移。
    pub fn byte(&self, n: usize) -> Option<usize> {
        Some(*self.offsets.get(n)? as usize)
    }
    /// 返回当前页的标量总数。
    pub fn count(&self) -> usize {
        self.offsets.len().saturating_sub(1)
    }

    /// 截取跨页选区落在当前页内的部分。
    pub fn slice(&self, index: usize, (a, b): Selection) -> Option<&str> {
        let start = if index == a.0 { a.1 } else { 0 };
        let end = if index == b.0 && b.1 != usize::MAX {
            b.1
        } else {
            self.count()
        };
        self.raw.get(self.byte(start)?..self.byte(end)?)
    }

    fn visible(&self, top: f32, bottom: f32) -> impl Iterator<Item = &Glyph> {
        let start = self.bottom.partition_point(|&y| y < top);
        self.order[start..]
            .iter()
            .take(8192)
            .map(|&i| &self.glyphs[i])
            .take_while(move |g| g.bounds.y <= bottom)
    }

    /// 在纵向索引附近有界搜索距离最近的字形。
    pub fn nearest(&self, x: f32, y: f32) -> Option<&Glyph> {
        let distance = |g: &Glyph| {
            let r = g.bounds;
            let dx = x - x.clamp(r.x, r.right());
            let dy = y - y.clamp(r.y, r.bottom());
            if g.vertical {
                dx.abs() * 4. + dy.abs()
            } else {
                dy.abs() * 4. + dx.abs()
            }
        };
        let at = self.order.partition_point(|&i| self.glyphs[i].bounds.y < y);
        self.order[at.saturating_sub(2048)..]
            .iter()
            .take(4096)
            .map(|&i| &self.glyphs[i])
            .min_by(|a, b| distance(a).total_cmp(&distance(b)))
    }
}

#[derive(Default)]
pub(super) struct Layers {
    items: HashMap<(u64, usize), (u64, Arc<Layer>)>,
    bytes: usize,
}

impl Layers {
    /// 按快照和页号查找已经完成的文字层。
    pub fn get(&self, m: &Mount, index: usize) -> Option<&Arc<Layer>> {
        self.items.get(&(m.snapshot, index)).map(|(_, layer)| layer)
    }
    /// 清除指定快照占用的文字缓存。
    pub fn forget(&mut self, snapshot: u64) {
        self.items.retain(|&(s, _), (_, l)| {
            if s == snapshot {
                self.bytes -= l.cost();
                false
            } else {
                true
            }
        })
    }
    fn insert(&mut self, snapshot: u64, i: usize, l: Box<Layer>) {
        if let Some((_, old)) = self.items.remove(&(snapshot, i)) {
            self.bytes -= old.cost()
        }
        while self.items.len() >= 128 || self.bytes + l.cost() > 16 << 20 {
            let Some((&key, _)) = self.items.iter().min_by_key(|(_, e)| e.0) else {
                return;
            };
            if let Some((_, old)) = self.items.remove(&key) {
                self.bytes -= old.cost()
            }
        }
        self.bytes += l.cost();
        self.items.insert((snapshot, i), (serial(), Arc::from(l)));
    }
}

impl Mount {
    /// 按阅读顺序返回非空选区。
    pub fn range(&self) -> Option<Selection> {
        self.text
            .selection
            .and_then(|(a, b)| (a != b).then_some((a.min(b), a.max(b))))
    }

    /// 优先补全分块与可见几何，再获取后台操作需要的正文。
    pub fn layer_need(&self, layers: &Layers) -> Option<Key> {
        let book = self.book.as_ref()?;
        if !book.text && !book.links {
            return None;
        }
        if let Some((k, _)) = &self.text.partial {
            return Some(*k);
        }
        let want = |i, geometry| {
            !self.text.unavailable.contains(&i)
                && layers.get(self, i).is_none_or(|l| geometry && !l.geometry)
        };
        let geometry = self
            .text
            .urgent
            .into_iter()
            .chain(self.visible.iter().copied())
            .find(|&i| want(i, true));
        if let Some(index) = geometry {
            return Some(Key {
                index,
                start: 0,
                geometry: true,
            });
        }
        let index = self
            .text
            .copy
            .as_ref()
            .map(|c| c.index)
            .into_iter()
            .chain(self.text.query.as_ref().and_then(Query::needed))
            .find(|&i| want(i, false))?;
        Some(Key {
            index,
            start: 0,
            geometry: false,
        })
    }

    /// 保留尚未完成的页，仅在收到末块后发布。
    pub fn accept(&mut self, layer: Box<Layer>, k: Key, layers: &mut Layers) {
        if k.geometry && layer.next.is_none() && self.text.urgent == Some(k.index) {
            self.text.urgent = None
        }
        if let Some(start) = layer.next {
            self.text.partial = Some((Key { start, ..k }, layer));
        } else {
            self.text.epoch = serial();
            layers.insert(self.snapshot, k.index, layer);
        }
    }

    /// 记录无法读取的页面，避免反复请求。
    pub fn unavailable(&mut self, k: Key, app: &mut App) {
        if self.text.unavailable.is_empty() {
            app.notify(NoticeKind::Error, t!("plugin-view-text"))
        }
        self.text.unavailable.insert(k.index);
        self.text.partial = None;
    }

    /// 仅标记可见区域内的选区和查找结果。
    pub fn highlights(&self, layers: &mut Layers, mut mark: impl FnMut(Rect, bool, bool)) {
        let Some(book) = &self.book else { return };
        let scale = self.port.scale as f32;
        let mut budget = 2048;
        for &i in &self.visible {
            let Some((used, l)) = layers.items.get_mut(&(self.snapshot, i)) else {
                continue;
            };
            *used = serial();
            let range = self.range();
            let page = self.port.rect(book, i);
            if let Some((index, n, link)) = &self.text.link
                && *index == i
                && let Some((r, target)) = l.links.get(*n)
                && target == link
            {
                mark(
                    Rect::new(
                        page.x + r.x * scale,
                        page.y + r.y * scale,
                        r.w * scale,
                        r.h * scale,
                    ),
                    false,
                    true,
                );
            }
            if range.is_none() && self.text.query.is_none() {
                continue;
            }
            for g in l.visible(
                (self.port.clip.y - page.y) / scale,
                (self.port.clip.bottom() - page.y) / scale,
            ) {
                let selected = range.is_some_and(|(a, b)| a < (i, g.end) && (i, g.start) < b);
                let found = self.text.query.as_ref().and_then(|q| q.hit(i, g));
                if selected || found.is_some() {
                    let r = g.bounds;
                    mark(
                        Rect::new(
                            page.x + r.x * scale,
                            page.y + r.y * scale,
                            r.w * scale,
                            r.h * scale,
                        ),
                        selected,
                        found == Some(true),
                    );
                    budget -= 1;
                    if budget == 0 {
                        return;
                    }
                }
            }
        }
    }
}
