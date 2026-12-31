// SPDX-License-Identifier: GPL-3.0-only
//! 纯 Rust 离线聊天头像与人脸区域检测（零外部依赖、全 CPU 毫秒级运行）。
//!
//! 两路互补检测器：
//! 1. 聊天头像检测（`PrivacyKind::Avatar`）：扫描 OCR 文本行左右走廊与经典左/右头像纵列，
//!    定位四周底色均匀、内部色彩丰富且非双色/单色图标的紧凑方/圆形图像岛（24–92px）。
//! 2. 人脸检测（`PrivacyKind::Face`）：下采样至最大边 480px，联合 YCbCr + RGB/HSV 自然肤色约束、
//!    形态学开闭运算与四连通标记，再施加内切椭圆亮度方差与眼眉暗带验证，排除纯色 UI 卡片误报。

use tiny_skia::Pixmap;

use super::OcrDocument;
use super::privacy::{PrivacyHit, PrivacyKind};

const MAX_FACE_SIDE: u32 = 480;

/// 联合检测聊天头像与人脸，返回去重后的局部像素坐标命中列表。
pub fn detect_avatars_and_faces(pixmap: &Pixmap, doc: &OcrDocument) -> Vec<PrivacyHit> {
    if pixmap.width() < 24 || pixmap.height() < 24 {
        return Vec::new();
    }
    let avatars = detect_avatars(pixmap, doc);
    let faces = detect_faces(pixmap);

    let mut out = avatars;
    for face in faces {
        let dup = out.iter().any(|existing| {
            rect_iou(existing.rect, face.rect) > 0.40 || rect_containment(face.rect, existing.rect) > 0.75
        });
        if !dup {
            out.push(face);
        }
    }
    out
}

/// 读取 `(x, y)` 处 RGB（straight RGBA；半透明像素按白底合成，绝不除以 alpha 过曝）。
#[inline]
fn sample_rgb(data: &[u8], stride: usize, x: usize, y: usize) -> [u8; 3] {
    let off = (y * stride + x) * 4;
    let a = data[off + 3];
    if a == 255 {
        [data[off], data[off + 1], data[off + 2]]
    } else if a == 0 {
        [255, 255, 255]
    } else {
        let a32 = a as u32;
        let inv = 255 - a32;
        [
            ((data[off] as u32 * a32 + 255 * inv) / 255) as u8,
            ((data[off + 1] as u32 * a32 + 255 * inv) / 255) as u8,
            ((data[off + 2] as u32 * a32 + 255 * inv) / 255) as u8,
        ]
    }
}

#[inline]
fn rgb_luma(rgb: [u8; 3]) -> f32 {
    0.299 * rgb[0] as f32 + 0.587 * rgb[1] as f32 + 0.114 * rgb[2] as f32
}

#[inline]
fn rgb_l1(a: [u8; 3], b: [u8; 3]) -> i32 {
    (a[0] as i32 - b[0] as i32).abs() + (a[1] as i32 - b[1] as i32).abs() + (a[2] as i32 - b[2] as i32).abs()
}

// ---------------------------------------------------------------------------
// 1. 聊天头像检测（OCR 文本左右走廊 + 左/右经典纵列）
// ---------------------------------------------------------------------------

fn detect_avatars(pixmap: &Pixmap, doc: &OcrDocument) -> Vec<PrivacyHit> {
    let (w, h) = (pixmap.width() as i32, pixmap.height() as i32);
    let mut corridors: Vec<(i32, i32, i32, i32)> = Vec::new();

    let push_corridor = |list: &mut Vec<(i32, i32, i32, i32)>, raw: (i32, i32, i32, i32)| {
        let c = (raw.0.max(0), raw.1.max(0), raw.2.min(w), raw.3.min(h));
        if c.2 - c.0 < 24 || c.3 - c.1 < 24 {
            return;
        }
        // 跳过与已有走廊高度重叠的重复条带
        let cf = (c.0 as f32, c.1 as f32, c.2 as f32, c.3 as f32);
        if list
            .iter()
            .any(|&e| rect_containment(cf, (e.0 as f32, e.1 as f32, e.2 as f32, e.3 as f32)) > 0.75)
        {
            return;
        }
        list.push(c);
    };

    // 1a) 围绕每条 OCR 文本行的左/右走廊（扩展覆盖常见气泡内边距与单行姓名高度）
    for line in &doc.lines {
        if line.text.trim().is_empty() {
            continue;
        }
        let [lx0, ly0, lx1, ly1] = line.bbox;
        let cy0 = (ly0.floor() as i32) - 24;
        let cy1 = (ly1.ceil() as i32 + 48).max(ly0.floor() as i32 + 104);
        push_corridor(
            &mut corridors,
            (lx0.floor() as i32 - 112, cy0, lx0.floor() as i32 - 2, cy1),
        );
        push_corridor(
            &mut corridors,
            (lx1.ceil() as i32 + 2, cy0, lx1.ceil() as i32 + 112, cy1),
        );
        if corridors.len() >= 64 {
            break;
        }
    }

    // 1b) 经典左/右头像纵列（WeChat / QQ / Slack / Discord / Telegram）
    let strip_w = w.min(128);
    if strip_w >= 32 {
        push_corridor(&mut corridors, (0, 0, strip_w, h));
        if w >= 200 {
            push_corridor(&mut corridors, (w - strip_w, 0, w, h));
        }
    }

    let mut raw_hits: Vec<(PrivacyHit, f32)> = Vec::new();
    for corridor in corridors {
        scan_avatar_corridor(pixmap, corridor, &mut raw_hits);
    }

    // 按置信度降序做 IoU > 0.35 去重
    raw_hits.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut kept: Vec<PrivacyHit> = Vec::new();
    for (hit, _) in raw_hits {
        if !kept
            .iter()
            .any(|k| rect_iou(k.rect, hit.rect) > 0.35 || rect_containment(hit.rect, k.rect) > 0.75)
        {
            kept.push(hit);
        }
    }
    kept
}

