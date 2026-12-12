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
        if let Kind::Edit(version, seq) = self.kind {
            let Some(op) = m.edit.as_ref().and_then(|e| e.queue.front()).cloned() else {
                return false;
            };
            let (id, view, snapshot) = (self.id, self.view, m.snapshot);
            self.stage = Stage::Sent;
            return app
                .plugins
                .as_mut()
                .and_then(|p| p.code.running.get_mut(&*self.plugin))
                .is_some_and(|p| {
                    p.generation == self.launch
                        && p.notify_with(op.bytes(), Instant::now(), move || {
                            op.request(id, view, snapshot, version, seq)
                        })
                });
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

    /// 撤销未完成的请求，并释放尚未发布的排版快照。
    pub(super) fn cancel(&mut self, app: &mut App) {
        if !self.cancelled && matches!(self.stage, Stage::Sent) && self.current(app) {
            app.code_send(
                &self.plugin,
                "$/cancelRequest",
                Json::object([("id", number(self.id))]),
            );
        }
        if !self.cancelled
            && self.revision.is_some()
            && matches!(self.kind, Kind::Layout)
            && self.current(app)
        {
            app.code_send(
                &self.plugin,
                "winc/releaseView",
                Json::object([
                    ("view", number(self.view)),
                    ("snapshot", number(self.snapshot)),
                ]),
            );
        }
        self.cancelled = true;
    }
}

