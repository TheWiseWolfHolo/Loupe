// SPDX-License-Identifier: GPL-3.0-only
//! 动图帧间差分：GIF 与 WebP 都只写和上一帧不同的矩形，矩形内没变的像素写成透明。
//! 屏幕录制里大部分画面是静止的，这一步决定文件体积。

use std::sync::atomic::{AtomicU8, Ordering};

use super::frames::FrameSource;

/// 动图编码档位对应的参数。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AnimTuning {
    /// 每个颜色通道相差不超过这个值的像素算没变。
    pub fuzz: u8,
    /// 一帧至少显示这么久；录得更密的帧并进前一帧。
    pub min_delay_ms: u32,
    /// GIF 调色板量化速度（1 最精细，30 最快）。
    pub gif_speed: i32,
}

/// 一帧里需要重画的矩形。`rgba` 只含这个矩形，没变的像素 alpha 为 0。
pub struct Patch {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
    /// 矩形内每个像素都变了，没有透明像素。
    pub opaque: bool,
}

impl Patch {
    /// 构造一个 1×1 全透明保持补丁：画面完全不变，只用于承载超出单帧上限的额外时长。
    pub fn hold_1x1() -> Self {
        Self {
            x: 0,
            y: 0,
            w: 1,
            h: 1,
            rgba: vec![0, 0, 0, 0],
            opaque: false,
        }
    }
}

/// 将单个画面的总时长拆成若干段，确保每段都不超过 `max_unit`，且除总时长本身低于
/// `min_unit` 外，不会在末尾产生小于 `min_unit` 的碎段（防止播放器把极短保持帧拉长）。
pub fn split_delay_units(total: u64, min_unit: u64, max_unit: u64) -> Vec<u64> {
    debug_assert!(max_unit >= min_unit && max_unit > 0);
    let mut rem = total.max(min_unit);
    let mut chunks = Vec::with_capacity(rem.div_ceil(max_unit).min(16) as usize);
    while rem > max_unit {
        let take = if rem - max_unit < min_unit {
            rem - min_unit
        } else {
            max_unit
        };
        chunks.push(take);
        rem -= take;
    }
    chunks.push(rem);
    chunks
}

struct Differ {
    /// 播放端当前显示的画面。
    shown: Vec<u8>,
    w: usize,
    h: usize,
    fuzz: u8,
    /// 矩形左上角对齐到这个倍数（WebP 要求偶数坐标）。
    align: usize,
}

impl Differ {
    fn changed(&self, a: &[u8], b: &[u8]) -> bool {
        // 绝大多数像素完全相同，先整段比较，只有不同时才逐通道看容差
        if a == b {
            return false;
        }
        if self.fuzz == 0 {
            return true;
        }
        a.iter().zip(b).any(|(x, y)| x.abs_diff(*y) > self.fuzz)
    }

    fn next(&mut self, cur: &[u8]) -> Option<Patch> {
        let (w, h) = (self.w, self.h);
        if self.shown.is_empty() {
            self.shown.extend_from_slice(cur);
            return Some(Patch {
                x: 0,
                y: 0,
                w: w as u32,
                h: h as u32,
                rgba: cur.to_vec(),
                opaque: true,
            });
        }
        let row = |y: usize| y * w * 4..(y + 1) * w * 4;
        // 整行比较先定上下边界，再在这几行里找左右边界
        let top = (0..h).find(|&y| self.changed(&self.shown[row(y)], &cur[row(y)]))?;
        let bottom = (top..h)
            .rev()
            .find(|&y| self.changed(&self.shown[row(y)], &cur[row(y)]))
            .unwrap_or(top);
        let (mut left, mut right) = (w, 0usize);
        for y in top..=bottom {
            let (a, b) = (&self.shown[row(y)], &cur[row(y)]);
            let diff = |x: usize| self.changed(&a[x * 4..x * 4 + 4], &b[x * 4..x * 4 + 4]);
            if let Some(x) = (0..left).find(|&x| diff(x)) {
                left = x;
            }
            if let Some(x) = (right..w).rev().find(|&x| diff(x)) {
                right = x;
            }
        }
        let left = left / self.align * self.align;
        let top = top / self.align * self.align;
        let (pw, ph) = (right - left + 1, bottom - top + 1);
        let mut rgba = vec![0u8; pw * ph * 4];
        let mut opaque = true;
        for y in 0..ph {
            let src = (top + y) * w * 4 + left * 4;
            for x in 0..pw {
                let (s, d) = (src + x * 4, (y * pw + x) * 4);
                if self.changed(&self.shown[s..s + 4], &cur[s..s + 4]) {
                    rgba[d..d + 3].copy_from_slice(&cur[s..s + 3]);
                    rgba[d + 3] = 255;
                    self.shown[s..s + 4].copy_from_slice(&cur[s..s + 4]);
                } else {
                    opaque = false;
                }
            }
        }
        Some(Patch {
            x: left as u32,
            y: top as u32,
            w: pw as u32,
            h: ph as u32,
            rgba,
            opaque,
        })
    }
}

