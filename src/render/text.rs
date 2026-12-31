// SPDX-License-Identifier: GPL-3.0-only
//! DirectWrite 文本测量与栅格化：`measure` 得到文字尺寸（写入对象测量缓存），
//! `draw` 把文本栅格化进 tiny_skia 像素图。
//!
//! 渲染路径：IDWriteTextLayout 布局 → 自定义 `IDWriteTextRenderer` 接收纵向字形 →
//! `IDWriteBitmapRenderTarget` 栅格化进内存 DIB（黑字白底）→ 反色取覆盖度与目标色混合。
//! 全程纯 CPU、无窗口依赖；DirectWrite 初始化失败时返回估算测量并静默跳过绘制（不崩溃）。

use std::sync::{Arc, Mutex};

use tiny_skia::{Pixmap, Transform};
use windows::Win32::Foundation::COLORREF;
use windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_METRICS;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Gdi::{DeleteDC, GdiFlush, HDC, PatBlt, WHITENESS};
use windows::core::{BOOL, IUnknown, PCWSTR, Ref, Result, implement, w};

pub use super::text_role::{FontRole, FontWeight};
use crate::editor::{Kind, Point};

/// 默认字体族（与对象模型同源；Win10/11 自带中文字体）。
pub const DEFAULT_FAMILY: &str = crate::editor::DEFAULT_FONT_FAMILY;
/// 布局构造的宽高上限：单行文本，禁止自动换行。
const MAX_LAYOUT: f32 = 100_000.0;
/// DirectWrite 测量与栅格化缓存容量上限（LRU 淘汰，杜绝内存泄漏）。
const TEXT_CACHE_CAPACITY: usize = 128;
/// 单条缓存允许的最大字符串字节数与位图像素数（超大段落跳过缓存）。
const TEXT_CACHE_MAX_BYTES: usize = 256;
const TEXT_CACHE_MAX_PIXELS: u64 = 262_144;

/// 字体规格：族名 + 字号 + 字重/斜体 + 可选 UI 排版角色（构造函数在 `text_role`）。
#[derive(Clone, Debug, PartialEq)]
pub struct FontSpec {
    pub family: Arc<str>,
    pub size: f32,
    pub bold: bool,
    pub italic: bool,
    pub weight: FontWeight,
    pub role: Option<FontRole>,
}

