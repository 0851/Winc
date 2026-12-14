//! 代码插件的主进程与页面声明。

mod binaries;

use std::collections::BTreeSet;

use crate::{Json, split_tool_command};

use super::ButtonIcon;
use super::interface::button_icon;
use super::issue::{Expected, Issue, Reason, Report, optional_choice, text_field, unknown_keys};
use super::keys::{MAIN_FIELDS, PAGE_FIELDS, PAGE_PLACES};
use super::scope::Scope;
use super::snippets::split_owned;
use super::{
    ContextVariable, KeybindingTarget, Platform, Platforms, Plugin, Reference, references, written,
};

pub use binaries::{Arch, Binary, BinaryEntry};

/// 单个插件最多声明的页面数。
pub const MAX_PAGES: usize = 32;

/// `main.documents` 最多列出的语言数。
pub const MAX_DOCUMENT_LANGUAGES: usize = 64;

/// 单个页面的 `opens` 最多列出的文件名模式数。
pub const MAX_PAGE_OPENS: usize = 32;

/// 插件的主进程。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MainProcess {
    /// 启动进程的命令行，可以引用 `${plugin:dir}`。
    pub command: String,
    /// 各系统的独立启动命令，使用通用命令时为空。
    pub commands: Vec<(Platform, String)>,
    /// 进程可运行的系统。
    pub platforms: Platforms,
    /// 进程跟踪的文本文档的语言标识，`*` 表示所有语言。为空时不跟踪文档。
    pub documents: Vec<String>,
    /// 按系统与架构声明的预编译程序，没有声明时为空。
    pub binaries: Vec<BinaryEntry>,
}

/// 预览页面的语言或文件名匹配条件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preview {
    /// 精确匹配的语言标识。
    pub languages: Vec<String>,
    /// 只匹配文件名的模式。
    pub patterns: Vec<String>,
}

/// 由主进程绘制内容的页面。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    /// 插件内的页面标识。
    pub id: String,
    /// 页面标题，显示在标签上。
    pub title: String,
    /// 由这个页面打开的文件的文件名模式，`*` 匹配任意多个字符，`?` 匹配一个字符。为空时页面
    /// 不打开文件。
    pub opens: Vec<String>,
    /// 作为源文档的预览时使用的条件。
    pub preview: Option<Preview>,
    /// 是否显示在侧栏。
    pub sidebar: bool,
    /// 侧栏视图切换中的图标。
    pub icon: Option<ButtonIcon>,
}

/// 读取清单顶层的 `main`。无效时把问题记入 `report` 并返回 `None`。
pub(super) fn read(root: &Json, plugin: &Plugin, report: &mut Report) -> Option<MainProcess> {
    let item = root.get("main")?;
    let scope = Scope {
        platforms: plugin.platforms,
        permissions: &plugin.permissions,
        settings: &[],
        inputs: &[],
        problem_patterns: &[],
    };
    let mut notes = Vec::new();
    let parsed = MainProcess::parse(item, &scope, &mut notes);
    for note in notes {
        report.top(note.at("main"), false);
    }
    match parsed {
        Ok(main) => Some(main),
        Err(issue) => {
            report.top(issue.at("main"), true);
            None
        }
    }
}

impl MainProcess {
    fn parse(item: &Json, scope: &Scope<'_>, notes: &mut Vec<Issue>) -> Result<Self, Issue> {
        if item.as_object().is_none() {
            return Err(Reason::Type(Expected::Object).into());
        }
        notes.extend(unknown_keys(item, MAIN_FIELDS));
        let mut platforms = Platforms::read(item, scope.platforms)?;
        let mut commands = Vec::new();
        let command = if let Some(map) = item.get("command").filter(|v| v.as_object().is_some()) {
            if let Some(issue) = unknown_keys(map, super::keys::PLATFORM_VALUE_KEYS)
                .into_iter()
                .next()
            {
                return Err(issue.at("command"));
            }
            if map.get("default").is_some() {
                text_field(map, "default").map_err(|i| i.at("command"))?;
            }
            let mut available = Platforms::default();
            for platform in Platforms::ALL.iter() {
                let name = if map.get(platform.key()).is_some() {
                    platform.key()
                } else if platforms.contains(platform) && map.get("default").is_some() {
                    "default"
                } else {
                    continue;
                };
                if !platforms.contains(platform) {
                    return Err(Issue::from(Reason::UndeclaredPlatform(name.into()))
                        .at(name)
                        .at("command"));
                }
                let line = text_field(map, name).map_err(|i| i.at("command"))?;
                check_command(&line, scope, platform.into())
                    .map_err(|i| i.at(name).at("command"))?;
                commands.push((platform, line));
                available = available.with(platform);
            }
            if available.is_empty() {
                return Err(Issue::from(Reason::Empty).at("command"));
            }
            platforms = available;
            commands
                .iter()
                .find(|(p, _)| *p == Platform::LOCAL)
                .map(|(_, s)| s.clone())
                .unwrap_or_default()
        } else {
            let line = text_field(item, "command")?;
            check_command(&line, scope, platforms).map_err(|i| i.at("command"))?;
            line
        };
        let documents = read_documents(item).map_err(|issue| issue.at("documents"))?;
        let binaries = binaries::read(item, platforms, notes).map_err(|i| i.at("binaries"))?;
        Ok(Self {
            command,
            commands,
            platforms,
            documents,
            binaries,
        })
    }

