//! 控件按文字和操作区域计算自然宽度，分段按钮按列换行。

use super::*;
use crate::app::plugins::pages::controls::SelectKind;

impl Flow<'_> {
    pub(super) fn label_width(&mut self, caption: &Caption, width: f32) -> f32 {
        if caption.label.is_empty() {
            return 0.0;
        }
        (self.m.text(Font::ui(self.size), &caption.label).ceil() + 8.0).min(width * 0.4)
    }

    pub(super) fn control_size(
        &mut self,
        caption: &Caption,
        widget: &Widget,
        width: f32,
    ) -> (f32, f32, usize) {
        let label = self.label_width(caption, width);
        let room = width - label;
        let mut columns = 1;
        let mut h = BUTTON_H;
        let w = match widget {
            Widget::Check { toggle, .. } => {
                if *toggle {
                    40.0
                } else {
                    BUTTON_H
                }
            }
            Widget::Play { show_repeat, .. } => {
                if *show_repeat {
                    144.0
                } else {
                    116.0
                }
            }
            Widget::Slider {
                vertical: true,
                readout,
                ..
            } => {
                h = 168.0 + if *readout { BUTTON_H } else { 0.0 };
                if *readout { 100.0 } else { BUTTON_H }
            }
            Widget::Slider { .. } => 272.0,
            Widget::Select { kind, options, .. } => {
                let widest = options
                    .iter()
                    .map(|s| self.m.text(Font::ui(self.size), s))
                    .fold(0.0f32, f32::max)
                    .ceil();
                match kind {
                    SelectKind::Dropdown => (widest + 44.0).max(112.0),
                    SelectKind::Buttons => {
                        let slot = (widest + 24.0).max(48.0);
                        columns = ((room / slot) as usize).clamp(1, options.len());
                        h *= options.len().div_ceil(columns) as f32;
                        slot * columns as f32
                    }
                    _ => {
                        h *= options.len() as f32;
                        (widest + 36.0).max(80.0)
                    }
                }
            }
        };
        ((w + label).ceil().min(width), h, columns)
    }
}
