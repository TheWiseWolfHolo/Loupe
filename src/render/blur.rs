// SPDX-License-Identifier: GPL-3.0-only
//! 区域模糊与纹理打码引擎（扩展）：
//! 高斯盒式模糊、方形/菱形/六边形马赛克、折射毛玻璃，以及周边底色稳健采样（纯 CPU 运算）。

use tiny_skia::Pixmap;

/// 将 `(x, y, w, h)` 安全裁剪到画布有效区间 `(x0, y0, x1, y1)`。
#[inline]
fn clip_xywh(pixmap: &Pixmap, x: i32, y: i32, w: i32, h: i32) -> Option<(i32, i32, i32, i32)> {
    if w < 1 || h < 1 {
        return None;
    }
    let (pw, ph) = (pixmap.width() as i32, pixmap.height() as i32);
    let x0 = x.max(0);
    let y0 = y.max(0);
    let x1 = x.saturating_add(w).min(pw);
    let y1 = y.saturating_add(h).min(ph);
    (x1 > x0 && y1 > y0).then_some((x0, y0, x1, y1))
}

/// 区域盒式模糊：`passes` 次水平+垂直滑动窗口（边缘复制），就地修改像素图指定区域。
/// 区域坐标已在目标坐标系；半径过小或区域越界时安全返回。
pub(super) fn box_blur_region(pixmap: &mut Pixmap, x0: i32, y0: i32, rw: i32, rh: i32, radius: f32, passes: u32) {
    let r = radius.round().max(1.0) as i32;
    if rw < 1 || rh < 1 || r < 1 {
        return;
    }
    let (x0, y0) = (x0.max(0), y0.max(0));
    let (w, h) = (pixmap.width() as i32, pixmap.height() as i32);
    let (x1, y1) = ((x0 + rw).min(w), (y0 + rh).min(h));
    let (rw, rh) = (x1 - x0, y1 - y0);
    if rw < 1 || rh < 1 {
        return;
    }
    let (rw, rh) = (rw as usize, rh as usize);
    let stride = pixmap.width() as usize;

    // 独立区域缓冲：多 pass 之间只在本区域读写，不污染区域外像素
    let mut buf = vec![0u8; rw * rh * 4];
    for row in 0..rh {
        let src = (y0 as usize + row) * stride + x0 as usize;
        buf[row * rw * 4..(row + 1) * rw * 4].copy_from_slice(&pixmap.data()[src * 4..(src + rw) * 4]);
    }
    let mut tmp = vec![0u8; buf.len()];
    for _ in 0..passes {
        box_blur_hv(&mut buf, &mut tmp, rw, rh, r as usize);
    }
    for row in 0..rh {
        let dst = (y0 as usize + row) * stride + x0 as usize;
        pixmap.data_mut()[dst * 4..(dst + rw) * 4].copy_from_slice(&buf[row * rw * 4..(row + 1) * rw * 4]);
    }
}

/// 一次水平 + 垂直盒式模糊：水平结果写入 `out`，垂直结果写回 `buf`。
/// 滑动窗口 O(n)，边缘 clamp 到边界像素（等同于复制延伸）。
fn box_blur_hv(buf: &mut [u8], out: &mut [u8], w: usize, h: usize, r: usize) {
    box_blur_h(buf, out, w, h, r);
    box_blur_v(out, buf, w, h, r);
}

/// 水平滑动窗口模糊：`src` → `dst`（每行独立窗口）。
fn box_blur_h(src: &[u8], dst: &mut [u8], w: usize, h: usize, r: usize) {
    let win = (r * 2 + 1) as u32;
    for y in 0..h {
        let base = y * w;
        for c in 0..4 {
            let mut sum: u32 = 0;
            for x in -(r as i32)..=(r as i32) {
                let px = x.clamp(0, w as i32 - 1) as usize;
                sum += src[(base + px) * 4 + c] as u32;
            }
            for x in 0..w {
                dst[(base + x) * 4 + c] = (sum / win) as u8;
                let rm = (x as i32 - r as i32).clamp(0, w as i32 - 1) as usize;
                let add = (x as i32 + r as i32 + 1).clamp(0, w as i32 - 1) as usize;
                sum += src[(base + add) * 4 + c] as u32;
                sum -= src[(base + rm) * 4 + c] as u32;
            }
        }
    }
}

