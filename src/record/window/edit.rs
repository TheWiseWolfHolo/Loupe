// SPDX-License-Identifier: GPL-3.0-only
//! 缓存动画与已保存 MP4 的剪辑界面和导出。

use super::*;
use crate::record::frames::{Clip, FrameSource, FrameStore};

pub(super) fn redraw_preview(win: &mut Win) {
    let (Some(preview), Some(trim)) = (&win.preview, &win.trim) else {
        return;
    };
    if let Some(reader) = &mut win.mp4_trim {
        let info = reader.info();
        let pts = (trim.playhead_ms() as i64 * 10_000).min(info.duration_hns - 1);
        match reader.frame_at(pts) {
            Ok(frame) => preview.render_frame(
                &frame.rgba,
                info.width,
                info.height,
                trim.playhead,
                trim.frame_count,
                PlaybackSpeed::Normal,
            ),
            Err(error) => {
                win.preview = None;
                crate::app::message_box(None, &format!("读取录屏预览失败：{error}"), MB_OK | MB_ICONERROR);
            }
        }
        return;
    }
    let Some(frames) = win.frames.as_mut() else {
        return;
    };
    let total = frames.len();
    let (_, _, w, h) = win.region;
    match frames.frame(trim.playhead) {
        Ok(rgba) => preview.render_frame(rgba, w, h, trim.playhead, total, trim.speed),
        Err(error) => {
            win.preview = None;
            crate::app::message_box(None, &format!("读取录屏预览失败：{error}"), MB_OK | MB_ICONERROR);
        }
    }
}

pub(super) fn enter_trimming(hwnd: HWND, win: &mut Win) {
    let Some(delays) = win.frames.as_ref().filter(|f| !f.is_empty()).map(FrameStore::delays) else {
        let _ = unsafe { DestroyWindow(hwnd) };
        return;
    };

    let mut trim_state = TrimState::from_delays(&delays);
    trim_state.speed = win.prefs.default_speed;
    win.trim = Some(trim_state);
    let (_, _, w, h) = win.region;
    show_trim_window(hwnd, win, (w, h));
}

pub(super) fn open_mp4_trim(hwnd: HWND, win: &mut Win) {
    let Some(path) = win.saved_path.as_deref() else { return };
    let _ = unsafe { KillTimer(Some(hwnd), TIMER_AUTOCLOSE) };
    let reader = match Mp4Trim::open(path) {
        Ok(reader) => reader,
        Err(error) => {
            crate::app::message_box(Some(hwnd), &format!("打开录屏剪辑失败：{error}"), MB_OK | MB_ICONERROR);
            let _ = unsafe { SetTimer(Some(hwnd), TIMER_AUTOCLOSE, 3500, None) };
            return;
        }
    };
    let info = reader.info();
    let duration_ms = (info.duration_hns as u64).div_ceil(10_000);
    // 长文件的时间轴只存预览位置，帧数据按当前位置从文件读取。
    let step_ms = (1000 / info.fps.max(1))
        .max(duration_ms.div_ceil(100_000) as u32)
        .max(1) as u64;
    let delays: Vec<u32> = (0..duration_ms.div_ceil(step_ms))
        .map(|index| (duration_ms - index * step_ms).min(step_ms) as u32)
        .collect();
    win.trim = Some(TrimState::from_delays(&delays));
    win.mp4_trim = Some(reader);
    win.bar.file_trim = true;
    show_trim_window(hwnd, win, (info.width, info.height));
}

fn show_trim_window(hwnd: HWND, win: &mut Win, (rw, rh): (u32, u32)) {
    win.phase = Phase::Trimming;
    win.hover = None;
    win.hover_drag = None;
    update_border_style(win.border_hwnd, None);
    set_esc_hotkey(hwnd, win, true);

    let height = if win.limit_reached {
        TRIM_BAR_H_BASE + 24.0
    } else {
        TRIM_BAR_H_BASE
    };
    resize_bar_window(hwnd, win, TRIM_BAR_W_BASE, height);
    win.preview = PreviewWindow::spawn(
        win.hinstance,
        rw,
        rh,
        win.bar.rect,
        virtual_screen(),
        win.bar.ui,
        win.palette,
    );
    redraw(hwnd);
    redraw_preview(win);
}

