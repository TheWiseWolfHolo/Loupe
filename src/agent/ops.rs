// SPDX-License-Identifier: GPL-3.0-only
//! 本机窗口枚举、抓屏及图片输出。

use std::collections::HashMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, mpsc};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::json;
use tiny_skia::{IntSize, Pixmap};
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetForegroundWindow, GetSystemMetrics, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, IsHungAppWindow, IsIconic, IsWindow, IsWindowVisible, MONITORINFOF_PRIMARY,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};
use windows::core::BOOL;

use super::{AgentError, AgentResult, CaptureTarget, ErrorCode, Rect};

const RETAINED_IMAGES: usize = 50;
const PRINT_TIMEOUT: Duration = Duration::from_secs(2);

pub(crate) struct CapturedImage {
    pub pixmap: Pixmap,
    pub origin: (i32, i32),
    /// `window`：直接取自目标窗口，不含盖在它上面的东西。
    /// `desktop`：从桌面画面裁出，目标被遮挡时会带上前面的窗口。
    pub source: &'static str,
}

pub(crate) const SOURCE_WINDOW: &str = "window";
pub(crate) const SOURCE_DESKTOP: &str = "desktop";

pub(crate) fn capture(target: &CaptureTarget) -> Result<CapturedImage, AgentError> {
    match target {
        CaptureTarget::Monitor(index) => capture_desktop(monitor_rect(*index)?),
        CaptureTarget::Region(rect) => capture_desktop(*rect),
        CaptureTarget::Window(selector) => capture_window(resolve_window(selector)?),
        CaptureTarget::Active => {
            let hwnd = unsafe { GetForegroundWindow() };
            if hwnd.is_invalid() {
                return Err(AgentError::new(ErrorCode::WindowNotFound, "没有前台窗口"));
            }
            capture_window(hwnd)
        }
    }
}

fn capture_desktop(region: Rect) -> Result<CapturedImage, AgentError> {
    let desktop = unsafe {
        Rect {
            x: GetSystemMetrics(SM_XVIRTUALSCREEN),
            y: GetSystemMetrics(SM_YVIRTUALSCREEN),
            w: GetSystemMetrics(SM_CXVIRTUALSCREEN).max(0) as u32,
            h: GetSystemMetrics(SM_CYVIRTUALSCREEN).max(0) as u32,
        }
    };
    let rect = clip_region(region, desktop)
        .ok_or_else(|| AgentError::new(ErrorCode::InvalidArgument, "抓屏区域与虚拟桌面无有效交集"))?;
    let shot = crate::capture::capture_desktop_region(rect.x, rect.y, rect.w, rect.h)
        .map_err(|e| AgentError::new(ErrorCode::CaptureFailed, e))?;
    let mut rgba = shot.rgba;
    // GDI 的桌面 DIB 第四通道不保证有效。桌面截图应为不透明图片。
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel[3] = 255;
    }
    let pixmap = IntSize::from_wh(shot.width, shot.height)
        .and_then(|size| Pixmap::from_vec(rgba, size))
        .ok_or_else(|| AgentError::new(ErrorCode::CaptureFailed, "抓屏返回的像素尺寸无效"))?;
    Ok(CapturedImage {
        pixmap,
        origin: (shot.origin_x, shot.origin_y),
        source: SOURCE_DESKTOP,
    })
}

fn clip_region(region: Rect, desktop: Rect) -> Option<Rect> {
    let intersect = |a: i32, al: u32, b: i32, bl: u32| {
        let start = a.max(b);
        let end = (i64::from(a) + i64::from(al)).min(i64::from(b) + i64::from(bl));
        let length = u32::try_from(end - i64::from(start)).ok()?;
        (length > 0).then_some((start, length))
    };
    let (x, w) = intersect(region.x, region.w, desktop.x, desktop.w)?;
    let (y, h) = intersect(region.y, region.h, desktop.y, desktop.h)?;
    // 下游 DIB 宽高用 i32，旧抓屏实现按 u32 计算四通道缓冲区大小。
    w.checked_mul(h)?.checked_mul(4)?;
    Some(Rect { x, y, w, h })
}

