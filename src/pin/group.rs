// SPDX-License-Identifier: GPL-3.0-only
//! 轻量贴图分组管理：
//! - 分组名称规范化、存活分组汇总排序（默认分组置顶 + 其余按名称排序）与可见性状态判定；
//! - 贴图窗口左上角非破坏性分组标签胶囊绘制（仅作用于显示帧，永不污染导出/复制像素）；
//! - 轻量 Claude Editorial 单行 Win32 模态分组名输入框（支持中文 IME、Enter 确认、Esc 取消、零第三方依赖）。

use std::collections::BTreeMap;

use tiny_skia::{FillRule, Paint, PathBuilder, Pixmap, Transform};
use windows::Win32::Foundation::{COLORREF, GetLastError, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW,
    CreateSolidBrush, DEFAULT_CHARSET, DIB_RGB_COLORS, DeleteObject, EndPaint, FillRect, HBRUSH, HDC, HFONT,
    InvalidateRect, OUT_DEFAULT_PRECIS, PAINTSTRUCT, SRCCOPY, SetBkColor, SetTextColor, StretchDIBits,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use crate::editor::Point as FPoint;
use crate::overlay::geometry::{SelRect, in_rect};
use crate::overlay::shape::rounded_rect;
use crate::render::text::{self as dwrite, FontSpec};
use crate::theme::Palette;

/// 默认分组名。
pub const DEFAULT_GROUP: &str = "默认分组";
/// 自定义分组名最大字符数。
pub const MAX_GROUP_NAME_CHARS: usize = 20;

const INPUT_WND_CLASS: PCWSTR = w!("loupe.pin.group_prompt");
const EDIT_CTRL_ID: isize = 201;
const EM_SETLIMITTEXT: u32 = 0x00C5;
const DIALOG_W: i32 = 340;
const DIALOG_H: i32 = 148;

/// `serde(default)` 使用的默认分组名工厂函数。
pub(super) fn default_group_name() -> String {
    DEFAULT_GROUP.to_string()
}

/// 规范化分组名称：去首尾空白、过滤控制字符、空串回退 `DEFAULT_GROUP`、最长截断至 20 字符。
pub(crate) fn normalize_group_name(raw: &str) -> String {
    let cleaned: String = raw.chars().filter(|c| !c.is_control()).collect::<String>();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return DEFAULT_GROUP.to_string();
    }
    trimmed.chars().take(MAX_GROUP_NAME_CHARS).collect()
}

/// 单个分组的存活统计摘要。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupSummary {
    pub name: String,
    pub total: usize,
    pub visible: usize,
}

impl GroupSummary {
    /// 分组内至少有一张贴图当前可见。
    pub fn has_visible(&self) -> bool {
        self.visible > 0
    }

    /// 分组内全部贴图当前均处于隐藏状态。
    #[allow(dead_code)]
    pub fn is_all_hidden(&self) -> bool {
        self.total > 0 && self.visible == 0
    }
}

/// 将存活贴图的 `(分组名, 是否可见)` 聚合成有序摘要列表：`DEFAULT_GROUP` 置顶，其余按名称升序排列。
pub(crate) fn summarize_groups<'a>(entries: impl IntoIterator<Item = (&'a str, bool)>) -> Vec<GroupSummary> {
    let mut map: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    for (raw_name, visible) in entries {
        let name = normalize_group_name(raw_name);
        let slot = map.entry(name).or_insert((0, 0));
        slot.0 += 1;
        if visible {
            slot.1 += 1;
        }
    }
    let mut out: Vec<GroupSummary> = map
        .into_iter()
        .map(|(name, (total, visible))| GroupSummary { name, total, visible })
        .collect();
    out.sort_by(|a, b| match (a.name == DEFAULT_GROUP, b.name == DEFAULT_GROUP) {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => a.name.cmp(&b.name),
    });
    out
}

/// 在贴图内容左上角绘制非破坏性分组标签胶囊（仅在 `rebind` 显示帧调用，永不写入 `self.raw`）。
pub(super) fn draw_group_pill(
    pm: &mut Pixmap,
    group: &str,
    pad_px: i32,
    (vw, vh): (u32, u32),
    has_exclude_badge: bool,
    hwnd: HWND,
) {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    let k = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };
    draw_group_pill_with_palette(
        pm,
        group,
        pad_px,
        (vw, vh),
        has_exclude_badge,
        k,
        super::theme_palette(),
    );
}

