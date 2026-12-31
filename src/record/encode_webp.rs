// SPDX-License-Identifier: GPL-3.0-only
//! 纯 Rust 无损动图 WebP 容器封装器：逐帧调用 `image-webp` 编码 VP8L 码流，
//! 按 RIFF/WEBP 扩展规范装配 VP8X + ANIM + ANMF 容器，无外部编码器依赖。
//! 每帧只写变化的矩形，没变的像素透明并与上一帧混合；边编码边写文件，最后回填 RIFF 长度。

use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU8, Ordering};

use super::frames::FrameSource;
use super::motion::{self, AnimTuning};

/// VP8L 单帧允许的最大宽 / 高（14 位编码上限）。
const MAX_WEBP_DIM: u32 = 16_384;
/// VP8X 标志位：Animation (0x02) | Alpha (0x10)。
const VP8X_FLAGS_ANIM_ALPHA: u8 = 0x02 | 0x10;
/// ANMF 标志位：不混合（直接覆盖）+ 不清背景，用于第一帧和整块都变了的矩形。
const ANMF_FLAGS_REPLACE_NONE: u8 = 0x02;
/// ANMF 标志位：与上一帧做 alpha 混合 + 不清背景，用于含透明像素的变化矩形。
const ANMF_FLAGS_BLEND_NONE: u8 = 0x00;

/// 将录制帧序列编码为无限循环动图 WebP 并写入磁盘。
#[cfg(test)]
pub fn encode_webp(src: &mut dyn FrameSource, w: u32, h: u32, path: &Path, tuning: AnimTuning) -> Result<(), String> {
    encode_webp_with_progress(src, w, h, path, tuning, None)
}

/// 将录制帧序列编码为无限循环动图 WebP，并通过 `progress` 回报真实 `0..=100%` 进度。
pub fn encode_webp_with_progress(
    src: &mut dyn FrameSource,
    w: u32,
    h: u32,
    path: &Path,
    tuning: AnimTuning,
    progress: Option<&AtomicU8>,
) -> Result<(), String> {
    let file = std::fs::File::create(path).map_err(|e| format!("创建 WebP 文件 {path:?} 失败：{e}"))?;
    let mut out = BufWriter::new(file);
    write_webp(src, w, h, tuning, progress, &mut out)?;
    out.flush().map_err(|e| format!("写入 WebP 文件 {path:?} 失败：{e}"))?;
    if let Some(p) = progress {
        p.store(100, Ordering::Relaxed);
    }
    Ok(())
}

/// 在内存中装配完整动图 WebP 字节流（便于测试校验）。
#[cfg(test)]
pub(crate) fn encode_webp_bytes(
    src: &mut dyn FrameSource,
    w: u32,
    h: u32,
    tuning: AnimTuning,
) -> Result<Vec<u8>, String> {
    let mut out = std::io::Cursor::new(Vec::new());
    write_webp(src, w, h, tuning, None, &mut out)?;
    Ok(out.into_inner())
}

