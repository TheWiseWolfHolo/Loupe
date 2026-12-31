// SPDX-License-Identifier: GPL-3.0-only
//! 纯 Rust 动图 GIF 编码器（基于 `gif` crate 的 NeuQuant 量化）。
//! 每帧只写变化的矩形，没变的像素透明，边读边写文件，内存里不攒帧。

use std::borrow::Cow;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU8, Ordering};

use super::frames::FrameSource;
use super::motion::{self, AnimTuning};

/// GIF 单帧最小延迟（20 ms = 2 厘秒，避免浏览器把极短帧改写成 100 ms）。
const MIN_GIF_DELAY_CS: u64 = 2;
/// GIF 单帧最大延迟（u16::MAX = 65535 厘秒 = 655350 ms）。
const MAX_GIF_DELAY_CS: u64 = u16::MAX as u64;

/// 构造一帧 1×1 全透明保持帧，用于在单帧超过 655.35 秒时无损延续当前画面。
fn make_hold_frame(delay_cs: u16) -> gif::Frame<'static> {
    gif::Frame {
        delay: delay_cs,
        dispose: gif::DisposalMethod::Keep,
        transparent: Some(0),
        needs_user_input: false,
        top: 0,
        left: 0,
        width: 1,
        height: 1,
        interlaced: false,
        palette: Some(vec![0, 0, 0, 0, 0, 0]),
        buffer: Cow::Borrowed(&[0]),
    }
}

/// 将录制帧序列编码为无限循环 GIF 文件。
#[cfg(test)]
pub fn encode_gif(src: &mut dyn FrameSource, w: u32, h: u32, path: &Path, tuning: AnimTuning) -> Result<(), String> {
    encode_gif_with_progress(src, w, h, path, tuning, None)
}