/// FNV-1a 64 位字符串哈希，用于缓存键快速过滤。
fn fnv1a_64(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in s.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn role_tag(role: Option<FontRole>) -> u8 {
    match role {
        None => 0,
        Some(FontRole::DisplaySerif) => 1,
        Some(FontRole::UiSans) => 2,
        Some(FontRole::Mono) => 3,
    }
}

fn weight_bits(spec: &FontSpec) -> u16 {
    if spec.bold {
        DWRITE_FONT_WEIGHT_BOLD.0 as u16
    } else {
        spec.weight.to_dwrite().0 as u16
    }
}

/// DirectWrite 布局与栅格化缓存键。
#[derive(Clone, Debug, PartialEq, Eq)]
struct TextCacheKey {
    text_hash: u64,
    font_size_bits: u32,
    max_width_bits: u32,
    weight: u16,
    italic: bool,
    role: u8,
    min_pad: u32,
    color_rgba: [u8; 4],
    font_name: Arc<str>,
    text: Box<str>,
}

impl TextCacheKey {
    fn new(text: &str, spec: &FontSpec, min_pad: u32, color_rgba: [u8; 4], max_width: f32) -> Self {
        Self {
            text_hash: fnv1a_64(text),
            font_size_bits: spec.size.to_bits(),
            max_width_bits: max_width.to_bits(),
            weight: weight_bits(spec),
            italic: spec.italic,
            role: role_tag(spec.role),
            min_pad,
            color_rgba,
            font_name: spec.family.clone(),
            text: text.into(),
        }
    }

    fn matches(
        &self,
        text: &str,
        text_hash: u64,
        spec: &FontSpec,
        min_pad: u32,
        color_rgba: [u8; 4],
        max_width_bits: u32,
    ) -> bool {
        self.text_hash == text_hash
            && self.font_size_bits == spec.size.to_bits()
            && self.max_width_bits == max_width_bits
            && self.weight == weight_bits(spec)
            && self.italic == spec.italic
            && self.role == role_tag(spec.role)
            && self.min_pad == min_pad
            && self.color_rgba == color_rgba
            && self.font_name.as_ref() == spec.family.as_ref()
            && self.text.as_ref() == text
    }
}

/// 有界 LRU 缓存（最大 `cap` 条；命中移至队尾，满时淘汰队首最久未用项）。
struct BoundedLru<V> {
    cap: usize,
    entries: Vec<(TextCacheKey, V)>,
    hits: u64,
    misses: u64,
}

impl<V: Clone> BoundedLru<V> {
    const fn new(cap: usize) -> Self {
        Self {
            cap,
            entries: Vec::new(),
            hits: 0,
            misses: 0,
        }
    }

    fn get(&mut self, text: &str, spec: &FontSpec, min_pad: u32, color_rgba: [u8; 4], max_width: f32) -> Option<V> {
        let hash = fnv1a_64(text);
        let max_w_bits = max_width.to_bits();
        if let Some(pos) = self
            .entries
            .iter()
            .rposition(|(k, _)| k.matches(text, hash, spec, min_pad, color_rgba, max_w_bits))
        {
            self.hits += 1;
            let val = self.entries[pos].1.clone();
            if pos + 1 < self.entries.len() {
                let item = self.entries.remove(pos);
                self.entries.push(item);
            }
            Some(val)
        } else {
            self.misses += 1;
            None
        }
    }

    fn insert(&mut self, key: TextCacheKey, val: V) {
        if let Some(pos) = self.entries.iter().position(|(k, _)| *k == key) {
            self.entries.remove(pos);
        } else if self.entries.len() >= self.cap && self.cap > 0 {
            self.entries.remove(0);
        }
        if self.cap > 0 {
            self.entries.push((key, val));
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    fn stats(&self) -> (u64, u64) {
        (self.hits, self.misses)
    }

    #[cfg(test)]
    fn clear(&mut self) {
        self.entries.clear();
        self.hits = 0;
        self.misses = 0;
    }
}

/// 缓存的单次栅格化结果（黑字白底覆盖度缓冲，跨文字颜色复用）。
#[derive(Clone)]
struct CachedRaster {
    pad: u32,
    cw: u32,
    ch: u32,
    pixels: Arc<[u8]>,
}

static MEASURE_CACHE: Mutex<BoundedLru<(f32, f32)>> = Mutex::new(BoundedLru::new(TEXT_CACHE_CAPACITY));
static RASTER_CACHE: Mutex<BoundedLru<CachedRaster>> = Mutex::new(BoundedLru::new(TEXT_CACHE_CAPACITY));

/// 共享工厂缓存（DWrite SHARED 工厂线程安全，`IDWriteFactory` 实现了 Send+Sync）。
pub(crate) fn factory() -> Option<&'static IDWriteFactory> {
    static F: std::sync::OnceLock<Option<IDWriteFactory>> = std::sync::OnceLock::new();
    F.get_or_init(|| unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).ok() })
        .as_ref()
}

/// 共享高质量灰阶渲染参数（NATURAL_SYMMETRIC + FLAT 零 ClearType 彩边涂抹，彻底解决小字发虚与偏灰）。
fn crisp_rendering_params(f: &IDWriteFactory) -> Option<IDWriteRenderingParams> {
    static PARAMS: std::sync::OnceLock<Option<IDWriteRenderingParams>> = std::sync::OnceLock::new();
    PARAMS
        .get_or_init(|| unsafe {
            f.CreateCustomRenderingParams(
                1.8,
                0.45,
                0.0,
                DWRITE_PIXEL_GEOMETRY_FLAT,
                DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC,
            )
            .ok()
            .or_else(|| f.CreateRenderingParams().ok())
        })
        .clone()
}

fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// 宽字符串（尾部补 NUL）。
/// **必须**用于传给 `CreateTextFormat` 的字体族名：DirectWrite 不接收长度参数，
/// 只按 NUL 结尾读取；缺 NUL 会读到缓冲区之后的堆内存，导致字体名解析到垃圾
/// （表现为「换了字体却渲染成默认字体」），空串还会直接访问越界崩溃。
fn wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// DirectWrite 不可用时的估算（供 bounds 使用，保证不崩溃）。
fn approx(text: &str, font_size: f32) -> (f32, f32) {
    let n = text.encode_utf16().count() as f32;
    ((n * font_size * 0.9 + font_size).max(1.0), font_size * 1.4)
}

fn create_format(f: &IDWriteFactory, spec: &FontSpec) -> Option<IDWriteTextFormat> {
    let family = wide_z(&spec.family);
    let weight = if spec.bold {
        DWRITE_FONT_WEIGHT_BOLD
    } else {
        spec.weight.to_dwrite()
    };
    let style = if spec.italic {
        DWRITE_FONT_STYLE_ITALIC
    } else {
        DWRITE_FONT_STYLE_NORMAL
    };
    let fmt = unsafe {
        f.CreateTextFormat(
            PCWSTR(family.as_ptr()),
            None,
            weight,
            style,
            DWRITE_FONT_STRETCH_NORMAL,
            spec.size,
            w!("zh-CN"),
        )
    }
    .ok()?;
    super::text_role::apply_fallback(&fmt, spec.role);
    Some(fmt)
}

