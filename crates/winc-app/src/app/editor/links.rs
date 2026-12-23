//! 源代码中的链接：`⌘` 单击（其他平台为 `Ctrl` 单击）、右键菜单和命令打开光标处的网址、
//! Markdown 链接、维基链接，或引号中指向现有文件的路径；按住修饰键时鼠标下的链接加下划线，
//! 代码中可以转到定义的名字同样加下划线。

use super::*;
use crate::app::preview::markdown::local_target;
use winc_editor::links::{Link, Target as LinkTarget, link_at, quoted_at, reference_at};
use winc_editor::resolve::{ResolvedTarget, resolve_reference};
use winc_i18n::t;
use winc_preview::markdown::syntax::WIKI;
use winc_syntax::TokenKind;

/// 查找链接时一行最多读取的字符数；更长的行不查找。
///
/// 取自调参：远长于常见的网址和 Markdown 行，限制鼠标每次移动时读取的文字。
const LINE_MAX: usize = 4096;

/// 没有可转到定义的名字的语言：纯文本、文档、数据和配置格式。接入语言服务器时不受此限。
const NAMELESS: &[&str] = &[
    "apache",
    "asciidoc",
    "caddy",
    "codeowners",
    "csv",
    "diff",
    "dotenv",
    "gitattributes",
    "http",
    "ignore",
    "ini",
    "json",
    "kdl",
    "latex",
    "log",
    "markdown",
    "mdx",
    "mermaid",
    "nginx",
    "properties",
    "restructuredtext",
    "svg",
    "text",
    "toml",
    "tsv",
    "typst",
    "xml",
    "yaml",
];

/// 判断标记文档中的一行是否属于内嵌代码时，高亮状态未缓存的情况下最多推算的行数。
const EMBED_SCAN: usize = 2000;

/// 源代码中的一处链接。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TextLink {
    /// 所在的文档及其版本号；文档修改后位置不再有效。
    pub doc: DocumentId,
    pub revision: u64,
    /// 链接的起止位置（字符偏移）。
    pub from: usize,
    pub to: usize,
    /// 地址，写法同预览中链接的地址：维基链接以 [`WIKI`] 开头；为 `None` 时是名字，单击转到
    /// 定义。
    pub url: Option<String>,
    /// 已由三层路径解析器命中的目标文件与可选行/列范围；为 `Some` 时直接跳转，避免重复解析。
    pub resolved: Option<ResolvedTarget>,
    /// 差异视图中所在的一侧（`LEFT` / `RIGHT`）；普通编辑区中为 `None`。
    pub diff_side: Option<usize>,
}

impl App {
    /// 打开链接的修饰键是否按下：macOS 上是 `⌘`，其他平台是 `Ctrl`。
    pub(in crate::app) fn link_modifier(&self) -> bool {
        if cfg!(target_os = "macos") {
            self.pointer.modifiers.super_key()
        } else {
            self.pointer.modifiers.control_key()
        }
    }

    /// 返回当前文档中位置 `pos` 处的链接；Markdown 链接和维基链接只在 Markdown 文件中查找。
    /// 预览图片时，文件是否存在由后台读取任务检查。
    fn text_link_at(&self, pos: usize, preview: bool) -> Option<TextLink> {
        let doc = self.editor.active().filter(|doc| doc.shows_text())?;
        let text = doc.text();
        let (line, col) = text.pos_to_line_col(pos);
        let len = text.line_len(line);
        if len > LINE_MAX {
            return None;
        }
        let start = pos - col;
        let content = doc.text_range(start, start + len)?;
        let language_id = doc.highlighter.language().id;
        let markdown = language_id == "markdown";
        let (link, resolved) = if let Some(link) = link_at(&content, col, markdown) {
            (link, None)
        } else if preview {
            (quoted_at(&content, col)?, None)
        } else {
            let (link, target) =
                self.code_reference_at(doc.path.as_deref()?, &content, col, language_id)?;
            (link, Some(target))
        };
        let url = match link.target {
            LinkTarget::Address(address) => address,
            LinkTarget::Wiki(name) => format!("{WIKI}{name}"),
        };
        Some(TextLink {
            doc: doc.id,
            revision: doc.revision,
            from: start + link.cols.start,
            to: start + link.cols.end,
            url: Some(url),
            resolved,
            diff_side: None,
        })
    }

    /// 返回指针所在链接及其图片路径。只解析文件地址，不下载网络图片。
    pub(in crate::app) fn image_link_at(&self, pos: usize) -> Option<(TextLink, PathBuf)> {
        let link = self.text_link_at(pos, true)?;
        if !(link.from..link.to).contains(&pos) {
            return None;
        }
        let url = link.url.as_deref()?;
        let path = if let Some(name) = url.strip_prefix(WIKI) {
            let name = name.split('#').next()?.trim();
            self.wiki_file(name, true)?
        } else {
            local_target(self.editor.active()?.path.as_deref()?, url)?
        };
        crate::app::preview::images::is_picture_file(&path).then_some((link, path))
    }

