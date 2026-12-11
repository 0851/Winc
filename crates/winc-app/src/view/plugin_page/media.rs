//! 图片、热点与动画播放条。

use super::*;
use crate::app::plugins::page_input::AnimButton;
use crate::app::plugins::pages::{Anim, AnimState, MAX_BOX, Media};
use std::path::Path;

/// 登记可见或即将显示的尺寸。按物理像素绘制，限制高倍率屏幕上的缓冲区大小。
pub(super) fn pixels(
    app: &mut App,
    frame: &mut Frame<'_>,
    path: &Path,
    rect: Rect,
    clip: Rect,
    draw: bool,
) -> bool {
    if rect.w <= 0.0 || rect.h <= 0.0 {
        return false;
    }
    let scale = frame.scale().min(f32::from(MAX_BOX) / rect.w.max(rect.h));
    let side = |n: f32| (n * scale).round().max(1.0) as u32;
    let size = (side(rect.w), side(rect.h));
    app.request_page_pixels(path, size);
    if !draw {
        return false;
    }
    let Some(ImageSlot::Ready { pixels, .. }) =
        app.page_image_slots().and_then(|slots| slots.get(path))
    else {
        return false;
    };
    let exact = pixels.iter().find(|px| (px.width, px.height) == size);
    let Some(px) = exact.or_else(|| pixels.first()) else {
        return false;
    };
    if exact.is_some() && scale == frame.scale() {
        frame.pixels((rect.x, rect.y), px.width, px.height, &px.rgba, clip);
    } else {
        frame.pixels_scaled(rect, px.width, px.height, &px.rgba, clip);
    }
    true
}

/// 图片和命中区域使用相同的裁剪范围。等待像素时返回假，不接受热点点击。
pub(super) fn draw(
    app: &mut App,
    frame: &mut Frame<'_>,
    paint: &RowPaint,
    media: &Media,
    rect: Rect,
    scale: f32,
) -> bool {
    let clip = rect.intersect(paint.area);
    if clip.w <= 0.0 || clip.h <= 0.0 {
        return true;
    }
    let path = app.page_frame(&paint.plugin, &media.source);
    if !path
        .as_ref()
        .is_some_and(|path| pixels(app, frame, path, rect, clip, true))
    {
        let alt = ellipsize(frame, &media.alt, app.fonts.ui, rect.w);
        ui_text(frame, app, rect.x, rect, &alt, app.palette.text_muted, clip);
        return path.is_none_or(|path| {
            matches!(
                app.page_image_slots().and_then(|slots| slots.get(&path)),
                Some(ImageSlot::Failed)
            )
        });
    }
    for spot in media.hotspots.iter() {
        let hit = Rect::new(
            rect.x + spot.x as f32 * scale,
            rect.y + spot.y as f32 * scale,
            spot.w as f32 * scale,
            spot.h as f32 * scale,
        )
        .intersect(clip);
        if hit.w > 0.0 && hit.h > 0.0 {
            app.hits.plugin_page.push((
                hit,
                PageHit {
                    doc: paint.doc,
                    id: spot.id.clone().unwrap_or_default(),
                    url: None,
                    kind: if spot.id.is_some() {
                        HitKind::Hotspot
                    } else {
                        HitKind::Inert
                    },
                    tip: spot.tip.clone(),
                },
            ));
        }
    }
    true
}

/// 只请求当前帧和按播放方向紧接着的两帧。
pub(super) fn animation(
    app: &mut App,
    frame: &mut Frame<'_>,
    paint: &RowPaint,
    (key, anim): (&Arc<str>, &Anim),
    rect: Rect,
    (width, scale): (f32, f32),
) {
    let state = app
        .plugin_page(paint.doc)
        .and_then(|page| page.view.anims.get(key))
        .cloned()
        .unwrap_or_else(|| AnimState::initial(anim));
    let image = Rect::new(rect.x, rect.y, width, rect.h - BUTTON_H - 4.0);
    let ready = draw(app, frame, paint, &anim.frames[state.frame], image, scale);
    app.schedule_animation(paint.doc, key, anim, ready);
    let mut ahead = state.clone();
    for _ in 0..2 {
        let before = ahead.frame;
        ahead.advance(anim);
        if ahead.frame == before || ahead.frame == state.frame {
            break;
        }
        if let Some(path) = app.page_frame(&paint.plugin, &anim.frames[ahead.frame].source) {
            pixels(app, frame, &path, image, paint.area, false);
        }
    }
    let bar = Rect::new(rect.x, rect.bottom() - BUTTON_H, rect.w, BUTTON_H);
    if bar.y < paint.area.bottom() && bar.bottom() > paint.area.y {
        strip(app, frame, paint, (key, anim), &state, bar);
    }
}

