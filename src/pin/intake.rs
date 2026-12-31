// SPDX-License-Identifier: GPL-3.0-only
use super::*;

/// 最近一次截图复制进剪贴板时的（剪贴板序号, 选区屏幕坐标）。
static COPIED_FROM: std::sync::Mutex<Option<(u32, i32, i32)>> = std::sync::Mutex::new(None);

/// 截图刚复制进剪贴板后调用，记下它在屏幕上的位置。
pub fn remember_copy_origin(x: i32, y: i32) {
    let seq = unsafe { windows::Win32::System::DataExchange::GetClipboardSequenceNumber() };
    if let Ok(mut slot) = COPIED_FROM.lock() {
        *slot = Some((seq, x, y));
    }
}

/// 剪贴板内容自那次复制后没变过时，返回那张截图的屏幕坐标。
pub(super) fn copied_origin() -> Option<(i32, i32)> {
    let seq = unsafe { windows::Win32::System::DataExchange::GetClipboardSequenceNumber() };
    let (at, x, y) = (*COPIED_FROM.lock().ok()?)?;
    (at == seq).then_some((x, y))
}

/// 同剪贴板序号误连按防抖窗口（毫秒）。
pub(super) const CLIPBOARD_DEBOUNCE_MS: u64 = 350;
/// 同剪贴板序号重复贴图时的级联偏移步长（像素）。
pub(super) const DUPLICATE_CASCADE_STEP: i32 = 28;

/// 从剪贴板贴图的执行结果（供主窗口决定是否显示轻量空提示胶囊）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipboardPinResult {
    Pinned,
    Debounced,
    Empty,
    Failed,
}