/// 在单个走廊内以 2px 网格提取相对局部底色的连通图像岛，并按严格视觉特征筛出头像。
fn scan_avatar_corridor(pixmap: &Pixmap, corridor: (i32, i32, i32, i32), out: &mut Vec<(PrivacyHit, f32)>) {
    let (cx0, cy0, cx1, cy1) = corridor;
    let cw = (cx1 - cx0) as usize;
    let ch = (cy1 - cy0) as usize;
    let gw = cw / 2;
    let gh = ch / 2;
    if gw < 10 || gh < 10 {
        return;
    }

    let data = pixmap.data();
    let stride = pixmap.width() as usize;

    // 1) 在低梯度平坦像素中统计 16×16×16 主色，稳健估计走廊聊天画布底色
    let mut grid = vec![[0u8; 3]; gw * gh];
    for gy in 0..gh {
        let py = cy0 as usize + gy * 2;
        for gx in 0..gw {
            let px = cx0 as usize + gx * 2;
            grid[gy * gw + gx] = sample_rgb(data, stride, px, py);
        }
    }

    let mut bins = vec![0u32; 4096];
    let mut bin_sum = vec![[0u32; 4]; 4096];
    let mut flat_total = 0u32;
    for gy in 0..gh {
        for gx in 0..gw {
            let c = grid[gy * gw + gx];
            let right = if gx + 1 < gw { grid[gy * gw + gx + 1] } else { c };
            let down = if gy + 1 < gh { grid[(gy + 1) * gw + gx] } else { c };
            if rgb_l1(c, right) + rgb_l1(c, down) <= 14 {
                let idx = (((c[0] >> 4) as usize) << 8) | (((c[1] >> 4) as usize) << 4) | ((c[2] >> 4) as usize);
                bins[idx] += 1;
                bin_sum[idx][0] += c[0] as u32;
                bin_sum[idx][1] += c[1] as u32;
                bin_sum[idx][2] += c[2] as u32;
                bin_sum[idx][3] += 1;
                flat_total += 1;
            }
        }
    }
    // 若走廊里平坦像素太少（例如整张照片背景），不在此产生头像误报
    if flat_total * 5 < (gw * gh) as u32 {
        return;
    }
    let (best_idx, &best_cnt) = bins.iter().enumerate().max_by_key(|&(_, c)| c).unwrap();
    if best_cnt == 0 {
        return;
    }
    let s = bin_sum[best_idx];
    let bg = [(s[0] / s[3]) as u8, (s[1] / s[3]) as u8, (s[2] / s[3]) as u8];

    // 2) 构建前景二值图（相对底色偏离 > 22 或高局部梯度）+ 1 格闭运算弥合头像内部浅色块
    let mut fg = vec![0u8; gw * gh];
    for gy in 0..gh {
        for gx in 0..gw {
            let c = grid[gy * gw + gx];
            let right = if gx + 1 < gw { grid[gy * gw + gx + 1] } else { c };
            let down = if gy + 1 < gh { grid[(gy + 1) * gw + gx] } else { c };
            if rgb_l1(c, bg) > 22 || rgb_l1(c, right) > 26 || rgb_l1(c, down) > 26 {
                fg[gy * gw + gx] = 1;
            }
        }
    }
    let closed = morph_erode_3x3(&morph_dilate_3x3(&fg, gw, gh), gw, gh);

    // 3) 四连通区域提取
    let mut visited = vec![false; gw * gh];
    let mut stack: Vec<(usize, usize)> = Vec::with_capacity(256);
    let img_w = pixmap.width() as i32;
    let img_h = pixmap.height() as i32;

    for sy in 0..gh {
        for sx in 0..gw {
            let idx = sy * gw + sx;
            if closed[idx] == 0 || visited[idx] {
                continue;
            }
            visited[idx] = true;
            stack.clear();
            stack.push((sx, sy));
            let (mut min_x, mut min_y, mut max_x, mut max_y) = (sx, sy, sx, sy);
            let mut area = 0usize;

            while let Some((x, y)) = stack.pop() {
                area += 1;
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
                if x > 0 {
                    let ni = y * gw + (x - 1);
                    if closed[ni] != 0 && !visited[ni] {
                        visited[ni] = true;
                        stack.push((x - 1, y));
                    }
                }
                if x + 1 < gw {
                    let ni = y * gw + (x + 1);
                    if closed[ni] != 0 && !visited[ni] {
                        visited[ni] = true;
                        stack.push((x + 1, y));
                    }
                }
                if y > 0 {
                    let ni = (y - 1) * gw + x;
                    if closed[ni] != 0 && !visited[ni] {
                        visited[ni] = true;
                        stack.push((x, y - 1));
                    }
                }
                if y + 1 < gh {
                    let ni = (y + 1) * gw + x;
                    if closed[ni] != 0 && !visited[ni] {
                        visited[ni] = true;
                        stack.push((x, y + 1));
                    }
                }
            }

            let comp_w = max_x - min_x + 1;
            let comp_h = max_y - min_y + 1;
            let fill = area as f32 / (comp_w * comp_h) as f32;
            if fill < 0.45 {
                continue;
            }

            let bx0 = cx0 + (min_x as i32) * 2;
            let by0 = cy0 + (min_y as i32) * 2;
            let bx1 = (cx0 + ((max_x + 1) as i32) * 2).min(img_w);
            let by1 = (cy0 + ((max_y + 1) as i32) * 2).min(img_h);
            let bw = bx1 - bx0;
            let bh = by1 - by0;
            if !(24..=92).contains(&bw) || !(24..=92).contains(&bh) {
                continue;
            }
            let aspect = bw as f32 / bh as f32;
            if !(0.78..=1.28).contains(&aspect) {
                continue;
            }
            // 若紧贴非图像边缘的走廊截断线且线外仍非底色，说明是大图被走廊切出一角，丢弃
            if touches_truncated_corridor_edge(pixmap, (bx0, by0, bx1, by1), corridor, bg) {
                continue;
            }
            if let Some(score) = verify_avatar_candidate(pixmap, bx0, by0, bx1, by1) {
                out.push((
                    PrivacyHit {
                        rect: (bx0 as f32, by0 as f32, bx1 as f32, by1 as f32),
                        kind: PrivacyKind::Avatar,
                    },
                    score,
                ));
            }
        }
    }
}

