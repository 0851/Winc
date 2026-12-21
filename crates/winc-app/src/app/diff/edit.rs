//! 在差异视图中编辑：按键、输入的文字和编辑命令转给源文档。

use std::path::PathBuf;

use super::*;
use crate::app::input::keyboard::EditorKey;

pub(in crate::app) struct DeferredRevert {
    tab: DocumentId,
    section: Option<u32>,
    path: PathBuf,
    old_path: Option<PathBuf>,
    old: ropey::Rope,
    new: ropey::Rope,
    hunk: usize,
    lines: winc_core::diff::LineHunk,
}

impl DeferredRevert {
    pub(in crate::app) fn new(
        tab: DocumentId,
        section: Option<u32>,
        view: &DiffView,
        hunk: usize,
    ) -> Option<Self> {
        Some(Self {
            tab,
            section,
            path: view.new.path.clone()?,
            old_path: view.old.path.clone(),
            old: view.old.text.clone(),
            new: view.new.text.clone(),
            hunk,
            lines: view.hunks.get(hunk)?.clone(),
        })
    }

    fn still_shown(&self, view: &DiffView) -> bool {
        view.old.path == self.old_path
            && view.old.text == self.old
            && view.new.text == self.new
            && view.hunks.get(self.hunk) == Some(&self.lines)
    }
}

pub(in crate::app) struct DeferredTyping {
    pub(in crate::app) tab: DocumentId,
    pub(in crate::app) section: Option<u32>,
    pub(in crate::app) source: DocumentId,
    pub(in crate::app) path: PathBuf,
    pub(in crate::app) selection: ReadSelection,
    pub(in crate::app) shown: ropey::Rope,
    pub(in crate::app) text: String,
}

fn pending_diff_selection(view: &DiffView) -> Option<ReadSelection> {
    view.read_selection
        .filter(|selection| !view.editing && selection.side == RIGHT)
}

impl App {
    /// 关闭的本机文件没有撤销记录，磁盘内容须与差异一致才写入。
    fn write_closed_diff_hunk(
        &self,
        path: &Path,
        shown: &ropey::Rope,
        range: std::ops::Range<usize>,
        inserted: String,
    ) -> Result<Option<ropey::Rope>, String> {
        let mut doc =
            Document::open(DocumentId(u64::MAX), path.to_owned()).map_err(|e| e.to_string())?;
        if doc.text().rope() != Some(shown) {
            return Err(t!("editor-original-changed").to_owned());
        }
        let private = self.is_user_config(path);
        if private
            && let Some(error) =
                crate::app::settings::diagnostics::user_config_encoding_error(doc.encoding)
        {
            return Err(error.to_owned());
        }
        replace_lines(&mut doc, range, inserted).map_err(str::to_owned)?;
        let written = if private {
            doc.save_private(None)
        } else {
            doc.save()
        };
        written.map_err(|e| e.to_string())?;
        Ok(doc.text().rope().cloned())
    }

    /// 文档 `index` 在后台读好：右侧跟随它的差异标签重新比较，等它读好的替换随之执行。
    pub(in crate::app) fn diff_source_loaded(&mut self, index: usize) {
        let Some(doc) = self.editor.documents.get(index) else {
            return;
        };
        let (source, Some(path)) = (doc.id, doc.path.clone()) else {
            return;
        };
        let tabs: Vec<DocumentId> = (self.editor.documents.iter())
            .filter(|d| d.diff.as_deref().and_then(|v| v.new.path.as_deref()) == Some(&path))
            .map(|d| d.id)
            .collect();
        for id in tabs {
            if let Some(tab) = self.editor.index_of(id) {
                self.sync_diff_source(tab);
            }
        }
        let revert = self
            .diff
            .revert_after_load
            .take_if(|step| step.path == path);
        let typed = self
            .diff
            .type_after_load
            .take_if(|step| step.source == source);
        if revert.is_some() || typed.is_some() {
            let apply = |app: &mut Self| {
                let still_target = |app: &Self, tab, section| {
                    app.combined_inside_id() == section
                        && app.editor.active().is_some_and(|d| {
                            d.id == tab
                                && d.diff.as_deref().and_then(|v| v.new.path.as_ref())
                                    == Some(&path)
                        })
                };
                if let Some(revert) = revert
                    && still_target(app, revert.tab, revert.section)
                {
                    let shown = app.editor.active().and_then(|doc| doc.diff.as_deref());
                    let loaded = app.editor.documents[index].text().rope();
                    if loaded == Some(&revert.new) && shown.is_some_and(|v| revert.still_shown(v)) {
                        app.revert_diff_hunk(revert.hunk);
                    } else {
                        app.flash(t!("editor-original-changed"));
                    }
                }
                if let Some(typed) = typed
                    && typed.path == path
                    && still_target(app, typed.tab, typed.section)
                    && app
                        .editor
                        .active()
                        .and_then(|doc| doc.diff.as_deref())
                        .and_then(pending_diff_selection)
                        == Some(typed.selection)
                {
                    if app.editor.documents[index].text().rope() == Some(&typed.shown) {
                        app.diff_edit_text(&typed.text);
                    } else {
                        app.flash(t!("editor-original-changed"));
                    }
                }
            };
            if self.combined_active() {
                self.in_combined_current(apply);
            } else {
                apply(self);
            }
        }
        self.finish_file_transfer(index);
        self.request_redraw();
    }