/// 垂直滑动窗口模糊：`src` → `dst`（每列独立窗口）。
fn box_blur_v(src: &[u8], dst: &mut [u8], w: usize, h: usize, r: usize) {
    let win = (r * 2 + 1) as u32;
    for x in 0..w {
        for c in 0..4 {
            let mut sum: u32 = 0;
            for y in -(r as i32)..=(r as i32) {
                let py = y.clamp(0, h as i32 - 1) as usize;
                sum += src[(py * w + x) * 4 + c] as u32;
            }
            for y in 0..h {
                dst[(y * w + x) * 4 + c] = (sum / win) as u8;
                let rm = (y as i32 - r as i32).clamp(0, h as i32 - 1) as usize;
                let add = (y as i32 + r as i32 + 1).clamp(0, h as i32 - 1) as usize;
                sum += src[(add * w + x) * 4 + c] as u32;
                sum -= src[(rm * w + x) * 4 + c] as u32;
            }
        }
    }
}

/// 区域像素马赛克：按 `block` 边长分块求平均色并回填，纯 CPU 整数运算。
/// 网格原点对齐区域左上角 `(x0, y0)`，保证导出与重绘像素一致。
pub(crate) fn mosaic_region(pixmap: &mut Pixmap, x0: i32, y0: i32, rw: i32, rh: i32, block: f32) {
    let bs = (block.round() as i32).clamp(4, 48);
    if rw < 1 || rh < 1 {
        return;
    }
    let (x0, y0) = (x0.max(0), y0.max(0));
    let (w, h) = (pixmap.width() as i32, pixmap.height() as i32);
    let (x1, y1) = ((x0 + rw).min(w), (y0 + rh).min(h));
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let stride = pixmap.width() as usize;
    let data = pixmap.data_mut();
    let mut by = y0;
    while by < y1 {
        let by_end = (by + bs).min(y1);
        let mut bx = x0;
        while bx < x1 {
            let bx_end = (bx + bs).min(x1);
            let mut sum = [0u32; 4];
            for y in by..by_end {
                let row = y as usize * stride;
                for x in bx..bx_end {
                    let off = (row + x as usize) * 4;
                    for c in 0..4 {
                        sum[c] += data[off + c] as u32;
                    }
                }
            }
            let count = ((bx_end - bx) * (by_end - by)) as u32;
            let avg = sum.map(|value| (value / count) as u8);
            for y in by..by_end {
                let row = y as usize * stride;
                for x in bx..bx_end {
                    let off = (row + x as usize) * 4;
                    data[off..off + 4].copy_from_slice(&avg);
                }
            }
            bx = bx_end;
        }
        by = by_end;
    }
}

