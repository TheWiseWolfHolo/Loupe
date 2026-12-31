// SPDX-License-Identifier: GPL-3.0-only
//! 贴图编辑：内容屏幕矩形、显示/隐藏、用新内容写回。
//! 从 `window` 拆出的 `PinWindow` 方法，控制单文件规模。

mod objects;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tiny_skia::{IntSize, Pixmap};
use windows::Win32::Foundation::RECT;
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowRect, KillTimer, MB_ICONERROR, MB_OK, SW_HIDE, SW_SHOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_SHOWWINDOW, SetWindowPos, ShowWindow,
};

use crate::editor::{
    ArrowStyle, Badge, BadgeStyle, BlurMode, GRADIENT_STOPS, Gradient, Kind, LineStyle, Object, Point, SerialFormat,
    Style,
};
use crate::render::watermark::WatermarkAnchor;

use super::border;
use super::fx::ColorFx;
use super::scale;
use super::transform::{TransformKind, flip_h, flip_v, rotate_ccw, rotate_cw};
use super::window::PinWindow;
use super::zoom::{MAX_SIDE, SCALE_MAX, SCALE_MIN, TIMER_FINAL};

const PAYLOAD_V2_MAGIC: [u8; 4] = *b"LPV2";
const PAYLOAD_V2_VERSION: u32 = 2;
const PAYLOAD_V2_HEADER_LEN: usize = 32;

/// 贴图编辑写回后的纯像素管线产物（不含 Win32 句柄，便于单测验证无损往返）。
pub(super) struct RebuiltPinImages {
    pub(super) clean_raw: Pixmap,
    pub(super) base_raw: Pixmap,
    pub(super) geo_raw: Pixmap,
    pub(super) raw: Pixmap,
    pub(super) original: Pixmap,
    pub(super) scaled: Pixmap,
    pub(super) pad: u32,
}

/// 跨线程贴图载荷解码结果（兼容旧版纯像素载荷与新版矢量标注载荷）。
pub(super) struct DecodedPinPayload {
    pub(super) pixmap: Pixmap,
    pub(super) pos: (i32, i32),
    pub(super) objects: Vec<Object>,
}

/// 依次对像素图施加累计几何变换队列（旋转 / 翻转，均为无损像素重排）。
pub(super) fn apply_geo_ops_to(src: &Pixmap, ops: &[TransformKind]) -> Pixmap {
    let mut cur = src.clone();
    for &op in ops {
        let step = match op {
            TransformKind::RotateCw => rotate_cw(&cur),
            TransformKind::RotateCcw => rotate_ccw(&cur),
            TransformKind::FlipH => flip_h(&cur),
            TransformKind::FlipV => flip_v(&cur),
        };
        if let Some(next) = step {
            cur = next;
        }
    }
    cur
}

/// 计算保持先验缩放倍率 `target_scale` 时的显示帧尺寸（单边不超过 `MAX_SIDE`，保持等比）。
pub(super) fn scaled_dimensions_for(orig_w: u32, orig_h: u32, target_scale: f32) -> (u32, u32) {
    let ow = orig_w.max(1) as f32;
    let oh = orig_h.max(1) as f32;
    let max_dim = ow.max(oh);
    let max_s = (MAX_SIDE as f32 / max_dim).min(SCALE_MAX);
    let s = if target_scale.is_finite() {
        target_scale.clamp(SCALE_MIN, max_s)
    } else {
        1.0f32.min(max_s)
    };
    let w = ((ow * s).round() as u32).clamp(1, MAX_SIDE);
    let h = ((oh * s).round() as u32).clamp(1, MAX_SIDE);
    (w, h)
}

/// 纯函数：由无标注 straight RGBA 底图 + 矢量标注 + 显隐状态 + 几何变换队列 + 色彩滤镜 +
/// 边框设置 + 目标缩放倍率，无损构建贴图完整像素管线。
#[allow(clippy::too_many_arguments)]
pub(super) fn rebuild_pin_images_with_doc(
    base_straight: &Pixmap,
    objects: &[Object],
    hide_annotations: bool,
    geo_ops: &[TransformKind],
    fx: &ColorFx,
    show_border: bool,
    min_interactive_side: u32,
    palette: &crate::theme::Palette,
    target_scale: f32,
) -> Result<RebuiltPinImages, String> {
    let data = scale::premultiply_rgba(base_straight.data());
    let Some(size) = IntSize::from_wh(base_straight.width(), base_straight.height()) else {
        return Err("贴图底图尺寸非法".into());
    };
    let clean_raw = Pixmap::from_vec(data, size).ok_or("贴图底图尺寸非法")?;
    let base_raw = if hide_annotations || objects.is_empty() {
        clean_raw.clone()
    } else {
        super::tools::bake_clean_with_annotations(&clean_raw, objects)
    };
    let geo_raw = apply_geo_ops_to(&base_raw, geo_ops);
    let raw = super::fx::apply_color_fx(&geo_raw, fx).ok_or("贴图色彩滤镜合成失败")?;
    let (original, pad) =
        border::frame_for_pin(&raw, show_border, min_interactive_side, palette).ok_or("贴图边框合成失败")?;
    let (sw, sh) = scaled_dimensions_for(original.width(), original.height(), target_scale);
    let scaled = scale::resample(&original, sw, sh).ok_or("贴图缩放重采样失败")?;
    Ok(RebuiltPinImages {
        clean_raw,
        base_raw,
        geo_raw,
        raw,
        original,
        scaled,
        pad,
    })
}