    /// 光标在差异右侧时把按键交给右侧的文档，返回是否已处理。
    pub(in crate::app) fn diff_edit_key(&mut self, event: &EditorKey, cmd: bool) -> bool {
        if *event.key == Key::Named(NamedKey::Escape) {
            let Some(view) = self.editor.active_mut().and_then(|d| d.diff.as_deref_mut()) else {
                return false;
            };
            if view.read_selection.take().is_some() {
                self.request_redraw();
                return true;
            }
            if view.editing {
                view.editing = false;
                self.request_redraw();
                return true;
            }
            return false;
        }
        let control = cmd || (cfg!(target_os = "macos") && self.pointer.modifiers.control_key());
        if edits_text(event, control) {
            self.edit_at_read_caret();
            if let Some(text) = event.text.filter(|t| !t.contains(char::is_control)) {
                self.keep_typed_until_loaded(text);
            }
        } else if self.move_read_caret(event.key, cmd) {
            return true;
        }
        self.in_diff_source(|app| app.on_key_editor(event, cmd))
            .is_some()
    }

    /// 光标在差异右侧时把输入法提交的文字交给右侧的文档，返回是否已处理。
    pub(in crate::app) fn diff_edit_text(&mut self, text: &str) -> bool {
        // 「未提交的更改」：交给当前段；没有当前段时不写进标签（它下面是一个空文档）。
        if self.combined_active() {
            self.in_combined_current(|app| app.diff_edit_text(text));
            return true;
        }
        self.edit_at_read_caret();
        self.keep_typed_until_loaded(text);
        let text = text.to_owned();
        self.in_diff_source(|app| app.run(winc_editor::Command::Insert(text)))
            .is_some()
    }

    /// 光标在差异右侧时，把撤销、剪切、粘贴、保存、行操作等编辑命令交给右侧文档。
    ///
    /// 参与转发的命令由 [`Action::edits_in_diff`] 判定；返回 `None` 表示该命令不由右侧处理。
    pub(in crate::app) fn diff_edit_action(&mut self, action: Action) -> Option<bool> {
        use Action::*;
        // 只读一侧有选区时：复制选中的内容，全选则选中该侧的全部内容。
        if let Some(view) = self.editor.active_mut().and_then(|d| d.diff.as_deref_mut())
            && let Some(selection) = view.read_selection
        {
            match action {
                // 没有选中内容时复制只读光标所在的整行（同编辑区）。
                Copy => {
                    match view.read_selected() {
                        Some(text) => self.set_clipboard(text, false),
                        None => {
                            if let Some((side, pos)) = view.read_caret() {
                                let text = &view.side(side).text;
                                let mut line = text.line(text.char_to_line(pos)).to_string();
                                if !line.ends_with(['\n', '\r']) {
                                    line.push('\n');
                                }
                                self.set_clipboard(line, true);
                            }
                        }
                    }
                    return Some(true);
                }
                SelectAll => {
                    let side = selection.side;
                    let range = (0, view.side(side).text.len_chars());
                    view.read_selection = Some(ReadSelection { side, range });
                    self.request_redraw();
                    return Some(true);
                }
                _ => {}
            }
        }
        if action == Action::JumpToBracket && self.jump_diff_read_bracket() {
            return Some(true);
        }
        if !action.edits_in_diff() {
            return None;
        }
        if opens_file(action) {
            self.edit_at_read_caret();
        }
        self.in_diff_source(|app| app.run_action(action))
    }