/// 纯绘制入口（便于 Light / Dark 调色板下无窗口单测核验）。
pub(super) fn draw_group_pill_with_palette(
    pm: &mut Pixmap,
    group: &str,
    pad_px: i32,
    (vw, vh): (u32, u32),
    has_exclude_badge: bool,
    dpi_scale: f32,
    palette: &Palette,
) {
    if group.is_empty() || group == DEFAULT_GROUP {
        return;
    }
    let k = dpi_scale.clamp(1.0, 3.0);
    let content_w = (vw as i32 - pad_px * 2).max(0);
    let content_h = (vh as i32 - pad_px * 2).max(0);
    let inset = (6.0 * k).round() as i32;
    let bh = (20.0 * k).round() as i32;
    let badge_offset = if has_exclude_badge {
        (22.0 * k).round() as i32 + (5.0 * k).round() as i32
    } else {
        0
    };
    let avail_w = content_w - inset * 2 - badge_offset;
    if avail_w < (40.0 * k).round() as i32 || content_h < bh + inset * 2 + 6 {
        return;
    }

    let spec = FontSpec::ui_medium(10.5 * k);
    let dot_r = 2.6 * k;
    let pad_l = (7.0 * k).round() as i32;
    let pad_r = (7.5 * k).round() as i32;
    let dot_gap = (5.0 * k).round() as i32;
    let dot_slot = (dot_r * 2.0).ceil() as i32;
    let max_text_w = (avail_w - pad_l - dot_slot - dot_gap - pad_r).max(16) as f32;
    let label = super::file_card::truncate_to_width(group, &spec, max_text_w);
    let (tw, th) = dwrite::measure(&label, &spec);
    let bw = (pad_l + dot_slot + dot_gap + tw.ceil() as i32 + pad_r).min(avail_w);

    let x = pad_px + inset + badge_offset;
    let y = pad_px + inset;
    let rect = SelRect { x, y, w: bw, h: bh };
    rounded_rect(
        pm,
        rect,
        6.0 * k,
        [palette.bg[0], palette.bg[1], palette.bg[2], 232],
        Some([palette.border[0], palette.border[1], palette.border[2], 220]),
    );

    // 左侧陶土状态圆点
    let dot_cx = x as f32 + pad_l as f32 + dot_r;
    let dot_cy = y as f32 + bh as f32 * 0.5;
    if let Some(circle) = PathBuilder::from_circle(dot_cx, dot_cy, dot_r) {
        let mut paint = Paint::default();
        paint.set_color_rgba8(palette.accent[0], palette.accent[1], palette.accent[2], 255);
        paint.anti_alias = true;
        pm.fill_path(&circle, &paint, FillRule::Winding, Transform::identity(), None);
    }

    let tx = x as f32 + (pad_l + dot_slot + dot_gap) as f32;
    let ty = y as f32 + (bh as f32 - th) * 0.5 - 0.3 * k;
    dwrite::draw(
        pm,
        FPoint::new(tx, ty),
        &label,
        &spec,
        palette.text,
        Transform::identity(),
    );
}

