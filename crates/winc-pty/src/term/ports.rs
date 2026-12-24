//! 远端终端输出日志中的回环监听端口识别。
//!
//! 仅在远端终端启用（[`PortScanner::set_enabled`]），并跳过备用屏与历史回放。为了在高速
//! 刷屏时保持零热路径开销，先对行内单元格做单遍零分配预检：不含数字或不含 `:`/`p` 的行
//! 直接返回；命中预检的行写入复用缓冲区，再用纯 ASCII 字节扫描提取回环地址与端口，避免
//! 正则引擎与重复堆分配。

use super::row::{Row, SPACER};
use crate::protocol::{Attrs, Event};

/// 向前合并软换行（`wrapped`）的最大行数上限，防止超长单行退化为 O(N²)。
const MAX_WRAP_BACK: usize = 4;

/// 单次扫描复制到复用缓冲区的最大字节数（1 KiB 足够覆盖带前缀的监听日志）。
const MAX_SCAN_BYTES: usize = 1024;

/// 复用缓冲区超过此容量时收缩回常规大小。
const MAX_BUF_CAPACITY: usize = 2048;

/// 单轮 `take_events` 内最多上报的不同 `(host, port)` 个数，与 `helper::coalesce` 对齐。
const MAX_BATCH_PORTS: usize = 8;

/// 终端内的端口日志扫描状态。
#[derive(Debug, Default)]
pub(super) struct PortScanner {
    /// 是否启用识别：仅远端终端在历史回放完成后开启。
    enabled: bool,
    /// 复用的行文本缓冲区，避免每行堆分配。
    buf: String,
    /// 上次在 `take_events` 扫描无换行光标行时的签名 `(绝对行号, 非空列数)`，避免重复扫同一未变行。
    last_live: Option<(u64, usize)>,
    /// 本轮 `take_events` 之间已上报过的端口号，合并同一端口的不同回环别名，避免高频刷屏重复分配事件。
    batch_seen: [u16; MAX_BATCH_PORTS],
    batch_len: usize,
}