    /// 右侧的文件尚在读取时记下输入的文字 `text`，读好后写入（见 [`Self::diff_source_loaded`]）。
    fn keep_typed_until_loaded(&mut self, text: &str) {
        let Some(tab) = self.editor.active() else {
            return;
        };
        let Some(view) = tab.diff.as_deref() else {
            return;
        };
        let Some(selection) = pending_diff_selection(view) else {
            return;
        };
        let (id, Some(path)) = (tab.id, view.new.path.clone()) else {
            return;
        };
        let Some(source) = self
            .editor
            .documents
            .iter()
            .find(|d| d.path.as_ref() == Some(&path) && d.is_pending())
            .map(|d| d.id)
        else {
            return;
        };
        let section = self.combined_inside_id();
        match &mut self.diff.type_after_load {
            Some(step)
                if step.tab == id
                    && step.section == section
                    && step.source == source
                    && step.selection == selection
                    && step.shown == view.new.text
                    && step.path == path =>
            {
                step.text.push_str(text);
            }
            slot => {
                *slot = Some(DeferredTyping {
                    tab: id,
                    section,
                    source,
                    path,
                    selection,
                    shown: view.new.text.clone(),
                    text: text.to_owned(),
                });
            }
        }
    }

    /// 差异 `index` 右侧的文件是否已在编辑器中打开并读好。
    pub(super) fn diff_source_open(&mut self, index: usize) -> bool {
        let path = (self.editor.documents.get(index))
            .and_then(|d| d.diff.as_deref())
            .and_then(|v| v.new.path.clone());
        path.is_some_and(|path| self.diff_source(&path, false).is_some())
    }

    /// 在只读光标处开始编辑：打开右侧文件，并把只读的选区放到文档中的相同位置。
    ///
    /// 在输入文字、编辑按键和修改文字的命令之前调用：在差异中点击、选择、查找与跳转都不打开
    /// 文件，用户开始修改时才打开。光标不在可编辑的右侧或文件无法打开时不做任何操作。
    pub(in crate::app) fn edit_at_read_caret(&mut self) {
        let Some(view) = self.editor.active().and_then(|d| d.diff.as_deref()) else {
            return;
        };
        let (Some(read), Some(path), false) = (
            view.read_selection.filter(|s| s.side == RIGHT),
            view.new.path.clone(),
            view.editing,
        ) else {
            return;
        };
        let text = &view.new.text;
        let line_col = |pos: usize| {
            let pos = pos.min(text.len_chars());
            let line = text.char_to_line(pos);
            (line, pos - text.line_to_char(line))
        };
        let (anchor, head) = (line_col(read.range.0), line_col(read.range.1));
        let Some(source) = self.diff_source(&path, true) else {
            return;
        };
        let doc = &mut self.editor.documents[source];
        let at = |(line, col)| doc.text().line_col_to_pos(line, col);
        let selection = Selection::new(at(anchor), at(head));
        doc.collapse_selections();
        doc.selection = selection;
        doc.goal_cell = None;
        if let Some(view) = self.editor.active_mut().and_then(|d| d.diff.as_deref_mut()) {
            view.editing = true;
            view.read_selection = None;
        }
    }
}

/// 光标是右侧的只读光标时，命令 `action` 是否先打开右侧的文件：修改文字与添加光标的命令打开，
/// 保存、撤销、复制、全选以及只移动光标或改变选区的命令不打开。
fn opens_file(action: Action) -> bool {
    use Action::*;
    !matches!(
        action,
        Save | SaveWithoutFormatting
            | Undo
            | Redo
            | Copy
            | SelectAll
            | CursorLineStart
            | CursorLineEnd
            | CursorParagraphUp
            | CursorParagraphDown
            | SelectParagraphUp
            | SelectParagraphDown
            | ExpandSelection
            | ShrinkSelection
            | SelectLine
            | RemoveSecondaryCursors
            | CursorUndo
            | CursorRedo
            | JumpToBracket
    )
}

