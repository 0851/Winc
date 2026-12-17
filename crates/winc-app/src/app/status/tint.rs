//! 项目配置指定的窗口标识色，以及据此从当前配色派生出的状态栏配色。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use cpui_render::Color;

use crate::theme::Palette;

/// 各目录的标识色，以及状态栏用的派生配色。
#[derive(Default)]
pub(crate) struct Tint {
    /// 各目录的标识色（`0xRRGGBB`），没有标识色的目录不在表中。
    colors: HashMap<PathBuf, u32>,
    /// 最近一次派生的结果：基础配色、标识色和派生出的配色。
    derived: Option<(Arc<Palette>, u32, Arc<Palette>)>,
}

impl Tint {
    /// 记录目录 `root` 的标识色，`None` 表示没有，返回记录是否变化。
    pub(crate) fn set(&mut self, root: &Path, color: Option<u32>) -> bool {
        match color {
            Some(color) => self.colors.insert(root.to_path_buf(), color) != Some(color),
            None => self.colors.remove(root).is_some(),
        }
    }

    /// 返回在配色 `base` 上为目录 `root` 派生的状态栏配色，`root` 没有标识色时返回 `None`。
    pub(crate) fn palette(
        &mut self,
        root: Option<&Path>,
        base: &Arc<Palette>,
    ) -> Option<Arc<Palette>> {
        let color = *self.colors.get(root?)?;
        if let Some((from, rgb, tinted)) = &self.derived
            && Arc::ptr_eq(from, base)
            && *rgb == color
        {
            return Some(Arc::clone(tinted));
        }
        let tinted = Arc::new(derive(base, color));
        self.derived = Some((Arc::clone(base), color, Arc::clone(&tinted)));
        Some(tinted)
    }
}

/// 以 `rgb` 为底色，文字和图标按底色的亮度取白色或黑色。
fn derive(base: &Palette, rgb: u32) -> Palette {
    let linear = |shift: u32| {
        let c = f32::from((rgb >> shift) as u8) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let luminance = 0.2126 * linear(16) + 0.7152 * linear(8) + 0.0722 * linear(0);
    // 亮度高于 0.179 时黑字与底色的对比度高于白字。
    let ink = Color::hex(if luminance > 0.179 {
        0x000000
    } else {
        0xFFFFFF
    });
    Palette {
        frame_bg: Color::hex(rgb),
        text: ink,
        text_muted: ink.alpha(0.8),
        text_dim: ink.alpha(0.6),
        status_message: ink,
        hover: ink.alpha(0.14),
        selected_inactive: ink.alpha(0.2),
        ..base.clone()
    }
}
