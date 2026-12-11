//! 代码插件给出的改动标记：`winc/setFileMarks` 标记文件，`winc/setLineMarks` 标记文档中的行。
//!
//! 文件标记保存在进程的记录中，进程停止时随之清空，同一文件上优先于 Git 的状态。行标记按文档
//! 保存，文档关闭或进程停止时去掉，有行标记的文档不再绘制 Git 和未保存修改的改动标记。没有代码
//! 插件进程时文件树和边栏只多一次空表的查询。

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use winc_backend::Target;
use winc_core::diff::LineHunk;
use winc_editor::git::Change;

use super::messages::{Inbound, MAX_INTEGER, Reason, integer};
use super::place::{FileRef, read_file_ref};
use super::*;
use crate::app::lsp::Shift;

/// 一条消息中最多的标记数。
const MAX_PER_MESSAGE: usize = 10_000;
/// 一个插件最多保存的文件标记数，更多的被拒绝并写入输出记录。
const MAX_FILE_MARKS: usize = 100_000;

/// 一个文件的标记。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::app) enum FileMark {
    /// 与 Git 状态相同的改动。
    Change(Change),
    /// 不受版本管理，文件树中用淡色绘制，其下的各项同样处理。
    Ignored,
}

/// 读取文件标记的种类。
fn file_kind(kind: &str) -> Option<FileMark> {
    let change = match kind {
        "added" => Change::Added,
        "modified" => Change::Modified,
        "deleted" => Change::Deleted,
        "renamed" => Change::Renamed,
        "untracked" => Change::Untracked,
        "conflict" => Change::Conflicted,
        "ignored" => return Some(FileMark::Ignored),
        _ => return None,
    };
    Some(FileMark::Change(change))
}

/// 行标记的种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LineKind {
    /// 新加的行。
    Added,
    /// 修改过的行。
    Modified,
    /// 在这一行之上删去了行。
    Deleted,
}

/// `winc/setFileMarks` 的内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FileMarksUpdate {
    /// 各文件及其标记，尚未换算为编辑器中的路径。
    marks: Vec<(FileRef, FileMark)>,
    /// 是否先清空此前的标记。
    replace: bool,
}

/// `winc/setLineMarks` 的内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LineMarksUpdate {
    /// 文档标识。
    document: u64,
    /// 标记对应的文档版本。
    revision: u64,
    /// 各标记：开始行和结束行（从 1 起，含结束行）与种类。
    marks: Vec<(usize, usize, LineKind)>,
}

/// 读取 `params` 中名为 `field` 的标记列表，至多 [`MAX_PER_MESSAGE`] 项。
fn mark_list<'a>(
    params: &'a Json,
    method: &'static str,
    field: &'static str,
) -> Result<&'a [Json], Reason> {
    (params.get(field).and_then(Json::as_array))
        .filter(|marks| marks.len() <= MAX_PER_MESSAGE)
        .ok_or(Reason::BadParams { method, field })
}

/// 读取 `winc/setFileMarks` 的参数。
pub(super) fn set_file_marks(params: &Json) -> Result<Inbound, Reason> {
    const METHOD: &str = "winc/setFileMarks";
    let bad = |field| Reason::BadParams {
        method: METHOD,
        field,
    };
    let marks = (mark_list(params, METHOD, "marks")?.iter())
        .map(|mark| {
            let kind = mark.get("kind").and_then(Json::as_str).and_then(file_kind);
            let kind = kind.ok_or_else(|| bad("marks"))?;
            Ok((read_file_ref(mark, METHOD, Some("marks"))?, kind))
        })
        .collect::<Result<Vec<_>, Reason>>()?;
    let replace = match params.get("replace") {
        None | Some(Json::Null) => false,
        Some(Json::Bool(replace)) => *replace,
        Some(_) => return Err(bad("replace")),
    };
    Ok(Inbound::SetFileMarks(FileMarksUpdate { marks, replace }))
}