/// 测量文本尺寸（物理像素，单行）。命中内置有界缓存时直接返回，失败时给估算值。
pub fn measure(text: &str, spec: &FontSpec) -> (f32, f32) {
    let cacheable = text.len() <= TEXT_CACHE_MAX_BYTES;
    if cacheable
        && let Ok(mut cache) = MEASURE_CACHE.lock()
        && let Some(hit) = cache.get(text, spec, 0, [0, 0, 0, 0], MAX_LAYOUT)
    {
        return hit;
    }
    let result = measure_uncached(text, spec);
    if cacheable && let Ok(mut cache) = MEASURE_CACHE.lock() {
        cache.insert(TextCacheKey::new(text, spec, 0, [0, 0, 0, 0], MAX_LAYOUT), result);
    }
    result
}

fn measure_uncached(text: &str, spec: &FontSpec) -> (f32, f32) {
    let Some(f) = factory() else {
        return approx(text, spec.size);
    };
    let Some(format) = create_format(f, spec) else {
        return approx(text, spec.size);
    };
    let Ok(layout) = (unsafe { f.CreateTextLayout(&utf16(text), &format, MAX_LAYOUT, MAX_LAYOUT) }) else {
        return approx(text, spec.size);
    };
    let mut m = DWRITE_TEXT_METRICS::default();
    if unsafe { layout.GetMetrics(&mut m) }.is_ok() {
        // 多行（\n 换行）时 width 为布局宽度（最长行），height 为总行高
        return (m.width.max(1.0), m.height.max(1.0));
    }
    approx(text, spec.size)
}

/// 重测受字号影响的几何缓存（字号 / 字体 / 编号变化后调用）。
/// 文本对象重算测量尺寸；序号标记重算徽标圆半径；其余对象无操作。
pub fn remeasure(kind: &mut Kind) {
    match kind {
        Kind::Text {
            text,
            font_size,
            font_family,
            bold,
            italic,
            size,
            ..
        } => {
            *size = measure(text, &FontSpec::from_parts(font_family, *font_size, *bold, *italic));
        }
        Kind::Number {
            mark,
            font_size,
            radius,
            format,
            ..
        } => {
            *radius = super::number_radius_formatted(*font_size, *mark, *format);
        }
        _ => {}
    }
}

/// 自定义文字器：只把字形转发给位图渲染目标（黑字白底），忽略下划线/删除线。
// 实现目标为 `Renderer_Impl`（windows-implement 0.60 约定），字段经 `this` 访问。
#[implement(IDWriteTextRenderer)]
struct Renderer {
    target: IDWriteBitmapRenderTarget,
    params: IDWriteRenderingParams,
}

impl IDWritePixelSnapping_Impl for Renderer_Impl {
    fn IsPixelSnappingDisabled(&self, _: *const core::ffi::c_void) -> Result<BOOL> {
        Ok(false.into())
    }

    fn GetCurrentTransform(&self, _: *const core::ffi::c_void, transform: *mut DWRITE_MATRIX) -> Result<()> {
        unsafe {
            *transform = DWRITE_MATRIX {
                m11: 1.0,
                m12: 0.0,
                m21: 0.0,
                m22: 1.0,
                dx: 0.0,
                dy: 0.0,
            };
        }
        Ok(())
    }

    fn GetPixelsPerDip(&self, _: *const core::ffi::c_void) -> Result<f32> {
        Ok(1.0)
    }
}

impl IDWriteTextRenderer_Impl for Renderer_Impl {
    fn DrawGlyphRun(
        &self,
        _ctx: *const core::ffi::c_void,
        x: f32,
        y: f32,
        mode: DWRITE_MEASURING_MODE,
        run: *const DWRITE_GLYPH_RUN,
        _desc: *const DWRITE_GLYPH_RUN_DESCRIPTION,
        _effect: Ref<IUnknown>,
    ) -> Result<()> {
        unsafe {
            self.this
                .target
                .DrawGlyphRun(x, y, mode, run, &self.this.params, COLORREF(0), None)
        }?;
        Ok(())
    }

    fn DrawUnderline(
        &self,
        _: *const core::ffi::c_void,
        _: f32,
        _: f32,
        _: *const DWRITE_UNDERLINE,
        _: Ref<IUnknown>,
    ) -> Result<()> {
        Ok(())
    }

    fn DrawStrikethrough(
        &self,
        _: *const core::ffi::c_void,
        _: f32,
        _: f32,
        _: *const DWRITE_STRIKETHROUGH,
        _: Ref<IUnknown>,
    ) -> Result<()> {
        Ok(())
    }

