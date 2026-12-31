// SPDX-License-Identifier: GPL-3.0-only
//! 纯 Rust 离线一维工业条码解码器（零外部依赖）：
//! 支持 Code 128（A/B/C 字符集含 Mod-103 校验）、EAN-13 / UPC-A / EAN-8（含校验位）与 Code 39。
//! 采用多水平与多垂直扫描线（含正反向）+ 自适应局部阈值 + 游程归一化，自动去重并聚合包围盒。

use tiny_skia::Pixmap;

/// 单条一维条码解码结果。
#[derive(Clone, Debug, PartialEq)]
pub struct BarcodeResult {
    pub format: &'static str,
    pub text: String,
    /// 图像局部坐标 `[x0, y0, x1, y1]`。
    pub bbox: [f32; 4],
}

/// 扫描线采样比例（覆盖上中下与中心密集区）。
const SCAN_RATIOS: [f32; 11] = [0.15, 0.25, 0.30, 0.40, 0.45, 0.50, 0.55, 0.60, 0.70, 0.75, 0.85];

/// 从 `Pixmap` 解码所有可见的一维条码（水平与垂直方向，自动去重）。
pub fn decode_barcodes(pixmap: &Pixmap) -> Vec<BarcodeResult> {
    let w = pixmap.width() as usize;
    let h = pixmap.height() as usize;
    if w < 24 || h < 12 {
        return Vec::new();
    }
    let luma = pixmap_to_luma(pixmap);
    let mut hits: Vec<BarcodeResult> = Vec::new();

    // 1) 水平扫描线
    let mut row_buf = vec![0u8; w];
    for &ratio in &SCAN_RATIOS {
        let y = ((h as f32) * ratio).round() as usize;
        if y >= h {
            continue;
        }
        row_buf.copy_from_slice(&luma[y * w..(y + 1) * w]);
        for (fmt, text, s0, s1) in decode_scanline(&row_buf) {
            let bbox = [s0 as f32, y as f32, s1 as f32, y as f32];
            merge_or_push(&mut hits, fmt, text, bbox);
        }
    }

    // 2) 垂直扫描线（支持 90 度 / 270 度竖排条码）
    if h >= 24 {
        let mut col_buf = vec![0u8; h];
        for &ratio in &SCAN_RATIOS {
            let x = ((w as f32) * ratio).round() as usize;
            if x >= w {
                continue;
            }
            for y in 0..h {
                col_buf[y] = luma[y * w + x];
            }
            for (fmt, text, s0, s1) in decode_scanline(&col_buf) {
                let bbox = [x as f32, s0 as f32, x as f32, s1 as f32];
                merge_or_push(&mut hits, fmt, text, bbox);
            }
        }
    }

    // 单扫描线命中时补齐法向最小可视高度，避免退化为零高度框
    let (wf, hf) = (w as f32, h as f32);
    for item in &mut hits {
        if (item.bbox[3] - item.bbox[1]) < 8.0 {
            let cy = (item.bbox[1] + item.bbox[3]) * 0.5;
            item.bbox[1] = (cy - 12.0).max(0.0);
            item.bbox[3] = (cy + 12.0).min(hf);
        }
        if (item.bbox[2] - item.bbox[0]) < 8.0 {
            let cx = (item.bbox[0] + item.bbox[2]) * 0.5;
            item.bbox[0] = (cx - 12.0).max(0.0);
            item.bbox[2] = (cx + 12.0).min(wf);
        }
    }
    hits
}

fn merge_or_push(hits: &mut Vec<BarcodeResult>, format: &'static str, text: String, bbox: [f32; 4]) {
    if let Some(existing) = hits.iter_mut().find(|h| h.format == format && h.text == text) {
        existing.bbox[0] = existing.bbox[0].min(bbox[0]);
        existing.bbox[1] = existing.bbox[1].min(bbox[1]);
        existing.bbox[2] = existing.bbox[2].max(bbox[2]);
        existing.bbox[3] = existing.bbox[3].max(bbox[3]);
    } else {
        hits.push(BarcodeResult { format, text, bbox });
    }
}

/// 游程记录：(是否深色条, 起始像素位置, 像素宽度)。
#[derive(Clone, Copy, Debug)]
struct Run {
    bar: bool,
    start: usize,
    len: usize,
}

fn decode_scanline(samples: &[u8]) -> Vec<(&'static str, String, usize, usize)> {
    let n = samples.len();
    if n < 24 {
        return Vec::new();
    }
    let runs = binarize_to_runs(samples);
    if runs.len() < 16 {
        return Vec::new();
    }

    let mut out = Vec::new();
    // 正向扫描
    try_decode_runs(&runs, n, false, &mut out);
    // 反向扫描（兼容倒置条码）
    let rev_runs: Vec<Run> = runs
        .iter()
        .rev()
        .map(|r| Run {
            bar: r.bar,
            start: n.saturating_sub(r.start + r.len),
            len: r.len,
        })
        .collect();
    try_decode_runs(&rev_runs, n, true, &mut out);
    out
}

