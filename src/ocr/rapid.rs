// SPDX-License-Identifier: GPL-3.0-only
//! PP-OCRv5 / PP-OCRv6 本地 ONNX 推理封装（rapidocr-core）：
//! - 自动识别模型目录中已安装的最高规格模型集（PP-OCRv5 Server > PP-OCRv6 Small > PP-OCRv5 Mobile）；
//! - 启用 `return_tokens = true` 直接取得 CTC token 级像素选框，用于原位精准拖选；
//! - 显卡（DirectML）推理只在 OCR 子进程里启用（见 `worker.rs`）；主进程内只作后备，用不带内存池的 CPU 推理。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, TryLockError};
use std::time::{Duration, Instant};

use rapidocr_core::config::{ExecutionProvider, InferenceOptions, RapidOcrConfig};
use rapidocr_core::model::{ModelCache, ModelSetSpec, PPOCRV5_CH_MOBILE, PPOCRV5_CH_SERVER, PPOCRV6_SMALL};
use rapidocr_core::{OcrCancellationToken, OcrRuntime, RapidOcr, is_cancelled_error};
use tiny_skia::Pixmap;

use super::{CharBox, OcrLine, worker};

/// RapidOCR 识别错误分类。
#[derive(Debug)]
pub enum RapidError {
    MissingModels,
    Cancelled,
    Failed(String),
}

struct CachedEngine {
    dir: PathBuf,
    model_name: &'static str,
    label: String,
    ocr: RapidOcr,
    last_used: Instant,
}

static ENGINE: Mutex<Option<CachedEngine>> = Mutex::new(None);
static GPU_ALLOWED: AtomicBool = AtomicBool::new(false);

/// 允许本进程用显卡推理。只有 OCR 子进程调用：它闲置后整个退出，驱动占的内存才还得干净。
pub fn allow_gpu() {
    GPU_ALLOWED.store(true, Ordering::Relaxed);
}

/// 按优先级在目录中探测完整模型集。
pub fn detect_model_set(dir: &Path) -> Option<(&'static ModelSetSpec, &'static str)> {
    let cache = ModelCache::new(dir);
    let candidates: [(&'static ModelSetSpec, &'static str); 3] = [
        (&PPOCRV5_CH_SERVER, "PP-OCRv5 Server"),
        (&PPOCRV6_SMALL, "PP-OCRv6"),
        (&PPOCRV5_CH_MOBILE, "PP-OCRv5"),
    ];
    for (spec, label) in candidates {
        if cache.missing_assets(spec).is_empty() {
            return Some((spec, label));
        }
    }
    None
}

/// 本进程内的 ONNX 推理会话是否已驻留内存（不阻塞正在进行的识别或预热）。
pub fn is_loaded() -> bool {
    match ENGINE.try_lock() {
        Ok(guard) => guard.is_some(),
        Err(TryLockError::WouldBlock) => true,
        Err(TryLockError::Poisoned(_)) => false,
    }
}

/// 预热离线 OCR：让子进程加载会话并完成显卡着色器首次编译。子进程用不了时不预热，后备引擎用到再加载。
pub fn prewarm(model_dir: &Path) {
    if detect_model_set(model_dir).is_some() {
        worker::prewarm(model_dir);
    }
}

/// 在本进程内加载会话并用 32×32 暖白哑图触发 DirectML 着色器首次编译。
pub fn prewarm_local(model_dir: &Path) -> Result<(), RapidError> {
    let Some((spec, base_label)) = detect_model_set(model_dir) else {
        return Err(RapidError::MissingModels);
    };
    let mut guard = ENGINE.lock().map_err(|_| RapidError::Failed("OCR 引擎锁异常".into()))?;
    let (cached, freshly_created) = ensure_engine(&mut guard, spec, base_label, model_dir)?;
    if freshly_created {
        let dummy = image::RgbImage::from_pixel(32, 32, image::Rgb([250, 249, 245]));
        let cancel = OcrCancellationToken::new();
        let _ = cached.ocr.run_image_cancellable_timed(&dummy, &cancel);
    }
    cached.last_used = Instant::now();
    Ok(())
}

/// 若引擎空闲时长达到 `max_idle`，释放 ONNX/DirectML 会话归还内存与显存。
/// 采用 `try_lock` 绝不阻塞在途推理；实际卸载返回 `true`。
pub fn maybe_unload_idle(max_idle: Duration) -> bool {
    let Ok(mut guard) = ENGINE.try_lock() else {
        return false;
    };
    if guard.as_ref().is_some_and(|c| c.last_used.elapsed() >= max_idle) {
        *guard = None;
        return true;
    }
    false
}

/// 触发分片识别的单边阈值（像素）；超过后拆成带重叠条带再合并坐标，避免整图缩小糊掉小字。
const TILE_TRIGGER: u32 = 3200;
/// 单片目标边长（像素）。
const TILE_SIZE: u32 = 2400;
/// 相邻分片重叠宽度（像素），覆盖多行字高以防切缝拦腰截断文字。
const TILE_OVERLAP: u32 = 240;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TileRect {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
}