impl Mount {
    fn reject(&mut self, app: &mut App, kind: Kind, now: Instant) {
        match kind {
            Kind::Vector(index) => {
                self.raster.unsupported.insert(index);
                if !self.spec.raster {
                    self.failed = true;
                    app.notify(NoticeKind::Error, t!("plugin-vector-unsupported"));
                }
            }
            Kind::Map(_) => return,
            Kind::Layout if self.live.is_some() => self.layout_error(app, live::Failure::generic()),
            Kind::Layout => self.failed = true,
            Kind::Objects(index, ..) => {
                if let Some(e) = self.edit.as_mut() {
                    e.missing.insert(index);
                }
                app.notify(NoticeKind::Error, t!("plugin-view-failed"));
            }
            Kind::Revert(..) => {
                if let Some(e) = self.edit.as_mut() {
                    e.revert = None;
                }
                app.notify(NoticeKind::Error, t!("plugin-page-conflict"));
            }
            Kind::Edit(..) => {
                if let Some(e) = self.edit.as_mut() {
                    e.uncertain = true;
                    e.revert = None;
                    e.rejected += 1;
                }
                self.sync_dirty(app);
                app.notify(NoticeKind::Error, t!("plugin-ink-unknown"));
            }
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
        let mut m = self.mounts.swap_remove(at);
        m.clear_diagnostics(app);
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
        if let Some(l) = &m.live
            && let Some(scene) = &l.fallback
            && let Some(t) = scene.iter().find_map(|s| s.0)
        {
            self.cache.forget(t.snapshot);
        }
        self.vectors.forget(m.snapshot);
        self.cache.forget(m.snapshot);
        self.layers.forget(m.snapshot);
        if self.focus == Some(m.view) {
            self.focus = None;
            self.drag = None
        }
    }

    fn next(&self, m: &Mount, now: Instant) -> Option<Kind> {
        if m.failed || self.jobs.len() >= 12 {
            return None;
        }
        if let Some(e) = &m.edit
            && !self.jobs.iter().any(|j| {
                j.view == m.view
                    && matches!(
                        j.kind,
                        Kind::Edit(..) | Kind::Objects(..) | Kind::Revert(..)
                    )
            })
            && let Some(kind) = e.need(&m.visible)
            && (!matches!(kind, Kind::Objects(..))
                || m.shown
                    && self
                        .jobs
                        .iter()
                        .filter(|j| matches!(j.kind, Kind::Layer(_) | Kind::Objects(..)))
                        .count()
                        < 2)
        {
            return Some(kind);
        }
        if !m.shown || m.edit.as_ref().is_some_and(|e| e.revert.is_some()) {
            return None;
        }
        let same = |j: &&Job| j.plugin == m.plugin;
        if let Some(live) = &m.live {
            if live.delivered.is_some()
                && live.attempted != live.delivered
                && !m.edit.as_ref().is_some_and(|e| e.pending())
                && !self
                    .jobs
                    .iter()
                    .any(|j| j.view == m.view && matches!(j.kind, Kind::Layout))
                && self
                    .jobs
                    .iter()
                    .filter(|j| matches!(j.kind, Kind::Layout))
                    .count()
                    < 2
            {
                return Some(Kind::Layout);
            }
            if let Some(q) = live.map.pending
                && live.map.ready(now)
                && !self
                    .jobs
                    .iter()
                    .any(|j| j.view == m.view && matches!(j.kind, Kind::Map(_)))
                && self
                    .jobs
                    .iter()
                    .filter(|j| matches!(j.kind, Kind::Map(_)))
                    .count()
                    < 2
            {
                return Some(Kind::Map(q));
            }
            m.book.as_ref()?;
        } else if m.book.is_none() {
            return (!self.jobs.iter().any(|j| j.view == m.view)
                && self
                    .jobs
                    .iter()
                    .filter(|j| matches!(j.kind, Kind::Layout))
                    .count()
                    < 2)
            .then_some(Kind::Layout);
        }
        let tiles = self
            .jobs
            .iter()
            .filter(|j| matches!(j.kind, Kind::Tile(_) | Kind::Vector(_)));
        let layer = self
            .jobs
            .iter()
            .filter(|j| matches!(j.kind, Kind::Layer(_) | Kind::Objects(..)));
        let room = tiles.clone().filter(same).count() < usize::from(m.spec.parallel)
            && tiles.count() < tiles::SLOTS;
        let need = room
            .then(|| {
                m.raster.wanted.iter().find(|d| {
                    !self.jobs.iter().any(|j| {
                        matches!(j.kind,Kind::Tile(t) if t.tile==d.tile)
                            || j.view == m.view
                                && matches!(j.kind,Kind::Vector(i) if i==d.tile.index)
                    })
                })
            })
            .flatten();
        if let Some(d) = need
            && m.spec.vector
            && !m.raster.unsupported.contains(&d.tile.index)
            && d.tile.size.into_iter().max().unwrap_or(0) <= winc_preview::svg::MAX_EDGE
            && self.vectors.get(m.snapshot, d.tile.index).is_none()
        {
            return Some(Kind::Vector(d.tile.index));
        }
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
        let layout = matches!(kind, Kind::Layout | Kind::Revert(..));
        let until = now
            + Duration::from_secs(if layout {
                60
            } else if matches!(kind, Kind::Edit(..)) {
                30
            } else {
                5
            });
        let revision = m.live.as_ref().and_then(|l| l.delivered);
        let mut job = Job {
            revision,
            snapshot: if layout && m.live.is_some() {
                serial()
            } else {
                m.snapshot
            },
            view: m.view,
            plugin: m.plugin.clone(),
            launch: m.launch,
            id: p.tokens,
            token: serial(),
            kind,
            stage: Stage::Preparing,
            cancelled: false,
            lease: None,
            version: None,
            source: None,
            until,
        };
        let file = plugins
            .pages
            .get(m.doc)
            .and_then(|page| page.file.as_ref())
            .filter(|_| layout);
        if let Kind::Tile(d) = kind
            && m.spec.vector
            && d.tile.size.into_iter().max().unwrap_or(0) <= winc_preview::svg::MAX_EDGE
            && let Some(drawing) = self.vectors.get(m.snapshot, d.tile.index)
        {
            job.stage = Stage::Decoding;
            self.worker(app.link.proxy.clone(), job.token, move || {
                let [w, h] = d.tile.size;
                Some(Done::Decoded(Answer::Pixels(
                    drawing.render_region((w, h), d.tile.rect),
                )))
            });
        } else if file.is_some() || matches!(kind, Kind::Tile(_)) && m.spec.file {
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
            let bytes = match kind {
                Kind::Tile(d) => d.tile.bytes(),
                _ => FILE,
            };
            let Some(reservation) = plugins.code.reserve_stage(bytes) else {
                return true;
            };
            self.worker(app.link.proxy.clone(), job.token, move || {
                Lease::reserved(input, reservation).map(Done::Prepared)
            });
        } else if !job.send(app, m) {
            return false;
        }
        if let Some(live) = &mut self.mounts[at].live {
            match kind {
                Kind::Layout => live.attempted = revision,
                Kind::Map(q) => live.map.sent(q, now),
                _ => {}
            }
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
        let Some(at) = self.mounts.iter().position(|m| m.view == job.view) else {
            return;
        };
        let doc = self.mounts[at].doc;
        let another = matches!(job.kind, Kind::Layout)
            && self
                .mounts
                .iter()
                .any(|m| m.view != job.view && m.doc == doc && !m.retired && m.edit.is_some());
        let Some(m) = self.mounts.get_mut(at) else {
            return;
        };
        if !app.plugin_page(m.doc).is_some_and(|page| m.matches(page)) {
            return;
        }
        if let Done::Prepared(lease) = done {
            job.version = lease.version;
            job.lease = Some(lease);
            if job.send(app, m) {
                self.jobs.push(job);
                return;
            }
        } else if let Done::Decoded(answer) = done {
            self.ink.invalidate(m.view);
            match (answer, job.kind) {
                (Answer::Layout(book), _) => {
                    let reverting = matches!(job.kind, Kind::Revert(..));
                    if book.history.is_some()
                        && (another || job.source.is_none() || m.live.is_some())
                    {
                        return m.reject(app, job.kind, Instant::now());
                    }
                    if let Kind::Revert(_, version) = job.kind
                        && book
                            .history
                            .is_none_or(|h| h.version <= version || h.undo || h.redo)
                    {
                        return m.reject(app, job.kind, Instant::now());
                    }
                    if let Some((path, bound)) = &job.source {
                        let valid = bound.valid()
                            && app.plugin_page(m.doc).is_some_and(|p| {
                                p.file.as_ref() == Some(path)
                                    && p.disk.as_ref().is_some_and(|disk| {
                                        let Ok(mut current) = disk.try_lock() else {
                                            return false;
                                        };
                                        if current.is_some()
                                            && !reverting
                                            && *current != job.version
                                        {
                                            return false;
                                        }
                                        *current = job.version;
                                        true
                                    })
                            });
                        if !valid {
                            return m.reject(app, job.kind, Instant::now());
                        }
                        m.origin = Some(bound.clone());
                    }
                    if reverting || m.live.is_some() {
                        for other in self.jobs.iter_mut().filter(|j| j.view == m.view) {
                            other.cancel(app);
                        }
                        if self.drag.as_ref().is_some_and(|d| d.view == m.view) {
                            self.drag = None;
                        }
                        self.vectors.forget(m.snapshot);
                        self.layers.forget(m.snapshot);
                    }
                    if let Kind::Revert(snapshot, _) = job.kind {
                        app.code_send(
                            &m.plugin,
                            "winc/releaseView",
                            Json::object([
                                ("view", number(m.view)),
                                ("snapshot", number(m.snapshot)),
                            ]),
                        );
                        self.cache.forget(m.snapshot);
                        m.snapshot = snapshot;
                        m.visible.clear();
                        m.port = Port::default();
                        m.text = Default::default();
                        m.raster = Default::default();
                    } else if m.live.is_some() {
                        m.publish(app, &job);
                    }
                    if let Some((tools, history)) = m.spec.tools.clone().zip(book.history) {
                        let mut e = EditorState::new(tools, history, job.source.is_some());
                        if let Some(old) = m.edit.take() {
                            e.seq = old.seq;
                            e.bar.active = old.bar.active;
                            e.bar.tools = old.bar.tools
                        }
                        m.edit = Some(Box::new(e));
                        m.sync_dirty(app);
                    } else {
                        m.edit = None;
                    }
                    m.book = Some(book);
                }
                (Answer::Rejected(reason), Kind::Edit(_, seq) | Kind::Revert(_, seq)) => {
                    if let Some(e) = m.edit.as_mut() {
                        if matches!(job.kind, Kind::Edit(..)) {
                            if e.complete_edit(seq, None)
                                && app.keyboard_page() == Some(m.doc)
                                && app.focus == Focus::Editor
                                && app.ime.field_preedit.is_empty()
                            {
                                self.focus = Some(m.view);
                                app.focus_caption(m.doc);
                            }
                            e.layers.clear();
                            e.selected = None;
                        }
                        e.rejected += 1;
                        e.revert = None;
                    }
                    m.sync_dirty(app);
                    app.notify(NoticeKind::Error, reason);
                }
                (Answer::Edited(change), Kind::Edit(_, seq)) => {
                    let Some(e) = m.edit.as_mut() else { return };
                    e.complete_edit(seq, Some(change.history));
                    e.record(change.record);
                    for i in change.invalidate {
                        e.layers.remove(&i);
                        e.missing.remove(&i);
                    }
                    e.selected = None;
                    if e.history.version == change.history.version
                        && let Some((index, layer)) = change.put
                        && m.visible.contains(&index)
                        && !e.store(index, layer)
                    {
                        app.notify(NoticeKind::Error, t!("plugin-view-failed"))
                    }
                    m.sync_dirty(app);
                }
                (Answer::Objects(layer, i), Kind::Objects(..)) => {
                    if let Some(e) = &mut m.edit
                        && matches!(job.kind,Kind::Objects(_,v,_) if v==e.history.version)
                        && !e.store(i, layer)
                    {
                        app.notify(NoticeKind::Error, t!("plugin-view-failed"));
                    }
                }
                (Answer::Rejected(_), _) => return m.reject(app, job.kind, Instant::now()),
                (Answer::Error(error), Kind::Layout) => m.layout_error(app, *error),
                (Answer::Map(reply), Kind::Map(q)) => m.mapped(app, q, *reply),
                (Answer::Vector(page), Kind::Vector(index)) => {
                    self.vectors.insert(m.snapshot, index, page);
                }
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
            if app.plugin_page(m.doc).is_some_and(|page| page.detached()) && m.edit.is_some() {
                m.failed = true;
                continue;
            }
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
            if m.live.is_some() {
                m.sync_live(app, &mut self.jobs, &self.layers, now, &mut due);
            }
            // 排版期间开始批注时，保留当前快照，待操作确认后重新排版。
            if let Some(live) = &mut m.live
                && m.edit.as_ref().is_some_and(|e| e.pending())
                && let Some(job) = self
                    .jobs
                    .iter_mut()
                    .find(|j| j.view == m.view && !j.cancelled && matches!(j.kind, Kind::Layout))
            {
                job.cancel(app);
                live.attempted = live.published;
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
            while let Some(kind) = self.next(&self.mounts[at], now) {
                if budget == 0 {
                    due(now);
                    return wake;
                }
                budget -= 1;
                let before = self.jobs.len();
                if !self.start(app, at, kind, now) {
                    if matches!(kind, Kind::Edit(..) | Kind::Revert(..)) {
                        self.mounts[at].reject(app, kind, now)
                    } else {
                        self.mounts[at].failed = true;
                    }
                    app.request_redraw();
                    break;
                }
                if before == self.jobs.len() {
                    due(now + Duration::from_millis(120));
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
        if let Some(p) = self.plugins.as_mut() {
            p.code.staged.remove(&doc);
            if let Some(page) = p.pages.get(doc)
                && let Some(process) = p.code.running.get_mut(&page.plugin)
            {
                process.cancel_stage_read(doc);
            }
        }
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
                views.ink.invalidate(m.view);
                if let Some(e) = &mut m.edit {
                    e.layers.clear()
                }
                m.text.copy = None;
                m.text.query = None;
                m.text.urgent = None;
                m.text.partial = None;
                views.cache.forget(m.snapshot);
                views.layers.forget(m.snapshot);
                m.raster.wanted.clear();
                m.visible.clear();
            }
            if shown && let Some(e) = &mut m.edit {
                e.layers.retain(|i, _| m.visible.contains(i));
                e.missing.retain(|i| m.visible.contains(i));
            }
            m.shown = shown;
        }
        for job in &mut views.jobs {
            let mount = views.mounts.iter().find(|m| m.view == job.view);
            let obsolete = match job.kind {
                Kind::Edit(..) | Kind::Revert(..) => false,
                Kind::Objects(i, ..) => !mount.is_some_and(|m| m.shown && m.visible.contains(&i)),
                Kind::Vector(i) => !mount
                    .is_some_and(|m| m.shown && m.raster.wanted.iter().any(|d| d.tile.index == i)),
                Kind::Layout | Kind::Map(_) => mount.is_some_and(|m| m.live.is_some() && !m.shown),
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
                if matches!(job.kind, Kind::Layout)
                    && let Some(m) = views.mounts.iter_mut().find(|m| m.view == job.view)
                    && let Some(live) = &mut m.live
                {
                    live.attempted = None;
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
        let (kind, token, lease, spec) = (j.kind, j.token, j.lease.take(), m.spec.clone());
        let context = m.edit_context(kind);
        let pages = m.book.as_ref().map_or(0, |b| b.pages.len());
        let partial = if matches!(kind, Kind::Layer(_)) {
            m.text.partial.take().map(|(_, l)| l)
        } else {
            None
        };
        views.worker(proxy, token, move || {
            wire::decode(&body, kind, token, lease, spec, partial, (pages, context))
                .map(Done::Decoded)
        });
        true
    }
}
#[cfg(test)]
mod tests;
