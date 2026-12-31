// SPDX-License-Identifier: GPL-3.0-only
//! 任意文件与文件夹贴图卡片（Claude Editorial 视觉规范）：
//! - 左侧 48x48 圆角图块展示原生 Windows Shell 图标（`SHGetFileInfoW` + `GetIconInfo` + `GetDIBits`），
//!   全程 RAII 释放 `HICON` / `HBITMAP` / `HDC`（零 GDI 泄漏）；提取失败或单测合成路径时优雅回退矢量图标；
//! - 右侧信息列：粗/中字重文件名（超长智能省略）+ 扩展名徽标胶囊（`PDF`/`ZIP`/`DIR` 等）+
//!   等宽文件体积或文件夹项数 + 柔和父目录路径。

use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use tiny_skia::{FillRule, IntSize, LineCap, LineJoin, Paint, PathBuilder, Pixmap, PixmapPaint, Stroke, Transform};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject,
    GetDIBits, GetObjectW, HBITMAP, HDC, HGDIOBJ,
};
use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
use windows::Win32::UI::Shell::{SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGetFileInfoW};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO};
use windows::core::PCWSTR;

use crate::editor::Point as FPoint;
use crate::overlay::geometry::SelRect;
use crate::overlay::shape::rounded_rect;
use crate::render::text::{self as dwrite, FontSpec};
use crate::theme::Palette;

/// 卡片 1 倍逻辑宽高（像素）。
pub(super) const CARD_W: f32 = 300.0;
pub(super) const CARD_H: f32 = 88.0;
/// 统计文件夹项目数量时的扫描上限，避免对超大系统目录阻塞主线程。
const MAX_FOLDER_SCAN_ITEMS: usize = 10_000;

/// 文件/文件夹卡片展示用元数据（无 Win32 句柄依赖，便于纯单测与视觉验收）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FileCardMeta {
    pub name: String,
    pub is_dir: bool,
    pub ext_badge: String,
    pub detail: String,
    pub parent_label: String,
}

/// 格式化人类可读文件体积（如 `512 B`、`48 KB`、`1.4 MB`、`2.3 GB`）。
pub(super) fn format_file_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    const TB: f64 = GB * 1024.0;

    let b = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if b < MB {
        let kb = b / KB;
        if kb >= 10.0 {
            format!("{kb:.0} KB")
        } else {
            format!("{kb:.1} KB")
        }
    } else if b < GB {
        let mb = b / MB;
        if mb >= 100.0 {
            format!("{mb:.0} MB")
        } else {
            format!("{mb:.1} MB")
        }
    } else if b < TB {
        let gb = b / GB;
        if gb >= 100.0 {
            format!("{gb:.0} GB")
        } else {
            format!("{gb:.1} GB")
        }
    } else {
        format!("{:.1} TB", b / TB)
    }
}

/// 格式化文件夹元信息（如 `文件夹 · 12 项`）。
pub(super) fn format_folder_detail(item_count: Option<usize>) -> String {
    match item_count {
        Some(n) if n >= MAX_FOLDER_SCAN_ITEMS => format!("文件夹 · {}+ 项", MAX_FOLDER_SCAN_ITEMS - 1),
        Some(n) => format!("文件夹 · {n} 项"),
        None => "文件夹".to_string(),
    }
}

/// 提取紧凑大写扩展名徽标（目录恒为 `DIR`，无扩展名文件为 `FILE`，超 5 字符截断）。
pub(super) fn extract_ext_badge(path: &Path, is_dir: bool) -> String {
    if is_dir {
        return "DIR".to_string();
    }
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return "FILE".to_string();
    };
    let clean: String = ext
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(5)
        .collect::<String>()
        .to_ascii_uppercase();
    if clean.is_empty() { "FILE".to_string() } else { clean }
}

/// 提取展示用父目录名（末级目录或盘符根路径）。
pub(super) fn extract_parent_label(path: &Path) -> String {
    let Some(parent) = path.parent() else {
        return String::new();
    };
    if let Some(name) = parent.file_name().and_then(|n| n.to_str())
        && !name.is_empty()
    {
        return name.to_string();
    }
    let full = parent.to_string_lossy();
    let trimmed = full.trim_end_matches(['\\', '/']);
    if trimmed.is_empty() {
        full.into_owned()
    } else {
        trimmed.to_string()
    }
}

