//! 图片预览的解码与缩放测试：各格式的解码结果、逐行缩小与整张缩小的等价性，以及异常文件
//! 头不会 panic。

use std::fs;

use super::*;

/// 把 `bytes` 写入临时目录并用 [`load`] 读取，读取后删除临时文件。
fn decoded(name: &str, bytes: &[u8]) -> Result<Picture, String> {
    let dir =
        std::env::temp_dir().join(format!("winc-preview-image-{}-{name}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    fs::write(&path, bytes).unwrap();
    let result = load(&path);
    let _ = fs::remove_dir_all(&dir);
    result
}

fn raster(picture: &Picture) -> &[u8] {
    match &picture.source {
        Source::Raster(p) => &p.rgba,
        Source::Vector(_) => panic!("不是像素"),
    }
}

/// 构造最小的 BMP：文件头、40 字节的信息头、调色板和像素。
fn bmp(width: i32, height: i32, bits: u16, palette: &[[u8; 4]], pixels: &[u8]) -> Vec<u8> {
    let offset = 14 + 40 + palette.len() * 4;
    let mut out = b"BM".to_vec();
    out.extend_from_slice(&((offset + pixels.len()) as u32).to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&(offset as u32).to_le_bytes());
    out.extend_from_slice(&dib_header(width, height, bits, palette.len()));
    for c in palette {
        out.extend_from_slice(c);
    }
    out.extend_from_slice(pixels);
    out
}

fn dib_header(width: i32, height: i32, bits: u16, colors: usize) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&bits.to_le_bytes());
    // 压缩方式、图像大小、横竖分辨率。
    out.extend_from_slice(&[0; 16]);
    out.extend_from_slice(&(colors as u32).to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out
}

#[test]
fn malformed_headers_do_not_panic() {
    // GIF 的第一帧整个在画布右侧之外：什么都不画，且不能越界切片。
    let mut gif = Vec::new();
    {
        let mut encoder = gif::Encoder::new(&mut gif, 3, 2, &[0, 0, 0, 255, 255, 255]).unwrap();
        let mut frame = gif::Frame::default();
        (frame.left, frame.top, frame.width, frame.height) = (10, 0, 2, 1);
        frame.buffer = std::borrow::Cow::Owned(vec![1, 1]);
        encoder.write_frame(&frame).unwrap();
    }
    let picture = decoded("a.gif", &gif).unwrap();
    assert!(raster(&picture).iter().all(|&b| b == 0));

    // 文件头声明 10000×10000 的画布，只有一个像素的帧：
    // 按缩小后的大小生成，不先分配整张画布（约 400 MB）。
    let mut gif = Vec::new();
    {
        let palette = [0, 0, 0, 255, 255, 255];
        let mut encoder = gif::Encoder::new(&mut gif, 10_000, 10_000, &palette).unwrap();
        let mut frame = gif::Frame::default();
        (frame.left, frame.top, frame.width, frame.height) = (0, 0, 1, 1);
        frame.buffer = std::borrow::Cow::Owned(vec![1]);
        encoder.write_frame(&frame).unwrap();
    }
    assert!(gif.len() < 64);
    let picture = decoded("huge.gif", &gif).unwrap();
    assert_eq!((picture.width, picture.height), (10_000, 10_000));
    assert_eq!(raster(&picture).len(), 2560 * 2560 * 4);

    // 32 位、按掩码取色，掩码宽达 32 位：换算时不能溢出。
    let mut bmp = bmp(1, 1, 32, &[], &[0xFF; 4]);
    bmp[14 + 16..14 + 20].copy_from_slice(&3u32.to_le_bytes());
    let masks: Vec<u8> = [u32::MAX, 0, 0]
        .iter()
        .flat_map(|m| m.to_le_bytes())
        .collect();
    bmp.splice(14 + 40..14 + 40, masks);
    bmp[10..14].copy_from_slice(&(14u32 + 40 + 12).to_le_bytes());
    let picture = decoded("c.bmp", &bmp).unwrap();
    assert_eq!(raster(&picture), [255, 255, 255, 255]);

    // 32 位图标的第四个字节全为 0：未使用透明度，改用后面的遮罩（位为 1 表示透明）。
    let icon = {
        let mut d = dib_header(1, 2, 32, 0);
        d.extend_from_slice(&[10, 20, 30, 0]);
        d.extend_from_slice(&[0x80, 0, 0, 0]);
        d
    };
    let mut ico = vec![0, 0, 1, 0, 1, 0, 1, 1, 0, 0, 1, 0, 32, 0];
    ico.extend_from_slice(&(icon.len() as u32).to_le_bytes());
    ico.extend_from_slice(&22u32.to_le_bytes());
    ico.extend_from_slice(&icon);
    let picture = decoded("c.ico", &ico).unwrap();
    assert_eq!(raster(&picture), [30, 20, 10, 0]);
}
