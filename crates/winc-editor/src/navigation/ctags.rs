//! Universal / Exuberant Ctags `tags` 文件的零堆索引二分查询。
//!
//! 标准的 `tags` 文件按标签名有序排列（每行 `<name>\t<file>\t<excmd>[;"\t<fields...>]`）。
//! 直接在字节切片上做 `O(log N)` 二分查找，无需把所有符号解析进 `HashMap`，冷启动和常驻内存开销近乎为 0。

/// `tags` 文件中的一条符号记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagEntry {
    /// 符号名。
    pub name: String,
    /// 相对 `tags` 所在目录的文件路径（统一 `/` 分隔）。
    pub file: String,
    /// 从 0 起的行号（当 `excmd` 直接为行号或扩展字段含 `line:N` 时可直接定位）。
    pub line: Option<usize>,
    /// 当缺少行号时，由 `/^...$/` 提取的精确搜索行文本。
    pub pattern: Option<String>,
}

/// 单个符号最多返回的标签条数上限，避免超大仓常见名字展开过多条目。
pub const MAX_TAG_HITS: usize = 64;

/// 在按字节序排序的 `tags` 文件字节切片中查找名为 `name` 的符号。
///
/// 先做区分大小写的 `O(log N)` 二分定位；当 `ignore_case` 为真且未命中或文件按折叠序排列时，
/// 对前 2 MB 以内的文件做一次轻量扫描兜底。
pub fn lookup(bytes: &[u8], name: &str, ignore_case: bool) -> Vec<TagEntry> {
    if bytes.is_empty() || name.is_empty() {
        return Vec::new();
    }
    let needle = name.as_bytes();
    let mut hits = binary_lookup(bytes, needle);
    if hits.is_empty() && ignore_case && bytes.len() <= 2 * 1024 * 1024 {
        hits = linear_ignore_case(bytes, name);
    }
    hits
}

/// 在有序 `tags` 字节中二分查找所有标签名等于 `needle` 的行。
fn binary_lookup(bytes: &[u8], needle: &[u8]) -> Vec<TagEntry> {
    let len = bytes.len();
    let mut lo = 0usize;
    let mut hi = len;

    // 寻找第一个标签名 `>= needle` 的行首偏移。
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let line_start = align_line_start(bytes, mid);
        let line_end = line_end_from(bytes, line_start);
        let tag = tag_name(&bytes[line_start..line_end]);
        if tag < needle {
            lo = (line_end + 1).min(len);
        } else {
            hi = line_start;
        }
    }

    let mut out = Vec::new();
    let mut pos = align_line_start(bytes, lo);
    while pos < len && out.len() < MAX_TAG_HITS {
        let end = line_end_from(bytes, pos);
        let line = &bytes[pos..end];
        let tag = tag_name(line);
        if tag == needle {
            if let Some(entry) = parse_line(line) {
                out.push(entry);
            }
        } else if tag > needle {
            break;
        }
        pos = (end + 1).min(len);
    }
    out
}

/// 区分大小写未命中且需要不区分大小写查找时的线性兜底。
fn linear_ignore_case(bytes: &[u8], name: &str) -> Vec<TagEntry> {
    let mut out = Vec::new();
    for line in bytes.split(|&b| b == b'\n') {
        if out.len() >= MAX_TAG_HITS {
            break;
        }
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.is_empty() || line.starts_with(b"!_TAG_") {
            continue;
        }
        let Ok(tag) = std::str::from_utf8(tag_name(line)) else {
            continue;
        };
        if tag.eq_ignore_ascii_case(name)
            && let Some(entry) = parse_line(line)
        {
            out.push(entry);
        }
    }
    out
}

/// 返回包含偏移 `pos` 的行首位置（上一个 `\n` 之后，或 0）。
fn align_line_start(bytes: &[u8], pos: usize) -> usize {
    if pos == 0 {
        return 0;
    }
    let pos = pos.min(bytes.len());
    match memchr::memrchr(b'\n', &bytes[..pos]) {
        Some(nl) => nl + 1,
        None => 0,
    }
}

/// 返回从 `start` 起当前行的结束位置（`\n` 的偏移或切片末尾）。
fn line_end_from(bytes: &[u8], start: usize) -> usize {
    match memchr::memchr(b'\n', &bytes[start..]) {
        Some(rel) => start + rel,
        None => bytes.len(),
    }
}

