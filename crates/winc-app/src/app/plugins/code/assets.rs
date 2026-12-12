//! 插件用 `winc/putImage` 事先送来的图片：每个进程一份，进程停止时随之清空，总量有上限，
//! 页面中的图片节点按键引用。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

use winc_config::Json;

use super::messages::{Inbound, Reason};
use super::nodes::{decode, image_mime, valid_key};
use super::*;
use crate::app::plugins::pages::PageState;
use crate::app::plugins::pages::{Blob, MAX_IMAGE, MAX_SVG, NodeKind, Nodes};

/// 一个进程的图片字节数上限（64 MiB），超过时先清除没有页面引用的，仍放不下就拒绝。
pub(super) const MAX_ASSETS: usize = 64 << 20;

/// 每个进程最多保留的图片条目数，也是一次清理最多检查的条目数。
pub(super) const MAX_ENTRIES: usize = 4096;

/// 两份名称、索引条目、共享计数和索引预留空间。
fn overhead(name: &str) -> usize {
    2 * name.len() + 256
}

/// 已经用过的内容版本号，全窗口唯一：进程重新启动后新的图片库也不会与旧的版本号相同。
static REVISIONS: AtomicU64 = AtomicU64::new(0);

/// 返回一个新的版本号。
fn next_revision() -> u64 {
    REVISIONS.fetch_add(1, Ordering::Relaxed) + 1
}

/// 图片库中的一张图片。
#[derive(Debug)]
struct Entry {
    blob: Blob,
    /// 放入的先后，值小的先放入。
    stamp: u64,
}

/// 图片放不下：总量超过上限，且没有可以清除的图片。
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Refused;

/// 一个插件进程送来的图片，键为插件起的名字。
#[derive(Debug)]
pub(in crate::app::plugins) struct Assets {
    entries: HashMap<String, Entry>,
    /// 只在超出预算时按写入顺序查找可清除的图片。
    order: BTreeMap<u64, String>,
    /// 全部图片的字节数。
    bytes: usize,
    /// 字节数的上限。
    budget: usize,
    /// 已放入的图片数，用作放入的先后。
    clock: u64,
    /// 内容变化时更换的版本号，布局据此判断图片节点是否要重排。
    revision: u64,
}

impl Default for Assets {
    fn default() -> Self {
        Self::with_budget(MAX_ASSETS)
    }
}

impl Assets {
    /// 字节数上限为 `budget` 的空图片库。
    fn with_budget(budget: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: BTreeMap::new(),
            bytes: 0,
            budget,
            clock: 0,
            revision: next_revision(),
        }
    }

    /// 键为 `key` 的图片。
    pub(super) fn get(&self, key: &str) -> Option<&Blob> {
        self.entries.get(key).map(|entry| &entry.blob)
    }

    /// 图片库之外还能容纳的内嵌图片字节数。
    pub(super) fn available(&self) -> usize {
        self.budget.saturating_sub(self.bytes)
    }

    /// 条目占用的总字节数。
    pub(in crate::app::plugins) fn bytes(&self) -> usize {
        self.bytes
    }

    /// 图片库的内容版本。
    pub(in crate::app::plugins) fn revision(&self) -> u64 {
        self.revision
    }

    /// 放入键为 `key` 的图片 `blob`，同名的旧图片被替换。
    ///
    /// 放入后总量超过上限时，先按放入的先后清除 `referenced` 没有列出的图片，`referenced` 只在
    /// 需要时调用一次。
    ///
    /// # Errors
    ///
    /// 清除之后仍然放不下时拒绝，图片库不变。
    pub(super) fn put(
        &mut self,
        key: &str,
        blob: Blob,
        inline: usize,
        referenced: impl FnOnce() -> HashSet<String>,
    ) -> Result<(), Refused> {
        if self.get(key) == Some(&blob) {
            return Ok(());
        }
        let need = blob.bytes.len() + overhead(key);
        let old = self
            .entries
            .get(key)
            .map_or(0, |entry| entry.blob.bytes.len() + overhead(key));
        let kept = self.bytes - old + inline;
        let mut evict: Vec<String> = Vec::new();
        let count = self.entries.len() + usize::from(old == 0);
        if kept + need > self.budget || count > MAX_ENTRIES {
            let used = referenced();
            let mut total = kept + need;
            for other in self.order.values() {
                if total <= self.budget && count - evict.len() <= MAX_ENTRIES {
                    break;
                }
                if other == key || used.contains(other) {
                    continue;
                }
                let Some(entry) = self.entries.get(other) else {
                    continue;
                };
                total -= entry.blob.bytes.len() + overhead(other);
                evict.push(other.clone());
            }
            if total > self.budget || count - evict.len() > MAX_ENTRIES {
                return Err(Refused);
            }
        }
        for other in evict {
            if let Some(entry) = self.entries.remove(&other) {
                self.order.remove(&entry.stamp);
                self.bytes -= entry.blob.bytes.len() + overhead(&other);
            }
        }
        self.clock += 1;
        let entry = Entry {
            blob,
            stamp: self.clock,
        };
        self.bytes = self.bytes - old + need;
        if let Some(old) = self.entries.insert(key.to_owned(), entry) {
            self.order.remove(&old.stamp);
        }
        self.order.insert(self.clock, key.to_owned());
        self.revision = next_revision();
        Ok(())
    }

    /// 去掉键为 `key` 的图片。
    pub(super) fn remove(&mut self, key: &str) {
        if let Some(entry) = self.entries.remove(key) {
            self.order.remove(&entry.stamp);
            self.bytes -= entry.blob.bytes.len() + overhead(key);
            self.revision = next_revision();
        }
    }
}