    /// 返回清单为本机系统与架构声明的预编译程序，没有声明时为 `None`。
    pub fn binary(&self) -> Option<&Binary> {
        let arch = Arch::local()?;
        (self.binaries.iter())
            .find(|(platform, each, _)| *platform == Platform::LOCAL && *each == arch)
            .map(|(_, _, binary)| binary)
    }
}

/// 读取 `main.documents`：语言标识或 `*` 组成的数组，重复的项只保留一次。没有时为空。
fn read_documents(item: &Json) -> Result<Vec<String>, Issue> {
    let Some(value) = item.get("documents") else {
        return Ok(Vec::new());
    };
    let items = value.as_array().ok_or(Reason::Type(Expected::Strings))?;
    if items.len() > MAX_DOCUMENT_LANGUAGES {
        return Err(Reason::Limit(MAX_DOCUMENT_LANGUAGES).into());
    }
    let mut languages = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let text = (item.as_str().filter(|text| !text.trim().is_empty()))
            .ok_or_else(|| Issue::from(Reason::Type(Expected::Text)).index(index))?;
        if !languages.iter().any(|each| each == text) {
            languages.push(text.to_owned());
        }
    }
    Ok(languages)
}

/// 检查主进程命令只引用 `${plugin:dir}`，且权限覆盖它直接启动的程序和参数。
fn check_command(command: &str, scope: &Scope<'_>, platforms: Platforms) -> Result<(), Issue> {
    for reference in references(command).filter_map(|(_, reference)| reference) {
        let name = written(reference);
        let reason = match reference {
            Reference::Context(ContextVariable::PluginDir) => continue,
            Reference::Unknown(_) => Reason::UnknownVariable(name.clone()),
            _ => Reason::MainVariable(name.clone()),
        };
        return Err(Issue::from(reason).marking(&name));
    }
    let words = split_tool_command(command, None).unwrap_or_default();
    match words.split_first() {
        Some((program, args)) => scope.permitted_direct(program, args, platforms),
        None => Err(Reason::UncoveredLine.into()),
    }
}

impl Page {
    fn parse(item: &Json, notes: &mut Vec<Issue>) -> Result<Self, Issue> {
        if item.as_object().is_none() {
            return Err(Reason::Type(Expected::Object).into());
        }
        notes.extend(unknown_keys(item, PAGE_FIELDS));
        let id = super::local_id(item)?;
        let title = text_field(item, "title")?;
        let opens = read_patterns(item, "opens").map_err(|issue| issue.at("opens"))?;
        let place = optional_choice(item, "where", PAGE_PLACES)?;
        let sidebar = place == Some("sidebar");
        let preview = match (place, item.get("preview")) {
            (Some("preview"), Some(value)) => {
                Some(read_preview(value, notes).map_err(|i| i.at("preview"))?)
            }
            (Some("preview"), None) => return Err(Reason::Missing("preview").into()),
            (_, Some(_)) => return Err(Issue::from(Reason::Exclusive("where")).at("preview")),
            _ => None,
        };
        if (sidebar || preview.is_some()) && !opens.is_empty() {
            return Err(Issue::from(Reason::Exclusive("where")).at("opens"));
        }
        let icon = (item.get("icon").map(button_icon).transpose()).map_err(|i| i.at("icon"))?;
        Ok(Self {
            id,
            title,
            opens,
            preview,
            sidebar,
            icon,
        })
    }
}

