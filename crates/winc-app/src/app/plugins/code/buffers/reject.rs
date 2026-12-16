//! `winc/rejectChanges`：把写入过的文件恢复为基线。

use super::write::{Resolved, shown};
use super::*;

/// 请求失败时的错误码和说明。
type Failure = (i32, String);

impl App {
    /// 只在恢复成功后清除基线，失败由调用方汇总，继续处理余下文件。
    pub(super) fn reject_buffer(
        &mut self,
        plugin: &str,
        key: &PathBuf,
        resolved: Resolved,
    ) -> Result<(), Failure> {
        let Some(baseline) = self
            .plugins
            .as_ref()
            .and_then(|p| p.code.changes.get(plugin))
            .and_then(|changes| changes.get(key))
        else {
            return Ok(());
        };
        let open = self
            .editor
            .documents
            .iter()
            .find(|doc| doc.path.as_ref() == Some(key));
        resolved.check(key, baseline.saved, open)?;
        match baseline.text.clone() {
            Some(text) => self.write_buffer(plugin, resolved, &text, None)?,
            None => self.remove_created(key, open.map(|doc| doc.id))?,
        }
        self.code_changes(plugin)
            .forget(Some(std::slice::from_ref(key)));
        Ok(())
    }

    /// 将文件移到废纸篓后再关闭标签，不能移动时直接删除。文件已不存在时不算失败。
    fn remove_created(&mut self, key: &Path, open: Option<DocumentId>) -> Result<(), Failure> {
        if self.link.shared.opened_elsewhere(key, self.link.key) {
            let target = shown(key);
            let text = t!("plugin-log-code-open-elsewhere", target = target);
            return Err((super::super::editor::DOCUMENT_CHANGED, text));
        }
        let removed =
            (self.trash)(key).or_else(|error| match winc_backend::fs::is_absent(&error) {
                true => Ok(()),
                false => winc_backend::fs::remove_file(key),
            });
        match removed {
            Err(error) if !winc_backend::fs::is_absent(&error) => {
                Err(host::io_failure(key, &error))
            }
            _ => {
                if let Some(id) = open {
                    self.discard_tab(id);
                    self.relayout();
                    self.request_redraw();
                }
                Ok(())
            }
        }
    }
}
