// SPDX-License-Identifier: GPL-3.0-only
//! 纯 Rust 离线 QR Code 二维码生成器（ISO/IEC 18004 Byte 模式，Versions 1..=10，ECC Level M）：
//! 零外部依赖实现 GF(256) Reed-Solomon 纠错编码、全部 8 种掩码惩罚评估、定位/校正/时序/格式/版本图形，
//! 并直接输出边缘锐利、带标准静默区的 `tiny_skia::Pixmap`。

use tiny_skia::Pixmap;

/// 标准静默区宽度（4 个模块）。
const QUIET_MODULES: u32 = 4;

/// Versions 1..=10（ECC Level M）容量与分块规格。
#[derive(Clone, Copy)]
struct VersionSpec {
    version: u8,
    total_data_codewords: usize,
    ec_per_block: usize,
    g1_blocks: usize,
    g1_data: usize,
    g2_blocks: usize,
    g2_data: usize,
    /// Byte 模式在当前版本可承载的最大字节数（V1..9 为 8 位计数，V10 为 16 位计数）。
    max_bytes: usize,
    align_centers: &'static [usize],
}

const SPECS_M: [VersionSpec; 10] = [
    VersionSpec {
        version: 1,
        total_data_codewords: 16,
        ec_per_block: 10,
        g1_blocks: 1,
        g1_data: 16,
        g2_blocks: 0,
        g2_data: 0,
        max_bytes: 14,
        align_centers: &[],
    },
    VersionSpec {
        version: 2,
        total_data_codewords: 28,
        ec_per_block: 16,
        g1_blocks: 1,
        g1_data: 28,
        g2_blocks: 0,
        g2_data: 0,
        max_bytes: 26,
        align_centers: &[6, 18],
    },
    VersionSpec {
        version: 3,
        total_data_codewords: 44,
        ec_per_block: 26,
        g1_blocks: 1,
        g1_data: 44,
        g2_blocks: 0,
        g2_data: 0,
        max_bytes: 42,
        align_centers: &[6, 22],
    },
    VersionSpec {
        version: 4,
        total_data_codewords: 64,
        ec_per_block: 18,
        g1_blocks: 2,
        g1_data: 32,
        g2_blocks: 0,
        g2_data: 0,
        max_bytes: 62,
        align_centers: &[6, 26],
    },
    VersionSpec {
        version: 5,
        total_data_codewords: 86,
        ec_per_block: 24,
        g1_blocks: 2,
        g1_data: 43,
        g2_blocks: 0,
        g2_data: 0,
        max_bytes: 84,
        align_centers: &[6, 30],
    },
    VersionSpec {
        version: 6,
        total_data_codewords: 108,
        ec_per_block: 16,
        g1_blocks: 4,
        g1_data: 27,
        g2_blocks: 0,
        g2_data: 0,
        max_bytes: 106,
        align_centers: &[6, 34],
    },
    VersionSpec {
        version: 7,
        total_data_codewords: 124,
        ec_per_block: 18,
        g1_blocks: 4,
        g1_data: 31,
        g2_blocks: 0,
        g2_data: 0,
        max_bytes: 122,
        align_centers: &[6, 22, 38],
    },
    VersionSpec {
        version: 8,
        total_data_codewords: 154,
        ec_per_block: 22,
        g1_blocks: 2,
        g1_data: 38,
        g2_blocks: 2,
        g2_data: 39,
        max_bytes: 152,
        align_centers: &[6, 24, 42],
    },
    VersionSpec {
        version: 9,
        total_data_codewords: 182,
        ec_per_block: 22,
        g1_blocks: 3,
        g1_data: 36,
        g2_blocks: 2,
        g2_data: 37,
        max_bytes: 180,
        align_centers: &[6, 26, 46],
    },
    VersionSpec {
        version: 10,
        total_data_codewords: 216,
        ec_per_block: 26,
        g1_blocks: 4,
        g1_data: 43,
        g2_blocks: 1,
        g2_data: 44,
        max_bytes: 213,
        align_centers: &[6, 28, 50],
    },
];

