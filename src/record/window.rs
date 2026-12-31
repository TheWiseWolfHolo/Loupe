// SPDX-License-Identifier: GPL-3.0-only
//! 录屏执行窗口：悬浮控制条 + 按键回显钩子调度 + 录前 3 秒倒计时 +
//! 录后剪辑预览浮窗 + 后台线程编码与 `CF_HDROP` 剪贴板写入。
//! 全部浮窗均设置 `WDA_EXCLUDEFROMCAPTURE`，未录制时零轮询且不常驻键盘钩子。

mod edit;
mod events;
mod recording;

use edit::*;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc::{Receiver, channel};

use tiny_skia::Pixmap;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION, DeleteDC, DeleteObject, HBITMAP, HDC};
use windows::Win32::UI::Input::Ime::{HIMC, ImmAssociateContext};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, RegisterHotKey, ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
    UnregisterHotKey,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use super::audio::AudioGains;
use super::bar::{self, BAR_H_BASE, BAR_READY_H_BASE, BAR_W_BASE, BarLayout, BarState, Button, Phase};
use super::border::{BORDER_AMBER_COLORREF, BORDER_REC_COLORREF, spawn_border, update_border_style};
use super::cursor::ClickHook;
use super::engine::{EngineOpts, EngineOutcome, Recorder, WM_RECORDER_FINISHED, WM_RECORDER_PROGRESS};
use super::frames::FrameStore;
use super::keystroke::KeystrokeHook;
use super::mp4_trim::{self, Mp4Trim};
use super::preview::PreviewWindow;
use super::trim::{self, DragTarget, PlaybackSpeed, TRIM_BAR_H_BASE, TRIM_BAR_W_BASE, TrimState};
use super::{FPS_CHOICES, RecordFormat, RecordPrefs, default_output_path, encode_gif, encode_mp4, encode_webp};
use crate::overlay::geometry::SelRect;
use crate::overlay::ui::Ui;
use crate::settings::UiScale;
use crate::theme::Palette;

const BAR_CLASS: PCWSTR = w!("loupe.record.bar");

/// 编码进度刷新与呼吸点定时器（仅编码阶段激活，空闲 0% CPU）。
const TIMER_ANIM: usize = 2;
/// 编码进度定时器刷新间隔（毫秒）。
const ENCODE_POLL_MS: u32 = 100;
/// 保存完成提示自动关闭定时器（3.5 秒一次性）。
const TIMER_AUTOCLOSE: usize = 3;
/// 录前 3 秒倒计时 1Hz 定时器（仅倒计时阶段激活）。
const TIMER_COUNTDOWN: usize = 4;
/// 剪辑预览播放定时器（仅剪辑播放态激活）。
const TIMER_PLAYBACK: usize = 5;

/// 剪辑文件编码结束，通知控制条读取通道。
const WM_ENCODE_DONE: u32 = WM_APP + 102;
/// 鼠标移出通知（WinUser.h `WM_MOUSELEAVE`）。
const WM_MOUSELEAVE: u32 = 0x02A3;
/// 非录制阶段全局 Esc 取消热键 ID（与 app 101..103、longshot 301..309 错开）。
const HK_ESC: i32 = 401;

struct EncodeOutcome {
    result: Result<PathBuf, String>,
    copy_file: bool,
    /// 编码失败时带回未销毁的帧源，避免丢失用户刚刚录制的全部画面。
    frames: Option<FrameStore>,
}