/// 将贴图像素、屏幕位置与可选矢量标注列表编码为跨线程字节载荷：
/// - `objects` 为空时沿用 16 字节紧凑旧格式 `[u32 w][u32 h][i32 x][i32 y][RGBA]`；
/// - `objects` 非空时写入带版本头的 v2 载荷（首 `u32` 置 0 + `"LPV2"` 魔数 + 版本号 + 像素 + JSON 矢量对象）。
pub(super) fn encode_pin_payload_bytes(
    pixmap: &Pixmap,
    screen_pos: (i32, i32),
    objects: &[Object],
) -> Result<Vec<u8>, String> {
    let (w, h) = (pixmap.width(), pixmap.height());
    let px_total = (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| "贴图载荷尺寸溢出".to_string())?;
    if pixmap.data().len() < px_total {
        return Err("贴图像素缓冲区长度不匹配".into());
    }
    if objects.is_empty() {
        let mut out = Vec::with_capacity(16 + px_total);
        out.extend_from_slice(&w.to_ne_bytes());
        out.extend_from_slice(&h.to_ne_bytes());
        out.extend_from_slice(&screen_pos.0.to_ne_bytes());
        out.extend_from_slice(&screen_pos.1.to_ne_bytes());
        out.extend_from_slice(&pixmap.data()[..px_total]);
        return Ok(out);
    }

    let dtos: Vec<ObjectDto> = objects.iter().map(ObjectDto::from_object).collect();
    let json = serde_json::to_vec(&dtos).map_err(|e| format!("序列化矢量标注失败：{e}"))?;
    let json_len = u32::try_from(json.len()).map_err(|_| "矢量标注载荷过大".to_string())?;
    let total = PAYLOAD_V2_HEADER_LEN
        .checked_add(px_total)
        .and_then(|n| n.checked_add(json.len()))
        .ok_or_else(|| "贴图载荷总长度溢出".to_string())?;

    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&0u32.to_ne_bytes());
    out.extend_from_slice(&PAYLOAD_V2_MAGIC);
    out.extend_from_slice(&PAYLOAD_V2_VERSION.to_ne_bytes());
    out.extend_from_slice(&w.to_ne_bytes());
    out.extend_from_slice(&h.to_ne_bytes());
    out.extend_from_slice(&screen_pos.0.to_ne_bytes());
    out.extend_from_slice(&screen_pos.1.to_ne_bytes());
    out.extend_from_slice(&json_len.to_ne_bytes());
    out.extend_from_slice(&pixmap.data()[..px_total]);
    out.extend_from_slice(&json);
    Ok(out)
}

/// 从跨线程字节载荷解码贴图像素、屏幕位置与矢量标注（向后兼容旧版 16 字节纯图像载荷）。
pub(super) fn decode_pin_payload_bytes(bytes: &[u8]) -> Option<DecodedPinPayload> {
    if bytes.len() < 16 {
        return None;
    }
    let first = u32::from_ne_bytes(bytes[0..4].try_into().ok()?);
    if first == 0 {
        if bytes.len() < PAYLOAD_V2_HEADER_LEN || bytes[4..8] != PAYLOAD_V2_MAGIC {
            return None;
        }
        let version = u32::from_ne_bytes(bytes[8..12].try_into().ok()?);
        if version != PAYLOAD_V2_VERSION {
            return None;
        }
        let w = u32::from_ne_bytes(bytes[12..16].try_into().ok()?);
        let h = u32::from_ne_bytes(bytes[16..20].try_into().ok()?);
        let x = i32::from_ne_bytes(bytes[20..24].try_into().ok()?);
        let y = i32::from_ne_bytes(bytes[24..28].try_into().ok()?);
        let json_len = u32::from_ne_bytes(bytes[28..32].try_into().ok()?) as usize;
        let px_total = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
        let json_start = PAYLOAD_V2_HEADER_LEN.checked_add(px_total)?;
        let json_end = json_start.checked_add(json_len)?;
        if json_end > bytes.len() {
            return None;
        }
        let size = IntSize::from_wh(w, h)?;
        let pixmap = Pixmap::from_vec(bytes[PAYLOAD_V2_HEADER_LEN..json_start].to_vec(), size)?;
        let dtos: Vec<ObjectDto> = serde_json::from_slice(&bytes[json_start..json_end]).ok()?;
        let objects = dtos.into_iter().map(ObjectDto::into_object).collect();
        return Some(DecodedPinPayload {
            pixmap,
            pos: (x, y),
            objects,
        });
    }

    let w = first;
    let h = u32::from_ne_bytes(bytes[4..8].try_into().ok()?);
    let x = i32::from_ne_bytes(bytes[8..12].try_into().ok()?);
    let y = i32::from_ne_bytes(bytes[12..16].try_into().ok()?);
    let px_total = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
    let px_end = 16usize.checked_add(px_total)?;
    if px_end > bytes.len() {
        return None;
    }
    let size = IntSize::from_wh(w, h)?;
    let pixmap = Pixmap::from_vec(bytes[16..px_end].to_vec(), size)?;
    Some(DecodedPinPayload {
        pixmap,
        pos: (x, y),
        objects: Vec::new(),
    })
}