/// 将任意 UTF-8 文本编码为离线二维码并渲染到锐利像素图。
///
/// - `target_px`：期望输出边长（像素）；若大于模块整数倍会自动居中留白保持锐利像素边界。
/// - `fg` / `bg`：直通 RGBA 颜色 `[r, g, b, a]`（例如 Claude Editorial 墨黑 `[20, 20, 19, 255]` 配暖纸 `[250, 249, 245, 255]`）。
pub fn generate_qr_pixmap(text: &str, target_px: u32, fg: [u8; 4], bg: [u8; 4]) -> Result<Pixmap, String> {
    let bytes = text.as_bytes();
    if bytes.is_empty() {
        return Err("二维码内容不能为空".into());
    }
    let spec = SPECS_M
        .iter()
        .find(|s| bytes.len() <= s.max_bytes)
        .ok_or_else(|| format!("内容长度 {} 字节超过 V10 ECC-M 容量上限（213 字节）", bytes.len()))?;

    let (size, modules) = encode_matrix(bytes, *spec);
    render_matrix(&modules, size, target_px, fg, bg)
}

/// 编码字节流为最终已选最优掩码的二维模块矩阵（行优先，`true` 为深色模块）。
fn encode_matrix(bytes: &[u8], spec: VersionSpec) -> (usize, Vec<bool>) {
    let data_codewords = build_data_codewords(bytes, spec);
    let interleaved = interleave_with_rs(&data_codewords, spec);

    let size = (spec.version as usize) * 4 + 17;
    let mut base = vec![false; size * size];
    let mut is_func = vec![false; size * size];

    place_function_patterns(&mut base, &mut is_func, size, spec);
    place_data_bits(&mut base, &is_func, size, &interleaved);

    // 评估全部 8 种掩码，选取总惩罚分最低者
    let mut best_mask = 0u8;
    let mut best_penalty = u32::MAX;
    let mut best_grid = Vec::new();
    for mask in 0..8u8 {
        let mut cand = base.clone();
        apply_mask(&mut cand, &is_func, size, mask);
        write_format_info(&mut cand, size, mask);
        if spec.version >= 7 {
            write_version_info(&mut cand, size, spec.version);
        }
        let penalty = evaluate_penalty(&cand, size);
        if penalty < best_penalty {
            best_penalty = penalty;
            best_mask = mask;
            best_grid = cand;
        }
    }
    let _ = best_mask;
    (size, best_grid)
}

fn build_data_codewords(bytes: &[u8], spec: VersionSpec) -> Vec<u8> {
    let mut bits: Vec<bool> = Vec::with_capacity(spec.total_data_codewords * 8);
    // Byte 模式指示符：0100
    push_bits(&mut bits, 0b0100, 4);
    // 字符计数位宽：V1..9 为 8 位，V10 为 16 位
    let count_bits = if spec.version >= 10 { 16 } else { 8 };
    push_bits(&mut bits, bytes.len() as u32, count_bits);
    for &b in bytes {
        push_bits(&mut bits, b as u32, 8);
    }

    let capacity_bits = spec.total_data_codewords * 8;
    // 最多 4 位终止符 0000
    let term = (capacity_bits - bits.len()).min(4);
    bits.resize(bits.len() + term, false);
    // 补齐到字节边界
    bits.resize(bits.len().next_multiple_of(8), false);

    let mut codewords = Vec::with_capacity(spec.total_data_codewords);
    for chunk in bits.as_chunks::<8>().0 {
        let mut byte = 0u8;
        for &bit in chunk {
            byte = (byte << 1) | u8::from(bit);
        }
        codewords.push(byte);
    }
    // 交替填充 0xEC 与 0x11
    let mut pad_idx = 0usize;
    while codewords.len() < spec.total_data_codewords {
        codewords.push(if pad_idx.is_multiple_of(2) { 0xEC } else { 0x11 });
        pad_idx += 1;
    }
    codewords
}

fn push_bits(out: &mut Vec<bool>, val: u32, width: usize) {
    for i in (0..width).rev() {
        out.push(((val >> i) & 1) != 0);
    }
}