    fn DrawInlineObject(
        &self,
        _: *const core::ffi::c_void,
        _: f32,
        _: f32,
        _: Ref<IDWriteInlineObject>,
        _: BOOL,
        _: BOOL,
        _: Ref<IUnknown>,
    ) -> Result<()> {
        Ok(())
    }
}

/// 单次 DirectWrite 栅格化文本到内存 DIB（带 128 项有界 LRU 缓存），返回 `(pad, cw, ch, bgrx_pixels)`（黑字白底）。
fn rasterize(text: &str, spec: &FontSpec, min_pad: u32) -> Option<CachedRaster> {
    if text.is_empty() {
        return None;
    }
    let cacheable = text.len() <= TEXT_CACHE_MAX_BYTES;
    if cacheable
        && let Ok(mut cache) = RASTER_CACHE.lock()
        && let Some(hit) = cache.get(text, spec, min_pad, [0, 0, 0, 0], MAX_LAYOUT)
    {
        return Some(hit);
    }
    let f = factory()?;
    let (w, h) = measure(text, spec);
    let pad = (crate::editor::text::pad(spec.size).ceil() as u32).max(min_pad);
    let cw = (w.ceil() as u32 + pad * 2).max(4);
    let ch = (h.ceil() as u32 + pad * 2).max(4);

    // 仅创建轻量模板 DC（不选入额外 DIB），结束时由 RAII 守卫唯一释放，杜绝 GDI 句柄泄漏
    let dc = super::text_bitmap::create_template_dc()?;
    struct DcGuard(HDC);
    impl Drop for DcGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = DeleteDC(self.0);
            }
        }
    }
    let _dc_guard = DcGuard(dc);
    let target = unsafe {
        f.GetGdiInterop()
            .and_then(|i| i.CreateBitmapRenderTarget(Some(dc), cw, ch))
    }
    .ok()?;
    if unsafe { target.SetPixelsPerDip(1.0) }.is_err() {
        return None;
    }
    // 渲染目标的内存 DC：白化 + 读回共用这一个句柄
    let rt_dc = unsafe { target.GetMemoryDC() };
    unsafe {
        let _ = PatBlt(rt_dc, 0, 0, cw as i32, ch as i32, WHITENESS);
    }
    let (Some(format), Some(params)) = (create_format(f, spec), crisp_rendering_params(f)) else {
        return None;
    };
    let Ok(layout) = (unsafe { f.CreateTextLayout(&utf16(text), &format, MAX_LAYOUT, MAX_LAYOUT) }) else {
        return None;
    };
    let renderer = Renderer { target, params };
    let renderer: IDWriteTextRenderer = renderer.into();
    // origin 取 (pad, pad)：字形在 DIB 中相对四周内边距居中，blend 时映射回 pos 即为文字左上角
    if unsafe { layout.Draw(None, &renderer, pad as f32, pad as f32) }.is_err() {
        return None;
    }
    let _ = unsafe { GdiFlush() };
    // 字形绘制在 render target 内部位图上，用 GetDIBits 读回像素
    let px = super::text_bitmap::read_glyphs(rt_dc, cw, ch);
    let buf = px?;
    let entry = CachedRaster {
        pad,
        cw,
        ch,
        pixels: Arc::from(buf),
    };
    if cacheable
        && u64::from(cw) * u64::from(ch) <= TEXT_CACHE_MAX_PIXELS
        && let Ok(mut cache) = RASTER_CACHE.lock()
    {
        cache.insert(
            TextCacheKey::new(text, spec, min_pad, [0, 0, 0, 0], MAX_LAYOUT),
            entry.clone(),
        );
    }
    Some(entry)
}

/// 栅格化文本并混合进 `pixmap`（`tr` 用于导出烘焙的坐标平移）。
/// `pos` 为文字左上角。供 UI 标签（工具栏 / 设置 / OCR / 放大镜等）使用，无外描边。
pub(crate) fn draw(pixmap: &mut Pixmap, pos: Point, text: &str, spec: &FontSpec, color: [u8; 4], tr: Transform) {
    let Some(r) = rasterize(text, spec, 0) else {
        return;
    };
    super::text_bitmap::blend_glyphs(pixmap, tr, pos, r.pad, r.cw, r.ch, &r.pixels, color);
}

/// 按主墨色相对亮度（BT.709）选取高对比外描边色：
/// 深/中/饱和墨色用暖象牙白 `#FAF9F5`，浅/白/明黄墨色（相对亮度 > 0.72）用深暖炭墨 `#141413`。
fn contrast_outline_color(ink: [u8; 4]) -> [u8; 4] {
    let lum = (0.2126 * ink[0] as f32 + 0.7152 * ink[1] as f32 + 0.0722 * ink[2] as f32) / 255.0;
    let mut outline = if lum > 0.72 {
        [20, 20, 19, 220]
    } else {
        [250, 249, 245, 235]
    };
    outline[3] = ((outline[3] as u32 * ink[3] as u32) / 255) as u8;
    outline
}