struct Win {
    hinstance: HINSTANCE,
    region: (i32, i32, u32, u32),
    ui_scale: UiScale,
    border_hwnd: Option<HWND>,
    preview: Option<PreviewWindow>,
    bar: BarLayout,
    palette: &'static Palette,
    phase: Phase,
    prefs: RecordPrefs,
    on_preferences: Box<dyn Fn(RecordPrefs)>,
    keystroke: KeystrokeHook,
    click_hook: ClickHook,
    recorder: Option<Recorder>,
    /// GIF / WebP 录完后待剪辑的帧（磁盘缓存）。
    frames: Option<FrameStore>,
    trim: Option<TrimState>,
    mp4_trim: Option<Mp4Trim>,
    limit_reached: bool,
    export_reply: Option<Receiver<EncodeOutcome>>,
    encode_progress: Arc<AtomicU8>,
    encoding_frames: usize,
    captured_frames: usize,
    elapsed_ms: u64,
    anim_tick: u32,
    pulse_tick: u32,
    hover: Option<Button>,
    hover_drag: Option<DragTarget>,
    dragging: bool,
    drag_offset: (i32, i32),
    esc_hotkey_active: bool,
    saved_path: Option<PathBuf>,
    copied_to_clipboard: bool,
    mem_dc: HDC,
    dib_bmp: HBITMAP,
    dib_bits: *mut u8,
    w: i32,
    h: i32,
}

impl Drop for Win {
    fn drop(&mut self) {
        super::keystroke::include_typing(false);
        self.keystroke.stop();
        self.click_hook.stop();
        self.preview = None;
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

/// 启动录屏会话并阻塞直至取消或保存完成退出（保持既有签名兼容 `app::actions`）。
#[allow(clippy::too_many_arguments)]
pub fn run(
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    hinstance: HINSTANCE,
    palette: &'static Palette,
    ui_scale: crate::settings::UiScale,
    save: crate::settings::SavePrefs,
) {
    run_with_prefs(
        x,
        y,
        w,
        h,
        hinstance,
        palette,
        ui_scale,
        save,
        RecordPrefs::default(),
        |_| {},
    );
}

/// 启动带默认偏好快照的录屏会话。
#[allow(clippy::too_many_arguments)]
pub fn run_with_prefs(
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    hinstance: HINSTANCE,
    palette: &'static Palette,
    ui_scale: crate::settings::UiScale,
    _save: crate::settings::SavePrefs,
    prefs: RecordPrefs,
    on_preferences: impl Fn(RecordPrefs) + 'static,
) {
    let region_center = (x + w as i32 / 2, y + h as i32 / 2);
    let ui = Ui::resolve_for_point(ui_scale, region_center);
    let border_hwnd = spawn_border(x, y, w, h, hinstance, ui);

    unsafe {
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(events::bar_wndproc),
            hInstance: hinstance,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: BAR_CLASS,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let (sx, sy, sw, sh) = virtual_screen();
        let bar = bar::layout(x, y, w, h, sx, sy, sw, sh, ui);
        let (bx, by, bw, bh) = (bar.rect.x, bar.rect.y, bar.rect.w, bar.rect.h);

        let Ok(hwnd) = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            BAR_CLASS,
            w!("Loupe 录屏"),
            WS_POPUP,
            bx,
            by,
            bw,
            bh,
            None,
            None,
            Some(hinstance),
            None,
        ) else {
            if let Some(bhwnd) = border_hwnd {
                let _ = DestroyWindow(bhwnd);
            }
            return;
        };
        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        let _ = ImmAssociateContext(hwnd, HIMC(std::ptr::null_mut()));

        let Ok((mem_dc, dib_bmp, dib_bits)) = crate::overlay::surface::create_dib_surface(bw as u32, bh as u32) else {
            let _ = DestroyWindow(hwnd);
            if let Some(bhwnd) = border_hwnd {
                let _ = DestroyWindow(bhwnd);
            }
            return;
        };

        let esc_ok = RegisterHotKey(Some(hwnd), HK_ESC, HOT_KEY_MODIFIERS(0), 0x1B).is_ok();
        let win = Box::new(Win {
            hinstance,
            region: (x, y, w, h),
            ui_scale,
            border_hwnd,
            preview: None,
            bar,
            palette,
            phase: Phase::Ready,
            prefs,
            on_preferences: Box::new(on_preferences),
            keystroke: KeystrokeHook::default(),
            click_hook: ClickHook::default(),
            recorder: None,
            frames: None,
            trim: None,
            mp4_trim: None,
            limit_reached: false,
            export_reply: None,
            encode_progress: Arc::new(AtomicU8::new(0)),
            encoding_frames: 0,
            captured_frames: 0,
            elapsed_ms: 0,
            anim_tick: 0,
            pulse_tick: 0,
            hover: None,
            hover_drag: None,
            dragging: false,
            drag_offset: (0, 0),
            esc_hotkey_active: esc_ok,
            saved_path: None,
            copied_to_clipboard: false,
            mem_dc,
            dib_bmp,
            dib_bits,
            w: bw,
            h: bh,
        });
        let raw = Box::into_raw(win);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize);
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), bx, by, bw, bh, SWP_SHOWWINDOW);
        redraw(hwnd);

        let mut msg = MSG::default();
        loop {
            let ret = GetMessageW(&mut msg, None, 0, 0);
            if ret.0 <= 0 {
                break;
            }
            let _ = TranslateMessage(&msg);
            let _ = DispatchMessageW(&msg);
        }

        if (*raw).esc_hotkey_active {
            let _ = UnregisterHotKey(Some(hwnd), HK_ESC);
        }
        if let Some(bhwnd) = (*raw).border_hwnd {
            let _ = DestroyWindow(bhwnd);
        }
        let _ = Box::from_raw(raw);
    }
}