/// 执行本地 OCR，返回原始文本行（带逐字符像素包围盒）与引擎展示标签。
/// 优先交给 OCR 子进程；子进程用不了时退回本进程内的 CPU 推理。
/// 单边超过 3200px 的超长/超宽截图自动按 2400px 条带（240px 重叠）分片识别并去重合并。
pub fn recognize_pixmap(
    pixmap: &Pixmap,
    model_dir: &Path,
    cancel: &OcrCancellationToken,
) -> Result<(Vec<OcrLine>, String), RapidError> {
    if detect_model_set(model_dir).is_none() {
        return Err(RapidError::MissingModels);
    }
    let (w, h) = (pixmap.width(), pixmap.height());
    let tiles = plan_tiles(w, h, TILE_TRIGGER, TILE_SIZE, TILE_OVERLAP);
    if tiles.len() <= 1 {
        let rgb = pixmap_to_rgb(pixmap);
        return recognize_rgb(&rgb, model_dir, cancel);
    }
    let mut tile_results: Vec<(TileRect, Vec<OcrLine>)> = Vec::with_capacity(tiles.len());
    let mut engine_label = String::new();
    for tile in tiles {
        if cancel.is_cancelled() {
            return Err(RapidError::Cancelled);
        }
        let rgb = pixmap_tile_to_rgb(pixmap, tile);
        let (lines, label) = recognize_rgb(&rgb, model_dir, cancel)?;
        if engine_label.is_empty() {
            engine_label = label;
        }
        tile_results.push((tile, lines));
    }
    let merged = merge_tile_results(w, h, tile_results);
    Ok((merged, engine_label))
}

fn recognize_rgb(
    rgb: &image::RgbImage,
    model_dir: &Path,
    cancel: &OcrCancellationToken,
) -> Result<(Vec<OcrLine>, String), RapidError> {
    match worker::recognize(rgb, model_dir, cancel) {
        Some(result) => result,
        None => recognize_local(rgb, model_dir, cancel),
    }
}

/// 将单轴长度切分为带重叠的区间 `(origin, len)`；未超阈值时返回整段。
fn axis_tiles(total: u32, trigger: u32, tile: u32, overlap: u32) -> Vec<(u32, u32)> {
    if total == 0 {
        return Vec::new();
    }
    if total <= trigger || tile == 0 {
        return vec![(0, total)];
    }
    let step = tile.saturating_sub(overlap).max(1);
    let mut out = Vec::new();
    let mut pos = 0u32;
    while pos < total {
        let end = (pos + tile).min(total);
        out.push((pos, end - pos));
        if end >= total {
            break;
        }
        pos = pos.saturating_add(step);
    }
    out
}

/// 规划二维分片矩形（竖长图切成水平条带，横长图切成垂直条带）。
fn plan_tiles(w: u32, h: u32, trigger: u32, tile: u32, overlap: u32) -> Vec<TileRect> {
    let xs = axis_tiles(w, trigger, tile, overlap);
    let ys = axis_tiles(h, trigger, tile, overlap);
    let mut out = Vec::with_capacity(xs.len() * ys.len());
    for &(y, th) in &ys {
        for &(x, tw) in &xs {
            out.push(TileRect { x, y, w: tw, h: th });
        }
    }
    out
}

/// 从整张 straight RGBA Pixmap 中裁出单个分片并转成白底合成的 RgbImage，避免为超长图整块分配大缓冲。
fn pixmap_tile_to_rgb(pixmap: &Pixmap, tile: TileRect) -> image::RgbImage {
    let full_w = pixmap.width() as usize;
    let data = pixmap.data();
    let mut buf = Vec::with_capacity((tile.w as usize) * (tile.h as usize) * 3);
    for y in tile.y..(tile.y + tile.h) {
        let row_start = (y as usize * full_w + tile.x as usize) * 4;
        let row_end = row_start + tile.w as usize * 4;
        for px in data[row_start..row_end].as_chunks::<4>().0 {
            let a = px[3] as u16;
            if a == 255 {
                buf.push(px[0]);
                buf.push(px[1]);
                buf.push(px[2]);
            } else {
                let inv = 255 - a;
                buf.push(((px[0] as u16 * a + 255 * inv) / 255) as u8);
                buf.push(((px[1] as u16 * a + 255 * inv) / 255) as u8);
                buf.push(((px[2] as u16 * a + 255 * inv) / 255) as u8);
            }
        }
    }
    image::RgbImage::from_raw(tile.w, tile.h, buf).expect("分片 RGB 尺寸匹配")
}

/// 把分片局部坐标下的文本行（四点框、包围盒与逐字符框）平移回整图坐标系。
fn offset_line(mut line: OcrLine, dx: f32, dy: f32) -> OcrLine {
    for pt in &mut line.quad {
        pt[0] += dx;
        pt[1] += dy;
    }
    line.bbox[0] += dx;
    line.bbox[1] += dy;
    line.bbox[2] += dx;
    line.bbox[3] += dy;
    for ch in &mut line.chars {
        ch.rect[0] += dx;
        ch.rect[1] += dy;
        ch.rect[2] += dx;
        ch.rect[3] += dy;
    }
    line
}

/// 计算文本框距离当前分片「内部切缝」的最小边距（像素）；越远离切缝，文字越不可能被裁断。
fn internal_seam_clearance(local_bbox: [f32; 4], tile: TileRect, img_w: u32, img_h: u32) -> f32 {
    let mut clearance = f32::INFINITY;
    if tile.x > 0 {
        clearance = clearance.min(local_bbox[0].max(0.0));
    }
    if tile.x + tile.w < img_w {
        clearance = clearance.min((tile.w as f32 - local_bbox[2]).max(0.0));
    }
    if tile.y > 0 {
        clearance = clearance.min(local_bbox[1].max(0.0));
    }
    if tile.y + tile.h < img_h {
        clearance = clearance.min((tile.h as f32 - local_bbox[3]).max(0.0));
    }
    clearance
}

