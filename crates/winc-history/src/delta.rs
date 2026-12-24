//! 文件级分段正向行级增量存储与自适应 Deflate 压缩引擎。
//!
//! 每个受跟踪的文件对应一个只追加的 `.delta` 对象文件：
//! - 首次写入 1 帧基线 `Base`；
//! - 后续修改仅追加行级增量帧 `Delta`（复用 [`winc_core::diff::line_hunks`]）；
//! - 每隔 [`KEYFRAME_INTERVAL`] 条增量，或当段内增量累计字节数超过基线原文大小时，自动写入一帧
//!   新的 `Base` 检查点，使任意版本的重建都只需要回放最多 32 步；
//! - 每帧携带 `keyframe_offset`，重建指定版本可直接 `seek` 到最近基线帧，无需从文件头扫描；
//! - 大于 [`COMPRESS_THRESHOLD`] 字节的帧使用 `flate2`（`zlib-rs`，`Compression::fast`）自适应压缩，
//!   仅当压缩后更小时写入压缩载荷；
//! - 每帧尾部写入 64 位 FNV-1a 校验和，断电或异常退出留下的半截尾帧在下次打开时自动截断自愈。

#[cfg(test)]
mod tests;

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use winc_core::diff::line_hunks;
use winc_core::hash::Fnv;

/// `.delta` 文件头魔数（8 字节）。
const FILE_MAGIC: &[u8; 8] = b"WINCDLT1";

/// 单帧魔数（4 字节）。
const FRAME_MAGIC: &[u8; 4] = b"FRM1";

/// 帧标志位：1 表示增量帧（Delta），0 表示基线帧（Base）。
const FLAG_DELTA: u8 = 0x01;

/// 帧标志位：1 表示载荷经过 raw deflate 压缩。
const FLAG_COMPRESSED: u8 = 0x02;

/// 固定帧头大小（字节）：
/// `magic`(4) + `flags`(1) + `version`(4) + `rev_id`(8) + `keyframe_offset`(8) + `raw_hash`(8)
/// + `added_lines`(4) + `removed_lines`(4) + `payload_len`(4) = 45 字节。
const FRAME_HEADER_LEN: usize = 45;

/// 帧尾校验和大小（字节）：FNV-1a 64 位（8 字节）。
const FRAME_FOOTER_LEN: usize = 8;

/// 每隔多少次增量写入一帧新的基线检查点。
pub const KEYFRAME_INTERVAL: usize = 32;

/// 原始载荷至少达到多少字节时尝试 deflate 压缩。
const COMPRESS_THRESHOLD: usize = 256;

/// 帧头元数据（扫描索引时无需读取载荷）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameMeta {
    /// 本帧在 `.delta` 文件中的起始字节偏移。
    pub offset: u64,
    /// 本帧是否为增量帧（`false` 为基线帧 `Base`）。
    pub is_delta: bool,
    /// 载荷是否经过 deflate 压缩。
    pub compressed: bool,
    /// 单文件内递增版本号（从 1 开始）。
    pub version: u32,
    /// 对应的日志事务编号。
    pub rev_id: u64,
    /// 本帧所依赖的最近基线帧在文件中的字节偏移（基线帧自身等于 `offset`）。
    pub keyframe_offset: u64,
    /// 重建后完整文本的 FNV-1a 64 位哈希，用于校验重建结果完全一致。
    pub raw_hash: u64,
    /// 相对上一版本的新增行数。
    pub added_lines: u32,
    /// 相对上一版本的删除行数。
    pub removed_lines: u32,
    /// 载荷字节长度（磁盘上的实际字节数）。
    pub payload_len: u32,
}

/// 写入新版本后的统计信息。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppendResult {
    /// 写入的新版本号（从 1 开始）。
    pub version: u32,
    /// 相对上一版本新增的行数。
    pub added_lines: u32,
    /// 相对上一版本删除的行数。
    pub removed_lines: u32,
    /// 本次写入是否为基线帧。
    pub is_keyframe: bool,
    /// 本次写入的完整文本哈希。
    pub raw_hash: u64,
}

/// 将文本按精确行切分，保留每一行原有的换行符（`\n`、`\r\n`、`\r` 或文件尾无换行）。
///
/// 满足不变量：`split_lines_exact(s).concat() == s`。
pub fn split_lines_exact(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    let bytes = text.as_bytes();
    let mut lines = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\n' => {
                lines.push(&text[start..=i]);
                i += 1;
                start = i;
            }
            b'\r' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                    lines.push(&text[start..=i + 1]);
                    i += 2;
                } else {
                    lines.push(&text[start..=i]);
                    i += 1;
                }
                start = i;
            }
            _ => i += 1,
        }
    }
    if start < bytes.len() {
        lines.push(&text[start..]);
    }
    lines
}