/// 将录制帧序列编码为无限循环 GIF 文件，并通过 `progress` 回报真实 `0..=100%` 进度。
pub fn encode_gif_with_progress(
    src: &mut dyn FrameSource,
    w: u32,
    h: u32,
    path: &Path,
    tuning: AnimTuning,
    progress: Option<&AtomicU8>,
) -> Result<(), String> {
    if src.is_empty() {
        return Err("没有可编码的录屏帧".into());
    }
    if w == 0 || h == 0 {
        return Err(format!("GIF 尺寸非法：{w}×{h}"));
    }
    let gw = u16::try_from(w).map_err(|_| format!("GIF 宽度超限：{w}（最大 {}）", u16::MAX))?;
    let gh = u16::try_from(h).map_err(|_| format!("GIF 高度超限：{h}（最大 {}）", u16::MAX))?;

    let file = std::fs::File::create(path).map_err(|e| format!("创建 GIF 文件 {path:?} 失败：{e}"))?;
    let mut writer = BufWriter::new(file);
    {
        let mut encoder =
            gif::Encoder::new(&mut writer, gw, gh, &[]).map_err(|e| format!("初始化 GIF 编码器失败：{e}"))?;
        encoder
            .set_repeat(gif::Repeat::Infinite)
            .map_err(|e| format!("写入 GIF 循环标记失败：{e}"))?;
        // 播放器普遍把不足 20 毫秒的帧时长当成 100 毫秒，录得更密的帧并进前一帧
        let tuning = AnimTuning {
            min_delay_ms: tuning.min_delay_ms.max(20),
            ..tuning
        };
        // GIF 的帧时长以 1/100 秒计，不足 10ms 的零头带到下一帧，长录制总时长才不会漂；
        // 单帧总时长超出 u16::MAX 厘秒（655350 ms）时拆写 1×1 透明保持帧，绝不截断或把余量挤给下一画面。
        let mut carry_ms = 0u64;
        motion::for_each_patch_u64_with_progress(src, w, h, tuning, 1, progress, |mut patch, delay_ms| {
            let want = delay_ms.saturating_add(carry_ms);
            let total_cs = (want / 10).max(MIN_GIF_DELAY_CS);
            carry_ms = want.saturating_sub(total_cs.saturating_mul(10));
            let chunks = motion::split_delay_units(total_cs, MIN_GIF_DELAY_CS, MAX_GIF_DELAY_CS);
            let mut iter = chunks.into_iter();
            let first_cs = iter.next().unwrap_or(MIN_GIF_DELAY_CS) as u16;
            let mut gf = gif::Frame::from_rgba_speed(patch.w as u16, patch.h as u16, &mut patch.rgba, tuning.gif_speed);
            gf.left = patch.x as u16;
            gf.top = patch.y as u16;
            gf.delay = first_cs;
            gf.dispose = gif::DisposalMethod::Keep;
            encoder.write_frame(&gf).map_err(|e| format!("写入 GIF 帧失败：{e}"))?;
            for extra_cs in iter {
                let hold = make_hold_frame(extra_cs as u16);
                encoder
                    .write_frame(&hold)
                    .map_err(|e| format!("写入 GIF 保持帧失败：{e}"))?;
            }
            Ok(())
        })?;
    }
    writer.flush().map_err(|e| format!("刷新 GIF 文件失败：{e}"))?;
    if let Some(p) = progress {
        p.store(100, Ordering::Relaxed);
    }
    Ok(())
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

    fn solid_frame(w: u32, h: u32, rgba: [u8; 4], delay_ms: u32) -> RecordedFrame {
        let mut data = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..(w * h) {
            data.extend_from_slice(&rgba);
        }
        RecordedFrame { rgba: data, delay_ms }
    }

    #[test]
    fn encodes_valid_multi_frame_gif() {
        let path = std::env::temp_dir().join("loupe-test-record.gif");
        let _ = std::fs::remove_file(&path);
        let mut third = solid_frame(16, 12, [59, 130, 246, 255], 45);
        let at = (5 * 16 + 9) * 4;
        third.rgba[at..at + 3].copy_from_slice(&[0, 0, 0]);
        let mut frames = vec![
            solid_frame(16, 12, [217, 119, 87, 255], 80),
            solid_frame(16, 12, [59, 130, 246, 255], 120),
            third,
        ];
        let progress = AtomicU8::new(0);
        encode_gif_with_progress(&mut frames, 16, 12, &path, EXACT, Some(&progress)).expect("GIF 编码应成功");
        assert_eq!(progress.load(Ordering::Relaxed), 100);

        let bytes = std::fs::read(&path).expect("读取输出 GIF");
        let _ = std::fs::remove_file(&path);
        assert!(bytes.starts_with(b"GIF89a"), "应输出 GIF89a 文件头");
        assert_eq!(*bytes.last().unwrap(), 0x3B, "应包含 GIF 结束符 0x3B");

        let mut opts = gif::DecodeOptions::new();
        opts.set_color_output(gif::ColorOutput::RGBA);
        let mut dec = opts.read_info(std::io::Cursor::new(&bytes)).expect("解码 GIF");
        assert_eq!((dec.width(), dec.height()), (16, 12));
        let f1_delay = dec.read_next_frame().unwrap().expect("第 1 帧").delay;
        let f2_delay = dec.read_next_frame().unwrap().expect("第 2 帧").delay;
        assert_eq!(f1_delay, 8);
        assert_eq!(f2_delay, 12);
        // 第三帧只改了一个像素：只写 1×1 的矩形
        let f3 = dec.read_next_frame().unwrap().expect("第 3 帧");
        assert_eq!((f3.left, f3.top, f3.width, f3.height), (9, 5, 1, 1));
        assert_eq!(f3.delay, 4);
        assert_eq!(&f3.buffer[..], &[0, 0, 0, 255]);
        assert!(dec.read_next_frame().unwrap().is_none());
    }

    #[test]
    fn rejects_invalid_dimensions_and_empty_frames() {
        let path = std::env::temp_dir().join("loupe-test-invalid.gif");
        assert!(encode_gif(&mut Vec::new(), 16, 16, &path, EXACT).is_err());
        let mut f = vec![solid_frame(4, 4, [0, 0, 0, 255], 80)];
        assert!(encode_gif(&mut f, 70_000, 4, &path, EXACT).is_err());
        assert!(encode_gif(&mut f, 8, 8, &path, EXACT).is_err());
    }

    /// 逐帧解码并按 Keep 处置规则合成到 RGBA 画布，返回每帧 `(起始时刻ms, 持续ms, 合成后首像素RGBA)`。
    fn decode_timeline(bytes: &[u8]) -> Vec<(u64, u64, [u8; 4])> {
        let mut opts = gif::DecodeOptions::new();
        opts.set_color_output(gif::ColorOutput::RGBA);
        let mut dec = opts.read_info(std::io::Cursor::new(bytes)).expect("解码 GIF");
        let (w, h) = (usize::from(dec.width()), usize::from(dec.height()));
        let mut canvas = vec![0u8; w * h * 4];
        let mut now_ms = 0u64;
        let mut out = Vec::new();
        while let Some(frame) = dec.read_next_frame().expect("读取 GIF 帧") {
            let (left, top, fw, fh) = (
                usize::from(frame.left),
                usize::from(frame.top),
                usize::from(frame.width),
                usize::from(frame.height),
            );
            for y in 0..fh {
                for x in 0..fw {
                    let s = (y * fw + x) * 4;
                    if frame.buffer[s + 3] != 0 {
                        let d = ((top + y) * w + (left + x)) * 4;
                        canvas[d..d + 4].copy_from_slice(&frame.buffer[s..s + 4]);
                    }
                }
            }
            let dur_ms = u64::from(frame.delay) * 10;
            let px0 = [canvas[0], canvas[1], canvas[2], canvas[3]];
            out.push((now_ms, dur_ms, px0));
            now_ms += dur_ms;
        }
        out
    }

    #[test]
    fn long_static_tail_splits_into_hold_frames_preserving_720s() {
        let path = std::env::temp_dir().join(format!("loupe-test-gif-720s-{}.gif", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let red = [220, 40, 30, 255];
        let mut frames = vec![solid_frame(1, 1, red, 360_000), solid_frame(1, 1, red, 360_000)];
        encode_gif(&mut frames, 1, 1, &path, EXACT).expect("编码 720s 静帧 GIF 应成功");
        let bytes = std::fs::read(&path).expect("读取输出 GIF");
        let _ = std::fs::remove_file(&path);

        let timeline = decode_timeline(&bytes);
        assert_eq!(timeline.len(), 2, "720s 应拆成 2 帧 (ceil(720000 / 655350))");
        let total_ms: u64 = timeline.iter().map(|(_, d, _)| *d).sum();
        assert_eq!(total_ms, 720_000, "总时长必须精确等于 720000 ms (72000 厘秒)");
        assert_eq!(timeline[0].1, 655_350);
        assert_eq!(timeline[1].1, 64_650);
        assert_eq!(timeline[0].2, red);
        assert_eq!(timeline[1].2, red, "保持帧不得破坏当前画面像素");
    }

    #[test]
    fn long_static_before_color_change_keeps_exact_transition_timestamp() {
        let path = std::env::temp_dir().join(format!("loupe-test-gif-transition-{}.gif", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let red = [220, 40, 30, 255];
        let blue = [30, 90, 230, 255];
        let mut frames = vec![
            solid_frame(1, 1, red, 360_000),
            solid_frame(1, 1, red, 360_000),
            solid_frame(1, 1, blue, 1_000),
        ];
        encode_gif(&mut frames, 1, 1, &path, EXACT).expect("编码长静止后换色 GIF 应成功");
        let bytes = std::fs::read(&path).expect("读取输出 GIF");
        let _ = std::fs::remove_file(&path);

        let timeline = decode_timeline(&bytes);
        assert_eq!(timeline.len(), 3, "红帧拆 2 帧 + 蓝帧 1 帧");
        let total_ms: u64 = timeline.iter().map(|(_, d, _)| *d).sum();
        assert_eq!(total_ms, 721_000);
        // 红色持续满 720000 ms，蓝色必须在精确的 720000 ms 切换，且持续 1000 ms
        assert_eq!(timeline[0], (0, 655_350, red));
        assert_eq!(timeline[1], (655_350, 64_650, red));
        assert_eq!(timeline[2], (720_000, 1_000, blue));
    }

    #[test]
    fn long_static_boundary_655360ms_and_multi_segment_keep_valid_delays() {
        let path = std::env::temp_dir().join(format!("loupe-test-gif-boundary-{}.gif", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let red = [210, 50, 40, 255];
        let green = [40, 190, 70, 255];
        let blue = [40, 80, 220, 255];
        let mut frames = vec![
            solid_frame(2, 2, red, 655_360),
            solid_frame(2, 2, green, 1_400_000),
            solid_frame(2, 2, blue, 500),
        ];
        encode_gif(&mut frames, 2, 2, &path, EXACT).expect("编码多段超长静帧 GIF 应成功");
        let bytes = std::fs::read(&path).expect("读取输出 GIF");
        let _ = std::fs::remove_file(&path);

        let timeline = decode_timeline(&bytes);
        // 655360ms 拆成 655340 + 20（避免 10ms 保持帧被浏览器改写成 100ms）
        assert_eq!(timeline[0], (0, 655_340, red));
        assert_eq!(timeline[1], (655_340, 20, red));
        // 绿帧从 655360ms 开始，总计 1400000ms（3 帧）
        let green_entries: Vec<_> = timeline.iter().filter(|(_, _, px)| *px == green).collect();
        assert_eq!(green_entries.len(), 3);
        assert_eq!(green_entries[0].0, 655_360);
        let green_total: u64 = green_entries.iter().map(|(_, d, _)| *d).sum();
        assert_eq!(green_total, 1_400_000);
        // 蓝帧在 655360 + 1400000 = 2055360ms 切换并持续 500ms
        assert_eq!(*timeline.last().unwrap(), (2_055_360, 500, blue));
        assert!(timeline.iter().all(|(_, d, _)| *d >= 20 && *d <= 655_350));
    }
}