fn try_decode_runs(runs: &[Run], line_len: usize, reversed: bool, out: &mut Vec<(&'static str, String, usize, usize)>) {
    let mut emit = |fmt: &'static str, text: String, s0: usize, s1: usize| {
        let (x0, x1) = if reversed {
            (line_len.saturating_sub(s1), line_len.saturating_sub(s0))
        } else {
            (s0, s1)
        };
        if !out.iter().any(|(f, t, _, _)| *f == fmt && *t == text) {
            out.push((fmt, text, x0, x1));
        }
    };

    if let Some((text, s0, s1)) = decode_code128(runs) {
        emit("Code 128", text, s0, s1);
    }
    if let Some((fmt, text, s0, s1)) = decode_ean13_or_upca(runs) {
        emit(fmt, text, s0, s1);
    }
    if let Some((text, s0, s1)) = decode_ean8(runs) {
        emit("EAN-8", text, s0, s1);
    }
    if let Some((text, s0, s1)) = decode_code39(runs) {
        emit("Code 39", text, s0, s1);
    }
}

/// 自适应局部均值 + 局部极值联合二值化，再压缩为游程数组。
fn binarize_to_runs(samples: &[u8]) -> Vec<Run> {
    let n = samples.len();
    let g_min = *samples.iter().min().unwrap_or(&255) as i32;
    let g_max = *samples.iter().max().unwrap_or(&0) as i32;
    if g_max - g_min < 30 {
        return Vec::new();
    }
    let g_mid = (g_min + g_max) / 2;

    let mut pref = Vec::with_capacity(n + 1);
    pref.push(0u32);
    for &s in samples {
        pref.push(pref.last().unwrap() + s as u32);
    }

    let radius = (n / 6).clamp(32, 128);
    let mut runs: Vec<Run> = Vec::with_capacity(n / 2);

    for (i, &val) in samples.iter().enumerate() {
        let lo = i.saturating_sub(radius);
        let hi = (i + radius + 1).min(n);
        let mean = ((pref[hi] - pref[lo]) / (hi - lo) as u32) as i32;
        let slice = &samples[lo..hi];
        let mut l_min = 255i32;
        let mut l_max = 0i32;
        for &v in slice {
            let vi = v as i32;
            l_min = l_min.min(vi);
            l_max = l_max.max(vi);
        }
        let thr = if l_max - l_min >= 28 {
            (mean + (l_min + l_max) / 2) / 2
        } else {
            g_mid
        };
        let is_bar = (val as i32) < thr;
        if let Some(last) = runs.last_mut()
            && last.bar == is_bar
        {
            last.len += 1;
        } else {
            runs.push(Run {
                bar: is_bar,
                start: i,
                len: 1,
            });
        }
    }
    runs
}

// ---------------------------------------------------------------------------
// Code 128 (ISO/IEC 15417)
// ---------------------------------------------------------------------------

