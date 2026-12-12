//! 插件页面的播放控件、动画时钟和手动定位。

use super::super::pages::{PluginPage, controls::Widget};
use super::*;
use crate::app::plugins::pages::{Anim, AnimState, PluginPages};
use std::collections::{BTreeSet, HashMap};
use std::time::{Duration, Instant};
use winc_config::Json;

/// 动画播放条的操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AnimButton {
    /// 播放或暂停。
    Toggle,
    /// 前一帧。
    Previous,
    /// 后一帧。
    Next,
    /// 指定进度。
    Scrub,
}

/// 上次绘制时的内容版本、帧和播放参数。
#[derive(Debug)]
struct Clock {
    revision: u64,
    frame: usize,
    anim: Anim,
}

type Playing = HashMap<(DocumentId, Arc<str>), Clock>;

/// 播放控件按打开的页面计时，动画只在可见时计时。
#[derive(Debug, Default)]
pub(in crate::app::plugins) struct Timers {
    playing: Playing,
    drawn: Playing,
    /// 打开页面中的播放控件，按标签和标识记录间隔和下一次递增时刻。
    players: HashMap<DocumentId, HashMap<Arc<str>, (Duration, Instant)>>,
    deadlines: BTreeSet<(Instant, u64, Arc<str>)>,
}

impl Timers {
    /// 移除页面的播放时钟及对应的唤醒时刻。
    pub(in crate::app::plugins) fn take_players(
        &mut self,
        doc: DocumentId,
    ) -> HashMap<Arc<str>, (Duration, Instant)> {
        let old = self.players.remove(&doc).unwrap_or_default();
        for (id, &(_, at)) in &old {
            self.deadlines.remove(&(at, doc.0, id.clone()));
        }
        old
    }

    /// 渲染或手动切换播放后校准时钟，间隔未变时保留原定时刻。
    pub(in crate::app::plugins) fn sync_play(&mut self, page: &PluginPage) {
        let mut old = self.take_players(page.doc);
        let PageState::Ready(tree) = &page.state else {
            return;
        };
        if page.detached() || tree.players.is_empty() {
            return;
        }
        let now = Instant::now();
        let mut clocks = HashMap::new();
        for id in &tree.players {
            if let Some(Widget::Play {
                interval,
                playing: true,
                ..
            }) = page.widget(id)
            {
                let dur = Duration::from_millis(u64::from(*interval));
                let next = old
                    .remove(id)
                    .filter(|(d, _)| *d == dur)
                    .map_or(now + dur, |(_, at)| at);
                clocks.insert(id.clone(), (dur, next));
            }
        }
        if !clocks.is_empty() {
            self.deadlines.extend(
                clocks
                    .iter()
                    .map(|(id, &(_, at))| (at, page.doc.0, id.clone())),
            );
            self.players.insert(page.doc, clocks);
        }
    }

    /// 每次唤醒至多前进一步。关闭的页面和停止的控件不再安排唤醒。
    fn step(&mut self, pages: &mut PluginPages, now: Instant) -> (bool, Option<Instant>) {
        let mut redraw = false;
        // 按控件到期时间分批推进，同一页面的其余时钟留到下轮。
        for _ in 0..512 {
            if self.deadlines.first().is_none_or(|entry| entry.0 > now) {
                break;
            }
            let Some((_, tab, id)) = self.deadlines.pop_first() else {
                break;
            };
            let doc = DocumentId(tab);
            let Some(clocks) = self.players.get_mut(&doc) else {
                continue;
            };
            let Some((dur, due)) = clocks.get_mut(&id) else {
                continue;
            };
            let running = (|| {
                let Some(page) = pages.get_mut(doc) else {
                    return false;
                };
                let Some(widget @ Widget::Play { playing: true, .. }) = page.widget(&id) else {
                    return false;
                };
                if *due <= now {
                    let mut patch = widget.clone();
                    let Widget::Play {
                        scale,
                        value,
                        playing,
                        repeat,
                        ..
                    } = &mut patch
                    else {
                        return false;
                    };
                    let old = *value;
                    if old == scale.max && *repeat {
                        *value = scale.min;
                    } else {
                        let n = old.get() + scale.step.get();
                        *value = scale.round(n, old.get());
                    }
                    *playing = (*repeat || *value != scale.max) && old != *value;
                    let (next, running) = (*value, *playing);
                    page.controls.patches.insert(id.clone(), patch);
                    if next != old {
                        pages.queue_change(doc, id.clone(), "value", Json::Number(next.get()));
                    }
                    redraw = true;
                    if !running {
                        pages.queue_change(doc, id.clone(), "playing", Json::Bool(false));
                        return false;
                    }
                    *due = now + *dur;
                }
                true
            })();
            if running {
                self.deadlines.insert((*due, tab, id));
            } else {
                clocks.remove(&id);
                if clocks.is_empty() {
                    self.players.remove(&doc);
                }
            }
        }
        (redraw, self.deadlines.first().map(|entry| entry.0))
    }