fn touches_truncated_corridor_edge(
    pixmap: &Pixmap,
    bbox: (i32, i32, i32, i32),
    corridor: (i32, i32, i32, i32),
    bg: [u8; 3],
) -> bool {
    let (bx0, by0, bx1, by1) = bbox;
    let (cx0, cy0, cx1, cy1) = corridor;
    let (pw, ph) = (pixmap.width() as i32, pixmap.height() as i32);
    let data = pixmap.data();
    let stride = pixmap.width() as usize;
    let my = ((by0 + by1) / 2).clamp(0, ph - 1) as usize;
    let mx = ((bx0 + bx1) / 2).clamp(0, pw - 1) as usize;

    if bx0 <= cx0 + 2 && cx0 > 2 {
        let px = (cx0 - 3).max(0) as usize;
        if rgb_l1(sample_rgb(data, stride, px, my), bg) > 24 {
            return true;
        }
    }
    if bx1 >= cx1 - 2 && cx1 + 2 < pw {
        let px = (cx1 + 2).min(pw - 1) as usize;
        if rgb_l1(sample_rgb(data, stride, px, my), bg) > 24 {
            return true;
        }
    }
    if by0 <= cy0 + 2 && cy0 > 2 {
        let py = (cy0 - 3).max(0) as usize;
        if rgb_l1(sample_rgb(data, stride, mx, py), bg) > 24 {
            return true;
        }
    }
    if by1 >= cy1 - 2 && cy1 + 2 < ph {
        let py = (cy1 + 2).min(ph - 1) as usize;
        if rgb_l1(sample_rgb(data, stride, mx, py), bg) > 24 {
            return true;
        }
    }
    false
}