const CODE128_PATTERNS: [[u8; 6]; 106] = [
    [2, 1, 2, 2, 2, 2],
    [2, 2, 2, 1, 2, 2],
    [2, 2, 2, 2, 2, 1],
    [1, 2, 1, 2, 2, 3],
    [1, 2, 1, 3, 2, 2],
    [1, 3, 1, 2, 2, 2],
    [1, 2, 2, 2, 1, 3],
    [1, 2, 2, 3, 1, 2],
    [1, 3, 2, 2, 1, 2],
    [2, 2, 1, 2, 1, 3],
    [2, 2, 1, 3, 1, 2],
    [2, 3, 1, 2, 1, 2],
    [1, 1, 2, 2, 3, 2],
    [1, 2, 2, 1, 3, 2],
    [1, 2, 2, 2, 3, 1],
    [1, 1, 3, 2, 2, 2],
    [1, 2, 3, 1, 2, 2],
    [1, 2, 3, 2, 2, 1],
    [2, 2, 3, 2, 1, 1],
    [2, 2, 1, 1, 3, 2],
    [2, 2, 1, 2, 3, 1],
    [2, 1, 3, 2, 1, 2],
    [2, 2, 3, 1, 1, 2],
    [3, 1, 2, 1, 3, 1],
    [3, 1, 1, 2, 2, 2],
    [3, 2, 1, 1, 2, 2],
    [3, 2, 1, 2, 2, 1],
    [3, 1, 2, 2, 1, 2],
    [3, 2, 2, 1, 1, 2],
    [3, 2, 2, 2, 1, 1],
    [2, 1, 2, 1, 2, 3],
    [2, 1, 2, 3, 2, 1],
    [2, 3, 2, 1, 2, 1],
    [1, 1, 1, 3, 2, 3],
    [1, 3, 1, 1, 2, 3],
    [1, 3, 1, 3, 2, 1],
    [1, 1, 2, 3, 1, 3],
    [1, 3, 2, 1, 1, 3],
    [1, 3, 2, 3, 1, 1],
    [2, 1, 1, 3, 1, 3],
    [2, 3, 1, 1, 1, 3],
    [2, 3, 1, 3, 1, 1],
    [1, 1, 2, 1, 3, 3],
    [1, 1, 2, 3, 3, 1],
    [1, 3, 2, 1, 3, 1],
    [1, 1, 3, 1, 2, 3],
    [1, 1, 3, 3, 2, 1],
    [1, 3, 3, 1, 2, 1],
    [3, 1, 3, 1, 2, 1],
    [2, 1, 1, 3, 3, 1],
    [2, 3, 1, 1, 3, 1],
    [2, 1, 3, 1, 1, 3],
    [2, 1, 3, 3, 1, 1],
    [2, 1, 3, 1, 3, 1],
    [3, 1, 1, 1, 2, 3],
    [3, 1, 1, 3, 2, 1],
    [3, 3, 1, 1, 2, 1],
    [3, 1, 2, 1, 1, 3],
    [3, 1, 2, 3, 1, 1],
    [3, 3, 2, 1, 1, 1],
    [3, 1, 4, 1, 1, 1],
    [2, 2, 1, 4, 1, 1],
    [4, 3, 1, 1, 1, 1],
    [1, 1, 1, 2, 2, 4],
    [1, 1, 1, 4, 2, 2],
    [1, 2, 1, 1, 2, 4],
    [1, 2, 1, 4, 2, 1],
    [1, 4, 1, 1, 2, 2],
    [1, 4, 1, 2, 2, 1],
    [1, 1, 2, 2, 1, 4],
    [1, 1, 2, 4, 1, 2],
    [1, 2, 2, 1, 1, 4],
    [1, 2, 2, 4, 1, 1],
    [1, 4, 2, 1, 1, 2],
    [1, 4, 2, 2, 1, 1],
    [2, 4, 1, 2, 1, 1],
    [2, 2, 1, 1, 1, 4],
    [4, 1, 3, 1, 1, 1],
    [2, 4, 1, 1, 1, 2],
    [1, 3, 4, 1, 1, 1],
    [1, 1, 1, 2, 4, 2],
    [1, 2, 1, 1, 4, 2],
    [1, 2, 1, 2, 4, 1],
    [1, 1, 4, 2, 1, 2],
    [1, 2, 4, 1, 1, 2],
    [1, 2, 4, 2, 1, 1],
    [4, 1, 1, 2, 1, 2],
    [4, 2, 1, 1, 1, 2],
    [4, 2, 1, 2, 1, 1],
    [2, 1, 2, 1, 4, 1],
    [2, 1, 4, 1, 2, 1],
    [4, 1, 2, 1, 2, 1],
    [1, 1, 1, 1, 4, 3],
    [1, 1, 1, 3, 4, 1],
    [1, 3, 1, 1, 4, 1],
    [1, 1, 4, 1, 1, 3],
    [1, 1, 4, 3, 1, 1],
    [4, 1, 1, 1, 1, 3],
    [4, 1, 1, 3, 1, 1],
    [1, 1, 3, 1, 4, 1],
    [1, 1, 4, 1, 3, 1],
    [3, 1, 1, 1, 4, 1],
    [4, 1, 1, 1, 3, 1],
    [2, 1, 1, 4, 1, 2],
    [2, 1, 1, 2, 1, 4],
    [2, 1, 1, 2, 3, 2],
];

const CODE128_STOP: [u8; 7] = [2, 3, 3, 1, 1, 1, 2];

fn match_code128_symbol(runs: &[Run]) -> Option<usize> {
    if runs.len() < 6 || !runs[0].bar {
        return None;
    }
    let total: f32 = runs[..6].iter().map(|r| r.len as f32).sum();
    if total <= 0.0 {
        return None;
    }
    let norm = [
        runs[0].len as f32 * 11.0 / total,
        runs[1].len as f32 * 11.0 / total,
        runs[2].len as f32 * 11.0 / total,
        runs[3].len as f32 * 11.0 / total,
        runs[4].len as f32 * 11.0 / total,
        runs[5].len as f32 * 11.0 / total,
    ];
    let mut best_code = None;
    let mut best_err = 1.9f32;
    for (code, pat) in CODE128_PATTERNS.iter().enumerate() {
        let mut l1 = 0.0f32;
        let mut max_e = 0.0f32;
        for i in 0..6 {
            let e = (norm[i] - pat[i] as f32).abs();
            l1 += e;
            max_e = max_e.max(e);
        }
        if max_e <= 0.62 && l1 < best_err {
            best_err = l1;
            best_code = Some(code);
        }
    }
    best_code
}