fn strip(
    app: &mut App,
    frame: &mut Frame<'_>,
    paint: &RowPaint,
    (key, anim): (&Arc<str>, &Anim),
    state: &AnimState,
    bar: Rect,
) {
    let p = &app.palette;
    let clip = paint.area.intersect(bar);
    let enabled = anim.frames.len() > 1;
    let hit = |button, tip: &str| PageHit {
        doc: paint.doc,
        id: key.clone(),
        url: None,
        kind: if enabled {
            HitKind::Anim(button)
        } else {
            HitKind::Inert
        },
        tip: Some(Arc::from(tip)),
    };
    if paint.focused(key) {
        super::super::dialog::focus_outline(
            frame,
            bar.inset(-2.0, -2.0),
            RADIUS_ROW,
            p.accent,
            paint.area,
        );
    }
    let toggle = if state.playing {
        t!("editor-page-pause")
    } else {
        t!("editor-page-play")
    };
    let width = BUTTON_H.min(bar.w / 5.0);
    let mut x = bar.x;
    for (button, tip) in [
        (AnimButton::Previous, t!("editor-page-previous-frame")),
        (AnimButton::Toggle, toggle),
        (AnimButton::Next, t!("editor-page-next-frame")),
    ] {
        let rect = Rect::new(x, bar.y, width, bar.h);
        if enabled && app.pointer.hover == Hover::PluginPage(app.hits.plugin_page.len()) {
            frame.rect_clipped(rect, RADIUS_ROW, p.hover, clip);
        }
        let color = if enabled { p.text } else { p.text_dim };
        let (cx, cy) = (x + width * 0.5, bar.y + bar.h * 0.5);
        let line = |x| Rect::new(x, cy - 5.0, 2.0, 10.0);
        if button == AnimButton::Toggle && state.playing {
            for dx in [-4.0, 2.0] {
                frame.rect_clipped(line(cx + dx), 0.0, color, clip);
            }
        } else {
            let d = if button == AnimButton::Previous {
                -1.0
            } else {
                1.0
            };
            let left = cx - d * 4.0;
            frame.polygon(
                &[(left, cy - 5.0), (left, cy + 5.0), (cx + d * 4.0, cy)],
                color,
                clip,
            );
            if button != AnimButton::Toggle {
                frame.rect_clipped(line(cx + d * 5.0 - 1.0), 0.0, color, clip);
            }
        }
        app.hits
            .plugin_page
            .push((rect.intersect(clip), hit(button, tip)));
        x += width;
    }
    let count = anim.frames.len();
    let fallback = format!("{} / {count}", state.frame + 1);
    let label = anim.label(state.frame).unwrap_or(&fallback);
    let room = (bar.right() - x) * 0.4;
    let text = ellipsize(frame, label, app.fonts.ui, room);
    ui_text(
        frame,
        app,
        bar.right() - room,
        bar,
        &text,
        p.text_muted,
        clip,
    );
    let track = Rect::new(
        x + 6.0,
        bar.y,
        (bar.right() - room - x - 16.0).max(1.0),
        bar.h,
    );
    let t = state.frame as f32 / (count - 1).max(1) as f32;
    let y = bar.y + bar.h / 2.0;
    let fill = t * track.w;
    frame.rect_clipped(
        Rect::new(track.x, y - 2.0, track.w, 4.0),
        2.0,
        p.switch_off,
        clip,
    );
    frame.rect_clipped(Rect::new(track.x, y - 2.0, fill, 4.0), 2.0, p.accent, clip);
    frame.rect_clipped(
        Rect::new(track.x + fill - 5.0, y - 5.0, 10.0, 10.0),
        5.0,
        p.accent,
        clip,
    );
    app.hits
        .plugin_page
        .push((track.intersect(clip), hit(AnimButton::Scrub, label)));
}