fn monitor_rect(index: u32) -> Result<Rect, AgentError> {
    let mut monitors: Vec<(bool, Rect)> = Vec::new();
    let data = LPARAM((&raw mut monitors) as isize);
    if !unsafe { EnumDisplayMonitors(None, None, Some(collect_monitor), data) }.as_bool() {
        return Err(AgentError::new(ErrorCode::CaptureFailed, "无法枚举显示器"));
    }
    monitors.sort_unstable_by_key(|(primary, rect)| (!primary, rect.x, rect.y));
    monitors.get(index as usize).map(|(_, rect)| *rect).ok_or_else(|| {
        AgentError::new(
            ErrorCode::InvalidArgument,
            format!("显示器 {index} 不存在，共有 {} 台", monitors.len()),
        )
    })
}

unsafe extern "system" fn collect_monitor(monitor: HMONITOR, _dc: HDC, _rect: *mut RECT, data: LPARAM) -> BOOL {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool()
        && let Some(rect) = from_win_rect(info.rcMonitor)
    {
        let monitors = unsafe { &mut *(data.0 as *mut Vec<(bool, Rect)>) };
        monitors.push((info.dwFlags & MONITORINFOF_PRIMARY != 0, rect));
    }
    BOOL(1)
}

fn capture_window(hwnd: HWND) -> Result<CapturedImage, AgentError> {
    if !unsafe { IsHungAppWindow(hwnd) }.as_bool()
        && let Some(image) = try_print_window(hwnd)
    {
        return Ok(image);
    }
    if unsafe { IsIconic(hwnd) }.as_bool()
        || !unsafe { IsWindowVisible(hwnd) }.as_bool()
        || crate::overlay::is_cloaked(hwnd)
    {
        return Err(AgentError::new(
            ErrorCode::CaptureFailed,
            "目标窗口当前未显示，无法从桌面裁取",
        ));
    }
    let rect = window_rect(hwnd).ok_or_else(|| AgentError::new(ErrorCode::CaptureFailed, "无法读取窗口边框"))?;
    capture_desktop(rect)
}

fn try_print_window(hwnd: HWND) -> Option<CapturedImage> {
    // PrintWindow 等待目标进程处理消息。超时后允许裁屏，但同一进程只允许一个在途 PrintWindow。
    static PRINT: Mutex<()> = Mutex::new(());
    let raw = hwnd.0 as usize;
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let Ok(_active) = PRINT.try_lock() else { return };
        let source = HWND(raw as *mut core::ffi::c_void);
        let image = crate::pin::live::capture_window_frame(source)
            .filter(|(pixmap, _)| has_color(pixmap))
            .map(|(pixmap, origin)| CapturedImage {
                pixmap,
                origin,
                source: SOURCE_WINDOW,
            });
        let _ = tx.send(image);
    });
    rx.recv_timeout(PRINT_TIMEOUT).ok().flatten()
}

fn has_color(pixmap: &Pixmap) -> bool {
    pixmap
        .data()
        .as_chunks::<4>()
        .0
        .iter()
        .any(|[r, g, b, _]| *r != 0 || *g != 0 || *b != 0)
}

pub(crate) fn windows() -> AgentResult {
    let foreground = unsafe { GetForegroundWindow() };
    let mut process_names = HashMap::new();
    let mut list = Vec::new();
    for hwnd in top_windows()? {
        let Some(rect) = window_rect(hwnd) else { continue };
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        let process_name = process_names
            .entry(pid)
            .or_insert_with(|| crate::app::game_guard::process_name(pid));
        list.push(json!({
            "handle": format!("{:#x}", hwnd.0 as usize),
            "title": title(hwnd),
            "pid": pid,
            "process_name": process_name,
            "rect": rect,
            "active": hwnd == foreground,
        }));
    }
    Ok(json!({ "windows": list }))
}

