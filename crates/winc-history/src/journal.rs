//! 追加写目录与文件变更事务日志（`journal.log`）。
//!
//! 每次工作区内部变更（保存、新建、删除、重命名、移动、复制、批量替换、恢复、手动标签）以单条
//! `Revision` 帧追加到日志尾部，携带魔数与 64 位 FNV-1a 校验和；异常退出留下的半截尾帧会在
//! 下次打开时自动截断自愈。

#[cfg(test)]
mod tests;

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

use winc_core::hash::Fnv;

use crate::filter::SkipReason;

/// `journal.log` 文件头魔数（8 字节）。
const JOURNAL_MAGIC: &[u8; 8] = b"WINCJRN1";

/// 单条日志帧魔数（4 字节）。
const ENTRY_MAGIC: &[u8; 4] = b"REV1";

/// 变更来源类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ChangeSource {
    /// 手动保存（`⌘S` / `Ctrl+S`）。
    Save = 1,
    /// 自动保存。
    AutoSave = 2,
    /// 保存前格式化/修复后写出。
    Format = 3,
    /// 新建文件或目录。
    Create = 4,
    /// 删除文件或目录（含移至废纸篓）。
    Delete = 5,
    /// 重命名文件或目录。
    Rename = 6,
    /// 移动文件或目录。
    Move = 7,
    /// 复制或粘贴文件与目录。
    Copy = 8,
    /// 全局查找替换写出磁盘文件。
    ReplaceAll = 9,
    /// 从本地历史恢复单文件或整个目录。
    Restore = 10,
    /// 用户手动添加标签或检查点。
    Label = 11,
    /// 外部程序触发的文件或目录变更。
    External = 12,
}

impl ChangeSource {
    /// 从单字节编码还原来源类型。
    pub fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            1 => Some(Self::Save),
            2 => Some(Self::AutoSave),
            3 => Some(Self::Format),
            4 => Some(Self::Create),
            5 => Some(Self::Delete),
            6 => Some(Self::Rename),
            7 => Some(Self::Move),
            8 => Some(Self::Copy),
            9 => Some(Self::ReplaceAll),
            10 => Some(Self::Restore),
            11 => Some(Self::Label),
            12 => Some(Self::External),
            _ => None,
        }
    }

    /// 返回简短的英文标识符（用于过滤或日志输出）。
    pub fn key(self) -> &'static str {
        match self {
            Self::Save => "save",
            Self::AutoSave => "auto-save",
            Self::Format => "format",
            Self::Create => "create",
            Self::Delete => "delete",
            Self::Rename => "rename",
            Self::Move => "move",
            Self::Copy => "copy",
            Self::ReplaceAll => "replace-all",
            Self::Restore => "restore",
            Self::Label => "label",
            Self::External => "external",
        }
    }
}

/// 事务中的单条文件或目录操作记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryOp {
    /// 新建文件。
    FileCreated {
        /// 跨重命名稳定的文件标识。
        file_id: u64,
        /// 相对于工作区根的 POSIX 路径。
        path: String,
        /// 写入 `.delta` 的版本号；二进制或超大文件跳过内容增量时为 `None`。
        version: Option<u32>,
        /// 新增行数。
        added_lines: u32,
        /// 内容被跳过的原因。
        skip: Option<SkipReason>,
    },
    /// 修改文件内容。
    FileModified {
        /// 跨重命名稳定的文件标识。
        file_id: u64,
        /// 相对于工作区根的 POSIX 路径。
        path: String,
        /// 本次修改前的版本号（首次保存捕获基线时为 `Some(1)`）。
        prev_version: Option<u32>,
        /// 本次保存后的版本号；跳过内容时为 `None`。
        version: Option<u32>,
        /// 新增行数。
        added_lines: u32,
        /// 删除行数。
        removed_lines: u32,
        /// 内容被跳过的原因。
        skip: Option<SkipReason>,
    },
    /// 删除文件。
    FileDeleted {
        /// 文件标识。
        file_id: u64,
        /// 被删除时的相对路径。
        path: String,
        /// 删除前捕获的最后一个版本号（用于找回文件）。
        last_version: Option<u32>,
    },
    /// 重命名或移动文件（保持 `file_id` 不变）。
    FileRenamed {
        /// 文件标识。
        file_id: u64,
        /// 原相对路径。
        from: String,
        /// 新相对路径。
        to: String,
    },
    /// 新建目录。
    DirCreated {
        /// 相对于工作区根的 POSIX 目录路径。
        path: String,
    },
    /// 删除目录。
    DirDeleted {
        /// 相对于工作区根的 POSIX 目录路径。
        path: String,
    },
    /// 重命名或移动目录。
    DirRenamed {
        /// 原目录路径。
        from: String,
        /// 新目录路径。
        to: String,
    },
    /// 为已有修订添加或更新自定义标签（纯追加实现，不修改历史帧）。
    LabelUpdated {
        /// 目标修订编号。
        target_rev_id: u64,
        /// 新标签内容（空字符串表示清除标签）。
        label: String,
    },
}

