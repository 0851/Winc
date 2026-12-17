//! 差异标题栏上的「打开文件」：在编辑区打开差异对应的工作区文件，停在差异中正在看的那一行。
//! 差异在后台为右侧新开的文件标签，切换过去时同样停在差异中光标所在的那一行。

use super::*;

impl App {
    /// 当前差异或选中的合并差异段所对应的文件。
    pub(in crate::app) fn diff_source_path(&self) -> Option<&Path> {
        let doc = self.editor.active()?;
        match doc.diff.as_deref() {
            Some(view) => view.file_path(),
            None => self.combined_current_path(doc.id),
        }
    }

    /// 打开当前差异或选中的合并差异段对应的工作区文件。
    pub(in crate::app) fn open_diff_file(&mut self) {
        if self.combined_active() {
            if let Some(section) = self.combined_tab().and_then(|tab| tab.current) {
                self.open_combined_file(section);
            }
            return;
        }
        if let Some(path) = self.diff_source_path().map(Path::to_path_buf) {
            self.open_diff_source(&path, self.diff_spot());
        }
    }

    /// 打开工作区文件，定位到差异中的查看位置。
    ///
    /// 光标（含只读光标）在右侧时停在光标处，否则停在右侧屏幕上第一行显示出来的内容（折叠的
    /// 未改动内容不算），这一行在屏幕上的高度不变。历史版本的差异按右侧的行号定位。文件已不在
    /// 工作区中时在状态栏说明。
    pub(in crate::app) fn open_diff_source(
        &mut self,
        path: &Path,
        spot: Option<(usize, usize, f32)>,
    ) {
        if !self.may_be_file(path) {
            self.flash(t!("git-commit-open-deleted"));
            return;
        }
        let Some((line, col, at)) = spot else {
            self.open_path(path);
            return;
        };
        self.open_path_then(path, move |app| {
            let Some(doc) = app.editor.active() else {
                return;
            };
            let text = doc.text();
            let line = line.min(text.line_count().saturating_sub(1));
            let col = col.min(text.line_content(line).slice().len_chars());
            let pos = text.line_col_to_pos(line, col);
            app.scroll_to_line(line, at, false);
            app.select(pos, pos);
        });
    }

    /// 差异为右侧在后台新开了文档 `source`：之后切换到该标签时，使光标所在行在屏幕上的高度与
    /// 它在差异中的高度相同（同 [`Self::open_diff_file`]）。
    ///
    /// 切换过去时才滚动：此时该标签已按编辑区的宽度断行，差异中的光标也可能已经移动。
    pub(super) fn align_source_when_shown(&mut self, source: usize) {
        let Some(diff) = self.editor.active().map(|d| d.id) else {
            return;
        };
        let id = self.editor.documents[source].id;
        let then = move |app: &mut App| app.align_source_with_diff(diff);
        self.disk.loads.then.push((id, Box::new(then)));
    }

    /// 按差异标签 `diff` 滚动当前文档，使光标所在行在屏幕上的高度与它在差异中的高度相同。
    /// 差异标签已关闭时使该行居中。不做平滑滚动：视图应直接出现在该位置。
    fn align_source_with_diff(&mut self, diff: DocumentId) {
        let Some(doc) = self.editor.active() else {
            return;
        };
        let line = doc.text().line_of(doc.selection.head);
        let at = (self.editor.index_of(diff))
            .and_then(|index| self.diff_line_height(index, line))
            .unwrap_or(0.5);
        self.scroll_to_line(line, at, false);
        self.scroll.glide = None;
    }

    /// 当前差异中正在看的位置：（右侧的行，列，这一行在屏幕上的高度占屏高的
    /// 比例）；右侧没有行时为 `None`。
    pub(in crate::app) fn diff_spot(&self) -> Option<(usize, usize, f32)> {
        let index = self.editor.active?;
        let view = self.editor.documents[index].diff.as_deref()?;
        // 光标在右侧：取右侧文档里的光标或右侧的只读光标，屏幕高度按它所在的显示行算。
        let caret = match self.diff_editing_doc(view) {
            Some(source) => Some(source.text().pos_to_line_col(source.selection.head)),
            None => (view.read_caret().filter(|(side, _)| *side == RIGHT))
                .map(|(_, pos)| view.new.text.pos_to_line_col(pos)),
        };
        if let Some((line, col)) = caret {
            return Some((line, col, self.diff_line_height(index, line)?));
        }
        let (top, visible) = self.diff_screen(index)?;
        let rows = &view.rows[RIGHT];
        let shown = (rows.iter().enumerate().skip(top)).find_map(|(row, r)| match r {
            SideRow::Line { line, .. } => Some((row, *line)),
            SideRow::Fold { .. } => None,
        });
        let (row, line) = shown.or_else(|| Some((top, line_of(rows.last()?))))?;
        Some((line, 0, screen_height(row, top, visible)))
    }

    /// 第 `index` 个文档（差异）中右侧第 `line` 行在屏幕上的高度占屏高的比例，该行被折叠时按
    /// 折叠行算。不是差异时为 `None`。
    fn diff_line_height(&self, index: usize, line: usize) -> Option<f32> {
        let view = self.editor.documents.get(index)?.diff.as_deref()?;
        let (top, visible) = self.diff_screen(index)?;
        let rows = &view.rows[RIGHT];
        let row = rows.iter().position(|r| line_of(r) >= line).unwrap_or(top);
        Some(screen_height(row, top, visible))
    }

    /// 第 `index` 个文档（差异）中右侧屏幕上第一个显示行，以及屏高（显示行）。
    fn diff_screen(&self, index: usize) -> Option<(usize, f64)> {
        let doc = self.editor.documents.get(index)?;
        let view = doc.diff.as_deref()?;
        let parts = self.diff_parts(view);
        let visible = f64::from(parts.body.h / self.fonts.line_height).max(1.0);
        let pos = doc.scroll_line.max(0.0);
        let top = view.side_scroll(RIGHT, pos, visible).floor().max(0.0) as usize;
        Some((top, visible))
    }
}

/// 显示行 `row` 的起始行号，折叠行取所折叠的第一行。
fn line_of(row: &SideRow) -> usize {
    match row {
        SideRow::Line { line, .. } => *line,
        SideRow::Fold { lines, .. } => lines.start,
    }
}

/// 屏幕顶部为显示行 `top`、屏高 `visible` 行时，显示行 `row` 的高度占屏高的比例，限制在
/// 屏幕之内且不贴底边。
fn screen_height(row: usize, top: usize, visible: f64) -> f32 {
    ((row as f64 - top as f64) / visible).clamp(0.0, 0.9) as f32
}
