//! 社区插件仓库中各插件的介绍（`OVERVIEW.md`）：只在用户打开时取回，在只读的阅读标签中显示。
//!
//! 一次接口请求读取默认分支的完整目录树（`git/trees/HEAD?recursive=1`），按安装时的规则找出
//! 插件目录及其中的介绍：根目录有 `plugin.json` 时整个仓库是一个插件，否则是第一层子目录中各个
//! 含有 `plugin.json` 的目录。介绍经 `raw.githubusercontent.com` 取回，这类请求不计入接口的
//! 限额，也从不带令牌。介绍中的相对链接和图片不解析、不读取。

use winc_editor::Reading;

use super::readme::{repo_parts, tab_error};
use super::*;
use crate::app::plugins::docs::{DocSource, MAX_OVERVIEW_BYTES, PluginDocEvent, is_overview_name};
use crate::app::plugins::sources::{plugin_dir_name, within_limit};

/// 目录树响应体的长度上限（字节），8 MiB。接口截断目录树之前的响应不超过这个大小。
const MAX_TREE_BYTES: u64 = 8 * 1024 * 1024;

/// 插件清单的文件名。
const MANIFEST: &str = "plugin.json";

/// 仓库中的一个插件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OverviewSlot {
    /// 插件所在的第一层目录名，插件位于仓库根目录时为空。
    pub(crate) folder: String,
    /// 介绍文件在仓库中的路径，没有介绍或介绍超过 [`MAX_OVERVIEW_BYTES`] 时为 `None`。
    pub(crate) overview: Option<String>,
}

/// 返回仓库 `full_name` 默认分支完整目录树的接口地址，名称无效时返回 `None`。
pub(crate) fn tree_url(full_name: &str) -> Option<String> {
    let (owner, name) = repo_parts(full_name)?;
    Some(format!(
        "https://api.github.com/repos/{owner}/{name}/git/trees/HEAD?recursive=1"
    ))
}

/// 返回仓库 `full_name` 默认分支中文件 `path` 的原文地址，路径的每一段按网址的规则转义。
pub(crate) fn raw_url(full_name: &str, path: &str) -> Option<String> {
    let (owner, name) = repo_parts(full_name)?;
    let mut url = format!("https://raw.githubusercontent.com/{owner}/{name}/HEAD");
    for part in path.split('/') {
        url.push('/');
        for byte in part.bytes() {
            if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                url.push(char::from(byte));
            } else {
                url.push_str(&format!("%{byte:02X}"));
            }
        }
    }
    Some(url)
}

/// 目录树中的一项。
struct Entry<'a> {
    path: &'a str,
    kind: &'a str,
    mode: &'a str,
    size: Option<f64>,
}

impl Entry<'_> {
    /// 是否为普通文件。符号链接（`120000`）和子模块不算。
    fn regular(&self) -> bool {
        self.kind == "blob" && matches!(self.mode, "100644" | "100755")
    }

    /// 是否为普通目录。
    fn folder(&self) -> bool {
        self.kind == "tree" && self.mode == "040000"
    }
}