pub(super) fn return_to_ready(hwnd: HWND, win: &mut Win) {
    let _ = unsafe { KillTimer(Some(hwnd), TIMER_PLAYBACK) };
    let _ = unsafe { KillTimer(Some(hwnd), TIMER_ANIM) };
    win.keystroke.stop();
    crate::record::keystroke::include_typing(false);
    win.click_hook.stop();
    win.preview = None;
    win.trim = None;
    win.mp4_trim = None;
    win.bar.file_trim = false;
    win.frames = None;
    win.elapsed_ms = 0;
    win.encode_progress.store(0, Ordering::Relaxed);
    win.saved_path = None;
    win.copied_to_clipboard = false;
    win.hover = None;
    win.hover_drag = None;
    win.phase = Phase::Ready;
    win.captured_frames = 0;
    win.limit_reached = false;

    resize_bar_window(hwnd, win, BAR_W_BASE, BAR_READY_H_BASE);
    update_border_style(win.border_hwnd, Some(crate::theme::ACCENT_COLORREF));
    set_esc_hotkey(hwnd, win, true);
    redraw(hwnd);
}

pub(super) fn stop_playback(hwnd: HWND, win: &mut Win) {
    let _ = unsafe { KillTimer(Some(hwnd), TIMER_PLAYBACK) };
    if let Some(trim) = win.trim.as_mut() {
        trim.playing = false;
    }
}

pub(super) fn toggle_playback(hwnd: HWND, win: &mut Win) {
    let Some(trim) = win.trim.as_mut() else {
        return;
    };
    if trim.playing {
        trim.playing = false;
        let _ = unsafe { KillTimer(Some(hwnd), TIMER_PLAYBACK) };
        redraw(hwnd);
        return;
    }
    if trim.end <= trim.start {
        return;
    }
    if trim.playhead >= trim.end {
        trim.playhead = trim.start;
    }
    trim.playing = true;
    let delay = trim.current_preview_delay_ms();
    let _ = unsafe { SetTimer(Some(hwnd), TIMER_PLAYBACK, delay, None) };
    redraw(hwnd);
    redraw_preview(win);
}

/// 导出失败后恢复剪辑界面（保留原 `FrameStore` 与已调好的时间轴区间，不丢录屏数据）。
pub(super) fn resume_trimming_after_error(hwnd: HWND, win: &mut Win, frames: Option<FrameStore>) {
    if let Some(frames) = frames {
        win.frames = Some(frames);
        let (_, _, w, h) = win.region;
        if win.trim.is_none()
            && let Some(delays) = win.frames.as_ref().filter(|f| !f.is_empty()).map(FrameStore::delays)
        {
            let mut trim_state = TrimState::from_delays(&delays);
            trim_state.speed = win.prefs.default_speed;
            win.trim = Some(trim_state);
        }
        show_trim_window(hwnd, win, (w, h));
        return;
    }
    if win.saved_path.is_some() {
        open_mp4_trim(hwnd, win);
        return;
    }
    return_to_ready(hwnd, win);
}