impl PortScanner {
    /// 开启或关闭端口识别。
    pub(super) fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        self.batch_len = 0;
        if !enabled {
            self.last_live = None;
            if self.buf.capacity() > MAX_BUF_CAPACITY {
                self.buf = String::new();
            } else {
                self.buf.clear();
            }
        }
    }

    pub(super) fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// 每次 `take_events` 结束时重置本批次去重状态。
    pub(super) fn finish_batch(&mut self) {
        self.batch_len = 0;
    }

    /// 扫描已结束的物理行 `row`（及其前面最多 [`MAX_WRAP_BACK`] 行软换行拼接而成的逻辑行）。
    ///
    /// 始终以整行实际最后一个非空格单元格为右边界，避免 `\r` 覆写前缀或 CSI 光标左移后换行导致行尾 URL 截断漏检。
    pub(super) fn scan_completed(&mut self, rows: &[Row], row: usize, events: &mut Vec<Event>) {
        if !self.enabled || row >= rows.len() || self.batch_len >= MAX_BATCH_PORTS {
            return;
        }
        let used = used_len(&rows[row]);
        self.scan_logical_line(rows, row, used, events);
    }

    /// 扫描尚未换行的当前光标行（例如程序输出 `Listening on http://localhost:3000` 后未输出 `\n`）。
    ///
    /// 通过 `(abs_line, used_cols)` 去重，同一行未增长时不重复扫描。
    pub(super) fn scan_live(
        &mut self,
        rows: &[Row],
        row: usize,
        abs_line: u64,
        events: &mut Vec<Event>,
    ) {
        if !self.enabled || row >= rows.len() || self.batch_len >= MAX_BATCH_PORTS {
            return;
        }
        let used = used_len(&rows[row]);
        if used == 0 {
            return;
        }
        let sig = (abs_line, used);
        if self.last_live == Some(sig) {
            return;
        }
        self.last_live = Some(sig);
        self.scan_logical_line(rows, row, used, events);
    }

    fn scan_logical_line(
        &mut self,
        rows: &[Row],
        end_row: usize,
        last_limit: usize,
        events: &mut Vec<Event>,
    ) {
        // 向前追溯软换行起点，最多回溯 MAX_WRAP_BACK 行。
        let mut start_row = end_row;
        let min_row = end_row.saturating_sub(MAX_WRAP_BACK);
        while start_row > min_row && rows[start_row - 1].wrapped {
            start_row -= 1;
        }

        if start_row == end_row && last_limit < 4 {
            return;
        }

        // 第一级零分配指纹预检：基于 4 字节滑动窗口精准过滤 99%+ 普通日志和时间戳。
        if !maybe_contains_port(&rows[start_row..=end_row], last_limit) {
            return;
        }

        self.buf.clear();
        for (idx, r) in rows[start_row..=end_row].iter().enumerate() {
            let last = start_row + idx == end_row;
            let limit = if last { last_limit } else { r.cells.len() };
            for cell in &r.cells[..limit] {
                if cell.attrs.has(SPACER) || cell.attrs.has(Attrs::FILLER) {
                    continue;
                }
                if self.buf.len() + cell.ch.len_utf8() > MAX_SCAN_BYTES {
                    break;
                }
                self.buf.push(cell.ch);
            }
            if self.buf.len() >= MAX_SCAN_BYTES {
                break;
            }
        }

        let batch_seen = &mut self.batch_seen;
        let batch_len = &mut self.batch_len;
        extract_ports_static(&self.buf, |host, port| {
            if *batch_len >= MAX_BATCH_PORTS || batch_seen[..*batch_len].contains(&port) {
                return;
            }
            batch_seen[*batch_len] = port;
            *batch_len += 1;
            events.push(Event::PortDetected {
                host: host.to_owned(),
                port,
            });
        });

        if self.buf.capacity() > MAX_BUF_CAPACITY {
            self.buf = String::new();
        }
    }
}

/// 返回该行最后一个非空格单元格之后的下标，用于快速裁剪行尾空白。
#[inline]
fn used_len(row: &Row) -> usize {
    let mut end = row.cells.len();
    while end > 0 {
        let cell = &row.cells[end - 1];
        if cell.ch != ' ' || cell.extra != 0 {
            break;
        }
        end -= 1;
    }
    end
}

/// 零分配快速指纹预检：用 4 字节滑动寄存器检查是否包含任一端口/回环地址特征：
/// `://`、`host`、`0.1:`、`0.0:`、`[::`、`port`、或 `<边界>:`+数字。
///
/// 普通编译日志、路径、普通时间戳（如 `14:32:08`）全部直接淘汰，不触发字符串拷贝或解析。
#[inline]
fn maybe_contains_port(rows: &[Row], last_limit: usize) -> bool {
    const F_SCHEME: u32 = u32::from_be_bytes([0, b':', b'/', b'/']);
    const F_IPV6: u32 = u32::from_be_bytes([0, b'[', b':', b':']);
    const F_HOST: u32 = u32::from_be_bytes(*b"host");
    const F_PORT: u32 = u32::from_be_bytes(*b"port");
    const F_LOOP4: u32 = u32::from_be_bytes(*b"0.1:");
    const F_ANY4: u32 = u32::from_be_bytes(*b"0.0:");

    let mut w: u32 = 0;
    let last_idx = rows.len() - 1;
    for (idx, row) in rows.iter().enumerate() {
        let limit = if idx == last_idx {
            last_limit
        } else {
            row.cells.len()
        };
        for cell in &row.cells[..limit] {
            let ch = cell.ch;
            let b = if ch.is_ascii() {
                (ch as u8).to_ascii_lowercase()
            } else {
                0
            };
            w = (w << 8) | u32::from(b);
            if w == F_HOST
                || w == F_PORT
                || w == F_LOOP4
                || w == F_ANY4
                || (w & 0x00ff_ffff) == F_SCHEME
                || (w & 0x00ff_ffff) == F_IPV6
            {
                return true;
            }
            // 检查独立的 ` :8` / `*:8` / `':8` / `":8` / `(:8`（不含时间戳 `14:32`）。
            if b.is_ascii_digit() && ((w >> 8) & 0xff) as u8 == b':' {
                let prev2 = ((w >> 16) & 0xff) as u8;
                if matches!(prev2, b' ' | b'\t' | b'*' | b'\'' | b'"' | b'(') {
                    return true;
                }
            }
        }
    }
    false
}