/// 读取 `winc/setLineMarks` 的参数。删去行的标记不看结束行。
pub(super) fn set_line_marks(params: &Json) -> Result<Inbound, Reason> {
    const METHOD: &str = "winc/setLineMarks";
    let bad = |field| Reason::BadParams {
        method: METHOD,
        field,
    };
    let document =
        integer(params.get("document"), 0.0, MAX_INTEGER).ok_or_else(|| bad("document"))?;
    let revision =
        integer(params.get("revision"), 0.0, MAX_INTEGER).ok_or_else(|| bad("revision"))?;
    let marks = (mark_list(params, METHOD, "marks")?.iter())
        .map(|mark| {
            let line = |key| integer(mark.get(key), 1.0, MAX_INTEGER).map(|n| n as usize);
            let kind = match mark.get("kind").and_then(Json::as_str) {
                Some("added") => LineKind::Added,
                Some("modified") => LineKind::Modified,
                Some("deleted") => LineKind::Deleted,
                _ => return Err(bad("marks")),
            };
            let start = line("start").ok_or_else(|| bad("marks"))?;
            let end = match kind {
                LineKind::Deleted => start,
                _ => line("end")
                    .filter(|&end| end >= start)
                    .ok_or_else(|| bad("marks"))?,
            };
            Ok((start, end, kind))
        })
        .collect::<Result<Vec<_>, Reason>>()?;
    Ok(Inbound::SetLineMarks(LineMarksUpdate {
        document,
        revision,
        marks,
    }))
}

/// 一个插件给出的文件标记，以及由此得出的各级目录的状态。
#[derive(Debug, Default)]
pub(super) struct FileMarks {
    /// 各文件的标记。
    files: HashMap<PathBuf, FileMark>,
    /// 各级目录中最显眼的改动，删除的文件和不受版本管理的文件不计入，到工作区根目录为止。
    folders: HashMap<PathBuf, Change>,
    /// `files` 中不受版本管理的标记数。
    ignored: usize,
}

impl FileMarks {
    /// 标记的文件数。
    pub(super) fn len(&self) -> usize {
        self.files.len()
    }

    /// `path` 的标记：文件自己的标记，没有时为其下各项中最显眼的改动。
    fn get(&self, path: &Path) -> Option<FileMark> {
        (self.files.get(path).copied())
            .or_else(|| self.folders.get(path).copied().map(FileMark::Change))
    }

    /// `path` 的某一级上级目录是否标记为不受版本管理。
    fn ignored_above(&self, path: &Path) -> bool {
        self.ignored > 0
            && (path.ancestors().skip(1)).any(|dir| self.files.get(dir) == Some(&FileMark::Ignored))
    }

    /// 加入标记 `marks`，`replace` 为真时先清空此前的标记。目录的状态计到根目录 `root` 为止，
    /// 没有根目录时目录没有状态。返回标记是否有变化和因数量上限被拒绝的标记数。
    fn apply(
        &mut self,
        marks: Vec<(PathBuf, FileMark)>,
        replace: bool,
        root: Option<&Path>,
    ) -> (bool, usize) {
        let mut changed = replace && !self.files.is_empty();
        let mut rebuild = replace;
        if replace {
            self.files.clear();
            self.ignored = 0;
        }
        let (mut refused, mut added) = (0, Vec::new());
        for (path, mark) in marks {
            let ignored = |mark: FileMark| usize::from(mark == FileMark::Ignored);
            let full = self.files.len() >= MAX_FILE_MARKS;
            match self.files.get_mut(&path) {
                Some(old) if *old == mark => {}
                Some(old) => {
                    self.ignored = self.ignored - ignored(*old) + ignored(mark);
                    *old = mark;
                    (changed, rebuild) = (true, true);
                }
                None if full => refused += 1,
                None => {
                    self.ignored += ignored(mark);
                    self.files.insert(path.clone(), mark);
                    added.push((path, mark));
                    changed = true;
                }
            }
        }
        if rebuild {
            self.folders.clear();
            let all: Vec<_> = (self.files.iter())
                .map(|(path, mark)| (path.clone(), *mark))
                .collect();
            added = all;
        }
        for (path, mark) in added {
            lift(&mut self.folders, &path, mark, root);
        }
        (changed, refused)
    }
}

/// 把文件 `path` 的标记 `mark` 计入各级上级目录，到根目录 `root` 为止。上级已有同样显眼或
/// 更显眼的状态时再往上的各级也已经有了。
fn lift(folders: &mut HashMap<PathBuf, Change>, path: &Path, mark: FileMark, root: Option<&Path>) {
    let (FileMark::Change(change), Some(root)) = (mark, root) else {
        return;
    };
    if change == Change::Deleted {
        return;
    }
    for dir in path.ancestors().skip(1) {
        if !dir.starts_with(root) {
            break;
        }
        match folders.get_mut(dir) {
            Some(slot) if *slot >= change => break,
            Some(slot) => *slot = change,
            None => {
                folders.insert(dir.to_path_buf(), change);
            }
        }
        if dir == root {
            break;
        }
    }
}