/// 检查本地路径并收集卡片元数据。
pub(super) fn inspect_path(path: &Path) -> FileCardMeta {
    let meta = std::fs::metadata(path).ok();
    let is_dir = meta.as_ref().is_some_and(|m| m.is_dir()) || path.is_dir();
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| path.to_string_lossy().into_owned());
    let ext_badge = extract_ext_badge(path, is_dir);
    let detail = if is_dir {
        let count = std::fs::read_dir(path)
            .ok()
            .map(|rd| rd.take(MAX_FOLDER_SCAN_ITEMS).count());
        format_folder_detail(count)
    } else {
        meta.map(|m| format_file_size(m.len()))
            .unwrap_or_else(|| "文件".to_string())
    };
    let parent_label = extract_parent_label(path);
    FileCardMeta {
        name,
        is_dir,
        ext_badge,
        detail,
        parent_label,
    }
}

/// RAII 守卫：确保 `SHGetFileInfoW` 返回的 `HICON` 必定调用 `DestroyIcon`。
struct IconGuard(HICON);

impl Drop for IconGuard {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            unsafe {
                let _ = DestroyIcon(self.0);
            }
        }
    }
}

/// RAII 守卫：确保 `GetIconInfo` 返回的 `HBITMAP` 必定调用 `DeleteObject`。
struct BitmapGuard(HBITMAP);

impl Drop for BitmapGuard {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            unsafe {
                let _ = DeleteObject(self.0.into());
            }
        }
    }
}

/// RAII 守卫：确保内存 `HDC` 必定调用 `DeleteDC`。
struct DcGuard(HDC);

impl Drop for DcGuard {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            unsafe {
                let _ = DeleteDC(self.0);
            }
        }
    }
}

/// 提取 Windows 原生 Shell 大图标并转为 premultiplied RGBA `Pixmap`（失败返回 `None`，零 GDI 泄漏）。
pub(super) fn extract_shell_icon(path: &Path) -> Option<Pixmap> {
    if !path.exists() {
        return None;
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut sfi = SHFILEINFOW::default();
    let res = unsafe {
        SHGetFileInfoW(
            PCWSTR(wide.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut sfi),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        )
    };
    if res == 0 || sfi.hIcon.0.is_null() {
        return None;
    }
    let _icon_guard = IconGuard(sfi.hIcon);
    hicon_to_premul_pixmap(sfi.hIcon)
}

/// 将 `HICON` 通过 `GetIconInfo` + `GetDIBits` 转为 premultiplied RGBA `Pixmap`。
fn hicon_to_premul_pixmap(hicon: HICON) -> Option<Pixmap> {
    let mut ii = ICONINFO::default();
    unsafe {
        GetIconInfo(hicon, &mut ii).ok()?;
    }
    let _color_guard = BitmapGuard(ii.hbmColor);
    let _mask_guard = BitmapGuard(ii.hbmMask);
    if ii.hbmColor.0.is_null() {
        return None;
    }

    let mut bm = BITMAP::default();
    let got_obj = unsafe {
        GetObjectW(
            HGDIOBJ(ii.hbmColor.0),
            size_of::<BITMAP>() as i32,
            Some(&mut bm as *mut _ as *mut core::ffi::c_void),
        )
    };
    if got_obj == 0 {
        return None;
    }
    let w = bm.bmWidth.max(0) as u32;
    let h = bm.bmHeight.unsigned_abs();
    if w == 0 || h == 0 || w > 512 || h > 512 {
        return None;
    }

    let dc = unsafe { CreateCompatibleDC(None) };
    if dc.0.is_null() {
        return None;
    }
    let _dc_guard = DcGuard(dc);

    let byte_len = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
    let mut bgra = vec![0u8; byte_len];
    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h as i32), // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        bmiColors: [Default::default()],
    };
    let rows = unsafe {
        GetDIBits(
            dc,
            ii.hbmColor,
            0,
            h,
            Some(bgra.as_mut_ptr() as *mut core::ffi::c_void),
            &mut bmi,
            DIB_RGB_COLORS,
        )
    };
    if rows == 0 {
        return None;
    }

    let has_alpha = bgra.as_chunks::<4>().0.iter().any(|px| px[3] != 0);
    let mut rgba = vec![0u8; byte_len];
    if has_alpha {
        for (dst, src) in rgba.as_chunks_mut::<4>().0.iter_mut().zip(bgra.as_chunks::<4>().0) {
            let a = u16::from(src[3]);
            dst[0] = ((u16::from(src[2]) * a + 127) / 255) as u8;
            dst[1] = ((u16::from(src[1]) * a + 127) / 255) as u8;
            dst[2] = ((u16::from(src[0]) * a + 127) / 255) as u8;
            dst[3] = src[3];
        }
    } else if !ii.hbmMask.0.is_null() {
        let mut mask = vec![0u8; byte_len];
        let mut mask_bmi = bmi;
        let mrows = unsafe {
            GetDIBits(
                dc,
                ii.hbmMask,
                0,
                h,
                Some(mask.as_mut_ptr() as *mut core::ffi::c_void),
                &mut mask_bmi,
                DIB_RGB_COLORS,
            )
        };
        if mrows == 0 {
            return None;
        }
        for ((dst, src), mpx) in rgba
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(bgra.as_chunks::<4>().0)
            .zip(mask.as_chunks::<4>().0)
        {
            // 传统 Win32 图标掩码：黑色 (0) 表示不透明，白色 (非 0) 表示透明
            let opaque = mpx[0] == 0 && mpx[1] == 0 && mpx[2] == 0;
            if opaque {
                dst[0] = src[2];
                dst[1] = src[1];
                dst[2] = src[0];
                dst[3] = 255;
            }
        }
    } else {
        for (dst, src) in rgba.as_chunks_mut::<4>().0.iter_mut().zip(bgra.as_chunks::<4>().0) {
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
            dst[3] = 255;
        }
    }

    let size = IntSize::from_wh(w, h)?;
    let pm = Pixmap::from_vec(rgba, size)?;
    // 全透明空图标回退矢量图标
    if pm.data().as_chunks::<4>().0.iter().all(|px| px[3] == 0) {
        return None;
    }
    Some(pm)
}