impl App {
    /// 用左侧内容替换右侧第 `hunk` 段改动。
    ///
    /// 文件已打开时修改编辑器中的文档，⌘Z 可撤销，保存仍然可用；未打开时直接写回磁盘，
    /// 不为这一处修改额外打开标签。
    pub(in crate::app) fn revert_diff_hunk(&mut self, hunk: usize) {
        let Some(index) = self.editor.active else {
            return;
        };
        // 点击时看到的是重算之前的各段：重算后同一序号换成了另一段时不替换。
        let drawn = |app: &Self| {
            let view = app.editor.documents[index].diff.as_deref()?;
            view.hunks.get(hunk).cloned()
        };
        let clicked = drawn(self);
        self.sync_diff(index, true);
        if clicked.is_none() || drawn(self) != clicked {
            return;
        }
        let Some(view) = self.editor.documents[index].diff.as_deref() else {
            return;
        };
        let (Some(path), Some(h)) = (view.new.path.clone(), view.hunks.get(hunk).cloned()) else {
            return;
        };
        let inserted = view.old_lines(hunk);
        // 差异右侧显示的那份内容：行号是按它算的。
        let shown = view.new.text.clone();
        // 记录该段改动首行与视图顶部的距离，替换后使该行停留在原位置。
        let offset = view.hunk_rows[RIGHT][hunk].start as f64
            - view.row_at(RIGHT, self.editor.documents[index].scroll_line);
        let doc_id = self.editor.documents[index].id;
        let fade = DiffFade {
            doc: doc_id,
            left: h.old.clone(),
            right: h.new.start..h.new.start + h.old.len(),
            kind: HunkKind::of(&h),
            clock: Clock::new(REPLACE_FADE),
        };
        match self.diff_source(&path, false) {
            Some(source) => {
                if let Err(reason) =
                    replace_lines(&mut self.editor.documents[source], h.new, inserted)
                {
                    self.flash(reason);
                    return;
                }
                self.sync_diff(index, true);
            }
            // 远端文件在后台读入文档，读好后经文档替换（见 `diff_source_loaded`）。
            None if winc_backend::is_remote(&path) => {
                let section = self.combined_inside_id();
                self.diff.revert_after_load = self.editor.documents[index]
                    .diff
                    .as_deref()
                    .and_then(|view| DeferredRevert::new(doc_id, section, view, hunk));
                self.diff_source(&path, true);
                return;
            }
            None => {
                let written = self.write_closed_diff_hunk(&path, &shown, h.new, inserted);
                match written {
                    Ok(rope) => {
                        if let Some((view, rope)) =
                            self.editor.documents[index].diff.as_deref_mut().zip(rope)
                        {
                            view.set_new_text(rope);
                        }
                    }
                    Err(e) => {
                        self.notify(NoticeKind::Error, t!("git-diff-revert-failed", error = e));
                        return;
                    }
                }
            }
        }
        // 替换后这些行不再有改动，会被折入「n 行未改动」：只保持这些行及其上下相邻的行展开，
        // 其余仍然折叠；视图位置不变，替换后的行仍在原处。
        if let Some(doc) = self.editor.documents.get_mut(index)
            && let Some(view) = doc.diff.as_deref_mut()
        {
            view.pin_new(fade.right.clone());
            let row = view.row_of_new(fade.right.start) as f64 - offset;
            let row = view.pos_of(RIGHT, row.max(0.0));
            set_scroll_line(doc, row);
        }
        self.clamp_scroll();
        // 被替换的改动不立即失去颜色，而是在原处淡出；动态效果关闭时不显示淡出。
        self.diff.fade = self
            .clock(REPLACE_FADE)
            .map(|clock| DiffFade { clock, ..fade });
        self.flash(t!("git-change-reverted"));
        self.request_redraw();
    }

    /// 在差异标签中执行「回滚光标处的改动」。
    ///
    /// 光标在右侧时回滚光标所在的改动，否则回滚视口第四行所在的改动。
    pub(in crate::app) fn revert_diff_hunk_here(&mut self) {
        let Some(index) = self.editor.active else {
            return;
        };
        self.sync_diff_source(index);
        let hunk = match self.diff_caret_line(index) {
            Some(_) => self.diff_caret_hunk(),
            None => {
                let doc = &self.editor.documents[index];
                doc.diff
                    .as_deref()
                    .and_then(|v| v.hunk_at_pos(doc.scroll_line.max(0.0) + 3.0))
            }
        };
        match hunk {
            Some(hunk) => self.revert_diff_hunk(hunk),
            None => self.flash(t!("git-diff-none-at-caret")),
        }
    }

    /// 返回右侧光标所在改动的序号；光标不在右侧或不在改动上时为 `None`。
    pub(in crate::app) fn diff_caret_hunk(&self) -> Option<usize> {
        let index = self.editor.active?;
        let line = self.diff_caret_line(index)?;
        let view = self.editor.documents[index].diff.as_deref()?;
        view.hunks
            .iter()
            .position(|h| h.new.contains(&line) || (h.new.is_empty() && h.new.start == line))
    }
}