/// 校验头像候选区：
/// - 外围 2..=3px 环底色均匀（`border_stddev < 22.0`）；
/// - 内部色彩丰富（`interior_stddev > 24.0` 且 16×16×16 量化有效色桶 `>= 8`）；
/// - 排除单色/双色抗锯齿 UI 图标、纯色徽章与纯文字块。
fn verify_avatar_candidate(pixmap: &Pixmap, x0: i32, y0: i32, x1: i32, y1: i32) -> Option<f32> {
    let (pw, ph) = (pixmap.width() as i32, pixmap.height() as i32);
    let data = pixmap.data();
    let stride = pixmap.width() as usize;

    // 1) 外围 2..=3px 环均匀度
    let mut ring_sum = [0.0f64; 3];
    let mut ring_sq = [0.0f64; 3];
    let mut ring_n = 0u32;
    let mut push_ring = |px: i32, py: i32| {
        if px >= 0 && px < pw && py >= 0 && py < ph {
            let c = sample_rgb(data, stride, px as usize, py as usize);
            for k in 0..3 {
                let v = c[k] as f64;
                ring_sum[k] += v;
                ring_sq[k] += v * v;
            }
            ring_n += 1;
        }
    };
    for d in 2..=3 {
        for px in (x0 - d)..=(x1 + d - 1) {
            push_ring(px, y0 - d);
            push_ring(px, y1 + d - 1);
        }
        for py in y0..y1 {
            push_ring(x0 - d, py);
            push_ring(x1 + d - 1, py);
        }
    }
    if ring_n < 16 {
        return None;
    }
    let rn = ring_n as f64;
    let border_var = (0..3)
        .map(|k| {
            let mean = ring_sum[k] / rn;
            (ring_sq[k] / rn - mean * mean).max(0.0)
        })
        .sum::<f64>()
        / 3.0;
    let border_stddev = border_var.sqrt() as f32;
    if border_stddev >= 22.0 {
        return None;
    }

    // 2) 内部像素统计（内缩 2px，过滤外圈抗锯齿边缘）
    let ix0 = (x0 + 2).min(x1 - 1);
    let iy0 = (y0 + 2).min(y1 - 1);
    let ix1 = (x1 - 2).max(ix0 + 1);
    let iy1 = (y1 - 2).max(iy0 + 1);
    let mut sum = [0.0f64; 3];
    let mut sq = [0.0f64; 3];
    let mut bins = vec![0u16; 4096];
    let mut samples: Vec<[u8; 3]> = Vec::with_capacity(((ix1 - ix0) * (iy1 - iy0)) as usize);

    for py in iy0..iy1 {
        for px in ix0..ix1 {
            let c = sample_rgb(data, stride, px as usize, py as usize);
            samples.push(c);
            for k in 0..3 {
                let v = c[k] as f64;
                sum[k] += v;
                sq[k] += v * v;
            }
            let idx = (((c[0] >> 4) as usize) << 8) | (((c[1] >> 4) as usize) << 4) | ((c[2] >> 4) as usize);
            bins[idx] = bins[idx].saturating_add(1);
        }
    }
    let n = samples.len();
    if n < 64 {
        return None;
    }
    let nf = n as f64;
    let rgb_var = (0..3)
        .map(|k| {
            let mean = sum[k] / nf;
            (sq[k] / nf - mean * mean).max(0.0)
        })
        .sum::<f64>()
        / 3.0;
    let interior_stddev = rgb_var.sqrt() as f32;
    if interior_stddev <= 24.0 {
        return None;
    }

    let color_variety = bins.iter().filter(|&&c| c >= 2).count();
    if color_variety < 8 {
        return None;
    }

    // 3) 拒绝双色/单色抗锯齿 UI 图标（如白底黑图标、米白底陶土图标）：
    //    取第一主色 A 与距 A 最远的显著色 B，若像素高度集中在 A/B 两端或全落在 A-B 连线上则丢弃。
    let mut top_a = (0usize, 0u16);
    for (idx, &cnt) in bins.iter().enumerate() {
        if cnt > top_a.1 {
            top_a = (idx, cnt);
        }
    }
    let bin_center = |idx: usize| -> [f32; 3] {
        [
            (((idx >> 8) & 0xF) * 16 + 8) as f32,
            (((idx >> 4) & 0xF) * 16 + 8) as f32,
            ((idx & 0xF) * 16 + 8) as f32,
        ]
    };
    let ca = bin_center(top_a.0);
    let mut far_b = top_a.0;
    let mut far_dist = -1.0f32;
    for (idx, &cnt) in bins.iter().enumerate() {
        if cnt < 2 {
            continue;
        }
        let cb = bin_center(idx);
        let d2 = (cb[0] - ca[0]).powi(2) + (cb[1] - ca[1]).powi(2) + (cb[2] - ca[2]).powi(2);
        if d2 > far_dist {
            far_dist = d2;
            far_b = idx;
        }
    }
    let cb = bin_center(far_b);
    let ab = [cb[0] - ca[0], cb[1] - ca[1], cb[2] - ca[2]];
    let ab_len2 = ab[0] * ab[0] + ab[1] * ab[1] + ab[2] * ab[2];

    let mut near_ab_endpoints = 0usize;
    let mut off_line = 0usize;
    for &[r, g, b] in &samples {
        let p = [r as f32, g as f32, b as f32];
        let da = (p[0] - ca[0]).abs() + (p[1] - ca[1]).abs() + (p[2] - ca[2]).abs();
        let db = (p[0] - cb[0]).abs() + (p[1] - cb[1]).abs() + (p[2] - cb[2]).abs();
        if da <= 36.0 || db <= 36.0 {
            near_ab_endpoints += 1;
        }
        if ab_len2 > 1.0 {
            let ap = [p[0] - ca[0], p[1] - ca[1], p[2] - ca[2]];
            let t = ((ap[0] * ab[0] + ap[1] * ab[1] + ap[2] * ab[2]) / ab_len2).clamp(0.0, 1.0);
            let rx = ap[0] - ab[0] * t;
            let ry = ap[1] - ab[1] * t;
            let rz = ap[2] - ab[2] * t;
            if rx * rx + ry * ry + rz * rz > 18.0 * 18.0 {
                off_line += 1;
            }
        }
    }
    let top2_ratio = near_ab_endpoints as f32 / n as f32;
    let off_line_ratio = off_line as f32 / n as f32;
    // 双色图标/纯色徽章两端覆盖极高且无离轴第三色
    if top2_ratio >= 0.84 {
        return None;
    }
    if top2_ratio >= 0.62 && off_line_ratio < 0.05 {
        return None;
    }

    let aspect_bonus = 1.0 - ((x1 - x0) as f32 / (y1 - y0) as f32 - 1.0).abs();
    let score = (color_variety as f32) + interior_stddev * 0.5 + aspect_bonus * 10.0 - border_stddev * 0.5;
    Some(score)
}

// ---------------------------------------------------------------------------
// 2. 人脸检测（480px 下采样 + 肤色掩码 + 形态学 + 内切椭圆纹理与眼眉暗带验证）
// ---------------------------------------------------------------------------

#[inline]
fn is_skin_pixel(rgb: [u8; 3]) -> bool {
    let (r, g, b) = (rgb[0], rgb[1], rgb[2]);
    if r <= 95 || g <= 40 || b <= 20 || r <= g || r <= b || (r as i32 - g as i32) <= 15 {
        return false;
    }
    let max_c = r.max(g).max(b);
    let min_c = r.min(g).min(b);
    if max_c - min_c <= 15 {
        return false;
    }
    let sat = (max_c - min_c) as f32 / max_c as f32;
    if !(0.10..=0.75).contains(&sat) {
        return false;
    }
    let (rf, gf, bf) = (r as f32, g as f32, b as f32);
    let y = 0.299 * rf + 0.587 * gf + 0.114 * bf;
    let cb = 128.0 - 0.168_736 * rf - 0.331_264 * gf + 0.5 * bf;
    let cr = 128.0 + 0.5 * rf - 0.418_688 * gf - 0.081_312 * bf;
    y > 55.0 && (77.0..=127.0).contains(&cb) && (133.0..=173.0).contains(&cr)
}