/// 渲染真实本地文件或文件夹的 Claude Editorial 贴图卡片（返回不透明 straight RGBA）。
pub(super) fn render_file_card(path: &Path, palette: &Palette, dpi_scale: f32) -> Option<Pixmap> {
    let meta = inspect_path(path);
    let icon = extract_shell_icon(path);
    render_file_card_from_meta(&meta, icon.as_ref(), palette, dpi_scale)
}

/// 根据元数据与可选预乘图标渲染 Claude Editorial 文件/文件夹卡片（纯函数，无文件系统依赖）。
pub(super) fn render_file_card_from_meta(
    meta: &FileCardMeta,
    icon: Option<&Pixmap>,
    palette: &Palette,
    dpi_scale: f32,
) -> Option<Pixmap> {
    let k = if dpi_scale.is_finite() {
        dpi_scale.clamp(1.0, 3.0)
    } else {
        1.0
    };
    let w = (CARD_W * k).round().max(1.0) as u32;
    let h = (CARD_H * k).round().max(1.0) as u32;
    let mut pm = Pixmap::new(w, h)?;

    // 1) 暖羊皮纸 / 暖炭灰纯不透明卡片底（与 border::frame_for_pin 1px 描边 + 阴影管线严丝合缝）
    let bg = [palette.bg[0], palette.bg[1], palette.bg[2], 255];
    for px in pm.data_mut().as_chunks_mut::<4>().0 {
        px.copy_from_slice(&bg);
    }

    // 2) 左侧 48x48 圆角图块槽
    let pad_x = (16.0 * k).round() as i32;
    let tile_sz = (48.0 * k).round() as i32;
    let tile_y = (h as i32 - tile_sz) / 2;
    let tile_rect = SelRect {
        x: pad_x,
        y: tile_y,
        w: tile_sz,
        h: tile_sz,
    };
    rounded_rect(&mut pm, tile_rect, 10.0 * k, palette.surface, Some(palette.border));

    // 3) 真实 Windows Shell 图标或高质感矢量回退图标
    if let Some(src_icon) = icon {
        let target_sz = ((32.0 * k).round() as u32).max(16).min((tile_sz - 6).max(16) as u32);
        let scaled = super::scale::resample(src_icon, target_sz, target_sz);
        let draw_src = scaled.as_ref().unwrap_or(src_icon);
        let ix = tile_rect.x + (tile_rect.w - draw_src.width() as i32) / 2;
        let iy = tile_rect.y + (tile_rect.h - draw_src.height() as i32) / 2;
        pm.draw_pixmap(
            ix,
            iy,
            draw_src.as_ref(),
            &PixmapPaint::default(),
            Transform::identity(),
            None,
        );
    } else {
        draw_fallback_icon(&mut pm, tile_rect, meta.is_dir, &meta.ext_badge, palette, k);
    }

    // 4) 右侧三层排版：文件名 + [扩展名胶囊 + 等宽体积/项数] + 柔和父目录名
    let col_x = (pad_x + tile_sz + (14.0 * k).round() as i32) as f32;
    let col_w = (w as f32 - col_x - pad_x as f32).max(40.0);
    let tr = Transform::identity();

    // Row 1: 粗/中字重文件名（超长智能省略）
    let name_spec = FontSpec::ui_medium(14.0 * k);
    let display_name = truncate_to_width(&meta.name, &name_spec, col_w);
    let (_, name_h) = dwrite::measure(&display_name, &name_spec);
    let row1_y = 14.0 * k + ((19.0 * k - name_h) * 0.5).max(0.0);
    dwrite::draw(
        &mut pm,
        FPoint::new(col_x, row1_y),
        &display_name,
        &name_spec,
        palette.text,
        tr,
    );

    // Row 2: 扩展名徽标胶囊 + 等宽体积 / 文件夹项数
    let pill_h = (18.0 * k).round() as i32;
    let pill_y = (39.0 * k).round() as i32;
    let badge_spec = FontSpec::mono_medium(9.8 * k);
    let (bw, bh) = dwrite::measure(&meta.ext_badge, &badge_spec);
    let badge_pad_x = (5.5 * k).round() as i32;
    let pill_w = ((bw.ceil() as i32 + badge_pad_x * 2).max((28.0 * k).round() as i32)).min(col_w as i32);
    let (badge_fill, badge_border, badge_fg) = badge_colors(&meta.ext_badge, meta.is_dir, palette);
    let pill_rect = SelRect {
        x: col_x.round() as i32,
        y: pill_y,
        w: pill_w,
        h: pill_h,
    };
    rounded_rect(&mut pm, pill_rect, 4.5 * k, badge_fill, Some(badge_border));
    let bx = pill_rect.x as f32 + (pill_rect.w as f32 - bw) * 0.5;
    let by = pill_rect.y as f32 + (pill_rect.h as f32 - bh) * 0.5 - 0.3 * k;
    dwrite::draw(&mut pm, FPoint::new(bx, by), &meta.ext_badge, &badge_spec, badge_fg, tr);

    let detail_x = (pill_rect.x + pill_rect.w) as f32 + 7.5 * k;
    let detail_avail = (col_x + col_w - detail_x).max(0.0);
    if detail_avail > 16.0 * k && !meta.detail.is_empty() {
        let detail_spec = FontSpec::mono(11.4 * k);
        let detail_text = truncate_to_width(&meta.detail, &detail_spec, detail_avail);
        let (_, dh) = dwrite::measure(&detail_text, &detail_spec);
        let dy = pill_y as f32 + (pill_h as f32 - dh) * 0.5;
        dwrite::draw(
            &mut pm,
            FPoint::new(detail_x, dy),
            &detail_text,
            &detail_spec,
            palette.text_dim,
            tr,
        );
    }

    // Row 3: 柔和父目录名
    if !meta.parent_label.is_empty() {
        let parent_spec = FontSpec::ui(11.0 * k);
        let parent_text = truncate_to_width(&meta.parent_label, &parent_spec, col_w);
        let (_, ph) = dwrite::measure(&parent_text, &parent_spec);
        let row3_y = 61.5 * k + ((15.0 * k - ph) * 0.5).max(0.0);
        let muted = blend_toward_bg(palette.text_dim, palette.bg, 0.78);
        dwrite::draw(
            &mut pm,
            FPoint::new(col_x, row3_y),
            &parent_text,
            &parent_spec,
            muted,
            tr,
        );
    }

    Some(pm)
}