fn virtual_screen() -> (i32, i32, i32, i32) {
    unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    }
}

fn win_from(hwnd: HWND) -> Option<&'static mut Win> {
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
        if ptr == 0 { None } else { Some(&mut *(ptr as *mut Win)) }
    }
}

fn client_pos(lparam: LPARAM) -> (i32, i32) {
    (
        (lparam.0 & 0xFFFF) as u16 as i16 as i32,
        ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32,
    )
}

fn track_leave(hwnd: HWND) {
    unsafe {
        let mut tme = TRACKMOUSEEVENT {
            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: hwnd,
            dwHoverTime: 0,
        };
        let _ = TrackMouseEvent(&mut tme);
    }
}

fn set_esc_hotkey(hwnd: HWND, win: &mut Win, enable: bool) {
    if enable && !win.esc_hotkey_active {
        win.esc_hotkey_active = unsafe { RegisterHotKey(Some(hwnd), HK_ESC, HOT_KEY_MODIFIERS(0), 0x1B) }.is_ok();
    } else if !enable && win.esc_hotkey_active {
        let _ = unsafe { UnregisterHotKey(Some(hwnd), HK_ESC) };
        win.esc_hotkey_active = false;
    }
}

fn load_audio_gains() -> AudioGains {
    match crate::settings::Config::load() {
        Ok(cfg) => AudioGains::new(cfg.record_sys_gain, cfg.record_mic_gain),
        Err(_) => AudioGains::default(),
    }
}

/// 纯决策函数：仅在编码成功（`Ok`）、未取消且用户开启「编码后自动退出录屏」时返回 `true`。
/// 编码报错（`Err`）或取消一律返回 `false`，保留窗口避免丢失录屏片段。
pub(crate) fn should_auto_exit_after_encode<T, E>(
    outcome: &Result<T, E>,
    cancelled: bool,
    exit_after_encode: bool,
) -> bool {
    exit_after_encode && !cancelled && outcome.is_ok()
}

fn load_exit_after_encode() -> bool {
    crate::settings::Config::load()
        .map(|cfg| cfg.record_exit_after_encode)
        .unwrap_or(false)
}

fn format_saved_notice(path: &std::path::Path, copied: bool) -> String {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned());
    if copied {
        format!("已保存并复制文件：{name}")
    } else {
        format!("已保存：{name}")
    }
}

fn write_wide_buf<const N: usize>(dst: &mut [u16; N], text: &str) {
    dst.fill(0);
    for (slot, unit) in dst.iter_mut().take(N.saturating_sub(1)).zip(text.encode_utf16()) {
        *slot = unit;
    }
}