impl HistoryOp {
    /// 返回该操作是否落在指定目录 `dir_rel`（空字符串表示工作区根）作用域内。
    pub fn matches_dir(&self, dir_rel: &str) -> bool {
        let in_dir = |p: &str| path_in_dir(p, dir_rel);
        match self {
            Self::FileCreated { path, .. }
            | Self::FileModified { path, .. }
            | Self::FileDeleted { path, .. }
            | Self::DirCreated { path }
            | Self::DirDeleted { path } => in_dir(path),
            Self::FileRenamed { from, to, .. } | Self::DirRenamed { from, to } => {
                in_dir(from) || in_dir(to)
            }
            Self::LabelUpdated { .. } => false,
        }
    }

    /// 返回操作涉及的主相对路径（若有）。
    pub fn primary_path(&self) -> Option<&str> {
        match self {
            Self::FileCreated { path, .. }
            | Self::FileModified { path, .. }
            | Self::FileDeleted { path, .. }
            | Self::DirCreated { path }
            | Self::DirDeleted { path } => Some(path),
            Self::FileRenamed { to, .. } | Self::DirRenamed { to, .. } => Some(to),
            Self::LabelUpdated { .. } => None,
        }
    }
}

/// 一条完整的变更修订事务。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Revision {
    /// 单调递增的修订编号（从 1 开始）。
    pub rev_id: u64,
    /// Unix 纪元毫秒时间戳。
    pub timestamp_ms: u64,
    /// 触发来源。
    pub source: ChangeSource,
    /// 可选的人工标签。
    pub label: Option<String>,
    /// 本次事务包含的文件与目录操作列表。
    pub ops: Vec<HistoryOp>,
}

/// 判断 POSIX 相对路径 `path` 是否位于目录 `dir_rel` 下（空字符串表示整个工作区）。
pub fn path_in_dir(path: &str, dir_rel: &str) -> bool {
    let dir = dir_rel.trim_matches('/');
    if dir.is_empty() {
        return true;
    }
    let p = path.trim_matches('/');
    p == dir || p.starts_with(&format!("{dir}/"))
}

/// 将 `path` 中目录前缀 `from` 替换为 `to`；不匹配时返回 `None`。
pub fn rebase_dir_prefix(path: &str, from: &str, to: &str) -> Option<String> {
    let from = from.trim_matches('/');
    let to = to.trim_matches('/');
    let p = path.trim_matches('/');
    if p == from {
        return Some(to.to_owned());
    }
    let rest = p.strip_prefix(from)?.strip_prefix('/')?;
    if to.is_empty() {
        Some(rest.to_owned())
    } else {
        Some(format!("{to}/{rest}"))
    }
}

/// 从 `path` 加载全部有效修订记录；文件不存在时返回空列表。
///
/// 若文件尾部存在崩溃导致的残帧，不会报错，只读入之前所有完整校验通过的记录。
///
/// # Errors
///
/// 文件无法打开或文件头魔数非法时返回错误。
pub fn read_all(path: &Path) -> io::Result<Vec<Revision>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let mut file = File::open(path)?;
    let (revs, _) = scan_revisions(&mut file)?;
    Ok(revs)
}

/// 向 `path` 追加一条修订记录（若文件尾部有残帧先自动截断修复）。
///
/// # Errors
///
/// 磁盘写入失败或已有日志头损坏时返回错误。
pub fn append_revision(path: &Path, rev: &Revision) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    let len = file.metadata()?.len();
    if len == 0 {
        file.write_all(JOURNAL_MAGIC)?;
    } else {
        let (_, valid_end) = scan_revisions(&mut file)?;
        if valid_end < len {
            file.set_len(valid_end)?;
        }
        file.seek(SeekFrom::End(0))?;
    }

    let payload = encode_revision(rev);
    write_entry(&mut file, &payload)?;
    file.flush()
}