fn interleave_with_rs(data: &[u8], spec: VersionSpec) -> Vec<u8> {
    let mut blocks: Vec<(Vec<u8>, Vec<u8>)> = Vec::with_capacity(spec.g1_blocks + spec.g2_blocks);
    let mut offset = 0usize;
    for _ in 0..spec.g1_blocks {
        let slice = &data[offset..offset + spec.g1_data];
        offset += spec.g1_data;
        let ec = rs_remainder(slice, spec.ec_per_block);
        blocks.push((slice.to_vec(), ec));
    }
    for _ in 0..spec.g2_blocks {
        let slice = &data[offset..offset + spec.g2_data];
        offset += spec.g2_data;
        let ec = rs_remainder(slice, spec.ec_per_block);
        blocks.push((slice.to_vec(), ec));
    }
    debug_assert_eq!(offset, data.len());

    let max_data_len = spec.g1_data.max(spec.g2_data);
    let mut out = Vec::with_capacity(data.len() + blocks.len() * spec.ec_per_block);
    for i in 0..max_data_len {
        for (d, _) in &blocks {
            if i < d.len() {
                out.push(d[i]);
            }
        }
    }
    for i in 0..spec.ec_per_block {
        for (_, ec) in &blocks {
            out.push(ec[i]);
        }
    }
    out
}

/// GF(256) 乘法（本原多项式 x^8 + x^4 + x^3 + x^2 + 1 = 0x11D）。
fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut res = 0u8;
    while b != 0 {
        if (b & 1) != 0 {
            res ^= a;
        }
        let hi = a & 0x80;
        a <<= 1;
        if hi != 0 {
            a ^= 0x1D;
        }
        b >>= 1;
    }
    res
}

/// 计算 Reed-Solomon 纠错码字（生成多项式 ∏_{i=0..ec_count} (x - α^i)）。
fn rs_remainder(data: &[u8], ec_count: usize) -> Vec<u8> {
    let mut poly = vec![1u8];
    let mut root = 1u8;
    for _ in 0..ec_count {
        let mut next = vec![0u8; poly.len() + 1];
        for (j, &c) in poly.iter().enumerate() {
            next[j] ^= c;
            next[j + 1] ^= gf_mul(c, root);
        }
        poly = next;
        root = gf_mul(root, 2);
    }

    let mut rem = vec![0u8; ec_count];
    for &byte in data {
        let factor = byte ^ rem[0];
        rem.copy_within(1.., 0);
        rem[ec_count - 1] = 0;
        if factor != 0 {
            for j in 0..ec_count {
                rem[j] ^= gf_mul(poly[j + 1], factor);
            }
        }
    }
    rem
}

fn set_func(grid: &mut [bool], is_func: &mut [bool], size: usize, r: usize, c: usize, dark: bool) {
    let idx = r * size + c;
    grid[idx] = dark;
    is_func[idx] = true;
}

fn place_function_patterns(grid: &mut [bool], is_func: &mut [bool], size: usize, spec: VersionSpec) {
    // 1) 三个 7x7 定位图形 + 1 模块白分隔框
    for &(fr, fc) in &[(0isize, 0isize), (0, size as isize - 7), (size as isize - 7, 0)] {
        for dr in -1..=7isize {
            for dc in -1..=7isize {
                let r = fr + dr;
                let c = fc + dc;
                if r < 0 || c < 0 || r >= size as isize || c >= size as isize {
                    continue;
                }
                let in_finder = (0..7).contains(&dr) && (0..7).contains(&dc);
                let dark = in_finder
                    && (dr == 0 || dr == 6 || dc == 0 || dc == 6 || ((2..=4).contains(&dr) && (2..=4).contains(&dc)));
                set_func(grid, is_func, size, r as usize, c as usize, dark);
            }
        }
    }

    // 2) 水平与垂直时序图形
    for i in 8..size - 8 {
        let dark = i % 2 == 0;
        set_func(grid, is_func, size, 6, i, dark);
        set_func(grid, is_func, size, i, 6, dark);
    }

    // 3) 校正图形（V2..=V10，跳过与三个定位图形重叠的四角）
    for &ar in spec.align_centers {
        for &ac in spec.align_centers {
            let overlaps_finder = (ar <= 8 && ac <= 8) || (ar <= 8 && ac + 8 >= size) || (ar + 8 >= size && ac <= 8);
            if overlaps_finder {
                continue;
            }
            for dr in -2..=2isize {
                for dc in -2..=2isize {
                    let dark = dr.abs().max(dc.abs()) != 1;
                    set_func(
                        grid,
                        is_func,
                        size,
                        (ar as isize + dr) as usize,
                        (ac as isize + dc) as usize,
                        dark,
                    );
                }
            }
        }
    }

    // 4) 预留格式信息区（稍后按掩码写入）与固定黑模块
    for i in 0..9 {
        if i != 6 {
            set_func(grid, is_func, size, 8, i, false);
            set_func(grid, is_func, size, i, 8, false);
        }
    }
    for i in 0..8 {
        set_func(grid, is_func, size, 8, size - 1 - i, false);
    }
    for i in 0..7 {
        set_func(grid, is_func, size, size - 1 - i, 8, false);
    }
    set_func(grid, is_func, size, size - 8, 8, true);

    // 5) V7..=V10 预留两个 6x3 版本信息区
    if spec.version >= 7 {
        for a in 0..6 {
            for b in 0..3 {
                set_func(grid, is_func, size, size - 11 + b, a, false);
                set_func(grid, is_func, size, a, size - 11 + b, false);
            }
        }
    }
}