fn matches_code128_stop(runs: &[Run]) -> bool {
    if runs.len() < 7 || !runs[0].bar {
        return false;
    }
    let total: f32 = runs[..7].iter().map(|r| r.len as f32).sum();
    if total <= 0.0 {
        return false;
    }
    let mut l1 = 0.0f32;
    for i in 0..7 {
        let e = (runs[i].len as f32 * 13.0 / total - CODE128_STOP[i] as f32).abs();
        if e > 0.65 {
            return false;
        }
        l1 += e;
    }
    l1 <= 2.1
}

fn decode_code128(runs: &[Run]) -> Option<(String, usize, usize)> {
    if runs.len() < 19 {
        return None;
    }
    for start in 0..=runs.len().saturating_sub(19) {
        if !runs[start].bar {
            continue;
        }
        let Some(start_code) = match_code128_symbol(&runs[start..start + 6]) else {
            continue;
        };
        if !(103..=105).contains(&start_code) {
            continue;
        }
        // 静默区检查：起始条之前若有空白游程，应至少达到约 2 个模块宽度
        let mod_w = runs[start..start + 6].iter().map(|r| r.len).sum::<usize>() as f32 / 11.0;
        if start > 0 && !runs[start - 1].bar && (runs[start - 1].len as f32) < mod_w * 2.0 {
            continue;
        }

        let mut codes = vec![start_code];
        let mut pos = start + 6;
        let mut found_stop = None;
        while pos + 7 <= runs.len() {
            if matches_code128_stop(&runs[pos..pos + 7]) {
                found_stop = Some(pos + 7);
                break;
            }
            if pos + 6 > runs.len() {
                break;
            }
            let Some(sym) = match_code128_symbol(&runs[pos..pos + 6]) else {
                break;
            };
            if sym >= 103 {
                break;
            }
            codes.push(sym);
            pos += 6;
        }

        let Some(end_idx) = found_stop else {
            continue;
        };
        // 至少包含 Start + 1 个数据码 + Checksum
        if codes.len() < 3 {
            continue;
        }
        let expected_check = *codes.last().unwrap();
        let data_codes = &codes[1..codes.len() - 1];
        let mut checksum = codes[0];
        for (idx, &c) in data_codes.iter().enumerate() {
            checksum += (idx + 1) * c;
        }
        if checksum % 103 != expected_check {
            continue;
        }
        if let Some(text) = translate_code128(start_code, data_codes)
            && !text.is_empty()
        {
            let s0 = runs[start].start;
            let last_r = runs[end_idx - 1];
            return Some((text, s0, last_r.start + last_r.len));
        }
    }
    None
}

fn translate_code128(start_code: usize, data: &[usize]) -> Option<String> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Set {
        A,
        B,
        C,
    }
    let mut set = match start_code {
        103 => Set::A,
        104 => Set::B,
        105 => Set::C,
        _ => return None,
    };
    let mut shift_next = false;
    let mut out = String::new();

    for &code in data {
        let active = if shift_next {
            shift_next = false;
            match set {
                Set::A => Set::B,
                Set::B => Set::A,
                Set::C => Set::C,
            }
        } else {
            set
        };
        match active {
            Set::A => match code {
                0..=63 => out.push((code as u8 + 32) as char),
                64..=95 => out.push((code as u8 - 64) as char),
                98 => shift_next = true,
                99 => set = Set::C,
                100 => set = Set::B,
                96 | 97 | 101 | 102 => {}
                _ => return None,
            },
            Set::B => match code {
                0..=94 => out.push((code as u8 + 32) as char),
                98 => shift_next = true,
                99 => set = Set::C,
                101 => set = Set::A,
                95..=97 | 100 | 102 => {}
                _ => return None,
            },
            Set::C => match code {
                0..=99 => {
                    out.push((b'0' + (code / 10) as u8) as char);
                    out.push((b'0' + (code % 10) as u8) as char);
                }
                100 => set = Set::B,
                101 => set = Set::A,
                102 => {}
                _ => return None,
            },
        }
    }
    Some(out)
}

// ---------------------------------------------------------------------------
// EAN-13 / UPC-A / EAN-8 (ISO/IEC 15420)
// ---------------------------------------------------------------------------

const EAN_L_CODES: [[u8; 4]; 10] = [
    [3, 2, 1, 1],
    [2, 2, 2, 1],
    [2, 1, 2, 2],
    [1, 4, 1, 1],
    [1, 1, 3, 2],
    [1, 2, 3, 1],
    [1, 1, 1, 4],
    [1, 3, 1, 2],
    [1, 2, 1, 3],
    [3, 1, 1, 2],
];

/// EAN-13 左侧 6 位奇偶掩码（bit 0 = G，顺序 MSB->LSB 对应第 1..6 位）。
const EAN13_PARITY_TABLE: [u8; 10] = [
    0b000000, // 0: LLLLLL
    0b001011, // 1: LLGLGG
    0b001101, // 2: LLGGLG
    0b001110, // 3: LLGGGL
    0b010011, // 4: LGLLGG
    0b011001, // 5: LGGLLG
    0b011100, // 6: LGGGLL
    0b010101, // 7: LGLGLG
    0b010110, // 8: LGLGGL
    0b011010, // 9: LGGLGL
];