/// 从一行日志 `line` 中提取所有可能的回环监听 `(host, port)`，按出现顺序回调 `emit`。
///
/// 同一行内按 `(host, port)` 简单去重。
#[cfg(test)]
pub(crate) fn extract_ports(line: &str, emit: impl FnMut(&str, u16)) {
    extract_ports_static(line, emit);
}

fn extract_ports_static(line: &str, mut emit: impl FnMut(&'static str, u16)) {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut emitted: [u16; 8] = [0; 8];
    let mut emitted_len = 0usize;

    let mut push = |host: &'static str, port: u16| {
        if port == 0 || emitted[..emitted_len].contains(&port) {
            return;
        }
        if emitted_len < emitted.len() {
            emitted[emitted_len] = port;
            emitted_len += 1;
        }
        emit(host, port);
    };

    // 1. 扫描带协议的回环 URL (`http://`, `https://`, `ws://`, `wss://`) 与无协议回环 `host:port`。
    let mut i = 0;
    while i < len {
        // 先检查 `://`
        if i + 3 <= len && &bytes[i..i + 3] == b"://" {
            if let Some((default_port, after_scheme)) = match_scheme_before(bytes, i)
                && let Some((host, port, consumed)) =
                    parse_url_authority(&bytes[after_scheme..], default_port)
            {
                push(host, port);
                i = after_scheme + consumed;
                continue;
            }
            i += 3;
            continue;
        }

        // 检查无协议的回环主机：`localhost:PORT`、`127.0.0.1:PORT`、`0.0.0.0:PORT`、`[::1]:PORT`、`[::]:PORT`
        if let Some((host, port, consumed)) = parse_bare_loopback(bytes, i) {
            push(host, port);
            i += consumed;
            continue;
        }

        i += 1;
    }

    // 2. 若未在 URL / 回环地址中发现，再检查带服务监听语境的 `port <num>` 或 `on :PORT` / `on *:PORT`。
    if has_server_context(bytes) {
        scan_context_ports(bytes, &mut push);
    }
}

/// 若 `bytes[..sep]` 末尾是 `http`、`https`、`ws`、`wss`（大小写不敏感且左边界合法），
/// 返回 `(默认端口, sep + 3)`。
fn match_scheme_before(bytes: &[u8], sep: usize) -> Option<(u16, usize)> {
    const SCHEMES: [(&[u8], u16); 4] = [
        (b"https", 443),
        (b"http", 80),
        (b"wss", 443),
        (b"ws", 80),
    ];
    for &(scheme, default_port) in &SCHEMES {
        if sep >= scheme.len() {
            let start = sep - scheme.len();
            if bytes[start..sep].eq_ignore_ascii_case(scheme)
                && (start == 0 || !is_word_byte(bytes[start - 1]))
            {
                return Some((default_port, sep + 3));
            }
        }
    }
    None
}

/// 从 `://` 之后的切片中解析回环主机与端口，返回 `(规范主机名, 端口, 消耗字节数)`。
fn parse_url_authority(rest: &[u8], default_port: u16) -> Option<(&'static str, u16, usize)> {
    let (host, after_host) = match_loopback_host(rest, true)?;
    let tail = &rest[after_host..];
    if let Some(after_colon) = tail.strip_prefix(b":") {
        let (port, digits) = parse_port_digits(after_colon)?;
        let consumed = after_host + 1 + digits;
        if valid_port_boundary(rest, consumed) {
            return Some((host, port, consumed));
        }
        return None;
    }
    // 无显式端口时，要求主机后紧跟 URL 边界（`/`、`?`、`#`、空白、常见右括号/标点或行尾）。
    if valid_host_end_without_port(tail) {
        return Some((host, default_port, after_host));
    }
    None
}

