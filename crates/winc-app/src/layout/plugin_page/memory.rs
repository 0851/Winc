//! 按实际容量计量输入坐标。页面只在重新排版时统计行和索引。

use super::*;

const LAYOUT_BYTES: usize = 128 << 20;
const FIELD_BYTES: usize = 32 << 20;

fn bytes<T>(v: &Vec<T>) -> usize {
    v.capacity() * size_of::<T>()
}

impl FieldPaint {
    /// 折行尚未覆盖的文字不能用于光标定位。
    pub(crate) fn wrapping(&self) -> bool {
        self.lines
            .as_ref()
            .is_some_and(|lines| lines.wrap.end < lines.wrap.display.len())
    }

    /// 统计坐标、折行和着色缓存的实际容量。
    pub(crate) fn bytes(&self) -> usize {
        let Some(view) = &self.geometry else { return 0 };
        size_of_val(&**view)
            + 64
            + bytes(&view.stops)
            + bytes(&view.rows)
            + bytes(&view.ends)
            + view.measured.as_ref().map_or(0, |(s, _)| s.capacity())
            + self.tokens.as_ref().map_or(0, |(_, _, kinds)| bytes(kinds))
            + self.lines.as_ref().map_or(0, |l| {
                size_of::<FieldLines>()
                    + l.wrap.display.capacity()
                    + bytes(&l.widths)
                    + l.tail
                        .as_ref()
                        .map_or(0, |tail| size_of_val(&**tail) + bytes(&tail.starts))
                    + bytes(&l.wrap.row_starts)
                    + l.preedit.as_ref().map_or(0, |(_, _, s)| s.capacity())
            })
    }

    fn release(&mut self) {
        if self.lines.as_ref().is_some_and(|l| l.preedit.is_some()) {
            self.measured = None;
        }
        self.geometry = None;
        self.lines = None;
        self.tokens = None;
    }
}

impl Laid {
    fn bytes(&self) -> usize {
        size_of::<Self>()
            + bytes(&self.rows)
            + bytes(&self.bounds)
            + bytes(&self.widths)
            + bytes(&self.fields)
            + bytes(&self.anchors)
            + bytes(&self.sections)
            + self.images.capacity() * 128
            + self
                .rows
                .iter()
                .map(|r| {
                    128 + match &r.kind {
                        RowKind::Text(lines)
                        | RowKind::Muted(lines)
                        | RowKind::Heading(lines)
                        | RowKind::Link { lines, .. }
                        | RowKind::Progress { caption: lines, .. } => lines.bytes(),
                        RowKind::Container { content, .. } => content.bytes(),
                        RowKind::Rich(r) => r.bytes(),
                        RowKind::Code(lines) => {
                            bytes(lines) + lines.iter().map(bytes).sum::<usize>()
                        }
                        RowKind::List { items, .. } => {
                            bytes(items) + items.iter().map(|i| i.lines.bytes() + 32).sum::<usize>()
                        }
                        RowKind::Typeset(t) => {
                            let block = &t.laid;
                            block.text.len() * 8
                                + bytes(&block.items)
                                + block.items.capacity() * 96
                                + size_of_val(block.memo.as_ref())
                                + t.links.len() * 96
                        }
                        RowKind::TabStrip { titles, .. } => bytes(titles),
                        _ => 0,
                    }
                })
                .sum::<usize>()
    }
}

impl PageLayout {
    pub(super) fn account(&mut self, tree: &PageTree) {
        // 节点文字、图片附属数据和可变标签按整页上界预留。
        self.storage = size_of::<Self>()
            + bytes(&self.blocks)
            + tree.layout_bytes()
            + self.progress.bytes()
            + self
                .blocks
                .iter()
                .map(|b| b.laid.bytes() + 256)
                .sum::<usize>()
            + if self.memo.0.is_empty() { 0 } else { 16 << 20 };
    }

    pub(super) fn finish_fields(&mut self) {
        self.details = 0;
        self.resident.retain(|id| {
            let Some(cache) = self.wraps.get_mut(&**id) else {
                return false;
            };
            if !std::mem::take(&mut cache.used) {
                cache.release();
                return false;
            }
            self.details += cache.bytes();
            true
        });
    }

    fn trim_fields(&mut self, mut available: usize) {
        if self.details <= available {
            return;
        }
        if let Some(id) = &self.typing
            && let Some(index) = self.resident.iter().position(|v| v == id)
        {
            self.resident.swap(0, index);
        }
        self.resident.retain(|id| {
            let Some(field) = self.wraps.get_mut(&**id) else {
                return false;
            };
            let bytes = field.bytes();
            if bytes <= available {
                available -= bytes;
                return true;
            }
            if field.lines.as_ref().is_some_and(|l| l.preedit.is_some()) {
                self.key.revision = 0;
            }
            self.details -= bytes;
            field.release();
            false
        });
    }
}

impl PageLayouts {
    /// 在量取坐标之前按窗口结算已有缓存，优先保证正在编辑和定位的输入框。
    pub(crate) fn field_room(
        &mut self,
        current: Option<&mut PageLayout>,
        priority: bool,
    ) -> (usize, usize) {
        let reserve = if priority { 12 << 20 } else { 0 };
        let mut room = FIELD_BYTES - reserve;
        if let Some(layout) = current {
            layout.trim_fields(room);
            room -= layout.details;
        }
        for layout in self.entries.iter_mut().rev() {
            layout.trim_fields(room);
            room -= layout.details;
        }
        (room + reserve, reserve)
    }

    pub(super) fn evict(&mut self) {
        let (mut space, mut fields) = (LAYOUT_BYTES, FIELD_BYTES);
        // 刚绘制的窗格位于末尾，优先保留较新的布局。
        for layout in self.entries.iter_mut().rev() {
            let mut base = layout.storage
                + bytes(&layout.shown)
                + layout.wraps.capacity() * (size_of::<FieldPaint>() + 128);
            layout.trim_fields(if layout.drawn { fields } else { 0 });
            if layout.drawn && base + layout.details > space && !layout.memo.0.is_empty() {
                layout.memo = PageMemo::default();
                layout.storage -= 16 << 20;
                base -= 16 << 20;
            }
            let charge = base + layout.details;
            // 可见窗格的排版状态随窗格保留，缓存配额只淘汰详细坐标和离屏布局。
            if charge > space && !layout.drawn {
                layout.storage = 0;
            } else {
                space = space.saturating_sub(charge);
                fields -= layout.details;
            }
        }
        self.entries.retain(|layout| layout.storage != 0);
    }
}