/// 45° 菱形晶格马赛克：将局部像素坐标 `(lx, ly)` 旋转到 `(u, v) = (lx + ly, lx - ly)` 晶格，
/// 两遍纯数组平均 RGBA 回填（零 `HashMap` 开销），产生锐利对角晶体切面。
pub(crate) fn diamond_mosaic_region(pixmap: &mut Pixmap, x: i32, y: i32, w: i32, h: i32, cell: f32) {
    let Some((x0, y0, x1, y1)) = clip_xywh(pixmap, x, y, w, h) else {
        return;
    };
    let step = if cell.is_finite() {
        (cell * std::f32::consts::SQRT_2).clamp(4.0, 256.0)
    } else {
        4.0
    };
    let inv_step = 1.0 / step;
    let (rw, rh) = ((x1 - x0) as usize, (y1 - y0) as usize);
    let stride = pixmap.width() as usize;

    let cu_min = 0i32;
    let cu_max = (((rw + rh - 2) as f32) * inv_step).floor() as i32;
    let cv_min = ((-(rh as i32 - 1) as f32) * inv_step).floor() as i32;
    let cv_max = (((rw as i32 - 1) as f32) * inv_step).floor() as i32;
    let cu_span = (cu_max - cu_min + 1).max(1) as usize;
    let cv_span = (cv_max - cv_min + 1).max(1) as usize;
    let cell_count = cu_span.saturating_mul(cv_span);

    // 扁平累积表：[sum_r, sum_g, sum_b, sum_a, count]
    let mut acc = vec![[0u32; 5]; cell_count];
    {
        let data = pixmap.data();
        for ly in 0..rh {
            let row = (y0 as usize + ly) * stride + x0 as usize;
            let ly_i = ly as i32;
            for lx in 0..rw {
                let lx_i = lx as i32;
                let cu = ((lx_i + ly_i) as f32 * inv_step).floor() as i32;
                let cv = ((lx_i - ly_i) as f32 * inv_step).floor() as i32;
                let iu = (cu - cu_min).clamp(0, cu_span as i32 - 1) as usize;
                let iv = (cv - cv_min).clamp(0, cv_span as i32 - 1) as usize;
                let slot = &mut acc[iu * cv_span + iv];
                let off = (row + lx) * 4;
                slot[0] += data[off] as u32;
                slot[1] += data[off + 1] as u32;
                slot[2] += data[off + 2] as u32;
                slot[3] += data[off + 3] as u32;
                slot[4] += 1;
            }
        }
    }

    let avg: Vec<[u8; 4]> = acc
        .iter()
        .map(|s| {
            let cnt = s[4];
            if cnt == 0 {
                [0, 0, 0, 0]
            } else {
                let half = cnt / 2;
                [
                    ((s[0] + half) / cnt) as u8,
                    ((s[1] + half) / cnt) as u8,
                    ((s[2] + half) / cnt) as u8,
                    ((s[3] + half) / cnt) as u8,
                ]
            }
        })
        .collect();

    let data = pixmap.data_mut();
    for ly in 0..rh {
        let row = (y0 as usize + ly) * stride + x0 as usize;
        let ly_i = ly as i32;
        for lx in 0..rw {
            let lx_i = lx as i32;
            let cu = ((lx_i + ly_i) as f32 * inv_step).floor() as i32;
            let cv = ((lx_i - ly_i) as f32 * inv_step).floor() as i32;
            let iu = (cu - cu_min).clamp(0, cu_span as i32 - 1) as usize;
            let iv = (cv - cv_min).clamp(0, cv_span as i32 - 1) as usize;
            let off = (row + lx) * 4;
            data[off..off + 4].copy_from_slice(&avg[iu * cv_span + iv]);
        }
    }
}

/// 尖顶六边形轴坐标取整（立方坐标舍入）。
#[inline]
fn axial_round(qf: f32, rf: f32) -> (i32, i32) {
    let sf = -qf - rf;
    let mut rq = qf.round();
    let mut rr = rf.round();
    let rs = sf.round();
    let dq = (rq - qf).abs();
    let dr = (rr - rf).abs();
    let ds = (rs - sf).abs();
    if dq > dr && dq > ds {
        rq = -rr - rs;
    } else if dr > ds {
        rr = -rq - rs;
    }
    (rq as i32, rr as i32)
}

