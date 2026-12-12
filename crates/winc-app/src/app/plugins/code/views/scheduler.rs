//! 每个请求在发送前占用额度，取消后直至应答或进程退出才归还。

use super::*;
use crate::app::UserEvent;
use crate::winc::WindowProxy;

impl Drop for Job {
    fn drop(&mut self) {
        if let Some(lease) = self.lease.take() {
            winc_editor::background::spawn(move || drop(lease));
        }
    }
}

impl Job {
    fn current(&self, app: &App) -> bool {
        app.plugins
            .as_ref()
            .and_then(|p| p.code.running.get(&*self.plugin))
            .is_some_and(|p| p.generation == self.launch && p.running())
    }

    fn send(&mut self, app: &mut App, m: &Mount) -> bool {
        let Some(page) = app.plugin_page(m.doc) else {
            return false;
        };
        if !m.matches(page)
            || self
                .source
                .as_ref()
                .is_some_and(|(path, b)| !b.valid() || page.file.as_ref() != Some(path))
        {
            return false;
        }
        let Some(body) = self.request(m, page) else {
            return false;
        };
        self.stage = Stage::Sent;
        app.plugins
            .as_mut()
            .and_then(|p| p.code.running.get_mut(&*self.plugin))
            .is_some_and(|p| p.generation == self.launch && p.send(body, Instant::now()))
    }

    fn cancel(&mut self, app: &mut App) {
        if !self.cancelled && matches!(self.stage, Stage::Sent) && self.current(app) {
            app.code_send(
                &self.plugin,
                "$/cancelRequest",
                Json::object([("id", number(self.id))]),
            );
        }
        self.cancelled = true;
    }
}

impl Mount {
    fn reject(&mut self, app: &mut App, kind: Kind, now: Instant) {
        match kind {
            Kind::Layout => self.failed = true,
            Kind::Layer(k) => self.unavailable(k, app),
            Kind::Tile(d) => self.raster.reject(d.tile, now),
        }
        app.request_redraw();
    }
}

impl Views {
    fn worker(
        &self,
        proxy: Option<WindowProxy>,
        token: u64,
        task: impl FnOnce() -> Option<Done> + Send + 'static,
    ) {
        let tx = self.tx.clone();
        winc_editor::background::spawn(move || {
            let result = task().unwrap_or(Done::Failed);
            if tx.send((token, result)).is_ok()
                && let Some(proxy) = proxy
            {
                let _ = proxy.send_event(UserEvent::ImageReady);
            }
        });
    }

    fn remove(&mut self, app: &mut App, at: usize) {
        let m = self.mounts.swap_remove(at);
        for j in self.jobs.iter_mut().filter(|j| j.view == m.view) {
            j.cancel(app)
        }
        if app
            .plugins
            .as_ref()
            .and_then(|p| p.code.running.get(&*m.plugin))
            .is_some_and(|p| p.generation == m.launch && p.running())
        {
            app.code_send(
                &m.plugin,
                "winc/releaseView",
                Json::object([("view", number(m.view))]),
            );
        }
        self.cache.forget(m.snapshot);
        self.layers.forget(m.snapshot);
        if self.focus == Some(m.view) {
            self.focus = None;
            self.drag = None
        }
    }

