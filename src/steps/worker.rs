// SPDX-License-Identifier: GPL-3.0-only
//! 步骤工作线程先查询控件，再按顺序交给独立线程裁切并写入 PNG 和清单。

use std::cell::Cell;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tiny_skia::{IntSize, Pixmap};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::UI::Accessibility::{
    AutomationElementMode_None, CUIAutomation8, IUIAutomation2, TreeScope_Element, UIA_LocalizedControlTypePropertyId,
    UIA_NamePropertyId, UIA_ProcessIdPropertyId,
};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::overlay::geometry::SelRect;

use super::hook::{MouseHook, PendingStep, RawStep, capture_manual, materialize};
use super::{MouseButton, SessionLog, Step};

const INPUT_CAPACITY: usize = 3;
const WRITE_CAPACITY: usize = 1;
const UIA_TIMEOUT: Duration = Duration::from_millis(300);

pub(crate) enum Update {
    Progress { count: usize, dropped: usize },
    Finished(Result<SessionLog, String>),
    Cancelled,
}

#[derive(Clone)]
struct Status {
    count: Arc<AtomicUsize>,
    dropped: Arc<AtomicUsize>,
    updates: mpsc::Sender<Update>,
    owner: usize,
}

impl Status {
    fn publish(&self, update: Update) {
        if self.updates.send(update).is_ok() {
            let owner = HWND(self.owner as *mut _);
            let _ = unsafe { PostMessageW(Some(owner), crate::app::WM_STEPS_WAKE, WPARAM(0), LPARAM(0)) };
        }
    }

    fn progress(&self) {
        self.publish(Update::Progress {
            count: self.count.load(Ordering::Relaxed),
            dropped: self.dropped.load(Ordering::Relaxed),
        });
    }
}

#[derive(Clone)]
pub(super) struct CaptureFeed {
    input: mpsc::SyncSender<PendingStep>,
    status: Status,
}

impl CaptureFeed {
    pub(super) fn submit(&self, step: PendingStep) -> Result<(), String> {
        match self.input.try_send(step) {
            Ok(()) => Ok(()),
            Err(mpsc::TrySendError::Full(_)) => {
                self.note_drop();
                Err("步骤处理队列已满，请稍慢点击".into())
            }
            Err(mpsc::TrySendError::Disconnected(_)) => Err("步骤记录已结束".into()),
        }
    }

    pub(super) fn note_drop(&self) {
        self.status.dropped.fetch_add(1, Ordering::Relaxed);
        self.status.progress();
    }
}

pub(crate) struct CaptureWorker {
    hook: Option<MouseHook>,
    feed: Option<CaptureFeed>,
    cancel_flag: Arc<AtomicBool>,
    updates: mpsc::Receiver<Update>,
    terminal_seen: Cell<bool>,
    worker: Option<JoinHandle<()>>,
}

impl CaptureWorker {
    pub(crate) fn start(owner: HWND) -> Result<Self, String> {
        let directory = SessionDir::create()?;
        let (input, jobs) = mpsc::sync_channel(INPUT_CAPACITY);
        let (tx, updates) = mpsc::channel();
        let status = Status {
            count: Arc::new(AtomicUsize::new(0)),
            dropped: Arc::new(AtomicUsize::new(0)),
            updates: tx,
            owner: owner.0 as usize,
        };
        let feed = CaptureFeed {
            input,
            status: status.clone(),
        };
        let hook = MouseHook::start(feed.clone())?;
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let cancelled = Arc::clone(&cancel_flag);
        let worker = thread::Builder::new()
            .name("loupe-steps".into())
            .spawn(move || run(directory, jobs, &cancelled, &status))
            .map_err(|e| format!("无法启动步骤处理线程：{e}"))?;
        Ok(Self {
            hook: Some(hook),
            feed: Some(feed),
            cancel_flag,
            updates,
            terminal_seen: Cell::new(false),
            worker: Some(worker),
        })
    }

    pub(crate) fn manual_step(&self) -> Result<(), String> {
        let feed = self.feed.as_ref().ok_or("步骤记录已停止")?;
        feed.submit(capture_manual()?)
    }