    /// 动画离开可视区域时取消换帧时刻，返回时从原帧继续。
    pub(in crate::app::plugins) fn finish(&mut self, pages: &mut PluginPages) {
        if self.playing.is_empty() && self.drawn.is_empty() {
            return;
        }
        for (doc, key) in self.playing.keys() {
            if !self.drawn.contains_key(&(*doc, key.clone()))
                && let Some(state) = pages.get_mut(*doc).and_then(|p| p.view.anims.get_mut(key))
            {
                state.next = None;
            }
        }
        std::mem::swap(&mut self.drawn, &mut self.playing);
        self.drawn.clear();
    }
}

impl App {
    /// 登记已经绘制的动画，等待解码期间不计时。
    pub(crate) fn schedule_animation(
        &mut self,
        doc: DocumentId,
        key: &Arc<str>,
        anim: &Anim,
        ready: bool,
    ) {
        if let Some(plugins) = &mut self.plugins
            && let Some(page) = plugins.pages.get_mut(doc).filter(|page| !page.detached())
            && let PageState::Ready(tree) = &page.state
        {
            let state = page
                .view
                .anims
                .entry(key.clone())
                .or_insert_with(|| AnimState::initial(anim));
            if ready && state.playing && !self.settings.open {
                plugins.timers.drawn.insert(
                    (doc, key.clone()),
                    Clock {
                        revision: tree.revision,
                        frame: state.frame,
                        anim: anim.clone(),
                    },
                );
            } else {
                state.next = None;
            }
        }
    }

    /// 推进打开页面中的播放控件和可见动画，返回最近的唤醒时刻。
    pub(in crate::app::plugins) fn page_tick(&mut self, now: Instant) -> Option<Instant> {
        let (redraw, bars) = self.preview.pages.bar_tick(now);
        if redraw {
            self.request_redraw();
        }
        let plugins = self.plugins.as_mut()?;
        if plugins.timers.players.is_empty() {
            return bars.into_iter().chain(self.animation_tick(now)).min();
        }
        let (redraw, wake) = plugins.timers.step(&mut plugins.pages, now);
        if redraw {
            self.request_redraw();
        }
        wake.into_iter()
            .chain(bars)
            .chain(self.animation_tick(now))
            .min()
    }

    /// 推进可见动画，返回最近的换帧时刻。
    fn animation_tick(&mut self, now: Instant) -> Option<Instant> {
        if self.plugins.as_ref()?.timers.playing.is_empty() {
            return None;
        }
        let hidden = self.settings.open || self.unseen();
        let sidebar = self.shown_sidebar_page();
        let active = self.editor.active().map(|doc| doc.id);
        let visible = |doc| {
            sidebar == Some(doc)
                || active == Some(doc)
                || self
                    .editor
                    .panes
                    .others
                    .iter()
                    .any(|pane| pane.active == Some(doc))
        };
        let plugins = self.plugins.as_mut()?;
        if hidden {
            plugins.timers.finish(&mut plugins.pages);
            return None;
        }
        let mut redraw = false;
        let mut wake: Option<Instant> = None;
        plugins.timers.playing.retain(|(doc, key), clock| {
            let Some(page) = plugins.pages.get_mut(*doc) else {
                return false;
            };
            if page.detached()
                || !matches!(&page.state, PageState::Ready(tree) if tree.revision == clock.revision)
            {
                return false;
            }
            let Some(state) = page.view.anims.get_mut(key) else {
                return false;
            };
            if !visible(*doc) {
                state.next = None;
                return false;
            }
            // 上次换帧后的画面尚未绘制时不再前进。
            if state.frame != clock.frame {
                return state.playing;
            }
            redraw |= state.tick(&clock.anim, now);
            if let Some(at) = state.next {
                wake = Some(wake.map_or(at, |soon| soon.min(at)));
            }
            state.playing
        });
        if redraw {
            self.request_redraw();
        }
        wake
    }

    /// 拖动播放条时按指针在条上的相对位置定位。
    pub(in crate::app) fn scrub_page(&mut self, doc: DocumentId, rect: Rect, x: f32) {
        if self.page_visible(doc) {
            let fraction = ((x - rect.x) / rect.w.max(1.0)).clamp(0.0, 1.0);
            self.animation_button(doc, AnimButton::Scrub, fraction);
        }
    }

    /// 操作当前焦点所在的动画。手动定位时暂停播放。
    pub(super) fn animation_button(
        &mut self,
        doc: DocumentId,
        button: AnimButton,
        fraction: f32,
    ) -> bool {
        let Some(page) = self.plugin_page_mut(doc) else {
            return false;
        };
        let Some(key) = page.focus.as_deref() else {
            return false;
        };
        let Some(anim) = page.anim_of(key) else {
            return false;
        };
        let state = page
            .view
            .anims
            .entry(Arc::from(key))
            .or_insert_with(|| AnimState::initial(&anim));
        match button {
            AnimButton::Toggle => state.toggle(&anim),
            AnimButton::Previous | AnimButton::Next => {
                state.playing = false;
                state.step(&anim, button == AnimButton::Previous);
            }
            AnimButton::Scrub => {
                state.frame = (fraction * (anim.frames.len() - 1) as f32).round() as usize;
                state.back = false;
                state.next = None;
                state.playing = false;
            }
        }
        self.request_redraw();
        true
    }
}