/// 依次算出要写进动图的每一帧，交给 `emit(矩形, 显示时长)`。
/// 画面没变的帧只延长前一帧的时长；显示不足 `min_delay_ms` 的帧被后面的帧顶替，最后一帧总会保留。
#[cfg(test)]
pub fn for_each_patch(
    src: &mut dyn FrameSource,
    w: u32,
    h: u32,
    tuning: AnimTuning,
    align: u32,
    emit: impl FnMut(Patch, u32) -> Result<(), String>,
) -> Result<(), String> {
    for_each_patch_with_progress(src, w, h, tuning, align, None, emit)
}

/// 带真实帧进度汇报的动图帧间差分遍历（每处理一帧更新 `0..=99%`，调用方在落盘刷新后写入 `100%`）。
/// 若静态画面合并后的总时长超出 `u32::MAX`，自动拆出 1×1 全透明保持补丁承接余量，绝不截断时长。
pub fn for_each_patch_with_progress(
    src: &mut dyn FrameSource,
    w: u32,
    h: u32,
    tuning: AnimTuning,
    align: u32,
    progress: Option<&AtomicU8>,
    mut emit: impl FnMut(Patch, u32) -> Result<(), String>,
) -> Result<(), String> {
    for_each_patch_u64_with_progress(src, w, h, tuning, align, progress, |patch, delay_ms| {
        if delay_ms <= u64::from(u32::MAX) {
            return emit(patch, delay_ms as u32);
        }
        let chunks = split_delay_units(delay_ms, 1, u64::from(u32::MAX));
        let mut iter = chunks.into_iter();
        if let Some(first) = iter.next() {
            emit(patch, first as u32)?;
        }
        for extra in iter {
            emit(Patch::hold_1x1(), extra as u32)?;
        }
        Ok(())
    })
}

