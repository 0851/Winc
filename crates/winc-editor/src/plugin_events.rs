//! 按文档合并打开、替换、编辑、语言变化与关闭事件。仅在有文档订阅时启用。

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use crate::{Document, DocumentId, Editor};

/// 值为真表示文档仍然打开。
type Changes = Mutex<BTreeMap<u64, bool>>;

/// 按下标分批登记文档，按标识合并后续事件。
#[derive(Default)]
pub(crate) struct Events {
    changes: Arc<Changes>,
    positions: HashMap<DocumentId, usize>,
    /// 分批登记已有文档。标签调序使旧下标失效时重新登记。
    scan: usize,
}

/// 文档在当前窗口中的位置及共享事件队列。
pub(crate) struct Watch {
    changes: Weak<Changes>,
}

impl Document {
    /// 通知订阅方核对当前文档。
    pub(crate) fn plugin_changed(&self) {
        if let Some(changes) = self.plugin_watch.as_ref().and_then(|w| w.changes.upgrade()) {
            changes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(self.id.0, true);
        }
    }

    /// 关闭事件取代该文档尚未处理的改动。
    pub(crate) fn plugin_closed(&mut self) {
        if let Some(changes) = self.plugin_watch.take().and_then(|w| w.changes.upgrade()) {
            changes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(self.id.0, false);
        }
    }
}

impl Editor {
    /// 有文档订阅时分批核对全部文档，取消订阅时使所有登记失效。
    pub fn watch_plugin_documents(&mut self, enabled: bool) {
        if enabled {
            self.plugin_events.get_or_insert_with(Default::default).scan = 0;
        } else {
            self.plugin_events = None;
        }
    }

    /// 标签顺序改变时，从最早受影响的位置继续登记。
    pub(crate) fn plugin_indices_changed(&mut self, start: usize) {
        if let Some(events) = &mut self.plugin_events {
            events.scan = events.scan.min(start);
        }
    }

    /// 窗格交换只更新移动的文档。越过登记边界的文档单独加入队列。
    pub(crate) fn plugin_swapped(&mut self, a: usize, b: usize) {
        let Some(events) = &mut self.plugin_events else {
            return;
        };
        for index in [a, b] {
            let doc = &mut self.documents[index];
            if events.positions.contains_key(&doc.id) || index < events.scan {
                events.register(doc, index);
            }
        }
        if a < events.scan && b >= events.scan {
            self.documents[a].plugin_changed();
        }
    }

    /// 待投递事件对应的当前文档下标。
    pub fn plugin_document_index(&self, id: DocumentId) -> Option<usize> {
        let index = *self.plugin_events.as_ref()?.positions.get(&id)?;
        self.documents
            .get(index)
            .filter(|doc| doc.id == id)
            .map(|_| index)
    }

    /// 取出一个需要核对的文档及其当前下标。文档已经关闭时下标为空。
    pub fn next_plugin_document(&mut self) -> Option<(DocumentId, Option<usize>)> {
        let events = self.plugin_events.as_mut()?;
        if let Some(doc) = self.documents.get_mut(events.scan) {
            let index = events.scan;
            events.scan += 1;
            events.register(doc, index);
            events
                .changes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&doc.id.0);
            return Some((doc.id, Some(index)));
        }
        let (id, open) = events
            .changes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_first()?;
        let id = DocumentId(id);
        if !open {
            events.positions.remove(&id);
        }
        Some((id, events.positions.get(&id).copied()))
    }
}

impl Events {
    fn register(&mut self, doc: &mut Document, index: usize) {
        self.positions.insert(doc.id, index);
        if doc
            .plugin_watch
            .as_ref()
            .is_none_or(|w| w.changes.strong_count() == 0)
        {
            doc.plugin_watch = Some(Box::new(Watch {
                changes: Arc::downgrade(&self.changes),
            }));
        }
    }
}