    fn next(&self, m: &Mount) -> Option<Kind> {
        if m.failed || !m.shown || self.jobs.len() >= 12 {
            return None;
        }
        let same = |j: &&Job| j.plugin == m.plugin;
        if m.book.is_none() {
            return (!self.jobs.iter().any(|j| j.view == m.view)
                && self
                    .jobs
                    .iter()
                    .filter(|j| matches!(j.kind, Kind::Layout))
                    .count()
                    < 2)
            .then_some(Kind::Layout);
        }
        let tiles = self.jobs.iter().filter(|j| matches!(j.kind, Kind::Tile(_)));
        let layer = self
            .jobs
            .iter()
            .filter(|j| matches!(j.kind, Kind::Layer(_)));
        let room = tiles.clone().filter(same).count() < usize::from(m.spec.parallel)
            && tiles.count() < tiles::SLOTS;
        let need = room
            .then(|| {
                m.raster.wanted.iter().find(|d| {
                    !self
                        .jobs
                        .iter()
                        .any(|j| matches!(j.kind,Kind::Tile(t) if t.tile==d.tile))
                })
            })
            .flatten();
        if let Some(d) = need
            && m.visible.first() == Some(&d.tile.index)
            && !self
                .jobs
                .iter()
                .any(|j| j.view == m.view && matches!(j.kind, Kind::Tile(_)))
        {
            return Some(Kind::Tile(*d));
        }
        if layer.clone().filter(same).count() < 2
            && layer.clone().count() < 2
            && !layer.clone().any(|j| j.view == m.view)
            && let Some(k) = m.layer_need(&self.layers)
        {
            return Some(Kind::Layer(k));
        }
        need.copied().map(Kind::Tile)
    }

    fn start(&mut self, app: &mut App, at: usize, kind: Kind, now: Instant) -> bool {
        let m = &self.mounts[at];
        let Some(plugins) = app.plugins.as_mut() else {
            return false;
        };
        let Some(p) = plugins.code.running.get_mut(&*m.plugin) else {
            return false;
        };
        if !p.running() || p.generation != m.launch || p.tokens >= messages::MAX_INTEGER as u64 {
            return false;
        }
        p.tokens += 1;
        let layout = matches!(kind, Kind::Layout);
        let until = now + Duration::from_secs(if layout { 30 } else { 5 });
        let mut job = Job {
            view: m.view,
            plugin: m.plugin.clone(),
            launch: m.launch,
            id: p.tokens,
            token: serial(),
            kind,
            stage: Stage::Preparing,
            cancelled: false,
            lease: None,
            source: None,
            until,
        };
        let file = plugins
            .pages
            .get(m.doc)
            .and_then(|page| page.file.as_ref())
            .filter(|_| layout);
        if file.is_some() || matches!(kind, Kind::Tile(_)) && m.spec.file {
            let input = if let Some(file) = file {
                let Ok(bound) = plugins.code.source.capture().bind(Some(file)) else {
                    return false;
                };
                job.source = Some((file.clone(), bound.clone()));
                Some(wire::Input {
                    path: file.clone(),
                    root: None,
                    bound,
                    deadline: until,
                    alive: Arc::downgrade(&m.alive),
                })
            } else {
                None
            };
            self.worker(app.link.proxy.clone(), job.token, move || {
                Lease::new(input).map(Done::Prepared)
            });
        } else if !job.send(app, m) {
            return false;
        }
        self.jobs.push(job);
        true
    }

    fn complete(&mut self, app: &mut App, token: u64, done: Done) {
        let Some(i) = self.jobs.iter().position(|j| j.token == token) else {
            return;
        };
        let mut job = self.jobs.swap_remove(i);
        if job.cancelled || !job.current(app) {
            return;
        }
        let Some(m) = self.mounts.iter_mut().find(|m| m.view == job.view) else {
            return;
        };
        if !app.plugin_page(m.doc).is_some_and(|page| m.matches(page)) {
            return;
        }
        if let Done::Prepared(lease) = done {
            job.lease = Some(lease);
            if job.send(app, m) {
                self.jobs.push(job);
                return;
            }
        } else if let Done::Decoded(answer) = done {
            match (answer, job.kind) {
                (Answer::Layout(book), _) => m.book = Some(book),
                (Answer::Pixels(px), Kind::Tile(d)) => {
                    if !self.cache.insert(d.tile, px) {
                        m.raster.reject(d.tile, Instant::now());
                        app.request_redraw();
                        return;
                    }
                    m.raster.wanted.retain(|t| t.tile != d.tile);
                    if !m.shown
                        || m.book.as_ref().is_none_or(|book| {
                            let hit = d
                                .tile
                                .destination(m.port.rect(book, d.tile.index), m.port.dpr)
                                .intersect(m.port.clip);
                            hit.w <= 0. || hit.h <= 0.
                        })
                    {
                        return;
                    }
                }
                (Answer::Text(layer), Kind::Layer(k)) => {
                    let resolve = m.text.urgent == Some(k.index) && k.geometry;
                    m.accept(layer, k, &mut self.layers);
                    if resolve
                        && let Some(d) = &self.drag
                        && d.view == m.view
                        && matches!(app.pointer.drag,Drag::PageText{doc,code:None} if doc==m.doc)
                    {
                        m.select(
                            &self.layers,
                            app.pointer.mouse,
                            if d.moved { 1 } else { d.count },
                            d.moved,
                        );
                    }
                }
                _ => return,
            }
            app.request_redraw();
            return;
        }
        m.reject(app, job.kind, Instant::now());
    }

