//! 按文档合并打开、替换、编辑、语言变化与关闭事件。仅在有文档订阅时启用。

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use crate::{Document, DocumentId, Editor};

/// 值为标签下标，已关闭的文档没有下标。
type Changes = Arc<Mutex<BTreeMap<u64, Option<usize>>>>;

/// 按下标分批登记文档，按标识合并后续事件。
#[derive(Default)]
pub(crate) struct Events {
    changes: Changes,
    /// 分批登记已有文档。标签调序使旧下标失效时重新登记。
    scan: usize,
}

/// 文档在当前窗口中的位置及共享事件队列。
pub(crate) struct Watch {
    index: usize,
    changes: Changes,
}

impl Document {
    /// 通知订阅方核对当前文档。
    pub(crate) fn plugin_changed(&self) {
        if let Some(watch) = &self.plugin_watch {
            watch
                .changes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(self.id.0, Some(watch.index));
        }
    }

    /// 关闭事件取代该文档尚未处理的改动。
    pub(crate) fn plugin_closed(&mut self) {
        if let Some(watch) = self.plugin_watch.take() {
            watch
                .changes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(self.id.0, None);
        }
    }
}

impl Editor {
    /// 有文档订阅时分批核对全部文档，取消订阅时移除所有插件的跟踪。
    pub fn watch_plugin_documents(&mut self, enabled: bool) {
        if enabled {
            self.plugin_events.get_or_insert_with(Default::default).scan = 0;
        } else if self.plugin_events.take().is_some() {
            for doc in &mut self.documents {
                doc.plugin_watch = None;
                doc.detach_plugins();
            }
        }
    }

    /// 标签顺序改变时，从最早受影响的位置继续登记。
    pub(crate) fn plugin_indices_changed(&mut self, start: usize) {
        if let Some(events) = &mut self.plugin_events {
            events.scan = events.scan.min(start);
        }
    }

    /// 取出一个需要核对的文档及其当前下标。文档已经关闭时下标为空。
    pub fn next_plugin_document(&mut self) -> Option<(DocumentId, Option<usize>)> {
        let events = self.plugin_events.as_mut()?;
        let mut changes = events
            .changes
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(doc) = self.documents.get_mut(events.scan) {
            let index = events.scan;
            events.scan += 1;
            let watch = doc.plugin_watch.get_or_insert_with(|| {
                Box::new(Watch {
                    index,
                    changes: Arc::clone(&events.changes),
                })
            });
            watch.index = index;
            changes.remove(&doc.id.0);
            return Some((doc.id, Some(index)));
        }
        let (id, index) = changes.pop_first()?;
        Some((DocumentId(id), index))
    }
}