struct TiledCandidate {
    tile_idx: usize,
    clearance: f32,
    line: OcrLine,
}

/// 合并多分片识别结果：映射至整图坐标，并对重叠带内的重复/切缝残缺行去重。
fn merge_tile_results(img_w: u32, img_h: u32, tile_results: Vec<(TileRect, Vec<OcrLine>)>) -> Vec<OcrLine> {
    let mut kept: Vec<TiledCandidate> = Vec::new();
    for (tile_idx, (tile, lines)) in tile_results.into_iter().enumerate() {
        let dx = tile.x as f32;
        let dy = tile.y as f32;
        for raw_line in lines {
            let clearance = internal_seam_clearance(raw_line.bbox, tile, img_w, img_h);
            let line = offset_line(raw_line, dx, dy);
            let cand = TiledCandidate {
                tile_idx,
                clearance,
                line,
            };
            if let Some(pos) = kept
                .iter()
                .position(|ex| ex.tile_idx != tile_idx && is_overlap_duplicate(&cand, ex))
            {
                if prefer_candidate(&cand, &kept[pos]) {
                    kept[pos] = cand;
                }
            } else {
                kept.push(cand);
            }
        }
    }
    kept.into_iter().map(|c| c.line).collect()
}

fn is_overlap_duplicate(a: &TiledCandidate, b: &TiledCandidate) -> bool {
    let ab = a.line.bbox;
    let bb = b.line.bbox;
    let ix0 = ab[0].max(bb[0]);
    let iy0 = ab[1].max(bb[1]);
    let ix1 = ab[2].min(bb[2]);
    let iy1 = ab[3].min(bb[3]);
    let iw = (ix1 - ix0).max(0.0);
    let ih = (iy1 - iy0).max(0.0);
    if iw <= 0.0 || ih <= 0.0 {
        return false;
    }
    let aw = (ab[2] - ab[0]).max(1.0);
    let ah = (ab[3] - ab[1]).max(1.0);
    let bw = (bb[2] - bb[0]).max(1.0);
    let bh = (bb[3] - bb[1]).max(1.0);
    let inter = iw * ih;
    let union = (aw * ah + bw * bh - inter).max(1.0);
    let iou = inter / union;
    let v_ov = ih / ah.min(bh);
    let h_ov = iw / aw.min(bw);
    let matched_text = texts_similar(&a.line.text, &b.line.text);
    if iou >= 0.45 && (matched_text || v_ov >= 0.7) {
        return true;
    }
    v_ov >= 0.55 && h_ov >= 0.55 && (matched_text || a.clearance.min(b.clearance) < 24.0)
}

fn texts_similar(a: &str, b: &str) -> bool {
    let na: String = a.chars().filter(|c| !c.is_whitespace()).collect();
    let nb: String = b.chars().filter(|c| !c.is_whitespace()).collect();
    if na.is_empty() || nb.is_empty() {
        return false;
    }
    if na == nb || na.contains(&nb) || nb.contains(&na) {
        return true;
    }
    let (short, long) = if na.chars().count() <= nb.chars().count() {
        (&na, &nb)
    } else {
        (&nb, &na)
    };
    let short_len = short.chars().count();
    let common = short.chars().filter(|&c| long.contains(c)).count();
    common * 5 >= short_len * 3
}

fn prefer_candidate(new: &TiledCandidate, old: &TiledCandidate) -> bool {
    // 紧贴内部切缝（<48px）的候选容易被腰斩，优先保留远离切缝的完整版本；
    // 两者均远离切缝时，优先完整文本与更高置信度。
    const SAFE_MARGIN: f32 = 48.0;
    let new_safe = new.clearance >= SAFE_MARGIN;
    let old_safe = old.clearance >= SAFE_MARGIN;
    if new_safe != old_safe {
        return new_safe;
    }
    if !new_safe && (new.clearance - old.clearance).abs() > 8.0 {
        return new.clearance > old.clearance;
    }
    let na: String = new.line.text.chars().filter(|c| !c.is_whitespace()).collect();
    let nb: String = old.line.text.chars().filter(|c| !c.is_whitespace()).collect();
    if na != nb {
        if na.contains(&nb) {
            return true;
        }
        if nb.contains(&na) {
            return false;
        }
    }
    if (new.line.score - old.line.score).abs() > 1e-4 {
        return new.line.score > old.line.score;
    }
    new.clearance > old.clearance
}

