//! 文件请求的版本核对和分段传输。

use super::*;
use std::io::Seek;

struct Chunks<'a>(&'a Output, u32, &'a Job);

impl Write for Chunks<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let count = bytes.len().min(READ_PART);
        let job = self.2;
        let mut credit = job.credit.lock().unwrap_or_else(PoisonError::into_inner);
        while *credit < count {
            job.check()?;
            credit = job
                .granted
                .wait_timeout(credit, Duration::from_millis(100))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        *credit -= count;
        drop(credit);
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
        *job.credit.lock().unwrap_or_else(PoisonError::into_inner) = wire::WINDOW;
        access.transfer_inner(
            &target,
            None,
            tracked.then_some(&mut version),
            &[],
            Some(&mut Chunks(output, frame.id, job)),
        )?;
    }
    Ok(version.map_or_else(Vec::new, |metadata| {
        wire::write_metadata(Writer::default(), &metadata).finish()
    }))
}

/// 未知长度的普通保存只在跨过内存额度时启动后台写入。
pub(super) enum Incoming {
    Memory(Upload),
    Spool {
        tx: mpsc::SyncSender<Vec<u8>>,
        file: Arc<Mutex<Option<Upload>>>,
        checked: bool,
    },
}

impl Incoming {
    pub(super) fn checked(&self) -> bool {
        match self {
            Self::Memory(u) => u.remaining.is_some(),
            Self::Spool { checked, .. } => *checked,
        }
    }
    pub(super) fn push(self, data: Vec<u8>, id: u32, out: &Output) -> io::Result<Self> {
        if let Self::Memory(mut u) = self {
            let checked = u.remaining.is_some();
            if u.content.len() + data.len() <= UPLOAD_MAX
                && u.remaining.is_none_or(|n| n <= UPLOAD_MAX as u64)
            {
                u.accept(data.len())?;
                u.content.extend_from_slice(&data);
                if checked {
                    write_frame(out, kind::CHUNK, id, &[])?;
                }
                return Ok(Self::Memory(u));
            }
            let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(4);
            let file = Arc::new(Mutex::new(Some(u)));
            let worker = file.clone();
            let output = out.clone();
            thread::Builder::new().spawn(move || {
                for chunk in rx {
                    let result = {
                        let mut slot = worker.lock().unwrap_or_else(PoisonError::into_inner);
                        let Some(upload) = slot.as_mut() else { break };
                        let result = upload.append(&chunk, id);
                        if result.is_err() {
                            slot.take();
                        }
                        result
                    };
                    if let Err(error) = result {
                        let _ = reply(&output, id, Err(error));
                        break;
                    }
                    if write_frame(&output, kind::CHUNK, id, &[]).is_err() {
                        break;
                    }
                }
            })?;
            tx.try_send(data).map_err(|_| io::ErrorKind::BrokenPipe)?;
            Ok(Self::Spool { tx, file, checked })
        } else {
            if let Self::Spool { ref tx, .. } = self {
                tx.try_send(data).map_err(|_| io::ErrorKind::BrokenPipe)?;
            }
            Ok(self)
        }
    }
    pub(super) fn finish(self) -> Option<Upload> {
        match self {
            Self::Spool { file, .. } => file.try_lock().ok()?.take(),
            Self::Memory(u) => Some(u),
        }
    }
}

#[test]
fn spill_error_is_returned_instead_of_the_first_ack() {
    let (mut reader, writer) = io::pipe().unwrap();
    let out = Arc::new(Replies {
        writer: Mutex::new(Box::new(writer)),
        waiting: Mutex::new(0),
        idle: Condvar::new(),
    });
    let path = std::env::current_exe().unwrap().join("invalid-child");
    let begin = Writer::default()
        .bytes(&host_path::wire(&path))
        .flag(false)
        .flag(false)
        .u64(UPLOAD_MAX as u64 + 1)
        .finish();
    let upload = Incoming::Memory(Upload::begin(&begin).unwrap());
    let upload = upload.push(vec![1], 7, &out).unwrap();
    drop((upload, out));
    let frame = wire::read_frame(&mut reader).unwrap().unwrap();
    assert_eq!((frame.id, frame.kind), (7, kind::ERROR));
    assert!(wire::read_frame(&mut reader).unwrap().is_none());
}