fn detect_faces(pixmap: &Pixmap) -> Vec<PrivacyHit> {
    let (w, h) = (pixmap.width(), pixmap.height());
    let max_side = w.max(h);
    let scale = if max_side > MAX_FACE_SIDE {
        MAX_FACE_SIDE as f32 / max_side as f32
    } else {
        1.0
    };
    let dw = ((w as f32 * scale).round() as usize).max(1);
    let dh = ((h as f32 * scale).round() as usize).max(1);
    if dw < 8 || dh < 8 {
        return Vec::new();
    }

    let data = pixmap.data();
    let stride = w as usize;
    let mut mask = vec![0u8; dw * dh];

    if scale >= 0.999 {
        for y in 0..dh {
            for x in 0..dw {
                if is_skin_pixel(sample_rgb(data, stride, x, y)) {
                    mask[y * dw + x] = 1;
                }
            }
        }
    } else {
        let inv = 1.0 / scale;
        for dy in 0..dh {
            let sy = ((dy as f32 + 0.5) * inv).min((h - 1) as f32) as usize;
            for dx in 0..dw {
                let sx = ((dx as f32 + 0.5) * inv).min((w - 1) as f32) as usize;
                if is_skin_pixel(sample_rgb(data, stride, sx, sy)) {
                    mask[dy * dw + dx] = 1;
                }
            }
        }
    }

    // 形态学开运算去细碎噪点，再做两步闭运算填补眼眶/嘴唇孔洞
    let opened = morph_dilate_3x3(&morph_erode_3x3(&mask, dw, dh), dw, dh);
    let d1 = morph_dilate_3x3(&opened, dw, dh);
    let d2 = morph_dilate_3x3(&d1, dw, dh);
    let e1 = morph_erode_3x3(&d2, dw, dh);
    let cleaned = morph_erode_3x3(&e1, dw, dh);

    // 四连通组件标记
    let mut visited = vec![false; dw * dh];
    let mut stack: Vec<(usize, usize)> = Vec::with_capacity(512);
    let mut candidates: Vec<(PrivacyHit, f32)> = Vec::new();
    let inv_scale = 1.0 / scale;

    for sy in 0..dh {
        for sx in 0..dw {
            let idx = sy * dw + sx;
            if cleaned[idx] == 0 || visited[idx] {
                continue;
            }
            visited[idx] = true;
            stack.clear();
            stack.push((sx, sy));
            let (mut min_x, mut min_y, mut max_x, mut max_y) = (sx, sy, sx, sy);
            let mut area = 0usize;

            while let Some((x, y)) = stack.pop() {
                area += 1;
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
                if x > 0 {
                    let ni = y * dw + (x - 1);
                    if cleaned[ni] != 0 && !visited[ni] {
                        visited[ni] = true;
                        stack.push((x - 1, y));
                    }
                }
                if x + 1 < dw {
                    let ni = y * dw + (x + 1);
                    if cleaned[ni] != 0 && !visited[ni] {
                        visited[ni] = true;
                        stack.push((x + 1, y));
                    }
                }
                if y > 0 {
                    let ni = (y - 1) * dw + x;
                    if cleaned[ni] != 0 && !visited[ni] {
                        visited[ni] = true;
                        stack.push((x, y - 1));
                    }
                }
                if y + 1 < dh {
                    let ni = (y + 1) * dw + x;
                    if cleaned[ni] != 0 && !visited[ni] {
                        visited[ni] = true;
                        stack.push((x, y + 1));
                    }
                }
            }

            let cw = max_x - min_x + 1;
            let ch = max_y - min_y + 1;
            let fill = area as f32 / (cw * ch) as f32;
            if !(0.38..=0.90).contains(&fill) {
                continue;
            }

            let ox0 = (min_x as f32 * inv_scale).floor().max(0.0);
            let oy0 = (min_y as f32 * inv_scale).floor().max(0.0);
            let ox1 = ((max_x + 1) as f32 * inv_scale).ceil().min(w as f32);
            let oy1 = ((max_y + 1) as f32 * inv_scale).ceil().min(h as f32);
            let ow = ox1 - ox0;
            let oh = oy1 - oy0;
            if ow < 28.0 || oh < 28.0 {
                continue;
            }
            let aspect = ow / oh;
            if !(0.58..=1.45).contains(&aspect) {
                continue;
            }

            if let Some(score) = verify_face_candidate(pixmap, ox0 as i32, oy0 as i32, ox1 as i32, oy1 as i32) {
                candidates.push((
                    PrivacyHit {
                        rect: (ox0, oy0, ox1, oy1),
                        kind: PrivacyKind::Face,
                    },
                    score,
                ));
            }
        }
    }

    candidates.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut kept: Vec<PrivacyHit> = Vec::new();
    for (hit, _) in candidates {
        if !kept.iter().any(|k| rect_iou(k.rect, hit.rect) > 0.40) {
            kept.push(hit);
        }
    }
    kept
}