/// 对黑字白底 BGRX 字形做抗锯齿圆形核膨胀，返回单通道外描边覆盖度（0..=255）。
fn dilate_glyph_mask(px: &[u8], cw: u32, ch: u32, radius: f32) -> Vec<u8> {
    let ri = (radius + 0.999).floor() as i32;
    let mut kernel: Vec<(i32, i32, u32)> = Vec::new();
    for dy in -ri..=ri {
        for dx in -ri..=ri {
            let dist = ((dx * dx + dy * dy) as f32).sqrt();
            let weight = (radius + 1.0 - dist).clamp(0.0, 1.0);
            if weight > 0.0 {
                kernel.push((dx, dy, (weight * 255.0).round() as u32));
            }
        }
    }
    let (w, h) = (cw as i32, ch as i32);
    let stride = cw as usize * 4;
    let mut dilated = vec![0u8; cw as usize * ch as usize];
    for y in 0..h {
        let row = y as usize * stride;
        for x in 0..w {
            let off = row + x as usize * 4;
            // 取 B/G/R 三通道均值消除 ClearType 子像素水平偏心，使四周描边均匀对称
            let avg = (px[off] as u32 + px[off + 1] as u32 + px[off + 2] as u32) / 3;
            let cov = 255 - avg;
            if cov == 0 {
                continue;
            }
            for &(dx, dy, kw) in &kernel {
                let nx = x + dx;
                let ny = y + dy;
                if nx >= 0 && ny >= 0 && nx < w && ny < h {
                    let v = ((cov * kw + 127) / 255) as u8;
                    let dst = &mut dilated[ny as usize * cw as usize + nx as usize];
                    if v > *dst {
                        *dst = v;
                    }
                }
            }
        }
    }
    dilated
}

/// 按单通道覆盖度缓冲混合外描边进目标像素图（坐标变换与混合语义对齐 `text_bitmap::blend_glyphs`）。
#[allow(clippy::too_many_arguments)]
fn blend_alpha_mask(
    pixmap: &mut Pixmap,
    tr: Transform,
    pos: Point,
    pad: u32,
    cw: u32,
    ch: u32,
    mask: &[u8],
    color: [u8; 4],
) {
    let (pw, ph) = (pixmap.width() as i32, pixmap.height() as i32);
    let ox = pos.x - pad as f32;
    let oy = pos.y - pad as f32;
    let data = pixmap.data_mut();
    for y in 0..ch {
        let sy = oy + y as f32;
        let row = y as usize * cw as usize;
        for x in 0..cw {
            let cov = mask[row + x as usize];
            if cov == 0 {
                continue;
            }
            let sx = ox + x as f32;
            let tx = (tr.sx * sx + tr.kx * sy + tr.tx).round() as i32;
            let ty = (tr.ky * sx + tr.sy * sy + tr.ty).round() as i32;
            if tx < 0 || ty < 0 || tx >= pw || ty >= ph {
                continue;
            }
            let off = (ty as usize * pw as usize + tx as usize) * 4;
            super::text_bitmap::blend_one(&mut data[off..off + 4], color, cov);
        }
    }
}

/// 文本标注统一绘制入口：支持可选 Claude Editorial 卡片底框（`card_bg`）与高对比外描边（`outlined`）。
#[allow(clippy::too_many_arguments)]
pub fn draw_styled_text(
    pixmap: &mut Pixmap,
    pos: Point,
    text: &str,
    spec: &FontSpec,
    size: (f32, f32),
    color: [u8; 4],
    card_bg: bool,
    outlined: bool,
    transform: Transform,
) {
    if card_bg && !text.is_empty() {
        let (tw, th) = if size.0 > 0.5 && size.1 > 0.5 {
            size
        } else {
            measure(text, spec)
        };
        let pad = crate::editor::text::pad(spec.size).max(4.0);
        let x0 = pos.x - pad;
        let y0 = pos.y - pad * 0.75;
        let x1 = pos.x + tw + pad;
        let y1 = pos.y + th + pad * 0.75;
        let radius = (spec.size * 0.28).clamp(5.0, 12.0);
        let lum = (0.2126 * color[0] as f32 + 0.7152 * color[1] as f32 + 0.0722 * color[2] as f32) / 255.0;
        let (mut fill_c, mut border_c) = if lum > 0.62 {
            ([26u8, 26, 24, 224], [250u8, 249, 245, 56])
        } else {
            ([250u8, 249, 245, 236], [20u8, 20, 19, 44])
        };
        fill_c[3] = ((fill_c[3] as u32 * color[3] as u32 + 127) / 255) as u8;
        border_c[3] = ((border_c[3] as u32 * color[3] as u32 + 127) / 255) as u8;
        if let Some(path) = super::rounded_rect_path(x0, y0, x1, y1, radius) {
            pixmap.fill_path(
                &path,
                &super::solid_paint(fill_c),
                tiny_skia::FillRule::Winding,
                transform,
                None,
            );
            let stroke = tiny_skia::Stroke {
                width: 1.0,
                ..Default::default()
            };
            pixmap.stroke_path(&path, &super::solid_paint(border_c), &stroke, transform, None);
        }
    }
    if outlined {
        draw_outlined(pixmap, pos, text, spec, color, transform);
    } else {
        draw(pixmap, pos, text, spec, color, transform);
    }
}