fn matches_unit_guard(runs: &[Run], count: usize, start_bar: bool) -> bool {
    if runs.len() < count || runs[0].bar != start_bar {
        return false;
    }
    let avg = runs[..count].iter().map(|r| r.len as f32).sum::<f32>() / count as f32;
    if avg <= 0.0 {
        return false;
    }
    runs[..count].iter().all(|r| (r.len as f32 - avg).abs() <= avg * 0.55)
}

fn match_ean_digit(runs: &[Run], allow_g: bool) -> Option<(u8, bool)> {
    let total: f32 = runs[..4].iter().map(|r| r.len as f32).sum();
    if total <= 0.0 {
        return None;
    }
    let norm = [
        runs[0].len as f32 * 7.0 / total,
        runs[1].len as f32 * 7.0 / total,
        runs[2].len as f32 * 7.0 / total,
        runs[3].len as f32 * 7.0 / total,
    ];
    let mut best: Option<(u8, bool, f32)> = None;
    for (d, l_pat) in EAN_L_CODES.iter().enumerate() {
        let mut l1 = 0.0f32;
        let mut max_e = 0.0f32;
        for i in 0..4 {
            let e = (norm[i] - l_pat[i] as f32).abs();
            l1 += e;
            max_e = max_e.max(e);
        }
        if max_e <= 0.58 && l1 < 1.35 && best.is_none_or(|b| l1 < b.2) {
            best = Some((d as u8, false, l1));
        }
        if allow_g {
            let mut g_l1 = 0.0f32;
            let mut g_max = 0.0f32;
            for i in 0..4 {
                let e = (norm[i] - l_pat[3 - i] as f32).abs();
                g_l1 += e;
                g_max = g_max.max(e);
            }
            if g_max <= 0.58 && g_l1 < 1.35 && best.is_none_or(|b| g_l1 < b.2) {
                best = Some((d as u8, true, g_l1));
            }
        }
    }
    best.map(|(d, is_g, _)| (d, is_g))
}

fn decode_ean13_or_upca(runs: &[Run]) -> Option<(&'static str, String, usize, usize)> {
    const TOTAL_RUNS: usize = 59; // 3 + 24 + 5 + 24 + 3
    if runs.len() < TOTAL_RUNS {
        return None;
    }
    for start in 0..=runs.len() - TOTAL_RUNS {
        if !matches_unit_guard(&runs[start..], 3, true) {
            continue;
        }
        if !matches_unit_guard(&runs[start + 27..], 5, false) {
            continue;
        }
        if !matches_unit_guard(&runs[start + 56..], 3, true) {
            continue;
        }
        let mod_w = runs[start..start + 3].iter().map(|r| r.len).sum::<usize>() as f32 / 3.0;
        if start > 0 && !runs[start - 1].bar && (runs[start - 1].len as f32) < mod_w * 2.5 {
            continue;
        }

        let mut digits = [0u8; 13];
        let mut parity_mask = 0u8;
        let mut ok = true;
        for i in 0..6 {
            let off = start + 3 + i * 4;
            if let Some((d, is_g)) = match_ean_digit(&runs[off..off + 4], true) {
                digits[i + 1] = d;
                parity_mask = (parity_mask << 1) | u8::from(is_g);
            } else {
                ok = false;
                break;
            }
        }
        if !ok {
            continue;
        }
        let Some(first_digit) = EAN13_PARITY_TABLE.iter().position(|&p| p == parity_mask) else {
            continue;
        };
        digits[0] = first_digit as u8;

        for i in 0..6 {
            let off = start + 32 + i * 4;
            if let Some((d, _)) = match_ean_digit(&runs[off..off + 4], false) {
                digits[7 + i] = d;
            } else {
                ok = false;
                break;
            }
        }
        if !ok {
            continue;
        }

        // EAN-13 校验和验证
        let sum: u32 = digits[..12]
            .iter()
            .enumerate()
            .map(|(i, &d)| d as u32 * if i % 2 == 0 { 1 } else { 3 })
            .sum();
        if !(sum + digits[12] as u32).is_multiple_of(10) {
            continue;
        }

        let s0 = runs[start].start;
        let last_r = runs[start + TOTAL_RUNS - 1];
        let s1 = last_r.start + last_r.len;
        if digits[0] == 0 {
            let text: String = digits[1..].iter().map(|&d| (b'0' + d) as char).collect();
            return Some(("UPC-A", text, s0, s1));
        }
        let text: String = digits.iter().map(|&d| (b'0' + d) as char).collect();
        return Some(("EAN-13", text, s0, s1));
    }
    None
}