/// 原子重写整个日志文件（用于 GC 淘汰过期记录后压缩日志）。
///
/// # Errors
///
/// 创建临时文件或重命名替换失败时返回错误。
pub fn rewrite_all(path: &Path, revisions: &[Revision]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("log.tmp");
    let mut out = File::create(&tmp)?;
    out.write_all(JOURNAL_MAGIC)?;
    for rev in revisions {
        let payload = encode_revision(rev);
        write_entry(&mut out, &payload)?;
    }
    out.flush()?;
    drop(out);
    if let Err(err) = winc_config::files::replace_file(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

fn scan_revisions(file: &mut File) -> io::Result<(Vec<Revision>, u64)> {
    file.seek(SeekFrom::Start(0))?;
    let total_len = file.metadata()?.len();
    if total_len < JOURNAL_MAGIC.len() as u64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "journal header truncated",
        ));
    }
    let mut magic = [0u8; 8];
    file.read_exact(&mut magic)?;
    if &magic != JOURNAL_MAGIC {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid journal magic",
        ));
    }

    let mut pos = JOURNAL_MAGIC.len() as u64;
    let mut revs = Vec::new();

    while pos < total_len {
        let remaining = total_len - pos;
        if remaining < 16 {
            break;
        }
        file.seek(SeekFrom::Start(pos))?;
        let mut hdr = [0u8; 8];
        if file.read_exact(&mut hdr).is_err() {
            break;
        }
        if &hdr[0..4] != ENTRY_MAGIC {
            break;
        }
        let payload_len = u32::from_le_bytes(hdr[4..8].try_into().unwrap()) as usize;
        let frame_total = 8u64 + payload_len as u64 + 8u64;
        if pos + frame_total > total_len {
            break;
        }
        let mut payload = vec![0u8; payload_len];
        if file.read_exact(&mut payload).is_err() {
            break;
        }
        let mut csum = [0u8; 8];
        if file.read_exact(&mut csum).is_err() {
            break;
        }
        let expected = u64::from_le_bytes(csum);
        let mut hasher = Fnv::new();
        hasher.write(&hdr);
        hasher.write(&payload);
        let actual = hasher.finish();
        if actual != expected {
            break;
        }
        let Ok(rev) = decode_revision(&payload) else {
            break;
        };
        revs.push(rev);
        pos += frame_total;
    }

    Ok((revs, pos))
}

fn write_entry(file: &mut File, payload: &[u8]) -> io::Result<()> {
    let mut hdr = [0u8; 8];
    hdr[0..4].copy_from_slice(ENTRY_MAGIC);
    hdr[4..8].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    let mut hasher = Fnv::new();
    hasher.write(&hdr);
    hasher.write(payload);
    let csum = hasher.finish();
    file.write_all(&hdr)?;
    file.write_all(payload)?;
    file.write_all(&csum.to_le_bytes())
}

fn encode_revision(rev: &Revision) -> Vec<u8> {
    let mut buf = Vec::with_capacity(64 + rev.ops.len() * 48);
    buf.extend_from_slice(&rev.rev_id.to_le_bytes());
    buf.extend_from_slice(&rev.timestamp_ms.to_le_bytes());
    buf.push(rev.source as u8);
    match &rev.label {
        Some(label) => {
            buf.push(1);
            push_str(&mut buf, label);
        }
        None => buf.push(0),
    }
    buf.extend_from_slice(&(rev.ops.len() as u32).to_le_bytes());
    for op in &rev.ops {
        match op {
            HistoryOp::FileCreated {
                file_id,
                path,
                version,
                added_lines,
                skip,
            } => {
                buf.push(1);
                buf.extend_from_slice(&file_id.to_le_bytes());
                push_str(&mut buf, path);
                push_opt_u32(&mut buf, *version);
                buf.extend_from_slice(&added_lines.to_le_bytes());
                buf.push(skip.map_or(0, SkipReason::to_byte));
            }
            HistoryOp::FileModified {
                file_id,
                path,
                prev_version,
                version,
                added_lines,
                removed_lines,
                skip,
            } => {
                buf.push(2);
                buf.extend_from_slice(&file_id.to_le_bytes());
                push_str(&mut buf, path);
                push_opt_u32(&mut buf, *prev_version);
                push_opt_u32(&mut buf, *version);
                buf.extend_from_slice(&added_lines.to_le_bytes());
                buf.extend_from_slice(&removed_lines.to_le_bytes());
                buf.push(skip.map_or(0, SkipReason::to_byte));
            }
            HistoryOp::FileDeleted {
                file_id,
                path,
                last_version,
            } => {
                buf.push(3);
                buf.extend_from_slice(&file_id.to_le_bytes());
                push_str(&mut buf, path);
                push_opt_u32(&mut buf, *last_version);
            }
            HistoryOp::FileRenamed { file_id, from, to } => {
                buf.push(4);
                buf.extend_from_slice(&file_id.to_le_bytes());
                push_str(&mut buf, from);
                push_str(&mut buf, to);
            }
            HistoryOp::DirCreated { path } => {
                buf.push(5);
                push_str(&mut buf, path);
            }
            HistoryOp::DirDeleted { path } => {
                buf.push(6);
                push_str(&mut buf, path);
            }
            HistoryOp::DirRenamed { from, to } => {
                buf.push(7);
                push_str(&mut buf, from);
                push_str(&mut buf, to);
            }
            HistoryOp::LabelUpdated {
                target_rev_id,
                label,
            } => {
                buf.push(8);
                buf.extend_from_slice(&target_rev_id.to_le_bytes());
                push_str(&mut buf, label);
            }
        }
    }
    buf
}