/// 在本进程内推理。
pub fn recognize_local(
    rgb: &image::RgbImage,
    model_dir: &Path,
    cancel: &OcrCancellationToken,
) -> Result<(Vec<OcrLine>, String), RapidError> {
    let Some((spec, base_label)) = detect_model_set(model_dir) else {
        return Err(RapidError::MissingModels);
    };
    let mut guard = ENGINE.lock().map_err(|_| RapidError::Failed("OCR 引擎锁异常".into()))?;
    let (cached, _) = ensure_engine(&mut guard, spec, base_label, model_dir)?;
    if !GPU_ALLOWED.load(Ordering::Relaxed) {
        super::notify_local_fallback_used();
    }
    cached.last_used = Instant::now();
    let timed = cached.ocr.run_image_cancellable_timed(rgb, cancel).map_err(|e| {
        if is_cancelled_error(&e) {
            RapidError::Cancelled
        } else {
            RapidError::Failed(format!("OCR 推理失败：{e}"))
        }
    })?;
    cached.last_used = Instant::now();
    let lines = timed
        .output
        .lines
        .into_iter()
        .filter(|l| !l.text.trim().is_empty())
        .map(convert_line)
        .collect();
    Ok((lines, cached.label.clone()))
}

fn ensure_engine<'a>(
    guard: &'a mut Option<CachedEngine>,
    spec: &'static ModelSetSpec,
    base_label: &'static str,
    model_dir: &Path,
) -> Result<(&'a mut CachedEngine, bool), RapidError> {
    let need_init = match guard.as_ref() {
        Some(cached) => cached.dir != model_dir || cached.model_name != spec.name,
        None => true,
    };
    if need_init {
        let (ocr, provider_tag) = build_runner(spec, model_dir)?;
        *guard = Some(CachedEngine {
            dir: model_dir.to_path_buf(),
            model_name: spec.name,
            label: format!("{base_label} · {provider_tag}"),
            ocr,
            last_used: Instant::now(),
        });
    }
    Ok((guard.as_mut().expect("已初始化"), need_init))
}

/// 在模型目录或可执行文件旁定位 `onnxruntime.dll`。
pub fn find_ort_dylib(model_dir: &Path) -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("ORT_DYLIB_PATH").filter(|v| !v.is_empty()) {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Some(pb);
        }
    }
    let in_models = model_dir.join("onnxruntime.dll");
    if in_models.is_file() {
        return Some(in_models);
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(p) = exe.parent().map(|d| d.join("onnxruntime.dll"))
        && p.is_file()
    {
        return Some(p);
    }
    None
}

/// 创建 RapidOcr 实例：动态加载 `onnxruntime.dll`；允许显卡时优先 DirectML，失败或不允许时用多线程 CPU。
fn build_runner(spec: &ModelSetSpec, dir: &Path) -> Result<(RapidOcr, &'static str), RapidError> {
    let runtime = match find_ort_dylib(dir) {
        Some(dll) => OcrRuntime::load_from(&dll)
            .map_err(|e| RapidError::Failed(format!("加载 ONNX Runtime 失败（{}）：{e}", dll.display())))?,
        None => OcrRuntime::new().map_err(|_| RapidError::MissingModels)?,
    };

    let mut base_cfg = spec.config(dir);
    // 桌面截图几乎恒为正向，关闭 0°/180° 方向分类器可消除约 2s 的 DirectML 首次编译开销，
    // 同时避免短文本误翻；确需旋转时贴图窗口已有 R/V 快捷变换。
    base_cfg.pipeline.use_cls = false;
    base_cfg.text_score = 0.45;
    apply_screen_tuning(&mut base_cfg);

    let threads = std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, 8))
        .unwrap_or(4);

    let gpu = GPU_ALLOWED.load(Ordering::Relaxed);
    // 1) 优先尝试 DirectML（需要 parallel_execution = false）
    if gpu {
        let dml_cfg = with_provider(&base_cfg, ExecutionProvider::DirectMl, threads, true);
        if let Ok(ocr) = RapidOcr::new_with_runtime(dml_cfg, &runtime) {
            return Ok((ocr, "DirectML"));
        }
    }

    // 2) 多线程 CPU。内存池实测让常驻从约 55 MB 涨到约 850 MB，只在用完即退的子进程里开
    let cpu_cfg = with_provider(&base_cfg, ExecutionProvider::Cpu, threads, gpu);
    let ocr = RapidOcr::new_with_runtime(cpu_cfg, &runtime)
        .map_err(|e| RapidError::Failed(format!("初始化离线 OCR 引擎失败：{e}")))?;
    Ok((ocr, "CPU"))
}

/// 针对屏幕截图的两处调整，均按实测定：
/// - 模型默认把短边放大到 736 再检测；屏幕文字本来就清晰，放大只让检测慢三到五倍，准确率不变。
/// - 整图上限从 2400 提到 4096：2560×1440 的整屏先缩小再识别，实测 50 行只认对 37 行，不缩是 47 行。
fn apply_screen_tuning(cfg: &mut RapidOcrConfig) {
    cfg.max_side_len = 4096;
    if let Some(det) = cfg.det.as_mut() {
        det.limit_side_len = 32;
    }
    if let Some(rec) = cfg.rec.as_mut() {
        rec.return_tokens = true;
    }
}

fn with_provider(cfg: &RapidOcrConfig, provider: ExecutionProvider, threads: usize, arena: bool) -> RapidOcrConfig {
    cfg.clone().with_inference_options(
        InferenceOptions::new()
            .with_intra_threads(threads)
            .with_inter_threads(1)
            .with_parallel_execution(false)
            .with_cpu_mem_arena(arena)
            .with_execution_provider(provider),
    )
}

