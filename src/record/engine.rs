// SPDX-License-Identifier: GPL-3.0-only
//! 录屏工作线程，负责抓帧、标注、音频采集和增量写入。

mod sink;
mod timing;

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::windows::io::OwnedHandle;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use tiny_skia::{IntSize, Pixmap};
use windows::Win32::Foundation::{FILETIME, HWND, LPARAM, WPARAM};
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use super::audio::{AudioCapture, AudioGains, QpcClock};
use super::cursor::CursorAnnotator;
use super::encode_mp4::AudioFormat;
use super::frames::FrameStore;
use super::keystroke::KeystrokeAnnotator;
use super::wgc::RecorderCapture;
use super::{FPS_CHOICES, RecordFormat, RecordPrefs};
use sink::Sink;
use timing::{Cadence, FrameTimer, HNS_PER_MS, Timeline};

pub(super) const WM_RECORDER_PROGRESS: u32 = WM_APP + 0x64;
pub(super) const WM_RECORDER_FINISHED: u32 = WM_APP + 0x65;

pub(super) struct EngineOpts {
    pub(super) viewport: (i32, i32, u32, u32),
    pub(super) prefs: RecordPrefs,
    pub(super) mp4_path: Option<PathBuf>,
    pub(super) audio_gains: AudioGains,
}

pub(super) enum EngineOutcome {
    Mp4(PathBuf, bool),
    Interrupted(Box<EngineOutcome>, String),
    Buffered {
        frames: FrameStore,
        /// 缓存所在磁盘快满了，录制被提前收尾。
        limit_reached: bool,
    },
}

#[derive(Clone, Copy, Default)]
pub(super) struct Progress {
    pub(super) active_ms: u64,
    pub(super) frames: usize,
}

enum Control {
    Pause(Result<i64, String>),
    Resume,
    Stop(Result<i64, String>),
    Cancel,
    Cursor(bool),
    Keystroke(bool),
}

type Completion = Result<EngineOutcome, String>;

pub(super) struct Recorder {
    clock: QpcClock,
    tx: mpsc::Sender<Control>,
    control: Arc<OwnedHandle>,
    progress: Arc<Mutex<Progress>>,
    encode_progress: Arc<AtomicU8>,
    done: mpsc::Receiver<Completion>,
    worker: Option<JoinHandle<()>>,
}

impl Recorder {
    pub(super) fn start(opts: EngineOpts, hwnd: HWND) -> Result<Self, String> {
        let (_, _, w, h) = opts.viewport;
        let size = IntSize::from_wh(w, h).ok_or("录屏区域尺寸无效")?;
        let bytes = w.checked_mul(h).and_then(|n| n.checked_mul(4)).ok_or("录屏区域过大")? as usize;
        let _ = bytes;
        if !FPS_CHOICES.contains(&opts.prefs.fps) {
            return Err("帧率必须为 15、24、30 或 60".into());
        }
        let clock = QpcClock::new()?;
        let (tx, commands) = mpsc::channel();
        let (finished, done) = mpsc::sync_channel(1);
        let control = Arc::new(timing::control_event()?);
        let thread_control = Arc::clone(&control);
        let progress = Arc::new(Mutex::new(Progress::default()));
        let thread_progress = Arc::clone(&progress);
        let encode_progress = Arc::new(AtomicU8::new(0));
        let thread_encode_progress = Arc::clone(&encode_progress);
        let target = hwnd.0 as usize;
        let worker = thread::Builder::new()
            .name("loupe-record".into())
            .spawn(move || {
                let target = HWND(target as *mut core::ffi::c_void);
                let elapsed = Instant::now();
                let cpu_before = process_cpu();
                let mut stats = Metrics::default();
                let result = Worker::new(&opts, size).and_then(|worker| {
                    if crate::app::mouse::debug_enabled() {
                        eprintln!("[loupe] 录屏工作线程已初始化");
                    }
                    worker.run(
                        &commands,
                        &thread_control,
                        &thread_progress,
                        &thread_encode_progress,
                        target,
                        &mut stats,
                    )
                });
                stats.log(&opts, &result, elapsed.elapsed().as_secs_f64(), cpu_before);
                let _ = finished.send(result);
                notify(target, WM_RECORDER_FINISHED);
            })
            .map_err(|e| format!("启动录屏工作线程失败：{e}"))?;

        Ok(Self {
            clock,
            tx,
            control,
            progress,
            encode_progress,
            done,
            worker: Some(worker),
        })
    }

