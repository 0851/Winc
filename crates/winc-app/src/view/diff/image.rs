//! 图片差异的正文：比较两个版本，分别显示图片信息或该侧无法预览的原因。

use super::*;
use winc_editor::diff_view::{ImageDiff, ImageSide};
use winc_preview::image::{Picture, Source};

/// 图片与栏边之间的留白（逻辑像素）。
const MARGIN: f32 = 16.0;
/// 底部图片信息的高度（逻辑像素）。
const CAPTION_H: f32 = 24.0;

pub(super) fn draw(app: &App, frame: &mut Frame<'_>, image: &ImageDiff, parts: &DiffParts) {
    frame.surface(parts.body, app.palette.editor_bg);
    frame.rect(parts.ribbon, app.palette.separator);
    for (side, pane) in image.sides.iter().zip(&parts.panes) {
        let pane = pane.rect;
        match side {
            ImageSide::Picture(picture) => draw_picture(app, frame, picture, pane),
            _ => {
                let message = match side {
                    ImageSide::Unavailable(error) => error.as_str(),
                    _ => t!("git-image-diff-missing"),
                };
                draw_message(app, frame, pane, message);
            }
        }
    }
}

/// 绘制可见的图片像素和底部信息。
fn draw_picture(app: &App, frame: &mut Frame<'_>, picture: &Picture, pane: Rect) {
    let (area, caption) = picture_area(pane);
    let (width, height) = (picture.width as f32, picture.height as f32);
    let scale = (area.w / width).min(area.h / height).min(1.0);
    if scale > 0.0 {
        let (w, h) = (width * scale, height * scale);
        let rect = Rect::new(
            area.x + (area.w - w) / 2.0,
            area.y + (area.h - h) / 2.0,
            w,
            h,
        );
        if picture.transparent {
            super::super::editor::picture_checker(frame, &app.palette, rect, area);
        }
        if let Source::Raster(pixels) = &picture.source {
            frame.pixels_scaled(rect, pixels.width, pixels.height, &pixels.rgba, area);
        }
    }
    let text = format!(
        "{} · {}×{} · {}",
        picture.format,
        picture.width,
        picture.height,
        winc_preview::image::size_label(picture.file_size)
    );
    let text = ellipsize(frame, &text, app.fonts.ui_small, caption.w);
    ui_text_small(
        frame,
        app,
        caption.x,
        caption,
        &text,
        app.palette.text_dim,
        caption,
    );
}

fn picture_area(pane: Rect) -> (Rect, Rect) {
    let caption_h = CAPTION_H.min(pane.h);
    let body_h = (pane.h - caption_h).max(0.0);
    let area = Rect::new(pane.x, pane.y, pane.w, body_h).inset(MARGIN, MARGIN);
    let caption = Rect::new(pane.x, pane.y + body_h, pane.w, caption_h).inset(MARGIN, 0.0);
    (area, caption)
}

fn draw_message(app: &App, frame: &mut Frame<'_>, pane: Rect, message: &str) {
    let row = pane.inset(MARGIN, 0.0);
    let text = ellipsize(frame, message, app.fonts.ui, row.w);
    let width = frame.measure(Font::ui(app.fonts.ui), &text);
    let x = row.x + ((row.w - width) / 2.0).max(0.0);
    ui_text(frame, app, x, row, &text, app.palette.text_muted, pane);
}