fn place_data_bits(grid: &mut [bool], is_func: &[bool], size: usize, codewords: &[u8]) {
    let total_bits = codewords.len() * 8;
    let mut bit_idx = 0usize;
    let mut upward = true;
    let mut right = size as isize - 1;

    while right >= 1 {
        if right == 6 {
            right -= 1;
        }
        for step in 0..size {
            let r = if upward { size - 1 - step } else { step };
            for dx in 0..2 {
                let c = (right - dx) as usize;
                let idx = r * size + c;
                if is_func[idx] {
                    continue;
                }
                if bit_idx < total_bits {
                    let byte = codewords[bit_idx >> 3];
                    let shift = 7 - (bit_idx & 7);
                    grid[idx] = ((byte >> shift) & 1) != 0;
                    bit_idx += 1;
                } else {
                    grid[idx] = false;
                }
            }
        }
        upward = !upward;
        right -= 2;
    }
}

fn apply_mask(grid: &mut [bool], is_func: &[bool], size: usize, mask: u8) {
    for r in 0..size {
        for c in 0..size {
            let idx = r * size + c;
            if is_func[idx] {
                continue;
            }
            let invert = match mask {
                0 => (r + c) % 2 == 0,
                1 => r % 2 == 0,
                2 => c % 3 == 0,
                3 => (r + c) % 3 == 0,
                4 => ((r / 2) + (c / 3)) % 2 == 0,
                5 => (r * c) % 2 + (r * c) % 3 == 0,
                6 => ((r * c) % 2 + (r * c) % 3) % 2 == 0,
                7 => ((r + c) % 2 + (r * c) % 3) % 2 == 0,
                _ => false,
            };
            if invert {
                grid[idx] = !grid[idx];
            }
        }
    }
}

/// 写入 15 位格式信息（ECC Level M 指示位为 `00`，BCH(15,5) 生成多项式 `0x537`，掩码 `0x5412`）。
fn write_format_info(grid: &mut [bool], size: usize, mask: u8) {
    let data = mask as u32; // ec_bits (00 for M) << 3 | mask
    let mut rem = data << 10;
    for bit in (10..15).rev() {
        if ((rem >> bit) & 1) != 0 {
            rem ^= 0x537 << (bit - 10);
        }
    }
    let bits = ((data << 10) | rem) ^ 0x5412;

    let bit_at = |i: u32| ((bits >> i) & 1) != 0;
    // 左上副本（bit 14 -> 0）
    let coords_tl: [(usize, usize); 15] = [
        (8, 0),
        (8, 1),
        (8, 2),
        (8, 3),
        (8, 4),
        (8, 5),
        (8, 7),
        (8, 8),
        (7, 8),
        (5, 8),
        (4, 8),
        (3, 8),
        (2, 8),
        (1, 8),
        (0, 8),
    ];
    for (k, &(r, c)) in coords_tl.iter().enumerate() {
        grid[r * size + c] = bit_at(14 - k as u32);
    }
    // 左下 + 右上副本
    for i in 0..7 {
        grid[(size - 1 - i) * size + 8] = bit_at(14 - i as u32);
    }
    for i in 0..8 {
        grid[8 * size + (size - 8 + i)] = bit_at(7 - i as u32);
    }
    grid[(size - 8) * size + 8] = true;
}