fn finite_f32(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

fn finite_pt(p: Point) -> (f32, f32) {
    (finite_f32(p.x), finite_f32(p.y))
}

fn to_pt(p: (f32, f32)) -> Point {
    Point::new(p.0, p.1)
}

#[derive(Serialize, Deserialize)]
struct ObjectDto {
    kind: KindDto,
    style: StyleDto,
}

#[derive(Serialize, Deserialize)]
struct StyleDto {
    color: [u8; 4],
    gradient: Option<[[u8; 4]; GRADIENT_STOPS]>,
    width: f32,
    line: LineStyle,
    arrow: ArrowStyle,
    glow_opacity: u8,
    opacity: f32,
}

#[derive(Serialize, Deserialize)]
enum BlurModeDto {
    Mosaic,
    Diamond,
    Hexagon,
    Frosted,
    Gaussian,
    Solid,
    Inpaint,
}

#[derive(Serialize, Deserialize)]
enum BadgeDto {
    Num(u32),
    Check,
    Cross,
}

#[derive(Serialize, Deserialize)]
enum BadgeStyleDto {
    FilledCircle,
    OutlinedCircle,
    HollowCircle,
    TextOnly,
    RoundedSquare,
}

#[derive(Serialize, Deserialize)]
enum SerialFormatDto {
    Arabic,
    UpperAlpha,
    LowerAlpha,
    Roman,
    Chinese,
}

#[derive(Serialize, Deserialize)]
enum WatermarkAnchorDto {
    TopLeft,
    TopCenter,
    TopRight,
    Center,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

#[derive(Serialize, Deserialize)]
enum KindDto {
    Rect {
        a: (f32, f32),
        b: (f32, f32),
        radius: f32,
        filled: bool,
    },
    Arrow {
        from: (f32, f32),
        c1: (f32, f32),
        c2: (f32, f32),
        to: (f32, f32),
    },
    Text {
        pos: (f32, f32),
        text: String,
        font_size: f32,
        font_family: String,
        bold: bool,
        italic: bool,
        card_bg: bool,
        outlined: bool,
        size: (f32, f32),
    },
    Highlight {
        a: (f32, f32),
        b: (f32, f32),
        corner: f32,
    },
    HighlightBrush {
        pts: Vec<(f32, f32)>,
        width: f32,
    },
    Blur {
        a: (f32, f32),
        b: (f32, f32),
        radius: f32,
        corner: f32,
        mode: BlurModeDto,
    },
    Glow {
        a: (f32, f32),
        b: (f32, f32),
        corner: f32,
    },
    Number {
        center: (f32, f32),
        tip: (f32, f32),
        mark: BadgeDto,
        font_size: f32,
        radius: f32,
        style: BadgeStyleDto,
        format: SerialFormatDto,
    },
    Line {
        from: (f32, f32),
        to: (f32, f32),
        wavy: bool,
    },
    Polyline {
        pts: Vec<(f32, f32)>,
        arrow: bool,
    },
    Ellipse {
        a: (f32, f32),
        b: (f32, f32),
        filled: bool,
    },
    Freehand {
        pts: Vec<(f32, f32)>,
    },
    BlurBrush {
        pts: Vec<(f32, f32)>,
        brush_size: f32,
        radius: f32,
        mode: BlurModeDto,
    },
    Loupe {
        center: (f32, f32),
        radius: f32,
        zoom: f32,
    },
    Watermark {
        text: String,
        tiled: bool,
        anchor: WatermarkAnchorDto,
        opacity: f32,
        font_size: f32,
        outlined: bool,
    },
}

impl From<BlurMode> for BlurModeDto {
    fn from(m: BlurMode) -> Self {
        match m {
            BlurMode::Mosaic => Self::Mosaic,
            BlurMode::Diamond => Self::Diamond,
            BlurMode::Hexagon => Self::Hexagon,
            BlurMode::Frosted => Self::Frosted,
            BlurMode::Gaussian => Self::Gaussian,
            BlurMode::Solid => Self::Solid,
            BlurMode::Inpaint => Self::Inpaint,
        }
    }
}

impl From<BlurModeDto> for BlurMode {
    fn from(m: BlurModeDto) -> Self {
        match m {
            BlurModeDto::Mosaic => Self::Mosaic,
            BlurModeDto::Diamond => Self::Diamond,
            BlurModeDto::Hexagon => Self::Hexagon,
            BlurModeDto::Frosted => Self::Frosted,
            BlurModeDto::Gaussian => Self::Gaussian,
            BlurModeDto::Solid => Self::Solid,
            BlurModeDto::Inpaint => Self::Inpaint,
        }
    }
}

impl From<Badge> for BadgeDto {
    fn from(b: Badge) -> Self {
        match b {
            Badge::Num(n) => Self::Num(n),
            Badge::Check => Self::Check,
            Badge::Cross => Self::Cross,
        }
    }
}

impl From<BadgeDto> for Badge {
    fn from(b: BadgeDto) -> Self {
        match b {
            BadgeDto::Num(n) => Self::Num(n),
            BadgeDto::Check => Self::Check,
            BadgeDto::Cross => Self::Cross,
        }
    }
}

impl From<BadgeStyle> for BadgeStyleDto {
    fn from(s: BadgeStyle) -> Self {
        match s {
            BadgeStyle::FilledCircle => Self::FilledCircle,
            BadgeStyle::OutlinedCircle => Self::OutlinedCircle,
            BadgeStyle::HollowCircle => Self::HollowCircle,
            BadgeStyle::TextOnly => Self::TextOnly,
            BadgeStyle::RoundedSquare => Self::RoundedSquare,
        }
    }
}

impl From<BadgeStyleDto> for BadgeStyle {
    fn from(s: BadgeStyleDto) -> Self {
        match s {
            BadgeStyleDto::FilledCircle => Self::FilledCircle,
            BadgeStyleDto::OutlinedCircle => Self::OutlinedCircle,
            BadgeStyleDto::HollowCircle => Self::HollowCircle,
            BadgeStyleDto::TextOnly => Self::TextOnly,
            BadgeStyleDto::RoundedSquare => Self::RoundedSquare,
        }
    }
}

impl From<SerialFormat> for SerialFormatDto {
    fn from(f: SerialFormat) -> Self {
        match f {
            SerialFormat::Arabic => Self::Arabic,
            SerialFormat::UpperAlpha => Self::UpperAlpha,
            SerialFormat::LowerAlpha => Self::LowerAlpha,
            SerialFormat::Roman => Self::Roman,
            SerialFormat::Chinese => Self::Chinese,
        }
    }
}

impl From<SerialFormatDto> for SerialFormat {
    fn from(f: SerialFormatDto) -> Self {
        match f {
            SerialFormatDto::Arabic => Self::Arabic,
            SerialFormatDto::UpperAlpha => Self::UpperAlpha,
            SerialFormatDto::LowerAlpha => Self::LowerAlpha,
            SerialFormatDto::Roman => Self::Roman,
            SerialFormatDto::Chinese => Self::Chinese,
        }
    }
}

impl From<WatermarkAnchor> for WatermarkAnchorDto {
    fn from(a: WatermarkAnchor) -> Self {
        match a {
            WatermarkAnchor::TopLeft => Self::TopLeft,
            WatermarkAnchor::TopCenter => Self::TopCenter,
            WatermarkAnchor::TopRight => Self::TopRight,
            WatermarkAnchor::Center => Self::Center,
            WatermarkAnchor::BottomLeft => Self::BottomLeft,
            WatermarkAnchor::BottomCenter => Self::BottomCenter,
            WatermarkAnchor::BottomRight => Self::BottomRight,
        }
    }
}

impl From<WatermarkAnchorDto> for WatermarkAnchor {
    fn from(a: WatermarkAnchorDto) -> Self {
        match a {
            WatermarkAnchorDto::TopLeft => Self::TopLeft,
            WatermarkAnchorDto::TopCenter => Self::TopCenter,
            WatermarkAnchorDto::TopRight => Self::TopRight,
            WatermarkAnchorDto::Center => Self::Center,
            WatermarkAnchorDto::BottomLeft => Self::BottomLeft,
            WatermarkAnchorDto::BottomCenter => Self::BottomCenter,
            WatermarkAnchorDto::BottomRight => Self::BottomRight,
        }
    }
}

pub(super) const LAYER_KEY: &str = "Loupe-Objects-v1";

pub(super) fn save_document(path: &std::path::Path, pm: &Pixmap, objects: &[Object]) -> Result<(), String> {
    let dtos: Vec<_> = objects.iter().map(ObjectDto::from_object).collect();
    let json = serde_json::to_string(&dtos).map_err(|e| e.to_string())?;
    if json.len() > 8 * 1024 * 1024 {
        return Err("标注内容超出会话容量".into());
    }
    let bytes = crate::output::encode_png_with_metadata(pm, Some((LAYER_KEY, json)))?;
    crate::output::atomic::write_atomic(path, &bytes)
}

pub(super) fn read_layers(json: &str) -> Result<Vec<Object>, String> {
    if json.len() > 8 * 1024 * 1024 {
        return Err("贴图标注数据过大".into());
    }
    let dtos: Vec<ObjectDto> = serde_json::from_str(json).map_err(|_| "标注数据损坏")?;
    if dtos.len() > 32768 {
        return Err("贴图标注数量过大".into());
    }
    let objects: Vec<_> = dtos.into_iter().map(ObjectDto::into_object).collect();
    for obj in &objects {
        let b = obj.bounds();
        if ![b.x0, b.y0, b.x1, b.y1].iter().all(|v| v.abs() <= 1_000_000.0)
            || !(0.0..=4096.0).contains(&obj.style.width)
        {
            return Err("标注坐标或线宽超出范围".into());
        }
    }
    Ok(objects)
}

impl PinWindow {
    // 遮盖必须已固化。旋转、滤镜、隐藏图层时要按当前可见内容保存。
    pub(super) fn can_store_layers(&self) -> bool {
        self.geo_ops.is_empty()
            && self.fx.is_identity()
            && !self.hide_annotations
            && !self.annotations.is_empty()
            && !self
                .annotations
                .iter()
                .any(|obj| matches!(&obj.kind, Kind::Blur { .. } | Kind::BlurBrush { .. }))
    }

    /// 若当前是文本贴图，复制保留的完整未截断原文并显示轻提示，返回 `true`。
    pub(super) fn copy_full_text_if_card(&mut self) -> bool {
        let Some((card, _)) = self.text.as_ref() else {
            return false;
        };
        let full = card.full_text().to_string();
        let count = full.chars().count();
        match crate::output::clipboard::CopyTicket::begin(self.private).text(&full) {
            Ok(()) => self.show_toast(format!("已复制全文 ({count} 字)")),
            Err(e) => self.show_toast(format!("复制失败：{}", super::tools::truncate_chars(&e, 20))),
        }
        true
    }

    /// 将当前贴图内容图像复制到剪贴板（后台线程写入，避免阻塞主线程消息循环）。
    pub(super) fn copy_image(&mut self) {
        self.finalize_preview();
        if let Some(pm) = self.export_content() {
            let ticket = crate::output::clipboard::CopyTicket::begin(self.private);
            std::thread::spawn(move || {
                if let Err(e) = ticket.image(&pm, None) {
                    crate::app::message_box(None, &format!("复制失败：{e}"), MB_OK | MB_ICONERROR);
                }
            });
        }
    }

    /// 内容区在屏幕上的矩形 (x, y, w, h)：窗口矩形去掉边框扩展（贴图编辑用）。
    pub(super) fn content_screen_rect(&self) -> (i32, i32, u32, u32) {
        let rect = unsafe {
            let mut r = RECT::default();
            let _ = GetWindowRect(self.hwnd(), &mut r);
            r
        };
        let off = (self.pad as f32 * self.scale()).round() as i32;
        let w = (self.scaled.width() as i32 - off * 2).max(1) as u32;
        let h = (self.scaled.height() as i32 - off * 2).max(1) as u32;
        (rect.left + off, rect.top + off, w, h)
    }

    /// 显示 / 隐藏贴图（编辑期间隐藏；隐藏时暂停动图定时器、显示时恢复）。
    pub(super) fn set_visible(&self, visible: bool) {
        self.sync_anim_visibility(visible);
        unsafe {
            let _ = ShowWindow(self.hwnd(), if visible { SW_SHOW } else { SW_HIDE });
            if visible {
                let _ = SetWindowPos(
                    self.hwnd(),
                    Some(self.topmost_hwnd()),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
        }
    }

    /// 用新内容替换贴图（贴图编辑完成或 `Ctrl+V` 替换）：同步更新 `clean_raw` / `base_raw` / `geo_raw` 并复位滤镜，
    /// 保持内容左上角屏幕位置不动、缩放复位为 1，按原边框设置重新烘焙并上屏。
    pub(super) fn replace_content(&mut self, pixmap: Pixmap) -> Result<(), String> {
        let (cx, cy, _, _) = self.content_screen_rect();
        let show_border = self.show_border;
        let data = scale::premultiply_rgba(pixmap.data());
        let Some(size) = tiny_skia::IntSize::from_wh(pixmap.width(), pixmap.height()) else {
            return Err("贴图内容尺寸非法".into());
        };
        let raw = Pixmap::from_vec(data, size).ok_or("贴图内容尺寸非法")?;
        let (framed, new_pad) = border::frame_for_pin(
            &raw,
            show_border,
            border::min_interactive_frame_px(),
            super::theme_palette(),
        )
        .ok_or("贴图边框合成失败")?;
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_FINAL);
        }
        self.stop_anim();
        self.preview_dirty = false;
        self.edit_baked_geo = false;
        self.zoom_anchor = None;
        self.pad = new_pad;
        self.collapsed = None;
        self.roi_crop = None;
        self.geo_ops.clear();
        self.clear_ocr();
        self.clean_raw = raw.clone();
        self.annotations.clear();
        self.hide_annotations = false;
        self.base_raw = raw.clone();
        self.geo_raw = raw.clone();
        self.fx = ColorFx::default();
        self.source = None;
        self.zoom_request = None;
        self.raw = raw;
        self.original = framed;
        self.text = None;
        let Some((win_w, vh)) = self.resync_viewport_for_new_original(1.0) else {
            return Err("贴图视口重算失败".into());
        };
        let off = (self.pad as f32 * self.scale()).round() as i32;
        let (nx, ny) = Self::clamp_pos_to_work_area(cx - off, cy - off, win_w as i32, vh as i32, cx, cy);
        self.move_to.set(Some((nx, ny)));
        unsafe {
            let _ = SetWindowPos(
                self.hwnd(),
                Some(self.topmost_hwnd()),
                nx,
                ny,
                win_w as i32,
                vh as i32,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
        self.rebind()
    }

    /// 非破坏性标注编辑写回：保留 100% 原始分辨率干净底图 `clean_raw` 与矢量对象列表 `annotations`，
    /// 并保留编辑前的缩放倍率、色彩滤镜 `fx` 与未烘焙几何变换队列，支持随时按 `H` 切换显隐与无损二次编辑。
    pub(super) fn replace_content_with_doc(
        &mut self,
        base: Pixmap,
        objects: Vec<crate::editor::Object>,
    ) -> Result<(), String> {
        let prev_scale = self.persisted_scale();
        let (cx, cy, _, _) = self.content_screen_rect();
        let baked_geo = std::mem::take(&mut self.edit_baked_geo);
        let geo_ops: &[TransformKind] = if baked_geo { &[] } else { &self.geo_ops };
        let rebuilt = rebuild_pin_images_with_doc(
            &base,
            &objects,
            false,
            geo_ops,
            &self.fx,
            self.show_border,
            border::min_interactive_frame_px(),
            super::theme_palette(),
            prev_scale,
        )?;
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_FINAL);
        }
        self.stop_anim();
        self.preview_dirty = false;
        self.zoom_anchor = None;
        self.pad = rebuilt.pad;
        self.collapsed = None;
        self.roi_crop = None;
        if baked_geo {
            self.geo_ops.clear();
        }
        self.clear_ocr();
        self.clean_raw = rebuilt.clean_raw;
        self.annotations = objects;
        self.hide_annotations = false;
        self.base_raw = rebuilt.base_raw;
        self.geo_raw = rebuilt.geo_raw;
        self.source = None;
        self.raw = rebuilt.raw;
        self.original = rebuilt.original;
        self.scaled = rebuilt.scaled;
        self.text = None;
        let Some((win_w, vh)) = self.resync_viewport_for_new_original(prev_scale) else {
            return Err("贴图视口重算失败".into());
        };
        let off = (self.pad as f32 * self.scale()).round() as i32;
        let (nx, ny) = Self::clamp_pos_to_work_area(cx - off, cy - off, win_w as i32, vh as i32, cx, cy);
        self.move_to.set(Some((nx, ny)));
        unsafe {
            let _ = SetWindowPos(
                self.hwnd(),
                Some(self.topmost_hwnd()),
                nx,
                ny,
                win_w as i32,
                vh as i32,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
        let res = self.rebind();
        self.start_quiet_ocr();
        res
    }

    /// 导出未烘焙标注的原始底图（straight RGBA）。
    pub(super) fn export_clean_content(&self) -> Option<Pixmap> {
        scale::unpremultiply_pixmap(&self.clean_raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::LIGHT;

    fn sample_base(w: u32, h: u32) -> Pixmap {
        let mut pm = Pixmap::new(w, h).unwrap();
        pm.fill(tiny_skia::Color::from_rgba8(240, 120, 60, 255));
        pm
    }

    #[test]
    fn zoomed_edit_roundtrip_preserves_full_resolution_scale_and_color_fx() {
        let base = sample_base(200, 160);
        let rect = Object {
            kind: Kind::Rect {
                a: Point::new(40.0, 40.0),
                b: Point::new(160.0, 120.0),
                radius: 0.0,
                filled: true,
            },
            style: Style::new([40, 200, 90, 255], 3.0),
        };
        let fx = ColorFx {
            grayscale: true,
            invert: true,
            brightness: 20,
        };
        // 模拟缩放至 50% + 开启灰度/反色/亮度滤镜后的无损标注写回
        let rebuilt = rebuild_pin_images_with_doc(
            &base,
            std::slice::from_ref(&rect),
            false,
            &[],
            &fx,
            true,
            border::MIN_INTERACTIVE_SIDE,
            &LIGHT,
            0.5,
        )
        .expect("无损管线重建应成功");

        // clean_raw 与 raw 必须保持 100% 原始分辨率（绝不被 50% 缩放降采样）
        assert_eq!((rebuilt.clean_raw.width(), rebuilt.clean_raw.height()), (200, 160));
        assert_eq!((rebuilt.raw.width(), rebuilt.raw.height()), (200, 160));
        assert_eq!(rebuilt.pad, border::BORDER_PAD);
        assert_eq!(
            (rebuilt.original.width(), rebuilt.original.height()),
            (200 + border::BORDER_PAD * 2, 160 + border::BORDER_PAD * 2)
        );

        // 显示帧 scaled 严格保持先验 50% 缩放倍率（而非跳回 100%）
        let restored_scale = rebuilt.scaled.width() as f32 / rebuilt.original.width() as f32;
        assert!(
            (restored_scale - 0.5).abs() < 0.02,
            "编辑写回后应保留先验 0.5 缩放，实际 {restored_scale}"
        );

        // ColorFx 已被保留并作用于输出像素（灰度+反色后 R == G == B，不同于原色）
        let mid = (80 * 200 + 100) * 4;
        let out_px = &rebuilt.raw.data()[mid..mid + 4];
        assert_eq!(out_px[0], out_px[1]);
        assert_eq!(out_px[1], out_px[2]);
        assert_ne!(out_px, &[40, 200, 90, 255]);

        // clean_raw 仍保持未烘焙标注且未叠加滤镜的原始底色
        assert_eq!(&rebuilt.clean_raw.data()[mid..mid + 4], &[240, 120, 60, 255]);

        // 二次编辑前隐藏标注（hide_annotations = true）可还原干净像素并保留滤镜与 50% 缩放
        let hidden = rebuild_pin_images_with_doc(
            &base,
            &[rect],
            true,
            &[],
            &fx,
            true,
            border::MIN_INTERACTIVE_SIDE,
            &LIGHT,
            0.5,
        )
        .unwrap();
        assert_eq!((hidden.raw.width(), hidden.raw.height()), (200, 160));
        assert_ne!(&hidden.raw.data()[mid..mid + 4], out_px);
    }

    #[test]
    fn payload_v2_roundtrips_all_vector_object_kinds_and_legacy_raw_images() {
        let base = sample_base(32, 24);
        let grad = Gradient::seed([229, 57, 53, 255]);
        let objects = vec![
            Object {
                kind: Kind::Rect {
                    a: Point::new(2.0, 3.0),
                    b: Point::new(20.0, 18.0),
                    radius: 4.0,
                    filled: false,
                },
                style: Style::new([229, 57, 53, 255], 3.0)
                    .with_line(LineStyle::Dashed)
                    .with_gradient(grad)
                    .with_opacity(0.8),
            },
            Object {
                kind: Kind::Arrow {
                    from: Point::new(1.0, 2.0),
                    c1: Point::new(5.0, 10.0),
                    c2: Point::new(15.0, 10.0),
                    to: Point::new(25.0, 20.0),
                },
                style: Style::new([30, 136, 229, 255], 4.0).with_arrow(ArrowStyle::Tapered),
            },
            Object {
                kind: Kind::Text {
                    pos: Point::new(4.0, 5.0),
                    text: Arc::from("你好 Loupe"),
                    font_size: 20.0,
                    font_family: Arc::from("Microsoft YaHei UI"),
                    bold: true,
                    italic: true,
                    card_bg: true,
                    outlined: false,
                    size: (80.0, 26.0),
                },
                style: Style::new([255, 255, 255, 255], 2.0),
            },
            Object {
                kind: Kind::Highlight {
                    a: Point::new(1.0, 1.0),
                    b: Point::new(10.0, 8.0),
                    corner: 2.0,
                },
                style: Style::new([255, 235, 59, 255], 2.0),
            },
            Object {
                kind: Kind::HighlightBrush {
                    pts: Arc::new(vec![Point::new(1.0, 2.0), Point::new(9.0, 6.0)]),
                    width: 18.0,
                },
                style: Style::new([255, 235, 59, 255], 2.0),
            },
            Object {
                kind: Kind::Blur {
                    a: Point::new(3.0, 4.0),
                    b: Point::new(16.0, 14.0),
                    radius: 12.0,
                    corner: 3.0,
                    mode: BlurMode::Inpaint,
                },
                style: Style::new([0, 0, 0, 255], 2.0),
            },
            Object {
                kind: Kind::Glow {
                    a: Point::new(5.0, 5.0),
                    b: Point::new(25.0, 20.0),
                    corner: 6.0,
                },
                style: Style::new([0, 0, 0, 255], 2.0).with_glow_opacity(55),
            },
            Object {
                kind: Kind::Number {
                    center: Point::new(10.0, 10.0),
                    tip: Point::new(22.0, 16.0),
                    mark: Badge::Num(3),
                    font_size: 18.0,
                    radius: 13.0,
                    style: BadgeStyle::RoundedSquare,
                    format: SerialFormat::Chinese,
                },
                style: Style::new([217, 119, 87, 255], 2.5),
            },
            Object {
                kind: Kind::Line {
                    from: Point::new(2.0, 2.0),
                    to: Point::new(28.0, 12.0),
                    wavy: true,
                },
                style: Style::new([67, 160, 71, 255], 2.0),
            },
            Object {
                kind: Kind::Polyline {
                    pts: Arc::new(vec![Point::new(1.0, 1.0), Point::new(8.0, 12.0), Point::new(20.0, 4.0)]),
                    arrow: true,
                },
                style: Style::new([229, 57, 53, 255], 2.5),
            },
            Object {
                kind: Kind::Ellipse {
                    a: Point::new(2.0, 4.0),
                    b: Point::new(26.0, 20.0),
                    filled: true,
                },
                style: Style::new([142, 36, 170, 200], 2.0),
            },
            Object {
                kind: Kind::Freehand {
                    pts: Arc::new(vec![Point::new(3.0, 3.0), Point::new(12.0, 8.0)]),
                },
                style: Style::new([20, 20, 19, 255], 3.0),
            },
            Object {
                kind: Kind::BlurBrush {
                    pts: Arc::new(vec![Point::new(4.0, 5.0), Point::new(14.0, 15.0)]),
                    brush_size: 24.0,
                    radius: 10.0,
                    mode: BlurMode::Frosted,
                },
                style: Style::new([0, 0, 0, 255], 2.0),
            },
            Object {
                kind: Kind::Loupe {
                    center: Point::new(16.0, 12.0),
                    radius: 10.0,
                    zoom: 2.5,
                },
                style: Style::new([217, 119, 87, 255], 2.0),
            },
            Object {
                kind: Kind::Watermark {
                    text: Arc::from("CONFIDENTIAL"),
                    tiled: true,
                    anchor: WatermarkAnchor::BottomRight,
                    opacity: 0.3,
                    font_size: 20.0,
                    outlined: true,
                },
                style: Style::new([128, 128, 128, 255], 1.0),
            },
        ];

        let encoded = encode_pin_payload_bytes(&base, (-120, 480), &objects).expect("v2 编码应成功");
        assert_eq!(&encoded[0..4], &0u32.to_ne_bytes());
        assert_eq!(&encoded[4..8], &PAYLOAD_V2_MAGIC);
        let decoded = decode_pin_payload_bytes(&encoded).expect("v2 解码应成功");
        assert_eq!(decoded.pos, (-120, 480));
        assert_eq!((decoded.pixmap.width(), decoded.pixmap.height()), (32, 24));
        assert_eq!(decoded.pixmap.data(), base.data());
        assert_eq!(decoded.objects, objects);

        // 向后兼容：空对象列表走旧版 16 字节纯图像载荷格式
        let legacy = encode_pin_payload_bytes(&base, (64, -32), &[]).expect("旧版载荷编码应成功");
        assert_eq!(legacy.len(), 16 + 32 * 24 * 4);
        let decoded_legacy = decode_pin_payload_bytes(&legacy).expect("旧版载荷解码应成功");
        assert_eq!(decoded_legacy.pos, (64, -32));
        assert_eq!(decoded_legacy.pixmap.data(), base.data());
        assert!(decoded_legacy.objects.is_empty());

        // 截断或损坏载荷安全返回 None
        assert!(decode_pin_payload_bytes(&encoded[..20]).is_none());
        assert!(decode_pin_payload_bytes(&encoded[..encoded.len() - 5]).is_none());
        assert!(decode_pin_payload_bytes(&[0u8; 32]).is_none());
    }
}
