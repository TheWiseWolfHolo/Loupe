// SPDX-License-Identifier: GPL-3.0-only
//! 自绘弹出菜单（Claude Editorial 风格，托盘右键菜单与贴图右键菜单共用）：
//! 无边框 + 柔和悬浮阴影 + 主题配色 + 左勾选圆点 + 右对齐等宽快捷键提示；
//! 单击左键释放即执行、支持键盘上下导航与 Esc、跨多显示器虚拟屏自动限位与翻转。
//! 文件分工：`wnd` 窗口创建与消息分发、`draw` 上屏绘制。

mod draw;
pub mod icons;
mod wnd;

use std::borrow::Cow;

pub use icons::MenuIcon;

use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteDC, DeleteObject, HBITMAP, HDC};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use crate::overlay::surface::create_dib_surface;
use crate::render::text as dwrite;

pub(super) const WINDOW_CLASS: PCWSTR = w!("loupe.popmenu");
/// 常规菜单项行高（未缩放基准值）。
pub(super) const ITEM_H: i32 = 32;
/// 长菜单（>= 16 项）紧凑行高，保证在 1080p/768p 高缩放屏下不溢出屏幕。
pub(super) const ITEM_H_COMPACT: i32 = 27;
/// 左右内边距。
pub(super) const PAD_X: i32 = 13;
/// 存在左侧图标或勾选项时的文字起始左内边距（留给 15px 细线图标 + 9px 间距）。
pub(super) const ICON_PAD_X: i32 = 36;
/// 标签与右对齐快捷键之间的最小间距。
const SHORTCUT_GAP: i32 = 26;
/// 菜单上下内边距（给圆角外框留出舒展呼吸感）。
pub(super) const PAD_Y: i32 = 6;
/// 分隔线占位高度。
pub(super) const SEP_H: i32 = 9;
/// 内容圆角（Claude Editorial 11px 规范）。
pub(super) const CORNER: f32 = 11.0;
/// 菜单外围紧支集柔光留白（与 `GlassStyle::Popover` 对齐，杜绝边缘截断）。
pub(super) const SHADOW_PAD: i32 = 11;
/// 菜单卡片最小宽度（未缩放基准值）。
const MIN_W: i32 = 188;

/// 弹出锚点方向。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Anchor {
    /// 托盘右键菜单：自光标向左上方展开。
    AboveLeft,
    /// 常规上下文菜单（如贴图右键）：自光标向右下方展开，贴边时自动翻转。
    BelowRight,
}

/// 菜单项。
#[derive(Clone, Debug)]
pub struct Item {
    pub id: usize,
    pub text: Cow<'static, str>,
    /// 右对齐等宽快捷键提示（空串时不绘制）。
    pub shortcut: Cow<'static, str>,
    /// 左侧极简细线图标（可选）。
    pub icon: Option<MenuIcon>,
    /// true 时以陶土色对勾/状态高亮标示已启用项。
    pub checked: bool,
    /// true 时悬停采用克制暖朱红提醒（如退出、销毁、关闭全部）。
    pub danger: bool,
    /// true 时在本项上方绘制 1px 细分隔线。
    pub separator_before: bool,
}

impl Item {
    pub const fn new(id: usize, text: &'static str) -> Self {
        Self {
            id,
            text: Cow::Borrowed(text),
            shortcut: Cow::Borrowed(""),
            icon: None,
            checked: false,
            danger: false,
            separator_before: false,
        }
    }

    pub fn owned(id: usize, text: impl Into<String>) -> Self {
        Self {
            id,
            text: Cow::Owned(text.into()),
            shortcut: Cow::Borrowed(""),
            icon: None,
            checked: false,
            danger: false,
            separator_before: false,
        }
    }

    pub const fn with_icon(mut self, icon: MenuIcon) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn with_shortcut(mut self, shortcut: impl Into<Cow<'static, str>>) -> Self {
        self.shortcut = shortcut.into();
        self
    }

    pub const fn with_checked(mut self, checked: bool) -> Self {
        self.checked = checked;
        self
    }

    pub const fn with_danger(mut self) -> Self {
        self.danger = true;
        self
    }

    pub const fn with_sep(mut self) -> Self {
        self.separator_before = true;
        self
    }
}

