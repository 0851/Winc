//! 设置卡片标题行的几何：关闭按钮放在哪一端。

use super::*;

/// 关闭按钮距卡片边缘的距离（逻辑像素）。
const HEADER_INSET: f32 = 12.0;
/// 左端的关闭按钮与分类栏搜索框之间的距离（逻辑像素）。
const SEARCH_GAP: f32 = 8.0;
/// 分类栏搜索框距卡片边缘的距离（逻辑像素）。
const SEARCH_INSET: f32 = 8.0;

/// 返回标题行、关闭按钮和分类栏搜索框的左边缘；`card` 是整张卡片，`right` 是标题行所在的右栏。
///
/// `close_on_left` 为真时关闭按钮在卡片的左上角（桌面把窗口的关闭按钮放在左边时），分类栏的
/// 搜索框让到它右边；否则关闭按钮在标题行的右端，与卡片的右边缘相隔 [`HEADER_INSET`]。
pub(super) fn parts(
    card: Rect,
    right: Rect,
    close_on_left: bool,
    standalone: bool,
) -> (Rect, Rect, f32) {
    if standalone {
        let header_h = if cfg!(target_os = "macos") {
            SETTINGS_STANDALONE_HEADER
        } else {
            SETTINGS_HEADER
        };
        let header = Rect::new(right.x, right.y, right.w, header_h.min(right.h));
        return (header, Rect::default(), card.x + 10.0);
    }
    let header = Rect::new(right.x, right.y, right.w, SETTINGS_HEADER.min(right.h));
    let y = header.y + (header.h - BUTTON) / 2.0;
    let close = if close_on_left {
        Rect::new(card.x + HEADER_INSET, y, BUTTON, BUTTON)
    } else {
        Rect::new(header.right() - HEADER_INSET - BUTTON, y, BUTTON, BUTTON)
    };
    let search_x = if close_on_left {
        close.right() + SEARCH_GAP
    } else {
        card.x + SEARCH_INSET
    };
    (header, close, search_x)
}