/// 在 `bytes[pos..]` 处匹配无协议头的回环 `host:port`。
fn parse_bare_loopback(bytes: &[u8], pos: usize) -> Option<(&'static str, u16, usize)> {
    let b = bytes[pos];
    if !matches!(b, b'l' | b'L' | b'1' | b'0' | b'[') {
        return None;
    }
    // 左边界检查，排除 `foo.localhost:3000`、`10.127.0.0.1:8080` 等非独立主机。
    if pos > 0 {
        let prev = bytes[pos - 1];
        if b == b'[' {
            if prev.is_ascii_alphanumeric() {
                return None;
            }
        } else if prev.is_ascii_alphanumeric() || matches!(prev, b'.' | b'-' | b'_') {
            return None;
        }
    }
    let slice = &bytes[pos..];
    let (host, after_host) = match_loopback_host(slice, false)?;
    let tail = slice.get(after_host..)?;
    let after_colon = tail.strip_prefix(b":")?;
    let (port, digits) = parse_port_digits(after_colon)?;
    let consumed = after_host + 1 + digits;
    if valid_port_boundary(slice, consumed) {
        Some((host, port, consumed))
    } else {
        None
    }
}

/// 在 `slice` 开头匹配回环主机，返回 `(规范主机名, 匹配字节数)`。
fn match_loopback_host(slice: &[u8], _in_url: bool) -> Option<(&'static str, usize)> {
    if slice.len() >= 9 && slice[..9].eq_ignore_ascii_case(b"localhost") {
        return Some(("localhost", 9));
    }
    if slice.starts_with(b"127.0.0.1") {
        return Some(("127.0.0.1", 9));
    }
    if slice.starts_with(b"0.0.0.0") {
        return Some(("0.0.0.0", 7));
    }
    if slice.starts_with(b"[::1]") {
        return Some(("::1", 5));
    }
    if slice.starts_with(b"[::]") {
        return Some(("::", 4));
    }
    None
}

/// 从 `slice` 开头解析 1..=5 位十进制端口号（范围 `1..=65535`），返回 `(port, digits)`。
fn parse_port_digits(slice: &[u8]) -> Option<(u16, usize)> {
    let mut digits = 0usize;
    let mut value = 0u32;
    while digits < slice.len() && slice[digits].is_ascii_digit() {
        value = value * 10 + u32::from(slice[digits] - b'0');
        digits += 1;
        if digits > 5 {
            return None;
        }
    }
    if digits == 0 || value == 0 || value > u32::from(u16::MAX) {
        return None;
    }
    Some((value as u16, digits))
}

/// 端口数字结束后的右边界是否合法：排除 `8080abc`、`8080:90`、`8080.example.com`。
fn valid_port_boundary(slice: &[u8], end: usize) -> bool {
    let Some(&next) = slice.get(end) else {
        return true;
    };
    if next.is_ascii_alphanumeric() || matches!(next, b':' | b'_' | b'-') {
        return false;
    }
    if next == b'.' {
        // 句末句号允许（如 `http://localhost:3000.`），域名或版本号（`8080.1` / `8080.com`）拒绝。
        return !slice
            .get(end + 1)
            .is_some_and(|b| b.is_ascii_alphanumeric());
    }
    true
}

/// 无显式端口的 URL 主机后边界检查。
fn valid_host_end_without_port(tail: &[u8]) -> bool {
    match tail.first().copied() {
        None => true,
        Some(b'/' | b'?' | b'#' | b' ' | b'\t' | b')' | b']' | b'}' | b'>' | b',' | b';' | b'\'' | b'"') => true,
        Some(b'.') => !tail.get(1).is_some_and(|b| b.is_ascii_alphanumeric()),
        _ => false,
    }
}