/// 弹出菜单运行上下文。
pub(super) struct Ctx {
    pub items: Vec<Item>,
    pub palette: &'static crate::theme::Palette,
    pub scale: f32,
    pub item_h: i32,
    pub w: i32,
    pub h: i32,
    pub shadow_pad: i32,
    pub card_w: i32,
    pub card_h: i32,
    pub left_pad: i32,
    pub has_leading: bool,
    pub ys: Vec<i32>,
    pub hover: Option<usize>,
    pub result: Option<usize>,
    pub hwnd: HWND,
    pub mem_dc: HDC,
    pub dib_bmp: HBITMAP,
    pub dib_bits: *mut u8,
}

impl Drop for Ctx {
    fn drop(&mut self) {
        unsafe {
            if !self.mem_dc.0.is_null() {
                let _ = DeleteDC(self.mem_dc);
            }
            if !self.dib_bmp.0.is_null() {
                let _ = DeleteObject(self.dib_bmp.into());
            }
        }
    }
}

/// 托盘向左上弹出的快捷入口（等价 `popup_at(..., Anchor::AboveLeft)`）。
pub fn popup(owner: HWND, items: Vec<Item>, palette: &'static crate::theme::Palette) -> Option<usize> {
    popup_at(owner, items, palette, Anchor::AboveLeft)
}

/// 按指定锚点弹出菜单并阻塞，返回左键点击或 Enter 选中的菜单项 id（取消返回 None）。
pub fn popup_at(
    owner: HWND,
    items: Vec<Item>,
    palette: &'static crate::theme::Palette,
    anchor: Anchor,
) -> Option<usize> {
    let mut pt = POINT::default();
    let has_cursor = unsafe { GetCursorPos(&mut pt) }.is_ok();
    let scale = if has_cursor {
        crate::overlay::ui::Ui::dpi_scale_at_point((pt.x, pt.y))
    } else {
        let dpi = unsafe { GetDpiForWindow(owner) };
        if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 }
    };
    let base_item_h = if items.len() >= 16 { ITEM_H_COMPACT } else { ITEM_H };
    let item_h = (base_item_h as f32 * scale).round() as i32;
    let sep_h = (SEP_H as f32 * scale).round() as i32;
    let pad_x = (PAD_X as f32 * scale).round() as i32;
    let has_leading = items.iter().any(|it| it.checked || it.icon.is_some());
    let left_pad = if has_leading {
        (ICON_PAD_X as f32 * scale).round() as i32
    } else {
        pad_x
    };
    let pad_y = (PAD_Y as f32 * scale).round() as i32;
    let shadow_pad = (SHADOW_PAD as f32 * scale).ceil() as i32;

    // 统一用 DirectWrite UI + Mono 字体测量宽度，与实际绘制同源
    let ui_spec = dwrite::FontSpec::ui(13.2 * scale);
    let mono_spec = dwrite::FontSpec::mono(11.0 * scale);
    let max_label_w = items
        .iter()
        .filter(|it| !it.text.is_empty())
        .map(|it| dwrite::measure(&it.text, &ui_spec).0.ceil() as i32)
        .max()
        .unwrap_or(0);
    let max_shortcut_w = items
        .iter()
        .filter(|it| !it.shortcut.is_empty())
        .map(|it| dwrite::measure(&it.shortcut, &mono_spec).0.ceil() as i32)
        .max()
        .unwrap_or(0);
    let shortcut_extra = if max_shortcut_w > 0 {
        (SHORTCUT_GAP as f32 * scale).round() as i32 + max_shortcut_w
    } else {
        0
    };
    let card_w = (left_pad + max_label_w + shortcut_extra + pad_x).max((MIN_W as f32 * scale).round() as i32);

    let mut ys = Vec::with_capacity(items.len());
    let mut y = shadow_pad + pad_y;
    for it in &items {
        if it.separator_before {
            y += sep_h;
        }
        ys.push(y);
        y += item_h;
    }
    let card_h = (y - shadow_pad) + pad_y;
    let w = card_w + shadow_pad * 2;
    let h = card_h + shadow_pad * 2;

    let vscreen = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    let (x, ypos) = place_menu((pt.x, pt.y), (card_w, card_h), shadow_pad, vscreen, anchor);

    let hwnd = match wnd::create_window(owner, x, ypos, w, h) {
        Ok(h) => h,
        Err(_) => return None,
    };
    let mut ctx = Ctx {
        items,
        palette,
        scale,
        item_h,
        w,
        h,
        shadow_pad,
        card_w,
        card_h,
        left_pad,
        has_leading,
        ys,
        hover: None,
        result: None,
        hwnd,
        mem_dc: Default::default(),
        dib_bmp: Default::default(),
        dib_bits: std::ptr::null_mut(),
    };
    match create_dib_surface(w as u32, h as u32) {
        Ok((dc, bmp, bits)) => {
            ctx.mem_dc = dc;
            ctx.dib_bmp = bmp;
            ctx.dib_bits = bits;
        }
        Err(_) => {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return None;
        }
    }
    let raw = Box::into_raw(Box::new(ctx));
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
        let _ = SetFocus(Some(hwnd));
    }
    unsafe {
        draw::present(&*raw);
    }

    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            let _ = DispatchMessageW(&msg);
        }
    }
    let ctx = unsafe { Box::from_raw(raw) };
    let result = ctx.result;
    unsafe {
        if IsWindow(Some(hwnd)).as_bool() {
            let _ = DestroyWindow(hwnd);
        }
    }
    result
}