/// 计算 `old` 到 `new` 的行级正向增量载荷，同时返回 `(delta_bytes, added_lines, removed_lines)`。
///
/// 复用 [`winc_core::diff::line_hunks`] 计算核心行差分，并对未改动区段额外核对换行符差异，确保
/// `LF`/`CRLF`/`CR` 互换时同样 100% 字节级无损还原。
///
/// 载荷编码格式：
/// - `hunk_count: u32`（小端）
/// - 每段 hunk：`old_start: u32`、`old_end: u32`、`new_bytes_len: u32`、`new_bytes: [u8; new_bytes_len]`
pub fn encode_delta(old: &str, new: &str) -> (Vec<u8>, u32, u32) {
    let old_lines = split_lines_exact(old);
    let new_lines = split_lines_exact(new);
    let base_hunks = line_hunks(old, new);

    // 展开未改动区间中仅换行符样式不同（如 LF -> CRLF）的行，确保逐字节无损。
    let mut exact_hunks: Vec<(std::ops::Range<usize>, std::ops::Range<usize>)> =
        Vec::with_capacity(base_hunks.len());
    let mut old_cur = 0usize;
    let mut new_cur = 0usize;

    let push_eol_diffs = |out: &mut Vec<(std::ops::Range<usize>, std::ops::Range<usize>)>,
                          old_from: usize,
                          old_to: usize,
                          new_from: usize| {
        let count = old_to.saturating_sub(old_from);
        let mut i = 0;
        while i < count {
            if old_lines[old_from + i] != new_lines[new_from + i] {
                let start = i;
                while i < count && old_lines[old_from + i] != new_lines[new_from + i] {
                    i += 1;
                }
                out.push((
                    (old_from + start)..(old_from + i),
                    (new_from + start)..(new_from + i),
                ));
            } else {
                i += 1;
            }
        }
    };

    for hunk in base_hunks {
        push_eol_diffs(&mut exact_hunks, old_cur, hunk.old.start, new_cur);
        old_cur = hunk.old.end;
        new_cur = hunk.new.end;
        exact_hunks.push((hunk.old, hunk.new));
    }
    push_eol_diffs(&mut exact_hunks, old_cur, old_lines.len(), new_cur);

    let mut added = 0u32;
    let mut removed = 0u32;
    let mut out = Vec::with_capacity(4 + exact_hunks.len() * 16);
    out.extend_from_slice(&(exact_hunks.len() as u32).to_le_bytes());

    for (old_range, new_range) in exact_hunks {
        let old_start = old_range.start as u32;
        let old_end = old_range.end as u32;
        removed = removed.saturating_add(old_end.saturating_sub(old_start));
        added = added.saturating_add(new_range.len() as u32);

        let new_bytes_len: usize = new_lines[new_range.clone()].iter().map(|l| l.len()).sum();
        out.extend_from_slice(&old_start.to_le_bytes());
        out.extend_from_slice(&old_end.to_le_bytes());
        out.extend_from_slice(&(new_bytes_len as u32).to_le_bytes());
        for line in &new_lines[new_range] {
            out.extend_from_slice(line.as_bytes());
        }
    }

    (out, added, removed)
}