fn read_preview(item: &Json, notes: &mut Vec<Issue>) -> Result<Preview, Issue> {
    if item.as_object().is_none() {
        return Err(Reason::Type(Expected::Object).into());
    }
    notes.extend(
        unknown_keys(item, &["languages", "patterns"])
            .into_iter()
            .map(|i| i.at("preview")),
    );
    let patterns = read_patterns(item, "patterns").map_err(|i| i.at("patterns"))?;
    let mut languages = Vec::new();
    if let Some(value) = item.get("languages") {
        let items = value
            .as_array()
            .ok_or_else(|| Issue::from(Reason::Type(Expected::Strings)).at("languages"))?;
        if items.is_empty() || items.len() > MAX_PAGE_OPENS {
            return Err(Issue::from(if items.is_empty() {
                Reason::Empty
            } else {
                Reason::TooMany(MAX_PAGE_OPENS)
            })
            .at("languages"));
        }
        for (i, value) in items.iter().enumerate() {
            let s = value
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| {
                    Issue::from(Reason::Type(Expected::Text))
                        .index(i)
                        .at("languages")
                })?;
            if languages.iter().any(|lang| lang == s) {
                return Err(Issue::from(Reason::Duplicate(s.to_owned()))
                    .index(i)
                    .at("languages"));
            }
            languages.push(s.to_owned());
        }
    }
    if languages.is_empty() && patterns.is_empty() {
        return Err(Reason::Empty.into());
    }
    Ok(Preview {
        languages,
        patterns,
    })
}

fn read_patterns(item: &Json, field: &str) -> Result<Vec<String>, Issue> {
    let Some(value) = item.get(field) else {
        return Ok(Vec::new());
    };
    let items = value.as_array().ok_or(Reason::Type(Expected::Strings))?;
    if items.is_empty() {
        return Err(Reason::Empty.into());
    }
    if items.len() > MAX_PAGE_OPENS {
        return Err(Reason::TooMany(MAX_PAGE_OPENS).into());
    }
    let mut patterns: Vec<String> = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let text = item
            .as_str()
            .ok_or_else(|| Issue::from(Reason::Type(Expected::Text)).index(index))?;
        if !valid_name_pattern(text) {
            return Err(Issue::from(Reason::BadFileName(text.to_owned())).index(index));
        }
        if patterns.iter().any(|each| each == text) {
            return Err(Issue::from(Reason::Duplicate(text.to_owned())).index(index));
        }
        patterns.push(text.to_owned());
    }
    Ok(patterns)
}

/// 文件名模式是否有效：非空，不含路径分隔符、盘符和控制字符，不是 `.` 或 `..`。
fn valid_name_pattern(text: &str) -> bool {
    !text.is_empty()
        && text != "."
        && text != ".."
        && !text.contains(['/', '\\', ':'])
        && !text.chars().any(char::is_control)
}

/// 解析 `contributes.pages`。没有有效的 `main` 时所有页面都无效。
pub(super) fn parse_pages(contributes: &Json, has_main: bool, report: &mut Report) -> Vec<Page> {
    let mut ids = BTreeSet::new();
    let mut count = 0;
    super::items(contributes, "pages", report, |item, notes| {
        count += 1;
        if count > MAX_PAGES {
            return Err(Reason::Limit(MAX_PAGES).into());
        }
        let page = Page::parse(item, notes)?;
        if !has_main {
            return Err(Reason::NoMain.into());
        }
        if !ids.insert(page.id.clone()) {
            return Err(Issue::from(Reason::PageTaken(page.id)).at("id"));
        }
        Ok(page)
    })
}

/// 清单中可以被页面和主进程动作目标指向的本插件内容。
pub(super) struct Own<'a> {
    /// 本插件的标识。
    pub plugin: &'a str,
    /// 本插件是否有有效的 `main`。
    pub main: bool,
    /// 本插件有效的页面。
    pub pages: &'a [Page],
}

impl Own<'_> {
    /// 检查 `page:` 与 `main:` 目标指向本插件，页面已声明，主进程有效。其他目标不检查。
    pub fn check(&self, target: &KeybindingTarget) -> Result<(), Issue> {
        let fail = |reason: Reason| Err(Issue::from(reason).at("command"));
        match target {
            KeybindingTarget::Page(id) => match self.local(id, "page:") {
                Some(page) if self.pages.iter().any(|each| each.id == page) => Ok(()),
                _ => fail(Reason::UnknownPage(id.clone())),
            },
            KeybindingTarget::Main(id) => match self.local(id, "main:") {
                None => fail(Reason::UnknownMain(id.clone())),
                Some(_) if !self.main => fail(Reason::NoMain),
                Some(_) => Ok(()),
            },
            _ => Ok(()),
        }
    }

    /// 返回带 `prefix` 的目标 `text` 中本插件内的标识，目标属于其他插件时为 `None`。
    fn local<'t>(&self, text: &'t str, prefix: &str) -> Option<&'t str> {
        let (plugin, local) = split_owned(text.strip_prefix(prefix)?)?;
        (plugin == self.plugin).then_some(local)
    }
}
