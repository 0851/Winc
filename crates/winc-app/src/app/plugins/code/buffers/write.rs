//! `winc/writeFile` 与 `winc/rejectChanges` 经缓冲区写入：解析并核对路径、读出文件、应用差异
//! 并保存。
//!
//! 请求按到达的顺序逐个执行。工作线程解析路径、读文件并计算摘要，界面线程再把文字差异
//! 作为一个撤销单元应用到文档，保存之后才应答。

use std::borrow::Cow;
use std::ffi::OsStr;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use sha2::{Digest, Sha256};
use winc_core::{EditKind, LineEnding, Selection, Transaction};
use winc_editor::{Content, Document, Opened};

use super::changes::{Saved, digest};
use super::*;
use crate::app::plugins::code::editor::{DOCUMENT_CHANGED, READ_ONLY};

/// 同时排队的写入请求数的上限。
const MAX_QUEUE: usize = host::MAX_JOBS;
/// 每批最多预读四个文件，避免一次持有整个工作区中待恢复的文本。
const BATCH_FILES: usize = 4;

/// 请求失败时的错误码和说明。
type Failure = (i32, String);

/// 返回路径 `path` 在说明中的写法。
pub(super) fn shown(path: &Path) -> String {
    winc_backend::display(path).unwrap_or_else(|| path.to_string_lossy().into_owned())
}

/// 工作线程读到的文件。
enum Disk {
    /// 文件存在，内容是可以编辑的文本。
    Text(Opened),
    /// 文件尚不存在，所在的目录已建好。
    Missing(Opened),
    /// 文件不能写入，值为原因。
    Failed(Failure),
    /// 已核对待删除文件，释放读取时的临时缓冲区。
    Remove,
}

/// 工作线程对路径的处理。
#[derive(Clone, Copy)]
enum Mode {
    /// 读出文件，文件不存在时建好所在的目录，路径不得经过 `.git`。
    Write,
    /// 与 `Write` 相同，但允许路径经过 `.git`，用于恢复已记录的文件。
    Restore,
    /// 核对文件后删除。
    Remove,
}

/// 工作线程核对过的路径和读到的文件。
pub(super) struct Resolved {
    /// 解析了符号链接、位于工作区内的路径。
    pub(super) path: PathBuf,
    disk: Disk,
    digest: Option<[u8; 32]>,
}

fn changed() -> Failure {
    (
        DOCUMENT_CHANGED,
        t!("plugin-log-code-document-changed").to_owned(),
    )
}

impl Resolved {
    /// 后台核对文字，应用前再检查磁盘版本和当前缓冲区。
    pub(super) fn check(
        &self,
        path: &Path,
        saved: Saved,
        open: Option<&Document>,
    ) -> Result<(), Failure> {
        if self.path != path || open.is_some_and(|doc| !saved.matches(doc)) {
            return Err(changed());
        }
        match winc_backend::fs::metadata(path) {
            Ok(meta)
                if meta.is_file()
                    && (meta.modified, meta.len) == saved.stamp
                    && self.digest == Some(saved.digest) =>
            {
                Ok(())
            }
            Err(e) if winc_backend::fs::is_absent(&e) && matches!(self.disk, Disk::Remove) => {
                Ok(())
            }
            Err(e) if !winc_backend::fs::is_absent(&e) => Err(host::io_failure(path, &e)),
            _ => Err(changed()),
        }
    }
}

/// 一次只保留一批已读文件。后续批次由界面线程应用本批结果后再启动。
struct Started {
    root: PathBuf,
    remaining: std::vec::IntoIter<(PathBuf, Mode)>,
    first: Option<Failure>,
    result: Receiver<Prepared>,
}

enum Prepared {
    Write(Result<Box<(Resolved, Written)>, Failure>),
    Reject(Vec<(PathBuf, Result<Resolved, Failure>)>),
}

/// 与实际使用的换行符一起核对，通常无需在界面线程再次转换或计算摘要。
struct Written {
    text: String,
    ending: LineEnding,
    digest: [u8; 32],
}

impl Written {
    fn new(text: String, ending: LineEnding) -> Self {
        let text = match unify(&text, ending.as_str()) {
            Cow::Borrowed(_) => text,
            Cow::Owned(text) => text,
        };
        let digest = Sha256::digest(text.as_bytes()).into();
        Self {
            text,
            ending,
            digest,
        }
    }
}

/// 排队等待执行的请求内容。
pub(super) enum Kind {
    /// `winc/writeFile`。
    Write { file: FileRef, text: String },
    /// `winc/rejectChanges`，`None` 表示全部。
    Reject(Option<Vec<FileRef>>),
}