/// 将 [`encode_delta`] 生成的行级增量载荷应用到 `old`，无损还原 `new`。
///
/// # Errors
///
/// 增量载荷格式损坏、越界或不是合法 UTF-8 时返回 [`io::ErrorKind::InvalidData`]。
pub fn apply_delta(old: &str, delta: &[u8]) -> io::Result<String> {
    let header: [u8; 4] = delta
        .get(0..4)
        .and_then(|s| s.try_into().ok())
        .ok_or_else(|| invalid_data("delta payload truncated (missing hunk count)"))?;
    let hunk_count = u32::from_le_bytes(header) as usize;
    let old_lines = split_lines_exact(old);
    let mut pos = 4usize;
    let mut old_cursor = 0usize;
    let mut out = String::with_capacity(old.len());

    for _ in 0..hunk_count {
        let Some(slice) = delta.get(pos..pos + 12) else {
            return Err(invalid_data("delta hunk header truncated"));
        };
        let old_start = u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]) as usize;
        let old_end = u32::from_le_bytes([slice[4], slice[5], slice[6], slice[7]]) as usize;
        let new_len = u32::from_le_bytes([slice[8], slice[9], slice[10], slice[11]]) as usize;
        pos += 12;

        if old_start < old_cursor || old_start > old_end || old_end > old_lines.len() {
            return Err(invalid_data("delta hunk line range out of bounds"));
        }
        if pos + new_len > delta.len() {
            return Err(invalid_data("delta hunk bytes truncated"));
        }

        for line in &old_lines[old_cursor..old_start] {
            out.push_str(line);
        }
        let inserted = std::str::from_utf8(&delta[pos..pos + new_len])
            .map_err(|_| invalid_data("delta hunk contains invalid UTF-8"))?;
        out.push_str(inserted);

        pos += new_len;
        old_cursor = old_end;
    }

    if pos != delta.len() {
        return Err(invalid_data("delta payload has unexpected trailing bytes"));
    }
    for line in &old_lines[old_cursor..] {
        out.push_str(line);
    }
    Ok(out)
}

/// 计算字节切片的 64 位 FNV-1a 哈希。
pub fn content_hash(bytes: &[u8]) -> u64 {
    let mut hasher = Fnv::new();
    hasher.write(bytes);
    hasher.finish()
}

/// 向 `.delta` 文件追加一个新版本。
///
/// 当 `prev_text` 为 `None`、或距离上一基线帧已达到 [`KEYFRAME_INTERVAL`]、或当前段内增量累计
/// 字节数超过基线原文大小时，自动写入一帧新的 `Base` 检查点；其余情况仅写入行级 `Delta`。
///
/// # Errors
///
/// 磁盘读写失败或已有文件头损坏无法解析时返回错误。
pub fn append_version(
    path: &Path,
    rev_id: u64,
    prev_text: Option<&str>,
    new_text: &str,
) -> io::Result<AppendResult> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let (mut file, metas) = open_and_repair(path)?;
    let next_version = metas.last().map_or(1, |m| m.version + 1);
    let raw_hash = content_hash(new_text.as_bytes());

    let (write_base, added_lines, removed_lines, raw_payload, keyframe_offset) =
        match (metas.last(), prev_text) {
            (Some(last), Some(prev)) => {
                let (delta_bytes, added, removed) = encode_delta(prev, new_text);
                // 统计距离最近基线帧的增量帧数和累计磁盘载荷大小。
                let mut deltas_since = 0usize;
                let mut delta_bytes_since = 0usize;
                let mut base_len = 0usize;
                for m in metas.iter().rev() {
                    if !m.is_delta {
                        base_len = m.payload_len as usize;
                        break;
                    }
                    deltas_since += 1;
                    delta_bytes_since += m.payload_len as usize;
                }
                let need_keyframe = deltas_since >= KEYFRAME_INTERVAL
                    || (base_len > 0 && delta_bytes_since + delta_bytes.len() > base_len * 2)
                    || delta_bytes.len() >= new_text.len();

                if need_keyframe {
                    (true, added, removed, new_text.as_bytes().to_vec(), 0)
                } else {
                    (false, added, removed, delta_bytes, last.keyframe_offset)
                }
            }
            _ => {
                let lines = split_lines_exact(new_text).len() as u32;
                (true, lines, 0, new_text.as_bytes().to_vec(), 0)
            }
        };

    let offset = file.seek(SeekFrom::End(0))?;
    let actual_keyframe_offset = if write_base { offset } else { keyframe_offset };

    let (payload, compressed) = maybe_compress(&raw_payload);
    let mut flags = 0u8;
    if !write_base {
        flags |= FLAG_DELTA;
    }
    if compressed {
        flags |= FLAG_COMPRESSED;
    }

    write_frame(
        &mut file,
        flags,
        next_version,
        rev_id,
        actual_keyframe_offset,
        raw_hash,
        added_lines,
        removed_lines,
        &payload,
    )?;

    Ok(AppendResult {
        version: next_version,
        added_lines,
        removed_lines,
        is_keyframe: write_base,
        raw_hash,
    })
}

/// 读取 `.delta` 文件中所有有效帧的元数据（不解压载荷）。
///
/// # Errors
///
/// 文件不存在或文件头损坏时返回错误。
pub fn list_frames(path: &Path) -> io::Result<Vec<FrameMeta>> {
    let mut file = File::open(path)?;
    let (metas, _) = scan_frames(&mut file)?;
    Ok(metas)
}