/// 返回一行中第一个 `\t` 之前的标签名字节。
fn tag_name(line: &[u8]) -> &[u8] {
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    match memchr::memchr(b'\t', line) {
        Some(tab) => &line[..tab],
        None => line,
    }
}

/// 解析一行 ctags 记录；头部注释（`!_TAG_*`）或格式无效的行返回 `None`。
fn parse_line(line: &[u8]) -> Option<TagEntry> {
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    if line.is_empty() || line.starts_with(b"!_TAG_") {
        return None;
    }
    let text = std::str::from_utf8(line).ok()?;
    let (name, rest) = text.split_once('\t')?;
    let (file, excmd_and_ext) = rest.split_once('\t')?;
    if name.is_empty() || file.is_empty() {
        return None;
    }
    let (excmd, ext_fields) = match excmd_and_ext.split_once(";\"\t") {
        Some((cmd, ext)) => (cmd, Some(ext)),
        None => (excmd_and_ext.trim_end_matches(";\""), None),
    };
    let mut line_no = parse_excmd_line(excmd);
    if line_no.is_none()
        && let Some(ext) = ext_fields
    {
        line_no = ext.split('\t').find_map(|field| {
            let num = field.strip_prefix("line:")?;
            num.parse::<usize>().ok().and_then(|n| n.checked_sub(1))
        });
    }
    let pattern = parse_excmd_pattern(excmd);
    Some(TagEntry {
        name: name.to_owned(),
        file: file.replace('\\', "/"),
        line: line_no,
        pattern,
    })
}

/// 解析纯行号形式的 `excmd`（如 `42` 或 `42;`），返回从 0 起的行号。
fn parse_excmd_line(excmd: &str) -> Option<usize> {
    let trimmed = excmd.trim().trim_end_matches(';');
    if !trimmed.is_empty() && trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return trimmed.parse::<usize>().ok().and_then(|n| n.checked_sub(1));
    }
    None
}

/// 解析 `/^...$/` 或 `/.../` 形式的正则搜索 `excmd`，还原 ctags 转义。
fn parse_excmd_pattern(excmd: &str) -> Option<String> {
    let trimmed = excmd.trim();
    let inner = trimmed.strip_prefix('/')?.strip_suffix('/')?;
    let inner = inner.strip_prefix('^').unwrap_or(inner);
    let inner = inner.strip_suffix('$').unwrap_or(inner);
    if inner.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\'
            && let Some(next) = chars.next()
        {
            out.push(next);
        } else {
            out.push(c);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_TAGS: &[u8] = concat!(
        "!_TAG_FILE_FORMAT\t2\t/extended format/\n",
        "!_TAG_FILE_SORTED\t1\t/0=unsorted, 1=sorted, 2=foldcase/\n",
        "Alpha\tsrc/alpha.rs\t/^pub struct Alpha {$/;\"\ts\tline:12\n",
        "alpha\tsrc/a.rs\t5;\"\tf\n",
        "alpha\tsrc/b.rs\t/^pub fn alpha() {$/;\"\tf\n",
        "zeta\tsrc/z.rs\t/^fn zeta() {$/;\"\tf\tline:30\n",
    )
    .as_bytes();

    #[test]
    fn binary_search_finds_all_matching_entries_and_parses_line_or_pattern() {
        let hits = lookup(SAMPLE_TAGS, "alpha", false);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].file, "src/a.rs");
        assert_eq!(hits[0].line, Some(4));
        assert_eq!(hits[1].file, "src/b.rs");
        assert_eq!(hits[1].line, None);
        assert_eq!(hits[1].pattern.as_deref(), Some("pub fn alpha() {"));

        let upper = lookup(SAMPLE_TAGS, "Alpha", false);
        assert_eq!(upper.len(), 1);
        assert_eq!(upper[0].line, Some(11));

        let last = lookup(SAMPLE_TAGS, "zeta", false);
        assert_eq!(last.len(), 1);
        assert_eq!(last[0].file, "src/z.rs");
        assert_eq!(last[0].line, Some(29));

        assert!(lookup(SAMPLE_TAGS, "missing", false).is_empty());
    }

    #[test]
    fn ignore_case_fallback_matches_differing_case() {
        let hits = lookup(SAMPLE_TAGS, "ZETA", true);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].file, "src/z.rs");
    }
}