fn colorref_from_rgba(rgba: [u8; 4]) -> COLORREF {
    COLORREF(u32::from(rgba[0]) | (u32::from(rgba[1]) << 8) | (u32::from(rgba[2]) << 16))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PromptHover {
    Cancel,
    Confirm,
}

struct PromptCtx {
    hwnd: HWND,
    edit_hwnd: HWND,
    palette: &'static Palette,
    scale: f32,
    w: i32,
    h: i32,
    input_box: SelRect,
    cancel_btn: SelRect,
    confirm_btn: SelRect,
    hover: Option<PromptHover>,
    edit_font: HFONT,
    edit_brush: HBRUSH,
    bg_brush: HBRUSH,
    orig_edit_proc: isize,
    result: Option<String>,
    done: bool,
}

impl Drop for PromptCtx {
    fn drop(&mut self) {
        unsafe {
            if !self.edit_font.0.is_null() {
                let _ = DeleteObject(self.edit_font.into());
            }
            if !self.edit_brush.0.is_null() {
                let _ = DeleteObject(self.edit_brush.into());
            }
            if !self.bg_brush.0.is_null() {
                let _ = DeleteObject(self.bg_brush.into());
            }
        }
    }
}

/// 弹出轻量 Claude Editorial 单行 Win32 模态输入框让用户输入新分组名称（支持中文 IME、Enter 确认、Esc 取消）。
pub(super) fn prompt_new_group_name(owner: HWND, palette: &'static Palette) -> Option<String> {
    let dpi = unsafe { GetDpiForWindow(owner) };
    let scale = if dpi == 0 {
        1.0
    } else {
        (dpi as f32 / 96.0).clamp(1.0, 3.0)
    };
    let w = (DIALOG_W as f32 * scale).round() as i32;
    let h = (DIALOG_H as f32 * scale).round() as i32;
    let pad = (18.0 * scale).round() as i32;
    let input_y = (50.0 * scale).round() as i32;
    let input_h = (32.0 * scale).round() as i32;
    let input_box = SelRect {
        x: pad,
        y: input_y,
        w: w - pad * 2,
        h: input_h,
    };
    let btn_w = (72.0 * scale).round() as i32;
    let btn_h = (30.0 * scale).round() as i32;
    let btn_gap = (8.0 * scale).round() as i32;
    let btn_y = h - pad - btn_h;
    let confirm_btn = SelRect {
        x: w - pad - btn_w,
        y: btn_y,
        w: btn_w,
        h: btn_h,
    };
    let cancel_btn = SelRect {
        x: confirm_btn.x - btn_gap - btn_w,
        y: btn_y,
        w: btn_w,
        h: btn_h,
    };

    let mut pt = POINT::default();
    let vscreen = unsafe {
        let _ = GetCursorPos(&mut pt);
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    let min_x = vscreen.0 + 8;
    let max_x = (vscreen.0 + vscreen.2 - w - 8).max(min_x);
    let min_y = vscreen.1 + 8;
    let max_y = (vscreen.1 + vscreen.3 - h - 8).max(min_y);
    let win_x = (pt.x - w / 2).clamp(min_x, max_x);
    let win_y = (pt.y - h / 2).clamp(min_y, max_y);

    let hinst: windows::Win32::Foundation::HINSTANCE = unsafe { GetModuleHandleW(None).unwrap_or_default().into() };
    unsafe {
        let wc = WNDCLASSW {
            lpfnWndProc: Some(prompt_wndproc),
            hInstance: hinst,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: INPUT_WND_CLASS,
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 && GetLastError().0 != 1410 {
            return None;
        }
    }

    let Ok(hwnd) = (unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            INPUT_WND_CLASS,
            w!("新建贴图分组"),
            WS_POPUP | WS_CLIPCHILDREN,
            win_x,
            win_y,
            w,
            h,
            Some(owner),
            None,
            Some(hinst),
            None,
        )
    }) else {
        return None;
    };

    let edit_inset_x = (10.0 * scale).round() as i32;
    let edit_h = (20.0 * scale).round() as i32;
    let edit_y = input_box.y + (input_box.h - edit_h) / 2;
    let Ok(edit_hwnd) = (unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("EDIT"),
            PCWSTR::null(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(0x0080), // ES_AUTOHSCROLL
            input_box.x + edit_inset_x,
            edit_y,
            (input_box.w - edit_inset_x * 2).max(40),
            edit_h,
            Some(hwnd),
            Some(HMENU(EDIT_CTRL_ID as *mut _)),
            Some(hinst),
            None,
        )
    }) else {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        return None;
    };

    let font_h = -((13.5 * scale).round() as i32);
    let edit_font = unsafe {
        CreateFontW(
            font_h,
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            w!("Microsoft YaHei UI"),
        )
    };
    let edit_brush = unsafe { CreateSolidBrush(colorref_from_rgba(palette.surface)) };
    let bg_brush = unsafe { CreateSolidBrush(colorref_from_rgba(palette.bg)) };

    let orig_edit_proc = unsafe {
        let _ = SendMessageW(
            edit_hwnd,
            WM_SETFONT,
            Some(WPARAM(edit_font.0 as usize)),
            Some(LPARAM(1)),
        );
        let _ = SendMessageW(
            edit_hwnd,
            EM_SETLIMITTEXT,
            Some(WPARAM(MAX_GROUP_NAME_CHARS)),
            Some(LPARAM(0)),
        );
        SetWindowLongPtrW(edit_hwnd, GWLP_WNDPROC, edit_subclass_proc as *const () as isize)
    };

    let ctx = Box::new(PromptCtx {
        hwnd,
        edit_hwnd,
        palette,
        scale,
        w,
        h,
        input_box,
        cancel_btn,
        confirm_btn,
        hover: None,
        edit_font,
        edit_brush,
        bg_brush,
        orig_edit_proc,
        result: None,
        done: false,
    });
    let raw = Box::into_raw(ctx);

    let owner_valid = !owner.0.is_null() && unsafe { IsWindow(Some(owner)).as_bool() };
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize);
        SetWindowLongPtrW(edit_hwnd, GWLP_USERDATA, raw as isize);
        // Win11 硬件圆角（旧系统静默忽略）
        let corner: u32 = 2; // DWMWCP_ROUND
        let _ = windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(
            hwnd,
            windows::Win32::Graphics::Dwm::DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        );
        if owner_valid {
            let _ = EnableWindow(owner, false);
        }
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
        let _ = SetFocus(Some(edit_hwnd));
    }

    unsafe {
        let mut msg = MSG::default();
        loop {
            if (*raw).done {
                break;
            }
            let ret = GetMessageW(&mut msg, None, 0, 0);
            if ret.0 == 0 {
                // 不吞掉应用退出消息：重新投递给外层主消息循环
                PostQuitMessage(msg.wParam.0 as i32);
                break;
            }
            if ret.0 < 0 {
                break;
            }
            let _ = TranslateMessage(&msg);
            let _ = DispatchMessageW(&msg);
        }
    }

    if owner_valid && unsafe { IsWindow(Some(owner)).as_bool() } {
        unsafe {
            let _ = EnableWindow(owner, true);
            let _ = SetForegroundWindow(owner);
        }
    }
    unsafe {
        if IsWindow(Some(edit_hwnd)).as_bool() {
            SetWindowLongPtrW(edit_hwnd, GWLP_USERDATA, 0);
            if orig_edit_proc != 0 {
                SetWindowLongPtrW(edit_hwnd, GWLP_WNDPROC, orig_edit_proc);
            }
        }
        if IsWindow(Some(hwnd)).as_bool() {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(hwnd);
        }
    }
    let mut ctx = unsafe { Box::from_raw(raw) };
    ctx.result.take()
}