/// 在 `entries` 中找出目录前缀 `prefix`（以 `/` 结尾，根目录为空）下的介绍文件。超过
/// [`MAX_OVERVIEW_BYTES`] 的不算。
fn find_overview(entries: &[Entry<'_>], prefix: &str) -> Option<String> {
    entries
        .iter()
        .filter(|entry| entry.regular())
        .filter(|entry| {
            entry
                .size
                .is_some_and(|size| size <= MAX_OVERVIEW_BYTES as f64)
        })
        .find(|entry| {
            entry
                .path
                .strip_prefix(prefix)
                .is_some_and(|name| !name.contains('/') && is_overview_name(name))
        })
        .map(|entry| entry.path.to_owned())
}

/// 解析目录树接口的响应体，按安装时的规则返回仓库中的插件，按目录名排序。
///
/// 没有找到插件时返回空列表。
///
/// # Errors
///
/// 响应体不是目录树，目录树被截断而根目录没有 `plugin.json`，或插件超过数量上限时返回原因。
pub(crate) fn parse_tree(body: &[u8]) -> Result<Vec<OverviewSlot>, CommunityError> {
    let invalid = || CommunityError::Other(Failure::Invalid.message());
    let text = std::str::from_utf8(body).map_err(|_| invalid())?;
    let root = Json::parse(text).ok_or_else(invalid)?;
    let items = root
        .get("tree")
        .and_then(Json::as_array)
        .ok_or_else(invalid)?;
    let entries: Vec<Entry<'_>> = items
        .iter()
        .filter_map(|item| {
            Some(Entry {
                path: item.get("path")?.as_str()?,
                kind: item.get("type")?.as_str()?,
                mode: item.get("mode")?.as_str()?,
                size: item.get("size").and_then(Json::as_number),
            })
        })
        .collect();
    if entries
        .iter()
        .any(|entry| entry.path == MANIFEST && entry.regular())
    {
        let overview = find_overview(&entries, "");
        return Ok(vec![OverviewSlot {
            folder: String::new(),
            overview,
        }]);
    }
    // 截断的目录树可能缺少某些插件目录中的清单，无法按安装的规则确定插件。
    if root.get("truncated").and_then(Json::as_bool) == Some(true) {
        return Err(invalid());
    }
    let mut folders: Vec<&str> = entries
        .iter()
        .filter(|entry| entry.folder() && plugin_dir_name(entry.path))
        .map(|entry| entry.path)
        .filter(|folder| {
            let manifest = format!("{folder}/{MANIFEST}");
            (entries.iter()).any(|entry| entry.path == manifest && entry.regular())
        })
        .collect();
    folders.sort_unstable();
    let folders = within_limit(folders).map_err(CommunityError::Other)?;
    Ok(folders
        .into_iter()
        .map(|folder| OverviewSlot {
            overview: find_overview(&entries, &format!("{folder}/")),
            folder: folder.to_owned(),
        })
        .collect())
}

/// 把取回的介绍原文 `body` 转为文字，超过 [`MAX_OVERVIEW_BYTES`] 或不是有效的 UTF-8 时返回
/// `None`，按没有介绍处理。
pub(crate) fn parse_overview(body: Vec<u8>) -> Option<String> {
    (body.len() as u64 <= MAX_OVERVIEW_BYTES)
        .then(|| String::from_utf8(body).ok())
        .flatten()
}

/// 在 Markdown 中原样显示 `text`：每个 ASCII 标点前加反斜杠。
fn escape_markdown(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch.is_ascii_punctuation() {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// 把各插件的介绍 `items`（目录名与介绍文字）写成阅读标签中的 Markdown。
///
/// 只有一个插件时为它的介绍本身。有多个插件时每个插件以目录名为标题，其后是它的介绍，没有
/// 介绍时为一行强调的「没有介绍」。所有插件都没有介绍时只说明仓库没有介绍。
pub(crate) fn overview_text(items: &[(String, Option<String>)]) -> String {
    if items.iter().all(|(_, text)| text.is_none()) {
        return t!("settings-plugin-community-overview-none").to_owned();
    }
    if let [(_, Some(text))] = items {
        return text.clone();
    }
    let mut out = String::new();
    for (folder, text) in items {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str("# ");
        out.push_str(&escape_markdown(folder));
        out.push_str("\n\n");
        match text {
            Some(text) => out.push_str(text.trim_end()),
            None => {
                out.push('*');
                out.push_str(&escape_markdown(t!(
                    "settings-plugin-community-overview-missing"
                )));
                out.push('*');
            }
        }
    }
    out.push('\n');
    out
}

/// 取回仓库 `full_name` 中各插件的介绍并写成 Markdown。
///
/// # Errors
///
/// 名称无效、目录树或某个介绍未能取回时返回原因。
fn fetch_overview(full_name: &str) -> Result<String, CommunityError> {
    let invalid = || CommunityError::Other(Failure::Invalid.message());
    let url = tree_url(full_name).ok_or_else(invalid)?;
    let accept = "Accept: application/vnd.github+json";
    let body = super::github::api_get(&url, &[accept], FETCH_TIMEOUT, MAX_TREE_BYTES)?;
    let mut items = Vec::new();
    for slot in parse_tree(&body)? {
        let text = match slot.overview {
            Some(path) => {
                let url = raw_url(full_name, &path).ok_or_else(invalid)?;
                let body = super::github::raw_get(&url, FETCH_TIMEOUT, MAX_OVERVIEW_BYTES)?;
                parse_overview(body)
            }
            None => None,
        };
        items.push((slot.folder, text));
    }
    Ok(overview_text(&items))
}

impl App {
    /// 在只读的阅读标签中打开第 `index` 个社区插件仓库中各插件的介绍，已打开时切换到该标签。
    ///
    /// 独立设置窗口把仓库交给编辑窗口打开，社区列表的序号只在本窗口中有效。
    pub(in crate::app) fn open_community_overview(&mut self, index: usize) {
        let Some(item) = self.community_plugin_at(index) else {
            return;
        };
        let (full_name, html_url) = (item.full_name.clone(), item.html_url.clone());
        if self.is_settings_window() {
            self.hand_to_editor(crate::winc::EditorRequest::CommunityOverview(
                full_name, html_url,
            ));
        } else {
            self.open_community_overview_of(full_name, html_url);
        }
    }

    /// 在只读的阅读标签中打开仓库 `full_name`（主页地址 `html_url`）中各插件的介绍，已打开时
    /// 切换到该标签。
    ///
    /// 标签先显示正在读取，内容在后台取回。
    pub(in crate::app) fn open_community_overview_of(
        &mut self,
        full_name: String,
        html_url: String,
    ) {
        if tree_url(&full_name).is_none() {
            return;
        }
        let title = t!(
            "settings-plugin-community-overview-title",
            repo = full_name.as_str()
        );
        let source = DocSource::CommunityOverview {
            full_name: full_name.clone(),
            html_url,
        };
        if self.focus_doc_tab(&source) {
            return;
        }
        let id = self.show_doc_tab(&title, Reading::Loading, Some(source));
        self.fetch_community_overview(id, &full_name);
    }

    /// 在后台取回仓库 `full_name` 中各插件的介绍，结果送回标签 `id`。
    ///
    /// 没有事件循环（测试）时不请求网络。
    pub(in crate::app) fn fetch_community_overview(&mut self, id: DocumentId, full_name: &str) {
        let Some(proxy) = self.link.proxy.clone() else {
            return;
        };
        let full_name = full_name.to_owned();
        winc_editor::background::spawn_blocking(move || {
            let event = PluginDocEvent::CommunityOverview(id, fetch_overview(&full_name));
            let _ = proxy.send_event(UserEvent::PluginDoc(Box::new(event)));
        });
    }

    /// 把取回的介绍换入标签 `id`，未能取回时标签中说明并提示原因。标签已经关闭时不再打开。
    pub(in crate::app) fn community_overview_loaded(
        &mut self,
        id: DocumentId,
        result: Result<String, CommunityError>,
    ) {
        let result = result.map_err(|error| {
            tab_error(&error, |reason| {
                t!("settings-plugin-community-overview-failed", reason = reason)
            })
        });
        self.community_tab_loaded(id, result);
    }
}