/// 校验人脸候选区（防 UI 误报核心屏障）：
/// 1. 内切椭圆内部亮度标准差 `>= 14.0`（排除平涂陶土/米黄卡片与纯色圆斑）；
/// 2. 上中段 `y ∈ [0.22..0.52]` 存在相对脸颊明显更暗的眼眉水平特征带（`cheek_luma - eye_min_luma >= 12.0`），
///    且眼眉行本身具备水平亮暗起伏（`eye_row_stddev >= 10.0`，排除垂直渐变卡片）。
fn verify_face_candidate(pixmap: &Pixmap, x0: i32, y0: i32, x1: i32, y1: i32) -> Option<f32> {
    let ow = (x1 - x0) as f32;
    let oh = (y1 - y0) as f32;
    if ow < 28.0 || oh < 28.0 {
        return None;
    }
    let data = pixmap.data();
    let stride = pixmap.width() as usize;
    let step = ((ow.min(oh) / 48.0).floor() as i32).max(1);

    // 1) 内切椭圆（半径 0.82）内亮度标准差：避开矩形四角背景干扰
    let cx = (x0 + x1) as f32 * 0.5;
    let cy = (y0 + y1) as f32 * 0.5;
    let rx = ow * 0.5;
    let ry = oh * 0.5;
    let mut l_sum = 0.0f64;
    let mut l_sq = 0.0f64;
    let mut l_cnt = 0u32;

    let mut py = y0;
    while py < y1 {
        let ny = (py as f32 + 0.5 - cy) / ry;
        let ny2 = ny * ny;
        let mut px = x0;
        while px < x1 {
            let nx = (px as f32 + 0.5 - cx) / rx;
            if nx * nx + ny2 <= 0.82 * 0.82 {
                let l = rgb_luma(sample_rgb(data, stride, px as usize, py as usize)) as f64;
                l_sum += l;
                l_sq += l * l;
                l_cnt += 1;
            }
            px += step;
        }
        py += step;
    }
    if l_cnt < 32 {
        return None;
    }
    let l_mean = l_sum / l_cnt as f64;
    let luma_stddev = (l_sq / l_cnt as f64 - l_mean * l_mean).max(0.0).sqrt() as f32;
    if luma_stddev < 14.0 {
        return None;
    }

    // 2) 额头与脸颊参考亮度 vs 上中段眼眉特征暗带
    let band_x0 = (x0 + (ow * 0.18).round() as i32).clamp(x0, x1 - 1);
    let band_x1 = (x0 + (ow * 0.82).round() as i32).clamp(band_x0 + 1, x1);

    let mean_box_luma = |ry0: f32, ry1: f32| -> Option<f32> {
        let sy0 = (y0 + (oh * ry0).round() as i32).clamp(y0, y1 - 1);
        let sy1 = (y0 + (oh * ry1).round() as i32).clamp(sy0 + 1, y1);
        let (mut s, mut c) = (0.0f64, 0u32);
        let mut y = sy0;
        while y < sy1 {
            let mut x = band_x0;
            while x < band_x1 {
                s += rgb_luma(sample_rgb(data, stride, x as usize, y as usize)) as f64;
                c += 1;
                x += step;
            }
            y += step;
        }
        if c > 0 { Some((s / c as f64) as f32) } else { None }
    };

    let cheek_luma = mean_box_luma(0.50, 0.70)?;
    let forehead_luma = mean_box_luma(0.08, 0.22).unwrap_or(cheek_luma);
    let ref_luma = cheek_luma.max(forehead_luma * 0.5 + cheek_luma * 0.5);

    let eye_y0 = (y0 + (oh * 0.22).round() as i32).clamp(y0, y1 - 1);
    let eye_y1 = (y0 + (oh * 0.52).round() as i32).clamp(eye_y0 + 1, y1);
    let mut eye_min_luma = f32::INFINITY;
    let mut best_eye_row_std = 0.0f32;
    let mut y = eye_y0;
    while y < eye_y1 {
        let (mut rs, mut rsq, mut rc) = (0.0f64, 0.0f64, 0u32);
        let mut x = band_x0;
        while x < band_x1 {
            let l = rgb_luma(sample_rgb(data, stride, x as usize, y as usize)) as f64;
            rs += l;
            rsq += l * l;
            rc += 1;
            x += step;
        }
        if rc > 0 {
            let mean = rs / rc as f64;
            let std = (rsq / rc as f64 - mean * mean).max(0.0).sqrt() as f32;
            if (mean as f32) < eye_min_luma {
                eye_min_luma = mean as f32;
                best_eye_row_std = std;
            }
        }
        y += step;
    }

    let contrast = ref_luma - eye_min_luma;
    if contrast < 12.0 || best_eye_row_std < 10.0 {
        return None;
    }
    Some(luma_stddev + contrast)
}

// ---------------------------------------------------------------------------
// 形态学与几何工具
// ---------------------------------------------------------------------------

fn morph_erode_3x3(src: &[u8], w: usize, h: usize) -> Vec<u8> {
    let mut dst = vec![0u8; w * h];
    if w < 3 || h < 3 {
        return dst;
    }
    for y in 1..h - 1 {
        let row = y * w;
        for x in 1..w - 1 {
            if src[row - w + x - 1] != 0
                && src[row - w + x] != 0
                && src[row - w + x + 1] != 0
                && src[row + x - 1] != 0
                && src[row + x] != 0
                && src[row + x + 1] != 0
                && src[row + w + x - 1] != 0
                && src[row + w + x] != 0
                && src[row + w + x + 1] != 0
            {
                dst[row + x] = 1;
            }
        }
    }
    dst
}