/// 从 `.delta` 文件中重建指定版本号 `target_version` 的完整文本。
///
/// 利用帧头记录的 `keyframe_offset` 直接定位到最近基线帧，仅顺序回放最多 [`KEYFRAME_INTERVAL`]
/// 条增量，并用 `raw_hash` 校验重建结果的完整性。
///
/// # Errors
///
/// 版本号不存在、文件损坏或重建后哈希不匹配时返回错误。
pub fn reconstruct_version(path: &Path, target_version: u32) -> io::Result<String> {
    let mut file = File::open(path)?;
    let (metas, _) = scan_frames(&mut file)?;
    let target = metas
        .iter()
        .find(|m| m.version == target_version)
        .copied()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "history version not found"))?;

    file.seek(SeekFrom::Start(target.keyframe_offset))?;
    let mut current: Option<String> = None;

    loop {
        let Some((meta, payload)) = read_frame(&mut file)? else {
            return Err(invalid_data("unexpected EOF while reconstructing version"));
        };
        let raw = maybe_decompress(&payload, meta.compressed)?;
        if !meta.is_delta {
            let text = String::from_utf8(raw)
                .map_err(|_| invalid_data("base frame is not valid UTF-8"))?;
            current = Some(text);
        } else {
            let base = current
                .as_deref()
                .ok_or_else(|| invalid_data("delta frame encountered before base frame"))?;
            current = Some(apply_delta(base, &raw)?);
        }

        if meta.version == target_version {
            let text = current.unwrap_or_default();
            if content_hash(text.as_bytes()) != meta.raw_hash {
                return Err(invalid_data("reconstructed content hash mismatch"));
            }
            return Ok(text);
        }
        if meta.version > target_version {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "target version skipped in delta stream",
            ));
        }
    }
}

/// 将 `.delta` 文件中版本号 `< min_keep_version` 的旧帧裁剪掉，并将第一个保留版本转为新的基线帧，
/// 确保裁剪后所有保留版本依旧完整可重建。
///
/// 如果文件内所有版本都早于 `min_keep_version`，返回 `Ok(false)` 由调用方决定是否删除整个文件。
///
/// # Errors
///
/// 重建基准版本或原子写回新 `.delta` 文件失败时返回错误。
pub fn compact_from_version(path: &Path, min_keep_version: u32) -> io::Result<bool> {
    let metas = list_frames(path)?;
    let Some(first_idx) = metas.iter().position(|m| m.version >= min_keep_version) else {
        return Ok(false);
    };
    if first_idx == 0 {
        return Ok(true);
    }

    // 重建保留段涉及的文本以重新写出干净紧凑的增量流。
    let kept = &metas[first_idx..];
    let tmp_path = path.with_extension("delta.tmp");
    let mut out = File::create(&tmp_path)?;
    out.write_all(FILE_MAGIC)?;

    let mut prev_text = reconstruct_version(path, kept[0].version)?;
    let mut keyframe_offset = FILE_MAGIC.len() as u64;
    let mut deltas_since = 0usize;
    let mut delta_bytes_since = 0usize;

    // 写入首个保留版本作为新的 Base 帧。
    let mut base_payload_len = {
        let first = kept[0];
        let (payload, compressed) = maybe_compress(prev_text.as_bytes());
        let flags = if compressed { FLAG_COMPRESSED } else { 0 };
        write_frame(
            &mut out,
            flags,
            first.version,
            first.rev_id,
            keyframe_offset,
            first.raw_hash,
            first.added_lines,
            first.removed_lines,
            &payload,
        )?;
        payload.len()
    };

    for meta in &kept[1..] {
        let next_text = reconstruct_version(path, meta.version)?;
        let (delta_bytes, _, _) = encode_delta(&prev_text, &next_text);
        let need_keyframe = deltas_since >= KEYFRAME_INTERVAL
            || (base_payload_len > 0
                && delta_bytes_since + delta_bytes.len() > base_payload_len * 2)
            || delta_bytes.len() >= next_text.len();

        let offset = out.stream_position()?;
        if need_keyframe {
            keyframe_offset = offset;
            let (payload, compressed) = maybe_compress(next_text.as_bytes());
            let flags = if compressed { FLAG_COMPRESSED } else { 0 };
            write_frame(
                &mut out,
                flags,
                meta.version,
                meta.rev_id,
                keyframe_offset,
                meta.raw_hash,
                meta.added_lines,
                meta.removed_lines,
                &payload,
            )?;
            deltas_since = 0;
            delta_bytes_since = 0;
            base_payload_len = payload.len();
        } else {
            let (payload, compressed) = maybe_compress(&delta_bytes);
            let mut flags = FLAG_DELTA;
            if compressed {
                flags |= FLAG_COMPRESSED;
            }
            write_frame(
                &mut out,
                flags,
                meta.version,
                meta.rev_id,
                keyframe_offset,
                meta.raw_hash,
                meta.added_lines,
                meta.removed_lines,
                &payload,
            )?;
            deltas_since += 1;
            delta_bytes_since += payload.len();
        }
        prev_text = next_text;
    }

    out.flush()?;
    drop(out);
    if let Err(err) = winc_config::files::replace_file(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(true)
}

/// 打开或创建 `.delta` 文件；若尾部存在断电产生的残帧，自动截断至最后一个完整帧边界。
fn open_and_repair(path: &Path) -> io::Result<(File, Vec<FrameMeta>)> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    let len = file.metadata()?.len();
    if len == 0 {
        file.write_all(FILE_MAGIC)?;
        file.flush()?;
        return Ok((file, Vec::new()));
    }

    let (metas, valid_end) = scan_frames(&mut file)?;
    if valid_end < len {
        file.set_len(valid_end)?;
        file.flush()?;
    }
    Ok((file, metas))
}