/// 按视觉像素宽度截断单行文本，超出时以 `…` 优雅收尾。
pub(super) fn truncate_to_width(s: &str, spec: &FontSpec, max_w: f32) -> String {
    if s.is_empty() || dwrite::measure(s, spec).0 <= max_w {
        return s.to_string();
    }
    let bounds: Vec<usize> = s.char_indices().map(|(i, _)| i).collect();
    if bounds.is_empty() {
        return String::new();
    }
    let (mut lo, mut hi) = (0usize, bounds.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let end = bounds.get(mid).copied().unwrap_or(s.len());
        let cand = format!("{}…", s[..end].trim_end());
        if dwrite::measure(&cand, spec).0 <= max_w {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    if lo == 0 {
        return "…".to_string();
    }
    let end = bounds.get(lo).copied().unwrap_or(s.len());
    format!("{}…", s[..end].trim_end())
}

fn blend_toward_bg(fg: [u8; 4], bg: [u8; 4], t: f32) -> [u8; 4] {
    let mix = |a: u8, b: u8| ((a as f32 * t) + (b as f32 * (1.0 - t))).round().clamp(0.0, 255.0) as u8;
    [mix(fg[0], bg[0]), mix(fg[1], bg[1]), mix(fg[2], bg[2]), 255]
}

fn is_code_ext(ext: &str) -> bool {
    matches!(
        ext,
        "RS" | "TS"
            | "TSX"
            | "JS"
            | "JSX"
            | "PY"
            | "GO"
            | "C"
            | "CPP"
            | "H"
            | "HPP"
            | "JAVA"
            | "KT"
            | "CS"
            | "JSON"
            | "TOML"
            | "YAML"
            | "YML"
            | "MD"
            | "HTML"
            | "CSS"
            | "SH"
            | "PS1"
            | "SQL"
    )
}

fn is_archive_ext(ext: &str) -> bool {
    matches!(ext, "ZIP" | "7Z" | "RAR" | "TAR" | "GZ" | "XZ" | "BZ2")
}

/// 扩展名徽标胶囊配色：(填充, 描边, 文字色)。
fn badge_colors(ext: &str, is_dir: bool, p: &Palette) -> ([u8; 4], [u8; 4], [u8; 4]) {
    if is_dir || ext == "DIR" {
        (p.accent_soft, p.accent, p.accent_text)
    } else if ext == "PDF" {
        (p.error_soft, p.error_border, p.error)
    } else if is_code_ext(ext) {
        (p.success_soft, p.success_border, p.success)
    } else if is_archive_ext(ext) {
        (p.warning_soft, p.warning_border, p.warning)
    } else {
        (p.surface, p.border, p.text_dim)
    }
}

/// 矢量回退图标：当 Shell 图标提取失败或无磁盘文件（单测/视觉验收）时绘制清晰的 Editorial 文件/文件夹图标。
fn draw_fallback_icon(pm: &mut Pixmap, tile: SelRect, is_dir: bool, ext: &str, p: &Palette, k: f32) {
    let cx = tile.x as f32 + tile.w as f32 * 0.5;
    let cy = tile.y as f32 + tile.h as f32 * 0.5;
    let is_dark = p.bg[0] < 128;

    if is_dir {
        let w = 28.0 * k;
        let h = 22.0 * k;
        let x0 = cx - w * 0.5;
        let y0 = cy - h * 0.5;
        let tab_w = 11.5 * k;
        let tab_h = 4.2 * k;
        let r = 3.2 * k;

        // 文件夹后层与标签耳
        let mut back = PathBuilder::new();
        back.move_to(x0, y0 + r);
        back.quad_to(x0, y0, x0 + r, y0);
        back.line_to(x0 + tab_w - 1.5 * k, y0);
        back.line_to(x0 + tab_w + 1.5 * k, y0 + tab_h);
        back.line_to(x0 + w - r, y0 + tab_h);
        back.quad_to(x0 + w, y0 + tab_h, x0 + w, y0 + tab_h + r);
        back.line_to(x0 + w, y0 + h - r);
        back.quad_to(x0 + w, y0 + h, x0 + w - r, y0 + h);
        back.line_to(x0 + r, y0 + h);
        back.quad_to(x0, y0 + h, x0, y0 + h - r);
        back.close();
        if let Some(path) = back.finish() {
            let mut paint = Paint::default();
            // 拉丝钛灰/石墨立体文件夹（彻底清除暖陶土硬编码）
            let back_col = if is_dark {
                [112, 112, 118, 255]
            } else {
                [76, 76, 82, 255]
            };
            paint.set_color_rgba8(back_col[0], back_col[1], back_col[2], back_col[3]);
            paint.anti_alias = true;
            pm.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
        }

        // 文件夹前层圆角面（中性高反差钛银/石墨）
        let front = SelRect {
            x: x0.round() as i32,
            y: (y0 + tab_h + 2.2 * k).round() as i32,
            w: w.round() as i32,
            h: (h - tab_h - 2.2 * k).round() as i32,
        };
        let front_col = if is_dark {
            [168, 168, 174, 255]
        } else {
            [42, 42, 46, 255]
        };
        rounded_rect(pm, front, r, front_col, None);
        return;
    }

    // 文档纸张轮廓（右上折角）
    let dw = 23.0 * k;
    let dh = 28.0 * k;
    let x0 = cx - dw * 0.5;
    let y0 = cy - dh * 0.5;
    let fold = 6.5 * k;
    let r = 2.6 * k;

    let mut page = PathBuilder::new();
    page.move_to(x0 + r, y0);
    page.line_to(x0 + dw - fold, y0);
    page.line_to(x0 + dw, y0 + fold);
    page.line_to(x0 + dw, y0 + dh - r);
    page.quad_to(x0 + dw, y0 + dh, x0 + dw - r, y0 + dh);
    page.line_to(x0 + r, y0 + dh);
    page.quad_to(x0, y0 + dh, x0, y0 + dh - r);
    page.line_to(x0, y0 + r);
    page.quad_to(x0, y0, x0 + r, y0);
    page.close();

    let paper_fill = if is_dark {
        [44, 44, 48, 255]
    } else {
        [248, 248, 250, 255]
    };
    let paper_stroke = if is_dark {
        [106, 106, 112, 255]
    } else {
        [182, 182, 188, 255]
    };
    if let Some(path) = page.finish() {
        let mut fill_p = Paint::default();
        fill_p.set_color_rgba8(paper_fill[0], paper_fill[1], paper_fill[2], paper_fill[3]);
        fill_p.anti_alias = true;
        pm.fill_path(&path, &fill_p, FillRule::Winding, Transform::identity(), None);

        let mut stroke_p = Paint::default();
        stroke_p.set_color_rgba8(paper_stroke[0], paper_stroke[1], paper_stroke[2], paper_stroke[3]);
        stroke_p.anti_alias = true;
        let stroke = Stroke {
            width: 1.2 * k,
            line_join: LineJoin::Round,
            ..Default::default()
        };
        pm.stroke_path(&path, &stroke_p, &stroke, Transform::identity(), None);
    }

    // 右上折角三角形
    let mut ear = PathBuilder::new();
    ear.move_to(x0 + dw - fold, y0);
    ear.line_to(x0 + dw - fold, y0 + fold);
    ear.line_to(x0 + dw, y0 + fold);
    ear.close();
    if let Some(path) = ear.finish() {
        let mut paint = Paint::default();
        let ear_col = if is_dark {
            [88, 86, 81, 255]
        } else {
            [226, 222, 212, 255]
        };
        paint.set_color_rgba8(ear_col[0], ear_col[1], ear_col[2], ear_col[3]);
        paint.anti_alias = true;
        pm.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
    }

    let (_, _, accent_ink) = badge_colors(ext, false, p);
    let line_stroke = Stroke {
        width: 1.5 * k,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Default::default()
    };
    let mut accent_paint = Paint::default();
    accent_paint.set_color_rgba8(accent_ink[0], accent_ink[1], accent_ink[2], accent_ink[3]);
    accent_paint.anti_alias = true;

    if is_code_ext(ext) {
        // 精致代码尖括号 `</>`
        let my = y0 + dh * 0.60;
        let mut glyph = PathBuilder::new();
        glyph.move_to(cx - 3.6 * k, my - 3.0 * k);
        glyph.line_to(cx - 6.6 * k, my);
        glyph.line_to(cx - 3.6 * k, my + 3.0 * k);
        glyph.move_to(cx + 3.6 * k, my - 3.0 * k);
        glyph.line_to(cx + 6.6 * k, my);
        glyph.line_to(cx + 3.6 * k, my + 3.0 * k);
        glyph.move_to(cx + 1.1 * k, my - 3.6 * k);
        glyph.line_to(cx - 1.1 * k, my + 3.6 * k);
        if let Some(path) = glyph.finish() {
            pm.stroke_path(&path, &accent_paint, &line_stroke, Transform::identity(), None);
        }
    } else {
        // 顶部强调横条 + 两条次级正文线
        let bar = SelRect {
            x: (x0 + 4.5 * k).round() as i32,
            y: (y0 + 11.5 * k).round() as i32,
            w: (dw - 9.0 * k).round() as i32,
            h: (2.4 * k).round().max(2.0) as i32,
        };
        rounded_rect(pm, bar, 1.2 * k, accent_ink, None);

        let mut lines = PathBuilder::new();
        let lx = x0 + 4.5 * k;
        let y_a = y0 + 17.5 * k;
        let y_b = y0 + 21.5 * k;
        lines.move_to(lx, y_a);
        lines.line_to(x0 + dw - 4.5 * k, y_a);
        lines.move_to(lx, y_b);
        lines.line_to(x0 + dw - 8.5 * k, y_b);
        if let Some(path) = lines.finish() {
            let mut dim_paint = Paint::default();
            dim_paint.set_color_rgba8(paper_stroke[0], paper_stroke[1], paper_stroke[2], 210);
            dim_paint.anti_alias = true;
            pm.stroke_path(&path, &dim_paint, &line_stroke, Transform::identity(), None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{DARK, LIGHT};

    #[test]
    fn format_file_size_produces_clean_human_units() {
        assert_eq!(format_file_size(0), "0 B");
        assert_eq!(format_file_size(512), "512 B");
        assert_eq!(format_file_size(1_536), "1.5 KB");
        assert_eq!(format_file_size(48 * 1024), "48 KB");
        assert_eq!(format_file_size(1_468_006), "1.4 MB");
        assert_eq!(format_file_size(256 * 1024 * 1024), "256 MB");
        assert_eq!(format_file_size(2_469_606_195), "2.3 GB");
    }

    #[test]
    fn metadata_helpers_format_badges_folders_and_parents() {
        assert_eq!(extract_ext_badge(Path::new(r"C:\docs\report.pdf"), false), "PDF");
        assert_eq!(extract_ext_badge(Path::new(r"C:\docs\archive.tar.gz"), false), "GZ");
        assert_eq!(extract_ext_badge(Path::new(r"C:\docs\README"), false), "FILE");
        assert_eq!(extract_ext_badge(Path::new(r"C:\docs\assets"), true), "DIR");
        assert_eq!(format_folder_detail(Some(12)), "文件夹 · 12 项");
        assert_eq!(format_folder_detail(Some(0)), "文件夹 · 0 项");
        assert_eq!(format_folder_detail(None), "文件夹");
        assert_eq!(
            extract_parent_label(Path::new(r"C:\Users\Alice\Documents\spec.pdf")),
            "Documents"
        );
        assert_eq!(extract_parent_label(Path::new(r"C:\spec.pdf")), "C:");
    }

    #[test]
    fn fallback_file_card_renders_opaque_crisp_layout_in_light_and_dark() {
        let meta = FileCardMeta {
            name: "Q4_Architecture_Review_Very_Long_Filename_2026.pdf".into(),
            is_dir: false,
            ext_badge: "PDF".into(),
            detail: "1.4 MB".into(),
            parent_label: "Documents".into(),
        };
        for palette in [&LIGHT, &DARK] {
            let pm = render_file_card_from_meta(&meta, None, palette, 1.0).expect("文件卡渲染应成功");
            assert_eq!((pm.width(), pm.height()), (CARD_W as u32, CARD_H as u32));
            assert!(
                pm.data().as_chunks::<4>().0.iter().all(|px| px[3] == 255),
                "卡片像素应保持不透明以匹配 straight->premul 边框管线"
            );
            let bg = palette.bg;
            let non_bg = pm
                .data()
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|px| px[0] != bg[0] || px[1] != bg[1] || px[2] != bg[2])
                .count();
            assert!(non_bg > 1500, "卡片应包含图块、徽标与文字像素：{non_bg}");
        }
    }

    #[test]
    fn shell_icon_extraction_handles_real_directory_without_leaking() {
        let temp = std::env::temp_dir();
        if let Some(icon) = extract_shell_icon(&temp) {
            assert!(icon.width() > 0 && icon.height() > 0);
            assert!(icon.data().as_chunks::<4>().0.iter().any(|px| px[3] > 0));
        }
        // 不存在的路径应安全返回 None
        let missing = temp.join("loupe-nonexistent-file-card-test-999999.xyz");
        assert!(extract_shell_icon(&missing).is_none());
    }

    /// 视觉 QA 导出：生成浅色与深色两张并排三卡片（PDF / 文件夹 / 代码文件）验收图至 `%TEMP%\loupe-visual-qa\`。
    #[test]
    #[ignore = "视觉 QA 输出 PNG 到临时目录"]
    fn file_card_visual_dump() {
        let dir = std::env::temp_dir().join("loupe-visual-qa");
        std::fs::create_dir_all(&dir).expect("创建视觉验收目录");

        let cards = [
            FileCardMeta {
                name: "Q4_Architecture_Review_2026.pdf".into(),
                is_dir: false,
                ext_badge: "PDF".into(),
                detail: "1.4 MB".into(),
                parent_label: "Documents".into(),
            },
            FileCardMeta {
                name: "Loupe-Design-Assets".into(),
                is_dir: true,
                ext_badge: "DIR".into(),
                detail: "文件夹 · 12 项".into(),
                parent_label: "Workspace".into(),
            },
            FileCardMeta {
                name: "explorer_sel.rs".into(),
                is_dir: false,
                ext_badge: "RS".into(),
                detail: "48 KB".into(),
                parent_label: "app".into(),
            },
        ];

        let dpi = 2.0f32;
        let gap = 24u32;
        let margin = 32u32;

        for (name, palette, mat_rgba) in [
            ("light", &LIGHT, [236u8, 233, 225, 255]),
            ("dark", &DARK, [22u8, 22, 20, 255]),
        ] {
            let mut framed_cards = Vec::with_capacity(cards.len());
            for meta in &cards {
                let raw = render_file_card_from_meta(meta, None, palette, dpi).expect("渲染文件卡");
                let framed = crate::pin::border::with_border(&raw, true).expect("贴图边框");
                framed_cards.push(framed);
            }
            let cw = framed_cards[0].width();
            let ch = framed_cards[0].height();
            let sheet_w = margin * 2 + cw * cards.len() as u32 + gap * (cards.len() as u32 - 1);
            let sheet_h = margin * 2 + ch;
            let mut sheet = Pixmap::new(sheet_w, sheet_h).expect("画布");
            sheet.fill(tiny_skia::Color::from_rgba8(
                mat_rgba[0],
                mat_rgba[1],
                mat_rgba[2],
                mat_rgba[3],
            ));
            for (i, card) in framed_cards.iter().enumerate() {
                let ox = (margin + i as u32 * (cw + gap)) as i32;
                let oy = margin as i32;
                sheet.draw_pixmap(
                    ox,
                    oy,
                    card.as_ref(),
                    &PixmapPaint::default(),
                    Transform::identity(),
                    None,
                );
            }
            let out = dir.join(format!("file_card_{name}.png"));
            std::fs::write(&out, sheet.encode_png().expect("png")).expect("写入 PNG");
            eprintln!("已输出 {out:?}");
        }
    }
}