/// 写入 V7..=V10 的 18 位版本信息（BCH(18,6) 生成多项式 `0x1F25`）。
fn write_version_info(grid: &mut [bool], size: usize, version: u8) {
    let data = version as u32;
    let mut rem = data << 12;
    for bit in (12..18).rev() {
        if ((rem >> bit) & 1) != 0 {
            rem ^= 0x1F25 << (bit - 12);
        }
    }
    let bits = (data << 12) | rem;
    for i in 0..18 {
        let dark = ((bits >> i) & 1) != 0;
        let a = i / 3;
        let b = i % 3;
        grid[(size - 11 + b) * size + a] = dark;
        grid[a * size + (size - 11 + b)] = dark;
    }
}

/// ISO/IEC 18004 四项掩码惩罚评分（N1 连续同色、N2 2x2 色块、N3 伪定位图形、N4 深浅占比）。
fn evaluate_penalty(grid: &[bool], size: usize) -> u32 {
    let mut penalty = 0u32;

    // N1：行与列连续 5 个及以上同色模块
    for r in 0..size {
        let mut run_color = grid[r * size];
        let mut run_len = 1u32;
        for c in 1..size {
            let v = grid[r * size + c];
            if v == run_color {
                run_len += 1;
            } else {
                if run_len >= 5 {
                    penalty += 3 + (run_len - 5);
                }
                run_color = v;
                run_len = 1;
            }
        }
        if run_len >= 5 {
            penalty += 3 + (run_len - 5);
        }
    }
    for c in 0..size {
        let mut run_color = grid[c];
        let mut run_len = 1u32;
        for r in 1..size {
            let v = grid[r * size + c];
            if v == run_color {
                run_len += 1;
            } else {
                if run_len >= 5 {
                    penalty += 3 + (run_len - 5);
                }
                run_color = v;
                run_len = 1;
            }
        }
        if run_len >= 5 {
            penalty += 3 + (run_len - 5);
        }
    }

    // N2：2x2 同色方块
    for r in 0..size - 1 {
        for c in 0..size - 1 {
            let v = grid[r * size + c];
            if v == grid[r * size + c + 1] && v == grid[(r + 1) * size + c] && v == grid[(r + 1) * size + c + 1] {
                penalty += 3;
            }
        }
    }

    // N3：类似定位图形的 1:1:3:1:1 + 4 空白序列
    const PAT_A: [bool; 11] = [true, false, true, true, true, false, true, false, false, false, false];
    const PAT_B: [bool; 11] = [false, false, false, false, true, false, true, true, true, false, true];
    for r in 0..size {
        for c in 0..=size.saturating_sub(11) {
            let slice = &grid[r * size + c..r * size + c + 11];
            if slice == PAT_A || slice == PAT_B {
                penalty += 40;
            }
        }
    }
    for c in 0..size {
        for r in 0..=size.saturating_sub(11) {
            let mut match_a = true;
            let mut match_b = true;
            for k in 0..11 {
                let v = grid[(r + k) * size + c];
                match_a &= v == PAT_A[k];
                match_b &= v == PAT_B[k];
            }
            if match_a || match_b {
                penalty += 40;
            }
        }
    }

    // N4：深色模块偏离 50% 的幅度
    let dark = grid.iter().filter(|&&b| b).count() as i32;
    let total = (size * size) as i32;
    let diff = ((dark * 100 / total) - 50).unsigned_abs();
    penalty += (diff / 5) * 10;
    penalty
}

fn premultiply_rgba(c: [u8; 4]) -> [u8; 4] {
    let a = c[3] as u16;
    if a == 255 {
        return c;
    }
    [
        ((c[0] as u16 * a + 127) / 255) as u8,
        ((c[1] as u16 * a + 127) / 255) as u8,
        ((c[2] as u16 * a + 127) / 255) as u8,
        c[3],
    ]
}