    pub(crate) fn stop(&mut self) {
        self.hook = None;
        self.feed = None;
    }

    pub(crate) fn finish_before_exit(&mut self) {
        self.stop();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }

    pub(crate) fn cancel(&mut self) {
        self.cancel_flag.store(true, Ordering::Release);
        self.stop();
    }

    pub(crate) fn try_update(&self) -> Option<Update> {
        if self.terminal_seen.get() {
            return None;
        }
        let update = match self.updates.try_recv() {
            Ok(update) => update,
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(mpsc::TryRecvError::Disconnected) => Update::Finished(Err("步骤处理线程提前退出".into())),
        };
        if !matches!(update, Update::Progress { .. }) {
            self.terminal_seen.set(true);
        }
        Some(update)
    }
}

impl Drop for CaptureWorker {
    fn drop(&mut self) {
        self.cancel();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct SessionDir {
    path: PathBuf,
    keep: bool,
}

impl SessionDir {
    fn create() -> Result<Self, String> {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let base = super::sessions_root();
        fs::create_dir_all(&base).map_err(|e| format!("无法创建步骤临时目录：{e}"))?;
        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let seq = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = base.join(format!("{time}-{}-{seq}", std::process::id()));
        fs::create_dir(&path).map_err(|e| format!("无法创建步骤会话目录：{e}"))?;
        Ok(Self { path, keep: false })
    }

    fn remove(&mut self) -> Result<(), String> {
        fs::remove_dir_all(&self.path).map_err(|e| format!("无法清理步骤会话目录 {}：{e}", self.path.display()))?;
        self.keep = true;
        Ok(())
    }
}

impl Drop for SessionDir {
    fn drop(&mut self) {
        if !self.keep {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

fn run(directory: SessionDir, jobs: mpsc::Receiver<PendingStep>, cancelled: &AtomicBool, status: &Status) {
    let (captured_tx, captured_rx) = mpsc::sync_channel::<RawStep>(INPUT_CAPACITY);
    let (prepared, ready) = mpsc::sync_channel(WRITE_CAPACITY);
    thread::scope(|scope| {
        let writer = thread::Builder::new()
            .name("loupe-steps-write".into())
            .spawn_scoped(scope, move || write_session(directory, ready, cancelled, status));
        let writer = match writer {
            Ok(writer) => writer,
            Err(error) => {
                status.publish(Update::Finished(Err(format!("无法启动步骤写入线程：{error}"))));
                return;
            }
        };
        // 独立 UIA 查询阶段：把 300ms 跨进程控件查询与立即抓屏解耦，避免上一拍 UIA 拖慢下一拍抓屏时机。
        let uia_worker = thread::Builder::new()
            .name("loupe-steps-uia-stage".into())
            .spawn_scoped(scope, move || {
                for raw in captured_rx {
                    if cancelled.load(Ordering::Acquire) {
                        break;
                    }
                    let control = if matches!(raw.button, MouseButton::Manual) {
                        ControlInfo::default()
                    } else {
                        ControlQuery::start(raw.point)
                            .and_then(ControlQuery::finish)
                            .unwrap_or_default()
                    };
                    if prepared.send((raw, control)).is_err() {
                        break;
                    }
                }
            });
        let uia_worker = match uia_worker {
            Ok(worker) => worker,
            Err(error) => {
                status.publish(Update::Finished(Err(format!("无法启动步骤控件查询线程：{error}"))));
                return;
            }
        };

        for pending in jobs {
            if cancelled.load(Ordering::Acquire) {
                break;
            }
            let raw = match materialize(pending) {
                Ok(raw) => raw,
                Err(_) => {
                    status.dropped.fetch_add(1, Ordering::Relaxed);
                    status.progress();
                    continue;
                }
            };
            if captured_tx.send(raw).is_err() {
                break;
            }
        }
        drop(captured_tx);
        let _ = uia_worker.join();
        if writer.join().is_err() {
            status.publish(Update::Finished(Err("步骤写入线程提前退出".into())));
        }
    });
}

fn write_session(
    mut directory: SessionDir,
    jobs: mpsc::Receiver<(RawStep, ControlInfo)>,
    cancelled: &AtomicBool,
    status: &Status,
) {
    let result = record(&directory.path, jobs, cancelled, status);
    if cancelled.load(Ordering::Acquire) {
        let update = match directory.remove() {
            Ok(()) => Update::Cancelled,
            Err(error) => Update::Finished(Err(error)),
        };
        status.publish(update);
        return;
    }
    // 写入故障可能发生在第 N 步，已经提交的步骤和原图仍可使用。
    directory.keep = true;
    let result = result.map_err(|e| format!("{e}。已写入的内容保留在 {}", directory.path.display()));
    status.publish(Update::Finished(result));
}

fn record(
    directory: &Path,
    jobs: mpsc::Receiver<(RawStep, ControlInfo)>,
    cancelled: &AtomicBool,
    status: &Status,
) -> Result<SessionLog, String> {
    let mut log = SessionLog {
        directory: directory.to_owned(),
        steps: Vec::new(),
    };
    for (raw, control) in jobs {
        if cancelled.load(Ordering::Acquire) {
            break;
        }
        let number = log.steps.len() + 1;
        log.steps.push(save_step(directory, number, raw, control)?);
        log.checkpoint()?;
        status.count.store(number, Ordering::Relaxed);
        status.progress();
    }
    if log.steps.is_empty() && !cancelled.load(Ordering::Acquire) {
        log.checkpoint()?;
    }
    Ok(log)
}

fn save_step(
    directory: &Path,
    number: usize,
    raw: RawStep,
    (control_name, control_role): ControlInfo,
) -> Result<Step, String> {
    let window = raw.window.as_ref();
    let bounds = raw.capture_rect;
    let pixmap = crop(&raw, bounds)?;
    let path = directory.join(format!("step-{number:04}.png"));
    let png = pixmap
        .encode_png()
        .map_err(|e| format!("编码第 {number} 步截图失败：{e}"))?;
    crate::output::atomic::publish(&path, &png, false).map_err(|e| format!("保存第 {number} 步截图失败：{e}"))?;
    let process_name = window
        .and_then(|window| crate::app::game_guard::process_name(window.pid))
        .unwrap_or_default();
    let title = raw.window.map(|window| window.title).unwrap_or_default();
    let window_title = if !title.is_empty() {
        title
    } else if !process_name.is_empty() {
        process_name.clone()
    } else {
        "桌面".into()
    };
    Ok(Step {
        number,
        timestamp_ms: raw.timestamp_ms,
        button: raw.button,
        point: raw.point,
        window_title,
        process_name,
        control_name,
        control_role,
        image_path: path,
        image_origin: [bounds.x, bounds.y],
    })
}

#[cfg(test)]
fn crop_bounds(monitor: SelRect, window: Option<SelRect>, point: [i32; 2]) -> SelRect {
    let Some(window) = window else { return monitor };
    let x = monitor.x.max(window.x);
    let y = monitor.y.max(window.y);
    let right = (monitor.x + monitor.w).min(window.x + window.w);
    let bottom = (monitor.y + monitor.h).min(window.y + window.h);
    if x <= point[0] && point[0] < right && y <= point[1] && point[1] < bottom {
        SelRect {
            x,
            y,
            w: right - x,
            h: bottom - y,
        }
    } else {
        monitor
    }
}

fn crop(raw: &RawStep, bounds: SelRect) -> Result<Pixmap, String> {
    let mut rgba = Vec::with_capacity(bounds.w as usize * bounds.h as usize * 4);
    let stride = raw.capture_rect.w as usize * 4;
    let width = bounds.w as usize * 4;
    let dx = (bounds.x - raw.capture_rect.x) as usize * 4;
    let dy = (bounds.y - raw.capture_rect.y) as usize;
    for y in dy..dy + bounds.h as usize {
        let start = y * stride + dx;
        for &[r, g, b, _] in raw.rgba[start..start + width].as_chunks::<4>().0 {
            rgba.extend_from_slice(&[r, g, b, 255]);
        }
    }
    IntSize::from_wh(bounds.w as u32, bounds.h as u32)
        .and_then(|size| Pixmap::from_vec(rgba, size))
        .ok_or_else(|| "步骤截图尺寸无效".into())
}

type ControlInfo = (Option<String>, Option<String>);

struct ControlQuery {
    result: mpsc::Receiver<ControlInfo>,
    deadline: Instant,
}

impl ControlQuery {
    fn start(point: [i32; 2]) -> Option<Self> {
        let permit = UiaPermit::take()?;
        let (tx, result) = mpsc::sync_channel(1);
        let deadline = Instant::now() + UIA_TIMEOUT;
        thread::Builder::new()
            .name("loupe-steps-uia".into())
            .spawn(move || {
                let _permit = permit;
                if let Some(control) = lookup_control(point)
                    && Instant::now() <= deadline
                {
                    let _ = tx.send(control);
                }
            })
            .ok()?;
        Some(Self { result, deadline })
    }

    fn finish(self) -> Option<ControlInfo> {
        self.result
            .recv_timeout(self.deadline.saturating_duration_since(Instant::now()))
            .ok()
    }
}

static UIA_ACTIVE: AtomicBool = AtomicBool::new(false);

struct UiaPermit;

impl UiaPermit {
    fn take() -> Option<Self> {
        UIA_ACTIVE
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .ok()?;
        Some(Self)
    }
}

impl Drop for UiaPermit {
    fn drop(&mut self) {
        UIA_ACTIVE.store(false, Ordering::Release);
    }
}

struct Apartment;

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

fn lookup_control([x, y]: [i32; 2]) -> Option<ControlInfo> {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok().ok()?;
        let _apartment = Apartment;
        let engine: IUIAutomation2 = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).ok()?;
        engine.SetConnectionTimeout(100).ok()?;
        engine.SetTransactionTimeout(200).ok()?;
        let cache = engine.CreateCacheRequest().ok()?;
        cache.SetTreeScope(TreeScope_Element).ok()?;
        cache.SetAutomationElementMode(AutomationElementMode_None).ok()?;
        cache.AddProperty(UIA_NamePropertyId).ok()?;
        cache.AddProperty(UIA_LocalizedControlTypePropertyId).ok()?;
        cache.AddProperty(UIA_ProcessIdPropertyId).ok()?;
        let element = engine.ElementFromPointBuildCache(POINT { x, y }, &cache).ok()?;
        if element.CachedProcessId().ok() == Some(std::process::id() as i32) {
            return None;
        }
        let name = element
            .CachedName()
            .ok()
            .map(|text| text.to_string())
            .filter(|text| !text.trim().is_empty());
        let role = element
            .CachedLocalizedControlType()
            .ok()
            .map(|text| text.to_string())
            .filter(|text| !text.trim().is_empty());
        Some((name, role))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crop_keeps_click_when_window_straddles_negative_monitor() {
        let monitor = SelRect {
            x: -1600,
            y: -80,
            w: 1600,
            h: 900,
        };
        let window = SelRect {
            x: -120,
            y: -120,
            w: 640,
            h: 500,
        };
        let clipped = crop_bounds(monitor, Some(window), [-12, 20]);
        assert_eq!((clipped.x, clipped.y, clipped.w, clipped.h), (-120, -80, 120, 460));
        let outside = crop_bounds(monitor, Some(window), [-130, 20]);
        assert_eq!((outside.x, outside.y, outside.w, outside.h), (-1600, -80, 1600, 900));
    }

    #[test]
    fn crop_copies_rgba_without_drawing_any_marker() {
        let raw = RawStep {
            button: MouseButton::Left,
            timestamp_ms: 0,
            point: [-1, 1],
            capture_rect: SelRect {
                x: -2,
                y: 0,
                w: 2,
                h: 2,
            },
            window: None,
            rgba: vec![1, 2, 3, 0, 4, 5, 6, 0, 7, 8, 9, 0, 10, 11, 12, 0],
        };
        let cropped = crop(
            &raw,
            SelRect {
                x: -1,
                y: 1,
                w: 1,
                h: 1,
            },
        )
        .unwrap();
        assert_eq!(cropped.data(), [10, 11, 12, 255]);
    }
}
