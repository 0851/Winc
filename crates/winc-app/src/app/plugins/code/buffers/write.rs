//! `winc/writeFile` 经缓冲区写入：解析并核对路径、读出文件、应用差异并保存。
//!
//! 请求按到达的顺序逐个执行。工作线程只解析路径并读出文件，界面线程再把新文字与缓冲区的差异
//! 作为一个撤销单元应用到文档，保存之后才应答。

use std::borrow::Cow;
use std::ffi::OsStr;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use winc_core::{EditKind, Selection, Transaction};
use winc_editor::{Content, Document, Opened};

use super::*;
use crate::app::plugins::code::editor::{DOCUMENT_CHANGED, READ_ONLY};

/// 同时排队的写入请求数的上限。
const MAX_QUEUE: usize = host::MAX_JOBS;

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
}

/// 工作线程核对过的路径和读到的文件。
pub(super) struct Resolved {
    /// 解析了符号链接、位于工作区内的路径。
    path: PathBuf,
    disk: Disk,
}

/// 已交给工作线程的请求。
struct Started {
    /// 发起时的工作区目录。
    root: PathBuf,
    result: Receiver<Result<Resolved, Failure>>,
}

/// 排队等待执行的一次写入。
pub(in crate::app::plugins::code) struct Writing {
    id: Json,
    method: &'static str,
    receipt: workspace::Receipt,
    file: FileRef,
    text: String,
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

/// 核对 `path` 在工作区 `root` 之内，读出文件。文件不存在时建好所在的目录。在工作线程上调用。
fn prepare(path: &Path, root: &Path) -> Result<Resolved, Failure> {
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
            if let Some(dir) = real.parent() {
                winc_backend::fs::create_dir_all(dir).map_err(|e| host::io_failure(dir, &e))?;
            }
            Disk::Missing(Document::read_any(&real))
        }
        Err(error) => return Err(host::io_failure(&real, &error)),
    };
    Ok(Resolved { path: real, disk })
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
        let text = t!("plugin-log-code-document-changed").to_owned();
        return Err((DOCUMENT_CHANGED, text));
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
    /// 把插件 `plugin` 的 `winc/writeFile` 排入队列，`call` 为请求的标识和方法名。
    pub(super) fn code_write(
        &mut self,
        plugin: &str,
        (id, method): (Json, &'static str),
        file: FileRef,
        text: String,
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
            file,
            text,
            started: None,
        });
        self.code_take_writes(plugin);
    }

    /// 启动排在最前面的写入，取走已读好文件的写入并应用。
    pub(in crate::app::plugins::code) fn code_take_writes(&mut self, plugin: &str) {
        for _ in 0..=MAX_QUEUE {
            let process = (self.plugins.as_mut()).and_then(|p| p.code.running.get_mut(plugin));
            let Some(process) = process.filter(|process| process.running()) else {
                return;
            };
            let Some(mut job) = process.writing.pop_front() else {
                return;
            };
            let outcome = match job.started.take() {
                None => match self.start_write(plugin, &job) {
                    Ok(started) => {
                        job.started = Some(started);
                        self.queue_front(plugin, job);
                        continue;
                    }
                    Err(failure) => Err(failure),
                },
                Some(started) => match started.result.try_recv() {
                    Ok(prepared) => prepared.and_then(|prepared| {
                        self.finish_write(plugin, &job, &started.root, prepared)
                    }),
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
    fn start_write(&mut self, plugin: &str, job: &Writing) -> Result<Started, Failure> {
        let path = self
            .code_reach(&job.file)
            .ok()
            .filter(|path| !winc_backend::is_remote(path));
        let Some(path) = path else {
            let shown = match &job.file {
                FileRef::Local(path) => path.clone(),
                FileRef::Remote { host, path } => format!("{host}:{path}"),
            };
            let error = place::Unreachable::NotLocal(shown);
            return Err((host::UNREACHABLE, error.text()));
        };
        let Some(root) = self.editor.root().map(Path::to_owned) else {
            return Err(outside(&path));
        };
        if !job.receipt.valid() {
            return Err(host::lost());
        }
        if self.editor.all_locked() {
            return Err((READ_ONLY, t!("editor-readonly-all").to_owned()));
        }
        let (sender, result) = mpsc::sync_channel(1);
        let proxy = self.link.proxy.clone();
        let name = plugin.to_owned();
        let work_root = root.clone();
        winc_editor::background::spawn_blocking(move || {
            if sender.send(prepare(&path, &work_root)).is_err() {
                return;
            }
            if let Some(proxy) = proxy {
                let _ = proxy.send_event(UserEvent::CodePlugin(name));
            }
        });
        Ok(Started { root, result })
    }

    /// 工作线程读好文件后写入缓冲区并保存。
    fn finish_write(
        &mut self,
        plugin: &str,
        job: &Writing,
        root: &Path,
        prepared: Resolved,
    ) -> Result<(), Failure> {
        if !job.receipt.valid() || self.editor.root() != Some(root) {
            return Err(host::lost());
        }
        let Resolved { path, disk } = prepared;
        let key = self.editor.document_path(&path);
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
        };
        let changes = self.code_changes(plugin, root);
        if changes.get(&key).is_none() && !changes.fits(old.len()) {
            let text = t!("plugin-log-code-too-many-changes").to_owned();
            return Err((host::BUSY, text));
        }
        let (id, fresh) = match (open, disk) {
            (Some(id), _) => (id, false),
            (None, Disk::Text(opened) | Disk::Missing(opened)) => {
                (self.open_in_background(&key, opened), true)
            }
            (None, Disk::Failed(failure)) => return Err(failure),
        };
        let Some(doc) = self.editor.document(id) else {
            return Err(host::lost());
        };
        let checked = check_open(doc);
        let new = unify(&job.text, doc.line_ending.as_str());
        if let Err(failure) = checked {
            if fresh {
                self.discard_tab(id);
            }
            return Err(failure);
        }
        let changed = old != *new;
        if changed || created {
            let baseline = (!created).then(|| old.clone());
            self.code_changes(plugin, root).record(&key, baseline);
        }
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
            return Ok(());
        }
        let target = shown(&key);
        Err((
            host::FAILED,
            t!("plugin-log-code-save-failed", target = target),
        ))
    }

    /// 插件 `plugin` 在工作区 `root` 中的基线记录。
    fn code_changes(&mut self, plugin: &str, root: &Path) -> &mut Changes {
        let code = &mut self.plugins.get_or_insert_with(Box::default).code;
        code.changes
            .entry(plugin.to_owned())
            .or_default()
            .within(root)
    }
}