    /// 返回文档 `from` 中一行 `line` 第 `col` 列处的引号路径或非引号导入/包含引用及其解析结果。
    ///
    /// 优先通过内存文件表 [`FileIndex`] 与项目/用户规则零 `stat` 解析；兼容省略扩展名、目录入口、
    /// 别名（`@/`、`tsconfig.json`、`go.mod`、`Cargo.toml`、`navigation.aliases`）与 `:行:列` 跳转。
    fn code_reference_at(
        &self,
        from: &Path,
        line: &str,
        col: usize,
        language_id: &str,
    ) -> Option<(Link, ResolvedTarget)> {
        let link = quoted_at(line, col).or_else(|| reference_at(line, col, language_id))?;
        let LinkTarget::Address(address) = &link.target else {
            return None;
        };
        let rules = self.navigation_rules(Some(from));
        let allow_fs = !winc_backend::is_remote(from);
        if let Some(target) = resolve_reference(
            address,
            from,
            language_id,
            &rules,
            &self.overlays.picker.index,
            allow_fs,
        ) {
            return Some((link, target));
        }
        // 兜底：保留 `file://`、URL 转义及远端文件树中已记录的路径解析。
        let path = local_target(from, address)?;
        let exists = if winc_backend::is_remote(&path) {
            self.known_folder(&path) == Some(false)
        } else {
            winc_backend::fs::is_file(&path)
        };
        exists.then_some((link, ResolvedTarget { path, pos: None }))
    }

    /// 返回代码中位置 `pos` 处可以转到定义的名字；关键字、注释、字符串和数字中的不算。
    ///
    /// 未接入语言服务器时，标记语言只在内嵌的脚本和样式中查找，标签和正文不算。
    fn definition_name_at(&self, pos: usize) -> Option<TextLink> {
        let doc = self.editor.active().filter(|doc| doc.shows_text())?;
        let language = doc.highlighter.language();
        let text = doc.text();
        if !doc.lsp_attached() {
            if NAMELESS.contains(&language.id) {
                return None;
            }
            let caret = Selection::new(pos, pos);
            let code = || (doc.highlighter).comment_scope(text, caret, EMBED_SCAN).1;
            if language.tag_indent && code().id == language.id {
                return None;
            }
        }
        let (line, col) = text.pos_to_line_col(pos);
        let len = text.line_len(line);
        if len > LINE_MAX {
            return None;
        }
        let start = pos - col;
        let chars: Vec<char> = doc.text_range(start, start + len)?.chars().collect();
        let range = navigable_name_range(language, &doc.highlighter, line, &chars, col)?;
        Some(TextLink {
            doc: doc.id,
            revision: doc.revision,
            from: start + range.start,
            to: start + range.end,
            url: None,
            resolved: None,
            diff_side: None,
        })
    }

    /// 返回差异视图第 `side` 侧中位置 `pos` 处可以转到定义的名字。
    fn diff_definition_name_at(&self, side: usize, pos: usize) -> Option<TextLink> {
        let doc = self.editor.active()?;
        let view = doc.diff.as_deref()?;
        let text_side = view.side(side);
        let language = text_side.highlighter.language();
        if NAMELESS.contains(&language.id) {
            return None;
        }
        let text = &text_side.text;
        let line = text.char_to_line(pos.min(text.len_chars()));
        let line_start = text.line_to_char(line);
        let slice = text.line(line);
        if slice.len_chars() > LINE_MAX + 2 {
            return None;
        }
        let col = pos.saturating_sub(line_start);
        let chars: Vec<char> = slice
            .chars()
            .take_while(|c| !matches!(c, '\n' | '\r'))
            .collect();
        if chars.len() > LINE_MAX {
            return None;
        }
        let range = navigable_name_range(language, &text_side.highlighter, line, &chars, col)?;
        Some(TextLink {
            doc: doc.id,
            revision: doc.revision,
            from: line_start + range.start,
            to: line_start + range.end,
            url: None,
            resolved: None,
            diff_side: Some(side),
        })
    }

    /// 返回光标处的链接。
    pub(in crate::app) fn link_at_caret(&self) -> Option<TextLink> {
        let caret = self.editor.active()?.selection.head;
        self.text_link_at(caret, false)
    }

    /// 打开光标处的链接，返回光标是否在链接上。
    pub(in crate::app) fn open_link_at_caret(&mut self) -> bool {
        self.open_link_at_caret_in(false)
    }