fn write_webp<W: Write + Seek>(
    src: &mut dyn FrameSource,
    w: u32,
    h: u32,
    tuning: AnimTuning,
    progress: Option<&AtomicU8>,
    out: &mut W,
) -> Result<(), String> {
    if src.is_empty() {
        return Err("没有可编码的录屏帧".into());
    }
    if w == 0 || h == 0 || w > MAX_WEBP_DIM || h > MAX_WEBP_DIM {
        return Err(format!("WebP 尺寸超限：{w}×{h}（允许 1..={MAX_WEBP_DIM}）"));
    }
    let io = |e: std::io::Error| format!("写入 WebP 失败：{e}");

    let mut head = Vec::with_capacity(48);
    head.extend_from_slice(b"RIFF\0\0\0\0WEBP");
    // VP8X（10 字节）：标志 + 3 字节保留 + 24 位画布宽-1 + 24 位画布高-1
    let mut vp8x = Vec::with_capacity(10);
    vp8x.push(VP8X_FLAGS_ANIM_ALPHA);
    vp8x.extend_from_slice(&[0, 0, 0]);
    write_u24_le(&mut vp8x, w - 1);
    write_u24_le(&mut vp8x, h - 1);
    write_chunk(&mut head, b"VP8X", &vp8x)?;
    // ANIM（6 字节）：背景色 BGRA=[0,0,0,0] + 循环次数 0（无限循环）
    write_chunk(&mut head, b"ANIM", &[0, 0, 0, 0, 0, 0])?;
    out.write_all(&head).map_err(io)?;
    let mut total = head.len() as u64;

    let mut single = Vec::new();
    let mut chunk = Vec::new();
    motion::for_each_patch_with_progress(src, w, h, tuning, 2, progress, |patch, delay_ms| {
        single.clear();
        image_webp::WebPEncoder::new(&mut single)
            .encode(&patch.rgba, patch.w, patch.h, image_webp::ColorType::Rgba8)
            .map_err(|e| format!("编码 WebP 帧失败：{e}"))?;
        let vp8l = extract_vp8l_payload(&single)?;

        // ANMF 载荷：16 字节帧头 + 含偶对齐填充的 VP8L 子块
        let mut anmf = Vec::with_capacity(16 + 8 + vp8l.len() + 1);
        write_u24_le(&mut anmf, patch.x / 2);
        write_u24_le(&mut anmf, patch.y / 2);
        write_u24_le(&mut anmf, patch.w - 1);
        write_u24_le(&mut anmf, patch.h - 1);
        write_u24_le(&mut anmf, delay_ms.clamp(1, 0x00FF_FFFF));
        // 没有透明像素的矩形直接覆盖，省掉播放端一次混合
        anmf.push(if patch.opaque {
            ANMF_FLAGS_REPLACE_NONE
        } else {
            ANMF_FLAGS_BLEND_NONE
        });
        write_chunk(&mut anmf, b"VP8L", vp8l)?;

        chunk.clear();
        write_chunk(&mut chunk, b"ANMF", &anmf)?;
        total += chunk.len() as u64;
        out.write_all(&chunk).map_err(io)
    })?;

    let riff_size = u32::try_from(total - 8).map_err(|_| "WebP 文件超出 RIFF 4GB 上限".to_string())?;
    out.seek(SeekFrom::Start(4)).map_err(io)?;
    out.write_all(&riff_size.to_le_bytes()).map_err(io)?;
    out.seek(SeekFrom::End(0)).map_err(io)?;
    Ok(())
}

fn write_u24_le(buf: &mut Vec<u8>, v: u32) {
    buf.extend_from_slice(&v.to_le_bytes()[..3]);
}

/// 写入单个 RIFF 子块；奇数长度载荷按规范在末尾补 1 字节 0（不计入本块长度，计入父容器长度）。
fn write_chunk(buf: &mut Vec<u8>, fourcc: &[u8; 4], payload: &[u8]) -> Result<(), String> {
    let len = u32::try_from(payload.len()).map_err(|_| "WebP 数据块超出 4GB 上限".to_string())?;
    buf.extend_from_slice(fourcc);
    buf.extend_from_slice(&len.to_le_bytes());
    buf.extend_from_slice(payload);
    if payload.len() & 1 == 1 {
        buf.push(0);
    }
    Ok(())
}