fn decode_ean8(runs: &[Run]) -> Option<(String, usize, usize)> {
    const TOTAL_RUNS: usize = 43; // 3 + 16 + 5 + 16 + 3
    if runs.len() < TOTAL_RUNS {
        return None;
    }
    for start in 0..=runs.len() - TOTAL_RUNS {
        if !matches_unit_guard(&runs[start..], 3, true) {
            continue;
        }
        if !matches_unit_guard(&runs[start + 19..], 5, false) {
            continue;
        }
        if !matches_unit_guard(&runs[start + 40..], 3, true) {
            continue;
        }
        let mod_w = runs[start..start + 3].iter().map(|r| r.len).sum::<usize>() as f32 / 3.0;
        if start > 0 && !runs[start - 1].bar && (runs[start - 1].len as f32) < mod_w * 2.5 {
            continue;
        }

        let mut digits = [0u8; 8];
        let mut ok = true;
        for (i, digit) in digits[..4].iter_mut().enumerate() {
            let off = start + 3 + i * 4;
            if let Some((d, _)) = match_ean_digit(&runs[off..off + 4], false) {
                *digit = d;
            } else {
                ok = false;
                break;
            }
        }
        if !ok {
            continue;
        }
        for (i, digit) in digits[4..].iter_mut().enumerate() {
            let off = start + 24 + i * 4;
            if let Some((d, _)) = match_ean_digit(&runs[off..off + 4], false) {
                *digit = d;
            } else {
                ok = false;
                break;
            }
        }
        if !ok {
            continue;
        }

        let sum: u32 = digits[..7]
            .iter()
            .enumerate()
            .map(|(i, &d)| d as u32 * if i % 2 == 0 { 3 } else { 1 })
            .sum();
        if !(sum + digits[7] as u32).is_multiple_of(10) {
            continue;
        }

        let s0 = runs[start].start;
        let last_r = runs[start + TOTAL_RUNS - 1];
        let text: String = digits.iter().map(|&d| (b'0' + d) as char).collect();
        return Some((text, s0, last_r.start + last_r.len));
    }
    None
}

// ---------------------------------------------------------------------------
// Code 39 (ISO/IEC 16388)
// ---------------------------------------------------------------------------

const CODE39_TABLE: [(char, u16); 44] = [
    ('0', 0x034),
    ('1', 0x121),
    ('2', 0x061),
    ('3', 0x160),
    ('4', 0x031),
    ('5', 0x130),
    ('6', 0x070),
    ('7', 0x025),
    ('8', 0x124),
    ('9', 0x064),
    ('A', 0x109),
    ('B', 0x049),
    ('C', 0x148),
    ('D', 0x019),
    ('E', 0x118),
    ('F', 0x058),
    ('G', 0x00D),
    ('H', 0x10C),
    ('I', 0x04C),
    ('J', 0x01C),
    ('K', 0x103),
    ('L', 0x043),
    ('M', 0x142),
    ('N', 0x013),
    ('O', 0x112),
    ('P', 0x052),
    ('Q', 0x007),
    ('R', 0x106),
    ('S', 0x046),
    ('T', 0x016),
    ('U', 0x181),
    ('V', 0x0C1),
    ('W', 0x1C0),
    ('X', 0x091),
    ('Y', 0x190),
    ('Z', 0x0D0),
    ('-', 0x085),
    ('.', 0x184),
    (' ', 0x0C4),
    ('$', 0x0A8),
    ('/', 0x0A2),
    ('+', 0x08A),
    ('%', 0x02A),
    ('*', 0x094),
];

fn match_code39_char(runs: &[Run]) -> Option<(char, f32)> {
    if runs.len() < 9 || !runs[0].bar {
        return None;
    }
    let mut sorted = [0usize; 9];
    for i in 0..9 {
        sorted[i] = runs[i].len;
    }
    sorted.sort_unstable();
    let max_narrow = sorted[5] as f32;
    let min_wide = sorted[6] as f32;
    if sorted[0] == 0 || min_wide < max_narrow * 1.45 {
        return None;
    }
    if (sorted[8] as f32) > min_wide * 2.2 || max_narrow > (sorted[0] as f32) * 2.2 {
        return None;
    }
    let thr = (max_narrow + min_wide) * 0.5;
    let mut pattern = 0u16;
    for r in &runs[..9] {
        pattern = (pattern << 1) | u16::from((r.len as f32) > thr);
    }
    CODE39_TABLE
        .iter()
        .find(|&&(_, p)| p == pattern)
        .map(|&(ch, _)| (ch, thr))
}