fn read_edit_text(edit_hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let len = unsafe { GetWindowTextW(edit_hwnd, &mut buf) } as usize;
    String::from_utf16_lossy(&buf[..len.min(buf.len())])
}

fn confirm_prompt(ctx: &mut PromptCtx) {
    let raw = read_edit_text(ctx.edit_hwnd);
    let cleaned: String = raw.chars().filter(|c| !c.is_control()).collect();
    let trimmed = cleaned.trim();
    if !trimmed.is_empty() {
        ctx.result = Some(normalize_group_name(trimmed));
    }
    close_prompt(ctx);
}

fn close_prompt(ctx: &mut PromptCtx) {
    ctx.done = true;
    unsafe {
        let _ = PostMessageW(Some(ctx.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
    }
}

unsafe extern "system" fn edit_subclass_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    if ptr == 0 {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let ctx = unsafe { &mut *(ptr as *mut PromptCtx) };
    let orig = ctx.orig_edit_proc;
    match msg {
        WM_KEYDOWN => match wparam.0 as u32 {
            0x0D => {
                confirm_prompt(ctx);
                return LRESULT(0);
            }
            0x1B => {
                close_prompt(ctx);
                return LRESULT(0);
            }
            _ => {}
        },
        WM_CHAR if wparam.0 == 0x0D || wparam.0 == 0x1B => {
            // 抑制单行 EDIT 收到 Enter / Esc 时的系统提示音
            return LRESULT(0);
        }
        _ => {}
    }
    if orig != 0 {
        let proc_fn: WNDPROC = unsafe { std::mem::transmute::<isize, WNDPROC>(orig) };
        unsafe { CallWindowProcW(proc_fn, hwnd, msg, wparam, lparam) }
    } else {
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }
}

fn paint_prompt(ctx: &PromptCtx, hdc: HDC) {
    let Some(mut pm) = Pixmap::new(ctx.w as u32, ctx.h as u32) else {
        return;
    };
    let p = ctx.palette;
    let s = ctx.scale;
    let tr = Transform::identity();
    let pad = (18.0 * s).round() as i32;

    // 卡片底 + 1px 外描边
    let bg = [p.bg[0], p.bg[1], p.bg[2], 255];
    for px in pm.data_mut().as_chunks_mut::<4>().0 {
        px.copy_from_slice(&bg);
    }
    rounded_rect(
        &mut pm,
        SelRect {
            x: 0,
            y: 0,
            w: ctx.w,
            h: ctx.h,
        },
        0.0,
        bg,
        Some(p.border),
    );

    // 标题
    let title_spec = FontSpec::ui_medium(14.5 * s);
    dwrite::draw(
        &mut pm,
        FPoint::new(pad as f32, 16.0 * s),
        "新建贴图分组",
        &title_spec,
        p.text,
        tr,
    );

    // 输入框底槽 + 陶土聚焦描边
    rounded_rect(&mut pm, ctx.input_box, 7.0 * s, p.surface, Some(p.focus));

    // 左下轻提示
    let hint_spec = FontSpec::ui(11.0 * s);
    let (_, hh) = dwrite::measure("Enter 确认 · Esc 取消", &hint_spec);
    let hint_y = ctx.confirm_btn.y as f32 + (ctx.confirm_btn.h as f32 - hh) * 0.5;
    dwrite::draw(
        &mut pm,
        FPoint::new(pad as f32, hint_y),
        "Enter 确认 · Esc 取消",
        &hint_spec,
        p.text_dim,
        tr,
    );

    // 取消按钮
    let btn_spec = FontSpec::ui_medium(12.5 * s);
    let cancel_fill = if ctx.hover == Some(PromptHover::Cancel) {
        p.row_hover
    } else {
        p.surface
    };
    rounded_rect(&mut pm, ctx.cancel_btn, 7.0 * s, cancel_fill, Some(p.border));
    let (cw, ch) = dwrite::measure("取消", &btn_spec);
    dwrite::draw(
        &mut pm,
        FPoint::new(
            ctx.cancel_btn.x as f32 + (ctx.cancel_btn.w as f32 - cw) * 0.5,
            ctx.cancel_btn.y as f32 + (ctx.cancel_btn.h as f32 - ch) * 0.5,
        ),
        "取消",
        &btn_spec,
        p.text,
        tr,
    );

    // 确定主按钮
    let confirm_fill = if ctx.hover == Some(PromptHover::Confirm) {
        p.focus
    } else {
        p.accent
    };
    rounded_rect(&mut pm, ctx.confirm_btn, 7.0 * s, confirm_fill, None);
    let (ow, oh) = dwrite::measure("确定", &btn_spec);
    dwrite::draw(
        &mut pm,
        FPoint::new(
            ctx.confirm_btn.x as f32 + (ctx.confirm_btn.w as f32 - ow) * 0.5,
            ctx.confirm_btn.y as f32 + (ctx.confirm_btn.h as f32 - oh) * 0.5,
        ),
        "确定",
        &btn_spec,
        p.on_accent,
        tr,
    );

    let bgra = crate::output::rgba_to_bgra(pm.data());
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: ctx.w,
            biHeight: -ctx.h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        bmiColors: [Default::default()],
    };
    unsafe {
        let _ = StretchDIBits(
            hdc,
            0,
            0,
            ctx.w,
            ctx.h,
            0,
            0,
            ctx.w,
            ctx.h,
            Some(bgra.as_ptr() as *const core::ffi::c_void),
            &bmi,
            DIB_RGB_COLORS,
            SRCCOPY,
        );
    }
}

unsafe extern "system" fn prompt_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    if ptr == 0 {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let ctx = unsafe { &mut *(ptr as *mut PromptCtx) };
    let mouse = |lp: LPARAM| {
        (
            (lp.0 & 0xFFFF) as u16 as i16 as i32,
            ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as i32,
        )
    };
    match msg {
        WM_ERASEBKGND => {
            let hdc = HDC(wparam.0 as *mut _);
            let rc = RECT {
                left: 0,
                top: 0,
                right: ctx.w,
                bottom: ctx.h,
            };
            unsafe {
                let _ = FillRect(hdc, &rc, ctx.bg_brush);
            }
            LRESULT(1)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            paint_prompt(ctx, hdc);
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_CTLCOLOREDIT => {
            let hdc = HDC(wparam.0 as *mut _);
            unsafe {
                SetTextColor(hdc, colorref_from_rgba(ctx.palette.text));
                SetBkColor(hdc, colorref_from_rgba(ctx.palette.surface));
            }
            LRESULT(ctx.edit_brush.0 as isize)
        }
        WM_MOUSEMOVE => {
            let (x, y) = mouse(lparam);
            let next = if in_rect(ctx.confirm_btn, x, y) {
                Some(PromptHover::Confirm)
            } else if in_rect(ctx.cancel_btn, x, y) {
                Some(PromptHover::Cancel)
            } else {
                None
            };
            if next != ctx.hover {
                ctx.hover = next;
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (x, y) = mouse(lparam);
            if in_rect(ctx.confirm_btn, x, y) {
                confirm_prompt(ctx);
            } else if in_rect(ctx.cancel_btn, x, y) {
                close_prompt(ctx);
            } else if in_rect(ctx.input_box, x, y) {
                unsafe {
                    let _ = SetFocus(Some(ctx.edit_hwnd));
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            match wparam.0 as u32 {
                0x0D => confirm_prompt(ctx),
                0x1B => close_prompt(ctx),
                _ => {}
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            close_prompt(ctx);
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{DARK, LIGHT};

    #[test]
    fn normalize_group_name_trims_fallbacks_and_caps_20_chars() {
        assert_eq!(normalize_group_name(""), DEFAULT_GROUP);
        assert_eq!(normalize_group_name("   \r\n\t  "), DEFAULT_GROUP);
        assert_eq!(normalize_group_name("  设计稿 \n"), "设计稿");
        let long = "一二三四五六七八九十甲乙丙丁戊己庚辛壬癸超长截断";
        let norm = normalize_group_name(long);
        assert_eq!(norm.chars().count(), MAX_GROUP_NAME_CHARS);
        assert_eq!(norm, "一二三四五六七八九十甲乙丙丁戊己庚辛壬癸");
    }

    #[test]
    fn summarize_groups_puts_default_first_then_alphabetical_with_counts() {
        let list = summarize_groups([
            ("设计稿", true),
            ("  ", false),
            ("API 文档", true),
            ("设计稿", false),
            (DEFAULT_GROUP, true),
            ("API 文档", true),
        ]);
        assert_eq!(list.len(), 3);
        assert_eq!(
            list[0],
            GroupSummary {
                name: DEFAULT_GROUP.into(),
                total: 2,
                visible: 1,
            }
        );
        assert_eq!(
            list[1],
            GroupSummary {
                name: "API 文档".into(),
                total: 2,
                visible: 2,
            }
        );
        assert_eq!(
            list[2],
            GroupSummary {
                name: "设计稿".into(),
                total: 2,
                visible: 1,
            }
        );
    }

    #[test]
    fn group_summary_visibility_helpers_work() {
        let shown = GroupSummary {
            name: "参考".into(),
            total: 3,
            visible: 2,
        };
        assert!(shown.has_visible());
        assert!(!shown.is_all_hidden());

        let hidden = GroupSummary {
            name: "参考".into(),
            total: 3,
            visible: 0,
        };
        assert!(!hidden.has_visible());
        assert!(hidden.is_all_hidden());
    }

    #[test]
    fn draw_group_pill_renders_only_for_custom_groups_and_avoids_exclude_badge() {
        for palette in [&LIGHT, &DARK] {
            let mut pm = Pixmap::new(300, 120).unwrap();
            pm.fill(tiny_skia::Color::from_rgba8(120, 140, 160, 255));
            let before = pm.data().to_vec();

            // 默认分组不绘制角标
            draw_group_pill_with_palette(&mut pm, DEFAULT_GROUP, 8, (300, 120), false, 1.0, palette);
            assert_eq!(pm.data(), before.as_slice());

            // 自定义分组在左上角绘制标签胶囊
            draw_group_pill_with_palette(&mut pm, "设计稿", 8, (300, 120), false, 1.0, palette);
            assert_ne!(pm.data(), before.as_slice());

            // 同时开启共享隐藏角标时向右避让，不覆盖 (14..36, 14..34) 区域
            let mut pm2 = Pixmap::new(300, 120).unwrap();
            pm2.fill(tiny_skia::Color::from_rgba8(120, 140, 160, 255));
            draw_group_pill_with_palette(&mut pm2, "设计稿", 8, (300, 120), true, 1.0, palette);
            let untouched = pm2.pixel(18, 20).unwrap();
            assert_eq!((untouched.red(), untouched.green(), untouched.blue()), (120, 140, 160));
            let shifted = pm2.pixel(50, 20).unwrap();
            assert_ne!((shifted.red(), shifted.green(), shifted.blue()), (120, 140, 160));
        }
    }
}
