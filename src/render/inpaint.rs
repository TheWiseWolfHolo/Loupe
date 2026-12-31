// SPDX-License-Identifier: GPL-3.0-only
//! 纯 Rust 本地智能擦除修复引擎（Smart Inpainting）：
//! 基于多尺度 Telea（2004）快速行进法（FMM）与方向结构感知外推，
//! 仅在遮罩外扩包围盒（ROI）内运行，大区域（内径超过 18px）自动启用两级粗到细金字塔，
//! 兼顾边缘锐度、渐变连续性与 4K 画布下的毫秒级响应。

use std::cell::Cell;
use std::cmp::Ordering;
use std::collections::{BinaryHeap, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

use sha2::{Digest, Sha256};
use tiny_skia::{FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, Stroke, Transform};

/// MI-GAN 最小上下文裁切边长（像素），保证模型看到足够的周边纹理。
const MIGAN_MIN_CONTEXT: usize = 256;
/// MI-GAN 单边裁切上限（像素），超出后回退多尺度 Telea 金字塔以兼顾速度与内存。
const MIGAN_MAX_SIDE: usize = 1024;
/// MI-GAN 结果有界 LRU 缓存槽位数（重绘 / 复制 / 保存时亚毫秒命中）。
const MIGAN_CACHE_CAPACITY: usize = 32;
/// MI-GAN 缓存总字节上限（16 MB，防止待机私有工作集超出 25 MB 预算）。
const MIGAN_CACHE_MAX_BYTES: usize = 16 * 1024 * 1024;
/// 1px 掩码边界羽化权重（204/255 约 80% 修复像素 + 20% 原像素，消除硬接缝）。
const MIGAN_BOUNDARY_ALPHA: u32 = 204;

thread_local! {
    static DRAFT_PREVIEW: Cell<bool> = const { Cell::new(false) };
}

static MIGAN_CACHE: Mutex<VecDeque<([u8; 32], Vec<u8>)>> = Mutex::new(VecDeque::new());
static MIGAN_FALLBACK_LOGGED: AtomicBool = AtomicBool::new(false);

/// 实时拖拽草稿预览守卫：作用域内强制走毫秒级 Telea FMM，避免交互拖拽掉帧；
/// 支持多层嵌套，离开作用域自动恢复先前的标志值。
pub struct DraftPreviewGuard {
    prev: bool,
}

impl DraftPreviewGuard {
    pub fn enter() -> Self {
        let prev = DRAFT_PREVIEW.with(|c| c.replace(true));
        Self { prev }
    }
}

impl Drop for DraftPreviewGuard {
    fn drop(&mut self) {
        DRAFT_PREVIEW.with(|c| c.set(self.prev));
    }
}

/// 当前线程是否处于实时拖拽草稿预览态。
pub fn is_draft_preview() -> bool {
    DRAFT_PREVIEW.with(Cell::get)
}

/// FMM 像素状态：已知区域。
const STATE_KNOWN: u8 = 0;
/// FMM 像素状态：推进前沿窄带。
const STATE_BAND: u8 = 1;
/// FMM 像素状态：待修复内部区域。
const STATE_INSIDE: u8 = 2;

/// 启用两级粗到细金字塔的半宽阈值（对应内径 > 18px）。
const PYRAMID_DIST_THRESHOLD: f32 = 9.0;

/// 最小堆条目：按行进距离 `t` 升序弹出。
#[derive(Copy, Clone)]
struct HeapNode {
    t: f32,
    idx: usize,
}

impl PartialEq for HeapNode {
    fn eq(&self, other: &Self) -> bool {
        self.t.to_bits() == other.t.to_bits() && self.idx == other.idx
    }
}

impl Eq for HeapNode {}

impl PartialOrd for HeapNode {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for HeapNode {
    fn cmp(&self, other: &Self) -> Ordering {
        // 反转顺序构造最小堆
        other.t.total_cmp(&self.t).then_with(|| other.idx.cmp(&self.idx))
    }
}

/// 预计算的圆形邻域偏移项，避免内层循环重复开方。
#[derive(Copy, Clone)]
struct OffsetEntry {
    dx: i32,
    dy: i32,
    dist: f32,
    inv_dist_sq: f32,
}

/// 依据二值遮罩就地修复像素图：`mask[i] > 0` 表示需要擦除并从周边重建的像素。
/// 仅在遮罩外扩包围盒内执行运算，不分配整图工作缓冲。
#[allow(dead_code)]
pub fn inpaint_mask(pixmap: &mut Pixmap, mask: &[u8], w: u32, h: u32, radius: u32) {
    if w == 0 || h == 0 || w != pixmap.width() || h != pixmap.height() {
        return;
    }
    let total = (w as usize).saturating_mul(h as usize);
    if mask.len() < total {
        return;
    }

    // 1. 扫描遮罩紧致包围盒
    let (mut min_x, mut min_y) = (w, h);
    let (mut max_x, mut max_y) = (0u32, 0u32);
    let mut has_mask = false;
    for y in 0..h {
        let row = y as usize * w as usize;
        for x in 0..w {
            if mask[row + x as usize] > 0 {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
                has_mask = true;
            }
        }
    }
    if !has_mask {
        return;
    }

    let r = radius.clamp(2, 12);
    let pad = (r * 2 + 8).max(16);
    let rx0 = min_x.saturating_sub(pad);
    let ry0 = min_y.saturating_sub(pad);
    let rx1 = (max_x + 1 + pad).min(w);
    let ry1 = (max_y + 1 + pad).min(h);
    let rw = (rx1 - rx0) as usize;
    let rh = (ry1 - ry0) as usize;

    let mut local_mask = vec![0u8; rw * rh];
    for ly in 0..rh {
        let src_row = (ry0 as usize + ly) * w as usize + rx0 as usize;
        let dst_row = ly * rw;
        for lx in 0..rw {
            if mask[src_row + lx] > 0 {
                local_mask[dst_row + lx] = 1;
            }
        }
    }

    inpaint_roi(pixmap, rx0 as usize, ry0 as usize, rw, rh, &local_mask, r);
}

/// 自由画笔智能擦除：在紧致局部包围盒内栅格化圆端帽笔迹并修复，
/// 沿笔迹边缘做 1px 柔和羽化融合，消除硬锯齿接缝。
#[allow(dead_code)]
pub fn inpaint_stroke(pixmap: &mut Pixmap, points: &[(f32, f32)], brush_radius: f32) {
    if points.is_empty() || !brush_radius.is_finite() || brush_radius <= 0.0 {
        return;
    }
    let (pw, ph) = (pixmap.width() as i32, pixmap.height() as i32);
    if pw <= 0 || ph <= 0 {
        return;
    }

    let mut fx0 = f32::INFINITY;
    let mut fy0 = f32::INFINITY;
    let mut fx1 = f32::NEG_INFINITY;
    let mut fy1 = f32::NEG_INFINITY;
    let mut valid_pts = Vec::with_capacity(points.len());
    for &(x, y) in points {
        if x.is_finite() && y.is_finite() {
            fx0 = fx0.min(x);
            fy0 = fy0.min(y);
            fx1 = fx1.max(x);
            fy1 = fy1.max(y);
            valid_pts.push((x, y));
        }
    }
    if valid_pts.is_empty() {
        return;
    }

    let r = (brush_radius * 0.45).round().clamp(3.0, 9.0) as u32;
    let stroke_pad = brush_radius + 2.0;
    let sx0 = (fx0 - stroke_pad).floor() as i32;
    let sy0 = (fy0 - stroke_pad).floor() as i32;
    let sx1 = (fx1 + stroke_pad).ceil() as i32;
    let sy1 = (fy1 + stroke_pad).ceil() as i32;

    // 与画布求交，完全越界时安全返回
    let bx0 = sx0.clamp(0, pw);
    let by0 = sy0.clamp(0, ph);
    let bx1 = sx1.clamp(0, pw);
    let by1 = sy1.clamp(0, ph);
    if bx1 <= bx0 || by1 <= by0 {
        return;
    }

    let bw = (bx1 - bx0) as u32;
    let bh = (by1 - by0) as u32;
    let Some(mut aa_mask) = Pixmap::new(bw, bh) else {
        return;
    };
    rasterize_stroke_mask(&mut aa_mask, &valid_pts, bx0 as f32, by0 as f32, brush_radius);

    // 扩展 ROI 供邻域采样使用
    let roi_pad = (r as i32 * 2 + 8).max(16);
    let rx0 = (bx0 - roi_pad).max(0) as usize;
    let ry0 = (by0 - roi_pad).max(0) as usize;
    let rx1 = (bx1 + roi_pad).min(pw) as usize;
    let ry1 = (by1 + roi_pad).min(ph) as usize;
    let rw = rx1 - rx0;
    let rh = ry1 - ry0;

    let off_x = bx0 as usize - rx0;
    let off_y = by0 as usize - ry0;
    let aa_data = aa_mask.data();
    let mut local_mask = vec![0u8; rw * rh];
    let mut any_masked = false;

    // 备份边缘羽化所需的原始像素
    let stride = pixmap.width() as usize;
    let mut rim_orig = Vec::new();
    let src_data = pixmap.data();
    for ly in 0..bh as usize {
        for lx in 0..bw as usize {
            let cov = aa_data[(ly * bw as usize + lx) * 4 + 3];
            if cov >= 32 {
                local_mask[(off_y + ly) * rw + (off_x + lx)] = 1;
                any_masked = true;
                if cov < 240 {
                    let gx = bx0 as usize + lx;
                    let gy = by0 as usize + ly;
                    let poff = (gy * stride + gx) * 4;
                    rim_orig.push((
                        poff,
                        cov,
                        [
                            src_data[poff],
                            src_data[poff + 1],
                            src_data[poff + 2],
                            src_data[poff + 3],
                        ],
                    ));
                }
            }
        }
    }
    if !any_masked {
        return;
    }

    inpaint_roi(pixmap, rx0, ry0, rw, rh, &local_mask, r);

    // 沿 1px 抗锯齿边缘柔和羽化，避免与原背景产生硬边
    let dst_data = pixmap.data_mut();
    for (poff, cov, orig) in rim_orig {
        let a = cov as u32;
        let inv = 255 - a;
        for c in 0..4 {
            dst_data[poff + c] = ((orig[c] as u32 * inv + dst_data[poff + c] as u32 * a + 127) / 255) as u8;
        }
    }
}

/// 矩形区域智能擦除。
#[allow(dead_code)]
pub fn inpaint_rect(pixmap: &mut Pixmap, x: i32, y: i32, w: i32, h: i32) {
    if w <= 0 || h <= 0 {
        return;
    }
    let (pw, ph) = (pixmap.width() as i32, pixmap.height() as i32);
    let x0 = x.clamp(0, pw);
    let y0 = y.clamp(0, ph);
    let x1 = x.saturating_add(w).clamp(0, pw);
    let y1 = y.saturating_add(h).clamp(0, ph);
    if x1 <= x0 || y1 <= y0 {
        return;
    }

    let rect_w = (x1 - x0) as usize;
    let rect_h = (y1 - y0) as usize;
    let r = ((rect_w.min(rect_h) as f32 * 0.35).round() as u32).clamp(3, 9);
    let roi_pad = (r as i32 * 2 + 8).max(16);

    let rx0 = (x0 - roi_pad).max(0) as usize;
    let ry0 = (y0 - roi_pad).max(0) as usize;
    let rx1 = (x1 + roi_pad).min(pw) as usize;
    let ry1 = (y1 + roi_pad).min(ph) as usize;
    let rw = rx1 - rx0;
    let rh = ry1 - ry0;

    let mut local_mask = vec![0u8; rw * rh];
    let ox = x0 as usize - rx0;
    let oy = y0 as usize - ry0;
    for ly in 0..rect_h {
        let row = (oy + ly) * rw + ox;
        local_mask[row..row + rect_w].fill(1);
    }

    inpaint_roi(pixmap, rx0, ry0, rw, rh, &local_mask, r);
}

/// 在局部 ROI 上优先尝试 MI-GAN（非草稿预览且已安装模型时），命中缓存或子进程推理成功后
/// 无缝合成返回；否则提取非预乘浮点颜色、执行单级或多级 Telea FMM 修复并写回预乘 RGBA。
fn inpaint_roi(pixmap: &mut Pixmap, rx0: usize, ry0: usize, rw: usize, rh: usize, mask: &[u8], radius: u32) {
    if try_inpaint_migan(pixmap, rx0, ry0, rw, rh, mask) {
        return;
    }

    let stride = pixmap.width() as usize;
    let src = pixmap.data();
    let mut colors = vec![[0.0f32; 4]; rw * rh];

    for ly in 0..rh {
        let img_row = (ry0 + ly) * stride + rx0;
        let roi_row = ly * rw;
        for lx in 0..rw {
            let poff = (img_row + lx) * 4;
            let a = src[poff + 3];
            if a == 255 {
                colors[roi_row + lx] = [src[poff] as f32, src[poff + 1] as f32, src[poff + 2] as f32, 255.0];
            } else if a == 0 {
                colors[roi_row + lx] = [0.0, 0.0, 0.0, 0.0];
            } else {
                let inv_a = 255.0 / a as f32;
                colors[roi_row + lx] = [
                    (src[poff] as f32 * inv_a).min(255.0),
                    (src[poff + 1] as f32 * inv_a).min(255.0),
                    (src[poff + 2] as f32 * inv_a).min(255.0),
                    a as f32,
                ];
            }
        }
    }

    inpaint_buffer(&mut colors, mask, rw, rh, radius, true);

    // 仅回写被遮罩覆盖的像素，其余已知像素零改动
    let dst = pixmap.data_mut();
    for ly in 0..rh {
        let img_row = (ry0 + ly) * stride + rx0;
        let roi_row = ly * rw;
        for lx in 0..rw {
            let idx = roi_row + lx;
            if mask[idx] == 0 {
                continue;
            }
            let c = colors[idx];
            let a = c[3].round().clamp(0.0, 255.0) as u8;
            let poff = (img_row + lx) * 4;
            if a == 255 {
                dst[poff] = c[0].round().clamp(0.0, 255.0) as u8;
                dst[poff + 1] = c[1].round().clamp(0.0, 255.0) as u8;
                dst[poff + 2] = c[2].round().clamp(0.0, 255.0) as u8;
                dst[poff + 3] = 255;
            } else if a == 0 {
                dst[poff..poff + 4].copy_from_slice(&[0, 0, 0, 0]);
            } else {
                let af = a as f32 / 255.0;
                dst[poff] = (c[0].clamp(0.0, 255.0) * af).round().clamp(0.0, a as f32) as u8;
                dst[poff + 1] = (c[1].clamp(0.0, 255.0) * af).round().clamp(0.0, a as f32) as u8;
                dst[poff + 2] = (c[2].clamp(0.0, 255.0) * af).round().clamp(0.0, a as f32) as u8;
                dst[poff + 3] = a;
            }
        }
    }
}

/// 根据擦除遮罩在画布坐标系下的紧致包围盒 `(mx0, my0, mx1, my1)` 计算 MI-GAN 上下文裁切窗口 `(cx0, cy0, cw, ch)`。
/// 裁切区至少扩展到 `max(bbox_w * 2, bbox_h * 2, 256)`，夹紧至画布边界且单边不超过 `1024`；
/// 若洞本身单边超过 `1024` 则返回 `None`，交由多尺度 Telea 金字塔处理。
fn compute_migan_crop(
    canvas_w: usize,
    canvas_h: usize,
    mask_bbox: (usize, usize, usize, usize),
) -> Option<(usize, usize, usize, usize)> {
    let (mx0, my0, mx1, my1) = mask_bbox;
    if canvas_w == 0 || canvas_h == 0 || mx0 >= mx1 || my0 >= my1 || mx1 > canvas_w || my1 > canvas_h {
        return None;
    }
    let bw = mx1 - mx0;
    let bh = my1 - my0;
    if bw > MIGAN_MAX_SIDE || bh > MIGAN_MAX_SIDE {
        return None;
    }
    let target = bw.max(bh).saturating_mul(2).clamp(MIGAN_MIN_CONTEXT, MIGAN_MAX_SIDE);
    let cw = target.max(bw).min(canvas_w);
    let ch = target.max(bh).min(canvas_h);

    let cx_lo = mx1.saturating_sub(cw);
    let cx_hi = mx0.min(canvas_w - cw);
    let cx0 = (mx0 + bw / 2).saturating_sub(cw / 2).clamp(cx_lo, cx_hi);

    let cy_lo = my1.saturating_sub(ch);
    let cy_hi = my0.min(canvas_h - ch);
    let cy0 = (my0 + bh / 2).saturating_sub(ch / 2).clamp(cy_lo, cy_hi);

    Some((cx0, cy0, cw, ch))
}

fn compute_migan_cache_key(cw: u32, ch: u32, crop_rgb: &[u8], crop_mask: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(cw.to_le_bytes());
    hasher.update(ch.to_le_bytes());
    hasher.update(crop_rgb);
    hasher.update(crop_mask);
    let digest = hasher.finalize();
    let mut key = [0u8; 32];
    key.copy_from_slice(&digest);
    key
}

fn lru_get(cache: &mut VecDeque<([u8; 32], Vec<u8>)>, key: &[u8; 32]) -> Option<Vec<u8>> {
    let pos = cache.iter().position(|(k, _)| k == key)?;
    let entry = cache.remove(pos)?;
    let out = entry.1.clone();
    cache.push_back(entry);
    Some(out)
}

/// 清空 MI-GAN 缓存（覆盖层关闭时调用，及时归还大块 RGB 缓冲内存）。
pub fn clear_migan_cache() {
    if let Ok(mut guard) = MIGAN_CACHE.lock() {
        guard.clear();
        guard.shrink_to_fit();
    }
}

fn lru_insert(cache: &mut VecDeque<([u8; 32], Vec<u8>)>, cap: usize, key: [u8; 32], value: Vec<u8>) {
    if cap == 0 || value.len() > MIGAN_CACHE_MAX_BYTES {
        return;
    }
    if let Some(pos) = cache.iter().position(|(k, _)| k == &key) {
        cache.remove(pos);
    }
    let mut total: usize = cache.iter().map(|(_, v)| v.len()).sum();
    while cache.len() >= cap || (!cache.is_empty() && total.saturating_add(value.len()) > MIGAN_CACHE_MAX_BYTES) {
        if let Some((_, evicted)) = cache.pop_front() {
            total = total.saturating_sub(evicted.len());
        }
    }
    cache.push_back((key, value));
}

/// 尝试经有界 LRU 缓存与 `--ocr-worker` 子进程运行 MI-GAN 修复；返回 `true` 表示已完成写入，
/// 返回 `false` 时由调用方回退现有 Telea FMM 算法。
fn try_inpaint_migan(pixmap: &mut Pixmap, rx0: usize, ry0: usize, rw: usize, rh: usize, mask: &[u8]) -> bool {
    if is_draft_preview() || !crate::ocr::inpaint_onnx::is_model_installed() {
        return false;
    }

    let canvas_w = pixmap.width() as usize;
    let canvas_h = pixmap.height() as usize;
    let (mut mx0, mut my0) = (canvas_w, canvas_h);
    let (mut mx1, mut my1) = (0usize, 0usize);
    let mut any_masked = false;
    for ly in 0..rh {
        let row = ly * rw;
        for lx in 0..rw {
            if mask[row + lx] > 0 {
                let gx = rx0 + lx;
                let gy = ry0 + ly;
                mx0 = mx0.min(gx);
                my0 = my0.min(gy);
                mx1 = mx1.max(gx + 1);
                my1 = my1.max(gy + 1);
                any_masked = true;
            }
        }
    }
    if !any_masked {
        return true;
    }

    let Some((cx0, cy0, cw, ch)) = compute_migan_crop(canvas_w, canvas_h, (mx0, my0, mx1, my1)) else {
        return false;
    };

    let src = pixmap.data();
    let mut crop_rgb = vec![0u8; cw * ch * 3];
    for ly in 0..ch {
        let img_row = (cy0 + ly) * canvas_w + cx0;
        let dst_row = ly * cw;
        for lx in 0..cw {
            let poff = (img_row + lx) * 4;
            let doff = (dst_row + lx) * 3;
            let a = src[poff + 3];
            if a == 255 {
                crop_rgb[doff] = src[poff];
                crop_rgb[doff + 1] = src[poff + 1];
                crop_rgb[doff + 2] = src[poff + 2];
            } else if a > 0 {
                let a32 = a as u32;
                crop_rgb[doff] = ((src[poff] as u32 * 255) / a32).min(255) as u8;
                crop_rgb[doff + 1] = ((src[poff + 1] as u32 * 255) / a32).min(255) as u8;
                crop_rgb[doff + 2] = ((src[poff + 2] as u32 * 255) / a32).min(255) as u8;
            }
        }
    }

    let mut crop_mask = vec![0u8; cw * ch];
    for ly in 0..rh {
        let gy = ry0 + ly;
        if gy < cy0 || gy >= cy0 + ch {
            continue;
        }
        let mrow = ly * rw;
        let crow = (gy - cy0) * cw;
        for lx in 0..rw {
            if mask[mrow + lx] > 0 {
                let gx = rx0 + lx;
                if gx >= cx0 && gx < cx0 + cw {
                    crop_mask[crow + (gx - cx0)] = 1;
                }
            }
        }
    }

    let key = compute_migan_cache_key(cw as u32, ch as u32, &crop_rgb, &crop_mask);
    let cached = {
        let mut guard = MIGAN_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        lru_get(&mut guard, &key)
    };
    if let Some(out_rgb) = cached {
        composite_migan_result(pixmap, cx0, cy0, cw, ch, &crop_mask, &out_rgb);
        return true;
    }

    match crate::ocr::worker::inpaint_migan(&crop_rgb, &crop_mask, cw as u32, ch as u32) {
        Ok(out_rgb) => {
            MIGAN_FALLBACK_LOGGED.store(false, AtomicOrdering::Relaxed);
            {
                let mut guard = MIGAN_CACHE.lock().unwrap_or_else(|e| e.into_inner());
                lru_insert(&mut guard, MIGAN_CACHE_CAPACITY, key, out_rgb.clone());
            }
            composite_migan_result(pixmap, cx0, cy0, cw, ch, &crop_mask, &out_rgb);
            true
        }
        Err(err) => {
            if !MIGAN_FALLBACK_LOGGED.swap(true, AtomicOrdering::Relaxed) {
                eprintln!("[loupe] MI-GAN 擦除不可用，已回退快速算法: {err}");
            }
            false
        }
    }
}

/// 将 MI-GAN 输出 RGB 写回被遮罩覆盖的像素：非遮罩像素零改动，
/// 掩码内部全量替换，1px 外边界执行柔和羽化以消除硬边缘。
fn composite_migan_result(
    pixmap: &mut Pixmap,
    cx0: usize,
    cy0: usize,
    cw: usize,
    ch: usize,
    crop_mask: &[u8],
    out_rgb: &[u8],
) {
    let stride = pixmap.width() as usize;
    let dst = pixmap.data_mut();
    for ly in 0..ch {
        let crow = ly * cw;
        let img_row = (cy0 + ly) * stride + cx0;
        for lx in 0..cw {
            let idx = crow + lx;
            if crop_mask[idx] == 0 {
                continue;
            }
            let is_boundary = (lx > 0 && crop_mask[idx - 1] == 0)
                || (lx + 1 < cw && crop_mask[idx + 1] == 0)
                || (ly > 0 && crop_mask[idx - cw] == 0)
                || (ly + 1 < ch && crop_mask[idx + cw] == 0);
            let roff = idx * 3;
            let nr = out_rgb[roff];
            let ng = out_rgb[roff + 1];
            let nb = out_rgb[roff + 2];

            let poff = (img_row + lx) * 4;
            let orig_a = dst[poff + 3];
            if !is_boundary {
                if orig_a == 255 || orig_a == 0 {
                    dst[poff] = nr;
                    dst[poff + 1] = ng;
                    dst[poff + 2] = nb;
                    dst[poff + 3] = 255;
                } else {
                    let a32 = orig_a as u32;
                    dst[poff] = ((nr as u32 * a32 + 127) / 255) as u8;
                    dst[poff + 1] = ((ng as u32 * a32 + 127) / 255) as u8;
                    dst[poff + 2] = ((nb as u32 * a32 + 127) / 255) as u8;
                }
            } else {
                let blend_a = MIGAN_BOUNDARY_ALPHA;
                let inv_a = 255 - blend_a;
                if orig_a == 255 {
                    dst[poff] = ((dst[poff] as u32 * inv_a + nr as u32 * blend_a + 127) / 255) as u8;
                    dst[poff + 1] = ((dst[poff + 1] as u32 * inv_a + ng as u32 * blend_a + 127) / 255) as u8;
                    dst[poff + 2] = ((dst[poff + 2] as u32 * inv_a + nb as u32 * blend_a + 127) / 255) as u8;
                } else if orig_a == 0 {
                    dst[poff] = nr;
                    dst[poff + 1] = ng;
                    dst[poff + 2] = nb;
                    dst[poff + 3] = 255;
                } else {
                    let a32 = orig_a as u32;
                    let or = ((dst[poff] as u32 * 255) / a32).min(255);
                    let og = ((dst[poff + 1] as u32 * 255) / a32).min(255);
                    let ob = ((dst[poff + 2] as u32 * 255) / a32).min(255);
                    let br = (or * inv_a + nr as u32 * blend_a + 127) / 255;
                    let bg = (og * inv_a + ng as u32 * blend_a + 127) / 255;
                    let bb = (ob * inv_a + nb as u32 * blend_a + 127) / 255;
                    dst[poff] = ((br * a32 + 127) / 255) as u8;
                    dst[poff + 1] = ((bg * a32 + 127) / 255) as u8;
                    dst[poff + 2] = ((bb * a32 + 127) / 255) as u8;
                }
            }
        }
    }
}

/// 核心修复流程：
/// 1. Pass 1 计算全遮罩 Eikonal 距离场 `T` 与严格向内推进序列 `order`；
/// 2. 若遮罩内径超过 18px（`max_t > 9.0`）且允许金字塔，先做 1/2 粗尺度修复生成结构引导图；
/// 3. Pass 2 按 `order` 执行 Telea（2004）方向/距离/等值线加权 + 梯度外推 + 等照度结构感知重建。
fn inpaint_buffer(colors: &mut [[f32; 4]], mask: &[u8], rw: usize, rh: usize, radius: u32, allow_pyramid: bool) {
    let (dist, order, max_t) = fast_marching_distance(mask, rw, rh);
    if order.is_empty() {
        return;
    }

    // 大面积遮罩启用两级粗到细金字塔，抑制长距离外推条纹
    let coarse_guide = if allow_pyramid && max_t > PYRAMID_DIST_THRESHOLD && rw >= 32 && rh >= 32 {
        Some(build_coarse_guide(colors, mask, rw, rh, radius))
    } else {
        None
    };

    let offsets = build_circle_offsets(radius as i32);
    let mut known = vec![false; rw * rh];
    for i in 0..(rw * rh) {
        known[i] = mask[i] == 0;
    }

    let r_f = radius as f32;
    for &idx in &order {
        let px = (idx % rw) as i32;
        let py = (idx / rw) as i32;
        let tp = dist[idx];

        // 水平集法向量 ∇T(p)（全区域 Eikonal 场已解完，中心差分平滑稳定）
        let (ntx, nty) = dist_gradient(&dist, rw, rh, px, py);
        let nt_norm = (ntx * ntx + nty * nty).sqrt();

        let mut acc = [0.0f32; 4];
        let mut w_sum = 0.0f32;

        for off in &offsets {
            let qx = px - off.dx;
            let qy = py - off.dy;
            if qx < 0 || qy < 0 || qx >= rw as i32 || qy >= rh as i32 {
                continue;
            }
            let qidx = qy as usize * rw + qx as usize;
            if !known[qidx] {
                continue;
            }

            let dx = off.dx as f32;
            let dy = off.dy as f32;

            // 1) 方向权重 dir = |∇T(p) · (p - q)| / (|∇T| * |p - q|)
            let dir = if nt_norm > 1e-6 {
                ((ntx * dx + nty * dy).abs() / (nt_norm * off.dist)).max(1e-6)
            } else {
                1.0
            };

            // 2) 几何距离权重 dst = 1 / |p - q|^2
            let dst = off.inv_dist_sq;

            // 3) 等值线距离权重 lev = 1 / (1 + |T(p) - T(q)|)
            let lev = 1.0 / (1.0 + (tp - dist[qidx]).abs());

            // 4) 仅由已知邻域估算 q 处图像梯度 ∇I(q)，并附加等照度结构一致性权重
            let (gx, gy, luma_gx, luma_gy) = known_gradient(colors, &known, rw, rh, qx, qy);
            let luma_mag = (luma_gx * luma_gx + luma_gy * luma_gy).sqrt();
            let struct_w = if luma_mag > 12.0 {
                // 等照度切向为 (-luma_gy, luma_gx)，优先沿边缘线条延伸颜色
                let iso = ((-luma_gy * dx + luma_gx * dy).abs() / (luma_mag * off.dist)).clamp(0.0, 1.0);
                0.35 + 0.65 * iso
            } else {
                1.0
            };

            let w = (dir * dst * lev * struct_w).max(1e-6);
            let cq = colors[qidx];
            for c in 0..4 {
                // 限制单步梯度幅度，既精确还原平滑线性渐变，又避免锐利文字边缘外推过冲
                let pred = (cq[c] + gx[c] * dx + gy[c] * dy).clamp(0.0, 255.0);
                acc[c] += w * pred;
            }
            w_sum += w;
        }

        if w_sum > 0.0 {
            let inv_w = 1.0 / w_sum;
            let mut val = [
                (acc[0] * inv_w).clamp(0.0, 255.0),
                (acc[1] * inv_w).clamp(0.0, 255.0),
                (acc[2] * inv_w).clamp(0.0, 255.0),
                (acc[3] * inv_w).clamp(0.0, 255.0),
            ];
            // 深入大面积空洞内部时，按距离平滑融进粗尺度结构引导色
            if let Some(guide) = &coarse_guide
                && tp > r_f * 0.75
            {
                let beta = ((tp - r_f * 0.75) / (r_f * 2.0)).clamp(0.0, 0.35);
                let g = guide[idx];
                for c in 0..4 {
                    val[c] = val[c] * (1.0 - beta) + g[c] * beta;
                }
            }
            colors[idx] = val;
        }
        known[idx] = true;
    }
}

/// 2 倍下采样修复并双线性上采样，生成大区域修复的粗尺度结构引导缓冲。
fn build_coarse_guide(colors: &[[f32; 4]], mask: &[u8], rw: usize, rh: usize, fine_radius: u32) -> Vec<[f32; 4]> {
    let cw = rw.div_ceil(2);
    let ch = rh.div_ceil(2);
    let mut c_colors = vec![[0.0f32; 4]; cw * ch];
    let mut c_mask = vec![0u8; cw * ch];

    for cy in 0..ch {
        for cx in 0..cw {
            let mut sum = [0.0f32; 4];
            let mut known_cnt = 0.0f32;
            for dy in 0..2 {
                let fy = cy * 2 + dy;
                if fy >= rh {
                    continue;
                }
                for dx in 0..2 {
                    let fx = cx * 2 + dx;
                    if fx >= rw {
                        continue;
                    }
                    let fidx = fy * rw + fx;
                    if mask[fidx] == 0 {
                        for c in 0..4 {
                            sum[c] += colors[fidx][c];
                        }
                        known_cnt += 1.0;
                    }
                }
            }
            let cidx = cy * cw + cx;
            if known_cnt > 0.0 {
                // 2x2 块中只要含已知像素，就仅平均已知像素，绝不把被擦除前景污染进粗层
                for c in 0..4 {
                    c_colors[cidx][c] = sum[c] / known_cnt;
                }
                c_mask[cidx] = 0;
            } else {
                c_mask[cidx] = 1;
            }
        }
    }

    let coarse_r = (fine_radius / 2).clamp(3, 6);
    inpaint_buffer(&mut c_colors, &c_mask, cw, ch, coarse_r, false);

    // 双线性上采样回精细尺寸
    let mut guide = vec![[0.0f32; 4]; rw * rh];
    for fy in 0..rh {
        let sy = (fy as f32 + 0.5) * 0.5 - 0.5;
        let y0 = (sy.floor() as isize).clamp(0, ch as isize - 1) as usize;
        let y1 = (y0 + 1).min(ch - 1);
        let wy = (sy - y0 as f32).clamp(0.0, 1.0);
        for fx in 0..rw {
            let sx = (fx as f32 + 0.5) * 0.5 - 0.5;
            let x0 = (sx.floor() as isize).clamp(0, cw as isize - 1) as usize;
            let x1 = (x0 + 1).min(cw - 1);
            let wx = (sx - x0 as f32).clamp(0.0, 1.0);

            let c00 = c_colors[y0 * cw + x0];
            let c10 = c_colors[y0 * cw + x1];
            let c01 = c_colors[y1 * cw + x0];
            let c11 = c_colors[y1 * cw + x1];
            let mut out = [0.0f32; 4];
            for c in 0..4 {
                let top = c00[c] * (1.0 - wx) + c10[c] * wx;
                let bot = c01[c] * (1.0 - wx) + c11[c] * wx;
                out[c] = top * (1.0 - wy) + bot * wy;
            }
            guide[fy * rw + fx] = out;
        }
    }
    guide
}

/// Pass 1：最小堆快速行进法求解 Eikonal 方程 `|∇T| = 1`，返回距离场、推进顺序与最大距离。
fn fast_marching_distance(mask: &[u8], rw: usize, rh: usize) -> (Vec<f32>, Vec<usize>, f32) {
    let n = rw * rh;
    let mut state = vec![STATE_KNOWN; n];
    let mut dist = vec![0.0f32; n];
    let mut heap = BinaryHeap::new();

    for i in 0..n {
        if mask[i] > 0 {
            state[i] = STATE_INSIDE;
            dist[i] = f32::INFINITY;
        }
    }

    // 初始化紧邻已知区域的窄带像素
    for y in 0..rh {
        for x in 0..rw {
            let idx = y * rw + x;
            if state[idx] != STATE_INSIDE {
                continue;
            }
            if has_known_neighbor(&state, rw, rh, x, y) {
                let t = solve_eikonal(&dist, &state, rw, rh, x, y);
                dist[idx] = t;
                state[idx] = STATE_BAND;
                heap.push(HeapNode { t, idx });
            }
        }
    }

    let mut order = Vec::new();
    let mut max_t = 0.0f32;
    while let Some(node) = heap.pop() {
        let idx = node.idx;
        if state[idx] == STATE_KNOWN {
            continue;
        }
        state[idx] = STATE_KNOWN;
        order.push(idx);
        if node.t.is_finite() && node.t > max_t {
            max_t = node.t;
        }

        let x = idx % rw;
        let y = idx / rw;
        let neighbors = [
            (x > 0).then(|| (x - 1, y)),
            (x + 1 < rw).then(|| (x + 1, y)),
            (y > 0).then(|| (x, y - 1)),
            (y + 1 < rh).then(|| (x, y + 1)),
        ];
        for (nx, ny) in neighbors.into_iter().flatten() {
            let nidx = ny * rw + nx;
            if state[nidx] != STATE_KNOWN {
                let nt = solve_eikonal(&dist, &state, rw, rh, nx, ny);
                if nt < dist[nidx] {
                    dist[nidx] = nt;
                    state[nidx] = STATE_BAND;
                    heap.push(HeapNode { t: nt, idx: nidx });
                }
            }
        }
    }

    (dist, order, max_t)
}

#[inline]
fn has_known_neighbor(state: &[u8], rw: usize, rh: usize, x: usize, y: usize) -> bool {
    (x > 0 && state[y * rw + (x - 1)] == STATE_KNOWN)
        || (x + 1 < rw && state[y * rw + (x + 1)] == STATE_KNOWN)
        || (y > 0 && state[(y - 1) * rw + x] == STATE_KNOWN)
        || (y + 1 < rh && state[(y + 1) * rw + x] == STATE_KNOWN)
}

/// 求解二维离散 Eikonal 方程 `|∇T| = 1`。
#[inline]
fn solve_eikonal(dist: &[f32], state: &[u8], rw: usize, rh: usize, x: usize, y: usize) -> f32 {
    let mut tx = f32::INFINITY;
    if x > 0 && state[y * rw + (x - 1)] == STATE_KNOWN {
        tx = tx.min(dist[y * rw + (x - 1)]);
    }
    if x + 1 < rw && state[y * rw + (x + 1)] == STATE_KNOWN {
        tx = tx.min(dist[y * rw + (x + 1)]);
    }

    let mut ty = f32::INFINITY;
    if y > 0 && state[(y - 1) * rw + x] == STATE_KNOWN {
        ty = ty.min(dist[(y - 1) * rw + x]);
    }
    if y + 1 < rh && state[(y + 1) * rw + x] == STATE_KNOWN {
        ty = ty.min(dist[(y + 1) * rw + x]);
    }

    if tx.is_finite() && ty.is_finite() {
        let diff = (tx - ty).abs();
        if diff < 1.0 {
            0.5 * (tx + ty + (2.0 - diff * diff).max(0.0).sqrt())
        } else {
            tx.min(ty) + 1.0
        }
    } else if tx.is_finite() {
        tx + 1.0
    } else if ty.is_finite() {
        ty + 1.0
    } else {
        f32::INFINITY
    }
}

/// 距离场梯度 `∇T(x, y)`。
#[inline]
fn dist_gradient(dist: &[f32], rw: usize, rh: usize, x: i32, y: i32) -> (f32, f32) {
    let xu = x as usize;
    let yu = y as usize;
    let center = dist[yu * rw + xu];

    let left = if xu > 0 { dist[yu * rw + (xu - 1)] } else { center };
    let right = if xu + 1 < rw { dist[yu * rw + (xu + 1)] } else { center };
    let up = if yu > 0 { dist[(yu - 1) * rw + xu] } else { center };
    let down = if yu + 1 < rh { dist[(yu + 1) * rw + xu] } else { center };

    let gx = if left.is_finite() && right.is_finite() {
        0.5 * (right - left)
    } else if right.is_finite() {
        right - center
    } else if left.is_finite() {
        center - left
    } else {
        0.0
    };
    let gy = if up.is_finite() && down.is_finite() {
        0.5 * (down - up)
    } else if down.is_finite() {
        down - center
    } else if up.is_finite() {
        center - up
    } else {
        0.0
    };
    (gx, gy)
}

/// 仅利用已知邻居估算 `q` 处 RGBA 梯度与亮度梯度（避免采样到待修复脏像素）。
#[inline]
fn known_gradient(
    colors: &[[f32; 4]],
    known: &[bool],
    rw: usize,
    rh: usize,
    qx: i32,
    qy: i32,
) -> ([f32; 4], [f32; 4], f32, f32) {
    let xu = qx as usize;
    let yu = qy as usize;
    let idx = yu * rw + xu;
    let cur = colors[idx];

    let has_l = xu > 0 && known[yu * rw + (xu - 1)];
    let has_r = xu + 1 < rw && known[yu * rw + (xu + 1)];
    let has_u = yu > 0 && known[(yu - 1) * rw + xu];
    let has_d = yu + 1 < rh && known[(yu + 1) * rw + xu];

    let mut gx = [0.0f32; 4];
    if has_l && has_r {
        let l = colors[yu * rw + (xu - 1)];
        let r = colors[yu * rw + (xu + 1)];
        for c in 0..4 {
            gx[c] = (0.5 * (r[c] - l[c])).clamp(-48.0, 48.0);
        }
    } else if has_r {
        let r = colors[yu * rw + (xu + 1)];
        for c in 0..4 {
            gx[c] = (r[c] - cur[c]).clamp(-48.0, 48.0);
        }
    } else if has_l {
        let l = colors[yu * rw + (xu - 1)];
        for c in 0..4 {
            gx[c] = (cur[c] - l[c]).clamp(-48.0, 48.0);
        }
    }

    let mut gy = [0.0f32; 4];
    if has_u && has_d {
        let u = colors[(yu - 1) * rw + xu];
        let d = colors[(yu + 1) * rw + xu];
        for c in 0..4 {
            gy[c] = (0.5 * (d[c] - u[c])).clamp(-48.0, 48.0);
        }
    } else if has_d {
        let d = colors[(yu + 1) * rw + xu];
        for c in 0..4 {
            gy[c] = (d[c] - cur[c]).clamp(-48.0, 48.0);
        }
    } else if has_u {
        let u = colors[(yu - 1) * rw + xu];
        for c in 0..4 {
            gy[c] = (cur[c] - u[c]).clamp(-48.0, 48.0);
        }
    }

    let luma_gx = 0.299 * gx[0] + 0.587 * gx[1] + 0.114 * gx[2];
    let luma_gy = 0.299 * gy[0] + 0.587 * gy[1] + 0.114 * gy[2];
    (gx, gy, luma_gx, luma_gy)
}

/// 预计算半径 `r` 的圆形邻域查表。
fn build_circle_offsets(r: i32) -> Vec<OffsetEntry> {
    let r_sq = r * r;
    let mut out = Vec::new();
    for dy in -r..=r {
        for dx in -r..=r {
            let d2 = dx * dx + dy * dy;
            if d2 == 0 || d2 > r_sq {
                continue;
            }
            let d2f = d2 as f32;
            out.push(OffsetEntry {
                dx,
                dy,
                dist: d2f.sqrt(),
                inv_dist_sq: 1.0 / d2f,
            });
        }
    }
    out
}

/// 在局部遮罩画布上栅格化圆端帽折线（单点退化为圆形）。
fn rasterize_stroke_mask(mask: &mut Pixmap, pts: &[(f32, f32)], ox: f32, oy: f32, brush_radius: f32) {
    let mut white = Paint::default();
    white.set_color_rgba8(255, 255, 255, 255);
    white.anti_alias = true;

    if pts.len() >= 2 {
        let mut pb = PathBuilder::new();
        pb.move_to(pts[0].0 - ox, pts[0].1 - oy);
        let mut has_seg = false;
        for i in 1..pts.len() {
            let dx = pts[i].0 - pts[i - 1].0;
            let dy = pts[i].1 - pts[i - 1].1;
            if dx * dx + dy * dy >= 0.01 {
                pb.line_to(pts[i].0 - ox, pts[i].1 - oy);
                has_seg = true;
            }
        }
        if has_seg && let Some(path) = pb.finish() {
            let stroke = Stroke {
                width: (brush_radius * 2.0).max(1.0),
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..Default::default()
            };
            mask.stroke_path(&path, &white, &stroke, Transform::identity(), None);
            return;
        }
    }

    let mut pb = PathBuilder::new();
    pb.push_circle(pts[0].0 - ox, pts[0].1 - oy, brush_radius.max(0.5));
    if let Some(path) = pb.finish() {
        mask.fill_path(&path, &white, FillRule::Winding, Transform::identity(), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set_px(pm: &mut Pixmap, x: u32, y: u32, rgba: [u8; 4]) {
        let off = ((y * pm.width() + x) * 4) as usize;
        pm.data_mut()[off..off + 4].copy_from_slice(&rgba);
    }

    fn get_px(pm: &Pixmap, x: u32, y: u32) -> [u8; 4] {
        let off = ((y * pm.width() + x) * 4) as usize;
        let d = pm.data();
        [d[off], d[off + 1], d[off + 2], d[off + 3]]
    }

    /// 测试 1：纯色背景上擦除红点，重建结果每通道误差 <= 2。
    #[test]
    fn solid_background_dot_reconstructs_within_2_per_channel() {
        let bg = [64u8, 148, 212, 255];
        let mut pm = Pixmap::new(80, 80).unwrap();
        pm.fill(tiny_skia::Color::from_rgba8(bg[0], bg[1], bg[2], bg[3]));

        let mut mask = vec![0u8; 80 * 80];
        for y in 34..46u32 {
            for x in 34..46u32 {
                let dx = x as i32 - 40;
                let dy = y as i32 - 40;
                if dx * dx + dy * dy <= 25 {
                    set_px(&mut pm, x, y, [240, 20, 20, 255]);
                    mask[(y * 80 + x) as usize] = 255;
                }
            }
        }

        inpaint_mask(&mut pm, &mask, 80, 80, 5);

        for y in 34..46u32 {
            for x in 34..46u32 {
                if mask[(y * 80 + x) as usize] > 0 {
                    let got = get_px(&pm, x, y);
                    for c in 0..4 {
                        let diff = (got[c] as i32 - bg[c] as i32).abs();
                        assert!(diff <= 2, "({x},{y}) 通道 {c} 误差过大：got={got:?} bg={bg:?}");
                    }
                }
            }
        }
    }

    /// 测试 2：水平线性渐变上擦除黑色竖条，重建结果平滑延续线性渐变（平均误差 < 8）。
    #[test]
    fn linear_horizontal_gradient_reconstructs_smoothly() {
        let (w, h) = (100u32, 64u32);
        let grad_at = |x: u32| -> [u8; 4] {
            let r = (30 + x * 2).min(255) as u8;
            let g = (220u32.saturating_sub(x)).min(255) as u8;
            let b = (80 + x).min(255) as u8;
            [r, g, b, 255]
        };

        let mut pm = Pixmap::new(w, h).unwrap();
        for y in 0..h {
            for x in 0..w {
                set_px(&mut pm, x, y, grad_at(x));
            }
        }

        // 在中央绘制一条 22px 宽的深色遮挡条（同时触发两级粗到细金字塔路径）
        let (bx, by, bw, bh) = (39i32, 12i32, 22i32, 40i32);
        for y in by..(by + bh) {
            for x in bx..(bx + bw) {
                set_px(&mut pm, x as u32, y as u32, [10, 10, 10, 255]);
            }
        }

        inpaint_rect(&mut pm, bx, by, bw, bh);

        let mut err_sum = 0f64;
        let mut count = 0usize;
        for y in by..(by + bh) {
            for x in bx..(bx + bw) {
                let got = get_px(&pm, x as u32, y as u32);
                let exp = grad_at(x as u32);
                for c in 0..3 {
                    err_sum += (got[c] as i32 - exp[c] as i32).abs() as f64;
                    count += 1;
                }
            }
        }
        let mean_err = err_sum / count as f64;
        assert!(mean_err < 8.0, "线性渐变修复平均误差过大：{mean_err:.2}");
    }

    /// 测试 3：单点、空笔迹、越界坐标、零半径等边界输入绝不 panic。
    #[test]
    fn edge_case_strokes_and_rects_never_panic() {
        let mut pm = Pixmap::new(64, 64).unwrap();
        pm.fill(tiny_skia::Color::from_rgba8(120, 120, 120, 255));

        inpaint_stroke(&mut pm, &[], 8.0);
        inpaint_stroke(&mut pm, &[(32.0, 32.0)], 6.0);
        inpaint_stroke(&mut pm, &[(32.0, 32.0)], 0.0);
        inpaint_stroke(&mut pm, &[(32.0, 32.0)], -4.0);
        inpaint_stroke(&mut pm, &[(-100.0, -100.0), (-50.0, -50.0)], 10.0);
        inpaint_stroke(&mut pm, &[(500.0, 500.0), (600.0, 600.0)], 10.0);
        inpaint_stroke(&mut pm, &[(f32::NAN, 10.0)], 8.0);

        inpaint_rect(&mut pm, -20, -20, 5, 5);
        inpaint_rect(&mut pm, 100, 100, 10, 10);
        inpaint_rect(&mut pm, 10, 10, 0, 10);

        // 尺寸不匹配的 mask 安全忽略
        inpaint_mask(&mut pm, &[1, 2, 3], 64, 64, 5);
        inpaint_mask(&mut pm, &vec![0u8; 64 * 64], 64, 64, 5);
    }

    #[test]
    fn draft_preview_guard_supports_nesting_and_restores_flag() {
        assert!(!is_draft_preview());
        {
            let _outer = DraftPreviewGuard::enter();
            assert!(is_draft_preview());
            {
                let _inner = DraftPreviewGuard::enter();
                assert!(is_draft_preview());
            }
            assert!(is_draft_preview(), "内层守卫释放后外层仍须保持预览态");
        }
        assert!(!is_draft_preview(), "所有守卫释放后须恢复为非预览态");
    }

    #[test]
    fn migan_context_crop_expands_clamps_and_rejects_oversized_holes() {
        // 1) 普通中央小洞扩展到至少 256x256 并居中包含遮罩
        let c1 = compute_migan_crop(1920, 1080, (900, 500, 940, 540)).expect("应生成上下文裁切");
        assert_eq!(c1, (792, 392, 256, 256));

        // 2) 贴近左上角与右下角时严格夹紧画布并完整覆盖遮罩
        let tl = compute_migan_crop(1920, 1080, (0, 0, 30, 30)).unwrap();
        assert_eq!(tl, (0, 0, 256, 256));
        let br = compute_migan_crop(1920, 1080, (1880, 1040, 1920, 1080)).unwrap();
        assert_eq!(br, (1664, 824, 256, 256));

        // 3) 小画布夹紧到画布自身尺寸
        let small = compute_migan_crop(120, 80, (20, 20, 50, 50)).unwrap();
        assert_eq!(small, (0, 0, 120, 80));

        // 4) 大洞按 max(bw*2, bh*2) 扩展并受 1024 上限约束
        let big = compute_migan_crop(2560, 1440, (500, 300, 900, 600)).unwrap();
        assert_eq!((big.2, big.3), (800, 800));
        assert!(big.0 <= 500 && big.0 + big.2 >= 900);
        assert!(big.1 <= 300 && big.1 + big.3 >= 600);

        // 5) 超过 1024 单边的大洞交由多尺度 Telea 金字塔处理
        assert_eq!(compute_migan_crop(2560, 1440, (0, 0, 1200, 400)), None);
        assert_eq!(compute_migan_crop(0, 100, (0, 0, 10, 10)), None);
    }

    #[test]
    fn migan_lru_cache_hits_promotes_and_evicts_least_recently_used() {
        let mut cache = VecDeque::new();
        let k1 = [1u8; 32];
        let k2 = [2u8; 32];
        let k3 = [3u8; 32];
        let k4 = [4u8; 32];

        lru_insert(&mut cache, 3, k1, vec![10]);
        lru_insert(&mut cache, 3, k2, vec![20]);
        lru_insert(&mut cache, 3, k3, vec![30]);
        assert_eq!(cache.len(), 3);

        // 访问 k1 将其提升为最近使用，随后插入 k4 应淘汰最久未用的 k2
        assert_eq!(lru_get(&mut cache, &k1), Some(vec![10]));
        lru_insert(&mut cache, 3, k4, vec![40]);
        assert_eq!(cache.len(), 3);
        assert_eq!(lru_get(&mut cache, &k2), None, "最久未用的 k2 应被淘汰");
        assert_eq!(lru_get(&mut cache, &k1), Some(vec![10]));
        assert_eq!(lru_get(&mut cache, &k3), Some(vec![30]));
        assert_eq!(lru_get(&mut cache, &k4), Some(vec![40]));
    }

    #[test]
    fn composite_migan_preserves_unmasked_and_feathers_1px_boundary() {
        let mut pm = Pixmap::new(10, 10).unwrap();
        pm.fill(tiny_skia::Color::from_rgba8(100, 100, 100, 255));

        // 4x4 居中遮罩 (3..7, 3..7)，外部保持原色，内部替换为 200，边界 1px 羽化约 180
        let mut crop_mask = vec![0u8; 10 * 10];
        for y in 3..7 {
            for x in 3..7 {
                crop_mask[y * 10 + x] = 1;
            }
        }
        let out_rgb = vec![200u8; 10 * 10 * 3];
        composite_migan_result(&mut pm, 0, 0, 10, 10, &crop_mask, &out_rgb);

        assert_eq!(get_px(&pm, 2, 2), [100, 100, 100, 255], "非遮罩像素必须零改动");
        assert_eq!(get_px(&pm, 4, 4), [200, 200, 200, 255], "遮罩内部应精确写入修复色");
        let edge = get_px(&pm, 3, 4);
        assert!(
            (175..=185).contains(&edge[0]),
            "1px 边界像素应平滑羽化（约 180），实际 {edge:?}"
        );
    }

    #[test]
    fn seamless_telea_fallback_works_under_draft_preview_and_missing_model() {
        let bg = [80u8, 160, 200, 255];
        let mut pm = Pixmap::new(64, 64).unwrap();
        pm.fill(tiny_skia::Color::from_rgba8(bg[0], bg[1], bg[2], bg[3]));
        for y in 26..38 {
            for x in 26..38 {
                set_px(&mut pm, x, y, [220, 30, 30, 255]);
            }
        }
        {
            let _draft = DraftPreviewGuard::enter();
            inpaint_rect(&mut pm, 26, 26, 12, 12);
        }
        let center = get_px(&pm, 32, 32);
        for c in 0..3 {
            assert!(
                (center[c] as i32 - bg[c] as i32).abs() <= 4,
                "草稿预览 Telea 回退应还原底色：got={center:?} bg={bg:?}"
            );
        }
    }
}