/// 一个插件为一个文档给出的行标记。
#[derive(Debug)]
pub(super) struct LineMarks {
    /// 给出标记的插件。
    plugin: String,
    /// 标记对应的文档版本。
    revision: u64,
    /// 该版本文本的行数。
    lines: usize,
    /// 按位置排列的各段改动，旧文本一侧只用来区分新增、修改和删除。
    hunks: Vec<LineHunk>,
}

/// 去掉插件 `plugin` 为文档 `id` 给出的行标记。
pub(super) fn forget_line_marks(
    marks: &mut HashMap<DocumentId, LineMarks>,
    id: DocumentId,
    plugin: &str,
) {
    if marks.get(&id).is_some_and(|marks| marks.plugin == plugin) {
        marks.remove(&id);
    }
}

/// 把标记版本中的一段改动 `hunk` 按其后的修改 `shift` 移到当前文本，碰到修改的改动为 `None`。
fn shifted(hunk: &LineHunk, shift: &Shift) -> Option<LineHunk> {
    let whole = |line| match shift.forward(line) {
        Some((moved, usize::MAX)) => Some(moved),
        _ => None,
    };
    let start = whole(hunk.new.start)?;
    let end = match hunk.new.is_empty() {
        true => start,
        false => whole(hunk.new.end - 1)? + 1,
    };
    let edited = shift.edited();
    let touched = match start == end {
        true => edited.contains(&start),
        false => start < edited.end && edited.start < end,
    };
    (!touched && end - start == hunk.new.len()).then(|| LineHunk {
        old: hunk.old.clone(),
        new: start..end,
    })
}

impl App {
    /// 插件为 `path` 给出的标记，几个插件都有时取先运行的插件的。
    fn plugin_file_mark(&self, path: &Path) -> Option<FileMark> {
        let plugins = self.plugins.as_ref()?;
        (plugins.code.running.values()).find_map(|process| process.marks.get(path))
    }

    /// 文件树、标签标题中 `path` 显示的改动：插件给出的标记优先，其次是 Git 的状态。
    pub(crate) fn file_change(&self, path: &Path) -> Option<Change> {
        match self.plugin_file_mark(path) {
            Some(FileMark::Change(change)) => Some(change),
            Some(FileMark::Ignored) => None,
            None => self.git.change_of(path),
        }
    }

    /// `path` 是否不受版本管理：插件给出的标记优先，其次是 Git 的忽略规则。
    pub(crate) fn file_ignored(&self, path: &Path) -> bool {
        match self.plugin_file_mark(path) {
            Some(mark) => mark == FileMark::Ignored,
            None => {
                let plugins = self.plugins.as_ref();
                let running = plugins.into_iter().flat_map(|p| p.code.running.values());
                running
                    .into_iter()
                    .any(|process| process.marks.ignored_above(path))
                    || self.git.is_ignored(path)
            }
        }
    }

    /// 按 `update` 设置插件 `plugin` 的文件标记。本机的相对路径相对于本机的工作区根目录，远端
    /// 的位置须在本窗口工作区所在的主机上。无法换算的位置和超出数量上限的标记写入输出记录。
    pub(super) fn code_set_file_marks(&mut self, plugin: &str, update: FileMarksUpdate) {
        let root = self.editor.root().map(Path::to_path_buf);
        let host = root
            .as_deref()
            .and_then(winc_backend::locate)
            .map(|at| at.target);
        let local = root
            .as_deref()
            .filter(|root| !winc_backend::is_remote(root));
        let mut unreachable = 0;
        let marks: Vec<(PathBuf, FileMark)> = (update.marks.into_iter())
            .filter_map(|(file, mark)| {
                let path = match file {
                    FileRef::Local(path) => {
                        let path =
                            local.map_or_else(|| PathBuf::from(&path), |root| root.join(&path));
                        Some(path).filter(|path| path.is_absolute())
                    }
                    FileRef::Remote { host: at, path } => (Target::new(&at))
                        .filter(|target| host.as_ref() == Some(target))
                        .map(|target| winc_backend::virtual_path(&target, path.as_bytes())),
                };
                unreachable += usize::from(path.is_none());
                Some((path?, mark))
            })
            .collect();
        if unreachable > 0 {
            let text = t!("plugin-log-code-marks-unreachable", count = unreachable);
            self.code_log(plugin, &text);
        }
        let process = (self.plugins.as_mut()).and_then(|p| p.code.running.get_mut(plugin));
        let Some(process) = process else {
            return;
        };
        let (changed, refused) = process.marks.apply(marks, update.replace, root.as_deref());
        if refused > 0 {
            let text = t!(
                "plugin-log-code-marks-full",
                count = refused,
                limit = MAX_FILE_MARKS
            );
            self.code_log(plugin, &text);
        }
        if changed {
            self.code_marks_changed();
        }
    }

