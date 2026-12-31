// SPDX-License-Identifier: GPL-3.0-only
//! 动图贴图解码与逐帧播放（GIF / 动画 WebP）：
//! - GIF 使用 `gif` 解码器并完整处理 `Keep` / `Background` / `Previous` 帧处置合成；
//! - WebP 使用 `image_webp::WebPDecoder::read_frame` 逐帧读取动画时长与像素；
//! - 安全限额：最多 240 帧、解码总内存不超过 64 MiB；静态贴图不注册任何定时器（待机 0% CPU）。

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek};
use std::path::Path;

use tiny_skia::{IntSize, Pixmap};
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use super::scale;
use super::window::PinWindow;

/// 动图播放定时器 ID（仅动图贴图在未暂停时启用；静态贴图永不触发）。
pub(super) const TIMER_ANIM: usize = 1004;

/// 帧数安全上限，防止超长动图撑爆内存。
pub const MAX_ANIM_FRAMES: usize = 240;
/// 解码后像素缓存总上限（64 MiB）。
pub const MAX_ANIM_BYTES: usize = 64 * 1024 * 1024;
/// 帧延迟钳位范围（毫秒）。
pub const MIN_DELAY_MS: u32 = 20;
pub const MAX_DELAY_MS: u32 = 2000;
/// GIF 声明延迟为 0 时的默认帧间隔（毫秒）。
const DEFAULT_GIF_DELAY_MS: u32 = 100;

/// 单帧动图数据（预乘 RGBA 像素图 + 延迟毫秒）。
#[derive(Clone)]
pub(super) struct AnimFrame {
    pub(super) raw_premul: Pixmap,
    pub(super) delay_ms: u32,
}

/// 贴图窗口的动图播放状态。
pub(super) struct PinAnim {
    pub(super) frames: Vec<AnimFrame>,
    pub(super) index: usize,
    pub(super) paused: bool,
}

/// 从路径加载静态图或动图：多帧 GIF/WebP 返回 `Animated`，单帧或常规图片返回 `Static`。
pub(super) enum LoadedImage {
    Static(Pixmap),
    Animated(PinAnim),
}

/// 将原始帧延迟（毫秒）钳位到安全范围；0 视为默认 100ms。
pub(super) fn clamp_delay_ms(raw_ms: u32) -> u32 {
    let ms = if raw_ms == 0 { DEFAULT_GIF_DELAY_MS } else { raw_ms };
    ms.clamp(MIN_DELAY_MS, MAX_DELAY_MS)
}

/// 按文件扩展名与文件头加载静态图或动图（支持 PNG / JPG / BMP / WebP / GIF）。
pub(super) fn load_image_from_path(path: &Path) -> Result<LoadedImage, String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    if ext == "gif" {
        return decode_gif_file(path);
    }
    if ext == "webp" {
        return decode_webp_file(path);
    }
    if ext == "png"
        && let Ok(pm) = decode_png_file(path)
    {
        return Ok(LoadedImage::Static(pm));
    }

    // 兜底：通过文件魔数探测 GIF / WebP，避免扩展名不符
    if let Ok(mut f) = File::open(path) {
        let mut head = [0u8; 12];
        if f.read_exact(&mut head).is_ok() {
            if &head[..6] == b"GIF87a" || &head[..6] == b"GIF89a" {
                return decode_gif_file(path);
            }
            if &head[..4] == b"RIFF" && &head[8..12] == b"WEBP" {
                return decode_webp_file(path);
            }
        }
    }

    let pm = decode_static_fallback(path)?;
    Ok(LoadedImage::Static(pm))
}

/// 仅当路径是多帧动画（GIF / 动画 WebP）时返回 `Ok(Some(PinAnim))`，单帧或其它格式返回 `Ok(None)`。
#[allow(dead_code)]
pub(super) fn try_load_animated(path: &Path) -> Result<Option<PinAnim>, String> {
    match load_image_from_path(path)? {
        LoadedImage::Animated(anim) => Ok(Some(anim)),
        LoadedImage::Static(_) => Ok(None),
    }
}