/// 以 `u64` 毫秒时长遍历帧间差分补丁，便于编码器按各自容器单帧上限拆写保持帧，避免长静帧溢出。
pub fn for_each_patch_u64_with_progress(
    src: &mut dyn FrameSource,
    w: u32,
    h: u32,
    tuning: AnimTuning,
    align: u32,
    progress: Option<&AtomicU8>,
    mut emit: impl FnMut(Patch, u64) -> Result<(), String>,
) -> Result<(), String> {
    let expected = (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or("动图帧缓冲尺寸溢出")?;
    let mut differ = Differ {
        shown: Vec::new(),
        w: w as usize,
        h: h as usize,
        fuzz: tuning.fuzz,
        align: align.max(1) as usize,
    };
    let count = src.len();
    if let Some(p) = progress {
        p.store(0, Ordering::Relaxed);
    }
    let min_delay = u64::from(tuning.min_delay_ms);
    let mut pending: Option<(Patch, u64)> = None;
    for idx in 0..count {
        let delay = u64::from(src.delay_ms(idx));
        if let Some((_, shown_for)) = pending.as_mut()
            && *shown_for < min_delay
            && idx + 1 != count
        {
            *shown_for = shown_for.saturating_add(delay);
            if let Some(p) = progress {
                let pct = (((idx + 1) * 99) / count).min(99) as u8;
                p.store(pct, Ordering::Relaxed);
            }
            continue;
        }
        let rgba = src.frame(idx)?;
        if rgba.len() != expected {
            return Err(format!(
                "第 {} 帧像素长度异常：期望 {expected}，实际 {}",
                idx + 1,
                rgba.len()
            ));
        }
        match (differ.next(rgba), pending.as_mut()) {
            (None, Some((_, shown_for))) => *shown_for = shown_for.saturating_add(delay),
            (Some(patch), _) => {
                if let Some((done, shown_for)) = pending.replace((patch, delay)) {
                    emit(done, shown_for)?;
                }
            }
            (None, None) => unreachable!("第一帧总是整帧"),
        }
        if let Some(p) = progress {
            let pct = (((idx + 1) * 99) / count).min(99) as u8;
            p.store(pct, Ordering::Relaxed);
        }
    }
    match pending {
        Some((patch, delay)) => emit(patch, delay),
        None => Err("没有可编码的录屏帧".into()),
    }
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

    fn solid(w: usize, h: usize, v: u8, delay_ms: u32) -> RecordedFrame {
        RecordedFrame {
            rgba: [v, v, v, 255].repeat(w * h),
            delay_ms,
        }
    }

    fn collect(frames: Vec<RecordedFrame>, w: u32, h: u32, tuning: AnimTuning, align: u32) -> Vec<(Patch, u32)> {
        let mut frames = frames;
        let mut out = Vec::new();
        for_each_patch(&mut frames, w, h, tuning, align, |p, d| {
            out.push((p, d));
            Ok(())
        })
        .unwrap();
        out
    }

    #[test]
    fn unchanged_frames_only_extend_the_previous_one() {
        let frames = vec![solid(8, 6, 10, 50), solid(8, 6, 10, 50), solid(8, 6, 10, 70)];
        let out = collect(frames, 8, 6, EXACT, 1);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].1, 170);
        assert_eq!((out[0].0.w, out[0].0.h), (8, 6));
    }

    #[test]
    fn patch_is_the_tight_rect_with_unchanged_pixels_transparent() {
        let mut second = solid(8, 6, 10, 40);
        for (x, y) in [(3usize, 2usize), (5, 4)] {
            let at = (y * 8 + x) * 4;
            second.rgba[at..at + 3].copy_from_slice(&[200, 100, 50]);
        }
        let out = collect(vec![solid(8, 6, 10, 30), second], 8, 6, EXACT, 1);
        assert_eq!(out.len(), 2);
        let p = &out[1].0;
        assert_eq!((p.x, p.y, p.w, p.h), (3, 2, 3, 3));
        assert_eq!(&p.rgba[..4], &[200, 100, 50, 255], "左上角是变了的像素");
        assert_eq!(&p.rgba[4..8], &[0, 0, 0, 0], "矩形里没变的像素透明");
        assert_eq!(&p.rgba[(2 * 3 + 2) * 4..][..4], &[200, 100, 50, 255]);

        // WebP 要求偶数坐标：左上角向下取偶，矩形相应变大
        let mut second = solid(8, 6, 10, 40);
        second.rgba[(3 * 8 + 3) * 4] = 99;
        let out = collect(vec![solid(8, 6, 10, 30), second], 8, 6, EXACT, 2);
        let p = &out[1].0;
        assert_eq!((p.x, p.y, p.w, p.h), (2, 2, 2, 2));
    }

    #[test]
    fn fuzz_ignores_small_differences() {
        let frames = vec![solid(4, 4, 100, 50), solid(4, 4, 103, 50), solid(4, 4, 120, 50)];
        let tuning = AnimTuning { fuzz: 4, ..EXACT };
        let out = collect(frames, 4, 4, tuning, 1);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].1, 100);
    }

    #[test]
    fn short_frames_are_merged_but_the_last_frame_survives() {
        let frames: Vec<RecordedFrame> = (0..6).map(|i| solid(4, 4, i * 20, 30)).collect();
        let tuning = AnimTuning {
            min_delay_ms: 90,
            ..EXACT
        };
        let out = collect(frames, 4, 4, tuning, 1);
        let total: u32 = out.iter().map(|(_, d)| d).sum();
        assert_eq!(total, 180, "总时长不变");
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].1, 90);
        assert_eq!(out.last().unwrap().0.rgba[0], 100, "最后一帧的画面保留");
    }

    #[test]
    fn split_delay_units_preserves_exact_total_without_sub_min_tail() {
        assert_eq!(split_delay_units(72_000, 2, 65_535), vec![65_535, 6_465]);
        assert_eq!(split_delay_units(65_536, 2, 65_535), vec![65_534, 2]);
        assert_eq!(split_delay_units(131_071, 2, 65_535), vec![65_535, 65_534, 2]);
        assert_eq!(split_delay_units(65_535, 2, 65_535), vec![65_535]);
        assert_eq!(split_delay_units(1, 2, 65_535), vec![2]);
    }

    #[test]
    fn long_static_coalesce_preserves_u64_total_duration() {
        let mut frames = vec![
            solid(1, 1, 200, 3_000_000_000),
            solid(1, 1, 200, 3_000_000_000),
            solid(1, 1, 10, 1_000),
        ];
        let mut out_u64 = Vec::new();
        for_each_patch_u64_with_progress(&mut frames, 1, 1, EXACT, 1, None, |p, d| {
            out_u64.push((p, d));
            Ok(())
        })
        .unwrap();
        assert_eq!(out_u64.len(), 2);
        assert_eq!(out_u64[0].1, 6_000_000_000u64);
        assert_eq!(out_u64[1].1, 1_000u64);

        let out_u32 = collect(frames, 1, 1, EXACT, 1);
        let red_total: u64 = out_u32[..out_u32.len() - 1].iter().map(|(_, d)| u64::from(*d)).sum();
        assert_eq!(red_total, 6_000_000_000u64);
        assert_eq!(out_u32.last().unwrap().1, 1_000);
    }
}