#[derive(Clone, Debug)]
pub(super) struct ClipboardPinTracker {
    pub(super) last_seq: u32,
    pub(super) last_time: Instant,
    pub(super) same_seq_count: u32,
    pub(super) last_origin: (i32, i32),
    pub(super) alive_hwnds: Vec<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DuplicateDecision {
    Debounce,
    Normal,
    Cascade { origin: (i32, i32), step: u32 },
}

/// 最近一次通过 `from_clipboard` 成功贴图的剪贴板序号、时刻、计数与落点。
static CLIPBOARD_TRACKER: Mutex<Option<ClipboardPinTracker>> = Mutex::new(None);

/// 纯函数：根据剪贴板序号、间隔与工作区计算重复贴图策略（350ms 防抖 + (+28, +28) 工作区内折返级联）。
pub(super) fn decide_clipboard_pin(
    tracker: Option<&ClipboardPinTracker>,
    seq: u32,
    now: Instant,
    has_alive_pin: bool,
    pin_size: (i32, i32),
    work_area: (i32, i32, i32, i32),
) -> DuplicateDecision {
    let Some(t) = tracker else {
        return DuplicateDecision::Normal;
    };
    if t.last_seq != seq {
        return DuplicateDecision::Normal;
    }
    if now.saturating_duration_since(t.last_time) < Duration::from_millis(CLIPBOARD_DEBOUNCE_MS) {
        return DuplicateDecision::Debounce;
    }
    if !has_alive_pin {
        return DuplicateDecision::Normal;
    }
    let step = t.same_seq_count.saturating_add(1);
    let origin = compute_cascade_origin(t.last_origin, step, pin_size, work_area);
    DuplicateDecision::Cascade { origin, step }
}

/// 在工作区 `work_area = (wx, wy, ww, wh)` 内沿 (+28, +28) 级联，越过右下边界时干净折返到左上错开带。
pub(super) fn compute_cascade_origin(
    last_origin: (i32, i32),
    step: u32,
    pin_size: (i32, i32),
    work_area: (i32, i32, i32, i32),
) -> (i32, i32) {
    const MARGIN: i32 = 8;
    let (wx, wy, ww, wh) = work_area;
    let (pw, ph) = (pin_size.0.max(1), pin_size.1.max(1));
    let min_x = wx + MARGIN;
    let min_y = wy + MARGIN;
    let max_x = (wx + ww - pw - MARGIN).max(min_x);
    let max_y = (wy + wh - ph - MARGIN).max(min_y);

    let nx = last_origin.0 + DUPLICATE_CASCADE_STEP;
    let ny = last_origin.1 + DUPLICATE_CASCADE_STEP;
    if nx <= max_x && ny <= max_y {
        return (nx.clamp(min_x, max_x), ny.clamp(min_y, max_y));
    }
    let span_x = (max_x - min_x + 1).max(1);
    let band_x = ((step as i32) * DUPLICATE_CASCADE_STEP) % span_x;
    ((min_x + band_x).clamp(min_x, max_x), min_y)
}

pub(super) fn cursor_work_area() -> (i32, i32, i32, i32) {
    let mut pt = POINT::default();
    if unsafe { GetCursorPos(&mut pt) }.is_ok() {
        return monitor_work_area_at(pt.x, pt.y);
    }
    monitor_work_area_at(0, 0)
}

pub(super) fn window_origin(hwnd: HWND) -> (i32, i32) {
    let mut r = RECT::default();
    unsafe {
        let _ = GetWindowRect(hwnd, &mut r);
    }
    (r.left, r.top)
}

pub(super) fn is_clipboard_debounced(seq: u32, now: Instant) -> bool {
    let Ok(guard) = CLIPBOARD_TRACKER.lock() else {
        return false;
    };
    guard.as_ref().is_some_and(|t| {
        t.last_seq == seq && now.saturating_duration_since(t.last_time) < Duration::from_millis(CLIPBOARD_DEBOUNCE_MS)
    })
}

pub(super) fn plan_clipboard_origin(seq: u32, now: Instant, pin_size: (i32, i32)) -> Option<(i32, i32)> {
    let live_pins: Vec<usize> = pins().clone();
    let guard = CLIPBOARD_TRACKER.lock().ok()?;
    let tracker = guard.as_ref()?;
    let has_alive = tracker.alive_hwnds.iter().any(|h| live_pins.contains(h));
    let work = cursor_work_area();
    match decide_clipboard_pin(Some(tracker), seq, now, has_alive, pin_size, work) {
        DuplicateDecision::Cascade { origin, .. } => Some(origin),
        DuplicateDecision::Normal | DuplicateDecision::Debounce => None,
    }
}

pub(super) fn record_clipboard_pin(seq: u32, now: Instant, hwnd: HWND, cascaded: bool) {
    let origin = window_origin(hwnd);
    let live_pins: Vec<usize> = pins().clone();
    let Ok(mut guard) = CLIPBOARD_TRACKER.lock() else {
        return;
    };
    let h_raw = hwnd.0 as usize;
    match guard.as_mut() {
        Some(t) if t.last_seq == seq => {
            t.alive_hwnds.retain(|h| live_pins.contains(h));
            if !t.alive_hwnds.contains(&h_raw) {
                t.alive_hwnds.push(h_raw);
            }
            t.last_time = now;
            t.last_origin = origin;
            t.same_seq_count = if cascaded {
                t.same_seq_count.saturating_add(1)
            } else {
                0
            };
        }
        _ => {
            *guard = Some(ClipboardPinTracker {
                last_seq: seq,
                last_time: now,
                same_seq_count: 0,
                last_origin: origin,
                alive_hwnds: vec![h_raw],
            });
        }
    }
}

pub(super) fn pin_window_size_for(w: u32, h: u32, show_border: bool) -> (i32, i32) {
    let pad = border::safe_pad_for_size(w, h, show_border, border::min_interactive_frame_px());
    let work = cursor_work_area();
    let fit = scroll::compute_initial_viewport_fit(w + pad * 2, h + pad * 2, work.2, work.3);
    (fit.scaled_w as i32, fit.viewport_h as i32)
}

/// 批量贴图文件路径单次上限。
pub(super) const MAX_BATCH_PIN_PATHS: usize = 5;

/// 为任意本地文件或文件夹创建交互式贴图卡片（`at_win_pos` 非空时用于同序号级联定位）。
pub(super) fn create_file_card(
    path: &Path,
    hinstance: HINSTANCE,
    place: PinPosition,
    at_win_pos: Option<(i32, i32)>,
    show_border: bool,
) -> Result<HWND, String> {
    if !path.exists() {
        return Err("文件或文件夹不存在".into());
    }
    if pins().len() >= MAX_PINS {
        message_box(
            None,
            &format!("贴图数量已达上限（{MAX_PINS} 张）。\n请关闭部分贴图后再试。"),
            MB_OK | MB_ICONERROR,
        );
        return Err("数量上限".into());
    }
    let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForSystem() };
    let k = if dpi == 0 {
        1.0
    } else {
        (dpi as f32 / 96.0).clamp(1.0, 3.0)
    };
    let pm = file_card::render_file_card(path, theme_palette(), k).ok_or_else(|| "文件卡片渲染失败".to_string())?;
    let win_size = pin_window_size_for(pm.width(), pm.height(), show_border);
    let (px, py) = at_win_pos.unwrap_or_else(|| place::resolve(place, None, win_size, pins().len() as i32));
    let hwnd = window::spawn_file_card(pm, path.to_path_buf(), hinstance, px, py, show_border)?;
    register_hwnd(hwnd);
    Ok(hwnd)
}