pub(super) fn resolve_window(selector: &str) -> Result<HWND, AgentError> {
    let selector = selector.trim();
    if selector.is_empty() {
        return Err(AgentError::new(ErrorCode::InvalidArgument, "窗口句柄或标题不能为空"));
    }
    let handle = if let Some(hex) = selector.strip_prefix("0x").or_else(|| selector.strip_prefix("0X")) {
        Some(usize::from_str_radix(hex, 16))
    } else if selector.bytes().all(|ch| ch.is_ascii_digit()) {
        Some(selector.parse())
    } else {
        None
    };
    if let Some(handle) = handle {
        let raw = handle.map_err(|_| AgentError::new(ErrorCode::InvalidArgument, "窗口句柄格式无效"))?;
        let hwnd = HWND(raw as *mut core::ffi::c_void);
        return if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
            Ok(hwnd)
        } else {
            Err(AgentError::new(ErrorCode::WindowNotFound, "指定窗口句柄不存在"))
        };
    }
    let needle = selector.to_lowercase();
    let mut partial = None;
    let mut multiple = false;
    for hwnd in top_windows()? {
        let title = title(hwnd).to_lowercase();
        if title == needle {
            return Ok(hwnd);
        }
        if title.contains(&needle) {
            multiple |= partial.is_some();
            partial = Some(hwnd);
        }
    }
    if multiple {
        return Err(AgentError::new(
            ErrorCode::InvalidArgument,
            "标题匹配多个窗口，请使用窗口句柄",
        ));
    }
    partial.ok_or_else(|| AgentError::new(ErrorCode::WindowNotFound, "未找到标题匹配的窗口"))
}

fn top_windows() -> Result<Vec<HWND>, AgentError> {
    let mut windows: Vec<HWND> = Vec::new();
    unsafe { EnumWindows(Some(collect_window), LPARAM((&raw mut windows) as isize)) }
        .map_err(|e| AgentError::new(ErrorCode::Internal, format!("无法枚举窗口：{e}")))?;
    Ok(windows)
}

unsafe extern "system" fn collect_window(hwnd: HWND, data: LPARAM) -> BOOL {
    if unsafe { IsWindowVisible(hwnd) }.as_bool() && !crate::overlay::is_cloaked(hwnd) {
        let windows = unsafe { &mut *(data.0 as *mut Vec<HWND>) };
        windows.push(hwnd);
    }
    BOOL(1)
}

fn title(hwnd: HWND) -> String {
    let len = unsafe { GetWindowTextLengthW(hwnd) }.clamp(0, 32_767) as usize;
    let mut buffer = vec![0; len + 1];
    let read = unsafe { GetWindowTextW(hwnd, &mut buffer) }.max(0) as usize;
    String::from_utf16_lossy(&buffer[..read])
}

fn window_rect(hwnd: HWND) -> Option<Rect> {
    if let Some((x, y, w, h)) = crate::overlay::dwm_frame_rect(hwnd) {
        return Some(Rect {
            x,
            y,
            w: w as u32,
            h: h as u32,
        });
    }
    let mut bounds = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut bounds) }.ok()?;
    from_win_rect(bounds)
}

fn from_win_rect(bounds: RECT) -> Option<Rect> {
    let w = bounds.right.checked_sub(bounds.left)?;
    let h = bounds.bottom.checked_sub(bounds.top)?;
    (w > 0 && h > 0).then_some(Rect {
        x: bounds.left,
        y: bounds.top,
        w: w as u32,
        h: h as u32,
    })
}

pub(crate) fn finish_capture(image: CapturedImage, out: Option<&Path>, max_side: Option<u32>) -> AgentResult {
    let pixmap = match max_side.map(|side| shrink(&image.pixmap, side)).transpose()? {
        Some(Some(smaller)) => smaller,
        _ => image.pixmap,
    };
    let bytes = encode_png(&pixmap)?;
    let path = if let Some(path) = out {
        fs::write(path, bytes).map_err(io_error)?;
        path.to_path_buf()
    } else {
        save_temporary(&bytes)?
    };
    Ok(json!({
        "path": path,
        "width": pixmap.width(),
        "height": pixmap.height(),
        "origin": [image.origin.0, image.origin.1],
        "source": image.source,
    }))
}

pub(super) fn embed_png(path: &Path, max_side: u32) -> Result<Vec<u8>, AgentError> {
    let bytes = fs::read(path).map_err(io_error)?;
    let image =
        Pixmap::decode_png(&bytes).map_err(|e| AgentError::new(ErrorCode::Io, format!("读取 PNG 失败：{e}")))?;
    match shrink(&image, max_side)? {
        Some(smaller) => encode_png(&smaller),
        None => Ok(bytes),
    }
}