    /// 打开光标处的链接；`beside` 为真时在旁边窗格打开已解析的本地文件链接。
    pub(in crate::app) fn open_link_at_caret_in(&mut self, beside: bool) -> bool {
        let Some(link) = self.link_at_caret() else {
            return false;
        };
        if let Some(target) = link.resolved {
            self.open_resolved_target(target, beside);
            return true;
        }
        let Some(url) = link.url else {
            return false;
        };
        self.open_link(&url);
        true
    }

    /// 打开三层路径解析器命中的目标文件；带有 `:行:列` / `#L行` 时打开后跳到对应位置。
    fn open_resolved_target(&mut self, target: ResolvedTarget, beside: bool) {
        let open = move |app: &mut App| {
            let pos = target.pos;
            app.open_path_then(&target.path, move |app| {
                if let Some(pos) = pos {
                    app.jump_to_target(pos);
                }
            });
        };
        if beside {
            self.in_side_pane(open);
        } else {
            open(self);
        }
    }

    /// 打开光标处的链接；光标不在链接上时提示。
    pub(in crate::app) fn open_caret_link(&mut self) {
        if !self.open_link_at_caret() {
            self.flash(t!("editor-no-link"));
        }
    }

    /// 记下按住修饰键时鼠标下的链接或名字，供绘制下划线和切换指针；鼠标移动、修饰键变化时
    /// 调用，按住修饰键期间每绘制完一帧也调用（滚动、输入会改变鼠标下的文字）。
    pub(in crate::app) fn update_text_link(&mut self) {
        let link = (self.link_modifier())
            .then(|| self.in_hovered_pane(|app| app.link_under_mouse()))
            .flatten();
        if self.pointer.link != link {
            self.pointer.link = link;
            self.update_cursor_icon();
            self.request_redraw();
        }
    }

    /// 返回搜索结果标签页中位置 `pos` 所在可跳转行的整行范围，供按住修饰键时加下划线和切换指针。
    fn result_link_at(&self, pos: usize) -> Option<TextLink> {
        let doc = self.editor.active().filter(|doc| doc.shows_text())?;
        let links = self
            .panels
            .global
            .result_editors
            .get(&doc.id)
            .filter(|links| links.revision == doc.revision)?;
        let text = doc.text();
        let (line, _) = text.pos_to_line_col(pos);
        links.lines.get(line)?.as_ref()?;
        let from = text.line_start(line);
        let to = if line + 1 < text.line_count() {
            text.line_start(line + 1).saturating_sub(1)
        } else {
            text.end_pos()
        };
        Some(TextLink {
            doc: doc.id,
            revision: doc.revision,
            from,
            to,
            url: None,
            resolved: None,
            diff_side: None,
        })
    }

    /// 返回前台窗格中鼠标指着的链接或名字；鼠标在行尾之后的空白处时没有。
    fn link_under_mouse(&self) -> Option<TextLink> {
        let (x, y) = self.pointer.mouse;
        if self.over_editor_text() {
            let pos = self.pos_under(x, y)?;
            return (self.result_link_at(pos))
                .or_else(|| self.text_link_at(pos, false))
                .or_else(|| self.definition_name_at(pos))
                .filter(|link| (link.from..link.to).contains(&pos));
        }
        let (side, pos) = self.diff_side_and_pos_at(x, y)?;
        self.diff_definition_name_at(side, pos)
            .filter(|link| (link.from..link.to).contains(&pos))
    }

    /// 在源代码中跳到锚点 `anchor` 对应的标题行，返回是否找到；锚点的算法同预览。
    pub(in crate::app) fn go_to_heading(&mut self, anchor: &str) -> bool {
        let Some(text) = self
            .editor
            .active()
            .and_then(|doc| doc.text_range(0, usize::MAX))
        else {
            return false;
        };
        let wanted = crate::app::preview::markdown::percent_decode(anchor).to_lowercase();
        let md = winc_preview::markdown::parse(&text);
        let Some(block) = (md.heading_keys().iter()).position(|key| key.as_ref() == Some(&wanted))
        else {
            return false;
        };
        let line = md.lines[block];
        self.go_to(line, 0, 0);
        true
    }
}

/// 返回第 `line` 行 `col` 列处可跳转到定义的标识符列范围；关键字、注释、字符串和数字不算。
fn navigable_name_range(
    language: &winc_syntax::Language,
    highlighter: &winc_syntax::Highlighter,
    line: usize,
    chars: &[char],
    col: usize,
) -> Option<std::ops::Range<usize>> {
    let range = language.name_range(chars, col)?;
    let mut tokens = Vec::new();
    if !highlighter.known_code_tokens(line, &mut tokens) {
        return None;
    }
    let kind = tokens
        .iter()
        .find(|t| (t.start..t.end).contains(&range.start));
    if kind.is_some_and(|t| {
        matches!(
            t.kind,
            TokenKind::Keyword
                | TokenKind::Comment
                | TokenKind::String
                | TokenKind::Escape
                | TokenKind::Number
        )
    }) {
        return None;
    }
    Some(range)
}
