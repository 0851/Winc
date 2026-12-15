//! `winc/rejectChanges`：把写入过的文件恢复为基线。

use super::write::{Resolved, shown};
use super::*;

/// 请求失败时的错误码和说明。
type Failure = (i32, String);

impl App {
    /// 把 `started` 中各文件恢复为基线并忘记已恢复的基线。基线是文字的文件写回缓冲区并保存，
    /// 原本不存在的文件关闭标签后移到废纸篓。有文件没能恢复时返回其中第一个失败，其基线保留。
    pub(super) fn reject_buffers(
        &mut self,
        plugin: &str,
        root: &Path,
        targets: &[PathBuf],
        prepared: Vec<Result<Resolved, Failure>>,
    ) -> Result<(), Failure> {
        let mut first = None;
        for (key, prepared) in targets.iter().zip(prepared) {
            let baseline = (self.plugins.as_ref())
                .and_then(|p| p.code.changes.get(plugin))
                .and_then(|changes| changes.get(key))
                .map(|baseline| baseline.text.clone());
            let Some(text) = baseline else {
                continue;
            };
            let outcome = prepared.and_then(|resolved| match text {
                Some(text) => self.write_buffer(plugin, root, resolved, &text, false),
                None => self.remove_created(&resolved.path),
            });
            match outcome {
                Ok(()) => self
                    .code_changes(plugin, root)
                    .forget(Some(std::slice::from_ref(key))),
                Err(failure) => {
                    first.get_or_insert(failure);
                }
            }
        }
        first.map_or(Ok(()), Err)
    }

    /// 关闭文件 `path` 的标签，再把文件移到废纸篓，不能移动时直接删除。文件已不存在时不算失败。
    fn remove_created(&mut self, path: &Path) -> Result<(), Failure> {
        let key = self.editor.document_path(path);
        if self.link.shared.opened_elsewhere(&key, self.link.key) {
            let target = shown(&key);
            let text = t!("plugin-log-code-open-elsewhere", target = target);
            return Err((super::super::editor::DOCUMENT_CHANGED, text));
        }
        let open = (self.editor.documents.iter())
            .find(|doc| doc.path.as_deref() == Some(key.as_path()))
            .map(|doc| doc.id);
        if let Some(id) = open {
            self.discard_tab(id);
            self.relayout();
            self.request_redraw();
        }
        let removed =
            (self.trash)(&key).or_else(|error| match winc_backend::fs::is_absent(&error) {
                true => Ok(()),
                false => winc_backend::fs::remove_file(&key),
            });
        match removed {
            Err(error) if !winc_backend::fs::is_absent(&error) => {
                Err(host::io_failure(&key, &error))
            }
            _ => Ok(()),
        }
    }
}