/// 从 `image-webp` 输出的单帧 RIFF/WEBP 中剥离 `VP8L` 原始载荷。
fn extract_vp8l_payload(webp: &[u8]) -> Result<&[u8], String> {
    if webp.len() < 12 || &webp[0..4] != b"RIFF" || &webp[8..12] != b"WEBP" {
        return Err("单帧 WebP 容器头非法".into());
    }
    let mut pos = 12usize;
    while pos + 8 <= webp.len() {
        let fourcc = &webp[pos..pos + 4];
        let len = u32::from_le_bytes([webp[pos + 4], webp[pos + 5], webp[pos + 6], webp[pos + 7]]) as usize;
        let data_start = pos + 8;
        let data_end = data_start
            .checked_add(len)
            .filter(|&end| end <= webp.len())
            .ok_or_else(|| "单帧 WebP 块长度越界".to_string())?;
        if fourcc == b"VP8L" {
            return Ok(&webp[data_start..data_end]);
        }
        pos = data_end.saturating_add(len & 1);
    }
    Err("单帧 WebP 缺少 VP8L 数据块".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::RecordedFrame;

    const EXACT: AnimTuning = AnimTuning {
        fuzz: 0,
        min_delay_ms: 0,
        gif_speed: 10,
    };

    fn pattern_frame(w: u32, h: u32, seed: u8, delay_ms: u32) -> RecordedFrame {
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                rgba.push(((x * 7 + y * 3 + seed as u32) & 0xFF) as u8);
                rgba.push(((x * 5 + seed as u32 * 2) & 0xFF) as u8);
                rgba.push(((y * 11 + seed as u32 * 3) & 0xFF) as u8);
                rgba.push(255);
            }
        }
        RecordedFrame { rgba, delay_ms }
    }

    #[test]
    fn encodes_animated_webp_roundtrip_with_decoder() {
        let (w, h) = (32, 24);
        let mut frames = vec![pattern_frame(w, h, 11, 66), pattern_frame(w, h, 97, 134)];
        // 第三帧只改右下角一小块：走「变化矩形 + 透明混合」那条路
        let mut third = pattern_frame(w, h, 97, 50);
        for y in 17..21 {
            for x in 25..30 {
                let at = ((y * w + x) * 4) as usize;
                third.rgba[at..at + 3].copy_from_slice(&[1, 2, 3]);
            }
        }
        frames.push(third);
        let bytes = encode_webp_bytes(&mut frames, w, h, EXACT).expect("动图 WebP 编码应成功");
        assert_eq!(
            u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize,
            bytes.len() - 8,
            "RIFF 长度已回填"
        );

        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WEBP");
        assert_eq!(&bytes[12..16], b"VP8X");

        let mut dec = image_webp::WebPDecoder::new(std::io::Cursor::new(&bytes)).expect("应可被标准 WebP 解码器解析");
        assert!(dec.is_animated());
        assert_eq!(dec.dimensions(), (w, h));
        assert_eq!(dec.num_frames(), 3);
        assert_eq!(dec.loop_count(), image_webp::LoopCount::Forever);

        let mut buf = vec![0u8; (w * h * 4) as usize];
        let d0 = dec.read_frame(&mut buf).expect("解码第 1 帧");
        assert_eq!(d0, 66);
        assert!(buf == frames[0].rgba);

        let d1 = dec.read_frame(&mut buf).expect("解码第 2 帧");
        assert_eq!(d1, 134);
        assert!(buf == frames[1].rgba, "整帧都变的帧直接覆盖，逐像素一致");

        let d2 = dec.read_frame(&mut buf).expect("解码第 3 帧");
        assert_eq!(d2, 50);
        // image-webp 解码器做混合时每个通道可能差 1，这里按这个容差比
        let worst = buf
            .iter()
            .zip(&frames[2].rgba)
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap();
        assert!(worst <= 1, "差分帧叠回去后应与原帧一致，最大偏差 {worst}");
        let at = ((18 * w + 27) * 4) as usize;
        assert!(buf[at] <= 2 && buf[at + 2] <= 4, "改过的像素确实写进去了");
    }

    #[test]
    fn rejects_empty_and_out_of_range_inputs() {
        assert!(encode_webp_bytes(&mut Vec::new(), 16, 16, EXACT).is_err());
        let mut f = vec![pattern_frame(8, 8, 1, 66)];
        assert!(encode_webp_bytes(&mut f, 0, 8, EXACT).is_err());
        assert!(encode_webp_bytes(&mut f, 16_385, 8, EXACT).is_err());
        assert!(encode_webp_bytes(&mut f, 16, 8, EXACT).is_err());
    }

    #[test]
    fn reports_progress_to_100_when_encoding_to_disk() {
        let path = std::env::temp_dir().join(format!("loupe-test-webp-prog-{}.webp", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let (w, h) = (16, 16);
        let mut frames = vec![
            pattern_frame(w, h, 1, 50),
            pattern_frame(w, h, 2, 50),
            pattern_frame(w, h, 3, 50),
        ];
        let progress = AtomicU8::new(0);
        encode_webp_with_progress(&mut frames, w, h, &path, EXACT, Some(&progress)).expect("WebP 编码应成功");
        assert_eq!(progress.load(Ordering::Relaxed), 100);
        let _ = std::fs::remove_file(&path);
    }
}