fn decode_code39(runs: &[Run]) -> Option<(String, usize, usize)> {
    // 至少 * + 1 字符 + * = 9 + 1 + 9 + 1 + 9 = 29 游程
    if runs.len() < 29 {
        return None;
    }
    for start in 0..=runs.len() - 29 {
        if !runs[start].bar {
            continue;
        }
        let Some(('*', thr)) = match_code39_char(&runs[start..start + 9]) else {
            continue;
        };
        if start > 0 && !runs[start - 1].bar && (runs[start - 1].len as f32) < thr * 1.2 {
            continue;
        }

        let mut text = String::new();
        let mut pos = start + 9;
        let mut end_idx = None;
        while pos + 10 <= runs.len() {
            // 字符间窄空隙
            if runs[pos].bar || (runs[pos].len as f32) > thr * 1.3 {
                break;
            }
            pos += 1;
            let Some((ch, next_thr)) = match_code39_char(&runs[pos..pos + 9]) else {
                break;
            };
            if (next_thr - thr).abs() > thr * 0.55 {
                break;
            }
            if ch == '*' {
                end_idx = Some(pos + 9);
                break;
            }
            text.push(ch);
            pos += 9;
        }

        if let Some(ei) = end_idx
            && !text.is_empty()
        {
            let s0 = runs[start].start;
            let last_r = runs[ei - 1];
            return Some((text, s0, last_r.start + last_r.len));
        }
    }
    None
}