fn render_matrix(modules: &[bool], size: usize, target_px: u32, fg: [u8; 4], bg: [u8; 4]) -> Result<Pixmap, String> {
    let total_modules = size as u32 + QUIET_MODULES * 2;
    let scale = (target_px / total_modules).max(1);
    let qr_px = total_modules * scale;
    let out_px = target_px.max(qr_px);
    let offset = (out_px - qr_px) / 2 + QUIET_MODULES * scale;

    let mut pm = Pixmap::new(out_px, out_px).ok_or_else(|| "创建二维码画布失败".to_string())?;
    let bg_pm = premultiply_rgba(bg);
    let fg_pm = premultiply_rgba(fg);
    let data = pm.data_mut();
    for px in data.as_chunks_mut::<4>().0 {
        px.copy_from_slice(&bg_pm);
    }

    let stride = out_px as usize;
    for r in 0..size {
        for c in 0..size {
            if !modules[r * size + c] {
                continue;
            }
            let x0 = offset as usize + c * scale as usize;
            let y0 = offset as usize + r * scale as usize;
            for dy in 0..scale as usize {
                let row_off = (y0 + dy) * stride;
                for dx in 0..scale as usize {
                    let off = (row_off + x0 + dx) * 4;
                    data[off..off + 4].copy_from_slice(&fg_pm);
                }
            }
        }
    }
    Ok(pm)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ocr::qr;

    const INK: [u8; 4] = [20, 20, 19, 255];
    const PAPER: [u8; 4] = [250, 249, 245, 255];

    #[test]
    fn roundtrip_ascii_url_and_utf8_cjk_via_rqrr() {
        let url = "https://loupe.local/demo?a=1&b=2";
        let pm_url = generate_qr_pixmap(url, 320, INK, PAPER).expect("应生成 URL 二维码");
        assert_eq!(pm_url.width(), 320);
        assert_eq!(pm_url.height(), 320);
        let decoded_url = qr::decode(&pm_url);
        assert_eq!(decoded_url.len(), 1, "应解码出 1 个 URL 二维码：{decoded_url:?}");
        assert_eq!(decoded_url[0].text, url);
        assert!(decoded_url[0].is_url);

        let zh = "Loupe 离线二维码测试 2026";
        let pm_zh = generate_qr_pixmap(zh, 320, INK, PAPER).expect("应生成中文二维码");
        let decoded_zh = qr::decode(&pm_zh);
        assert_eq!(decoded_zh.len(), 1, "应解码出 1 个中文二维码：{decoded_zh:?}");
        assert_eq!(decoded_zh[0].text, zh);
    }

    #[test]
    fn roundtrip_multi_block_v4_v7_and_v10_16bit_count() {
        // V1（14 字节内）
        let s1 = "Loupe-V1";
        let pm1 = generate_qr_pixmap(s1, 240, INK, PAPER).unwrap();
        assert_eq!(qr::decode(&pm1)[0].text, s1);

        // V4（2 块交织，约 55 字节）
        let s4 = "https://loupe.local/v4/interleave/check?mode=offline&ok=1";
        let pm4 = generate_qr_pixmap(s4, 360, INK, PAPER).unwrap();
        assert_eq!(qr::decode(&pm4)[0].text, s4);

        // V7（4 块交织 + 18 位版本信息，约 115 字节）
        let s7 = "V7-VERSION-INFO-TEST: ".to_string() + &"0123456789".repeat(9);
        assert!(s7.len() > 106 && s7.len() <= 122);
        let pm7 = generate_qr_pixmap(&s7, 460, INK, PAPER).unwrap();
        assert_eq!(qr::decode(&pm7)[0].text, s7);

        // V10（16 位字节计数 + 5 块非等长交织，约 195 字节）
        let s10 = "V10-16BIT-COUNT:".to_string() + &"abcdefghij".repeat(18);
        assert!(s10.len() > 180 && s10.len() <= 213);
        let pm10 = generate_qr_pixmap(&s10, 560, INK, PAPER).unwrap();
        assert_eq!(qr::decode(&pm10)[0].text, s10);
    }

    #[test]
    fn rejects_empty_and_oversized_inputs() {
        assert!(generate_qr_pixmap("", 256, INK, PAPER).is_err());
        let huge = "x".repeat(220);
        assert!(generate_qr_pixmap(&huge, 256, INK, PAPER).is_err());
    }
}