/// 蜂窝六边形马赛克：尖顶轴向六边形网格 + 立方舍入，两遍扁平数组平均 RGBA 回填。
pub(crate) fn hexagon_mosaic_region(pixmap: &mut Pixmap, x: i32, y: i32, w: i32, h: i32, cell: f32) {
    let Some((x0, y0, x1, y1)) = clip_xywh(pixmap, x, y, w, h) else {
        return;
    };
    let size = if cell.is_finite() {
        (cell * 0.65).clamp(3.0, 128.0)
    } else {
        3.0
    };
    let inv_size = 1.0 / size;
    const SQRT3_OVER_3: f32 = 0.577_350_26;
    const ONE_THIRD: f32 = 1.0 / 3.0;
    const TWO_THIRDS: f32 = 2.0 / 3.0;

    let (rw, rh) = ((x1 - x0) as usize, (y1 - y0) as usize);
    let stride = pixmap.width() as usize;

    let to_qr = |lx: f32, ly: f32| -> (i32, i32) {
        let qf = (SQRT3_OVER_3 * lx - ONE_THIRD * ly) * inv_size;
        let rf = (TWO_THIRDS * ly) * inv_size;
        axial_round(qf, rf)
    };

    // 线性映射的极值必然落在区域四角，四周外扩 2 格留足舍入余量
    let corners = [
        to_qr(0.5, 0.5),
        to_qr(rw as f32 - 0.5, 0.5),
        to_qr(0.5, rh as f32 - 0.5),
        to_qr(rw as f32 - 0.5, rh as f32 - 0.5),
    ];
    let q_min = corners.iter().map(|c| c.0).min().unwrap_or(0) - 2;
    let q_max = corners.iter().map(|c| c.0).max().unwrap_or(0) + 2;
    let r_min = corners.iter().map(|c| c.1).min().unwrap_or(0) - 2;
    let r_max = corners.iter().map(|c| c.1).max().unwrap_or(0) + 2;
    let q_span = (q_max - q_min + 1).max(1) as usize;
    let r_span = (r_max - r_min + 1).max(1) as usize;

    let mut acc = vec![[0u32; 5]; q_span.saturating_mul(r_span)];
    {
        let data = pixmap.data();
        for ly in 0..rh {
            let row = (y0 as usize + ly) * stride + x0 as usize;
            let py = ly as f32 + 0.5;
            let rf = (TWO_THIRDS * py) * inv_size;
            let y_term = ONE_THIRD * py;
            for lx in 0..rw {
                let px = lx as f32 + 0.5;
                let qf = (SQRT3_OVER_3 * px - y_term) * inv_size;
                let (q, r) = axial_round(qf, rf);
                let iq = (q - q_min).clamp(0, q_span as i32 - 1) as usize;
                let ir = (r - r_min).clamp(0, r_span as i32 - 1) as usize;
                let slot = &mut acc[ir * q_span + iq];
                let off = (row + lx) * 4;
                slot[0] += data[off] as u32;
                slot[1] += data[off + 1] as u32;
                slot[2] += data[off + 2] as u32;
                slot[3] += data[off + 3] as u32;
                slot[4] += 1;
            }
        }
    }

    let avg: Vec<[u8; 4]> = acc
        .iter()
        .map(|s| {
            let cnt = s[4];
            if cnt == 0 {
                [0, 0, 0, 0]
            } else {
                let half = cnt / 2;
                [
                    ((s[0] + half) / cnt) as u8,
                    ((s[1] + half) / cnt) as u8,
                    ((s[2] + half) / cnt) as u8,
                    ((s[3] + half) / cnt) as u8,
                ]
            }
        })
        .collect();

    let data = pixmap.data_mut();
    for ly in 0..rh {
        let row = (y0 as usize + ly) * stride + x0 as usize;
        let py = ly as f32 + 0.5;
        let rf = (TWO_THIRDS * py) * inv_size;
        let y_term = ONE_THIRD * py;
        for lx in 0..rw {
            let px = lx as f32 + 0.5;
            let qf = (SQRT3_OVER_3 * px - y_term) * inv_size;
            let (q, r) = axial_round(qf, rf);
            let iq = (q - q_min).clamp(0, q_span as i32 - 1) as usize;
            let ir = (r - r_min).clamp(0, r_span as i32 - 1) as usize;
            let off = (row + lx) * 4;
            data[off..off + 4].copy_from_slice(&avg[ir * q_span + iq]);
        }
    }
}

/// 确定性二维像素整数散列（无条纹伪影，用于毛玻璃折射抖动）。
#[inline]
fn hash2d(x: u32, y: u32) -> u32 {
    let mut h = x.wrapping_mul(0x9E37_79B1) ^ y.wrapping_mul(0x85EB_CA77);
    h ^= h >> 16;
    h = h.wrapping_mul(0x7FEB_352D);
    h ^= h >> 15;
    h = h.wrapping_mul(0x846C_A68B);
    h ^ (h >> 16)
}