/// 读取 `winc/putImage` 的参数：`key`，以及 `mime` 和 `data`（base64）。`data` 为 `null` 时
/// 删除这个键的图片。
///
/// # Errors
///
/// 参数不完整、编码无效或图片过大时返回原因。
pub(super) fn put_image(params: &Json) -> Result<Inbound, Reason> {
    let bad = |field| Reason::BadParams {
        method: "winc/putImage",
        field,
    };
    let key = (params.get("key").and_then(Json::as_str))
        .filter(|key| valid_key(key))
        .ok_or_else(|| bad("key"))?;
    let key = key.to_owned();
    let data = match params.get("data") {
        Some(Json::Null) => return Ok(Inbound::PutImage { key, blob: None }),
        Some(Json::String(data)) => data,
        _ => return Err(bad("data")),
    };
    let mime = params.get("mime").and_then(Json::as_str);
    let mime = mime.and_then(image_mime).ok_or_else(|| bad("mime"))?;
    let limit = if mime == "image/svg+xml" {
        MAX_SVG
    } else {
        MAX_IMAGE
    };
    let length = data.trim_end_matches('=').len() * 3 / 4;
    if length > limit {
        return Err(Reason::ImageTooLarge { length, limit });
    }
    let blob = decode(data, mime).ok_or_else(|| bad("data"))?;
    Ok(Inbound::PutImage {
        key,
        blob: Some(blob),
    })
}

/// 把 `nodes` 及其子节点引用的图片键记入 `keys`。
fn collect_keys(nodes: &Nodes, keys: &mut HashSet<String>) {
    use crate::app::plugins::pages::MediaSource;
    let add = |keys: &mut HashSet<String>, source: &MediaSource| {
        if let MediaSource::Key(key, _) = source {
            keys.insert(key.to_string());
        }
    };
    for node in nodes.iter() {
        match &node.kind {
            NodeKind::Media(media) => add(keys, &media.source),
            NodeKind::Anim(anim) => anim
                .frames
                .iter()
                .for_each(|frame| add(keys, &frame.source)),
            NodeKind::Typeset(typeset) => {
                for image in typeset.images.iter() {
                    add(keys, &image.source);
                }
            }
            _ => {}
        }
        collect_keys(node.children(), keys);
    }
}

impl App {
    /// 处理插件 `plugin` 的 `winc/putImage`：放入或删除键为 `key` 的图片。放不下时写入输出
    /// 记录。
    pub(super) fn code_put_image(&mut self, plugin: &str, key: &str, blob: Option<Blob>) {
        let Some(plugins) = self.plugins.as_mut() else {
            return;
        };
        let (pages, code) = (&plugins.pages, &mut plugins.code);
        let Some(process) = code.running.get_mut(plugin) else {
            return;
        };
        let before = process.assets.revision();
        let refused = match blob {
            None => {
                process.assets.remove(key);
                false
            }
            Some(blob) => (process.assets)
                .put(key, blob, pages.retained_bytes(plugin, &[]), || {
                    let mut keys = HashSet::new();
                    let mut seen = HashSet::new();
                    for page in pages.of_plugin(plugin).filter(|page| !page.detached()) {
                        if let PageState::Ready(tree) = &page.state
                            && seen.insert(tree.revision)
                        {
                            collect_keys(&tree.roots, &mut keys);
                        }
                    }
                    keys
                })
                .is_err(),
        };
        if refused {
            let text = t!("plugin-log-code-image-refused", key = key);
            self.code_log(plugin, &text);
        } else if process.assets.revision() != before && pages.any_of(plugin) {
            self.request_redraw();
        }
    }

    fn page_assets(&self, doc: DocumentId) -> Option<&Assets> {
        let plugins = self.plugins.as_ref()?;
        let page = plugins.pages.get(doc)?;
        if page.detached() {
            return page.frozen.as_deref();
        }
        Some(&plugins.code.running.get(&page.plugin)?.assets)
    }

    /// 标签所属进程的图片。
    pub(crate) fn page_asset(&self, doc: DocumentId, key: &str) -> Option<Blob> {
        self.page_assets(doc)?.get(key).cloned()
    }

    /// 标签所属图片库的版本号。
    pub(crate) fn page_assets_revision(&self, doc: DocumentId) -> u64 {
        self.page_assets(doc).map_or(0, Assets::revision)
    }
}

#[cfg(test)]
mod tests;