/// straight RGBA Pixmap → RgbImage（透明像素按白底合成，提升黑字透明贴图识别率）。
fn pixmap_to_rgb(pixmap: &Pixmap) -> image::RgbImage {
    let (w, h) = (pixmap.width(), pixmap.height());
    let mut buf = Vec::with_capacity((w as usize) * (h as usize) * 3);
    for px in pixmap.data().as_chunks::<4>().0 {
        let a = px[3] as u16;
        if a == 255 {
            buf.push(px[0]);
            buf.push(px[1]);
            buf.push(px[2]);
        } else {
            let inv = 255 - a;
            buf.push(((px[0] as u16 * a + 255 * inv) / 255) as u8);
            buf.push(((px[1] as u16 * a + 255 * inv) / 255) as u8);
            buf.push(((px[2] as u16 * a + 255 * inv) / 255) as u8);
        }
    }
    image::RgbImage::from_raw(w, h, buf).expect("RGB 尺寸匹配")
}

/// 将 rapidocr-core 输出行转换为内部 `OcrLine`，优先采用真实 CTC token 对齐框。
fn convert_line(line: rapidocr_core::types::OcrLine) -> OcrLine {
    let quad = line.bbox.points;
    let bbox = quad_bbox(&quad);
    let chars = line
        .text_alignment
        .as_ref()
        .and_then(|al| build_char_boxes_from_tokens(&line.text, &al.tokens))
        .unwrap_or_else(|| build_char_boxes_weighted(&line.text, bbox));
    OcrLine {
        text: line.text,
        quad,
        bbox,
        chars,
        score: line.score,
        same_row_as_prev: false,
        row_gap_px: 0.0,
        paragraph: 0,
    }
}

/// 基于 CTC token 映射的真实像素选框构造逐字符框（多字符 token 内部按字宽权重细分）。
fn build_char_boxes_from_tokens(text: &str, tokens: &[rapidocr_core::types::OcrToken]) -> Option<Vec<CharBox>> {
    if tokens.is_empty() || text.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(text.chars().count());
    let mut cursor = 0usize;
    for tok in tokens {
        let r = &tok.text_range;
        if r.start > r.end || r.end > text.len() || !text.is_char_boundary(r.start) || !text.is_char_boundary(r.end) {
            return None;
        }
        // token 间若有空隙则放弃 token 对齐，退回整行加权插值
        if r.start != cursor {
            return None;
        }
        let slice = &text[r.clone()];
        let rect = quad_bbox(&tok.bbox.points);
        let sub = subdivide_chars(slice, r.start, rect);
        out.extend(sub);
        cursor = r.end;
    }
    (cursor == text.len() && !out.is_empty()).then_some(out)
}

/// 无 token 对齐时按字符视觉宽度权重在行包围盒内插值。
pub(crate) fn build_char_boxes_weighted(text: &str, bbox: [f32; 4]) -> Vec<CharBox> {
    subdivide_chars(text, 0, bbox)
}

fn subdivide_chars(slice: &str, base_byte: usize, rect: [f32; 4]) -> Vec<CharBox> {
    let items: Vec<(usize, usize, f32)> = slice
        .char_indices()
        .map(|(i, c)| (base_byte + i, base_byte + i + c.len_utf8(), char_weight(c)))
        .collect();
    let total: f32 = items.iter().map(|it| it.2).sum::<f32>().max(0.001);
    let w = (rect[2] - rect[0]).max(1.0);
    let h = (rect[3] - rect[1]).max(1.0);
    let has_cjk = slice.chars().any(|c| {
        matches!(
            c as u32,
            0x3040..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0xAC00..=0xD7AF
        )
    });
    let vertical = items.len() > 1 && h > w * 1.4 && has_cjk;
    let mut acc = 0.0f32;
    let mut out = Vec::with_capacity(items.len());
    for (start, end, wt) in items {
        if vertical {
            let y0 = rect[1] + h * (acc / total);
            acc += wt;
            let y1 = rect[1] + h * (acc / total);
            out.push(CharBox {
                byte_start: start,
                byte_end: end,
                rect: [rect[0], y0, rect[2], y1.max(y0 + 1.0)],
            });
        } else {
            let x0 = rect[0] + w * (acc / total);
            acc += wt;
            let x1 = rect[0] + w * (acc / total);
            out.push(CharBox {
                byte_start: start,
                byte_end: end,
                rect: [x0, rect[1], x1.max(x0 + 1.0), rect[3]],
            });
        }
    }
    out
}

fn char_weight(c: char) -> f32 {
    if c.is_ascii() {
        match c {
            ' ' | 'i' | 'l' | 'I' | '.' | ',' | ':' | ';' | '!' | '|' | '\'' => 0.34,
            'W' | 'M' | 'm' | 'w' => 0.80,
            'A'..='Z' | '0'..='9' => 0.62,
            _ => 0.52,
        }
    } else {
        1.0
    }
}

pub(crate) fn quad_bbox(pts: &[[f32; 2]; 4]) -> [f32; 4] {
    let mut x0 = f32::INFINITY;
    let mut y0 = f32::INFINITY;
    let mut x1 = f32::NEG_INFINITY;
    let mut y1 = f32::NEG_INFINITY;
    for [x, y] in pts {
        x0 = x0.min(*x);
        y0 = y0.min(*y);
        x1 = x1.max(*x);
        y1 = y1.max(*y);
    }
    [x0, y0, x1, y1]
}

#[cfg(test)]
mod bench_tests {
    use super::*;
    use crate::editor::Point;
    use crate::render::text::{self as dwrite, FontSpec};