pub(super) fn start_export(hwnd: HWND, win: &mut Win, copy_file: bool) {
    let _ = unsafe { KillTimer(Some(hwnd), TIMER_PLAYBACK) };
    // 先校验输出路径再取出 frames/mp4_trim：目录不可写时不丢弃缓存，留在当前剪辑界面重试。
    let out_path = match default_output_path(win.prefs.default_format) {
        Ok(p) => p,
        Err(e) => {
            crate::app::message_box(Some(hwnd), &e, MB_OK | MB_ICONERROR);
            return;
        }
    };

    win.preview = None;
    set_esc_hotkey(hwnd, win, false);

    let (start, end, speed) = match win.trim.as_ref() {
        Some(t) => (t.start, t.end, t.speed),
        None => (
            0,
            win.frames.as_ref().map_or(0, |f| f.len().saturating_sub(1)),
            PlaybackSpeed::Normal,
        ),
    };
    let trim_file = win.mp4_trim.take().map(|reader| {
        let path = win.saved_path.clone().expect("MP4 剪辑引用已保存文件");
        let range = win.trim.as_ref().expect("MP4 剪辑含时间轴");
        let start = range.start_ms() as i64 * 10_000;
        let end = (range.end_ms() as i64 * 10_000).min(reader.info().duration_hns);
        (path, start, end)
    });
    let clip = match (&trim_file, win.frames.take()) {
        (None, Some(frames)) => {
            let (first, delays) = trim::export_plan(&frames.delays(), start, end, speed, win.prefs.default_format);
            Some(Clip::new(frames, first, delays))
        }
        _ => None,
    };
    if trim_file.is_none() && clip.as_ref().is_none_or(|c| c.is_empty()) {
        let _ = unsafe { DestroyWindow(hwnd) };
        return;
    }

    if let Some(t) = win.trim.as_mut() {
        t.playing = false;
        t.dragging = None;
    }
    win.phase = Phase::Encoding;
    win.encoding_frames = match &clip {
        Some(clip) => clip.len(),
        None => end - start + 1,
    };
    let progress = Arc::new(AtomicU8::new(0));
    win.encode_progress = Arc::clone(&progress);
    win.bar.file_trim = false;
    win.hover = None;
    win.hover_drag = None;
    win.anim_tick = 0;
    win.pulse_tick = 0;
    let (w_base, h_base) = bar::bar_base_size(win.phase, win.limit_reached, win.trim.is_some());
    resize_bar_window(hwnd, win, w_base, h_base);
    let _ = unsafe { SetTimer(Some(hwnd), TIMER_ANIM, ENCODE_POLL_MS, None) };
    redraw(hwnd);

    let format = win.prefs.default_format;
    let (_, _, w, h) = win.region;
    let quality = win.prefs.quality;
    let mp4_fps = win.prefs.fps;
    let hwnd_raw = hwnd.0 as usize;
    let (reply, receiver) = channel();
    win.export_reply = Some(receiver);

    std::thread::spawn(move || {
        let (res, recovered_frames) = if let Some((path, start, end)) = trim_file {
            (
                mp4_trim::export_mp4_with_progress(&path, &out_path, start, end, Some(&progress)),
                None,
            )
        } else if let Some(mut clip) = clip {
            let encode_res = match format {
                RecordFormat::Gif => {
                    encode_gif::encode_gif_with_progress(&mut clip, w, h, &out_path, quality.anim(), Some(&progress))
                }
                RecordFormat::Webp => {
                    encode_webp::encode_webp_with_progress(&mut clip, w, h, &out_path, quality.anim(), Some(&progress))
                }
                RecordFormat::Mp4 => {
                    let delays: Vec<u32> = (0..clip.len()).map(|i| clip.delay_ms(i)).collect();
                    let fps = trim::effective_mp4_fps(&delays, mp4_fps);
                    encode_mp4::encode_mp4_with_progress(
                        &mut clip,
                        w,
                        h,
                        fps,
                        quality.bitrate(w, h, fps),
                        &out_path,
                        Some(&progress),
                    )
                }
            }
            .map(|()| out_path);
            let recovered = encode_res.is_err().then(|| clip.into_source());
            (encode_res, recovered)
        } else {
            (Err("没有可编码的录屏帧".into()), None)
        };

        if reply
            .send(EncodeOutcome {
                result: res,
                copy_file,
                frames: recovered_frames,
            })
            .is_ok()
        {
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd_raw as *mut _)), WM_ENCODE_DONE, WPARAM(0), LPARAM(0));
            }
        }
    });
}

pub(super) fn apply_timeline_drag(win: &mut Win, target: DragTarget, client_x: i32) {
    let geom = trim::timeline_geom(win.w, win.bar.ui);
    let Some(trim) = win.trim.as_mut() else {
        return;
    };
    let idx = geom.x_to_frame(client_x, trim.frame_count);
    match target {
        DragTarget::StartHandle => trim.set_start(idx),
        DragTarget::EndHandle => trim.set_end(idx),
        DragTarget::Playhead => trim.set_playhead(idx),
    }
}