    /// 文件标记变了：记下标记总数并重绘。
    fn code_marks_changed(&mut self) {
        if let Some(plugins) = self.plugins.as_mut() {
            let code = &mut plugins.code;
            code.marks_count = code.running.values().map(|p| p.marks.len()).sum();
        }
        self.request_redraw();
    }

    /// 文件标记的总数变化时（例如进程停止后它的标记被清空）重绘。
    pub(super) fn code_marks_tick(&mut self) {
        let Some(plugins) = self.plugins.as_ref() else {
            return;
        };
        let code = &plugins.code;
        let count: usize = code.running.values().map(|p| p.marks.len()).sum();
        if count != code.marks_count {
            self.code_marks_changed();
        }
    }

    /// 以插件 `plugin` 按 `update` 给出的行标记替换文档此前的行标记。版本须是最近发给插件的
    /// 版本之一，否则忽略。超出该版本行数的标记被略去。插件没有跟踪该文档时写入输出记录。
    pub(super) fn code_set_line_marks(&mut self, plugin: &str, update: LineMarksUpdate) {
        let id = DocumentId(update.document);
        let Some(plugins) = self.plugins.as_mut() else {
            return;
        };
        let followed = (plugins.code.running.get(plugin))
            .and_then(|process| process.followed.get(&id))
            .filter(|_| self.editor.document(id).is_some());
        let Some(followed) = followed else {
            let text = t!(
                "plugin-log-code-marks-unfollowed",
                document = update.document
            );
            return self.code_log(plugin, &text);
        };
        let sent = followed.sent.iter().find(|&&(at, _)| at == update.revision);
        let Some(&(_, count)) = sent else {
            return;
        };
        let mut hunks: Vec<LineHunk> = (update.marks.into_iter())
            .filter_map(|(start, end, kind)| {
                let (old, new) = match kind {
                    LineKind::Deleted if start <= count + 1 => (0..1, start - 1..start - 1),
                    LineKind::Deleted => return None,
                    _ if start > count => return None,
                    LineKind::Added => (0..0, start - 1..end.min(count)),
                    LineKind::Modified => (0..1, start - 1..end.min(count)),
                };
                Some(LineHunk { old, new })
            })
            .collect();
        hunks.sort_by_key(|hunk| (hunk.new.start, hunk.new.end));
        let marks = LineMarks {
            plugin: plugin.to_owned(),
            revision: update.revision,
            lines: count,
            hunks,
        };
        plugins.code.line_marks.insert(id, marks);
        self.request_redraw();
    }

    /// 文档 `id` 是否有插件给出的行标记。
    pub(crate) fn has_plugin_line_marks(&self, id: DocumentId) -> bool {
        (self.plugins.as_ref()).is_some_and(|p| p.code.line_marks.contains_key(&id))
    }

    /// 文档 `id` 在边栏中绘制的插件行标记，没有时为 `None`。标记的版本落后时按其后的修改移动，
    /// 碰到修改的标记不绘制，无法换算时为空。
    pub(crate) fn plugin_line_hunks(&self, id: DocumentId) -> Option<Cow<'_, [LineHunk]>> {
        let marks = self.plugins.as_ref()?.code.line_marks.get(&id)?;
        let doc = self.editor.document(id)?;
        if marks.revision == doc.revision {
            return Some(Cow::Borrowed(&marks.hunks));
        }
        let shift = (doc.byte_span_since(marks.revision))
            .and_then(|edit| Shift::new(doc.text().rope()?, &edit, marks.lines));
        let Some(shift) = shift else {
            return Some(Cow::Borrowed(&[]));
        };
        let moved = (marks.hunks.iter()).filter_map(|hunk| shifted(hunk, &shift));
        Some(Cow::Owned(moved.collect()))
    }
}