/// 按锚点与虚拟屏幕边界计算弹出窗口左上角（含 `shadow_pad` 偏移，保证卡片边缘贴合光标）。
fn place_menu(
    pt: (i32, i32),
    card_size: (i32, i32),
    shadow_pad: i32,
    vscreen: (i32, i32, i32, i32),
    anchor: Anchor,
) -> (i32, i32) {
    let (vx, vy, vw, vh) = vscreen;
    let (cw, ch) = card_size;
    let margin = 4;
    let min_x = vx + margin;
    let max_x = (vx + vw - cw - margin).max(min_x);
    let min_y = vy + margin;
    let max_y = (vy + vh - ch - margin).max(min_y);

    let (card_x, card_y) = match anchor {
        Anchor::AboveLeft => ((pt.0 - cw + 8).clamp(min_x, max_x), (pt.1 - ch + 8).clamp(min_y, max_y)),
        Anchor::BelowRight => {
            let rx = if pt.0 + 2 + cw <= vx + vw - margin {
                pt.0 + 2
            } else {
                pt.0 - cw - 2
            };
            let ry = if pt.1 + 2 + ch <= vy + vh - margin {
                pt.1 + 2
            } else {
                pt.1 - ch - 2
            };
            (rx.clamp(min_x, max_x), ry.clamp(min_y, max_y))
        }
    };
    (card_x - shadow_pad, card_y - shadow_pad)
}

impl Ctx {
    /// 判断点是否落在可见菜单卡片内（排除外围透明阴影带）。
    pub(super) fn in_card(&self, x: i32, y: i32) -> bool {
        x >= self.shadow_pad
            && x < self.shadow_pad + self.card_w
            && y >= self.shadow_pad
            && y < self.shadow_pad + self.card_h
    }

    /// 命中菜单项（卡片外或分隔线上返回 None）。
    pub(super) fn hit_item(&self, x: i32, y: i32) -> Option<usize> {
        if !self.in_card(x, y) {
            return None;
        }
        self.ys.iter().position(|yy| y >= *yy && y < *yy + self.item_h)
    }

    pub(super) fn close(&mut self) {
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn place_menu_respects_negative_virtual_screen_and_flips_on_edge() {
        let vscreen = (-1920, 0, 3840, 1080);
        // 副屏左上区域向下右展开：不越出负坐标左边界
        let (x, y) = place_menu((-1800, 100), (220, 300), 7, vscreen, Anchor::BelowRight);
        assert_eq!((x + 7, y + 7), (-1798, 102));

        // 贴近右下角时自动向左上翻转，仍留在虚拟屏内
        let (fx, fy) = place_menu((1900, 1050), (220, 300), 7, vscreen, Anchor::BelowRight);
        assert!(fx + 7 >= -1916 && fx + 7 + 220 <= 1916);
        assert!(fy + 7 >= 4 && fy + 7 + 300 <= 1076);
        assert!(fx + 7 < 1900 && fy + 7 < 1050);

        // 托盘向左上弹出
        let (tx, ty) = place_menu((1860, 1040), (200, 180), 7, vscreen, Anchor::AboveLeft);
        assert!(tx + 7 + 200 <= 1916 && ty + 7 + 180 <= 1076);
    }
}
