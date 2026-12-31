// SPDX-License-Identifier: GPL-3.0-only
//! 录屏控制条的窗口消息分发。

use super::*;

pub(super) unsafe extern "system" fn bar_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_CLOSE => {
            if let Some(win) = win_from(hwnd)
                && win.phase == Phase::Encoding
            {
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_CAPTURECHANGED => {
            if let Some(win) = win_from(hwnd) {
                win.dragging = false;
                if let Some(trim) = win.trim.as_mut() {
                    trim.dragging = None;
                }
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            crate::record::keystroke::include_typing(false);
            if let Some(win) = win_from(hwnd) {
                win.keystroke.stop();
                win.click_hook.stop();
                if let Some(recorder) = &win.recorder {
                    recorder.cancel();
                }
                win.preview = None;
            }
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_ANIM);
                let _ = KillTimer(Some(hwnd), TIMER_AUTOCLOSE);
                let _ = KillTimer(Some(hwnd), TIMER_COUNTDOWN);
                let _ = KillTimer(Some(hwnd), TIMER_PLAYBACK);
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if let Some(win) = win_from(hwnd) {
                match wparam.0 {
                    TIMER_COUNTDOWN => {
                        if let Phase::Countdown { remaining } = win.phase {
                            if remaining <= 1 {
                                start_recording_now(hwnd, win);
                            } else {
                                win.phase = Phase::Countdown {
                                    remaining: remaining - 1,
                                };
                                redraw(hwnd);
                            }
                        } else {
                            let _ = unsafe { KillTimer(Some(hwnd), TIMER_COUNTDOWN) };
                        }
                    }
                    TIMER_PLAYBACK if win.phase == Phase::Trimming => {
                        let _ = unsafe { KillTimer(Some(hwnd), TIMER_PLAYBACK) };
                        if let Some(trim) = win.trim.as_mut()
                            && trim.playing
                        {
                            let next_delay = trim.advance_playhead();
                            let _ = unsafe { SetTimer(Some(hwnd), TIMER_PLAYBACK, next_delay, None) };
                            redraw(hwnd);
                            redraw_preview(win);
                        }
                    }
                    TIMER_ANIM if win.phase == Phase::Encoding => {
                        win.anim_tick = win.anim_tick.wrapping_add(1);
                        if win.anim_tick.is_multiple_of(3) {
                            win.pulse_tick = win.pulse_tick.wrapping_add(1);
                        }
                        redraw(hwnd);
                    }
                    TIMER_AUTOCLOSE => {
                        let _ = unsafe { KillTimer(Some(hwnd), TIMER_AUTOCLOSE) };
                        let _ = unsafe { DestroyWindow(hwnd) };
                    }
                    _ => {}
                }
            }
            LRESULT(0)
        }
        WM_RECORDER_PROGRESS => {
            if let Some(win) = win_from(hwnd)
                && let Some(recorder) = &win.recorder
                && matches!(win.phase, Phase::Recording | Phase::Paused)
            {
                let progress = recorder.progress();
                win.elapsed_ms = progress.active_ms;
                win.captured_frames = progress.frames;
                win.pulse_tick = win.pulse_tick.wrapping_add(1);
                redraw(hwnd);
            }
            LRESULT(0)
        }
        WM_RECORDER_FINISHED => {
            if let Some(win) = win_from(hwnd) {
                recorder_finished(hwnd, win);
            }
            LRESULT(0)
        }
        WM_ENCODE_DONE => {
            if let Some(win) = win_from(hwnd)
                && let Some(outcome) = win.export_reply.as_ref().and_then(|channel| channel.try_recv().ok())
            {
                win.export_reply = None;
                let _ = unsafe { KillTimer(Some(hwnd), TIMER_ANIM) };
                match outcome.result {
                    Ok(path) => saved(hwnd, win, path, outcome.copy_file),
                    Err(err) => {
                        crate::app::message_box(Some(hwnd), &format!("录屏保存失败：{err}"), MB_OK | MB_ICONERROR);
                        resume_trimming_after_error(hwnd, win, outcome.frames);
                    }
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let (x, y) = client_pos(lparam);
            if let Some(win) = win_from(hwnd) {
                if let Some(btn) = win.bar.hit(win.phase, win.prefs.default_format, x, y) {
                    handle_button(hwnd, win, btn);
                } else if win.phase == Phase::Trimming
                    && let Some(target) = win
                        .trim
                        .as_ref()
                        .and_then(|t| trim::timeline_geom(win.w, win.bar.ui).hit(t, x, y))
                {
                    stop_playback(hwnd, win);
                    if let Some(t) = win.trim.as_mut() {
                        t.dragging = Some(target);
                    }
                    apply_timeline_drag(win, target, x);
                    unsafe {
                        let _ = SetCapture(hwnd);
                    }
                    redraw(hwnd);
                    redraw_preview(win);
                } else {
                    let mut pt = POINT::default();
                    let mut rc = RECT::default();
                    unsafe {
                        if GetCursorPos(&mut pt).is_ok() && GetWindowRect(hwnd, &mut rc).is_ok() {
                            win.dragging = true;
                            win.drag_offset = (pt.x - rc.left, pt.y - rc.top);
                            let _ = SetCapture(hwnd);
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if let Some(win) = win_from(hwnd) {
                let was_tl = win.trim.as_mut().and_then(|t| t.dragging.take()).is_some();
                if win.dragging || was_tl {
                    win.dragging = false;
                    let _ = unsafe { ReleaseCapture() };
                    if was_tl {
                        redraw(hwnd);
                    }
                }
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if let Some(win) = win_from(hwnd) {
                let (x, y) = client_pos(lparam);
                if win.phase == Phase::Trimming
                    && let Some(target) = win.trim.as_ref().and_then(|t| t.dragging)
                {
                    apply_timeline_drag(win, target, x);
                    redraw(hwnd);
                    redraw_preview(win);
                    return LRESULT(0);
                }
                if win.dragging {
                    let mut pt = POINT::default();
                    if unsafe { GetCursorPos(&mut pt) }.is_ok() {
                        let new_ui = Ui::resolve_for_point(win.ui_scale, (pt.x, pt.y));
                        if (new_ui.scale() - win.bar.ui.scale()).abs() >= 0.001 {
                            apply_bar_ui(hwnd, win, new_ui, Some((pt.x, pt.y)));
                        } else {
                            let nx = pt.x - win.drag_offset.0;
                            let ny = pt.y - win.drag_offset.1;
                            win.bar.rect.x = nx;
                            win.bar.rect.y = ny;
                            let _ = unsafe {
                                SetWindowPos(hwnd, None, nx, ny, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE)
                            };
                            if let Some(preview) = win.preview.as_mut() {
                                preview.dock_to_bar(win.bar.rect, virtual_screen());
                            }
                        }
                    }
                    return LRESULT(0);
                }
                let hover = win.bar.hit(win.phase, win.prefs.default_format, x, y);
                let hover_drag = if hover.is_none() && win.phase == Phase::Trimming {
                    win.trim
                        .as_ref()
                        .and_then(|t| trim::timeline_geom(win.w, win.bar.ui).hit(t, x, y))
                } else {
                    None
                };
                if hover != win.hover || hover_drag != win.hover_drag {
                    win.hover = hover;
                    win.hover_drag = hover_drag;
                    redraw(hwnd);
                }
                track_leave(hwnd);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            if let Some(win) = win_from(hwnd) {
                let changed = win.hover.take().is_some() || win.hover_drag.take().is_some();
                if changed {
                    redraw(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            if let Some(win) = win_from(hwnd) {
                let dpi = (wparam.0 & 0xFFFF) as u32;
                let drag_cursor = if win.dragging {
                    let mut pt = POINT::default();
                    unsafe { GetCursorPos(&mut pt) }.ok().map(|()| (pt.x, pt.y))
                } else {
                    None
                };
                let anchor = drag_cursor.unwrap_or_else(|| {
                    if lparam.0 != 0 {
                        let rc = unsafe { &*(lparam.0 as *const RECT) };
                        ((rc.left + rc.right) / 2, (rc.top + rc.bottom) / 2)
                    } else {
                        (win.bar.rect.x + win.bar.rect.w / 2, win.bar.rect.y + win.bar.rect.h / 2)
                    }
                });
                let new_ui = resolve_dpi_ui(win.ui_scale, anchor, Some(dpi));
                apply_bar_ui(hwnd, win, new_ui, drag_cursor);
            }
            LRESULT(0)
        }
        WM_HOTKEY => {
            if wparam.0 as i32 == HK_ESC
                && let Some(win) = win_from(hwnd)
                && matches!(win.phase, Phase::Ready | Phase::Countdown { .. } | Phase::Trimming)
            {
                let _ = unsafe { DestroyWindow(hwnd) };
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