/// 折射毛玻璃：先按确定性空间散列从区域快照做晶粒偏移采样，再做 1 遍轻度盒式柔化。
pub(crate) fn frosted_region(pixmap: &mut Pixmap, x: i32, y: i32, w: i32, h: i32, radius: f32) {
    let Some((x0, y0, x1, y1)) = clip_xywh(pixmap, x, y, w, h) else {
        return;
    };
    let radius = if radius.is_finite() { radius } else { 8.0 };
    let jitter = (radius * 0.45).clamp(2.0, 14.0).round() as i32;
    let blur_r = (radius * 0.35).clamp(1.5, 8.0).round().max(1.0) as usize;

    let (rw, rh) = ((x1 - x0) as usize, (y1 - y0) as usize);
    let stride = pixmap.width() as usize;

    // 复制区域快照，避免采样互相污染或越出区域边界
    let mut snap = vec![0u8; rw * rh * 4];
    for row in 0..rh {
        let src = (y0 as usize + row) * stride + x0 as usize;
        snap[row * rw * 4..(row + 1) * rw * 4].copy_from_slice(&pixmap.data()[src * 4..(src + rw) * 4]);
    }

    let mut buf = vec![0u8; snap.len()];
    let span = (jitter * 2 + 1) as u32;
    let max_x = rw as i32 - 1;
    let max_y = rh as i32 - 1;
    for ly in 0..rh {
        let ly_i = ly as i32;
        let dst_row = ly * rw;
        for lx in 0..rw {
            let hval = hash2d(lx as u32, ly as u32);
            let dx = ((hval & 0xFFFF) % span) as i32 - jitter;
            let dy = (((hval >> 16) & 0xFFFF) % span) as i32 - jitter;
            let sx = (lx as i32 + dx).clamp(0, max_x) as usize;
            let sy = (ly_i + dy).clamp(0, max_y) as usize;
            let soff = (sy * rw + sx) * 4;
            let doff = (dst_row + lx) * 4;
            buf[doff..doff + 4].copy_from_slice(&snap[soff..soff + 4]);
        }
    }

    // 复用 snap 作为水平模糊临时缓冲，执行 1 遍柔和盒式滤波
    box_blur_hv(&mut buf, &mut snap, rw, rh, blur_r);

    for row in 0..rh {
        let dst = (y0 as usize + row) * stride + x0 as usize;
        pixmap.data_mut()[dst * 4..(dst + rw) * 4].copy_from_slice(&buf[row * rw * 4..(row + 1) * rw * 4]);
    }
}

/// 读取 `(px, py)` 处的非透明 RGB（若半透明则反预乘），全透明返回 `None`。
#[inline]
fn read_rgb_opaque(data: &[u8], stride: usize, px: i32, py: i32) -> Option<[u8; 3]> {
    let off = (py as usize * stride + px as usize) * 4;
    let a = data[off + 3];
    if a == 0 {
        return None;
    }
    if a == 255 {
        Some([data[off], data[off + 1], data[off + 2]])
    } else {
        let a32 = a as u32;
        Some([
            ((data[off] as u32 * 255 + a32 / 2) / a32).min(255) as u8,
            ((data[off + 1] as u32 * 255 + a32 / 2) / a32).min(255) as u8,
            ((data[off + 2] as u32 * 255 + a32 / 2) / a32).min(255) as u8,
        ])
    }
}