fn shrink(src: &Pixmap, max_side: u32) -> Result<Option<Pixmap>, AgentError> {
    if max_side == 0 {
        return Err(AgentError::new(ErrorCode::InvalidArgument, "图片长边上限必须大于 0"));
    }
    let w = src.width();
    let h = src.height();
    let long = w.max(h);
    if long <= max_side {
        return Ok(None);
    }
    let scaled = |side: u32| {
        let rounded = u64::from(side) * u64::from(max_side) + u64::from(long / 2);
        ((rounded / u64::from(long)) as u32).max(1)
    };
    let pixmap = crate::pin::resample_pixmap(src, scaled(w), scaled(h))
        .ok_or_else(|| AgentError::new(ErrorCode::CaptureFailed, "无法缩放图片"))?;
    Ok(Some(pixmap))
}

fn encode_png(pixmap: &Pixmap) -> Result<Vec<u8>, AgentError> {
    pixmap
        .encode_png()
        .map_err(|e| AgentError::new(ErrorCode::Io, format!("PNG 编码失败：{e}")))
}

fn save_temporary(bytes: &[u8]) -> Result<PathBuf, AgentError> {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join("loupe").join("agent");
    fs::create_dir_all(&dir).map_err(io_error)?;
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let seq = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let path = dir.join(format!("capture-{time:024}-{:010}-{seq:020}.png", std::process::id()));
    let staged = path.with_extension("tmp");
    if let Err(e) = fs::write(&staged, bytes).and_then(|()| fs::rename(&staged, &path)) {
        let _ = fs::remove_file(&staged);
        return Err(io_error(e));
    }
    if let Err(e) = prune_temporary(&dir) {
        eprintln!("[loupe] 清理 agent 临时图片失败：{e}");
    }
    Ok(path)
}

fn prune_temporary(dir: &Path) -> std::io::Result<()> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "png")
            && path
                .file_stem()
                .and_then(|name| name.to_str())
                .is_some_and(is_capture_name)
            && entry.file_type()?.is_file()
        {
            files.push(path);
        }
    }
    files.sort_unstable_by(|a, b| b.cmp(a));
    for old in files.into_iter().skip(RETAINED_IMAGES) {
        match fs::remove_file(old) {
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    Ok(())
}

fn is_capture_name(name: &str) -> bool {
    let Some(parts) = name.strip_prefix("capture-") else {
        return false;
    };
    let mut parts = parts.split('-');
    [24, 10, 20].into_iter().all(|n| {
        parts
            .next()
            .is_some_and(|field| field.len() == n && field.bytes().all(|byte| byte.is_ascii_digit()))
    }) && parts.next().is_none()
}

fn io_error(error: std::io::Error) -> AgentError {
    AgentError::new(ErrorCode::Io, error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_rect_is_clipped_with_negative_origin_and_huge_input() {
        let desktop = Rect {
            x: -1600,
            y: -400,
            w: 3520,
            h: 1480,
        };
        let incoming = Rect {
            x: -2200,
            y: -300,
            w: u32::MAX,
            h: 400,
        };
        assert_eq!(
            clip_region(incoming, desktop),
            Some(Rect {
                x: -1600,
                y: -300,
                w: 3520,
                h: 400
            })
        );
        assert_eq!(clip_region(Rect { x: 1920, ..incoming }, desktop), None);
        assert_eq!(clip_region(Rect { w: 0, ..desktop }, desktop), None);
    }

    #[test]
    fn resize_preserves_aspect_without_growing_or_collapsing() {
        let image = Pixmap::new(11, 2).unwrap();
        let smaller = shrink(&image, 3).unwrap().unwrap();
        assert_eq!((smaller.width(), smaller.height()), (3, 1));
        assert!(shrink(&image, 20).unwrap().is_none());
        assert_eq!(shrink(&image, 0).unwrap_err().code, ErrorCode::InvalidArgument);
    }

    #[test]
    fn black_frame_test_ignores_alpha() {
        let mut image = Pixmap::new(2, 2).unwrap();
        image.fill(tiny_skia::Color::BLACK);
        assert!(!has_color(&image));
        image.data_mut()[4] = 1;
        assert!(has_color(&image));
    }

    #[test]
    fn temporary_cleanup_recognizes_only_generated_names() {
        assert!(is_capture_name(
            "capture-000000000000000000000012-0000000003-00000000000000000004"
        ));
        assert!(!is_capture_name("capture-20261122-client-copy"));
    }
}