fn decode_revision(bytes: &[u8]) -> io::Result<Revision> {
    let mut r = Reader::new(bytes);
    let rev_id = r.u64()?;
    let timestamp_ms = r.u64()?;
    let source = ChangeSource::from_byte(r.u8()?)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid change source"))?;
    let label = match r.u8()? {
        0 => None,
        1 => Some(r.string()?),
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid label flag",
            ));
        }
    };
    let op_count = r.u32()? as usize;
    let mut ops = Vec::with_capacity(op_count.min(1024));
    for _ in 0..op_count {
        let tag = r.u8()?;
        let op = match tag {
            1 => HistoryOp::FileCreated {
                file_id: r.u64()?,
                path: r.string()?,
                version: r.opt_u32()?,
                added_lines: r.u32()?,
                skip: SkipReason::from_byte(r.u8()?),
            },
            2 => HistoryOp::FileModified {
                file_id: r.u64()?,
                path: r.string()?,
                prev_version: r.opt_u32()?,
                version: r.opt_u32()?,
                added_lines: r.u32()?,
                removed_lines: r.u32()?,
                skip: SkipReason::from_byte(r.u8()?),
            },
            3 => HistoryOp::FileDeleted {
                file_id: r.u64()?,
                path: r.string()?,
                last_version: r.opt_u32()?,
            },
            4 => HistoryOp::FileRenamed {
                file_id: r.u64()?,
                from: r.string()?,
                to: r.string()?,
            },
            5 => HistoryOp::DirCreated { path: r.string()? },
            6 => HistoryOp::DirDeleted { path: r.string()? },
            7 => HistoryOp::DirRenamed {
                from: r.string()?,
                to: r.string()?,
            },
            8 => HistoryOp::LabelUpdated {
                target_rev_id: r.u64()?,
                label: r.string()?,
            },
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unknown history op tag",
                ));
            }
        };
        ops.push(op);
    }
    if !r.is_eof() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "trailing bytes in journal entry",
        ));
    }
    Ok(Revision {
        rev_id,
        timestamp_ms,
        source,
        label,
        ops,
    })
}

fn push_str(buf: &mut Vec<u8>, s: &str) {
    buf.extend_from_slice(&(s.len() as u32).to_le_bytes());
    buf.extend_from_slice(s.as_bytes());
}

fn push_opt_u32(buf: &mut Vec<u8>, v: Option<u32>) {
    match v {
        Some(n) => {
            buf.push(1);
            buf.extend_from_slice(&n.to_le_bytes());
        }
        None => buf.push(0),
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn is_eof(&self) -> bool {
        self.pos == self.bytes.len()
    }

    fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        if self.pos + n > self.bytes.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unexpected EOF in journal payload",
            ));
        }
        let slice = &self.bytes[self.pos..self.pos + n];
        self.pos += n;
        Ok(slice)
    }

    fn u8(&mut self) -> io::Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    fn opt_u32(&mut self) -> io::Result<Option<u32>> {
        match self.u8()? {
            0 => Ok(None),
            1 => Ok(Some(self.u32()?)),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid opt_u32 flag",
            )),
        }
    }

    fn string(&mut self) -> io::Result<String> {
        let len = self.u32()? as usize;
        let bytes = self.take(len)?;
        std::str::from_utf8(bytes)
            .map(ToOwned::to_owned)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid UTF-8 in journal"))
    }
}