    fn tick(&mut self, app: &mut App, now: Instant) -> Option<Instant> {
        let mut wake = None;
        let mut due = |at: Instant| wake = Some(wake.map_or(at, |old: Instant| old.min(at)));
        for at in (0..self.mounts.len()).rev() {
            let m = &mut self.mounts[at];
            if !app.plugin_page(m.doc).is_some_and(|page| m.matches(page))
                || app
                    .plugins
                    .as_ref()
                    .and_then(|p| p.code.running.get(&*m.plugin))
                    .is_none_or(|p| p.generation != m.launch)
            {
                self.remove(app, at);
                continue;
            }
            if let Some(at) = m.port.settle {
                if at <= now {
                    m.port.settle = None;
                    app.request_redraw()
                } else {
                    due(at)
                }
            }
            m.raster.failed.retain(|(_, at)| {
                if *at > now {
                    due(*at);
                    true
                } else {
                    app.request_redraw();
                    false
                }
            });
        }
        for i in (0..self.jobs.len()).rev() {
            let j = &mut self.jobs[i];
            if !j.current(app) {
                self.jobs.swap_remove(i);
                continue;
            }
            if !matches!(j.stage, Stage::Sent) {
                if j.until <= now {
                    if !j.cancelled
                        && let Some(m) = self.mounts.iter_mut().find(|m| m.view == j.view)
                    {
                        m.reject(app, j.kind, now);
                    }
                    j.cancelled = true;
                } else {
                    due(j.until)
                }
                continue;
            }
            if j.until <= now {
                if j.cancelled {
                    app.code_transport_failed(&j.plugin);
                    self.jobs.swap_remove(i);
                    continue;
                }
                j.cancel(app);
                j.until = now + Duration::from_secs(5);
                if let Some(m) = self.mounts.iter_mut().find(|m| m.view == j.view) {
                    m.reject(app, j.kind, now);
                }
            }
            due(j.until);
        }
        let start = Instant::now();
        for i in 0..4 {
            let Ok((token, done)) = self.rx.try_recv() else {
                break;
            };
            self.complete(app, token, done);
            if i == 3 || start.elapsed() >= Duration::from_micros(100) {
                due(now);
                break;
            }
        }
        self.advance_text(app, &mut due);
        let mut budget = 8;
        for at in 0..self.mounts.len() {
            while let Some(kind) = self.next(&self.mounts[at]) {
                if budget == 0 {
                    due(now);
                    return wake;
                }
                budget -= 1;
                if !self.start(app, at, kind, now) {
                    self.mounts[at].failed = true;
                    app.request_redraw();
                    break;
                }
                if let Some(job) = self.jobs.last() {
                    due(job.until)
                }
            }
        }
        wake
    }
}

impl App {
    /// 标签关闭时取消未完成的请求并释放插件中的视图。
    pub(in crate::app::plugins) fn release_document_views(&mut self, doc: DocumentId) {
        let Some(mut views) = self.plugins.as_mut().and_then(|p| p.code.views.take()) else {
            return;
        };
        for i in (0..views.mounts.len()).rev() {
            if views.mounts[i].doc == doc {
                views.remove(self, i)
            }
        }
        if let Some(p) = self.plugins.as_mut() {
            p.code.views = Some(views)
        }
    }

