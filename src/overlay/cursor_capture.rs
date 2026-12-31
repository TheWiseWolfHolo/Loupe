// SPDX-License-Identifier: GPL-3.0-only
//! 捕获实时鼠标指针（用于 `` ` `` 键实时开关显示与导出烘焙）：
//! 通过 `GetCursorInfo` + `GetIconInfo` + 黑白双底 `DrawIconEx` 准确重建含 Alpha 与单色反色指针像素。

use tiny_skia::Pixmap;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLACKNESS, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, PatBlt, SelectObject, WHITENESS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CURSOR_SHOWING, CURSORINFO, DI_NORMAL, DrawIconEx, GetCursorInfo, GetIconInfo, GetSystemMetrics, ICONINFO,
    SM_CXCURSOR, SM_CYCURSOR,
};

/// 捕获的鼠标指针精灵（预乘 RGBA + 画布坐标左上角）。
pub(super) struct CapturedCursor {
    pub(super) pixmap: Pixmap,
    pub(super) x: i32,
    pub(super) y: i32,
}

/// 在覆盖层打开前抓取当前鼠标指针图像与热点位置（转换为覆盖层画布坐标）。
pub(super) fn capture_live_cursor(origin_x: i32, origin_y: i32) -> Option<CapturedCursor> {
    unsafe {
        let mut ci = CURSORINFO {
            cbSize: std::mem::size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        if GetCursorInfo(&mut ci).is_err() || (ci.flags.0 & CURSOR_SHOWING.0) == 0 || ci.hCursor.0.is_null() {
            return None;
        }
        let mut ii = ICONINFO::default();
        if GetIconInfo(ci.hCursor.into(), &mut ii).is_err() {
            return None;
        }
        let hx = ii.xHotspot as i32;
        let hy = ii.yHotspot as i32;
        if !ii.hbmMask.0.is_null() {
            let _ = DeleteObject(ii.hbmMask.into());
        }
        if !ii.hbmColor.0.is_null() {
            let _ = DeleteObject(ii.hbmColor.into());
        }

        let w = GetSystemMetrics(SM_CXCURSOR).clamp(16, 128);
        let h = GetSystemMetrics(SM_CYCURSOR).clamp(16, 128);
        let black = render_icon_on_bg(ci.hCursor, w, h, true)?;
        let white = render_icon_on_bg(ci.hCursor, w, h, false)?;

        let mut pm = Pixmap::new(w as u32, h as u32)?;
        let dst = pm.data_mut();
        let mut any_visible = false;
        for i in 0..(w as usize * h as usize) {
            let off = i * 4;
            // DIB 为 BGRA
            let (bb, bg, br) = (black[off] as i32, black[off + 1] as i32, black[off + 2] as i32);
            let (wb, wg, wr) = (white[off] as i32, white[off + 1] as i32, white[off + 2] as i32);
            let diff = ((wr - br) + (wg - bg) + (wb - bb)) / 3;
            let a = (255 - diff).clamp(0, 255) as u8;
            if a == 0 {
                continue;
            }
            any_visible = true;
            // 黑底上的绘制结果即预乘颜色值，夹紧不超过 alpha 满足 tiny-skia 预乘约束
            dst[off] = (br.clamp(0, a as i32)) as u8;
            dst[off + 1] = (bg.clamp(0, a as i32)) as u8;
            dst[off + 2] = (bb.clamp(0, a as i32)) as u8;
            dst[off + 3] = a;
        }
        if !any_visible {
            return None;
        }
        Some(CapturedCursor {
            pixmap: pm,
            x: ci.ptScreenPos.x - origin_x - hx,
            y: ci.ptScreenPos.y - origin_y - hy,
        })
    }
}

unsafe fn render_icon_on_bg(
    hcursor: windows::Win32::UI::WindowsAndMessaging::HCURSOR,
    w: i32,
    h: i32,
    black_bg: bool,
) -> Option<Vec<u8>> {
    let dc = unsafe { CreateCompatibleDC(None) };
    if dc.0.is_null() {
        return None;
    }
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        bmiColors: [Default::default()],
    };
    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    let Ok(bmp) = (unsafe { CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) }) else {
        unsafe {
            let _ = DeleteDC(dc);
        }
        return None;
    };
    if bits.is_null() {
        unsafe {
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(dc);
        }
        return None;
    }
    let old = unsafe { SelectObject(dc, bmp.into()) };
    let rop = if black_bg { BLACKNESS } else { WHITENESS };
    unsafe {
        let _ = PatBlt(dc, 0, 0, w, h, rop);
        let _ = DrawIconEx(dc, 0, 0, hcursor.into(), w, h, 0, None, DI_NORMAL);
    }
    let len = (w as usize) * (h as usize) * 4;
    let out = unsafe { std::slice::from_raw_parts(bits as *const u8, len).to_vec() };
    unsafe {
        let _ = SelectObject(dc, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(dc);
    }
    Some(out)
}

/// 将预乘鼠标指针精灵合成到目标画布上，位置偏移为 `(offset_x, offset_y)`，可选裁剪到 `clip`。
pub(super) fn composite_cursor(dst: &mut Pixmap, cursor: &CapturedCursor, offset_x: i32, offset_y: i32) {
    let full = super::geometry::SelRect {
        x: 0,
        y: 0,
        w: dst.width() as i32,
        h: dst.height() as i32,
    };
    composite_cursor_clipped(dst, cursor, offset_x, offset_y, full);
}

/// 将预乘鼠标指针精灵合成到目标画布，并严格限制在 `clip` 矩形内。
pub(super) fn composite_cursor_clipped(
    dst: &mut Pixmap,
    cursor: &CapturedCursor,
    offset_x: i32,
    offset_y: i32,
    clip: super::geometry::SelRect,
) {
    let (dw, dh) = (dst.width() as i32, dst.height() as i32);
    let (sw, sh) = (cursor.pixmap.width() as i32, cursor.pixmap.height() as i32);
    let gx0 = cursor.x + offset_x;
    let gy0 = cursor.y + offset_y;
    let x0 = gx0.max(0).max(clip.x);
    let y0 = gy0.max(0).max(clip.y);
    let x1 = (gx0 + sw).min(dw).min(clip.x + clip.w);
    let y1 = (gy0 + sh).min(dh).min(clip.y + clip.h);
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let src_data = cursor.pixmap.data();
    let dst_data = dst.data_mut();
    for gy in y0..y1 {
        let sy = (gy - gy0) as usize;
        for gx in x0..x1 {
            let sx = (gx - gx0) as usize;
            let soff = (sy * sw as usize + sx) * 4;
            let sa = src_data[soff + 3] as u32;
            if sa == 0 {
                continue;
            }
            let doff = (gy as usize * dw as usize + gx as usize) * 4;
            if sa == 255 {
                dst_data[doff..doff + 4].copy_from_slice(&src_data[soff..soff + 4]);
            } else {
                let inv = 255 - sa;
                for c in 0..3 {
                    let s = src_data[soff + c] as u32;
                    let d = dst_data[doff + c] as u32;
                    dst_data[doff + c] = (s + (d * inv + 127) / 255).min(255) as u8;
                }
                dst_data[doff + 3] = (sa + (dst_data[doff + 3] as u32 * inv + 127) / 255).min(255) as u8;
            }
        }
    }
}