/// 批量贴图本地文件或文件夹路径（最多 5 项，自动级联错开）：
/// - 支持的图片与动图文件走 `create_from_file_at`（解码失败时降级为文件卡片）；
/// - 任意其他存在的文件（PDF / DOCX / ZIP / 代码等）或文件夹贴为交互式文件/文件夹卡片。
pub fn pin_paths(paths: &[PathBuf], hinstance: HINSTANCE, place: PinPosition, show_border: bool) -> usize {
    let mut seen = std::collections::HashSet::new();
    let mut batch: Vec<&PathBuf> = Vec::with_capacity(MAX_BATCH_PIN_PATHS);
    for p in paths {
        if !p.exists() {
            continue;
        }
        let key = p.to_string_lossy().to_ascii_lowercase();
        if seen.insert(key) {
            batch.push(p);
            if batch.len() >= MAX_BATCH_PIN_PATHS {
                break;
            }
        }
    }
    let mut pinned = 0usize;
    for path in batch {
        if pins().len() >= MAX_PINS {
            if pinned == 0 {
                message_box(
                    None,
                    &format!("贴图数量已达上限（{MAX_PINS} 张）。\n请关闭部分贴图后再试。"),
                    MB_OK | MB_ICONERROR,
                );
            }
            break;
        }
        let ok = if path.is_file() && clipboard::is_supported_image_path(path) {
            match create_from_file_at(path, hinstance, place, None, show_border) {
                Ok(_) => true,
                Err(ref e) if e == "数量上限" => break,
                Err(_) => create_file_card(path, hinstance, place, None, show_border).is_ok(),
            }
        } else {
            create_file_card(path, hinstance, place, None, show_border).is_ok()
        };
        if ok {
            pinned += 1;
        }
    }
    pinned
}