/// 带 PixPin 级高对比外描边的文本绘制（仅用于画布文本标注 `Kind::Text`）：
/// 单次 DirectWrite 栅格化后以圆形核膨胀覆盖度，先合成反色外描边，再叠绘锐利前景字形。
pub fn draw_outlined(
    pixmap: &mut Pixmap,
    pos: Point,
    text: &str,
    spec: &FontSpec,
    color: [u8; 4],
    transform: Transform,
) {
    let radius = (spec.size * 0.065).clamp(1.0, 2.2);
    let min_pad = radius.ceil() as u32 + 1;
    let Some(r) = rasterize(text, spec, min_pad) else {
        return;
    };
    let outline = contrast_outline_color(color);
    let halo = dilate_glyph_mask(&r.pixels, r.cw, r.ch, radius);
    blend_alpha_mask(pixmap, transform, pos, r.pad, r.cw, r.ch, &halo, outline);
    super::text_bitmap::blend_glyphs(pixmap, transform, pos, r.pad, r.cw, r.ch, &r.pixels, color);
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::DirectWrite::DWRITE_FACTORY_TYPE_SHARED;

    fn spec(size: f32) -> FontSpec {
        FontSpec::new(size)
    }

    #[test]
    fn measure_handles_chinese_and_latin() {
        let (w1, h1) = measure("挺好", &spec(24.0));
        let (w2, h2) = measure("ab", &spec(24.0));
        assert!(w1 > 0.0 && h1 > 0.0, "中文测量应非零：{w1}x{h1}");
        assert!(w2 > 0.0, "拉丁字符测量应非零");
        assert!(w1 >= w2, "两个全角字应不窄于两个半角字符");
        assert!((h1 - h2).abs() < 8.0, "同行字号高度应接近：{h1} vs {h2}");
    }

    #[test]
    fn larger_font_measures_larger() {
        let (w1, _) = measure("测试", &spec(16.0));
        let (w2, _) = measure("测试", &spec(48.0));
        assert!(w2 > w1 * 2.0, "字号 3 倍宽度应近似 3 倍：{w1} vs {w2}");
    }

    #[test]
    fn bold_and_italic_render_differently() {
        // 中文粗体在部分字体下字宽略窄，故以「实际栅格化像素」为判据：
        // 粗体笔画更粗（着墨像素更多），斜体字形发生倾斜（像素图不同）
        let ink = |spec: &FontSpec| {
            let mut p = Pixmap::new(160, 60).unwrap();
            p.fill(tiny_skia::Color::from_rgba8(0, 0, 0, 255));
            draw(
                &mut p,
                Point::new(5.0, 5.0),
                "bold Wm 粗",
                spec,
                [255, 255, 255, 255],
                Transform::identity(),
            );
            p.data().as_chunks::<4>().0.iter().filter(|px| px[0] > 100).count()
        };
        let regular = FontSpec::new(24.0);
        let bold = FontSpec {
            bold: true,
            ..regular.clone()
        };
        let italic = FontSpec {
            italic: true,
            ..regular.clone()
        };
        let (r, b, i) = (ink(&regular), ink(&bold), ink(&italic));
        assert!(b > r, "粗体着墨应更多：regular={r} bold={b}");
        assert!(i != r, "斜体字形应与常规不同：regular={r} italic={i}");
    }

    #[test]
    fn different_families_measure_differently() {
        let yahei = FontSpec::new(24.0);
        let serif = FontSpec {
            family: std::sync::Arc::from("SimSun"),
            ..yahei.clone()
        };
        let (w1, _) = measure("字体测量 Family", &yahei);
        let (w2, _) = measure("字体测量 Family", &serif);
        assert!(
            w1 > 0.0 && w2 > 0.0 && (w1 - w2).abs() > 0.5,
            "不同字体族测量应不同：{w1} vs {w2}"
        );
    }

    #[test]
    fn remeasure_updates_text_cache_with_font() {
        let mut kind = Kind::Text {
            pos: Point::new(0.0, 0.0),
            text: std::sync::Arc::from("测量"),
            font_size: 24.0,
            font_family: std::sync::Arc::from(DEFAULT_FAMILY),
            bold: false,
            italic: false,
            card_bg: false,
            outlined: true,
            size: (0.0, 0.0),
        };
        remeasure(&mut kind);
        let Kind::Text { size, .. } = kind else {
            panic!("应仍是文本")
        };
        assert!(size.0 > 0.0 && size.1 > 0.0, "尺寸缓存应被写入：{size:?}");
    }

    #[test]
    fn draw_produces_white_pixels_on_black() {
        let mut p = Pixmap::new(120, 80).unwrap();
        p.fill(tiny_skia::Color::from_rgba8(0, 0, 0, 255));
        draw(
            &mut p,
            Point::new(10.0, 10.0),
            "测试",
            &spec(24.0),
            [255, 255, 255, 255],
            Transform::identity(),
        );
        let any = p.data().as_chunks::<4>().0.iter().any(|px| px[0] > 0);
        assert!(any, "黑底上应绘出白色字形");
    }

    #[test]
    fn draw_translates_with_transform() {
        let mut p = Pixmap::new(200, 100).unwrap();
        p.fill(tiny_skia::Color::from_rgba8(0, 0, 0, 255));
        let tr = Transform::from_translate(50.0, 20.0);
        draw(
            &mut p,
            Point::new(10.0, 10.0),
            "测试",
            &spec(24.0),
            [255, 255, 255, 255],
            tr,
        );
        // 平移后字形应出现在右侧区域（x ≥ 50），原位置（x < 50）应无像素
        let left = p
            .data()
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .filter(|(i, px)| {
                let x = (i % 200) as i32;
                x < 50 && px[0] > 0
            })
            .count();
        let right = p
            .data()
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .filter(|(i, px)| {
                let x = (i % 200) as i32;
                x >= 50 && px[0] > 0
            })
            .count();
        assert_eq!(left, 0, "平移后左侧不应有字形");
        assert!(right > 0, "平移后右侧应有字形");
    }

    /// 未知 / 空字体族名必须回退到默认字体且不得崩溃。
    /// 回归：`CreateTextFormat` 的族名只能按 NUL 结尾读取，缺 NUL 时会读到缓冲区外的堆内存——
    /// 表现为换字体后仍渲染成默认字体，空串还会直接访问越界崩溃。
    #[test]
    fn unknown_or_empty_family_falls_back_without_crashing() {
        let empty = FontSpec {
            family: std::sync::Arc::from(""),
            ..FontSpec::new(24.0)
        };
        let unknown = FontSpec {
            family: std::sync::Arc::from("不存在的字体族名 xyz"),
            ..FontSpec::new(24.0)
        };
        let a = measure("回退测试 Family", &empty);
        let b = measure("回退测试 Family", &unknown);
        assert!(a.0 > 0.0 && b.0 > 0.0);
        assert_eq!(a, b, "未知与空族名应落到同一个默认字体：{a:?} vs {b:?}");
    }

    #[test]
    fn direct_write_factory_available() {
        let f = unsafe { DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED) };
        assert!(f.is_ok(), "桌面会话应能创建 DirectWrite 工厂");
    }

    #[test]
    fn contrast_outline_picks_ivory_for_dark_and_charcoal_for_light() {
        // 深色 / 饱和标注墨色应配暖象牙白外描边
        for ink in [
            [216, 74, 47, 255],  // 陶土红 #D84A2F
            [59, 130, 246, 255], // 天蓝 #3B82F6
            [20, 20, 19, 255],   // 炭墨 #141413
            [34, 197, 94, 255],  // 翠绿 #22C55E
        ] {
            assert_eq!(contrast_outline_color(ink), [250, 249, 245, 235], "ink={ink:?}");
        }
        // 浅色 / 象牙白 / 明黄（相对亮度 > 0.72）应配深暖炭墨外描边
        for ink in [
            [250, 249, 245, 255], // 象牙白 #FAF9F5
            [255, 255, 255, 255], // 纯白
            [253, 216, 53, 255],  // 明黄 #FDD835
        ] {
            assert_eq!(contrast_outline_color(ink), [20, 20, 19, 220], "ink={ink:?}");
        }
    }

    #[test]
    fn draw_outlined_paints_contrast_halo_without_altering_center() {
        let mut bold_spec = spec(28.0);
        bold_spec.bold = true;
        let crimson = [216, 74, 47, 255];

        // 1) 深底 + 陶土红字：字形四周出现暖象牙白描边，字形中心保持纯正陶土红
        let bg = tiny_skia::Color::from_rgba8(24, 24, 24, 255);
        let mut plain = Pixmap::new(120, 80).unwrap();
        plain.fill(bg);
        draw(
            &mut plain,
            Point::new(16.0, 14.0),
            "H",
            &bold_spec,
            crimson,
            Transform::identity(),
        );

        let mut outlined = Pixmap::new(120, 80).unwrap();
        outlined.fill(bg);
        draw_outlined(
            &mut outlined,
            Point::new(16.0, 14.0),
            "H",
            &bold_spec,
            crimson,
            Transform::identity(),
        );

        let mut core_checked = 0usize;
        let mut halo_pixels = 0usize;
        for (p_px, o_px) in plain
            .data()
            .as_chunks::<4>()
            .0
            .iter()
            .zip(outlined.data().as_chunks::<4>().0)
        {
            // 纯前景实心笔画像素：描边不得漂白或改变中心墨色
            if p_px[0] == crimson[0] && p_px[1] == crimson[1] && p_px[2] == crimson[2] {
                assert_eq!(o_px, p_px, "外描边不应改变字形中心前景颜色");
                core_checked += 1;
            }
            // 原先未着墨的深底区域：外描边应绘出明亮的暖象牙白光晕
            if p_px[0] == 24 && p_px[1] == 24 && p_px[2] == 24 && o_px[0] > 140 && o_px[1] > 140 && o_px[2] > 135 {
                halo_pixels += 1;
            }
        }
        assert!(core_checked > 0, "测试字形应包含实心前景中心像素");
        assert!(halo_pixels > 20, "字形周围应绘制高对比象牙白外描边：halo={halo_pixels}");

        // 2) 纯白底 + 白色字：应绘制深暖炭墨外描边使浅色文字清晰可见
        let mut light_bg = Pixmap::new(120, 80).unwrap();
        light_bg.fill(tiny_skia::Color::from_rgba8(255, 255, 255, 255));
        draw_outlined(
            &mut light_bg,
            Point::new(16.0, 14.0),
            "H",
            &bold_spec,
            [255, 255, 255, 255],
            Transform::identity(),
        );
        let dark_halo = light_bg
            .data()
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[0] < 120 && px[1] < 120 && px[2] < 120)
            .count();
        assert!(dark_halo > 20, "白底白字周围应出现深炭墨外描边：dark_halo={dark_halo}");
    }

    #[test]
    fn text_cache_hits_and_evicts_at_bound() {
        let mut lru: BoundedLru<u32> = BoundedLru::new(4);
        let s = FontSpec::ui(13.0);
        for i in 0..4u32 {
            let label = format!("item-{i}");
            assert!(lru.get(&label, &s, 0, [0, 0, 0, 0], MAX_LAYOUT).is_none());
            lru.insert(TextCacheKey::new(&label, &s, 0, [0, 0, 0, 0], MAX_LAYOUT), i);
        }
        assert_eq!(lru.len(), 4);
        // Touch item-0 so item-1 becomes LRU.
        assert_eq!(lru.get("item-0", &s, 0, [0, 0, 0, 0], MAX_LAYOUT), Some(0));
        lru.insert(TextCacheKey::new("item-4", &s, 0, [0, 0, 0, 0], MAX_LAYOUT), 4);
        assert_eq!(lru.len(), 4);
        assert_eq!(
            lru.get("item-1", &s, 0, [0, 0, 0, 0], MAX_LAYOUT),
            None,
            "最久未用项应被淘汰"
        );
        assert_eq!(
            lru.get("item-0", &s, 0, [0, 0, 0, 0], MAX_LAYOUT),
            Some(0),
            "最近命中项应保留"
        );

        // Live global measure + rasterize caches hit and stay bounded <= TEXT_CACHE_CAPACITY.
        let s14 = FontSpec::ui(14.0);
        let first = measure("缓存命中测试", &s14);
        let second = measure("缓存命中测试", &s14);
        assert_eq!(first, second);
        let r1 = rasterize("缓存命中测试", &s14, 0).expect("rasterize");
        let r2 = rasterize("缓存命中测试", &s14, 0).expect("rasterize hit");
        assert!(Arc::ptr_eq(&r1.pixels, &r2.pixels), "重复栅格化应直接复用缓存像素缓冲");

        let mut local_cap: BoundedLru<(f32, f32)> = BoundedLru::new(TEXT_CACHE_CAPACITY);
        for i in 0..(TEXT_CACHE_CAPACITY + 32) {
            let txt = format!("evict-probe-{i}");
            local_cap.insert(
                TextCacheKey::new(&txt, &s14, 0, [0, 0, 0, 0], MAX_LAYOUT),
                (i as f32, 16.0),
            );
        }
        assert_eq!(local_cap.len(), TEXT_CACHE_CAPACITY);
        let (hits, misses) = lru.stats();
        assert!(hits >= 2 && misses >= 5);
        lru.clear();
        assert_eq!(lru.len(), 0);
    }
}