    /// 本帧未绘制的视口停止预取并交还缓存。
    pub(in crate::app::plugins) fn finish_document_frame(&mut self) {
        let Some(mut views) = self.plugins.as_mut().and_then(|p| p.code.views.take()) else {
            return;
        };
        views.cache.advance();
        for m in &mut views.mounts {
            let shown = std::mem::take(&mut m.seen);
            if !shown && m.shown {
                m.text.copy = None;
                m.text.query = None;
                m.text.urgent = None;
                m.text.partial = None;
                views.cache.forget(m.snapshot);
                views.layers.forget(m.snapshot);
                m.raster.wanted.clear();
                m.visible.clear();
            }
            m.shown = shown;
        }
        for job in &mut views.jobs {
            let mount = views.mounts.iter().find(|m| m.view == job.view);
            let obsolete = match job.kind {
                Kind::Layout => false,
                Kind::Tile(d) => {
                    !mount.is_some_and(|m| m.raster.wanted.iter().any(|t| t.tile == d.tile))
                }
                Kind::Layer(k) => !mount.is_some_and(|m| {
                    m.shown
                        && (!k.geometry
                            || m.visible.contains(&k.index)
                            || m.text.urgent == Some(k.index))
                }),
            };
            if obsolete {
                if matches!(job.kind, Kind::Layer(_))
                    && let Some(m) = views.mounts.iter_mut().find(|m| m.view == job.view)
                {
                    m.text.partial = None
                }
                job.cancel(self);
            }
        }
        if let Some(p) = self.plugins.as_mut() {
            p.code.views = Some(views)
        }
        if self.bars.find.open
            && !self.bars.search.query.is_empty()
            && self.document_count().is_none()
            && self.document_findable()
        {
            self.document_find(None);
        }
    }

    /// 处理有限数量的应答并返回最早的唤醒时间。
    pub(in crate::app::plugins::code) fn document_tick(&mut self, now: Instant) -> Option<Instant> {
        let mut views = self.plugins.as_mut()?.code.views.take()?;
        let wake = views.tick(self, now);
        if !views.jobs.is_empty() || !views.mounts.is_empty() {
            self.plugins.as_mut()?.code.views = Some(views)
        }
        wake
    }

    /// 只接收当前进程代次内已经发送的请求的应答。
    pub(in crate::app::plugins::code) fn view_reply(
        &mut self,
        plugin: &str,
        id: u64,
        body: Arc<str>,
    ) -> bool {
        let proxy = self.link.proxy.clone();
        let Some(plugins) = self.plugins.as_mut() else {
            return false;
        };
        let Some(views) = plugins.code.views.as_deref_mut() else {
            return false;
        };
        let Some(at) = views.jobs.iter().position(|j| {
            &*j.plugin == plugin
                && j.id == id
                && plugins
                    .code
                    .running
                    .get(plugin)
                    .is_some_and(|p| p.generation == j.launch)
        }) else {
            return false;
        };
        let j = &mut views.jobs[at];
        if !matches!(j.stage, Stage::Sent) {
            return true;
        }
        if j.cancelled {
            views.jobs.swap_remove(at);
            return true;
        }
        let Some(m) = views.mounts.iter_mut().find(|m| m.view == j.view) else {
            return true;
        };
        j.stage = Stage::Decoding;
        let (kind, token, lease, spec) = (j.kind, j.token, j.lease.take(), m.spec);
        let pages = m.book.as_ref().map_or(0, |b| b.pages.len());
        let partial = if matches!(kind, Kind::Layer(_)) {
            m.text.partial.take().map(|(_, l)| l)
        } else {
            None
        };
        views.worker(proxy, token, move || {
            wire::decode(&body, kind, token, lease, spec, partial, pages).map(Done::Decoded)
        });
        true
    }
}