/// 扫描文件内所有有效帧元数据，返回 `(metas, valid_end_offset)`；遇到尾部的残帧或损坏校验和
/// 时在最后一个有效帧处优雅停止。
fn scan_frames(file: &mut File) -> io::Result<(Vec<FrameMeta>, u64)> {
    file.seek(SeekFrom::Start(0))?;
    let total_len = file.metadata()?.len();
    if total_len < FILE_MAGIC.len() as u64 {
        return Err(invalid_data("delta file header truncated"));
    }
    let mut magic = [0u8; 8];
    file.read_exact(&mut magic)?;
    if &magic != FILE_MAGIC {
        return Err(invalid_data("invalid delta file magic"));
    }

    let mut metas = Vec::new();
    let mut pos = FILE_MAGIC.len() as u64;

    while pos < total_len {
        let remaining = total_len - pos;
        if remaining < (FRAME_HEADER_LEN + FRAME_FOOTER_LEN) as u64 {
            break;
        }
        file.seek(SeekFrom::Start(pos))?;
        let mut hdr = [0u8; FRAME_HEADER_LEN];
        if file.read_exact(&mut hdr).is_err() {
            break;
        }
        if &hdr[0..4] != FRAME_MAGIC {
            break;
        }
        let flags = hdr[4];
        let version = u32::from_le_bytes(hdr[5..9].try_into().unwrap());
        let rev_id = u64::from_le_bytes(hdr[9..17].try_into().unwrap());
        let keyframe_offset = u64::from_le_bytes(hdr[17..25].try_into().unwrap());
        let raw_hash = u64::from_le_bytes(hdr[25..33].try_into().unwrap());
        let added_lines = u32::from_le_bytes(hdr[33..37].try_into().unwrap());
        let removed_lines = u32::from_le_bytes(hdr[37..41].try_into().unwrap());
        let payload_len = u32::from_le_bytes(hdr[41..45].try_into().unwrap());

        let frame_total = (FRAME_HEADER_LEN + FRAME_FOOTER_LEN) as u64 + u64::from(payload_len);
        if pos + frame_total > total_len {
            break;
        }

        // 校验本帧 FNV-1a 校验和，确保非损坏帧。
        let mut payload = vec![0u8; payload_len as usize];
        if file.read_exact(&mut payload).is_err() {
            break;
        }
        let mut footer = [0u8; FRAME_FOOTER_LEN];
        if file.read_exact(&mut footer).is_err() {
            break;
        }
        let expected = u64::from_le_bytes(footer);
        let actual = frame_checksum(&hdr, &payload);
        if actual != expected {
            break;
        }

        metas.push(FrameMeta {
            offset: pos,
            is_delta: (flags & FLAG_DELTA) != 0,
            compressed: (flags & FLAG_COMPRESSED) != 0,
            version,
            rev_id,
            keyframe_offset,
            raw_hash,
            added_lines,
            removed_lines,
            payload_len,
        });
        pos += frame_total;
    }

    Ok((metas, pos))
}