/// 采集 `(x, y, w, h)` 外围 2..4px 环形底色；若贴满四边则回退到区域内边缘像素。
/// 通过量化主色桶（占比 ≥ 1/3）配合分通道中位数抗离群点，避免邻近文字或边框线拉偏底色。
pub(crate) fn sample_border_bg_color(pixmap: &Pixmap, x: i32, y: i32, w: i32, h: i32) -> [u8; 4] {
    let (pw, ph) = (pixmap.width() as i32, pixmap.height() as i32);
    if pw < 1 || ph < 1 {
        return [255, 255, 255, 255];
    }
    let x0 = x.clamp(0, pw);
    let y0 = y.clamp(0, ph);
    let x1 = x.saturating_add(w.max(1)).clamp(0, pw);
    let y1 = y.saturating_add(h.max(1)).clamp(0, ph);

    let data = pixmap.data();
    let stride = pixmap.width() as usize;
    let perimeter = ((x1 - x0).max(1) + (y1 - y0).max(1)) * 2;
    let step = (perimeter / 320).max(1);

    let mut samples: Vec<[u8; 3]> = Vec::with_capacity(512);
    let collect_ring = |samples: &mut Vec<[u8; 3]>, d_min: i32, d_max: i32| {
        let hx0 = (x0 - d_max).max(0);
        let hx1 = (x1 + d_max).min(pw);
        // 上环与下环
        for d in d_min..=d_max {
            let ty = y0 - d;
            if ty >= 0 && ty < ph {
                let mut px = hx0;
                while px < hx1 {
                    if let Some(rgb) = read_rgb_opaque(data, stride, px, ty) {
                        samples.push(rgb);
                    }
                    px += step;
                }
            }
            let by = y1 + d - 1;
            if by >= 0 && by < ph {
                let mut px = hx0;
                while px < hx1 {
                    if let Some(rgb) = read_rgb_opaque(data, stride, px, by) {
                        samples.push(rgb);
                    }
                    px += step;
                }
            }
        }
        // 左环与右环（避开与上下环重复的角段）
        for d in d_min..=d_max {
            let lx = x0 - d;
            if lx >= 0 && lx < pw {
                let mut py = y0;
                while py < y1 {
                    if let Some(rgb) = read_rgb_opaque(data, stride, lx, py) {
                        samples.push(rgb);
                    }
                    py += step;
                }
            }
            let rx = x1 + d - 1;
            if rx >= 0 && rx < pw {
                let mut py = y0;
                while py < y1 {
                    if let Some(rgb) = read_rgb_opaque(data, stride, rx, py) {
                        samples.push(rgb);
                    }
                    py += step;
                }
            }
        }
    };

    // 优先外围 2..=4px 环，跳过紧贴文字边缘的 1px 抗锯齿毛边
    collect_ring(&mut samples, 2, 4);
    if samples.is_empty() {
        collect_ring(&mut samples, 1, 1);
    }
    // 四边都紧贴画布边界时，回退至区域内部最外圈 1..2px 像素
    if samples.is_empty() && x1 > x0 && y1 > y0 {
        let inner_rows = [y0, (y0 + 1).min(y1 - 1), (y1 - 2).max(y0), y1 - 1];
        for &py in &inner_rows {
            let mut px = x0;
            while px < x1 {
                if let Some(rgb) = read_rgb_opaque(data, stride, px, py) {
                    samples.push(rgb);
                }
                px += step;
            }
        }
        let inner_cols = [x0, (x0 + 1).min(x1 - 1), (x1 - 2).max(x0), x1 - 1];
        for &px in &inner_cols {
            let mut py = y0;
            while py < y1 {
                if let Some(rgb) = read_rgb_opaque(data, stride, px, py) {
                    samples.push(rgb);
                }
                py += step;
            }
        }
    }

    if samples.is_empty() {
        return [255, 255, 255, 255];
    }

    // 16x16x16 量化主色桶：若主桶覆盖 ≥ 1/3 样本，则在主桶内求精确分通道中位数
    let mut bins = vec![0u32; 4096];
    let mut best_bin = 0usize;
    let mut best_cnt = 0u32;
    for &[r, g, b] in &samples {
        let idx = (((r >> 4) as usize) << 8) | (((g >> 4) as usize) << 4) | ((b >> 4) as usize);
        bins[idx] += 1;
        if bins[idx] > best_cnt {
            best_cnt = bins[idx];
            best_bin = idx;
        }
    }

    let median_channel = |hist: &[u32; 256], total: u32| -> u8 {
        let target = total / 2;
        let mut acc = 0u32;
        for (v, &c) in hist.iter().enumerate() {
            acc += c;
            if acc > target {
                return v as u8;
            }
        }
        255
    };

    let mut hr = [0u32; 256];
    let mut hg = [0u32; 256];
    let mut hb = [0u32; 256];
    let use_dominant = best_cnt * 3 >= samples.len() as u32;
    let mut count = 0u32;
    for &[r, g, b] in &samples {
        if use_dominant {
            let idx = (((r >> 4) as usize) << 8) | (((g >> 4) as usize) << 4) | ((b >> 4) as usize);
            if idx != best_bin {
                continue;
            }
        }
        hr[r as usize] += 1;
        hg[g as usize] += 1;
        hb[b as usize] += 1;
        count += 1;
    }
    if count == 0 {
        return [255, 255, 255, 255];
    }
    [
        median_channel(&hr, count),
        median_channel(&hg, count),
        median_channel(&hb, count),
        255,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use tiny_skia::Color;

    fn px(pm: &Pixmap, x: u32, y: u32) -> [u8; 4] {
        let off = ((y * pm.width() + x) * 4) as usize;
        [
            pm.data()[off],
            pm.data()[off + 1],
            pm.data()[off + 2],
            pm.data()[off + 3],
        ]
    }

    #[test]
    fn diamond_and_hexagon_clip_safely_and_form_facets() {
        let mut pm = Pixmap::new(64, 64).unwrap();
        for y in 0..64u32 {
            for x in 0..64u32 {
                let off = ((y * 64 + x) * 4) as usize;
                let v = if (x + y) % 16 < 8 { 240u8 } else { 30u8 };
                pm.data_mut()[off..off + 4].copy_from_slice(&[v, (x * 4) as u8, (y * 4) as u8, 255]);
            }
        }
        let mut d = pm.clone();
        diamond_mosaic_region(&mut d, -10, -10, 40, 40, 10.0);
        // 越界裁剪安全且区域外不受影响
        assert_eq!(px(&d, 50, 50), px(&pm, 50, 50));
        // 同一菱形晶格内邻近像素均值一致
        assert_eq!(px(&d, 4, 4), px(&d, 5, 4));

        let mut h = pm.clone();
        hexagon_mosaic_region(&mut h, 8, 8, 48, 48, 12.0);
        assert_eq!(px(&h, 2, 2), px(&pm, 2, 2), "区域外不应改动");
        assert_eq!(px(&h, 20, 20), px(&h, 21, 20), "同一六边形格内颜色应均匀");
    }

    #[test]
    fn frosted_region_is_deterministic_and_bounded() {
        let mut pm = Pixmap::new(64, 64).unwrap();
        pm.fill(Color::from_rgba8(20, 40, 60, 255));
        for y in 24..40 {
            for x in 24..40 {
                let off = (y * 64 + x) * 4;
                pm.data_mut()[off..off + 4].copy_from_slice(&[240, 200, 180, 255]);
            }
        }
        let mut a = pm.clone();
        let mut b = pm.clone();
        frosted_region(&mut a, 12, 12, 40, 40, 12.0);
        frosted_region(&mut b, 12, 12, 40, 40, 12.0);
        assert_eq!(a.data(), b.data(), "毛玻璃折射散列必须完全确定");
        assert_eq!(px(&a, 4, 4), [20, 40, 60, 255], "区域外应原封不动");
        let mid = px(&a, 24, 24);
        assert!(mid[0] > 20 && mid[0] < 240, "边缘经散射与轻度模糊应柔和过渡：{mid:?}");
    }

    #[test]
    fn sample_border_bg_ignores_border_outliers_and_handles_full_canvas() {
        // 暖米白底 + 中间黑字 + 外圈掺少量暗色噪点线
        let mut pm = Pixmap::new(80, 60).unwrap();
        pm.fill(Color::from_rgba8(250, 249, 245, 255));
        // 中间黑条
        for y in 20..40 {
            for x in 20..60 {
                let off = (y * 80 + x) * 4;
                pm.data_mut()[off..off + 4].copy_from_slice(&[20, 20, 19, 255]);
            }
        }
        // 外圈上方混入一小段红色边框干扰
        for x in 20..28 {
            let off = (17 * 80 + x) * 4;
            pm.data_mut()[off..off + 4].copy_from_slice(&[217, 60, 50, 255]);
        }
        assert_eq!(sample_border_bg_color(&pm, 20, 20, 40, 20), [250, 249, 245, 255]);

        // 贴满画布四边时回退到内部边缘像素
        let mut full = Pixmap::new(32, 32).unwrap();
        full.fill(Color::from_rgba8(240, 242, 245, 255));
        assert_eq!(sample_border_bg_color(&full, 0, 0, 32, 32), [240, 242, 245, 255]);
    }
}