fn notify_record_saved(path: &std::path::Path, copied: bool) {
    let Ok(main_hwnd) = (unsafe { FindWindowW(crate::app::WINDOW_CLASS, None) }) else {
        return;
    };
    let body = format_saved_notice(path, copied);
    let mut nid = windows::Win32::UI::Shell::NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<windows::Win32::UI::Shell::NOTIFYICONDATAW>() as u32,
        hWnd: main_hwnd,
        uID: crate::app::ID_TRAY,
        uFlags: windows::Win32::UI::Shell::NIF_INFO,
        dwInfoFlags: windows::Win32::UI::Shell::NIIF_INFO,
        ..Default::default()
    };
    write_wide_buf(&mut nid.szInfoTitle, "录屏已完成");
    write_wide_buf(&mut nid.szInfo, &body);
    unsafe {
        let _ = windows::Win32::UI::Shell::Shell_NotifyIconW(windows::Win32::UI::Shell::NIM_MODIFY, &nid);
    }
}

fn resolve_dpi_ui(mode: UiScale, pt: (i32, i32), wm_dpi: Option<u32>) -> Ui {
    if let Some(factor) = mode.factor() {
        return Ui::from_scale(factor);
    }
    let resolved = Ui::resolve_for_point(mode, pt);
    if let Some(dpi) = wm_dpi
        && dpi > 96
        && (resolved.scale() - 1.0).abs() < 0.001
    {
        return Ui::from_dpi(dpi);
    }
    resolved
}

fn reallocate_bar_surface(win: &mut Win, nw: i32, nh: i32) -> bool {
    if nw == win.w && nh == win.h {
        return true;
    }
    let Ok((mem_dc, dib_bmp, dib_bits)) = crate::overlay::surface::create_dib_surface(nw as u32, nh as u32) else {
        return false;
    };
    unsafe {
        if !win.dib_bmp.0.is_null() {
            let _ = DeleteObject(win.dib_bmp.into());
        }
        if !win.mem_dc.0.is_null() {
            let _ = DeleteDC(win.mem_dc);
        }
    }
    win.mem_dc = mem_dc;
    win.dib_bmp = dib_bmp;
    win.dib_bits = dib_bits;
    win.w = nw;
    win.h = nh;
    true
}

fn resize_bar_window(hwnd: HWND, win: &mut Win, w_base: f32, h_base: f32) {
    let nw = win.bar.ui.px(w_base);
    let nh = win.bar.ui.px(h_base);
    if nw == win.w && nh == win.h {
        return;
    }
    if !reallocate_bar_surface(win, nw, nh) {
        return;
    }
    win.bar.resize_centered(nw, nh, virtual_screen());
    let r = win.bar.rect;
    unsafe {
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), r.x, r.y, r.w, r.h, SWP_NOACTIVATE);
    }
}

/// 跨混合 DPI 显示器或收到 `WM_DPICHANGED` 时动态重算控制条缩放、重建 DIB 并重绘。
fn apply_bar_ui(hwnd: HWND, win: &mut Win, new_ui: Ui, drag_cursor: Option<(i32, i32)>) {
    if (new_ui.scale() - win.bar.ui.scale()).abs() < 0.001 {
        return;
    }
    let (w_base, h_base) = bar::bar_base_size(win.phase, win.limit_reached, win.trim.is_some());
    let (old_w, old_h) = (win.w.max(1), win.h.max(1));
    let nw = new_ui.px(w_base);
    let nh = new_ui.px(h_base);
    if !reallocate_bar_surface(win, nw, nh) {
        return;
    }
    let screen = virtual_screen();
    if let Some((cx, cy)) = drag_cursor {
        win.bar.ui = new_ui;
        let rx = nw as f32 / old_w as f32;
        let ry = nh as f32 / old_h as f32;
        win.drag_offset.0 = ((win.drag_offset.0 as f32) * rx).round() as i32;
        win.drag_offset.1 = ((win.drag_offset.1 as f32) * ry).round() as i32;
        win.bar.rect = SelRect {
            x: cx - win.drag_offset.0,
            y: cy - win.drag_offset.1,
            w: nw,
            h: nh,
        };
    } else {
        win.bar.rescale_to_ui(new_ui, w_base, h_base, screen);
    }
    let r = win.bar.rect;
    unsafe {
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), r.x, r.y, r.w, r.h, SWP_NOACTIVATE);
    }
    let (src_w, src_h) = win
        .mp4_trim
        .as_ref()
        .map(|reader| {
            let info = reader.info();
            (info.width, info.height)
        })
        .unwrap_or((win.region.2, win.region.3));
    if let Some(preview) = win.preview.as_mut() {
        preview.rescale(src_w, src_h, win.bar.rect, screen, new_ui);
    }
    redraw(hwnd);
    redraw_preview(win);
}