#[inline]
fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// 整行是否包含常见的开发服务器监听语境关键词（忽略大小写，按首字母分发并校验词边界）。
fn has_server_context(bytes: &[u8]) -> bool {
    let len = bytes.len();
    for i in 0..len {
        if i > 0 && is_word_byte(bytes[i - 1]) {
            continue;
        }
        let candidates: &[&[u8]] = match bytes[i].to_ascii_lowercase() {
            b'l' => &[b"listening"],
            b'r' => &[b"running", b"ready"],
            b's' => &[b"serving", b"started", b"server"],
            b'a' => &[b"available", b"accepting"],
            b'b' => &[b"bound", b"bind"],
            _ => continue,
        };
        for &kw in candidates {
            let end = i + kw.len();
            if end <= len
                && bytes[i..end].eq_ignore_ascii_case(kw)
                && (end == len || !is_word_byte(bytes[end]))
            {
                return true;
            }
        }
    }
    false
}

/// 在已确认包含服务监听语境的行中扫描 `port <N>` / `port(s): <N>` / `on :N` / `on *:N`。
fn scan_context_ports(bytes: &[u8], emit: &mut impl FnMut(&'static str, u16)) {
    let len = bytes.len();
    let mut i = 0;
    while i < len {
        // 规则 A：`port` / `ports` / `port(s)` 后跟空白、`:` 或 `=` 再跟端口号（>= 80）。
        if i + 4 <= len
            && bytes[i..i + 4].eq_ignore_ascii_case(b"port")
            && (i == 0 || !is_word_byte(bytes[i - 1]))
        {
            let mut j = i + 4;
            if j + 3 <= len && bytes[j..j + 3].eq_ignore_ascii_case(b"(s)") {
                j += 3;
            } else if j < len && bytes[j].eq_ignore_ascii_case(&b's') {
                j += 1;
            }
            if j == len || !is_word_byte(bytes[j]) {
                let mut k = j;
                while k < len && matches!(bytes[k], b' ' | b'\t' | b':' | b'=') {
                    k += 1;
                }
                if k > j
                    && let Some((port, digits)) = parse_port_digits(&bytes[k..])
                    && port >= 80
                    && valid_port_boundary(bytes, k + digits)
                {
                    emit("localhost", port);
                    i = k + digits;
                    continue;
                }
            }
        }

        // 规则 B：独立的 `:PORT` 或 `*:PORT`（常见于 Go `http.ListenAndServe(":8080")`、Node 等）。
        if bytes[i] == b':' && i > 0 {
            let prev = bytes[i - 1];
            let wildcard_ok = prev == b'*'
                && (i == 1 || matches!(bytes[i - 2], b' ' | b'\t' | b'(' | b'[' | b'\'' | b'"'));
            let bare_colon_ok = matches!(prev, b' ' | b'\t' | b'\'' | b'"' | b'(');
            if (wildcard_ok || bare_colon_ok)
                && let Some((port, digits)) = parse_port_digits(&bytes[i + 1..])
                && port >= 80
                && valid_port_boundary(bytes, i + 1 + digits)
            {
                emit("localhost", port);
                i += 1 + digits;
                continue;
            }
        }

        i += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::extract_ports;

    fn collect(line: &str) -> Vec<(String, u16)> {
        let mut out = Vec::new();
        extract_ports(line, |h, p| out.push((h.to_owned(), p)));
        out
    }

    #[test]
    fn matches_loopback_urls() {
        assert_eq!(
            collect("  ➜  Local:   http://localhost:5173/"),
            vec![("localhost".into(), 5173)]
        );
        assert_eq!(
            collect("Serving at https://127.0.0.1:8443/app?x=1 and http://[::1]:4000"),
            vec![("127.0.0.1".into(), 8443), ("::1".into(), 4000)]
        );
        assert_eq!(
            collect("Debugger listening on ws://127.0.0.1:9229/abcd-1234"),
            vec![("127.0.0.1".into(), 9229)]
        );
        assert_eq!(
            collect("Ready on http://0.0.0.0:3000 and http://[::]:4200"),
            vec![("0.0.0.0".into(), 3000), ("::".into(), 4200)]
        );
        assert_eq!(
            collect("Open http://localhost/ to view"),
            vec![("localhost".into(), 80)]
        );
    }

    #[test]
    fn matches_bare_loopback_and_context_ports() {
        assert_eq!(
            collect("INFO: Uvicorn running on 127.0.0.1:8000 (Press CTRL+C to quit)"),
            vec![("127.0.0.1".into(), 8000)]
        );
        assert_eq!(
            collect("Server bound to [::]:9090"),
            vec![("::".into(), 9090)]
        );
        assert_eq!(
            collect("Tomcat started on port(s): 8080 (http)"),
            vec![("localhost".into(), 8080)]
        );
        assert_eq!(
            collect("Server listening on port 3000"),
            vec![("localhost".into(), 3000)]
        );
        assert_eq!(
            collect("HTTP server listening on :8080"),
            vec![("localhost".into(), 8080)]
        );
        assert_eq!(
            collect("Server running on *:5000"),
            vec![("localhost".into(), 5000)]
        );
    }

    #[test]
    fn ignores_non_loopback_timestamps_and_noise() {
        assert!(collect("2026-12-24 12:34:56 INFO starting build").is_empty());
        assert!(collect("src/main.rs:8080:12 error: mismatched types").is_empty());
        assert!(collect("See https://example.com:8443/docs").is_empty());
        assert!(collect("http://192.168.1.10:3000/").is_empty());
        assert!(collect("import 8080 from module").is_empty());
        assert!(collect("report 3000 items processed").is_empty());
        assert!(collect("my-localhost:3000").is_empty());
        assert!(collect("10.127.0.0.1:8080").is_empty());
        assert!(collect("http://localhost:99999/").is_empty());
        assert!(collect("Server running on port 0").is_empty());
    }

    #[test]
    fn deduplicates_within_single_line() {
        assert_eq!(
            collect("http://localhost:3000 (localhost:3000)"),
            vec![("localhost".into(), 3000)]
        );
        assert_eq!(
            collect("Listening on http://0.0.0.0:5173 and http://localhost:5173"),
            vec![("0.0.0.0".into(), 5173)]
        );
    }

    #[test]
    fn terminal_detects_completed_wrapped_and_live_lines_and_skips_alt_or_disabled() {
        use crate::Terminal;
        use crate::protocol::Event;

        let ports_of = |events: Vec<Event>| -> Vec<(String, u16)> {
            events
                .into_iter()
                .filter_map(|e| match e {
                    Event::PortDetected { host, port } => Some((host, port)),
                    _ => None,
                })
                .collect()
        };

        // 未启用时（例如回放或本地终端）不产生任何事件。
        let mut term = Terminal::new(24, 10, 100);
        term.feed(b"http://localhost:5173\r\n");
        assert!(ports_of(term.take_events()).is_empty());

        // 启用后识别换行输出、跨软换行输出以及无换行光标行。
        term.set_port_detection(true);
        term.feed(b"Local: http://localhost:5173/\r\n");
        assert_eq!(
            ports_of(term.take_events()),
            vec![("localhost".into(), 5173)]
        );

        // 备用屏（例如 vim / less）里输出不触发。
        term.feed(b"\x1b[?1049hhttp://localhost:9999\r\n\x1b[?1049l");
        assert!(ports_of(term.take_events()).is_empty());

        // 无换行的监听输出在 take_events 时识别，且不重复触发。
        term.feed(b"Listening on 127.0.0.1:8080");
        assert_eq!(
            ports_of(term.take_events()),
            vec![("127.0.0.1".into(), 8080)]
        );
        assert!(ports_of(term.take_events()).is_empty());
    }

    #[test]
    fn terminal_detects_ports_after_cr_overwrite_and_csi_cursor_left() {
        use crate::Terminal;
        use crate::protocol::Event;

        let ports_of = |events: Vec<Event>| -> Vec<(String, u16)> {
            events
                .into_iter()
                .filter_map(|e| match e {
                    Event::PortDetected { host, port } => Some((host, port)),
                    _ => None,
                })
                .collect()
        };

        let mut term = Terminal::new(80, 10, 100);
        term.set_port_detection(true);

        // 输出长行后用 `\r` 回到行首覆盖短前缀再换行：不能因光标在前缀末尾而截断行尾 URL。
        term.feed(b"[....] ready at http://localhost:5173/\r[done]\n");
        assert_eq!(
            ports_of(term.take_events()),
            vec![("localhost".into(), 5173)]
        );

        // 输出后经 CSI 光标左移（CUB / CHA）再换行：同样扫描到完整行尾。
        term.feed(b"Server on http://127.0.0.1:8080/api\x1b[25D\n");
        assert_eq!(
            ports_of(term.take_events()),
            vec![("127.0.0.1".into(), 8080)]
        );
        term.feed(b"API http://[::1]:4200/v1\x1b[2G\n");
        assert_eq!(ports_of(term.take_events()), vec![("::1".into(), 4200)]);

        // 同批次两行输出同一端口的不同回环别名，只上报一次。
        term.feed(b"Local: http://0.0.0.0:3000\r\nLocal: http://localhost:3000\r\n");
        assert_eq!(ports_of(term.take_events()), vec![("0.0.0.0".into(), 3000)]);
    }

    #[test]
    #[ignore = "performance benchmark, run with --release -- --ignored --nocapture"]
    fn perf_benchmark_port_detection() {
        use std::time::Instant;

        use crate::Terminal;

        let plain_line = b"   Compiling winc-app v0.0.0 (/srv/work/winc/crates/winc-app)\r\n";
        let timestamp_line = b"2026-12-24 14:32:08.123 INFO worker_pool: processed 42 tasks in 12ms\r\n";
        let mixed_url_line = b"  Local:   http://localhost:5173/  Network: http://10.0.0.2:5173/\r\n";

        let build_payload = |line: &[u8], lines: usize| -> Vec<u8> {
            let mut data = Vec::with_capacity(line.len() * lines);
            for _ in 0..lines {
                data.extend_from_slice(line);
            }
            data
        };

        let cases: [(&str, Vec<u8>, usize); 3] = [
            ("plain_build_logs (100k lines)", build_payload(plain_line, 100_000), 100_000),
            ("timestamp_logs   (100k lines)", build_payload(timestamp_line, 100_000), 100_000),
            ("url_heavy_logs   ( 20k lines)", build_payload(mixed_url_line, 20_000), 20_000),
        ];

        for (label, payload, lines) in cases {
            let run = |detect: bool| {
                let mut term = Terminal::new(120, 40, 1000);
                term.set_port_detection(detect);
                let start = Instant::now();
                for chunk in payload.chunks(4096) {
                    term.feed(chunk);
                    let _ = term.take_events();
                }
                start.elapsed()
            };
            // Warmup
            let _ = run(false);
            let _ = run(true);

            let off = run(false);
            let on = run(true);
            let mb = payload.len() as f64 / (1024.0 * 1024.0);
            let off_mb_s = mb / off.as_secs_f64();
            let on_mb_s = mb / on.as_secs_f64();
            let diff_ns = on.as_nanos().saturating_sub(off.as_nanos()) as f64 / lines as f64;
            let overhead_pct = (on.as_secs_f64() / off.as_secs_f64() - 1.0) * 100.0;
            println!(
                "{label}: off={off:?} ({off_mb_s:.1} MB/s) | on={on:?} ({on_mb_s:.1} MB/s) | +{diff_ns:.1} ns/line ({overhead_pct:+.2}%)"
            );
        }
    }
}