/// 全局贴图热键（如 `Ctrl+2` / `Ctrl+R`）→ 依次尝试剪贴板位图、复制的文件/文件夹（CF_HDROP）、色值色卡、便签文本贴图。
/// 内置 350ms 同序号连按防抖、同序号存活贴图 (+28, +28) 级联错开、空/1x1/全透明/不可见内容拦截。
pub fn from_clipboard(hinstance: HINSTANCE, place: PinPosition, show_border: bool) -> ClipboardPinResult {
    let seq = unsafe { windows::Win32::System::DataExchange::GetClipboardSequenceNumber() };
    let now = Instant::now();
    if is_clipboard_debounced(seq, now) {
        return ClipboardPinResult::Debounced;
    }

    if crate::output::clipboard::private_content() {
        return private_clipboard_pin(hinstance, place, show_border);
    }
    match clipboard::read_image() {
        Ok(pm) => {
            let eff_border = border::default_border_for_pixmap(&pm, show_border);
            let win_size = pin_window_size_for(pm.width(), pm.height(), eff_border);
            let cascade = plan_clipboard_origin(seq, now, win_size);
            let res = match cascade {
                Some(origin) => create_at_window_pos(pm, hinstance, origin, eff_border),
                None => create(pm, hinstance, place, copied_origin(), eff_border),
            };
            return match res {
                Ok(hwnd) => {
                    record_clipboard_pin(seq, now, hwnd, cascade.is_some());
                    ClipboardPinResult::Pinned
                }
                Err(_) => ClipboardPinResult::Failed,
            };
        }
        Err(clipboard::ReadError::NoImage) => {}
        Err(clipboard::ReadError::Failed(e)) => {
            message_box(None, &e, MB_OK | MB_ICONERROR);
            return ClipboardPinResult::Failed;
        }
    }

    let hdrop_paths = clipboard::read_hdrop_paths();
    if !hdrop_paths.is_empty() {
        if hdrop_paths.len() == 1 {
            let path = &hdrop_paths[0];
            if path.is_file()
                && clipboard::is_supported_image_path(path)
                && let Ok(loaded) = anim::load_image_from_path(path)
            {
                match loaded {
                    anim::LoadedImage::Static(pm) if clipboard::is_valid_pin_pixmap(&pm) => {
                        let eff_border = border::default_border_for_pixmap(&pm, show_border);
                        let win_size = pin_window_size_for(pm.width(), pm.height(), eff_border);
                        let cascade = plan_clipboard_origin(seq, now, win_size);
                        let res = match cascade {
                            Some(origin) => create_at_window_pos(pm, hinstance, origin, eff_border),
                            None => create(pm, hinstance, place, None, eff_border),
                        };
                        return match res {
                            Ok(hwnd) => {
                                record_clipboard_pin(seq, now, hwnd, cascade.is_some());
                                ClipboardPinResult::Pinned
                            }
                            Err(_) => ClipboardPinResult::Failed,
                        };
                    }
                    anim::LoadedImage::Animated(pin_anim) => {
                        if let Some((fw, fh)) = pin_anim
                            .frames
                            .first()
                            .map(|f| (f.raw_premul.width(), f.raw_premul.height()))
                        {
                            let win_size = pin_window_size_for(fw, fh, show_border);
                            let cascade = plan_clipboard_origin(seq, now, win_size);
                            let (px, py) =
                                cascade.unwrap_or_else(|| place::resolve(place, None, win_size, pins().len() as i32));
                            if pins().len() < MAX_PINS
                                && let Ok(hwnd) = window::spawn_animated(pin_anim, hinstance, px, py, show_border)
                            {
                                register_hwnd(hwnd);
                                record_clipboard_pin(seq, now, hwnd, cascade.is_some());
                                return ClipboardPinResult::Pinned;
                            }
                            return ClipboardPinResult::Failed;
                        }
                    }
                    _ => {}
                }
            }
            let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForSystem() };
            let k = if dpi == 0 {
                1.0
            } else {
                (dpi as f32 / 96.0).clamp(1.0, 3.0)
            };
            let card_w = (file_card::CARD_W * k).round() as u32;
            let card_h = (file_card::CARD_H * k).round() as u32;
            let win_size = pin_window_size_for(card_w, card_h, show_border);
            let cascade = plan_clipboard_origin(seq, now, win_size);
            return match create_file_card(path, hinstance, place, cascade, show_border) {
                Ok(hwnd) => {
                    record_clipboard_pin(seq, now, hwnd, cascade.is_some());
                    ClipboardPinResult::Pinned
                }
                Err(_) => ClipboardPinResult::Failed,
            };
        }
        let pinned = pin_paths(&hdrop_paths, hinstance, place, show_border);
        if pinned > 0 {
            if let Some(last_raw) = pins().last().copied() {
                record_clipboard_pin(seq, now, HWND(last_raw as *mut _), false);
            }
            return ClipboardPinResult::Pinned;
        }
        return ClipboardPinResult::Failed;
    }

    if let Some(txt) = clipboard::read_text() {
        let palette = theme_palette();
        if let Some(rgb) = card::parse_color_literal(&txt) {
            if let Some(pm) = card::render_color_card(rgb, palette) {
                let win_size = pin_window_size_for(pm.width(), pm.height(), show_border);
                let cascade = plan_clipboard_origin(seq, now, win_size);
                let res = match cascade {
                    Some(origin) => create_at_window_pos(pm, hinstance, origin, show_border),
                    None => create(pm, hinstance, place, None, show_border),
                };
                return match res {
                    Ok(hwnd) => {
                        record_clipboard_pin(seq, now, hwnd, cascade.is_some());
                        ClipboardPinResult::Pinned
                    }
                    Err(_) => ClipboardPinResult::Failed,
                };
            }
        } else if let Some(text_card) = card::TextCard::new(&txt, palette) {
            let k = unsafe { windows::Win32::UI::HiDpi::GetDpiForSystem() } as f32 / 96.0;
            if let Some(pm) = text_card.render(k) {
                let win_size = pin_window_size_for(pm.width(), pm.height(), show_border);
                let cascade = plan_clipboard_origin(seq, now, win_size);
                let res = match cascade {
                    Some(origin) => create_at_window_pos(pm, hinstance, origin, show_border),
                    None => create(pm, hinstance, place, None, show_border),
                };
                return match res {
                    Ok(hwnd) => {
                        if let Some(win) = unsafe { dib::pin_from(hwnd) } {
                            win.text = Some((text_card, k));
                            win.start_quiet_ocr();
                        }
                        window::focus_pin(hwnd);
                        record_clipboard_pin(seq, now, hwnd, cascade.is_some());
                        ClipboardPinResult::Pinned
                    }
                    Err(_) => ClipboardPinResult::Failed,
                };
            }
        }
    }

    ClipboardPinResult::Empty
}

