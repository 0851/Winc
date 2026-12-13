//! 图片标签中的 GIF 播放。后台只预解码下一帧，到达显示时刻后才替换文档中的图片。

use super::*;
use std::sync::Weak;
use std::time::{Duration, Instant};
use winc_preview::image::Gif;

type Decoded = (Gif, Option<(Picture, Duration)>);

/// 每次只将解码器交给一个后台任务。暂停或不可见时释放解码器持有的编码数据与画布。
pub(super) struct Playback {
    picture: Weak<Picture>,
    due: Option<Instant>,
    decoder: Option<Gif>,
    sender: mpsc::Sender<Decoded>,
    receiver: mpsc::Receiver<Decoded>,
}

impl Playback {
    /// 绑定已装入的首帧，初始为暂停状态。
    pub(super) fn new(gif: Gif, picture: &Arc<Picture>) -> Self {
        let (sender, receiver) = mpsc::channel();
        Self {
            picture: Arc::downgrade(picture),
            due: None,
            decoder: Some(gif),
            sender,
            receiver,
        }
    }

    /// 暂停播放并收回已完成的后台解码任务，立即释放编码数据与合成画布。
    fn stop(&mut self) {
        self.due = None;
        if let Ok((decoder, _)) = self.receiver.try_recv() {
            self.decoder = Some(decoder);
        }
        if let Some(gif) = &mut self.decoder {
            gif.release();
        }
    }

    fn decode(&mut self, proxy: &Option<crate::winc::WindowProxy>) {
        let Some(mut gif) = self.decoder.take() else {
            return;
        };
        let (sender, proxy) = (self.sender.clone(), proxy.clone());
        winc_editor::background::spawn(move || {
            let frame = gif.next_frame();
            if sender.send((gif, frame)).is_ok()
                && let Some(proxy) = proxy
            {
                let _ = proxy.send_event(UserEvent::GifReady);
            }
        });
    }
}

impl App {
    /// 指定图片为多帧 GIF 时返回是否正在播放。
    pub(crate) fn gif_playing_for(&self, id: DocumentId, picture: &Arc<Picture>) -> Option<bool> {
        let gif = self.preview.images.gifs.get(&id)?;
        (gif.picture.as_ptr() == Arc::as_ptr(picture)).then_some(gif.due.is_some())
    }

    /// 当前图片为多帧 GIF 时返回是否正在播放。
    pub(crate) fn gif_playing(&self) -> Option<bool> {
        let doc = self.editor.active()?;
        self.gif_playing_for(doc.id, doc.picture()?)
    }

    /// 切换当前图片的播放状态。
    pub(in crate::app) fn toggle_gif(&mut self) {
        if let Some(playing) = self.gif_playing()
            && let Some(doc) = self.editor.active()
            && let Some(gif) = self.preview.images.gifs.get_mut(&doc.id)
        {
            if playing {
                gif.stop();
            } else {
                gif.due = Some(Instant::now());
            }
            self.request_redraw();
        }
    }

    /// 仅推进可见窗格中的动画，返回最近的显示时刻。解码超时时由后台任务唤醒。
    pub(in crate::app) fn gif_tick(&mut self, now: Instant) -> Option<Instant> {
        if self.preview.images.gifs.is_empty() {
            return None;
        }
        let unseen = self.unseen();
        let editor = &mut self.editor;
        let active = editor.active().map(|doc| doc.id);
        let mut redraw = false;
        let mut wake = None;
        self.preview.images.gifs.retain(|&id, gif| {
            let Some(index) = editor.index_of(id) else {
                return false;
            };
            let doc = &mut editor.documents[index];
            if !doc
                .picture()
                .is_some_and(|p| Arc::as_ptr(p) == gif.picture.as_ptr())
            {
                return false;
            }
            let Some(due) = gif.due else {
                gif.stop();
                return true;
            };
            let visible =
                (active == Some(id) && self.layout.editor.w > 0.0 && self.layout.editor.h > 0.0)
                    || editor.panes.others.iter().any(|pane| {
                        pane.active == Some(id)
                            && self
                                .panes
                                .rects
                                .iter()
                                .any(|r| r.id == pane.id && r.editor.w > 0.0 && r.editor.h > 0.0)
                    });
            if unseen || !visible {
                gif.stop();
                return true;
            }
            if now >= due {
                gif.decode(&self.link.proxy);
                let Ok((decoder, frame)) = gif.receiver.try_recv() else {
                    return true;
                };
                gif.decoder = Some(decoder);
                redraw = true;
                let Some((picture, delay)) = frame else {
                    gif.due = None;
                    return true;
                };
                // 每帧使用新的图片标识，缩放缓存与仍在绘制的旧帧均不能用于新帧；
                // 刚退出的上一帧无人再持有时回收其像素缓冲，避免每帧重复分配整张画布。
                let picture = Arc::new(picture);
                gif.picture = Arc::downgrade(&picture);
                if let Some(PictureState::Ready(old)) =
                    doc.picture.replace(PictureState::Ready(picture))
                    && let Ok(Picture {
                        source: winc_preview::image::Source::Raster(pixels),
                        ..
                    }) = Arc::try_unwrap(old)
                    && let Some(decoder) = &mut gif.decoder
                {
                    decoder.recycle(pixels.rgba);
                }
                gif.due = Some(now + delay);
                gif.decode(&self.link.proxy);
            }
            wake = wake.into_iter().chain(gif.due).min();
            true
        });
        if redraw {
            self.request_redraw();
        }
        wake
    }
}
