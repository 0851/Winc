//! 文件请求的版本核对和分段传输。

use super::*;
use std::io::Seek;

struct Chunks<'a>(&'a Output, u32);

impl Write for Chunks<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let count = bytes.len().min(READ_PART);
        write_frame(self.0, kind::CHUNK, self.1, &bytes[..count])?;
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// 在服务进程中打开一次文件，分段返回读取结果。
///
/// # Errors
///
/// 文件越界、版本不符、传输失败或请求失效时返回错误。
pub(super) fn run(
    frame: &Frame,
    job: &Job,
    output: &Output,
    upload: Option<Upload>,
) -> io::Result<Vec<u8>> {
    let mut input = Reader::new(&frame.payload);
    let target = path(&mut input)?;
    let root = input.bytes()?;
    let root = (!root.is_empty())
        .then(|| host_path::native(root))
        .transpose()?;
    let requested = input.u64()?;
    let data = (input.u8()? != 0).then(|| input.bytes()).transpose()?;
    let mut limit = requested.min(256 << 20) as usize;
    let mut tracked = input.has_more();
    let mut version = if tracked && input.u8()? != 0 {
        Some(wire::read_metadata(&mut input)?)
    } else {
        None
    };
    // 仅解析位置的请求在空版本标记后附加一个标记，不传输文件内容。
    let resolve = if tracked && version.is_none() && data.is_none() && input.has_more() {
        input.u8()?
    } else {
        0
    };
    let mut protected = Vec::new();
    if data.is_some() && input.has_more() {
        if input.u8()? != 2 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        tracked = input.u8()? != 0;
        let count = input.u32()?;
        if count > 1024 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        for _ in 0..count {
            let other = path(&mut input)?;
            crate::ensure_local(&other)?;
            protected.push(other);
        }
    }
    input.finish()?;
    if data.is_some() && upload.is_none() {
        limit = limit.min(16 << 20);
    }
    crate::ensure_local(&target)?;
    let cancelled = || job.cancelled.load(Ordering::Relaxed);
    let access = crate::fs::FileAccess {
        root: root.as_deref(),
        limit,
        session: None,
        deadline: job
            .deadline
            .unwrap_or_else(|| Instant::now() + Duration::from_secs(60)),
        cancelled: &cancelled,
    };
    if resolve == 3 {
        let (real, metadata) = crate::fs::FileAccess {
            limit: usize::MAX,
            ..access
        }
        .inspect(&target)?;
        return Ok(wire::write_metadata(Writer::default(), &metadata)
            .bytes(&host_path::wire(&real))
            .finish());
    }
    if resolve == 1 {
        return Ok(host_path::wire(&access.resolve_file(&target)?));
    }
    if let Some(mut upload) = upload {
        if !tracked || data != Some(&[][..]) || host_path::native(&upload.path)? != target {
            return Err(wire::invalid("invalid checked upload"));
        }
        if let Some(error) = upload.failed.take() {
            return Err(error);
        }
        if upload.remaining != Some(0) {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let mut memory = upload.content.as_slice();
        let (source, length): (&mut dyn Read, u64) = match &mut upload.spilled {
            Some(file) => {
                file.rewind()?;
                let len = file.metadata()?.len();
                (file, len)
            }
            None => (&mut memory, upload.content.len() as u64),
        };
        let length = usize::try_from(length).map_err(|_| io::ErrorKind::FileTooLarge)?;
        access.write_from_checked(&target, source, length, &mut version, &protected)?;
    } else if let Some(data) = data {
        access.write_excluding(&target, data, tracked.then_some(&mut version), &protected)?;
    } else {
        access.read_into_checked(&target, &mut Chunks(output, frame.id), &mut version)?;
        if !tracked {
            version = None;
        }
    }
    Ok(version.map_or_else(Vec::new, |metadata| {
        wire::write_metadata(Writer::default(), &metadata).finish()
    }))
}