/// 解码 PNG 文件为 straight RGBA `Pixmap`（不依赖 `image` crate 的格式 feature）。
pub(super) fn decode_png_file(path: &Path) -> Result<Pixmap, String> {
    let file = File::open(path).map_err(|e| format!("打开 PNG 失败：{e}"))?;
    let mut dec = png::Decoder::new(BufReader::new(file));
    dec.set_transformations(png::Transformations::normalize_to_color8() | png::Transformations::EXPAND);
    let mut reader = dec.read_info().map_err(|e| format!("读取 PNG 信息失败：{e}"))?;
    let (w, h) = reader.info().size();
    crate::app::shell_menu::validate_image_dimensions(w, h)?;
    let needed = (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| "PNG 尺寸溢出".to_string())?;
    let buf_len = reader.output_buffer_size().unwrap_or(needed);
    let mut raw = vec![0u8; buf_len];
    let info = reader
        .next_frame(&mut raw)
        .map_err(|e| format!("解码 PNG 帧失败：{e}"))?;
    let bytes = &raw[..info.buffer_size()];
    let mut rgba = vec![0u8; needed];
    match info.color_type {
        png::ColorType::Rgba => {
            if bytes.len() < needed {
                return Err("PNG RGBA 像素数据不足".into());
            }
            rgba.copy_from_slice(&bytes[..needed]);
        }
        png::ColorType::Rgb => {
            for (dst, src) in rgba.as_chunks_mut::<4>().0.iter_mut().zip(bytes.as_chunks::<3>().0) {
                dst[0] = src[0];
                dst[1] = src[1];
                dst[2] = src[2];
                dst[3] = 255;
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for (dst, src) in rgba.as_chunks_mut::<4>().0.iter_mut().zip(bytes.as_chunks::<2>().0) {
                dst[0] = src[0];
                dst[1] = src[0];
                dst[2] = src[0];
                dst[3] = src[1];
            }
        }
        png::ColorType::Grayscale => {
            for (dst, &v) in rgba.as_chunks_mut::<4>().0.iter_mut().zip(bytes.iter()) {
                dst[0] = v;
                dst[1] = v;
                dst[2] = v;
                dst[3] = 255;
            }
        }
        other => return Err(format!("不支持的 PNG 色彩类型：{other:?}")),
    }
    let size = IntSize::from_wh(w, h).ok_or_else(|| "PNG 尺寸非法".to_string())?;
    Pixmap::from_vec(rgba, size).ok_or_else(|| "构建 PNG 画布失败".into())
}

fn decode_static_fallback(path: &Path) -> Result<Pixmap, String> {
    let mut reader = image::ImageReader::open(path)
        .map_err(|e| format!("打开图片文件失败：{e}"))?
        .with_guessed_format()
        .map_err(|e| format!("识别图片格式失败：{e}"))?;
    reader.limits(crate::app::shell_menu::image_decode_limits());
    let decoded = reader.decode().map_err(|e| format!("解码图片文件失败：{e}"))?;
    let (w, h) = (decoded.width(), decoded.height());
    crate::app::shell_menu::validate_image_dimensions(w, h)?;
    let img = decoded.to_rgba8();
    let size = IntSize::from_wh(w, h).ok_or_else(|| "图片尺寸非法".to_string())?;
    Pixmap::from_vec(img.into_raw(), size).ok_or_else(|| "构建图像画布失败".into())
}

fn decode_gif_file(path: &Path) -> Result<LoadedImage, String> {
    let file = File::open(path).map_err(|e| format!("打开 GIF 失败：{e}"))?;
    decode_gif_reader(BufReader::new(file))
}

/// 从任意 `Read` 流解码 GIF（带帧处置合成与帧数/内存安全上限），便于单测。
pub(super) fn decode_gif_reader<R: Read>(reader: R) -> Result<LoadedImage, String> {
    let mut opts = gif::DecodeOptions::new();
    opts.set_color_output(gif::ColorOutput::RGBA);
    let mut decoder = opts.read_info(reader).map_err(|e| format!("读取 GIF 头失败：{e}"))?;
    let cw = decoder.width() as u32;
    let ch = decoder.height() as u32;
    if cw == 0 || ch == 0 || cw > 8192 || ch > 8192 {
        return Err(format!("GIF 尺寸非法：{cw}x{ch}"));
    }
    let canvas_len = (cw as usize)
        .checked_mul(ch as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| "GIF 画布大小溢出".to_string())?;
    let mut canvas = vec![0u8; canvas_len];
    let mut frames: Vec<AnimFrame> = Vec::new();
    let mut total_bytes: usize = 0;

    while let Some(frame) = decoder.read_next_frame().map_err(|e| format!("解码 GIF 帧失败：{e}"))? {
        if frames.len() >= MAX_ANIM_FRAMES || total_bytes.saturating_add(canvas_len) > MAX_ANIM_BYTES {
            break;
        }
        let fx = frame.left as u32;
        let fy = frame.top as u32;
        let fw = frame.width as u32;
        let fh = frame.height as u32;

        // 仅当处置方式为 Previous 时先备份将要覆写的画布区域
        let backup = if frame.dispose == gif::DisposalMethod::Previous {
            Some(copy_region(&canvas, cw, ch, fx, fy, fw, fh))
        } else {
            None
        };

        // 合成当前帧：GIF 透明像素 alpha == 0 跳过，不透明像素直接覆写画布
        let src = frame.buffer.as_ref();
        for row in 0..fh {
            let dy = fy + row;
            if dy >= ch {
                break;
            }
            for col in 0..fw {
                let dx = fx + col;
                if dx >= cw {
                    break;
                }
                let so = (row as usize * fw as usize + col as usize) * 4;
                if so + 4 > src.len() {
                    break;
                }
                if src[so + 3] == 0 {
                    continue;
                }
                let doff = (dy as usize * cw as usize + dx as usize) * 4;
                canvas[doff..doff + 4].copy_from_slice(&src[so..so + 4]);
            }
        }

        let premul = scale::premultiply_rgba(&canvas);
        let size = IntSize::from_wh(cw, ch).ok_or_else(|| "GIF 尺寸非法".to_string())?;
        let pm = Pixmap::from_vec(premul, size).ok_or_else(|| "构建 GIF 帧画布失败".to_string())?;
        let delay_ms = clamp_delay_ms(frame.delay as u32 * 10);
        frames.push(AnimFrame {
            raw_premul: pm,
            delay_ms,
        });
        total_bytes += canvas_len;

        // 帧处置：按规范准备下一帧底图
        match frame.dispose {
            gif::DisposalMethod::Any | gif::DisposalMethod::Keep => {}
            gif::DisposalMethod::Background => {
                clear_region(&mut canvas, cw, ch, fx, fy, fw, fh);
            }
            gif::DisposalMethod::Previous => {
                if let Some(saved) = backup {
                    restore_region(&mut canvas, cw, ch, fx, fy, fw, fh, &saved);
                }
            }
        }
    }

    if frames.is_empty() {
        return Err("GIF 未包含有效帧".into());
    }
    if frames.len() == 1 {
        let straight =
            scale::unpremultiply_pixmap(&frames[0].raw_premul).ok_or_else(|| "还原单帧 GIF 像素失败".to_string())?;
        return Ok(LoadedImage::Static(straight));
    }
    Ok(LoadedImage::Animated(PinAnim {
        frames,
        index: 0,
        paused: false,
    }))
}

fn decode_webp_file(path: &Path) -> Result<LoadedImage, String> {
    let file = File::open(path).map_err(|e| format!("打开 WebP 失败：{e}"))?;
    decode_webp_reader(BufReader::new(file))
}

/// 从任意 `BufRead + Seek` 流解码静态或动画 WebP，便于单测。
pub(super) fn decode_webp_reader<R: BufRead + Seek>(reader: R) -> Result<LoadedImage, String> {
    let mut decoder = image_webp::WebPDecoder::new(reader).map_err(|e| format!("读取 WebP 失败：{e}"))?;
    let (w, h) = decoder.dimensions();
    if decoder.is_animated() {
        if w == 0 || h == 0 || w > 8192 || h > 8192 {
            return Err(format!("WebP 动图尺寸非法：{w}x{h}"));
        }
    } else {
        crate::app::shell_menu::validate_image_dimensions(w, h)?;
    }
    let has_alpha = decoder.has_alpha();
    let buf_size = decoder
        .output_buffer_size()
        .ok_or_else(|| "WebP 缓冲区大小溢出".to_string())?;
    let frame_rgba_len = (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| "WebP 画布大小溢出".to_string())?;
    let size = IntSize::from_wh(w, h).ok_or_else(|| "WebP 尺寸非法".to_string())?;

    if !decoder.is_animated() {
        let mut buf = vec![0u8; buf_size];
        decoder
            .read_image(&mut buf)
            .map_err(|e| format!("解码静态 WebP 失败：{e}"))?;
        let rgba = webp_buf_to_rgba(&buf, has_alpha, frame_rgba_len)?;
        let pm = Pixmap::from_vec(rgba, size).ok_or_else(|| "构建 WebP 画布失败".to_string())?;
        return Ok(LoadedImage::Static(pm));
    }

    let mut buf = vec![0u8; buf_size];
    let mut frames: Vec<AnimFrame> = Vec::new();
    let mut total_bytes: usize = 0;

    loop {
        if frames.len() >= MAX_ANIM_FRAMES || total_bytes.saturating_add(frame_rgba_len) > MAX_ANIM_BYTES {
            break;
        }
        match decoder.read_frame(&mut buf) {
            Ok(duration_ms) => {
                let rgba = webp_buf_to_rgba(&buf, has_alpha, frame_rgba_len)?;
                let premul = scale::premultiply_rgba(&rgba);
                let pm = Pixmap::from_vec(premul, size).ok_or_else(|| "构建动画 WebP 帧失败".to_string())?;
                frames.push(AnimFrame {
                    raw_premul: pm,
                    delay_ms: clamp_delay_ms(duration_ms),
                });
                total_bytes += frame_rgba_len;
            }
            Err(image_webp::DecodingError::NoMoreFrames) => break,
            Err(e) => {
                if frames.is_empty() {
                    return Err(format!("解码动画 WebP 失败：{e}"));
                }
                break;
            }
        }
    }

    if frames.is_empty() {
        return Err("动画 WebP 未包含有效帧".into());
    }
    if frames.len() == 1 {
        let straight =
            scale::unpremultiply_pixmap(&frames[0].raw_premul).ok_or_else(|| "还原单帧 WebP 像素失败".to_string())?;
        return Ok(LoadedImage::Static(straight));
    }
    Ok(LoadedImage::Animated(PinAnim {
        frames,
        index: 0,
        paused: false,
    }))
}

fn webp_buf_to_rgba(buf: &[u8], has_alpha: bool, needed: usize) -> Result<Vec<u8>, String> {
    if has_alpha {
        if buf.len() < needed {
            return Err("WebP RGBA 缓冲区不足".into());
        }
        return Ok(buf[..needed].to_vec());
    }
    let mut rgba = vec![0u8; needed];
    for (dst, src) in rgba.as_chunks_mut::<4>().0.iter_mut().zip(buf.as_chunks::<3>().0) {
        dst[0] = src[0];
        dst[1] = src[1];
        dst[2] = src[2];
        dst[3] = 255;
    }
    Ok(rgba)
}

fn copy_region(canvas: &[u8], cw: u32, ch: u32, x: u32, y: u32, w: u32, h: u32) -> Vec<u8> {
    let x1 = (x + w).min(cw);
    let y1 = (y + h).min(ch);
    let rw = x1.saturating_sub(x) as usize;
    let rh = y1.saturating_sub(y) as usize;
    let mut out = vec![0u8; rw * rh * 4];
    for row in 0..rh {
        let src_off = ((y as usize + row) * cw as usize + x as usize) * 4;
        let dst_off = row * rw * 4;
        out[dst_off..dst_off + rw * 4].copy_from_slice(&canvas[src_off..src_off + rw * 4]);
    }
    out
}

fn clear_region(canvas: &mut [u8], cw: u32, ch: u32, x: u32, y: u32, w: u32, h: u32) {
    let x1 = (x + w).min(cw);
    let y1 = (y + h).min(ch);
    let rw = x1.saturating_sub(x) as usize;
    for dy in y..y1 {
        let off = (dy as usize * cw as usize + x as usize) * 4;
        canvas[off..off + rw * 4].fill(0);
    }
}

#[allow(clippy::too_many_arguments)]
fn restore_region(canvas: &mut [u8], cw: u32, ch: u32, x: u32, y: u32, w: u32, h: u32, saved: &[u8]) {
    let x1 = (x + w).min(cw);
    let y1 = (y + h).min(ch);
    let rw = x1.saturating_sub(x) as usize;
    let rh = y1.saturating_sub(y) as usize;
    for row in 0..rh {
        let dst_off = ((y as usize + row) * cw as usize + x as usize) * 4;
        let src_off = row * rw * 4;
        if src_off + rw * 4 <= saved.len() {
            canvas[dst_off..dst_off + rw * 4].copy_from_slice(&saved[src_off..src_off + rw * 4]);
        }
    }
}

impl PinWindow {
    pub(super) fn is_animated(&self) -> bool {
        self.anim.is_some()
    }

    pub(super) fn is_anim_paused(&self) -> bool {
        self.anim.as_ref().is_some_and(|a| a.paused)
    }

    /// 绑定动图帧并启动首次定时器（仅动图调用；静态贴图永不触发）。
    pub(super) fn attach_anim(&mut self, anim: PinAnim) {
        let delay = anim.frames.first().map(|f| f.delay_ms).unwrap_or(100);
        self.anim = Some(anim);
        self.arm_anim_timer(delay);
    }

    pub(super) fn stop_anim(&mut self) {
        self.disarm_anim_timer();
        self.anim = None;
    }

    pub(super) fn arm_anim_timer(&self, delay_ms: u32) {
        let ms = clamp_delay_ms(delay_ms);
        unsafe {
            let _ = SetTimer(Some(self.hwnd()), TIMER_ANIM, ms, None);
        }
    }

    pub(super) fn disarm_anim_timer(&self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_ANIM);
        }
    }

    /// `P` 键 / 右键切换动图暂停或继续播放。
    pub(super) fn toggle_anim_pause(&mut self) {
        let Some(anim) = self.anim.as_mut() else {
            return;
        };
        anim.paused = !anim.paused;
        let paused = anim.paused;
        let delay = anim.frames.get(anim.index).map(|f| f.delay_ms).unwrap_or(100);
        if paused {
            self.disarm_anim_timer();
            self.show_toast("动图已暂停");
        } else {
            self.arm_anim_timer(delay);
            self.show_toast("继续播放动图");
        }
    }

    /// 根据窗口可见性暂停或恢复动图播放定时器（隐藏后 0% CPU，不空转重绘）。
    pub(super) fn sync_anim_visibility(&self, visible: bool) {
        if !visible {
            self.disarm_anim_timer();
        } else if let Some(anim) = self.anim.as_ref()
            && !anim.paused
            && anim.frames.len() > 1
        {
            let delay = anim.frames[anim.index].delay_ms;
            self.arm_anim_timer(delay);
        }
    }

    /// `WM_TIMER(TIMER_ANIM)` 到期：切到下一帧并按该帧延迟重设一次性定时器（窗口隐藏时直接停止）。
    pub(super) fn on_anim_tick(&mut self) {
        self.disarm_anim_timer();
        if unsafe { !windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(self.hwnd()).as_bool() } {
            return;
        }
        let (frame_pm, next_delay) = {
            let Some(anim) = self.anim.as_mut() else {
                return;
            };
            if anim.paused || anim.frames.len() <= 1 {
                return;
            }
            anim.index = (anim.index + 1) % anim.frames.len();
            let f = &anim.frames[anim.index];
            (f.raw_premul.clone(), f.delay_ms)
        };
        self.present_anim_frame(frame_pm);
        self.arm_anim_timer(next_delay);
    }

    /// 将当前动图帧套用已设置的几何变换、色彩滤镜与边框后刷新上屏。
    fn present_anim_frame(&mut self, frame_premul: Pixmap) {
        let mut geo = frame_premul;
        for &op in &self.geo_ops {
            let next = match op {
                super::transform::TransformKind::RotateCw => super::transform::rotate_cw(&geo),
                super::transform::TransformKind::RotateCcw => super::transform::rotate_ccw(&geo),
                super::transform::TransformKind::FlipH => super::transform::flip_h(&geo),
                super::transform::TransformKind::FlipV => super::transform::flip_v(&geo),
            };
            if let Some(n) = next {
                geo = n;
            }
        }
        let Some(raw) = super::fx::apply_color_fx(&geo, &self.fx) else {
            return;
        };
        let Some((orig, next_pad)) = super::border::frame_for_pin(
            &raw,
            self.show_border,
            super::border::min_interactive_frame_px(),
            super::theme_palette(),
        ) else {
            return;
        };
        self.pad = next_pad;
        self.geo_raw = geo;
        self.raw = raw;
        self.original = orig;
        self.text = None;
        if self.is_collapsed() {
            self.rebuild_collapsed_thumbnail();
            return;
        }
        let (w, h) = self.virtual_size();
        if self.apply_virtual_scale_frame(w, h, false) {
            let _ = self.rebind();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// 构造一个带 3 帧与不同处置方式（Keep / Background / Previous）的合成 GIF。
    fn encode_test_gif(frame_count: usize, delay_cs: u16) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut enc = gif::Encoder::new(&mut out, 4, 4, &[]).unwrap();
            enc.set_repeat(gif::Repeat::Infinite).unwrap();
            for i in 0..frame_count {
                let mut pixels = vec![0u8; 4 * 4 * 4];
                for px in pixels.as_chunks_mut::<4>().0 {
                    px[0] = ((i * 60 + 20) % 255) as u8;
                    px[1] = 80;
                    px[2] = 160;
                    px[3] = 255;
                }
                let mut frame = gif::Frame::from_rgba_speed(4, 4, &mut pixels, 10);
                frame.delay = delay_cs;
                frame.dispose = match i % 3 {
                    0 => gif::DisposalMethod::Keep,
                    1 => gif::DisposalMethod::Background,
                    _ => gif::DisposalMethod::Previous,
                };
                enc.write_frame(&frame).unwrap();
            }
        }
        out
    }

    #[test]
    fn delay_clamping_handles_zero_low_and_high() {
        assert_eq!(clamp_delay_ms(0), DEFAULT_GIF_DELAY_MS);
        assert_eq!(clamp_delay_ms(5), MIN_DELAY_MS);
        assert_eq!(clamp_delay_ms(60), 60);
        assert_eq!(clamp_delay_ms(9000), MAX_DELAY_MS);
    }

    #[test]
    fn decode_multiframe_gif_preserves_frames_and_delays() {
        let bytes = encode_test_gif(3, 8); // 80ms
        let loaded = decode_gif_reader(Cursor::new(bytes)).expect("3 帧 GIF 应解码成功");
        let LoadedImage::Animated(anim) = loaded else {
            panic!("多帧 GIF 应返回 Animated");
        };
        assert_eq!(anim.frames.len(), 3);
        assert_eq!(anim.index, 0);
        assert!(!anim.paused);
        assert!(anim.frames.iter().all(|f| f.delay_ms == 80));
        // 帧 0 与帧 1 红色通道不同
        assert_ne!(anim.frames[0].raw_premul.data()[0], anim.frames[1].raw_premul.data()[0]);
    }

    #[test]
    fn single_frame_gif_decodes_as_static_with_zero_timer_overhead() {
        let bytes = encode_test_gif(1, 10);
        let loaded = decode_gif_reader(Cursor::new(bytes)).expect("单帧 GIF 应解码成功");
        assert!(matches!(loaded, LoadedImage::Static(pm) if pm.width() == 4 && pm.height() == 4));
    }

    #[test]
    fn gif_disposal_background_and_previous_composite_accurately() {
        // 帧 0: 整幅画红色 (Keep)
        // 帧 1: 左上 2x2 画绿色 (Previous) -> 帧 1 显示红底+绿块，随后恢复为纯红
        // 帧 2: 右下 2x2 画蓝色 (Background) -> 帧 2 左上应仍为红（因帧 1 恢复了 Previous）
        let mut out = Vec::new();
        {
            let mut enc = gif::Encoder::new(&mut out, 4, 4, &[]).unwrap();
            let mut f0_px = [255u8, 0, 0, 255].repeat(16);
            let mut f0 = gif::Frame::from_rgba_speed(4, 4, &mut f0_px, 1);
            f0.delay = 5;
            f0.dispose = gif::DisposalMethod::Keep;
            enc.write_frame(&f0).unwrap();

            let mut f1_px = [0u8, 255, 0, 255].repeat(4);
            let mut f1 = gif::Frame::from_rgba_speed(2, 2, &mut f1_px, 1);
            f1.left = 0;
            f1.top = 0;
            f1.delay = 5;
            f1.dispose = gif::DisposalMethod::Previous;
            enc.write_frame(&f1).unwrap();

            let mut f2_px = [0u8, 0, 255, 255].repeat(4);
            let mut f2 = gif::Frame::from_rgba_speed(2, 2, &mut f2_px, 1);
            f2.left = 2;
            f2.top = 2;
            f2.delay = 5;
            f2.dispose = gif::DisposalMethod::Background;
            enc.write_frame(&f2).unwrap();
        }

        let LoadedImage::Animated(anim) = decode_gif_reader(Cursor::new(out)).unwrap() else {
            panic!("应为动画");
        };
        assert_eq!(anim.frames.len(), 3);
        let px = |fi: usize, x: usize, y: usize| {
            let d = anim.frames[fi].raw_premul.data();
            let o = (y * 4 + x) * 4;
            [d[o], d[o + 1], d[o + 2], d[o + 3]]
        };
        // 帧 1 左上为绿，右下仍为红
        assert!(px(1, 0, 0)[1] > 200);
        assert!(px(1, 3, 3)[0] > 200);
        // 帧 2 左上因帧 1 Previous 处置恢复为红，右下为蓝
        assert!(px(2, 0, 0)[0] > 200 && px(2, 0, 0)[1] < 40);
        assert!(px(2, 3, 3)[2] > 200);
    }

    #[test]
    fn gif_frame_cap_stops_at_max_anim_frames() {
        let bytes = encode_test_gif(MAX_ANIM_FRAMES + 15, 2);
        let LoadedImage::Animated(anim) = decode_gif_reader(Cursor::new(bytes)).unwrap() else {
            panic!("应为动画");
        };
        assert_eq!(anim.frames.len(), MAX_ANIM_FRAMES);
    }

    #[test]
    fn static_webp_roundtrip_decodes_cleanly() {
        let mut src = Pixmap::new(8, 6).unwrap();
        src.fill(tiny_skia::Color::from_rgba8(217, 119, 87, 255));
        let bytes = crate::output::encode_bytes(&src, crate::output::ExportFormat::Webp, 90).unwrap();
        let loaded = decode_webp_reader(Cursor::new(bytes)).expect("静态 WebP 应解码成功");
        let LoadedImage::Static(pm) = loaded else {
            panic!("静态 WebP 不应判定为动画");
        };
        assert_eq!((pm.width(), pm.height()), (8, 6));
        assert_eq!(&pm.data()[0..4], &[217, 119, 87, 255]);
    }

    #[test]
    fn decode_static_fallback_and_png_reject_huge_synthetic_png() {
        let base = std::env::temp_dir().join(format!("loupe-oom-anim-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();

        let huge_path = base.join("huge-30000.png");
        let huge_bytes = crate::app::shell_menu::tests::build_synthetic_huge_header_png(30_000, 30_000);
        std::fs::write(&huge_path, &huge_bytes).unwrap();

        assert!(
            decode_static_fallback(&huge_path).is_err(),
            "decode_static_fallback 必须立即拒绝 30000x30000 PNG"
        );
        assert!(
            decode_png_file(&huge_path).is_err(),
            "decode_png_file 必须立即拒绝 30000x30000 PNG"
        );

        let ok_path = base.join("ok-2x2.png");
        let mut ok_bytes = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut ok_bytes, 2, 2);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc.write_header().unwrap();
            writer.write_image_data(&[255u8; 2 * 2 * 4]).unwrap();
        }
        std::fs::write(&ok_path, &ok_bytes).unwrap();
        let pm = decode_static_fallback(&ok_path).expect("正常 2x2 PNG 应通过 decode_static_fallback 解码");
        assert_eq!((pm.width(), pm.height()), (2, 2));

        let _ = std::fs::remove_dir_all(&base);
    }
}