fn morph_dilate_3x3(src: &[u8], w: usize, h: usize) -> Vec<u8> {
    let mut dst = vec![0u8; w * h];
    for y in 0..h {
        let y0 = y.saturating_sub(1);
        let y1 = (y + 1).min(h - 1);
        for x in 0..w {
            if src[y * w + x] == 0 {
                continue;
            }
            let x0 = x.saturating_sub(1);
            let x1 = (x + 1).min(w - 1);
            for ny in y0..=y1 {
                let row = ny * w;
                for nx in x0..=x1 {
                    dst[row + nx] = 1;
                }
            }
        }
    }
    dst
}

fn rect_iou(a: (f32, f32, f32, f32), b: (f32, f32, f32, f32)) -> f32 {
    let ix0 = a.0.max(b.0);
    let iy0 = a.1.max(b.1);
    let ix1 = a.2.min(b.2);
    let iy1 = a.3.min(b.3);
    let inter = (ix1 - ix0).max(0.0) * (iy1 - iy0).max(0.0);
    if inter <= 0.0 {
        return 0.0;
    }
    let area_a = (a.2 - a.0).max(0.0) * (a.3 - a.1).max(0.0);
    let area_b = (b.2 - b.0).max(0.0) * (b.3 - b.1).max(0.0);
    let union = area_a + area_b - inter;
    if union <= 0.0 { 0.0 } else { inter / union }
}

