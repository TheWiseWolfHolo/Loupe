// SPDX-License-Identifier: GPL-3.0-only
use super::*;

pub(super) fn begin_start_flow(hwnd: HWND, win: &mut Win) {
    if win.prefs.countdown_3s {
        resize_bar_window(hwnd, win, BAR_W_BASE, BAR_H_BASE);
        win.phase = Phase::Countdown { remaining: 3 };
        win.hover = None;
        update_border_style(win.border_hwnd, Some(BORDER_AMBER_COLORREF));
        let _ = unsafe { SetTimer(Some(hwnd), TIMER_COUNTDOWN, 1000, None) };
        redraw(hwnd);
    } else {
        start_recording_now(hwnd, win);
    }
}

pub(super) fn start_recording_now(hwnd: HWND, win: &mut Win) {
    let _ = unsafe { KillTimer(Some(hwnd), TIMER_COUNTDOWN) };
    let audio_gains = load_audio_gains();
    let start = || {
        let mp4_path = (win.prefs.default_format == RecordFormat::Mp4)
            .then(|| default_output_path(RecordFormat::Mp4))
            .transpose()?;
        Recorder::start(
            EngineOpts {
                viewport: win.region,
                prefs: win.prefs,
                mp4_path,
                audio_gains,
            },
            hwnd,
        )
    };
    match start() {
        Ok(recorder) => {
            win.encode_progress = recorder.encode_progress();
            win.recorder = Some(recorder);
        }
        Err(error) => {
            crate::app::message_box(Some(hwnd), &format!("录屏启动失败：{error}"), MB_OK | MB_ICONERROR);
            return_to_ready(hwnd, win);
            return;
        }
    }
    set_esc_hotkey(hwnd, win, false);
    win.phase = Phase::Recording;
    win.frames = None;
    win.trim = None;
    win.limit_reached = false;
    win.elapsed_ms = 0;
    win.captured_frames = 0;
    win.anim_tick = 0;
    win.pulse_tick = 0;
    if win.prefs.keystroke_echo {
        win.keystroke.start();
    }
    if win.prefs.cursor_highlight {
        win.click_hook.start();
    }
    win.hover = None;
    resize_bar_window(hwnd, win, BAR_W_BASE, BAR_H_BASE);
    update_border_style(win.border_hwnd, Some(BORDER_REC_COLORREF));
    redraw(hwnd);
}

pub(super) fn toggle_pause(hwnd: HWND, win: &mut Win) {
    let Some(recorder) = &win.recorder else { return };
    match win.phase {
        Phase::Recording => {
            recorder.pause();
            win.keystroke.stop();
            win.click_hook.stop();
            win.phase = Phase::Paused;
            update_border_style(win.border_hwnd, Some(BORDER_AMBER_COLORREF));
        }
        Phase::Paused => {
            if win.prefs.keystroke_echo {
                win.keystroke.start();
            }
            if win.prefs.cursor_highlight {
                win.click_hook.start();
            }
            recorder.resume();
            win.phase = Phase::Recording;
            update_border_style(win.border_hwnd, Some(BORDER_REC_COLORREF));
        }
        _ => return,
    }
    redraw(hwnd);
}

pub(super) fn request_stop(hwnd: HWND, win: &mut Win) {
    if let Some(recorder) = &win.recorder {
        win.phase = Phase::Encoding;
        win.encoding_frames = recorder.progress().frames;
        win.encode_progress = recorder.encode_progress();
        win.anim_tick = 0;
        win.pulse_tick = 0;
        // 先卸钩子阻止新事件，再保留队列让工作线程把停录前的在途按键与点击冲刷到尾帧
        win.keystroke.unhook_preserve_queue();
        win.click_hook.unhook_preserve_queue();
        recorder.stop();
        update_border_style(win.border_hwnd, None);
        let _ = unsafe { SetTimer(Some(hwnd), TIMER_ANIM, ENCODE_POLL_MS, None) };
        redraw(hwnd);
    }
}

pub(super) fn recorder_finished(hwnd: HWND, win: &mut Win) {
    let Some(result) = win.recorder.as_ref().and_then(Recorder::try_finish) else {
        return;
    };
    win.recorder = None;
    crate::record::keystroke::include_typing(false);
    win.keystroke.stop();
    win.click_hook.stop();
    let _ = unsafe { KillTimer(Some(hwnd), TIMER_ANIM) };
    present_recording(hwnd, win, result);
}

pub(super) fn present_recording(hwnd: HWND, win: &mut Win, result: Result<EngineOutcome, String>) {
    match result {
        Ok(EngineOutcome::Interrupted(partial, error)) => {
            crate::app::message_box(
                Some(hwnd),
                &format!("录屏中断，已保留中断前的内容。{error}"),
                MB_OK | MB_ICONWARNING,
            );
            present_recording(hwnd, win, Ok(*partial));
        }
        Ok(EngineOutcome::Mp4(path, low_disk)) => {
            if low_disk {
                crate::app::message_box(
                    Some(hwnd),
                    "保存位置的可用空间不足，已提前结束并保存录屏。",
                    MB_OK | MB_ICONWARNING,
                );
            }
            saved(hwnd, win, path, false);
        }
        Ok(EngineOutcome::Buffered { frames, limit_reached }) => {
            win.frames = Some(frames);
            win.limit_reached = limit_reached;
            enter_trimming(hwnd, win);
        }
        Err(error) => {
            crate::app::message_box(Some(hwnd), &format!("录屏失败：{error}"), MB_OK | MB_ICONERROR);
            return_to_ready(hwnd, win);
        }
    }
}

pub(super) fn saved(hwnd: HWND, win: &mut Win, path: PathBuf, copy_file: bool) {
    let copied = copy_file && trim::copy_file_to_clipboard(&path).is_ok();
    win.trim = None;
    win.copied_to_clipboard = copied;
    win.saved_path = Some(path.clone());
    win.phase = Phase::Saved;
    win.hover = None;
    update_border_style(win.border_hwnd, None);
    if should_auto_exit_after_encode(
        &Ok::<&std::path::Path, &str>(path.as_path()),
        false,
        load_exit_after_encode(),
    ) {
        notify_record_saved(&path, copied);
        let _ = unsafe { DestroyWindow(hwnd) };
        return;
    }
    resize_bar_window(hwnd, win, BAR_W_BASE, BAR_H_BASE);
    redraw(hwnd);
    let _ = unsafe { SetTimer(Some(hwnd), TIMER_AUTOCLOSE, 3500, None) };
}