/// 排队等待执行的一次请求。
pub(in crate::app::plugins::code) struct Writing {
    id: Json,
    method: &'static str,
    receipt: workspace::Receipt,
    kind: Kind,
    started: Option<Started>,
}

/// 路径在工作区之外时的说明。
fn outside(path: &Path) -> Failure {
    let target = shown(path);
    (
        host::DENIED,
        t!("plugin-log-code-outside-workspace", target = target),
    )
}

/// 路径经过 `.git` 目录时的说明。
fn in_git_folder(path: &Path) -> Failure {
    let target = shown(path);
    (
        host::DENIED,
        t!("plugin-log-code-in-git-folder", target = target),
    )
}

/// 工作区内的相对路径 `relative` 是否有名为 `.git` 的部分。macOS 与 Windows 的文件系统默认
/// 不区分大小写，在这两个平台上忽略大小写。
fn touches_git(relative: &Path) -> bool {
    let folded = cfg!(any(target_os = "macos", windows));
    relative.components().any(|part| {
        let name = part.as_os_str();
        name == ".git" || (folded && name.eq_ignore_ascii_case(".git"))
    })
}

/// 文件不是可以编辑的文本文件时的说明。
fn not_text(path: &Path) -> Failure {
    let target = shown(path);
    (NOT_TEXT, t!("plugin-log-code-not-text", target = target))
}

/// 解析 `path` 中已有的部分，不存在的部分原样接在后面。已有的部分经过符号链接解析，悬空的
/// 符号链接不接受。
fn resolve(path: &Path) -> io::Result<PathBuf> {
    let mut tail: Vec<&OsStr> = Vec::new();
    let mut head = path;
    loop {
        match winc_config::files::canonicalize(head) {
            Ok(mut real) => {
                real.extend(tail.iter().rev());
                return Ok(real);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if winc_backend::fs::symlink_metadata(head).is_ok() {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
                tail.push(head.file_name().ok_or(error)?);
                head = head.parent().ok_or(io::ErrorKind::NotFound)?;
            }
            Err(error) => return Err(error),
        }
    }
}

/// 核对 `path` 在工作区 `root` 之内，`mode` 为 `Write` 或 `Restore` 时读出文件，文件不存在则建好
/// 所在的目录。`Write` 还拒绝经过 `.git` 的路径，防止写入 git 钩子。在工作线程上调用。
fn prepare(path: &Path, root: &Path, mode: Mode) -> Result<Resolved, Failure> {
    if path.components().any(|part| part == Component::ParentDir) {
        return Err(outside(path));
    }
    let root = winc_config::files::canonicalize(root).map_err(|_| outside(path))?;
    let real = resolve(path).map_err(|error| match error.kind() {
        io::ErrorKind::PermissionDenied => outside(path),
        _ => host::io_failure(path, &error),
    })?;
    if real == root || !real.starts_with(&root) {
        return Err(outside(path));
    }
    if matches!(mode, Mode::Write) && real.strip_prefix(&root).is_ok_and(touches_git) {
        return Err(in_git_folder(path));
    }
    let disk = match winc_backend::fs::metadata(&real) {
        Ok(meta) if meta.is_file() && meta.len <= PLUGIN_TEXT_LIMIT as u64 => {
            let opened = Document::read_any(&real);
            match opened.editable_rope() {
                Some(_) => Disk::Text(opened),
                None => Disk::Failed(not_text(&real)),
            }
        }
        Ok(meta) if meta.is_file() => Disk::Failed((
            host::TOO_LARGE,
            t!("plugin-log-code-file-too-large").to_owned(),
        )),
        Ok(_) => Disk::Failed(not_text(&real)),
        Err(error) if winc_backend::fs::is_absent(&error) => {
            if !matches!(mode, Mode::Write) {
                return if matches!(mode, Mode::Remove) {
                    Ok(Resolved {
                        path: real,
                        disk: Disk::Remove,
                        digest: None,
                    })
                } else {
                    Err(changed())
                };
            }
            if let Some(dir) = real.parent() {
                winc_backend::fs::create_dir_all(dir).map_err(|e| host::io_failure(dir, &e))?;
            }
            Disk::Missing(Document::read_any(&real))
        }
        Err(error) => return Err(host::io_failure(&real, &error)),
    };
    let digest = match &disk {
        Disk::Text(opened) => opened.editable_rope().map(digest),
        _ => None,
    };
    let disk = if matches!(mode, Mode::Remove) {
        Disk::Remove
    } else {
        disk
    };
    Ok(Resolved {
        path: real,
        disk,
        digest,
    })
}

/// 把 `text` 中的换行符都换成 `ending`。
fn unify<'a>(text: &'a str, ending: &str) -> Cow<'a, str> {
    if !text.contains('\r') && ending == "\n" {
        return Cow::Borrowed(text);
    }
    let unified = text.replace("\r\n", "\n").replace('\r', "\n");
    Cow::Owned(unified.replace('\n', ending))
}

