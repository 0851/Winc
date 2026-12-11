//! 插件页面动画的播放时钟和手动定位。

use super::*;
use crate::app::plugins::pages::{Anim, AnimState, PluginPages};
use std::collections::HashMap;
use std::time::Instant;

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

/// 只为本帧显示且正在播放的动画安排唤醒。
#[derive(Debug, Default)]
pub(in crate::app::plugins) struct Timers {
    playing: Playing,
    drawn: Playing,
}

impl Timers {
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
            && let Some(page) = plugins.pages.get_mut(doc)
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

    /// 推进可见动画，返回最近的换帧时刻。
    pub(in crate::app::plugins) fn page_tick(&mut self, now: Instant) -> Option<Instant> {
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
            if !matches!(&page.state, PageState::Ready(tree) if tree.revision == clock.revision) {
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
