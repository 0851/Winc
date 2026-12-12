//! 页面的纵向滚动先作用于指针下最内层的容器，剩余位移逐层传递。

use super::*;
use crate::layout::{Scrollbar, scroll_for_thumb};

impl App {
    /// 滚动时只改变容器偏移和命中版本，保留排好的各行。
    pub(in crate::app) fn scroll_page_boxes(
        &mut self,
        doc: DocumentId,
        (x, y): (f32, f32),
        mut dy: f32,
    ) {
        let (revision, view, ..) = self.page_hit_stamp(doc);
        let Some(page) = self.plugins.as_mut().and_then(|p| p.pages.get_mut(doc)) else {
            return;
        };
        for bar in self.preview.pages.bars(doc, revision, view) {
            let Some(id) = &bar.key else { continue };
            if !bar.clip.contains(x, y) {
                continue;
            }
            let offset = page.view.offsets.entry(id.clone()).or_default();
            let next = (*offset - dy).clamp(0.0, bar.max);
            if next != *offset {
                page.view.geometry += 1;
                dy -= *offset - next;
                *offset = next;
                if dy.abs() < 0.0001 {
                    return;
                }
            }
        }
        if let Some(bar) = self
            .preview
            .pages
            .bars(doc, revision, view)
            .find(|b| b.key.is_none() && b.clip.contains(x, y))
        {
            page.scroll = (page.scroll - dy).clamp(0.0, bar.max);
        } else {
            self.scroll_page_by(doc, dy);
        }
    }

    /// 拖动时只使用按下的轨道，布局变化后不转移到别的容器。
    pub(in crate::app) fn drag_page_bar(&mut self, bar: Scrollbar, y: f32, grab: f32) {
        for doc in [
            self.shown_sidebar_page(),
            self.editor.active().map(|d| d.id),
        ]
        .into_iter()
        .flatten()
        {
            let (revision, view, ..) = self.page_hit_stamp(doc);
            let Some(hit) = self
                .preview
                .pages
                .bars(doc, revision, view)
                .find(|b| b.bar == bar)
            else {
                continue;
            };
            let offset = scroll_for_thumb(hit.track.y, hit.track.h, hit.thumb.h, y, grab, hit.max);
            let Some(page) = self.plugins.as_mut().and_then(|p| p.pages.get_mut(doc)) else {
                return;
            };
            if let Some(key) = &hit.key {
                page.view.offsets.insert(key.clone(), offset);
                page.view.geometry += 1;
            } else {
                page.scroll = offset;
            }
            self.request_redraw();
            return;
        }
    }
}