/// 检查文档 `doc` 可以按文本写入。
fn check_open(doc: &Document) -> Result<(), Failure> {
    let target = doc.path.as_deref().map(shown).unwrap_or_default();
    if !text_document(doc) {
        return Err((NOT_TEXT, t!("plugin-log-code-not-text", target = target)));
    }
    if let Some(reason) = doc.readonly_reason() {
        return Err((READ_ONLY, reason.to_owned()));
    }
    if doc.in_provisional() {
        return Err(changed());
    }
    let large = match doc.text() {
        Content::Rope(rope) => rope.len_bytes() > PLUGIN_TEXT_LIMIT,
        Content::Large(_) => true,
    };
    if large {
        let text = t!("plugin-log-code-document-too-large").to_owned();
        return Err((host::TOO_LARGE, text));
    }
    Ok(())
}

/// 把文档 `doc` 的 `old` 换成 `new`，作为一个撤销单元，选区随原文本移动。
fn replace_text(doc: &mut Document, old: &str, new: &str) {
    let changes = winc_core::diff::line_changes(old, new);
    if changes.is_empty() {
        return;
    }
    let before = doc.selection;
    let mapped = winc_core::diff::map_positions(&changes, &[before.anchor, before.head]);
    let after = Selection::new(mapped[0], mapped[1]);
    let mut transaction = Transaction::new(changes, before, after, EditKind::Other);
    transaction.extra_before = doc.extra_selections().to_vec();
    doc.history.seal();
    doc.apply(transaction);
    doc.history.seal();
}

