//! 代码插件经编辑器缓冲区读写文件：读取未保存的内容。

use winc_editor::DocumentId;
use winc_editor::shell::PLUGIN_TEXT_LIMIT;

use super::editor::text_document;
use super::host::{self, HostRequest};
use super::messages::{self, Reason, Request};
use super::place::FileRef;
use super::*;

/// 经编辑器缓冲区进行的请求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum BufferRequest {
    /// 带 `unsaved: true` 的 `winc/readFile`：文件在本窗口中以文本标签打开时返回缓冲区的文字。
    ReadUnsaved(FileRef),
}

/// 读取 `winc/readFile` 中的 `unsaved`。为真时只允许 `path` 或 `remote`，不能与分块、标签或
/// 暂存同时使用。
pub(super) fn unsaved(params: &Json, file: &FileRef) -> Result<Option<Request>, Reason> {
    let bad = Reason::BadParams {
        method: "winc/readFile",
        field: "unsaved",
    };
    match params.get("unsaved") {
        None | Some(Json::Bool(false)) => Ok(None),
        Some(Json::Bool(true)) => {
            let extra = ["tab", "offset", "length", "staged"];
            if extra.iter().any(|field| params.get(field).is_some()) {
                return Err(bad);
            }
            Ok(Some(Request::Buffers(BufferRequest::ReadUnsaved(
                file.clone(),
            ))))
        }
        Some(_) => Err(bad),
    }
}

impl BufferRequest {
    /// 请求是否按 `READ_RATE` 限制读取文字的速度。
    pub(super) fn reads(&self) -> bool {
        matches!(self, Self::ReadUnsaved(_))
    }
}

impl App {
    /// 经已打开的文本文档判断请求是否要检查文件权限，返回该文档。
    pub(super) fn buffer_target(&self, request: &BufferRequest) -> Option<DocumentId> {
        match request {
            BufferRequest::ReadUnsaved(file) => self.open_text_of(file),
        }
    }

    /// 本窗口中以文本标签打开着 `file` 的文档。
    fn open_text_of(&self, file: &FileRef) -> Option<DocumentId> {
        let path = self.editor.document_path(&self.code_reach(file).ok()?);
        (self.editor.documents.iter())
            .find(|doc| doc.path.as_deref() == Some(path.as_path()) && text_document(doc))
            .map(|doc| doc.id)
    }

    /// 处理插件 `plugin` 的请求 `id`（方法 `method`）。
    pub(super) fn code_buffers(
        &mut self,
        plugin: &str,
        id: Json,
        method: &'static str,
        request: BufferRequest,
        received: Instant,
        receipt: &workspace::Receipt,
    ) {
        match request {
            BufferRequest::ReadUnsaved(file) => {
                self.code_read_unsaved(plugin, id, method, file, received, receipt);
            }
        }
    }

    /// 文件已作为文本打开时回复缓冲区的文字，其余情况与普通的 `winc/readFile` 相同。文件权限
    /// 已在分派请求时按打开的文档核对过。
    fn code_read_unsaved(
        &mut self,
        plugin: &str,
        id: Json,
        method: &'static str,
        file: FileRef,
        received: Instant,
        receipt: &workspace::Receipt,
    ) {
        let Some(doc) = self
            .open_text_of(&file)
            .and_then(|id| self.editor.document(id))
        else {
            let read = HostRequest::Read(file, None, None, false);
            return self.code_host(plugin, id, method, read, received, receipt);
        };
        let content = doc.text();
        let size = content.byte_len(0, content.end_pos());
        let overhead = id.as_str().map_or(0, str::len) + 1024;
        if size > PLUGIN_TEXT_LIMIT as u64
            || overhead + size as usize > Peer::<messages::Parsed>::OUTBOX_LIMITS.1
        {
            let text = t!("plugin-log-code-document-too-large").to_owned();
            return self.code_answer(plugin, id, method, Err((host::TOO_LARGE, text)));
        }
        let text = content.substring(0, content.end_pos());
        let bytes = overhead + text.len();
        self.code_read(plugin, bytes);
        let receipt = receipt.clone();
        let process = (self.plugins.as_mut()).and_then(|p| p.code.running.get_mut(plugin));
        if let Some(process) = process {
            process.send_with(bytes, Instant::now(), move || {
                let result = Json::object([("text", Json::String(text))]);
                let body = messages::response(id.clone(), result);
                host::session_response(&receipt, id, method, body)
            });
        }
    }
}