/// 从当前文件位置读取完整的一帧（含载荷与校验和验证）。
fn read_frame(file: &mut File) -> io::Result<Option<(FrameMeta, Vec<u8>)>> {
    let offset = file.stream_position()?;
    let mut hdr = [0u8; FRAME_HEADER_LEN];
    match file.read_exact(&mut hdr) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    if &hdr[0..4] != FRAME_MAGIC {
        return Err(invalid_data("corrupted delta frame magic"));
    }
    let flags = hdr[4];
    let version = u32::from_le_bytes(hdr[5..9].try_into().unwrap());
    let rev_id = u64::from_le_bytes(hdr[9..17].try_into().unwrap());
    let keyframe_offset = u64::from_le_bytes(hdr[17..25].try_into().unwrap());
    let raw_hash = u64::from_le_bytes(hdr[25..33].try_into().unwrap());
    let added_lines = u32::from_le_bytes(hdr[33..37].try_into().unwrap());
    let removed_lines = u32::from_le_bytes(hdr[37..41].try_into().unwrap());
    let payload_len = u32::from_le_bytes(hdr[41..45].try_into().unwrap());

    let mut payload = vec![0u8; payload_len as usize];
    file.read_exact(&mut payload)?;
    let mut footer = [0u8; FRAME_FOOTER_LEN];
    file.read_exact(&mut footer)?;
    let expected = u64::from_le_bytes(footer);
    if frame_checksum(&hdr, &payload) != expected {
        return Err(invalid_data("corrupted delta frame checksum"));
    }

    Ok(Some((
        FrameMeta {
            offset,
            is_delta: (flags & FLAG_DELTA) != 0,
            compressed: (flags & FLAG_COMPRESSED) != 0,
            version,
            rev_id,
            keyframe_offset,
            raw_hash,
            added_lines,
            removed_lines,
            payload_len,
        },
        payload,
    )))
}

/// 写出单帧到当前文件位置并刷新。
#[allow(clippy::too_many_arguments)]
fn write_frame(
    file: &mut File,
    flags: u8,
    version: u32,
    rev_id: u64,
    keyframe_offset: u64,
    raw_hash: u64,
    added_lines: u32,
    removed_lines: u32,
    payload: &[u8],
) -> io::Result<()> {
    let mut hdr = [0u8; FRAME_HEADER_LEN];
    hdr[0..4].copy_from_slice(FRAME_MAGIC);
    hdr[4] = flags;
    hdr[5..9].copy_from_slice(&version.to_le_bytes());
    hdr[9..17].copy_from_slice(&rev_id.to_le_bytes());
    hdr[17..25].copy_from_slice(&keyframe_offset.to_le_bytes());
    hdr[25..33].copy_from_slice(&raw_hash.to_le_bytes());
    hdr[33..37].copy_from_slice(&added_lines.to_le_bytes());
    hdr[37..41].copy_from_slice(&removed_lines.to_le_bytes());
    hdr[41..45].copy_from_slice(&(payload.len() as u32).to_le_bytes());

    let checksum = frame_checksum(&hdr, payload);
    file.write_all(&hdr)?;
    file.write_all(payload)?;
    file.write_all(&checksum.to_le_bytes())?;
    file.flush()
}

/// 计算帧头加有效载荷的 64 位 FNV-1a 校验和。
fn frame_checksum(header: &[u8; FRAME_HEADER_LEN], payload: &[u8]) -> u64 {
    let mut hasher = Fnv::new();
    hasher.write(header);
    hasher.write(payload);
    hasher.finish()
}

/// 自适应压缩：载荷不小于 [`COMPRESS_THRESHOLD`] 且压缩后更小时返回压缩字节。
fn maybe_compress(raw: &[u8]) -> (Vec<u8>, bool) {
    if raw.len() < COMPRESS_THRESHOLD {
        return (raw.to_vec(), false);
    }
    let mut encoder = DeflateEncoder::new(Vec::with_capacity(raw.len() / 2), Compression::fast());
    if encoder.write_all(raw).is_ok()
        && let Ok(compressed) = encoder.finish()
        && compressed.len() < raw.len()
    {
        return (compressed, true);
    }
    (raw.to_vec(), false)
}

/// 按需解压载荷。
fn maybe_decompress(payload: &[u8], compressed: bool) -> io::Result<Vec<u8>> {
    if !compressed {
        return Ok(payload.to_vec());
    }
    let mut decoder = DeflateDecoder::new(payload);
    let mut out = Vec::new();
    decoder.read_to_end(&mut out)?;
    Ok(out)
}

fn invalid_data(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}