    #[test]
    fn maybe_unload_idle_returns_false_when_unloaded() {
        // 未加载引擎时立即返回 false，且不阻塞
        assert!(!maybe_unload_idle(Duration::ZERO));
    }

    fn make_test_line(text: &str, bbox: [f32; 4], score: f32) -> OcrLine {
        OcrLine {
            text: text.into(),
            quad: [
                [bbox[0], bbox[1]],
                [bbox[2], bbox[1]],
                [bbox[2], bbox[3]],
                [bbox[0], bbox[3]],
            ],
            bbox,
            chars: build_char_boxes_weighted(text, bbox),
            score,
            same_row_as_prev: false,
            row_gap_px: 0.0,
            paragraph: 0,
        }
    }

    #[test]
    fn plan_tiles_skips_normal_and_splits_tall_and_wide_images() {
        // 未超 3200px 单边不切分
        assert_eq!(
            plan_tiles(2560, 1440, TILE_TRIGGER, TILE_SIZE, TILE_OVERLAP),
            vec![TileRect {
                x: 0,
                y: 0,
                w: 2560,
                h: 1440
            }]
        );

        // 竖向长截图（1000x7000）切出 4 段水平条带，每段重叠 240px
        let tall = plan_tiles(1000, 7000, TILE_TRIGGER, TILE_SIZE, TILE_OVERLAP);
        assert_eq!(tall.len(), 4);
        assert_eq!(
            tall[0],
            TileRect {
                x: 0,
                y: 0,
                w: 1000,
                h: 2400
            }
        );
        assert_eq!(
            tall[1],
            TileRect {
                x: 0,
                y: 2160,
                w: 1000,
                h: 2400
            }
        );
        assert_eq!(
            tall[2],
            TileRect {
                x: 0,
                y: 4320,
                w: 1000,
                h: 2400
            }
        );
        assert_eq!(
            tall[3],
            TileRect {
                x: 0,
                y: 6480,
                w: 1000,
                h: 520
            }
        );

        // 横向长截图（5000x900）切出 3 段垂直条带
        let wide = plan_tiles(5000, 900, TILE_TRIGGER, TILE_SIZE, TILE_OVERLAP);
        assert_eq!(wide.len(), 3);
        assert_eq!(
            wide[0],
            TileRect {
                x: 0,
                y: 0,
                w: 2400,
                h: 900
            }
        );
        assert_eq!(
            wide[1],
            TileRect {
                x: 2160,
                y: 0,
                w: 2400,
                h: 900
            }
        );
        assert_eq!(
            wide[2],
            TileRect {
                x: 4320,
                y: 0,
                w: 680,
                h: 900
            }
        );
    }

    #[test]
    fn merge_tile_results_remaps_coords_and_deduplicates_overlap_band() {
        let t0 = TileRect {
            x: 0,
            y: 0,
            w: 1000,
            h: 2400,
        };
        let t1 = TileRect {
            x: 0,
            y: 2160,
            w: 1000,
            h: 2400,
        };
        // t0 顶部普通行、重叠带中完整行（靠下切缝仅 5px，被腰斩风险高）、以及 t1 中远离切缝的完整同位行
        let top_line = make_test_line("第一页标题", [40.0, 100.0, 260.0, 130.0], 0.96);
        let seam_clipped = make_test_line("重叠带残", [40.0, 2375.0, 220.0, 2398.0], 0.99);
        // 对应 t1 局部坐标 y = 2375 - 2160 = 215..240，远离上切缝 215px
        let seam_intact = make_test_line("重叠带完整正文", [40.0, 215.0, 300.0, 240.0], 0.93);
        // 另一条同时在两片都远离切缝的行，应保留高置信度版本
        let mid_low = make_test_line("共用行测试", [40.0, 2260.0, 240.0, 2288.0], 0.85);
        let mid_high = make_test_line("共用行测试", [41.0, 100.0, 241.0, 128.0], 0.97);
        // t1 独有下行
        let bottom_line = make_test_line("第二页结尾", [40.0, 1200.0, 260.0, 1230.0], 0.95);

        let merged = merge_tile_results(
            1000,
            4560,
            vec![
                (t0, vec![top_line, mid_low, seam_clipped]),
                (t1, vec![mid_high, seam_intact, bottom_line]),
            ],
        );

        assert_eq!(merged.len(), 4, "重叠带两对重复行应合并为 2 行，加上各自独有行共 4 行");
        assert_eq!(merged[0].text, "第一页标题");
        assert_eq!(merged[0].bbox, [40.0, 100.0, 260.0, 130.0]);

        // 共用行按更高置信度保留 t1 版本，且坐标已偏移 +2160
        assert_eq!(merged[1].text, "共用行测试");
        assert!((merged[1].score - 0.97).abs() < 1e-5);
        assert_eq!(merged[1].bbox, [41.0, 2260.0, 241.0, 2288.0]);
        assert_eq!(merged[1].quad[0], [41.0, 2260.0]);
        assert!((merged[1].chars[0].rect[1] - 2260.0).abs() < 1e-4);

        // 切缝处的残缺行应被 t1 的完整行替代，且坐标映射到 2375..2400
        assert_eq!(merged[2].text, "重叠带完整正文");
        assert_eq!(merged[2].bbox, [40.0, 2375.0, 300.0, 2400.0]);

        // 下方独有行正确映射到 3360..3390
        assert_eq!(merged[3].text, "第二页结尾");
        assert_eq!(merged[3].bbox, [40.0, 3360.0, 260.0, 3390.0]);
        assert!((merged[3].chars[0].rect[1] - 3360.0).abs() < 1e-4);
    }