impl App {
    /// 把插件 `plugin` 的请求 `kind` 排入队列，`call` 为请求的标识和方法名。
    pub(super) fn code_queue(
        &mut self,
        plugin: &str,
        (id, method): (Json, &'static str),
        kind: Kind,
        receipt: &workspace::Receipt,
    ) {
        let Some(process) = (self.plugins.as_mut()).and_then(|p| p.code.running.get_mut(plugin))
        else {
            return;
        };
        if process.writing.len() >= MAX_QUEUE {
            let text = t!("plugin-log-code-busy", count = MAX_QUEUE);
            return self.code_answer(plugin, id, method, Err((host::BUSY, text)));
        }
        process.writing.push_back(Writing {
            id,
            method,
            receipt: receipt.clone(),
            kind,
            started: None,
        });
        self.code_take_writes(plugin);
    }

    /// 启动排在最前面的写入，取走已读好文件的写入并应用。
    pub(in crate::app::plugins::code) fn code_take_writes(&mut self, plugin: &str) {
        for _ in 0..=2 * MAX_QUEUE {
            let process = (self.plugins.as_mut()).and_then(|p| p.code.running.get_mut(plugin));
            let Some(process) = process.filter(|process| process.running()) else {
                return;
            };
            let Some(mut job) = process.writing.pop_front() else {
                return;
            };
            let outcome = match job.started.take() {
                None => match self.start_write(plugin, &mut job) {
                    Ok(started) => {
                        job.started = Some(started);
                        self.queue_front(plugin, job);
                        continue;
                    }
                    Err(failure) => Err(failure),
                },
                Some(mut started) => match started.result.try_recv() {
                    Ok(_)
                        if !job.receipt.valid()
                            || self.editor.root().unwrap_or(Path::new("")) != started.root =>
                    {
                        Err(host::lost())
                    }
                    Ok(Prepared::Write(result)) => result.and_then(|pair| {
                        let (resolved, written) = *pair;
                        self.write_buffer(
                            plugin,
                            resolved,
                            &written.text,
                            Some((written.ending, written.digest)),
                        )
                    }),
                    Ok(Prepared::Reject(items)) => {
                        for (path, result) in items {
                            let outcome = result
                                .and_then(|resolved| self.reject_buffer(plugin, &path, resolved));
                            if let Err(error) = outcome {
                                started.first.get_or_insert(error);
                            }
                        }
                        if started.remaining.len() != 0 {
                            started.result =
                                self.prepare_reject(plugin, &started.root, &mut started.remaining);
                            job.started = Some(started);
                            return self.queue_front(plugin, job);
                        }
                        started.first.map_or(Ok(()), Err)
                    }
                    Err(TryRecvError::Empty) => {
                        job.started = Some(started);
                        return self.queue_front(plugin, job);
                    }
                    Err(TryRecvError::Disconnected) => Err(host::lost()),
                },
            };
            let result = outcome.map(|()| empty());
            let Writing {
                id,
                method,
                receipt,
                ..
            } = job;
            self.code_session_answer(plugin, id, method, result, Some(receipt));
        }
    }

    fn queue_front(&mut self, plugin: &str, job: Writing) {
        let process = (self.plugins.as_mut()).and_then(|p| p.code.running.get_mut(plugin));
        if let Some(process) = process {
            process.writing.push_front(job);
        }
    }

    /// 核对请求并交给工作线程解析路径、读出文件。
    fn start_write(&mut self, plugin: &str, job: &mut Writing) -> Result<Started, Failure> {
        if !job.receipt.valid() {
            return Err(host::lost());
        }
        if self.editor.all_locked() {
            return Err((READ_ONLY, t!("editor-readonly-all").to_owned()));
        }
        let root = self.editor.root().map(Path::to_owned);
        let mut remaining = Vec::new().into_iter();
        let result = match &mut job.kind {
            Kind::Write { file, text } => {
                let path = (self.code_reach(file).ok()).filter(|p| !winc_backend::is_remote(p));
                let Some(path) = path else {
                    let shown = match file {
                        FileRef::Local(path) => path.clone(),
                        FileRef::Remote { host, path } => format!("{host}:{path}"),
                    };
                    let error = place::Unreachable::NotLocal(shown);
                    return Err((host::UNREACHABLE, error.text()));
                };
                let Some(workspace) = root.clone() else {
                    return Err(outside(&path));
                };
                let ending = self
                    .editor
                    .documents
                    .iter()
                    .find(|d| d.path.as_ref() == Some(&path))
                    .map(|d| d.line_ending);
                let text = std::mem::take(text);
                self.prepare_write(plugin, move || {
                    Prepared::Write(prepare(&path, &workspace, Mode::Write).map(|resolved| {
                        let ending = ending.unwrap_or_else(|| match &resolved.disk {
                            Disk::Text(opened) => opened
                                .editable_rope()
                                .map(LineEnding::detect)
                                .unwrap_or_default(),
                            _ => LineEnding::default(),
                        });
                        Box::new((resolved, Written::new(text, ending)))
                    }))
                })
            }
            Kind::Reject(paths) => {
                if root.is_some() {
                    remaining = self.reject_items(plugin, paths.as_deref()).into_iter();
                }
                self.prepare_reject(
                    plugin,
                    root.as_deref().unwrap_or(Path::new("")),
                    &mut remaining,
                )
            }
        };
        Ok(Started {
            root: root.unwrap_or_default(),
            remaining,
            first: None,
            result,
        })
    }

    fn prepare_reject(
        &self,
        plugin: &str,
        root: &Path,
        remaining: &mut std::vec::IntoIter<(PathBuf, Mode)>,
    ) -> Receiver<Prepared> {
        let items: Vec<_> = remaining.by_ref().take(BATCH_FILES).collect();
        let root = root.to_owned();
        self.prepare_write(plugin, move || {
            Prepared::Reject(
                items
                    .into_iter()
                    .map(|(path, mode)| {
                        let result = prepare(&path, &root, mode);
                        (path, result)
                    })
                    .collect(),
            )
        })
    }

    fn prepare_write(
        &self,
        plugin: &str,
        work: impl FnOnce() -> Prepared + Send + 'static,
    ) -> Receiver<Prepared> {
        let (sender, receive) = mpsc::sync_channel(1);
        let proxy = self.link.proxy.clone();
        let name = plugin.to_owned();
        winc_editor::background::spawn_blocking(move || {
            if sender.send(work()).is_ok()
                && let Some(proxy) = proxy
            {
                let _ = proxy.send_event(UserEvent::CodePlugin(name));
            }
        });
        receive
    }

    /// 插件 `plugin` 要撤销的文件：`paths` 中的，`paths` 为 `None` 时是全部有基线的文件。
    fn reject_items(&mut self, plugin: &str, paths: Option<&[FileRef]>) -> Vec<(PathBuf, Mode)> {
        let wanted: Option<Vec<PathBuf>> = paths.map(|paths| {
            paths
                .iter()
                .filter_map(|file| self.change_key(file))
                .collect()
        });
        let changes = self.code_changes(plugin);
        let listed = changes.all().iter();
        let listed = listed.filter(|b| {
            wanted
                .as_ref()
                .is_none_or(|wanted| wanted.contains(&b.path))
        });
        let mode = |text: &Option<String>| {
            if text.is_some() {
                Mode::Restore
            } else {
                Mode::Remove
            }
        };
        listed.map(|b| (b.path.clone(), mode(&b.text))).collect()
    }

    /// 普通写入按文档换行保存并记录基线，恢复时原样写回首次保存前的文字。
    pub(super) fn write_buffer(
        &mut self,
        plugin: &str,
        prepared: Resolved,
        text: &str,
        written: Option<(LineEnding, [u8; 32])>,
    ) -> Result<(), Failure> {
        let record = written.is_some();
        let key = self.editor.document_path(&prepared.path);
        if self.link.shared.opened_elsewhere(&key, self.link.key) {
            let target = shown(&key);
            return Err((
                DOCUMENT_CHANGED,
                t!("plugin-log-code-open-elsewhere", target = target),
            ));
        }
        let open = (self.editor.documents.iter())
            .find(|doc| doc.path.as_deref() == Some(key.as_path()))
            .map(|doc| doc.id);
        if record && let Some(saved) = self.code_changes(plugin).get(&key).map(|b| b.saved) {
            prepared.check(&key, saved, open.and_then(|id| self.editor.document(id)))?;
        }
        let disk = prepared.disk;
        // 写入之前的文字，以及文件是否是这次新建的。
        let (old, created) = match (open.and_then(|id| self.editor.document(id)), &disk) {
            (Some(doc), _) => {
                check_open(doc)?;
                let old = doc
                    .text()
                    .rope()
                    .map(ToString::to_string)
                    .unwrap_or_default();
                (old, doc.is_new_file())
            }
            (None, Disk::Text(opened)) => {
                let rope = opened.editable_rope();
                (rope.map(ToString::to_string).unwrap_or_default(), false)
            }
            (None, Disk::Missing(_)) => (String::new(), true),
            (None, Disk::Failed(failure)) => return Err(failure.clone()),
            (None, Disk::Remove) => return Err(host::lost()),
        };
        let changes = self.code_changes(plugin);
        if record && changes.get(&key).is_none() && !changes.fits(old.len()) {
            let text = t!("plugin-log-code-too-many-changes").to_owned();
            return Err((host::BUSY, text));
        }
        let (id, fresh) = match (open, disk) {
            (Some(id), _) => (id, false),
            (None, Disk::Text(opened) | Disk::Missing(opened)) => {
                (self.open_in_background(&key, opened), true)
            }
            (None, Disk::Failed(failure)) => return Err(failure),
            (None, Disk::Remove) => return Err(host::lost()),
        };
        let Some(doc) = self.editor.document(id) else {
            return Err(host::lost());
        };
        let checked = check_open(doc);
        let new = if written.is_some_and(|(ending, _)| ending != doc.line_ending) {
            unify(text, doc.line_ending.as_str())
        } else {
            Cow::Borrowed(text)
        };
        if let Err(failure) = checked {
            if fresh {
                self.discard_tab(id);
            }
            return Err(failure);
        }
        let changed = old != *new;
        if changed && let Some(doc) = self.editor.document_mut(id) {
            replace_text(doc, &old, &new);
        }
        let dirty = self.editor.document(id).is_some_and(Document::is_dirty);
        let saved = !(dirty || created) || self.write_document_as(id, None, true, false, true);
        if self.editor.active().is_some_and(|doc| doc.id == id) {
            self.relayout();
        }
        self.request_redraw();
        if saved {
            if let Some((ending, expected)) = written
                && (changed || created)
            {
                let doc = self.editor.document(id).ok_or_else(host::lost)?;
                let digest = if ending == doc.line_ending {
                    expected
                } else {
                    Sha256::digest(new.as_bytes()).into()
                };
                let version = Saved::new(doc, digest);
                self.code_changes(plugin)
                    .record(&key, (!created).then_some(old), version);
            }
            return Ok(());
        }
        let target = shown(&key);
        Err((
            host::FAILED,
            t!("plugin-log-code-save-failed", target = target),
        ))
    }

    /// 插件 `plugin` 在当前工作区中的基线记录。
    pub(super) fn code_changes(&mut self, plugin: &str) -> &mut Changes {
        let code = &mut self.plugins.get_or_insert_with(Box::default).code;
        code.changes.entry(plugin.to_owned()).or_default()
    }
}