fn redraw(hwnd: HWND) {
    let Some(win) = win_from(hwnd) else {
        return;
    };
    let Some(mut pixmap) = Pixmap::new(win.w as u32, win.h as u32) else {
        return;
    };
    let state = BarState {
        phase: win.phase,
        prefs: win.prefs,
        limit_reached: win.limit_reached,
        elapsed_ms: win.elapsed_ms,
        frame_count: if win.phase == Phase::Encoding {
            win.encoding_frames
        } else {
            win.captured_frames
        },
        encode_progress: win.encode_progress.load(Ordering::Relaxed),
        pulse_tick: win.pulse_tick,
        copied_to_clipboard: win.copied_to_clipboard,
        trim: win.trim.as_ref(),
        hover: win.hover,
        hover_drag: win.hover_drag,
    };
    bar::render(&mut pixmap, &win.bar, &state, win.palette);

    let mut bgra = Vec::with_capacity(pixmap.data().len());
    for px in pixmap.data().as_chunks::<4>().0 {
        bgra.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bgra.as_ptr(), win.dib_bits, bgra.len());
        let mut rect = RECT::default();
        let _ = GetWindowRect(hwnd, &mut rect);
        let dst = POINT {
            x: rect.left,
            y: rect.top,
        };
        let size = SIZE { cx: win.w, cy: win.h };
        let src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let _ = UpdateLayeredWindow(
            hwnd,
            None,
            Some(&dst),
            Some(&size),
            Some(win.mem_dc),
            Some(&src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
    }
}

use recording::*;

fn handle_button(hwnd: HWND, win: &mut Win, btn: Button) {
    if crate::app::mouse::debug_enabled() {
        eprintln!("[loupe] 录屏按钮 {btn:?}，当前状态 {:?}", win.phase);
    }
    match btn {
        Button::Format(fmt) if matches!(win.phase, Phase::Ready | Phase::Trimming) => {
            win.prefs.default_format = fmt;
            (win.on_preferences)(win.prefs);
            redraw(hwnd);
        }
        Button::CursorToggle if matches!(win.phase, Phase::Ready | Phase::Recording | Phase::Paused) => {
            win.prefs.cursor_highlight = !win.prefs.cursor_highlight;
            if win.phase == Phase::Recording && win.prefs.cursor_highlight {
                win.click_hook.start();
            } else {
                win.click_hook.stop();
            }
            if let Some(recorder) = &win.recorder {
                recorder.cursor_highlight(win.prefs.cursor_highlight);
            }
            (win.on_preferences)(win.prefs);
            redraw(hwnd);
        }
        Button::KeystrokeToggle if matches!(win.phase, Phase::Ready | Phase::Recording | Phase::Paused) => {
            use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_SHIFT};
            let full = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
            if full && !super::keystroke::typing_enabled() {
                let allowed = unsafe {
                    MessageBoxW(
                        Some(hwnd),
                        w!("本次录制将显示普通字母、数字和标点，可能暴露密码。继续吗？"),
                        w!("Loupe"),
                        MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
                    )
                };
                if allowed != IDYES {
                    return;
                }
                super::keystroke::include_typing(true);
                win.prefs.keystroke_echo = true;
            } else {
                super::keystroke::include_typing(false);
                win.prefs.keystroke_echo = !win.prefs.keystroke_echo;
            }
            if win.phase == Phase::Recording && win.prefs.keystroke_echo {
                win.keystroke.start();
            } else {
                win.keystroke.stop();
            }
            if let Some(recorder) = &win.recorder {
                recorder.keystroke_echo(win.prefs.keystroke_echo);
            }
            (win.on_preferences)(win.prefs);
            redraw(hwnd);
        }
        Button::CountdownToggle | Button::FrameRate | Button::Quality | Button::SystemAudio | Button::Microphone
            if win.phase == Phase::Ready =>
        {
            match btn {
                Button::CountdownToggle => win.prefs.countdown_3s = !win.prefs.countdown_3s,
                Button::FrameRate => {
                    let at = FPS_CHOICES.iter().position(|f| *f == win.prefs.fps).unwrap_or(0);
                    win.prefs.fps = FPS_CHOICES[(at + 1) % FPS_CHOICES.len()];
                }
                Button::Quality => {
                    win.prefs.quality = win.prefs.quality.next();
                }
                Button::SystemAudio => win.prefs.system_audio = !win.prefs.system_audio,
                Button::Microphone => win.prefs.microphone = !win.prefs.microphone,
                _ => unreachable!(),
            }
            (win.on_preferences)(win.prefs);
            redraw(hwnd);
        }
        Button::Start if win.phase == Phase::Ready => begin_start_flow(hwnd, win),
        Button::SkipCountdown if matches!(win.phase, Phase::Countdown { .. }) => start_recording_now(hwnd, win),
        Button::PauseResume if matches!(win.phase, Phase::Recording | Phase::Paused) => toggle_pause(hwnd, win),
        Button::StopSave if matches!(win.phase, Phase::Recording | Phase::Paused) => request_stop(hwnd, win),
        Button::TrimPlayPause if win.phase == Phase::Trimming => toggle_playback(hwnd, win),
        Button::Speed(spd) if win.phase == Phase::Trimming => {
            if let Some(trim) = win.trim.as_mut() {
                trim.speed = spd;
                win.prefs.default_speed = spd;
                (win.on_preferences)(win.prefs);
            }
            redraw(hwnd);
            redraw_preview(win);
        }
        Button::TrimReRecord if win.phase == Phase::Trimming => return_to_ready(hwnd, win),
        Button::TrimCopyFile if win.phase == Phase::Trimming => start_export(hwnd, win, true),
        Button::TrimSave if win.phase == Phase::Trimming => start_export(hwnd, win, false),
        Button::RevealSaved if win.phase == Phase::Saved => {
            if let Some(path) = win.saved_path.as_deref() {
                crate::output::quick::reveal_in_explorer(path);
            }
            let _ = unsafe { DestroyWindow(hwnd) };
        }
        Button::TrimSaved if win.phase == Phase::Saved => open_mp4_trim(hwnd, win),
        Button::CopySavedFile if win.phase == Phase::Saved => {
            if let Some(path) = win.saved_path.as_deref() {
                match trim::copy_file_to_clipboard(path) {
                    Ok(()) => {
                        win.copied_to_clipboard = true;
                        let _ = unsafe { SetTimer(Some(hwnd), TIMER_AUTOCLOSE, 3000, None) };
                        redraw(hwnd);
                    }
                    Err(e) => {
                        crate::app::message_box(Some(hwnd), &format!("复制文件失败：{e}"), MB_OK | MB_ICONERROR);
                    }
                }
            }
        }
        Button::Cancel if win.phase != Phase::Encoding => {
            let _ = unsafe { DestroyWindow(hwnd) };
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn auto_exit_triggers_only_on_success_when_enabled() {
        let ok: Result<&str, &str> = Ok("clip.mp4");
        let err: Result<&str, &str> = Err("encode failed");
        assert!(should_auto_exit_after_encode(&ok, false, true));
        assert!(!should_auto_exit_after_encode(&ok, false, false));
        assert!(!should_auto_exit_after_encode(&err, false, true));
        assert!(!should_auto_exit_after_encode(&err, false, false));
        assert!(!should_auto_exit_after_encode(&ok, true, true));
        assert!(!should_auto_exit_after_encode(&ok, true, false));
    }

    #[test]
    fn saved_notice_distinguishes_copy_and_save_only() {
        let p = Path::new(r"C:\Users\demo\Pictures\Loupe\loupe_rec_20261125_120000.mp4");
        assert_eq!(format_saved_notice(p, false), "已保存：loupe_rec_20261125_120000.mp4");
        assert_eq!(
            format_saved_notice(p, true),
            "已保存并复制文件：loupe_rec_20261125_120000.mp4"
        );
    }
}