/// 矩形 `inner` 落在 `outer` 内的面积占比。
fn rect_containment(inner: (f32, f32, f32, f32), outer: (f32, f32, f32, f32)) -> f32 {
    let ix0 = inner.0.max(outer.0);
    let iy0 = inner.1.max(outer.1);
    let ix1 = inner.2.min(outer.2);
    let iy1 = inner.3.min(outer.3);
    let inter = (ix1 - ix0).max(0.0) * (iy1 - iy0).max(0.0);
    let area = (inner.2 - inner.0).max(0.0) * (inner.3 - inner.1).max(0.0);
    if area <= 0.0 { 0.0 } else { inter / area }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ocr::{OcrLine, OcrParagraph};
    use tiny_skia::Color;

    fn set_px(pm: &mut Pixmap, x: i32, y: i32, rgba: [u8; 4]) {
        if x >= 0 && y >= 0 && x < pm.width() as i32 && y < pm.height() as i32 {
            let off = ((y as u32 * pm.width() + x as u32) * 4) as usize;
            pm.data_mut()[off..off + 4].copy_from_slice(&rgba);
        }
    }

    fn fill_rect(pm: &mut Pixmap, x0: i32, y0: i32, x1: i32, y1: i32, rgba: [u8; 4]) {
        for y in y0..y1 {
            for x in x0..x1 {
                set_px(pm, x, y, rgba);
            }
        }
    }

    fn fill_ellipse(pm: &mut Pixmap, cx: f32, cy: f32, rx: f32, ry: f32, rgba: [u8; 4]) {
        let x0 = (cx - rx).floor() as i32;
        let x1 = (cx + rx).ceil() as i32;
        let y0 = (cy - ry).floor() as i32;
        let y1 = (cy + ry).ceil() as i32;
        for y in y0..=y1 {
            for x in x0..=x1 {
                let nx = (x as f32 + 0.5 - cx) / rx;
                let ny = (y as f32 + 0.5 - cy) / ry;
                if nx * nx + ny * ny <= 1.0 {
                    set_px(pm, x, y, rgba);
                }
            }
        }
    }

    fn mk_doc(lines: Vec<OcrLine>, w: u32, h: u32) -> OcrDocument {
        OcrDocument {
            lines,
            paragraphs: Vec::<OcrParagraph>::new(),
            qrs: Vec::new(),
            barcodes: Vec::new(),
            engine: "test".into(),
            elapsed_ms: 1,
            img_w: w,
            img_h: h,
        }
    }

    fn mk_line(text: &str, bbox: [f32; 4]) -> OcrLine {
        OcrLine {
            text: text.to_string(),
            quad: [
                [bbox[0], bbox[1]],
                [bbox[2], bbox[1]],
                [bbox[2], bbox[3]],
                [bbox[0], bbox[3]],
            ],
            bbox,
            chars: crate::ocr::rapid::build_char_boxes_weighted(text, bbox),
            score: 0.99,
            same_row_as_prev: false,
            row_gap_px: 0.0,
            paragraph: 0,
        }
    }

    /// 合成聊天截图：浅灰聊天底 + 44×44 多彩方形头像紧邻左侧 OCR 聊天行 -> 准确检出 `PrivacyKind::Avatar`。
    #[test]
    fn detects_colorful_chat_avatar_next_to_ocr_line() {
        let mut pm = Pixmap::new(360, 160).unwrap();
        pm.fill(Color::from_rgba8(245, 245, 245, 255));

        // 44×44 多彩头像位于 (20..64, 40..84)：蓝天渐变 + 绿山 + 金太阳 + 彩色人物肩部
        for ly in 0..44i32 {
            for lx in 0..44i32 {
                let c = if ly < 20 {
                    [(70 + lx * 2) as u8, (145 + ly * 3) as u8, (235 - lx) as u8, 255]
                } else if ly < 32 {
                    [(40 + ly * 3) as u8, (165 - lx) as u8, (75 + (lx * 2)) as u8, 255]
                } else {
                    [(210 - lx * 2) as u8, (80 + (lx * 2)) as u8, (120 + ly) as u8, 255]
                };
                set_px(&mut pm, 20 + lx, 40 + ly, c);
            }
        }
        fill_ellipse(&mut pm, 52.0, 50.0, 6.0, 6.0, [252, 210, 65, 255]);
        fill_ellipse(&mut pm, 36.0, 64.0, 8.0, 9.0, [238, 195, 165, 255]);

        let doc = mk_doc(
            vec![mk_line("今晚八点开会，别忘了带上文档。", [82.0, 48.0, 320.0, 68.0])],
            360,
            160,
        );
        let hits = detect_avatars_and_faces(&pm, &doc);
        let avatar = hits
            .iter()
            .find(|h| h.kind == PrivacyKind::Avatar)
            .expect("应检出聊天头像");
        assert!(
            avatar.rect.0 <= 24.0 && avatar.rect.2 >= 60.0 && avatar.rect.1 <= 44.0 && avatar.rect.3 >= 80.0,
            "头像框应准确包住 (20,40,64,84)：{:?}",
            avatar.rect
        );
    }

    /// 合成肖像人脸：对比背景下椭圆肤色头部 + 阴影层次 + 暗色眼眉与嘴部 -> 准确检出 `PrivacyKind::Face`。
    #[test]
    fn detects_synthetic_portrait_face() {
        let mut pm = Pixmap::new(260, 260).unwrap();
        pm.fill(Color::from_rgba8(48, 62, 82, 255));

        // 椭圆肤色人脸（中心 (130, 130)，宽 96 高 120），带轻微立体高光/阴影渐变
        for y in 65..195i32 {
            for x in 78..182i32 {
                let nx = (x as f32 + 0.5 - 130.0) / 48.0;
                let ny = (y as f32 + 0.5 - 130.0) / 60.0;
                let r2 = nx * nx + ny * ny;
                if r2 <= 1.0 {
                    let shade = 1.0 - 0.16 * r2;
                    set_px(
                        &mut pm,
                        x,
                        y,
                        [(230.0 * shade) as u8, (182.0 * shade) as u8, (150.0 * shade) as u8, 255],
                    );
                }
            }
        }
        // 双眉与双眼（落在 y ∈ [0.22..0.52]）
        fill_rect(&mut pm, 102, 106, 122, 111, [48, 34, 28, 255]);
        fill_rect(&mut pm, 138, 106, 158, 111, [48, 34, 28, 255]);
        fill_ellipse(&mut pm, 112.0, 118.0, 8.0, 5.0, [34, 26, 24, 255]);
        fill_ellipse(&mut pm, 148.0, 118.0, 8.0, 5.0, [34, 26, 24, 255]);
        // 鼻影与嘴部
        fill_rect(&mut pm, 128, 132, 132, 144, [185, 138, 112, 255]);
        fill_ellipse(&mut pm, 130.0, 162.0, 14.0, 5.0, [138, 62, 62, 255]);

        let doc = mk_doc(vec![], 260, 260);
        let hits = detect_avatars_and_faces(&pm, &doc);
        let face = hits.iter().find(|h| h.kind == PrivacyKind::Face).expect("应检出人脸");
        assert!(
            face.rect.0 <= 92.0 && face.rect.2 >= 168.0 && face.rect.1 <= 82.0 && face.rect.3 >= 178.0,
            "人脸框应准确覆盖合成肖像：{:?}",
            face.rect
        );
    }

    /// Claude Editorial 暖米白底 `#FAF9F5` + 陶土色 `#D97757` 卡片 + 单色图标 -> 必须零误报。
    #[test]
    fn editorial_parchment_terracotta_cards_and_monochrome_icons_have_zero_false_positives() {
        let mut pm = Pixmap::new(420, 260).unwrap();
        // 暖米白画布 #FAF9F5
        pm.fill(Color::from_rgba8(250, 249, 245, 255));

        // 1) 陶土色 #D97757 方形卡片与圆角胶囊卡片
        fill_rect(&mut pm, 24, 24, 84, 84, [217, 119, 87, 255]);
        fill_rect(&mut pm, 120, 24, 260, 110, [217, 119, 87, 255]);
        // 2) 柔肤色纯色 UI 圆形徽章（无面部纹理）
        fill_ellipse(&mut pm, 340.0, 75.0, 32.0, 32.0, [224, 178, 148, 255]);
        // 3) 单色深炭灰 UI 图标（40×40 紧邻文字行，仅双色）
        fill_rect(&mut pm, 24, 140, 64, 180, [20, 20, 19, 255]);
        fill_rect(&mut pm, 32, 148, 56, 172, [250, 249, 245, 255]);
        fill_rect(&mut pm, 38, 154, 50, 166, [20, 20, 19, 255]);
        // 4) 陶土色单色图标（紧邻文字行）
        fill_ellipse(&mut pm, 44.0, 220.0, 18.0, 18.0, [217, 119, 87, 255]);
        fill_ellipse(&mut pm, 44.0, 220.0, 10.0, 10.0, [250, 249, 245, 255]);

        let doc = mk_doc(
            vec![
                mk_line("设计规范卡片标题", [96.0, 44.0, 240.0, 64.0]),
                mk_line("设置中心入口说明", [80.0, 150.0, 260.0, 170.0]),
                mk_line("快捷动作图标说明", [80.0, 210.0, 260.0, 230.0]),
            ],
            420,
            260,
        );
        let hits = detect_avatars_and_faces(&pm, &doc);
        assert!(hits.is_empty(), "暖米白 + 陶土色 UI 卡片与单色图标必须零误报：{hits:?}");
    }
}