/// 把一段文字贴到屏幕：颜色字面量贴成色卡，其余贴成可选字的文字卡（弹出后立即获取前台键盘焦点）。
pub fn pin_text(txt: &str, hinstance: HINSTANCE, place: PinPosition, show_border: bool) {
    let palette = theme_palette();
    if let Some(rgb) = card::parse_color_literal(txt) {
        if let Some(pm) = card::render_color_card(rgb, palette)
            && let Ok(hwnd) = create(pm, hinstance, place, None, show_border)
        {
            window::focus_pin(hwnd);
        }
    } else if let Some(text_card) = card::TextCard::new(txt, palette) {
        // 按系统缩放排字，和其他界面文字一样大
        let k = unsafe { windows::Win32::UI::HiDpi::GetDpiForSystem() } as f32 / 96.0;
        if let Some(pm) = text_card.render(k)
            && let Ok(hwnd) = create(pm, hinstance, place, None, show_border)
        {
            if let Some(win) = unsafe { dib::pin_from(hwnd) } {
                win.text = Some((text_card, k));
                // 创建时已对卡片位图发起识别，换成排版给出的精确文字
                win.start_quiet_ocr();
            }
            window::focus_pin(hwnd);
        }
    }
}

fn private_clipboard_pin(hinstance: HINSTANCE, place: PinPosition, border: bool) -> ClipboardPinResult {
    let mut card = None;
    let pm = match clipboard::read_image() {
        Ok(pm) => pm,
        Err(clipboard::ReadError::NoImage) => {
            let Some(text) = clipboard::read_text() else {
                return ClipboardPinResult::Empty;
            };
            let Some(text) = card::TextCard::new(&text, theme_palette()) else {
                return ClipboardPinResult::Empty;
            };
            let k = unsafe { windows::Win32::UI::HiDpi::GetDpiForSystem() } as f32 / 96.0;
            let Some(pm) = text.render(k) else {
                return ClipboardPinResult::Failed;
            };
            card = Some((text, k));
            pm
        }
        Err(clipboard::ReadError::Failed(e)) => {
            message_box(None, &e, MB_OK | MB_ICONERROR);
            return ClipboardPinResult::Failed;
        }
    };
    match create_document(
        pm,
        Vec::new(),
        hinstance,
        place,
        copied_origin(),
        border,
        Recognition::Quiet,
        true,
    ) {
        Ok(hwnd) => {
            if card.is_some()
                && let Some(win) = unsafe { dib::pin_from(hwnd) }
            {
                win.text = card;
                win.start_quiet_ocr();
            }
            ClipboardPinResult::Pinned
        }
        Err(e) => {
            message_box(None, &e, MB_OK | MB_ICONERROR);
            ClipboardPinResult::Failed
        }
    }
}
