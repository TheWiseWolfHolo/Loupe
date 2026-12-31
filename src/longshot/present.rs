// SPDX-License-Identifier: GPL-3.0-only
//! 长截图状态条上屏：分层窗口像素提交（`UpdateLayeredWindow`）与
//! 窗口状态取回。绘制见 `bar`，执行流程见 `window`。

use std::borrow::Cow;

use windows::Win32::Foundation::{COLORREF, HWND, POINT, SIZE};
use windows::Win32::Graphics::Gdi::{AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION, HDC};
use windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState;
use windows::Win32::UI::WindowsAndMessaging::{
    GWLP_USERDATA, GetWindowLongPtrW, GetWindowRect, ULW_ALPHA, UpdateLayeredWindow,
};

use super::window::Win;

/// 计算状态条左侧展示文案：
/// - 调整选区或快捷平移态：显示实时 `宽×高` 像素尺寸；
/// - 存在瞬时警告、暂停提示或手动裁剪摘要时：显示简洁提示文案；
/// - 常规静息与滚动拼接态：纵向显示 `{px} px`，横向显示 `横向 · {px} px`。
pub(super) fn status_text(win: &Win) -> Cow<'_, str> {
    if let Some(edit) = &win.region_edit {
        return Cow::Owned(format!("{}×{}", edit.draft.w, edit.draft.h));
    }
    if let Some(press) = &win.region_btn_press
        && press.panning
    {
        return Cow::Owned(format!("{}×{}", press.draft.w, press.draft.h));
    }
    let hint = win.session.hint();
    if !hint.is_empty() {
        return Cow::Borrowed(hint);
    }
    format_resting_extent(win.session.horizontal(), win.session.display_extent())
}

/// 格式化静息态拼接读数：纵向为 `{extent} px`，横向为 `横向 · {extent} px`。
pub(super) fn format_resting_extent(horizontal: bool, extent: u32) -> Cow<'static, str> {
    if horizontal {
        Cow::Owned(format!("横向 · {extent} px"))
    } else {
        Cow::Owned(format!("{extent} px"))
    }
}

/// 绘制状态条并提交到分层窗口。
pub(super) fn redraw(hwnd: HWND) {
    let Some(win) = win_from(hwnd) else {
        return;
    };
    let text = status_text(win).into_owned();
    let vp = win.active_viewport();
    win.sync_bar_for_text(vp, &text);
    let Some(mut pixmap) = tiny_skia::Pixmap::new(win.w as u32, win.h as u32) else {
        return;
    };
    let auto_scroll = win.auto_scroll.is_running();
    let adjusting = win.is_adjusting_region();
    let state = super::bar::State {
        can_undo: win.session.can_undo(),
        auto_crop: win.session.auto_crop(),
        auto_scroll,
        horizontal: win.session.horizontal(),
        adjusting,
        more_open: win.menu_open,
        crop_top: win.session.crop_top(),
        crop_bottom: win.session.crop_bottom(),
        hint: &text,
        hover: win.hover,
    };
    super::bar::render(&mut pixmap, &win.bar, &state, win.palette);
    // 预览窗：拼接高度、裁剪或交互态变化时重绘
    if let Some(preview) = win.preview.as_mut() {
        preview.update(&win.session);
    }
    // RGBA → premultiplied BGRA 写入 DIB（tiny-skia 像素本就是 premultiplied）。
    let bgra = premul_bgra(pixmap.data());
    unsafe {
        std::ptr::copy_nonoverlapping(bgra.as_ptr(), win.dib_bits, bgra.len());
        present_at(hwnd, win.mem_dc, win.bar.rect.x, win.bar.rect.y, win.w, win.h);
    }
    win.dirty = false;
}

/// UpdateLayeredWindow 提交（窗口位置不变，只更新像素）。
#[allow(dead_code)]
pub(super) unsafe fn present(hwnd: HWND, mem_dc: HDC) {
    unsafe {
        let mut rect = windows::Win32::Foundation::RECT::default();
        let _ = GetWindowRect(hwnd, &mut rect);
        present_at(
            hwnd,
            mem_dc,
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
        );
    }
}

/// UpdateLayeredWindow 原子提交：一次调用同步更新位置、尺寸与像素，避免拖框缩放闪烁。
pub(super) unsafe fn present_at(hwnd: HWND, mem_dc: HDC, x: i32, y: i32, w: i32, h: i32) {
    unsafe {
        let ppt_dst = POINT { x, y };
        let psize = SIZE { cx: w, cy: h };
        let ppt_src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let _ = UpdateLayeredWindow(
            hwnd,
            None,
            Some(&ppt_dst),
            Some(&psize),
            Some(mem_dc),
            Some(&ppt_src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
    }
}

/// RGBA（premultiplied）→ BGRA。
pub(super) fn premul_bgra(rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgba.len());
    for px in rgba.as_chunks::<4>().0 {
        out.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
    }
    out
}

/// 从窗口用户数据取回运行时状态。
pub(super) fn win_from(hwnd: HWND) -> Option<&'static mut Win> {
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
        if ptr == 0 { None } else { Some(&mut *(ptr as *mut Win)) }
    }
}

/// Ctrl 是否按下（Ctrl+Z 撤销等）。
pub(super) fn ctrl_down() -> bool {
    unsafe { GetKeyState(0x11) as u16 & 0x8000 != 0 }
}

/// Shift 是否按下（Shift+J/K 恢复裁剪、Ctrl+Shift+S 快速保存、Shift+C 识别文字、Shift+方向键/滚轮微调）。
pub(super) fn shift_down() -> bool {
    unsafe { GetKeyState(0x10) as u16 & 0x8000 != 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resting_extent_formats_vertical_and_horizontal() {
        assert_eq!(format_resting_extent(false, 1840), "1840 px");
        assert_eq!(format_resting_extent(true, 2460), "横向 · 2460 px");
    }
}