    fn send(&self, command: Control) {
        if self.tx.send(command).is_ok()
            && let Err(e) = timing::signal(&self.control)
        {
            eprintln!("[loupe] {e}");
        }
    }

    pub(super) fn pause(&self) {
        self.send(Control::Pause(self.clock.now_hns()));
    }

    pub(super) fn resume(&self) {
        self.send(Control::Resume);
    }

    pub(super) fn stop(&self) {
        self.send(Control::Stop(self.clock.now_hns()));
    }

    pub(super) fn cancel(&self) {
        self.send(Control::Cancel);
    }

    pub(super) fn cursor_highlight(&self, enabled: bool) {
        self.send(Control::Cursor(enabled));
    }

    pub(super) fn keystroke_echo(&self, enabled: bool) {
        self.send(Control::Keystroke(enabled));
    }

    pub(super) fn progress(&self) -> Progress {
        *self.progress.lock().unwrap()
    }

    pub(super) fn encode_progress(&self) -> Arc<AtomicU8> {
        Arc::clone(&self.encode_progress)
    }

    pub(super) fn try_finish(&self) -> Option<Completion> {
        match self.done.try_recv() {
            Ok(completion) => Some(completion),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(Err("录屏工作线程提前退出".into())),
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.cancel();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn notify(hwnd: HWND, message: u32) {
    let _ = unsafe { PostMessageW(Some(hwnd), message, WPARAM(0), LPARAM(0)) };
}

struct Worker {
    clock: QpcClock,
    timer: FrameTimer,
    timeline: Timeline,
    cadence: Cadence,
    capturer: RecorderCapture,
    viewport: (i32, i32, u32, u32),
    size: IntSize,
    audio: Option<AudioCapture>,
    sink: Sink,
    cursor: CursorAnnotator,
    keystroke: KeystrokeAnnotator,
    cursor_highlight: bool,
    keystroke_echo: bool,
    last_capture: Option<i64>,
    last_stamp: Option<i64>,
}

impl Worker {
    fn new(opts: &EngineOpts, size: IntSize) -> Result<Self, String> {
        let clock = QpcClock::new()?;
        let timer = FrameTimer::new()?;
        let capturer = RecorderCapture::new(opts.viewport).map_err(|e| format!("录屏抓帧初始化失败：{e}"))?;
        let audio = if opts.prefs.default_format == RecordFormat::Mp4 {
            AudioCapture::new(opts.prefs.system_audio, opts.prefs.microphone, opts.audio_gains)?
        } else {
            None
        };
        let audio_format = audio.as_ref().map(|capture| AudioFormat {
            sample_rate: capture.sample_rate(),
            channels: 2,
        });
        let sink = Sink::new(opts, audio_format)?;
        Ok(Self {
            clock,
            timer,
            timeline: Timeline::default(),
            cadence: Cadence::new(opts.prefs.fps),
            capturer,
            viewport: opts.viewport,
            size,
            audio,
            sink,
            cursor: CursorAnnotator::new(),
            keystroke: KeystrokeAnnotator::new(),
            cursor_highlight: opts.prefs.cursor_highlight,
            keystroke_echo: opts.prefs.keystroke_echo,
            last_capture: None,
            last_stamp: None,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn run(
        mut self,
        commands: &mpsc::Receiver<Control>,
        control: &OwnedHandle,
        progress: &Mutex<Progress>,
        encode_progress: &AtomicU8,
        hwnd: HWND,
        metrics: &mut Metrics,
    ) -> Completion {
        metrics.capture_backend = self.capturer.backend();
        self.resume()?;
        let mut last_bucket = None;
        loop {
            loop {
                match commands.try_recv() {
                    Ok(Control::Pause(at)) if self.timeline.running() => {
                        self.pause(at?)?;
                        metrics.active = self.timeline.elapsed(0);
                        metrics.dropped += self.cadence.skip_before(metrics.active);
                        update_progress(progress, hwnd, metrics);
                    }
                    Ok(Control::Resume) if !self.timeline.running() => self.resume()?,
                    Ok(Control::Stop(at)) => {
                        if crate::app::mouse::debug_enabled() {
                            eprintln!("[loupe] 录屏工作线程收到停止");
                        }
                        self.pause(at?)?;
                        metrics.active = self.timeline.elapsed(0);
                        metrics.dropped += self.cadence.skip_before(metrics.active);
                        let final_end = self.flush_final_annotations(metrics)?;
                        update_progress(progress, hwnd, metrics);
                        if crate::app::mouse::debug_enabled() {
                            eprintln!("[loupe] 录屏采集结束，开始写入最后一帧");
                        }
                        return self.finish(final_end, false, encode_progress);
                    }
                    Ok(Control::Cancel) | Err(mpsc::TryRecvError::Disconnected) => {
                        metrics.cancelled = true;
                        return Err("录屏已取消".into());
                    }
                    Ok(Control::Cursor(enabled)) => {
                        self.cursor_highlight = enabled;
                        self.cursor.reset();
                    }
                    Ok(Control::Keystroke(enabled)) => {
                        self.keystroke_echo = enabled;
                        self.keystroke.clear();
                    }
                    Ok(_) => {}
                    Err(mpsc::TryRecvError::Empty) => break,
                }
            }

            if !self.timeline.running() {
                self.timer.wait(control, None)?;
                continue;
            }
            let now = self.clock.now_hns()?;
            let active = self.timeline.elapsed(now);
            let wait = self.cadence.next_timestamp() - active;
            if wait > 0 {
                self.timer.wait(control, Some(wait))?;
                continue;
            }
            metrics.dropped += self.cadence.consume(active);
            let stamp = if self.last_stamp.is_none() { 0 } else { active };
            let since_last = self.last_stamp.map_or(self.cadence.interval_hns(), |last| stamp - last);
            let dt_ms = (since_last / HNS_PER_MS).clamp(1, i64::from(u32::MAX)) as u32;
            let rgba = match self.frame(dt_ms) {
                Ok(frame) => frame,
                Err(error) if self.last_stamp.is_some() => {
                    let audio_err = self.pause(now).err();
                    let partial = self
                        .finish(stamp, false, encode_progress)
                        .map_err(|e| format!("{error}。保存已有内容失败。{e}"))?;
                    let reason = match audio_err {
                        Some(ae) => format!("{error}；音频尾段收尾失败：{ae}"),
                        None => error,
                    };
                    return Ok(EngineOutcome::Interrupted(Box::new(partial), reason));
                }
                Err(e) => return Err(e),
            };
            metrics.capture_backend = self.capturer.backend();
            if metrics.capture_backend == "wgc" {
                metrics.wgc_frames += 1;
            }
            self.last_capture = Some(now);
            self.last_stamp = Some(stamp);
            self.sink.push(rgba, stamp)?;
            metrics.frames += 1;
            metrics.active = active;
            let bucket = active / (250 * HNS_PER_MS);
            if last_bucket != Some(bucket) {
                last_bucket = Some(bucket);
                update_progress(progress, hwnd, metrics);
            }
            if self.sink.low_disk() {
                let audio_err = self.pause(now).err();
                metrics.active = self.cadence.next_timestamp();
                let final_end = self.flush_final_annotations(metrics)?;
                update_progress(progress, hwnd, metrics);
                let out = self.finish(final_end, true, encode_progress)?;
                if let Some(ae) = audio_err {
                    return Ok(EngineOutcome::Interrupted(
                        Box::new(out),
                        format!("磁盘空间不足且音频尾段未完整写入：{ae}"),
                    ));
                }
                return Ok(out);
            }
            if let Some(audio) = &mut self.audio {
                // 用本帧采样点，编码阻塞期间到来的暂停或停止不会让音频先越过截止时间。
                let elapsed = self.timeline.segment_elapsed(now);
                audio.pump(elapsed, |pcm, timestamp| self.sink.write_audio(pcm, timestamp))?;
            }
        }
    }

    fn pause(&mut self, at: i64) -> Result<(), String> {
        if !self.timeline.running() {
            return Ok(());
        }
        let elapsed = self.timeline.pause(at.max(self.last_capture.unwrap_or(at)));
        if let Some(audio) = &mut self.audio {
            audio.finish_segment(elapsed, |pcm, timestamp| self.sink.write_audio(pcm, timestamp))?;
        }
        self.last_capture = None;
        Ok(())
    }

    fn resume(&mut self) -> Result<(), String> {
        let now = if let Some(audio) = &mut self.audio {
            audio.begin_segment(&self.clock)?
        } else {
            self.clock.now_hns()?
        };
        self.timeline.resume(now);
        self.cursor.reset();
        self.keystroke.clear();
        Ok(())
    }

    fn frame(&mut self, dt_ms: u32) -> Result<Vec<u8>, String> {
        let rgba = self.capturer.grab().map_err(|e| format!("录屏抓帧失败：{e}"))?;
        if !self.keystroke_echo && !self.cursor_highlight {
            return Ok(rgba);
        }
        let mut frame = Pixmap::from_vec(rgba, self.size).ok_or("录屏抓帧返回的像素数量无效")?;
        if self.keystroke_echo {
            self.keystroke.draw_on_frame(&mut frame, dt_ms);
        }
        if self.cursor_highlight {
            self.cursor.sample_and_draw(&mut frame, self.viewport, dt_ms);
        }
        Ok(frame.take())
    }

    /// 停止录制封装前，先消费在途的键盘与鼠标点击队列并把最终按键叠加层干净冲刷到尾帧。
    fn flush_final_annotations(&mut self, metrics: &mut Metrics) -> Result<i64, String> {
        let pending_keys = if self.keystroke_echo {
            super::keystroke::drain_queue()
        } else {
            Vec::new()
        };
        let pending_clicks = if self.cursor_highlight {
            super::cursor::drain_click_queue()
        } else {
            Vec::new()
        };
        let has_pending_keys = !pending_keys.is_empty();
        let has_pending_clicks = !pending_clicks.is_empty();
        if (has_pending_keys || has_pending_clicks)
            && let Some(last_stamp) = self.last_stamp
            && let Ok(rgba) = self.capturer.grab()
            && let Some(mut frame) = Pixmap::from_vec(rgba, self.size)
        {
            let stamp = metrics.active.max(last_stamp + HNS_PER_MS);
            let dt_ms = ((stamp - last_stamp) / HNS_PER_MS).clamp(1, i64::from(u32::MAX)) as u32;
            if self.keystroke_echo {
                self.keystroke.flush_final_with_events(&mut frame, dt_ms, pending_keys);
            }
            if self.cursor_highlight {
                for ev in pending_clicks {
                    self.cursor.push_click_event(ev);
                }
                self.cursor.flush_and_draw(&mut frame, self.viewport, dt_ms);
            }
            self.sink.push(frame.take(), stamp)?;
            self.last_stamp = Some(stamp);
            metrics.frames += 1;
            metrics.active = stamp + self.cadence.interval_hns();
            self.cursor.reset();
            return Ok(metrics.active);
        }
        self.keystroke.clear();
        self.cursor.reset();
        Ok(metrics.active)
    }

    fn finish(self, active: i64, limit_reached: bool, encode_progress: &AtomicU8) -> Completion {
        if self.last_stamp.is_none() {
            return Err("没有可保存的录屏帧".into());
        }
        encode_progress.store(5, Ordering::Relaxed);
        drop(self.capturer);
        self.sink.finish(active, limit_reached, encode_progress)
    }
}

fn update_progress(progress: &Mutex<Progress>, hwnd: HWND, metrics: &Metrics) {
    *progress.lock().unwrap() = Progress {
        active_ms: (metrics.active / HNS_PER_MS) as u64,
        frames: metrics.frames,
    };
    notify(hwnd, WM_RECORDER_PROGRESS);
}

#[derive(Default)]
struct Metrics {
    frames: usize,
    dropped: u64,
    active: i64,
    cancelled: bool,
    capture_backend: &'static str,
    wgc_frames: usize,
}

impl Metrics {
    fn log(&self, opts: &EngineOpts, result: &Completion, wall_seconds: f64, cpu_before: Option<u64>) {
        let cpu_count = thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
        let cpu_hns = process_cpu()
            .zip(cpu_before)
            .map(|(after, before)| after.saturating_sub(before));
        let cpu_pct = cpu_hns
            .filter(|_| wall_seconds > 0.0)
            .map(|cpu_hns| (cpu_hns as f64 / timing::HNS_PER_SECOND as f64) / wall_seconds / cpu_count as f64 * 100.0);
        let status = match result {
            Ok(EngineOutcome::Mp4(..)) => "saved",
            Ok(EngineOutcome::Interrupted(..)) => "interrupted",
            Ok(EngineOutcome::Buffered { .. }) => "buffered",
            Err(_) if self.cancelled => "cancelled",
            Err(_) => "failed",
        };
        let dropped_pct = self.dropped as f64 / (self.frames as u64 + self.dropped).max(1) as f64 * 100.0;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let (_, _, width, height) = opts.viewport;
        let values = serde_json::json!({
            "unix_time": stamp,
            "status": status,
            "format": opts.prefs.default_format.ext(),
            "width": width,
            "height": height,
            "fps": opts.prefs.fps,
            "capture_backend": self.capture_backend,
            "wgc_frames": self.wgc_frames,
            "system_audio": opts.prefs.default_format == RecordFormat::Mp4 && opts.prefs.system_audio,
            "microphone": opts.prefs.default_format == RecordFormat::Mp4 && opts.prefs.microphone,
            "frames": self.frames,
            "dropped_frames": self.dropped,
            "dropped_percent": dropped_pct,
            "active_ms": self.active / HNS_PER_MS,
            "wall_ms": (wall_seconds * 1000.0).round() as u64,
            "average_process_cpu_percent": cpu_pct,
        });
        let dir = std::env::temp_dir().join("loupe");
        let result = fs::create_dir_all(&dir).and_then(|()| {
            let mut log = OpenOptions::new()
                .create(true)
                .append(true)
                .open(dir.join("loupe-record.log"))?;
            writeln!(log, "{values}")
        });
        if let Err(e) = result {
            eprintln!("[loupe] 无法写入录屏统计：{e}");
        }
    }
}

fn process_cpu() -> Option<u64> {
    let (mut create, mut exit, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    unsafe { GetProcessTimes(GetCurrentProcess(), &mut create, &mut exit, &mut kernel, &mut user) }.ok()?;
    let hns = |time: FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
    Some(hns(kernel) + hns(user))
}

#[cfg(test)]
mod bench_tests {
    use super::super::frames::FrameSource;
    use super::super::{RecordQuality, encode_gif, encode_webp};
    use super::*;

    /// 对真实屏幕录一段，量丢帧、缓存文件和导出体积：
    /// `$env:LOUPE_REC_FPS=60; $env:LOUPE_REC_SECS=20; cargo test -- --ignored benchmark_real_screen_recording --nocapture`
    #[test]
    #[ignore]
    fn benchmark_real_screen_recording() {
        let env = |name: &str, default: u32| std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default);
        let (fps, secs) = (env("LOUPE_REC_FPS", 30), env("LOUPE_REC_SECS", 10));
        let (w, h) = (env("LOUPE_REC_W", 1920), env("LOUPE_REC_H", 1080));
        let prefs = RecordPrefs {
            default_format: RecordFormat::Gif,
            fps,
            cursor_highlight: false,
            keystroke_echo: false,
            ..RecordPrefs::default()
        };
        let recorder = Recorder::start(
            EngineOpts {
                viewport: (0, 0, w, h),
                prefs,
                mp4_path: None,
                audio_gains: AudioGains::default(),
            },
            HWND(std::ptr::null_mut()),
        )
        .expect("启动录屏");
        thread::sleep(std::time::Duration::from_secs(u64::from(secs)));
        let captured = recorder.progress().frames;
        recorder.stop();
        let outcome = loop {
            if let Some(done) = recorder.try_finish() {
                break done.expect("录屏完成");
            }
            thread::sleep(std::time::Duration::from_millis(20));
        };
        let EngineOutcome::Buffered {
            mut frames,
            limit_reached,
        } = outcome
        else {
            panic!("GIF 录制应返回帧缓存");
        };
        let total_ms: u64 = frames.delays().iter().map(|d| u64::from(*d)).sum();
        eprintln!(
            "{w}×{h} 目标 {fps} 帧/秒，录 {secs} 秒：拿到 {} 帧（进度回报 {captured}），实际 {:.1} 帧/秒，总时长 {total_ms} ms，提前停止 {limit_reached}",
            frames.len(),
            frames.len() as f64 * 1000.0 / total_ms.max(1) as f64
        );
        let dir = std::env::temp_dir().join("loupe");
        for quality in [RecordQuality::Quality, RecordQuality::Balanced, RecordQuality::Size] {
            for gif in [true, false] {
                let path = dir.join(if gif { "bench-real.gif" } else { "bench-real.webp" });
                let t = std::time::Instant::now();
                if gif {
                    encode_gif::encode_gif(&mut frames, w, h, &path, quality.anim()).unwrap();
                } else {
                    encode_webp::encode_webp(&mut frames, w, h, &path, quality.anim()).unwrap();
                }
                eprintln!(
                    "{} {}：{:.1} MB，编码 {:.1} 秒",
                    if gif { "gif " } else { "webp" },
                    quality.label(),
                    std::fs::metadata(&path).unwrap().len() as f64 / 1048576.0,
                    t.elapsed().as_secs_f64()
                );
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}