    #[test]
    fn pixmap_tile_to_rgb_extracts_exact_subregion() {
        let mut pm = Pixmap::new(6, 6).unwrap();
        pm.fill(tiny_skia::Color::from_rgba8(10, 20, 30, 255));
        // 在 (2, 3) 写入亮红像素
        let idx = (3 * 6 + 2) * 4;
        pm.data_mut()[idx..idx + 4].copy_from_slice(&[200, 50, 60, 255]);
        let tile = TileRect { x: 2, y: 3, w: 3, h: 2 };
        let rgb = pixmap_tile_to_rgb(&pm, tile);
        assert_eq!(rgb.dimensions(), (3, 2));
        assert_eq!(rgb.get_pixel(0, 0).0, [200, 50, 60]);
        assert_eq!(rgb.get_pixel(1, 0).0, [10, 20, 30]);
    }

    /// 实测 DirectML 与多线程 CPU 的冷/热启动耗时，用真实数据决定默认后端。
    #[test]
    #[ignore]
    fn benchmark_cpu_vs_directml() {
        let dir = crate::ocr::model_dir();
        let (spec, _) = detect_model_set(&dir).expect("模型应已就位");
        let dll = find_ort_dylib(&dir).expect("onnxruntime.dll 应已就位");
        let runtime = OcrRuntime::load_from(&dll).expect("加载 ORT");

        let mut pm = Pixmap::new(720, 320).unwrap();
        pm.fill(tiny_skia::Color::from_rgba8(250, 249, 245, 255));
        let ink = [20, 20, 19, 255];
        dwrite::draw(
            &mut pm,
            Point::new(36.0, 28.0),
            "Loupe 本地离线识别测试",
            &FontSpec::display(24.0),
            ink,
            tiny_skia::Transform::identity(),
        );
        dwrite::draw(
            &mut pm,
            Point::new(36.0, 82.0),
            "支持 PP-OCRv5 中文与 English 混排，",
            &FontSpec::ui(18.0),
            ink,
            tiny_skia::Transform::identity(),
        );
        dwrite::draw(
            &mut pm,
            Point::new(36.0, 110.0),
            "自动合并折行段落且不插入多余空格。",
            &FontSpec::ui(18.0),
            ink,
            tiny_skia::Transform::identity(),
        );
        dwrite::draw(
            &mut pm,
            Point::new(36.0, 166.0),
            "项目主页 https://example.com/loupe",
            &FontSpec::ui(18.0),
            ink,
            tiny_skia::Transform::identity(),
        );
        let rgb = pixmap_to_rgb(&pm);
        let cancel = OcrCancellationToken::new();
        let threads = std::thread::available_parallelism()
            .map(|n| n.get().clamp(2, 8))
            .unwrap_or(4);

        for (name, provider, use_cls) in [
            ("CPU + cls", ExecutionProvider::Cpu, true),
            ("CPU (no cls)", ExecutionProvider::Cpu, false),
            ("DirectML + cls", ExecutionProvider::DirectMl, true),
            ("DirectML (no cls)", ExecutionProvider::DirectMl, false),
        ] {
            let t_init = std::time::Instant::now();
            let mut cfg = spec.config(&dir);
            cfg.pipeline.use_cls = use_cls;
            cfg.text_score = 0.45;
            apply_screen_tuning(&mut cfg);
            let cfg = with_provider(&cfg, provider, threads, true);
            let mut runner = match RapidOcr::new_with_runtime(cfg, &runtime) {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("[{name}] init failed: {e}");
                    continue;
                }
            };
            let init_ms = t_init.elapsed().as_millis();
            let t1 = std::time::Instant::now();
            let r1 = runner.run_image_cancellable_timed(&rgb, &cancel).unwrap();
            let run1_ms = t1.elapsed().as_millis();
            let t2 = std::time::Instant::now();
            let r2 = runner.run_image_cancellable_timed(&rgb, &cancel).unwrap();
            let run2_ms = t2.elapsed().as_millis();
            eprintln!(
                "[{name} (threads={threads})] init={init_ms}ms | run1={run1_ms}ms | run2={run2_ms}ms | lines={} (det={:.0}ms rec={:.0}ms)",
                r2.output.lines.len(),
                r2.timings.det_inference_ms,
                r2.timings.rec_inference_ms
            );
            assert!(!r1.output.lines.is_empty());
        }
    }

    #[repr(C)]
    #[derive(Default)]
    struct MemCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set: usize,
        working_set: usize,
        quota_peak_paged: usize,
        quota_paged: usize,
        quota_peak_nonpaged: usize,
        quota_nonpaged: usize,
        pagefile: usize,
        peak_pagefile: usize,
        private_usage: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn K32GetProcessMemoryInfo(process: isize, counters: *mut MemCounters, cb: u32) -> i32;
        fn GetCurrentProcess() -> isize;
    }

    /// 返回（私有提交, 工作集），单位 MB。
    fn mem_mb() -> (usize, usize) {
        let mut c = MemCounters {
            cb: size_of::<MemCounters>() as u32,
            ..Default::default()
        };
        unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
        (c.private_usage >> 20, c.working_set >> 20)
    }

    fn text_page(w: u32, h: u32) -> (image::RgbImage, Vec<String>) {
        let font: f32 = std::env::var("LOUPE_OCR_FONT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(16.0);
        let mut pm = Pixmap::new(w, h).unwrap();
        pm.fill(tiny_skia::Color::from_rgba8(250, 249, 245, 255));
        let mut y = 16.0;
        let mut i = 0;
        let mut expect = Vec::new();
        while y + font * 1.5 < h as f32 {
            let text = format!("第{i}行Loupe本地离线识别memory混排文本0123456789");
            dwrite::draw(
                &mut pm,
                Point::new(20.0, y),
                &text,
                &FontSpec::ui(font),
                [20, 20, 19, 255],
                tiny_skia::Transform::identity(),
            );
            expect.push(text);
            y += (font * 1.75).round();
            i += 1;
        }
        (pixmap_to_rgb(&pm), expect)
    }

    /// 量一种后端的内存：加载后、连跑多种尺寸后、释放后。每种后端单独起进程，数字互不污染：
    /// `$env:LOUPE_OCR_BENCH='dml'`（或 `cpu`）后 `cargo test -- --ignored benchmark_ocr_memory --nocapture`。
    #[test]
    #[ignore]
    fn benchmark_ocr_memory() {
        let dml = std::env::var("LOUPE_OCR_BENCH").is_ok_and(|v| v == "dml");
        let threads: usize = std::env::var("LOUPE_OCR_THREADS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(
                std::thread::available_parallelism()
                    .map(|n| n.get().clamp(2, 8))
                    .unwrap_or(4),
            );
        let arena = std::env::var("LOUPE_OCR_ARENA").map_or(true, |v| v != "0");
        let provider = if dml {
            ExecutionProvider::DirectMl
        } else {
            ExecutionProvider::Cpu
        };
        let dir = crate::ocr::model_dir();
        let (spec, _) = detect_model_set(&dir).expect("模型应已就位");
        let dll = find_ort_dylib(&dir).expect("onnxruntime.dll 应已就位");
        let report = |stage: &str| {
            let (private, ws) = mem_mb();
            eprintln!(
                "[{}] {stage:<28} private={private:>5} MB  ws={ws:>5} MB",
                if dml { "DirectML" } else { "CPU" }
            );
        };
        report("起始");
        let runtime = OcrRuntime::load_from(&dll).expect("加载 ORT");
        let mut cfg = spec.config(&dir);
        cfg.pipeline.use_cls = false;
        cfg.text_score = 0.45;
        cfg.max_side_len = std::env::var("LOUPE_OCR_MAX_SIDE")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(2400);
        if let Some(rec) = cfg.rec.as_mut() {
            rec.return_tokens = true;
            if let Some(b) = std::env::var("LOUPE_OCR_BATCH").ok().and_then(|v| v.parse().ok()) {
                rec.batch_size = b;
            }
            eprintln!("rec batch={} shape={:?}", rec.batch_size, rec.image_shape);
        }
        if let Some(det) = cfg.det.as_mut() {
            if let Some(v) = std::env::var("LOUPE_OCR_DET_MIN").ok().and_then(|v| v.parse().ok()) {
                det.limit_side_len = v;
            }
            eprintln!(
                "det limit={} {:?} {:?}",
                det.limit_side_len, det.limit_type, det.input_limits
            );
        }
        let cfg = cfg.with_inference_options(
            InferenceOptions::new()
                .with_intra_threads(threads)
                .with_inter_threads(1)
                .with_parallel_execution(false)
                .with_cpu_mem_arena(arena)
                .with_execution_provider(provider),
        );
        let t = Instant::now();
        let mut runner = RapidOcr::new_with_runtime(cfg, &runtime).expect("初始化");
        report(&format!("加载会话 {}ms", t.elapsed().as_millis()));
        let cancel = OcrCancellationToken::new();
        for (w, h) in [
            (32, 32),
            (720, 320),
            (1280, 720),
            (903, 517),
            (1920, 1080),
            (640, 1400),
            (2560, 1440),
            (1111, 333),
        ] {
            let (img, expect) = text_page(w, h);
            let t = Instant::now();
            let r = runner.run_image_cancellable_timed(&img, &cancel).unwrap();
            let first = t.elapsed().as_millis();
            let t = Instant::now();
            let r2 = runner.run_image_cancellable_timed(&img, &cancel).unwrap();
            report(&format!(
                "{w}x{h} {first}/{}ms {}行",
                t.elapsed().as_millis(),
                r.output.lines.len()
            ));
            let got: Vec<String> = r2.output.lines.iter().map(|l| l.text.replace(' ', "")).collect();
            let exact = expect.iter().filter(|e| got.contains(e)).count();
            eprintln!(
                "    准确 {exact}/{}  det={:.0}ms rec={:.0}ms",
                expect.len(),
                r2.timings.det_preprocess_ms + r2.timings.det_inference_ms + r2.timings.det_postprocess_ms,
                r2.timings.rec_inference_ms
            );
        }
        drop(runner);
        report("释放会话");
        drop(runtime);
        std::thread::sleep(Duration::from_secs(2));
        report("释放后 2 秒");
    }
}