fn pixmap_to_luma(pixmap: &Pixmap) -> Vec<u8> {
    let data = pixmap.data();
    let mut out = Vec::with_capacity((pixmap.width() as usize) * (pixmap.height() as usize));
    for px in data.as_chunks::<4>().0 {
        let a = px[3] as u32;
        if a == 0 {
            out.push(255);
            continue;
        }
        let inv = 255 - a;
        let r = (px[0] as u32 * a + 255 * inv) / 255;
        let g = (px[1] as u32 * a + 255 * inv) / 255;
        let b = (px[2] as u32 * a + 255 * inv) / 255;
        out.push(((r * 77 + g * 150 + b * 29) >> 8) as u8);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use tiny_skia::{Color, Paint, Rect, Transform};

    fn render_modules_pixmap(modules: &[bool], mod_px: u32, height: u32, quiet: u32, vertical: bool) -> Pixmap {
        let total_w = (modules.len() as u32 + quiet * 2) * mod_px;
        let (pw, ph) = if vertical { (height, total_w) } else { (total_w, height) };
        let mut pm = Pixmap::new(pw, ph).unwrap();
        pm.fill(Color::WHITE);
        let mut black = Paint::default();
        black.set_color_rgba8(16, 16, 16, 255);
        for (i, &is_bar) in modules.iter().enumerate() {
            if !is_bar {
                continue;
            }
            let pos = ((quiet + i as u32) * mod_px) as f32;
            let rect = if vertical {
                Rect::from_xywh(10.0, pos, (height - 20) as f32, mod_px as f32).unwrap()
            } else {
                Rect::from_xywh(pos, 10.0, mod_px as f32, (height - 20) as f32).unwrap()
            };
            pm.fill_rect(rect, &black, Transform::identity(), None);
        }
        pm
    }

    fn push_runs(modules: &mut Vec<bool>, widths: &[u8], start_bar: bool) {
        let mut bar = start_bar;
        for &w in widths {
            for _ in 0..w {
                modules.push(bar);
            }
            bar = !bar;
        }
    }

    fn encode_code128_b(text: &str) -> Vec<bool> {
        let mut codes = vec![104usize]; // Start B
        for b in text.bytes() {
            codes.push((b - 32) as usize);
        }
        let mut sum = codes[0];
        for (i, &c) in codes[1..].iter().enumerate() {
            sum += (i + 1) * c;
        }
        codes.push(sum % 103);
        let mut modules = Vec::new();
        for c in codes {
            push_runs(&mut modules, &CODE128_PATTERNS[c], true);
        }
        push_runs(&mut modules, &CODE128_STOP, true);
        modules
    }

    fn encode_code128_c(digits: &str) -> Vec<bool> {
        assert_eq!(digits.len() % 2, 0);
        let mut codes = vec![105usize]; // Start C
        for pair in digits.as_bytes().as_chunks::<2>().0 {
            codes.push(((pair[0] - b'0') * 10 + (pair[1] - b'0')) as usize);
        }
        let mut sum = codes[0];
        for (i, &c) in codes[1..].iter().enumerate() {
            sum += (i + 1) * c;
        }
        codes.push(sum % 103);
        let mut modules = Vec::new();
        for c in codes {
            push_runs(&mut modules, &CODE128_PATTERNS[c], true);
        }
        push_runs(&mut modules, &CODE128_STOP, true);
        modules
    }

    fn encode_ean13(digits13: &str) -> Vec<bool> {
        let d: Vec<usize> = digits13.bytes().map(|b| (b - b'0') as usize).collect();
        assert_eq!(d.len(), 13);
        let parity = EAN13_PARITY_TABLE[d[0]];
        let mut m = Vec::new();
        push_runs(&mut m, &[1, 1, 1], true);
        for i in 0..6 {
            let is_g = ((parity >> (5 - i)) & 1) != 0;
            let mut pat = EAN_L_CODES[d[i + 1]];
            if is_g {
                pat.reverse();
            }
            push_runs(&mut m, &pat, false);
        }
        push_runs(&mut m, &[1, 1, 1, 1, 1], false);
        for i in 0..6 {
            push_runs(&mut m, &EAN_L_CODES[d[7 + i]], true);
        }
        push_runs(&mut m, &[1, 1, 1], true);
        m
    }

    fn encode_ean8(digits8: &str) -> Vec<bool> {
        let d: Vec<usize> = digits8.bytes().map(|b| (b - b'0') as usize).collect();
        assert_eq!(d.len(), 8);
        let mut m = Vec::new();
        push_runs(&mut m, &[1, 1, 1], true);
        for i in 0..4 {
            push_runs(&mut m, &EAN_L_CODES[d[i]], false);
        }
        push_runs(&mut m, &[1, 1, 1, 1, 1], false);
        for i in 0..4 {
            push_runs(&mut m, &EAN_L_CODES[d[4 + i]], true);
        }
        push_runs(&mut m, &[1, 1, 1], true);
        m
    }

    fn encode_code39(text: &str) -> Vec<bool> {
        let full = format!("*{text}*");
        let mut m = Vec::new();
        for (idx, ch) in full.chars().enumerate() {
            if idx > 0 {
                m.push(false); // 字符间窄空隙
            }
            let pat = CODE39_TABLE.iter().find(|&&(c, _)| c == ch).unwrap().1;
            for bit in 0..9 {
                let is_bar = bit % 2 == 0;
                let wide = ((pat >> (8 - bit)) & 1) != 0;
                let w = if wide { 3 } else { 1 };
                for _ in 0..w {
                    m.push(is_bar);
                }
            }
        }
        m
    }

    #[test]
    fn validates_iso_pattern_tables() {
        let mut seen128 = HashSet::new();
        for (i, pat) in CODE128_PATTERNS.iter().enumerate() {
            let sum: u8 = pat.iter().sum();
            let bars = pat[0] + pat[2] + pat[4];
            assert_eq!(sum, 11, "Code 128 码字 {i} 总宽应为 11");
            assert_eq!(bars % 2, 0, "Code 128 码字 {i} 条宽和应为偶数");
            assert!(seen128.insert(*pat), "Code 128 码字 {i} 重复");
        }
        let mut seen39 = HashSet::new();
        for &(ch, pat) in &CODE39_TABLE {
            assert_eq!(pat.count_ones(), 3, "Code 39 字符 {ch} 宽元数应为 3");
            assert!(seen39.insert(pat), "Code 39 字符 {ch} 编码重复");
        }
    }

    #[test]
    fn decodes_code128_set_b_and_set_c_and_vertical() {
        let pm_b = render_modules_pixmap(&encode_code128_b("SF-2026-LOUPE"), 2, 100, 12, false);
        let res_b = decode_barcodes(&pm_b);
        assert_eq!(res_b.len(), 1, "应解码出 1 个 Code 128：{res_b:?}");
        assert_eq!(res_b[0].format, "Code 128");
        assert_eq!(res_b[0].text, "SF-2026-LOUPE");

        // 竖排 Code 128 Set C（纯数字物流单号）
        let pm_c = render_modules_pixmap(&encode_code128_c("987654321012"), 2, 100, 12, true);
        let res_c = decode_barcodes(&pm_c);
        assert_eq!(res_c.len(), 1, "应解码竖排 Code 128 Set C：{res_c:?}");
        assert_eq!(res_c[0].format, "Code 128");
        assert_eq!(res_c[0].text, "987654321012");
    }

    #[test]
    fn decodes_ean13_upca_and_ean8() {
        let pm_ean13 = render_modules_pixmap(&encode_ean13("9780306406157"), 3, 120, 12, false);
        let res = decode_barcodes(&pm_ean13);
        assert_eq!(res.len(), 1, "应解码 EAN-13：{res:?}");
        assert_eq!(res[0].format, "EAN-13");
        assert_eq!(res[0].text, "9780306406157");

        let pm_upca = render_modules_pixmap(&encode_ean13("0036000291452"), 3, 120, 12, false);
        let res_u = decode_barcodes(&pm_upca);
        assert_eq!(res_u.len(), 1, "应解码 UPC-A：{res_u:?}");
        assert_eq!(res_u[0].format, "UPC-A");
        assert_eq!(res_u[0].text, "036000291452");

        let pm_ean8 = render_modules_pixmap(&encode_ean8("96385074"), 3, 100, 12, false);
        let res_8 = decode_barcodes(&pm_ean8);
        assert_eq!(res_8.len(), 1, "应解码 EAN-8：{res_8:?}");
        assert_eq!(res_8[0].format, "EAN-8");
        assert_eq!(res_8[0].text, "96385074");
    }

    #[test]
    fn decodes_code39_warehouse_label() {
        let pm = render_modules_pixmap(&encode_code39("WH-4092/OK"), 2, 100, 12, false);
        let res = decode_barcodes(&pm);
        assert_eq!(res.len(), 1, "应解码 Code 39：{res:?}");
        assert_eq!(res[0].format, "Code 39");
        assert_eq!(res[0].text, "WH-4092/OK");
    }
}
