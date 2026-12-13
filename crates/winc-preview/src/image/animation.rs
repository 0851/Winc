//! 图片标签中的 GIF 顺序解码与帧合成。

use super::{Cursor, KEEP_MAX, Picture, Pixels, Source, kept_size, read, resize};
use gif::{ColorOutput, DecodeOptions, DisposalMethod, Repeat};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// 跳过压缩数据，读到第二帧的描述符即可确认是动画。
pub(super) fn animated(bytes: &[u8]) -> bool {
    let mut options = DecodeOptions::new();
    options.skip_frame_decoding(true);
    let Ok(mut reader) = options.read_info(bytes) else {
        return false;
    };
    matches!(reader.next_frame_info(), Ok(Some(_)))
        && matches!(reader.next_frame_info(), Ok(Some(_)))
}

type Frames = <gif::Decoder<Cursor<Vec<u8>>> as IntoIterator>::IntoIter;

/// 多帧 GIF 的播放状态。只有播放期间的帧迭代器持有编码数据。
pub struct Gif {
    path: PathBuf,
    frames: Option<Box<Frames>>,
    remaining: Repeat,
    canvas: Pixels,
    density: u32,
    file_size: u64,
}

impl Gif {
    /// 首帧已通过尺寸检查，开始播放时才分配原尺寸画布。
    pub(super) fn new(path: &Path, picture: &Picture) -> Self {
        Self {
            path: path.to_path_buf(),
            frames: None,
            remaining: Repeat::default(),
            canvas: Pixels {
                width: picture.width,
                height: picture.height,
                rgba: Vec::new(),
            },
            density: picture.density,
            file_size: picture.file_size,
        }
    }

    fn read_frame(&mut self) -> Option<gif::Frame<'static>> {
        let first = self.frames.is_none();
        if let Some(frames) = &mut self.frames {
            if let Some(frame) = frames.next() {
                return frame.ok();
            }
            self.frames = None;
            if let Repeat::Finite(n) = &mut self.remaining {
                *n = n.checked_sub(1)?;
            }
        }

        // 每轮从磁盘重读，画布尺寸必须与标签中的图片一致。
        let (_, bytes, _) = read(&self.path).ok()?;
        let mut options = DecodeOptions::new();
        options.set_color_output(ColorOutput::RGBA);
        let reader = options.read_info(Cursor::new(bytes)).ok()?;
        let canvas = &mut self.canvas;
        let size = (u32::from(reader.width()), u32::from(reader.height()));
        if size != (canvas.width, canvas.height) {
            return None;
        }
        if first {
            self.remaining = reader.repeat();
        }
        let mut frames = Box::new(reader.into_iter());
        let frame = frames.next()?.ok()?;
        self.frames = Some(frames);
        canvas.rgba.clear();
        canvas
            .rgba
            .resize((canvas.width * canvas.height * 4) as usize, 0);
        Some(frame)
    }

    /// 释放解码器持有的编码数据与合成画布，下次播放从首帧重新开始。
    pub fn release(&mut self) {
        self.frames = None;
        self.canvas.rgba = Vec::new();
    }

    /// 在后台合成下一帧并返回显示时长。播放结束或数据损坏时返回空值，再次播放从首帧开始。
    pub fn next_frame(&mut self) -> Option<(Picture, Duration)> {
        let Some(frame) = self.read_frame() else {
            self.release();
            return None;
        };
        let delay = match frame.delay {
            0 | 1 => 100,
            n => u64::from(n) * 10,
        };
        let pixels = composite(&mut self.canvas, &frame);
        let picture = Picture {
            width: self.canvas.width,
            height: self.canvas.height,
            format: "GIF",
            file_size: self.file_size,
            transparent: pixels.rgba.as_chunks::<4>().0.iter().any(|p| p[3] < 255),
            source: Source::Raster(pixels),
            density: self.density,
        };
        Some((picture, Duration::from_millis(delay)))
    }
}

/// 先按逻辑屏幕尺寸合成并取出显示图，再按本帧的处置方式为下一帧准备画布。
fn composite(canvas: &mut Pixels, frame: &gif::Frame<'_>) -> Pixels {
    let (w, h) = (canvas.width as usize, canvas.height as usize);
    let (x, y) = (usize::from(frame.left), usize::from(frame.top));
    let stride = usize::from(frame.width) * 4;
    let cols = stride.min(w.saturating_sub(x) * 4);
    let rows = usize::from(frame.height).min(h.saturating_sub(y));
    let previous = (frame.dispose == DisposalMethod::Previous).then(|| canvas.rgba.clone());
    let region = |row| {
        let at = ((y + row) * w + x.min(w)) * 4;
        at..at + cols
    };
    for row in 0..rows {
        let src = &frame.buffer[row * stride..row * stride + cols];
        let dst = &mut canvas.rgba[region(row)];
        for (from, to) in src
            .as_chunks::<4>()
            .0
            .iter()
            .zip(dst.as_chunks_mut::<4>().0)
        {
            if from[3] != 0 {
                *to = *from;
            }
        }
    }
    let size = kept_size(canvas.width, canvas.height, KEEP_MAX);
    let pixels = if size == (canvas.width, canvas.height) {
        canvas.clone()
    } else {
        resize(canvas, size.0, size.1)
    };
    if let Some(saved) = previous {
        canvas.rgba = saved;
    } else if frame.dispose == DisposalMethod::Background {
        for row in 0..rows {
            canvas.rgba[region(row)].fill(0);
        }
    }
    pixels
}
