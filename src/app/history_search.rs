// SPDX-License-Identifier: GPL-3.0-only
//! 截图历史全文搜索浮窗（Claude Editorial 自绘分层窗口）。
//!
//! 特点：
//! - 单实例、光标所在显示器居中、支持混合 DPI `WM_DPICHANGED` 重排与浅/深色主题实时跟随；
//! - 零待机占用：关闭时不常驻任何后台线程；打开时仅异步解码缩略图，绝不自动在后台跑 OCR；
//! - 顶部即时搜索栏（支持中文 IME 组合、粘贴、清除与实时命中计数）+ 按需 `"补齐 OCR 索引"` 按钮；
//! - 键盘优先：`Up`/`Down`/`PageUp`/`PageDown` 选择、`Enter` 贴图、`Ctrl+C` 复制图像、
//!   `Ctrl+Shift+C` 复制 OCR 文本、`Shift+Del` 删除（支持 `Ctrl+Z` 撤销）、`Esc` 先清搜索词再关窗。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use rapidocr_core::OcrCancellationToken;
use tiny_skia::{FillRule, LineCap, Paint, PathBuilder, Pixmap, PixmapPaint, Rect, Stroke, Transform};
use windows::Win32::Foundation::{COLORREF, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION, DeleteDC, DeleteObject, GetDC, GetMonitorInfoW, HBITMAP, HDC,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, MonitorFromRect, MonitorFromWindow, ReleaseDC,
};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::Ime::{
    CANDIDATEFORM, CFS_CANDIDATEPOS, CFS_POINT, COMPOSITIONFORM, GCS_COMPSTR, GCS_RESULTSTR, ImmGetCompositionStringW,
    ImmGetContext, ImmGetVirtualKey, ImmReleaseContext, ImmSetCandidateWindow, ImmSetCompositionWindow,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use crate::editor::Point as FPoint;
use crate::output::history::{self, HistoryEntry};
use crate::overlay::geometry::{SelRect, in_rect};
use crate::overlay::shape::{paint_of, rounded_rect};
use crate::overlay::surface::{convert_rgba_to_bgra, create_dib_surface};
use crate::overlay::ui::Ui;
use crate::render::icon::{self, Icon};
use crate::render::text as dwrite;
use crate::settings::{Config, PinPosition, ThemeSetting, UiScale};
use crate::theme::chrome::{self, ShadowStyle};
use crate::theme::{self, Palette};

const WINDOW_CLASS: PCWSTR = w!("loupe.history_search");

const CARD_W: i32 = 680;
const CARD_H: i32 = 520;
const SHADOW_PAD: i32 = 10;
const CORNER: f32 = 12.0;

const PAD_X: i32 = 18;
const HEADER_H: i32 = 36;
const SEARCH_Y: i32 = 42;
const SEARCH_H: i32 = 38;
const LIST_TOP: i32 = 94;
const FOOTER_H: i32 = 40;

const ITEM_H: i32 = 88;
const ITEM_GAP: i32 = 8;
const ITEM_PAD_V: i32 = 4;
const THUMB_W: i32 = 112;
const THUMB_H: i32 = 68;

const WM_HISTORY_REFRESH: u32 = WM_APP + 0x41;
const WM_HISTORY_THUMB_READY: u32 = WM_APP + 0x42;
const WM_HISTORY_INDEX_UPDATE: u32 = WM_APP + 0x43;
const WM_HISTORY_TOAST: u32 = WM_APP + 0x44;
const WM_HISTORY_CLEARED: u32 = WM_APP + 0x45;

const TIMER_TOAST: usize = 0x7E01;
const TOAST_MS: u32 = 2_000;
const TOAST_UNDO_MS: u32 = 4_500;
const INDEX_BATCH_SIZE: usize = 5;
const UNDO_STACK_CAP: usize = 10;

/// 当前单实例窗口句柄（0 表示未打开）。
static ACTIVE_HWND: AtomicUsize = AtomicUsize::new(0);
/// 跨线程复制图像等异步动作发回的轻提示。
static ASYNC_TOAST: Mutex<Option<(String, bool)>> = Mutex::new(None);

/// 卡片内可点击快捷操作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CardAction {
    Pin,
    CopyImage,
    CopyText,
    Delete,
}

impl CardAction {
    const ALL: [CardAction; 4] = [
        CardAction::Pin,
        CardAction::CopyImage,
        CardAction::CopyText,
        CardAction::Delete,
    ];

    const fn label(self) -> &'static str {
        match self {
            CardAction::Pin => "贴图",
            CardAction::CopyImage => "复制图",
            CardAction::CopyText => "复制文字",
            CardAction::Delete => "删除",
        }
    }
}

/// 鼠标悬停目标。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HoverTarget {
    CloseWin,
    ClearQuery,
    OcrButton,
    Row(usize),
    RowAction(usize, CardAction),
    Scrollbar,
}

/// 底部轻提示状态。
#[derive(Clone, Debug, PartialEq, Eq)]
struct Toast {
    text: String,
    is_error: bool,
}

/// 键盘焦点所在区域（避免输入框编辑时误删历史截图）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum FocusArea {
    #[default]
    SearchInput,
    List,
}

/// 已删除历史条目的短时内存快照（窗口关闭或清空历史时自动释放，支持 `Ctrl+Z` 撤销）。
struct DeletedSnapshot {
    entry: HistoryEntry,
    png_bytes: Vec<u8>,
    thumb: Option<Pixmap>,
}

/// 顶部搜索输入框状态（支持字符编辑、选区、粘贴与 IME 组合串预览）。
#[derive(Clone, Debug, Default)]
struct SearchInput {
    chars: Vec<char>,
    caret: usize,
    anchor: Option<usize>,
    ime_comp: String,
    pending_high_surrogate: Option<u16>,
}

impl SearchInput {
    fn text(&self) -> String {
        self.chars.iter().collect()
    }

    fn is_empty(&self) -> bool {
        self.chars.is_empty() && self.ime_comp.is_empty()
    }

    fn selection(&self) -> Option<(usize, usize)> {
        let a = self.anchor?;
        (a != self.caret).then(|| (a.min(self.caret), a.max(self.caret)))
    }

    fn has_selection(&self) -> bool {
        self.selection().is_some()
    }

    fn selected_text(&self) -> Option<String> {
        self.selection().map(|(a, b)| self.chars[a..b].iter().collect())
    }

    fn delete_selection(&mut self) -> bool {
        let Some((a, b)) = self.selection() else {
            return false;
        };
        self.chars.drain(a..b);
        self.caret = a;
        self.anchor = None;
        true
    }

    fn insert_str(&mut self, s: &str) {
        self.delete_selection();
        let cleaned: Vec<char> = s
            .chars()
            .map(|c| if matches!(c, '\r' | '\n' | '\t') { ' ' } else { c })
            .filter(|c| !c.is_control())
            .collect();
        if cleaned.is_empty() {
            return;
        }
        let pos = self.caret.min(self.chars.len());
        self.chars.splice(pos..pos, cleaned.iter().copied());
        self.caret = pos + cleaned.len();
        self.anchor = None;
    }

    fn insert_utf16_unit(&mut self, unit: u16) -> bool {
        if (0xD800..=0xDBFF).contains(&unit) {
            self.pending_high_surrogate = Some(unit);
            return false;
        }
        if (0xDC00..=0xDFFF).contains(&unit) {
            if let Some(high) = self.pending_high_surrogate.take() {
                let code = 0x10000 + (((high as u32 - 0xD800) << 10) | (unit as u32 - 0xDC00));
                if let Some(ch) = char::from_u32(code) {
                    self.insert_char(ch);
                    return true;
                }
            }
            return false;
        }
        self.pending_high_surrogate = None;
        if let Some(ch) = char::from_u32(unit as u32)
            && !ch.is_control()
        {
            self.insert_char(ch);
            return true;
        }
        false
    }

    fn insert_char(&mut self, ch: char) {
        if ch.is_control() {
            return;
        }
        self.delete_selection();
        let pos = self.caret.min(self.chars.len());
        self.chars.insert(pos, ch);
        self.caret = pos + 1;
        self.anchor = None;
    }

    fn backspace(&mut self) -> bool {
        if self.delete_selection() {
            return true;
        }
        if self.caret > 0 && self.caret <= self.chars.len() {
            self.caret -= 1;
            self.chars.remove(self.caret);
            return true;
        }
        false
    }

    fn delete_forward(&mut self) -> bool {
        if self.delete_selection() {
            return true;
        }
        if self.caret < self.chars.len() {
            self.chars.remove(self.caret);
            return true;
        }
        false
    }

    fn delete_word_forward(&mut self) -> bool {
        if self.delete_selection() {
            return true;
        }
        let len = self.chars.len();
        if self.caret >= len {
            return false;
        }
        let mut end = self.caret;
        while end < len && self.chars[end].is_whitespace() {
            end += 1;
        }
        while end < len && !self.chars[end].is_whitespace() {
            end += 1;
        }
        if end == self.caret {
            return false;
        }
        self.chars.drain(self.caret..end);
        true
    }

    fn delete_word_backward(&mut self) -> bool {
        if self.delete_selection() {
            return true;
        }
        if self.caret == 0 {
            return false;
        }
        let mut start = self.caret;
        while start > 0 && self.chars[start - 1].is_whitespace() {
            start -= 1;
        }
        while start > 0 && !self.chars[start - 1].is_whitespace() {
            start -= 1;
        }
        if start == self.caret {
            return false;
        }
        self.chars.drain(start..self.caret);
        self.caret = start;
        true
    }

    fn clear(&mut self) -> bool {
        let had = !self.chars.is_empty() || !self.ime_comp.is_empty();
        self.chars.clear();
        self.caret = 0;
        self.anchor = None;
        self.ime_comp.clear();
        self.pending_high_surrogate = None;
        had
    }

    fn select_all(&mut self) {
        if !self.chars.is_empty() {
            self.anchor = Some(0);
            self.caret = self.chars.len();
        }
    }

    fn before_move(&mut self, shift: bool) {
        if shift {
            if self.anchor.is_none() {
                self.anchor = Some(self.caret);
            }
        } else {
            self.anchor = None;
        }
    }

    fn move_left(&mut self, shift: bool) {
        if !shift && let Some((a, _)) = self.selection() {
            self.caret = a;
            self.anchor = None;
            return;
        }
        self.before_move(shift);
        self.caret = self.caret.saturating_sub(1);
    }

    fn move_right(&mut self, shift: bool) {
        if !shift && let Some((_, b)) = self.selection() {
            self.caret = b;
            self.anchor = None;
            return;
        }
        self.before_move(shift);
        self.caret = (self.caret + 1).min(self.chars.len());
    }

    fn move_home(&mut self, shift: bool) {
        self.before_move(shift);
        self.caret = 0;
    }

    fn move_end(&mut self, shift: bool) {
        self.before_move(shift);
        self.caret = self.chars.len();
    }
}

/// 后台按需 OCR 索引进度共享状态。
struct IndexJobState {
    done: usize,
    total: usize,
    with_text: usize,
    no_text: usize,
    failed: usize,
    pending_ui: Vec<(String, String)>,
    finished: bool,
    cancelled: bool,
    error: Option<String>,
}

/// 后台按需 OCR 索引任务句柄（Drop 时自动协作取消）。
struct IndexHandle {
    cancel: Arc<AtomicBool>,
    ocr_cancel: OcrCancellationToken,
    state: Arc<Mutex<IndexJobState>>,
}

impl IndexHandle {
    fn cancel_now(&self) {
        self.cancel.store(true, Ordering::Release);
        self.ocr_cancel.cancel();
    }

    fn progress(&self) -> (usize, usize) {
        self.state.lock().map(|s| (s.done, s.total)).unwrap_or((0, 0))
    }
}

impl Drop for IndexHandle {
    fn drop(&mut self) {
        self.cancel_now();
    }
}

/// 后台缩略图解码句柄（窗口关闭或 DPI 变化时自动取消）。
struct ThumbLoader {
    cancel: Arc<AtomicBool>,
    ready: Arc<Mutex<Vec<(String, Pixmap)>>>,
}

impl Drop for ThumbLoader {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

/// 窗口完整布局（纯计算结果，供绘制、命中检测与单测共用）。
#[derive(Clone, Debug)]
struct WindowLayout {
    w: i32,
    h: i32,
    card: SelRect,
    drag_strip: SelRect,
    close_btn: SelRect,
    search_box: SelRect,
    search_text_x: i32,
    search_text_max_x: i32,
    clear_btn: Option<SelRect>,
    count_pill: SelRect,
    ocr_btn: SelRect,
    divider_y: i32,
    list_rect: SelRect,
    scrollbar_track: SelRect,
    card_x_in_list: i32,
    card_w_in_list: i32,
    item_h: i32,
    item_gap: i32,
    item_pad_v: i32,
    thumb_w: i32,
    thumb_h: i32,
    footer_rect: SelRect,
}

/// 用于纯渲染与状态管理的视图快照/核心状态。
struct SearchView {
    entries: Vec<HistoryEntry>,
    filtered: Vec<usize>,
    selected: usize,
    scroll_y: i32,
    input: SearchInput,
    focus: FocusArea,
    hover: Option<HoverTarget>,
    thumbs: HashMap<String, Pixmap>,
    toast: Option<Toast>,
    indexing_progress: Option<(usize, usize)>,
    now_ms: u64,
}

impl SearchView {
    fn new(entries: Vec<HistoryEntry>, now_ms: u64) -> Self {
        let mut view = Self {
            entries,
            filtered: Vec::new(),
            selected: 0,
            scroll_y: 0,
            input: SearchInput::default(),
            focus: FocusArea::SearchInput,
            hover: None,
            thumbs: HashMap::new(),
            toast: None,
            indexing_progress: None,
            now_ms,
        };
        view.refilter(None);
        view
    }

    fn unindexed_count(&self) -> usize {
        self.entries.iter().filter(|e| !e.is_ocr_indexed()).count()
    }

    fn apply_in_memory_ocr_updates(&mut self, updates: &[(String, String)]) -> bool {
        if updates.is_empty() {
            return false;
        }
        let keep = self.selected_entry().map(|e| e.filename.clone());
        let mut changed = false;
        for (filename, text) in updates {
            if let Some(entry) = self.entries.iter_mut().find(|e| e.filename == *filename) {
                entry.ocr_text = text.clone();
                entry.ocr_indexed = true;
                changed = true;
            }
        }
        if changed {
            self.refilter(keep.as_deref());
        }
        changed
    }

    fn clear_all(&mut self) {
        self.entries.clear();
        self.filtered.clear();
        self.thumbs.clear();
        self.selected = 0;
        self.scroll_y = 0;
        self.hover = None;
        self.indexing_progress = None;
    }

    fn remove_entry_in_memory(&mut self, filename: &str, fallback_row: usize) {
        self.entries.retain(|e| e.filename != filename);
        self.refilter(None);
        if !self.filtered.is_empty() {
            self.selected = fallback_row.min(self.filtered.len() - 1);
        } else {
            self.selected = 0;
            self.scroll_y = 0;
        }
    }

    fn restore_entry_in_memory(&mut self, entry: HistoryEntry, thumb: Option<Pixmap>) {
        let filename = entry.filename.clone();
        self.entries.retain(|e| e.filename != filename);
        self.entries.push(entry);
        self.entries
            .sort_unstable_by(|a, b| b.unix_ms.cmp(&a.unix_ms).then_with(|| b.filename.cmp(&a.filename)));
        if let Some(pm) = thumb {
            self.thumbs.insert(filename.clone(), pm);
        }
        self.refilter(Some(&filename));
    }

    fn ocr_button_label(&self) -> String {
        if let Some((done, total)) = self.indexing_progress {
            format!("索引中 {done}/{total}")
        } else {
            let missing = self.unindexed_count();
            if missing == 0 {
                "已全部索引".to_string()
            } else {
                format!("补齐 OCR 索引 ({missing})")
            }
        }
    }

    fn count_badge_label(&self) -> String {
        format!("{} / {}", self.filtered.len(), self.entries.len())
    }

    fn selected_entry(&self) -> Option<&HistoryEntry> {
        let idx = *self.filtered.get(self.selected)?;
        self.entries.get(idx)
    }

    fn refilter(&mut self, keep_filename: Option<&str>) {
        let query = self.input.text();
        self.filtered = history::search_entries(&self.entries, &query);
        if let Some(name) = keep_filename
            && let Some(pos) = self.filtered.iter().position(|&i| self.entries[i].filename == name)
        {
            self.selected = pos;
        } else if self.filtered.is_empty() {
            self.selected = 0;
        } else {
            self.selected = self.selected.min(self.filtered.len() - 1);
        }
    }

    fn content_height(&self, layout: &WindowLayout) -> i32 {
        let n = self.filtered.len() as i32;
        if n == 0 {
            return 0;
        }
        layout.item_pad_v * 2 + n * layout.item_h + (n - 1) * layout.item_gap
    }

    fn max_scroll(&self, layout: &WindowLayout) -> i32 {
        (self.content_height(layout) - layout.list_rect.h).max(0)
    }

    fn clamp_scroll(&mut self, layout: &WindowLayout) {
        self.scroll_y = self.scroll_y.clamp(0, self.max_scroll(layout));
    }

    fn ensure_selected_visible(&mut self, layout: &WindowLayout) {
        if self.filtered.is_empty() {
            self.scroll_y = 0;
            return;
        }
        let stride = layout.item_h + layout.item_gap;
        let top = layout.item_pad_v + self.selected as i32 * stride;
        let bottom = top + layout.item_h + layout.item_pad_v;
        if top < self.scroll_y {
            self.scroll_y = (top - layout.item_pad_v).max(0);
        } else if bottom > self.scroll_y + layout.list_rect.h {
            self.scroll_y = (bottom - layout.list_rect.h).max(0);
        }
        self.clamp_scroll(layout);
    }

    fn move_selection(&mut self, delta: isize, layout: &WindowLayout) {
        if self.filtered.is_empty() {
            self.selected = 0;
            self.scroll_y = 0;
            return;
        }
        let max_idx = (self.filtered.len() - 1) as isize;
        let next = (self.selected as isize + delta).clamp(0, max_idx) as usize;
        self.selected = next;
        self.ensure_selected_visible(layout);
    }

    fn page_step(&self, layout: &WindowLayout) -> isize {
        let stride = (layout.item_h + layout.item_gap).max(1);
        (layout.list_rect.h / stride).max(1) as isize
    }
}

/// 窗口运行时完整上下文。
struct SearchCtx {
    hwnd: HWND,
    hinstance: HINSTANCE,
    theme_setting: ThemeSetting,
    ui_scale: UiScale,
    palette: &'static Palette,
    scale: f32,
    view: SearchView,
    undo_deleted: Vec<DeletedSnapshot>,
    index_job: Option<IndexHandle>,
    thumb_loader: Option<ThumbLoader>,
    tracking_leave: bool,
    dragging_scrollbar: bool,
    scrollbar_drag_offset: i32,
    mem_dc: HDC,
    dib_bmp: HBITMAP,
    dib_bits: *mut u8,
    dib_size: (i32, i32),
}

impl Drop for SearchCtx {
    fn drop(&mut self) {
        self.index_job = None;
        self.thumb_loader = None;
        unsafe {
            if !self.dib_bmp.0.is_null() {
                let _ = DeleteObject(self.dib_bmp.into());
            }
            if !self.mem_dc.0.is_null() {
                let _ = DeleteDC(self.mem_dc);
            }
        }
    }
}

/// 打开或激活单实例「截图历史搜索」浮窗（主线程非阻塞）。
pub fn open(owner: HWND, hinstance: HINSTANCE) {
    let existing = ACTIVE_HWND.load(Ordering::Acquire);
    if existing != 0 {
        let hwnd = HWND(existing as *mut core::ffi::c_void);
        if unsafe { IsWindow(Some(hwnd)).as_bool() } {
            unsafe {
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                }
                let _ = SetForegroundWindow(hwnd);
                let _ = SetFocus(Some(hwnd));
                let _ = PostMessageW(Some(hwnd), WM_HISTORY_REFRESH, WPARAM(0), LPARAM(0));
            }
            return;
        }
        ACTIVE_HWND.store(0, Ordering::Release);
    }

    let cfg = Config::load().unwrap_or_default();
    let palette = theme::palette(theme::resolve(cfg.theme));
    let scale = resolve_initial_scale(cfg.ui_scale);
    let entries = history::list_entries();
    let view = SearchView::new(entries, history::now_unix_ms());
    let layout = compute_layout(
        scale,
        &view.ocr_button_label(),
        &view.count_badge_label(),
        !view.input.is_empty(),
    );

    let work = cursor_work_area();
    let (wx, wy) = center_in_work_area(work, layout.w, layout.h);

    let Ok(hwnd) = create_window(owner, hinstance, wx, wy, layout.w, layout.h) else {
        return;
    };
    let Ok((mem_dc, dib_bmp, dib_bits)) = create_dib_surface(layout.w as u32, layout.h as u32) else {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        return;
    };

    let mut ctx = Box::new(SearchCtx {
        hwnd,
        hinstance,
        theme_setting: cfg.theme,
        ui_scale: cfg.ui_scale,
        palette,
        scale,
        view,
        undo_deleted: Vec::new(),
        index_job: None,
        thumb_loader: None,
        tracking_leave: false,
        dragging_scrollbar: false,
        scrollbar_drag_offset: 0,
        mem_dc,
        dib_bmp,
        dib_bits,
        dib_size: (layout.w, layout.h),
    });
    ctx.start_thumb_loader();

    let raw = Box::into_raw(ctx);
    ACTIVE_HWND.store(hwnd.0 as usize, Ordering::Release);
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
        let _ = SetFocus(Some(hwnd));
        present(&mut *raw, None);
    }
}

/// 关闭已打开的历史搜索浮窗（主进程退出时清理）。
pub fn close_if_open() {
    let raw = ACTIVE_HWND.load(Ordering::Acquire);
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut core::ffi::c_void);
    unsafe {
        if IsWindow(Some(hwnd)).as_bool() {
            let _ = DestroyWindow(hwnd);
        }
    }
}

/// 响应系统深浅色切换，立即重绘已打开的搜索浮窗。
pub fn refresh_theme(setting: ThemeSetting) {
    let raw = ACTIVE_HWND.load(Ordering::Acquire);
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut core::ffi::c_void);
    if !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return;
    }
    if let Some(ctx) = ctx_from(hwnd) {
        ctx.theme_setting = setting;
        ctx.palette = theme::palette(theme::resolve(setting));
        present(ctx, None);
    }
}

/// 当用户在设置中清空截图历史时，同步清空已打开搜索窗口的条目、缩略图缓存与撤销栈并重绘。
pub(crate) fn notify_history_cleared() {
    let raw = ACTIVE_HWND.load(Ordering::Acquire);
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut core::ffi::c_void);
    unsafe {
        if IsWindow(Some(hwnd)).as_bool() {
            let _ = PostMessageW(Some(hwnd), WM_HISTORY_CLEARED, WPARAM(0), LPARAM(0));
        }
    }
}

fn resolve_initial_scale(mode: UiScale) -> f32 {
    if let Some(f) = mode.factor() {
        return Ui::from_scale(f).scale();
    }
    let mut pt = POINT::default();
    if unsafe { GetCursorPos(&mut pt) }.is_ok() {
        Ui::dpi_scale_at_point((pt.x, pt.y))
    } else {
        1.0
    }
}

fn scale_for_dpi(mode: UiScale, dpi: u32) -> f32 {
    match mode.factor() {
        Some(f) => Ui::from_scale(f).scale(),
        None => Ui::from_dpi(dpi.max(96)).scale(),
    }
}

fn center_in_work_area(work: RECT, w: i32, h: i32) -> (i32, i32) {
    let avail_w = (work.right - work.left - w).max(0);
    let avail_h = (work.bottom - work.top - h).max(0);
    (work.left + avail_w / 2, work.top + avail_h / 2)
}

fn clamp_to_work_area(work: RECT, x: i32, y: i32, w: i32, h: i32) -> (i32, i32) {
    let max_x = (work.right - w).max(work.left);
    let max_y = (work.bottom - h).max(work.top);
    (x.clamp(work.left, max_x), y.clamp(work.top, max_y))
}

fn cursor_work_area() -> RECT {
    unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_ok() {
            let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
            if !mon.0.is_null() {
                let mut info = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if GetMonitorInfoW(mon, &mut info).as_bool() {
                    return info.rcWork;
                }
            }
        }
        RECT {
            left: 0,
            top: 0,
            right: GetSystemMetrics(SM_CXSCREEN).max(1),
            bottom: GetSystemMetrics(SM_CYSCREEN).max(1),
        }
    }
}

fn window_work_area(hwnd: HWND) -> RECT {
    unsafe {
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if !mon.0.is_null() {
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(mon, &mut info).as_bool() {
                return info.rcWork;
            }
        }
    }
    cursor_work_area()
}

fn create_window(owner: HWND, hinstance: HINSTANCE, x: i32, y: i32, w: i32, h: i32) -> Result<HWND, String> {
    unsafe {
        let wc = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: hinstance,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: WINDOW_CLASS,
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 && GetLastError().0 != 1410 {
            return Err("历史搜索窗口类注册失败".into());
        }
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST,
            WINDOW_CLASS,
            w!("Loupe 截图历史搜索"),
            WS_POPUP,
            x,
            y,
            w,
            h,
            Some(owner),
            None,
            Some(hinstance),
            None,
        )
        .map_err(|e| format!("创建历史搜索窗口失败：{e}"))
    }
}

/// 纯布局计算：所有像素坐标集中在一处，绘制、命中检测与单测共用。
fn compute_layout(scale: f32, ocr_btn_label: &str, count_label: &str, has_query: bool) -> WindowLayout {
    let s = scale.max(0.5);
    let px = |v: i32| (v as f32 * s).round() as i32;

    let shadow_pad = (SHADOW_PAD as f32 * s).ceil() as i32;
    let card_w = px(CARD_W);
    let card_h = px(CARD_H);
    let w = card_w + shadow_pad * 2;
    let h = card_h + shadow_pad * 2;
    let card = SelRect {
        x: shadow_pad,
        y: shadow_pad,
        w: card_w,
        h: card_h,
    };

    let pad_x = px(PAD_X);
    let close_sz = px(24);
    let close_btn = SelRect {
        x: card.x + card.w - px(14) - close_sz,
        y: card.y + px(8),
        w: close_sz,
        h: close_sz,
    };
    let drag_strip = SelRect {
        x: card.x,
        y: card.y,
        w: card.w - close_sz - px(20),
        h: px(HEADER_H),
    };

    let ocr_spec = dwrite::FontSpec::ui_medium(12.0 * s);
    let (ocr_tw, _) = dwrite::measure(ocr_btn_label, &ocr_spec);
    let ocr_btn_w = (ocr_tw.ceil() as i32 + px(38)).clamp(px(110), px(196));
    let search_y = card.y + px(SEARCH_Y);
    let search_h = px(SEARCH_H);
    let gap = px(10);

    let ocr_btn = SelRect {
        x: card.x + card.w - pad_x - ocr_btn_w,
        y: search_y,
        w: ocr_btn_w,
        h: search_h,
    };
    let search_box = SelRect {
        x: card.x + pad_x,
        y: search_y,
        w: (ocr_btn.x - gap - (card.x + pad_x)).max(px(120)),
        h: search_h,
    };

    let count_spec = dwrite::FontSpec::mono_medium(11.0 * s);
    let (cnt_tw, _) = dwrite::measure(count_label, &count_spec);
    let cnt_w = (cnt_tw.ceil() as i32 + px(14)).max(px(44));
    let cnt_h = px(22);
    let count_pill = SelRect {
        x: search_box.x + search_box.w - px(8) - cnt_w,
        y: search_box.y + (search_box.h - cnt_h) / 2,
        w: cnt_w,
        h: cnt_h,
    };

    let clear_btn = has_query.then(|| {
        let sz = px(20);
        SelRect {
            x: count_pill.x - px(6) - sz,
            y: search_box.y + (search_box.h - sz) / 2,
            w: sz,
            h: sz,
        }
    });

    let search_text_x = search_box.x + px(34);
    let search_text_max_x = clear_btn
        .map(|r| r.x - px(6))
        .unwrap_or(count_pill.x - px(8))
        .max(search_text_x + px(16));

    let divider_y = card.y + px(88);
    let footer_h = px(FOOTER_H);
    let footer_rect = SelRect {
        x: card.x,
        y: card.y + card.h - footer_h,
        w: card.w,
        h: footer_h,
    };

    let list_top = card.y + px(LIST_TOP);
    let list_rect = SelRect {
        x: card.x + px(14),
        y: list_top,
        w: card.w - px(28),
        h: (footer_rect.y - list_top).max(px(64)),
    };

    let sb_w = px(5).max(4);
    let scrollbar_track = SelRect {
        x: list_rect.x + list_rect.w - sb_w - px(2),
        y: list_rect.y + px(4),
        w: sb_w,
        h: (list_rect.h - px(8)).max(px(20)),
    };

    let card_x_in_list = px(4);
    let card_w_in_list = (list_rect.w - card_x_in_list - sb_w - px(10)).max(px(200));

    WindowLayout {
        w,
        h,
        card,
        drag_strip,
        close_btn,
        search_box,
        search_text_x,
        search_text_max_x,
        clear_btn,
        count_pill,
        ocr_btn,
        divider_y,
        list_rect,
        scrollbar_track,
        card_x_in_list,
        card_w_in_list,
        item_h: px(ITEM_H),
        item_gap: px(ITEM_GAP),
        item_pad_v: px(ITEM_PAD_V),
        thumb_w: px(THUMB_W),
        thumb_h: px(THUMB_H),
        footer_rect,
    }
}

/// 计算单张历史卡片内部 4 个动作胶囊按钮的坐标（卡片内或窗口客户区坐标取决于传入的 `card_rect`）。
fn compute_card_action_rects(card_rect: SelRect, scale: f32) -> [(CardAction, SelRect); 4] {
    let s = scale.max(0.5);
    let spec = dwrite::FontSpec::ui_medium(11.0 * s);
    let pill_h = (19.0 * s).round() as i32;
    let gap = (6.0 * s).round() as i32;
    let pad_h = (12.0 * s).round() as i32;
    let y = card_rect.y + card_rect.h - (5.0 * s).round() as i32 - pill_h;
    let mut right = card_rect.x + card_rect.w - (10.0 * s).round() as i32;

    let mut out = [(CardAction::Pin, SelRect { x: 0, y: 0, w: 0, h: 0 }); 4];
    for (idx, &act) in CardAction::ALL.iter().enumerate().rev() {
        let (tw, _) = dwrite::measure(act.label(), &spec);
        let pw = tw.ceil() as i32 + pad_h;
        right -= pw;
        out[idx] = (
            act,
            SelRect {
                x: right,
                y,
                w: pw,
                h: pill_h,
            },
        );
        right -= gap;
    }
    out
}

/// 计算滚动条滑块矩形（无需滚动时返回 `None`）。
fn scrollbar_thumb_rect(view: &SearchView, layout: &WindowLayout) -> Option<SelRect> {
    let content_h = view.content_height(layout);
    let view_h = layout.list_rect.h;
    if content_h <= view_h || view_h <= 0 {
        return None;
    }
    let track = layout.scrollbar_track;
    let min_thumb = (24.0 * (layout.item_h as f32 / ITEM_H as f32)).round() as i32;
    let thumb_h =
        ((track.h as f32 * view_h as f32 / content_h as f32).round() as i32).clamp(min_thumb.min(track.h), track.h);
    let max_scroll = (content_h - view_h).max(1);
    let travel = (track.h - thumb_h).max(0);
    let thumb_y = track.y + ((view.scroll_y as f32 / max_scroll as f32) * travel as f32).round() as i32;
    Some(SelRect {
        x: track.x,
        y: thumb_y,
        w: track.w,
        h: thumb_h,
    })
}

/// 窗口坐标命中检测。
fn hit_test(view: &SearchView, layout: &WindowLayout, scale: f32, x: i32, y: i32) -> Option<HoverTarget> {
    if in_rect(layout.close_btn, x, y) {
        return Some(HoverTarget::CloseWin);
    }
    if let Some(cr) = layout.clear_btn
        && in_rect(cr, x, y)
    {
        return Some(HoverTarget::ClearQuery);
    }
    if in_rect(layout.ocr_btn, x, y) {
        return Some(HoverTarget::OcrButton);
    }
    if let Some(thumb) = scrollbar_thumb_rect(view, layout) {
        let hit_sb = SelRect {
            x: thumb.x - 4,
            y: layout.scrollbar_track.y,
            w: thumb.w + 8,
            h: layout.scrollbar_track.h,
        };
        if in_rect(hit_sb, x, y) {
            return Some(HoverTarget::Scrollbar);
        }
    }
    if !in_rect(layout.list_rect, x, y) {
        return None;
    }
    let rel_x = x - layout.list_rect.x;
    let rel_y = y - layout.list_rect.y + view.scroll_y;
    let stride = layout.item_h + layout.item_gap;
    if rel_y < layout.item_pad_v {
        return None;
    }
    let row = ((rel_y - layout.item_pad_v) / stride) as usize;
    if row >= view.filtered.len() {
        return None;
    }
    let card_y = layout.item_pad_v + row as i32 * stride;
    let card_rect = SelRect {
        x: layout.card_x_in_list,
        y: card_y,
        w: layout.card_w_in_list,
        h: layout.item_h,
    };
    if !in_rect(card_rect, rel_x, rel_y) {
        return None;
    }
    let show_actions = row == view.selected
        || matches!(
            view.hover,
            Some(HoverTarget::Row(r)) | Some(HoverTarget::RowAction(r, _)) if r == row
        );
    if show_actions {
        for (act, rect) in compute_card_action_rects(card_rect, scale) {
            if in_rect(rect, rel_x, rel_y) {
                return Some(HoverTarget::RowAction(row, act));
            }
        }
    }
    Some(HoverTarget::Row(row))
}

/// 截断文本以适配像素上限（必要时末尾加 `…`）。
fn elide_text(text: &str, max_w: f32, spec: &dwrite::FontSpec) -> String {
    if max_w <= 4.0 || text.is_empty() {
        return String::new();
    }
    if dwrite::measure(text, spec).0 <= max_w {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let mut cand: String = chars[..mid].iter().collect();
        cand.push('…');
        if dwrite::measure(&cand, spec).0 <= max_w {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    if lo == 0 {
        return "…".to_string();
    }
    let mut out: String = chars[..lo].iter().collect();
    out.push('…');
    out
}

/// 精确测量文本前端进位宽度（保留尾部空格，避免 DirectWrite `metrics.width` 吞掉末尾空格导致高亮偏移）。
fn measure_advance(text: &str, spec: &dwrite::FontSpec) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    let sentinel = "|";
    let sw = dwrite::measure(sentinel, spec).0;
    let mut buf = String::with_capacity(text.len() + 1);
    buf.push_str(text);
    buf.push('|');
    (dwrite::measure(&buf, spec).0 - sw).max(0.0)
}

/// 将 OCR 正文规范为单行摘要，优先围绕首个命中搜索词取窗口并拆成最多 2 行。
fn build_ocr_snippet_lines(ocr_text: &str, query: &str, max_w: f32, spec: &dwrite::FontSpec) -> Vec<String> {
    let flat: String = ocr_text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.is_empty() || max_w <= 8.0 {
        return Vec::new();
    }

    let tokens: Vec<String> = query
        .split_whitespace()
        .map(|t| t.to_lowercase())
        .filter(|t| !t.is_empty())
        .collect();

    // 仅当首个命中词会落在首行之后较远位置时才向后取窗口，并对齐词边界避免截断英文单词。
    let windowed = if !tokens.is_empty() && dwrite::measure(&flat, spec).0 > max_w * 1.6 {
        let lower = flat.to_lowercase();
        let first_byte = tokens.iter().filter_map(|t| lower.find(t.as_str())).min();
        if let Some(byte_pos) = first_byte {
            let char_pos = lower[..byte_pos].chars().count();
            let prefix_w = dwrite::measure(&flat.chars().take(char_pos).collect::<String>(), spec).0;
            if prefix_w > max_w * 1.15 && char_pos > 16 {
                let chars: Vec<char> = flat.chars().collect();
                let mut start = char_pos.saturating_sub(14);
                while start < char_pos
                    && chars[start].is_ascii_alphanumeric()
                    && start > 0
                    && chars[start - 1].is_ascii_alphanumeric()
                {
                    start += 1;
                }
                while start < char_pos && chars[start].is_whitespace() {
                    start += 1;
                }
                let tail: String = chars[start..].iter().collect();
                format!("…{tail}")
            } else {
                flat
            }
        } else {
            flat
        }
    } else {
        flat
    };

    if dwrite::measure(&windowed, spec).0 <= max_w {
        return vec![windowed];
    }

    let chars: Vec<char> = windowed.chars().collect();
    let (mut lo, mut hi) = (1usize, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let cand: String = chars[..mid].iter().collect();
        if dwrite::measure(&cand, spec).0 <= max_w {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let split = lo.min(chars.len());
    let line1: String = chars[..split].iter().collect();
    let rest: String = chars[split..].iter().collect();
    let rest = rest.trim_start();
    if rest.is_empty() {
        vec![line1]
    } else {
        vec![line1, elide_text(rest, max_w, spec)]
    }
}

/// 在单行文本中找出所有匹配搜索词的字符区间（合并重叠后按序返回字节区间）。
fn find_highlight_spans(line: &str, tokens: &[String]) -> Vec<(usize, usize)> {
    if tokens.is_empty() || line.is_empty() {
        return Vec::new();
    }
    // 逐字符映射小写后的字节索引回原文安全字符边界，避免大小写字节长不同引发切片越界。
    let orig_chars: Vec<(usize, char)> = line.char_indices().collect();
    let mut lower_buf = String::with_capacity(line.len());
    let mut lower_to_orig: Vec<usize> = Vec::with_capacity(line.len() + 1);
    for &(orig_b, ch) in &orig_chars {
        for lc in ch.to_lowercase() {
            let mut tmp = [0u8; 4];
            let s = lc.encode_utf8(&mut tmp);
            for _ in 0..s.len() {
                lower_to_orig.push(orig_b);
            }
            lower_buf.push_str(s);
        }
    }
    lower_to_orig.push(line.len());

    let mut spans = Vec::new();
    for tok in tokens {
        if tok.is_empty() {
            continue;
        }
        let mut from = 0usize;
        while let Some(rel) = lower_buf[from..].find(tok.as_str()) {
            let start = from + rel;
            let end = start + tok.len();
            if start < lower_to_orig.len() && end < lower_to_orig.len() {
                let oa = lower_to_orig[start];
                let ob = lower_to_orig[end];
                if ob > oa && line.is_char_boundary(oa) && line.is_char_boundary(ob) {
                    spans.push((oa, ob));
                }
            }
            from = end.max(start + 1);
            if from >= lower_buf.len() {
                break;
            }
        }
    }
    spans.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (a, b) in spans {
        if let Some(last) = merged.last_mut()
            && a <= last.1
        {
            last.1 = last.1.max(b);
        } else {
            merged.push((a, b));
        }
    }
    merged
}

/// 纯函数：将整个历史搜索浮窗渲染为 `Pixmap`（运行时上屏与 Light/Dark 视觉回归共用）。
fn render_window_pixmap(view: &SearchView, palette: &Palette, scale: f32) -> Option<Pixmap> {
    let s = scale.max(0.5);
    let ocr_label = view.ocr_button_label();
    let count_label = view.count_badge_label();
    let layout = compute_layout(s, &ocr_label, &count_label, !view.input.is_empty());
    let mut pix = Pixmap::new(layout.w as u32, layout.h as u32)?;
    let p = palette;
    let tr = Transform::identity();

    // 1) 主浮窗卡片 + 柔和三层悬浮阴影
    chrome::draw_editorial_card(&mut pix, layout.card, CORNER * s, p, s, ShadowStyle::Elevated);

    // 2) 顶部标题条与关闭按钮
    let title_y = layout.card.y as f32 + 12.0 * s;
    icon::draw_glyph(
        &mut pix,
        Icon::Loupe,
        layout.card.x as f32 + 25.0 * s,
        title_y + 9.0 * s,
        14.5 * s,
        p.accent,
    );
    let title_spec = dwrite::FontSpec::display(14.5 * s);
    dwrite::draw(
        &mut pix,
        FPoint::new(layout.card.x as f32 + 38.0 * s, title_y),
        "截图历史搜索",
        &title_spec,
        p.text,
        tr,
    );

    let close_hovered = view.hover == Some(HoverTarget::CloseWin);
    if close_hovered {
        rounded_rect(&mut pix, layout.close_btn, 6.0 * s, p.row_hover, None);
    }
    let close_fg = if close_hovered { p.text } else { p.text_dim };
    draw_cross_icon(
        &mut pix,
        layout.close_btn.x as f32 + layout.close_btn.w as f32 * 0.5,
        layout.close_btn.y as f32 + layout.close_btn.h as f32 * 0.5,
        4.2 * s,
        1.5 * s,
        close_fg,
    );

    // 3) 顶部搜索框 + 匹配计数徽章 + 按需 OCR 索引按钮
    draw_search_bar(&mut pix, view, &layout, &ocr_label, &count_label, p, s);

    // 4) 顶部细分隔线
    fill_solid_rect(
        &mut pix,
        layout.card.x + 1,
        layout.divider_y,
        layout.card.w - 2,
        (1.0 * s).round().max(1.0) as i32,
        p.divider,
    );

    // 5) 可滚动历史卡片列表（独立离屏裁剪，杜绝越界渗出）
    draw_history_list(&mut pix, view, &layout, p, s);

    // 6) 底部快捷操作提示条与轻通知
    draw_footer(&mut pix, view, &layout, p, s);

    Some(pix)
}

fn draw_search_bar(
    pix: &mut Pixmap,
    view: &SearchView,
    layout: &WindowLayout,
    ocr_label: &str,
    count_label: &str,
    p: &Palette,
    s: f32,
) {
    let tr = Transform::identity();
    let input_focused = view.focus == FocusArea::SearchInput;
    // 搜索输入框底框（聚焦态细暖陶土描边，焦点在列表时回退为柔和细边框）
    let box_border = if input_focused { p.accent } else { p.border };
    rounded_rect(pix, layout.search_box, 9.0 * s, p.surface, Some(box_border));

    // 左侧放大镜图标
    icon::draw_glyph(
        pix,
        Icon::Loupe,
        layout.search_box.x as f32 + 17.5 * s,
        layout.search_box.y as f32 + layout.search_box.h as f32 * 0.5,
        14.0 * s,
        p.text_dim,
    );

    // 搜索文字 / 占位符 / 选区 / 光标 / IME 组合串（裁剪到文字区域）
    let input_spec = dwrite::FontSpec::ui(13.2 * s);
    let text_area_w = (layout.search_text_max_x - layout.search_text_x).max(8) as u32;
    let text_area_h = layout.search_box.h.max(8) as u32;
    if let Some(mut text_pm) = Pixmap::new(text_area_w, text_area_h) {
        let (_, line_h) = dwrite::measure("中文Ag", &input_spec);
        let ty = (text_area_h as f32 - line_h) * 0.5 - 0.5 * s;
        if view.input.is_empty() {
            dwrite::draw(
                &mut text_pm,
                FPoint::new(0.0, ty),
                "搜索 OCR 文字、窗口标题、进程名、日期或尺寸…",
                &input_spec,
                p.text_dim,
                tr,
            );
            // 空态左侧光标（仅输入框聚焦时显示）
            if input_focused {
                let caret_h = (16.0 * s).round() as i32;
                let caret_y = (text_area_h as i32 - caret_h) / 2;
                fill_solid_rect(
                    &mut text_pm,
                    1,
                    caret_y,
                    (1.5 * s).round().max(1.0) as i32,
                    caret_h,
                    p.accent,
                );
            }
        } else {
            let before_caret: String = view.input.chars[..view.input.caret].iter().collect();
            let after_caret: String = view.input.chars[view.input.caret..].iter().collect();
            let comp = &view.input.ime_comp;
            let before_w = measure_advance(&before_caret, &input_spec);
            let comp_w = measure_advance(comp, &input_spec);
            let caret_x_raw = before_w + comp_w;
            let max_vis = text_area_w as f32 - 6.0 * s;
            let scroll_x = (caret_x_raw - max_vis).max(0.0);

            // 选区高亮底块
            if let Some((a, b)) = view.input.selection() {
                let pre: String = view.input.chars[..a].iter().collect();
                let sel: String = view.input.chars[a..b].iter().collect();
                let sx0 = measure_advance(&pre, &input_spec) - scroll_x;
                let sw = measure_advance(&sel, &input_spec);
                let sel_rect = SelRect {
                    x: sx0.round() as i32,
                    y: (ty - 1.0 * s).round() as i32,
                    w: sw.ceil().max(2.0) as i32,
                    h: (line_h + 2.0 * s).ceil() as i32,
                };
                rounded_rect(&mut text_pm, sel_rect, 3.0 * s, p.accent_soft, None);
            }

            let mut cursor_x = -scroll_x;
            if !before_caret.is_empty() {
                dwrite::draw(
                    &mut text_pm,
                    FPoint::new(cursor_x, ty),
                    &before_caret,
                    &input_spec,
                    p.text,
                    tr,
                );
                cursor_x += before_w;
            }
            if !comp.is_empty() {
                dwrite::draw(
                    &mut text_pm,
                    FPoint::new(cursor_x, ty),
                    comp,
                    &input_spec,
                    p.accent_text,
                    tr,
                );
                fill_solid_rect(
                    &mut text_pm,
                    cursor_x.round() as i32,
                    (ty + line_h).round() as i32,
                    comp_w.ceil().max(2.0) as i32,
                    (1.5 * s).round().max(1.0) as i32,
                    p.accent,
                );
                cursor_x += comp_w;
            }
            if !after_caret.is_empty() {
                dwrite::draw(
                    &mut text_pm,
                    FPoint::new(cursor_x, ty),
                    &after_caret,
                    &input_spec,
                    p.text,
                    tr,
                );
            }

            // 暖陶土光标竖线（仅输入框聚焦时显示）
            if input_focused {
                let caret_h = (16.0 * s).round() as i32;
                let caret_y = (text_area_h as i32 - caret_h) / 2;
                fill_solid_rect(
                    &mut text_pm,
                    (caret_x_raw - scroll_x).round().max(0.0) as i32,
                    caret_y,
                    (1.5 * s).round().max(1.0) as i32,
                    caret_h,
                    p.accent,
                );
            }
        }
        pix.draw_pixmap(
            layout.search_text_x,
            layout.search_box.y,
            text_pm.as_ref(),
            &PixmapPaint::default(),
            Transform::identity(),
            None,
        );
    }

    // 清除 × 按钮
    if let Some(cr) = layout.clear_btn {
        let hovered = view.hover == Some(HoverTarget::ClearQuery);
        if hovered {
            rounded_rect(pix, cr, 5.0 * s, p.row_hover, None);
        }
        draw_cross_icon(
            pix,
            cr.x as f32 + cr.w as f32 * 0.5,
            cr.y as f32 + cr.h as f32 * 0.5,
            3.6 * s,
            1.4 * s,
            if hovered { p.text } else { p.text_dim },
        );
    }

    // 实时匹配计数徽章
    rounded_rect(pix, layout.count_pill, 6.0 * s, p.bg, Some(p.divider));
    let count_spec = dwrite::FontSpec::mono_medium(11.0 * s);
    let (cw, ch) = dwrite::measure(count_label, &count_spec);
    dwrite::draw(
        pix,
        FPoint::new(
            layout.count_pill.x as f32 + (layout.count_pill.w as f32 - cw) * 0.5,
            layout.count_pill.y as f32 + (layout.count_pill.h as f32 - ch) * 0.5 - 0.5 * s,
        ),
        count_label,
        &count_spec,
        p.text_dim,
        tr,
    );

    // 按需 OCR 索引按钮
    let ocr_hovered = view.hover == Some(HoverTarget::OcrButton);
    let is_indexing = view.indexing_progress.is_some();
    let has_missing = view.unindexed_count() > 0;
    let (btn_fill, btn_border, btn_fg) = if is_indexing {
        (p.accent_soft, p.accent, p.accent_text)
    } else if has_missing {
        if ocr_hovered {
            (p.accent, p.accent, p.on_accent)
        } else {
            (p.accent_soft, p.accent, p.accent_text)
        }
    } else {
        (p.surface, p.divider, p.text_dim)
    };
    rounded_rect(pix, layout.ocr_btn, 9.0 * s, btn_fill, Some(btn_border));

    // 索引进行中时在按钮底部绘制柔和进度条
    if let Some((done, total)) = view.indexing_progress
        && total > 0
    {
        let ratio = (done as f32 / total as f32).clamp(0.05, 1.0);
        let bar_h = (2.5 * s).round().max(2.0) as i32;
        let inner_w = (layout.ocr_btn.w - (12.0 * s).round() as i32).max(4);
        let fill_w = (inner_w as f32 * ratio).round().max(4.0) as i32;
        rounded_rect(
            pix,
            SelRect {
                x: layout.ocr_btn.x + (6.0 * s).round() as i32,
                y: layout.ocr_btn.y + layout.ocr_btn.h - bar_h - (2.0 * s).round() as i32,
                w: fill_w,
                h: bar_h,
            },
            1.5 * s,
            p.accent,
            None,
        );
    }

    let btn_spec = dwrite::FontSpec::ui_medium(12.0 * s);
    let (bw, bh) = dwrite::measure(ocr_label, &btn_spec);
    let icon_sz = 13.5 * s;
    let icon_gap = 6.0 * s;
    let content_w = icon_sz + icon_gap + bw;
    let start_x = layout.ocr_btn.x as f32 + (layout.ocr_btn.w as f32 - content_w) * 0.5;
    let cy = layout.ocr_btn.y as f32 + layout.ocr_btn.h as f32 * 0.5;
    icon::draw_glyph(pix, Icon::Ocr, start_x + icon_sz * 0.5, cy, icon_sz, btn_fg);
    dwrite::draw(
        pix,
        FPoint::new(start_x + icon_sz + icon_gap, cy - bh * 0.5 - 0.5 * s),
        ocr_label,
        &btn_spec,
        btn_fg,
        tr,
    );
}

fn draw_history_list(pix: &mut Pixmap, view: &SearchView, layout: &WindowLayout, p: &Palette, s: f32) {
    let lr = layout.list_rect;
    let Some(mut list_pm) = Pixmap::new(lr.w.max(1) as u32, lr.h.max(1) as u32) else {
        return;
    };
    let tr = Transform::identity();

    if view.filtered.is_empty() {
        let (title, hint) = if view.entries.is_empty() {
            ("暂无截图历史", "完成截图后会自动出现在这里")
        } else {
            ("没有匹配的截图记录", "按 Esc 清空搜索词，或尝试点击「补齐 OCR 索引」")
        };
        let cx = lr.w as f32 * 0.5;
        let cy = lr.h as f32 * 0.44;
        icon::draw_glyph(&mut list_pm, Icon::Capture, cx, cy - 22.0 * s, 26.0 * s, p.icon_dim);
        let t_spec = dwrite::FontSpec::ui_medium(13.5 * s);
        let h_spec = dwrite::FontSpec::ui(12.0 * s);
        let (tw, th) = dwrite::measure(title, &t_spec);
        let (hw, _) = dwrite::measure(hint, &h_spec);
        dwrite::draw(
            &mut list_pm,
            FPoint::new(cx - tw * 0.5, cy + 4.0 * s),
            title,
            &t_spec,
            p.text,
            tr,
        );
        dwrite::draw(
            &mut list_pm,
            FPoint::new(cx - hw * 0.5, cy + th + 10.0 * s),
            hint,
            &h_spec,
            p.text_dim,
            tr,
        );
    } else {
        let query = view.input.text();
        let tokens: Vec<String> = query
            .split_whitespace()
            .map(|t| t.to_lowercase())
            .filter(|t| !t.is_empty())
            .collect();
        let stride = layout.item_h + layout.item_gap;
        let first_row = ((view.scroll_y - layout.item_pad_v).max(0) / stride) as usize;
        let last_row =
            (((view.scroll_y + lr.h - layout.item_pad_v).max(0) / stride) as usize + 1).min(view.filtered.len());

        for row in first_row..last_row {
            let entry_idx = view.filtered[row];
            let entry = &view.entries[entry_idx];
            let y = layout.item_pad_v + row as i32 * stride - view.scroll_y;
            let card_rect = SelRect {
                x: layout.card_x_in_list,
                y,
                w: layout.card_w_in_list,
                h: layout.item_h,
            };
            draw_history_card(&mut list_pm, view, entry, row, card_rect, &tokens, &query, layout, p, s);
        }
    }

    pix.draw_pixmap(
        lr.x,
        lr.y,
        list_pm.as_ref(),
        &PixmapPaint::default(),
        Transform::identity(),
        None,
    );

    // 右侧细滚动条
    if let Some(thumb) = scrollbar_thumb_rect(view, layout) {
        let sb_color = if view.hover == Some(HoverTarget::Scrollbar) {
            p.text_dim
        } else {
            p.border
        };
        rounded_rect(pix, thumb, (thumb.w as f32) * 0.5, sb_color, None);
    }
}

/// 在文本命中区间底层绘制暖陶土高亮胶囊（进程徽章、窗口标题与 OCR 摘要共用）。
#[allow(clippy::too_many_arguments)]
fn draw_highlight_pills(
    pix: &mut Pixmap,
    text: &str,
    tokens: &[String],
    origin_x: f32,
    origin_y: f32,
    line_h: f32,
    spec: &dwrite::FontSpec,
    fill: [u8; 4],
    s: f32,
    clamp_x: Option<(f32, f32)>,
) -> bool {
    let spans = find_highlight_spans(text, tokens);
    if spans.is_empty() {
        return false;
    }
    for (a, b) in &spans {
        let x0 = origin_x + measure_advance(&text[..*a], spec);
        let x1 = origin_x + measure_advance(&text[..*b], spec);
        let mut left = x0 - 2.0 * s;
        let mut right = x1.max(x0 + 4.0 * s) + 2.0 * s;
        if let Some((min_x, max_x)) = clamp_x {
            left = left.max(min_x);
            right = right.min(max_x);
        }
        if right <= left {
            continue;
        }
        rounded_rect(
            pix,
            SelRect {
                x: left.round() as i32,
                y: (origin_y + 0.5 * s).round() as i32,
                w: (right - left).ceil().max(4.0 * s) as i32,
                h: (line_h - 1.0 * s).ceil().max(10.0 * s) as i32,
            },
            3.0 * s,
            fill,
            None,
        );
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn draw_history_card(
    pix: &mut Pixmap,
    view: &SearchView,
    entry: &HistoryEntry,
    row: usize,
    card_rect: SelRect,
    tokens: &[String],
    query: &str,
    layout: &WindowLayout,
    p: &Palette,
    s: f32,
) {
    let tr = Transform::identity();
    let is_selected = row == view.selected;
    let is_hovered = matches!(
        view.hover,
        Some(HoverTarget::Row(r)) | Some(HoverTarget::RowAction(r, _)) if r == row
    );

    let (fill, border) = if is_selected {
        (p.focus_soft, p.accent)
    } else if is_hovered {
        (blend_rgba(p.surface, p.row_hover), p.border)
    } else {
        (p.surface, p.divider)
    };
    rounded_rect(pix, card_rect, 9.0 * s, fill, Some(border));
    if is_selected {
        chrome::draw_focus_ring(pix, card_rect, 9.0 * s, p, s);
    }

    // 1) 左侧缩略图框（112x68 等比适配）
    let pad_l = (10.0 * s).round() as i32;
    let thumb_rect = SelRect {
        x: card_rect.x + pad_l,
        y: card_rect.y + (card_rect.h - layout.thumb_h) / 2,
        w: layout.thumb_w,
        h: layout.thumb_h,
    };
    rounded_rect(pix, thumb_rect, 6.0 * s, p.bg, Some(p.divider));
    if let Some(thumb) = view.thumbs.get(&entry.filename) {
        draw_aspect_fit_thumbnail(pix, thumb, thumb_rect, s);
    } else {
        let dim_label = if entry.width > 0 && entry.height > 0 {
            format!("{}×{}", entry.width, entry.height)
        } else {
            "PNG".to_string()
        };
        let ph_spec = dwrite::FontSpec::mono(10.0 * s);
        let (pw, ph) = dwrite::measure(&dim_label, &ph_spec);
        dwrite::draw(
            pix,
            FPoint::new(
                thumb_rect.x as f32 + (thumb_rect.w as f32 - pw) * 0.5,
                thumb_rect.y as f32 + (thumb_rect.h as f32 - ph) * 0.5,
            ),
            &dim_label,
            &ph_spec,
            p.text_dim,
            tr,
        );
    }

    // 2) 右侧元数据行 + OCR 摘要 + 悬停/选中快捷动作胶囊
    let col_x = thumb_rect.x + thumb_rect.w + (12.0 * s).round() as i32;
    let col_right = card_rect.x + card_rect.w - (10.0 * s).round() as i32;
    let col_w = (col_right - col_x).max(40) as f32;
    let meta_y = card_rect.y as f32 + 8.0 * s;

    let time_str = history::format_display_time(entry.unix_ms, view.now_ms);
    let dim_str = if entry.width > 0 && entry.height > 0 {
        format!(" · {}×{}", entry.width, entry.height)
    } else {
        String::new()
    };
    let time_spec = dwrite::FontSpec::ui(11.0 * s);
    let dim_spec = dwrite::FontSpec::mono(10.5 * s);
    let (time_w, time_h) = dwrite::measure(&time_str, &time_spec);
    let (dim_w, dim_h) = if dim_str.is_empty() {
        (0.0, 0.0)
    } else {
        dwrite::measure(&dim_str, &dim_spec)
    };
    let meta_right_w = time_w + dim_w;
    let right_x = col_right as f32 - meta_right_w;
    dwrite::draw(
        pix,
        FPoint::new(right_x, meta_y + (18.0 * s - time_h) * 0.5),
        &time_str,
        &time_spec,
        p.text_dim,
        tr,
    );
    if !dim_str.is_empty() {
        dwrite::draw(
            pix,
            FPoint::new(right_x + time_w, meta_y + (18.0 * s - dim_h) * 0.5),
            &dim_str,
            &dim_spec,
            p.text_dim,
            tr,
        );
    }

    let dark = p.bg[0] < 128;
    let hl_fill = if is_selected {
        [p.accent[0], p.accent[1], p.accent[2], if dark { 96 } else { 64 }]
    } else {
        [p.accent[0], p.accent[1], p.accent[2], if dark { 76 } else { 52 }]
    };

    // 左侧：来源进程徽章 + 窗口标题（严格裁在右侧元数据之前，杜绝重叠；命中词同步暖陶土高亮）
    let mut left_x = col_x as f32;
    let left_limit = (right_x - 10.0 * s).max(left_x + 24.0 * s);
    if !entry.process.is_empty() {
        let proc_spec = dwrite::FontSpec::mono_medium(10.5 * s);
        let max_proc_w = (96.0 * s).min((left_limit - left_x) * 0.45);
        let proc_text = elide_text(&entry.process, max_proc_w, &proc_spec);
        let (pw, ph) = dwrite::measure(&proc_text, &proc_spec);
        let pill_w = pw.ceil() as i32 + (10.0 * s).round() as i32;
        let pill_h = (18.0 * s).round() as i32;
        let pill_rect = SelRect {
            x: left_x.round() as i32,
            y: meta_y.round() as i32,
            w: pill_w,
            h: pill_h,
        };
        let proc_matched = !find_highlight_spans(&proc_text, tokens).is_empty();
        let pill_border = if proc_matched { p.accent } else { p.border };
        rounded_rect(pix, pill_rect, 4.5 * s, p.bg, Some(pill_border));
        let proc_tx = pill_rect.x as f32 + (pill_rect.w as f32 - pw) * 0.5;
        let proc_ty = pill_rect.y as f32 + (pill_rect.h as f32 - ph) * 0.5 - 0.5 * s;
        if proc_matched {
            draw_highlight_pills(
                pix,
                &proc_text,
                tokens,
                proc_tx,
                proc_ty,
                ph,
                &proc_spec,
                hl_fill,
                s,
                Some((
                    pill_rect.x as f32 + 1.5 * s,
                    (pill_rect.x + pill_rect.w) as f32 - 1.5 * s,
                )),
            );
        }
        dwrite::draw(
            pix,
            FPoint::new(proc_tx, proc_ty),
            &proc_text,
            &proc_spec,
            p.accent_text,
            tr,
        );
        left_x = (pill_rect.x + pill_rect.w) as f32 + 7.0 * s;
    }

    let raw_title = if !entry.title.trim().is_empty() {
        entry.title.trim()
    } else if !entry.process.trim().is_empty() {
        entry.process.trim()
    } else {
        "屏幕截图"
    };
    let title_spec = dwrite::FontSpec::ui_medium(12.5 * s);
    let title_avail = (left_limit - left_x).max(0.0);
    if title_avail > 12.0 * s {
        let title_str = elide_text(raw_title, title_avail, &title_spec);
        let (_, th) = dwrite::measure(&title_str, &title_spec);
        let title_y = meta_y + (18.0 * s - th) * 0.5 - 0.5 * s;
        draw_highlight_pills(
            pix,
            &title_str,
            tokens,
            left_x,
            title_y,
            th,
            &title_spec,
            hl_fill,
            s,
            Some((left_x - 2.0 * s, left_limit)),
        );
        dwrite::draw(pix, FPoint::new(left_x, title_y), &title_str, &title_spec, p.text, tr);
    }

    // OCR 摘要（最多 2 行；无 OCR 时区分「无文字」与「尚未 OCR」）
    let ocr_spec = dwrite::FontSpec::ui(11.6 * s);
    let snippet_y0 = card_rect.y as f32 + 29.0 * s;
    let line_step = 16.5 * s;
    if entry.ocr_text.trim().is_empty() {
        let tag_spec = dwrite::FontSpec::ui(11.0 * s);
        let label = if entry.is_ocr_indexed() {
            "无文字"
        } else {
            "尚未 OCR"
        };
        let (lw, lh) = dwrite::measure(label, &tag_spec);
        let pill = SelRect {
            x: col_x,
            y: (snippet_y0 + 3.0 * s).round() as i32,
            w: lw.ceil() as i32 + (12.0 * s).round() as i32,
            h: (19.0 * s).round() as i32,
        };
        rounded_rect(pix, pill, 5.0 * s, p.bg, Some(p.divider));
        dwrite::draw(
            pix,
            FPoint::new(
                pill.x as f32 + (pill.w as f32 - lw) * 0.5,
                pill.y as f32 + (pill.h as f32 - lh) * 0.5 - 0.5 * s,
            ),
            label,
            &tag_spec,
            p.text_dim,
            tr,
        );
    } else {
        let lines = build_ocr_snippet_lines(&entry.ocr_text, query, col_w, &ocr_spec);
        let text_color = if is_selected { p.text } else { p.text_dim };
        for (i, line) in lines.iter().take(2).enumerate() {
            let ly = snippet_y0 + i as f32 * line_step;
            let (_, line_h) = dwrite::measure(line, &ocr_spec);
            draw_highlight_pills(pix, line, tokens, col_x as f32, ly, line_h, &ocr_spec, hl_fill, s, None);
            dwrite::draw(pix, FPoint::new(col_x as f32, ly), line, &ocr_spec, text_color, tr);
        }
    }

    // 3) 选中或悬停卡片右下角的可点击快捷按钮（贴图 / 复制图 / 复制文字 / 删除）
    if is_selected || is_hovered {
        let act_spec = dwrite::FontSpec::ui_medium(11.0 * s);
        let has_ocr = !entry.ocr_text.trim().is_empty();
        for (act, rect) in compute_card_action_rects(card_rect, s) {
            let act_hovered = view.hover == Some(HoverTarget::RowAction(row, act));
            let disabled = act == CardAction::CopyText && !has_ocr;
            let (afill, aborder, afg) = if disabled {
                (p.bg, p.divider, p.icon_dim)
            } else if act == CardAction::Delete {
                if act_hovered {
                    (p.error_soft, p.error_border, p.error)
                } else {
                    (p.bg, p.border, p.text_dim)
                }
            } else if act == CardAction::Pin {
                if act_hovered {
                    (p.accent, p.accent, p.on_accent)
                } else {
                    (p.accent_soft, p.accent, p.accent_text)
                }
            } else if act_hovered {
                (p.accent_soft, p.accent, p.accent_text)
            } else {
                (p.bg, p.border, p.text)
            };
            rounded_rect(pix, rect, 5.0 * s, afill, Some(aborder));
            let (lw, lh) = dwrite::measure(act.label(), &act_spec);
            dwrite::draw(
                pix,
                FPoint::new(
                    rect.x as f32 + (rect.w as f32 - lw) * 0.5,
                    rect.y as f32 + (rect.h as f32 - lh) * 0.5 - 0.5 * s,
                ),
                act.label(),
                &act_spec,
                afg,
                tr,
            );
        }
    }
}

/// 等比适配缩略图并居中绘制到 `frame` 内部（预留 1px 内边框，防盖住边框线）。
fn draw_aspect_fit_thumbnail(dst: &mut Pixmap, thumb: &Pixmap, frame: SelRect, scale: f32) {
    let inset = (1.0 * scale).round().max(1.0) as i32;
    let inner_w = (frame.w - inset * 2).max(1) as u32;
    let inner_h = (frame.h - inset * 2).max(1) as u32;
    let (tw, th) = aspect_fit_size(thumb.width(), thumb.height(), inner_w, inner_h);
    let fitted = if thumb.width() == tw && thumb.height() == th {
        None
    } else {
        crate::pin::resample_pixmap(thumb, tw, th)
    };
    let src = fitted.as_ref().unwrap_or(thumb);
    let ox = frame.x + inset + ((inner_w as i32 - src.width() as i32) / 2);
    let oy = frame.y + inset + ((inner_h as i32 - src.height() as i32) / 2);
    dst.draw_pixmap(
        ox,
        oy,
        src.as_ref(),
        &PixmapPaint::default(),
        Transform::identity(),
        None,
    );
}

fn aspect_fit_size(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if src_w == 0 || src_h == 0 || max_w == 0 || max_h == 0 {
        return (1, 1);
    }
    let sx = max_w as f32 / src_w as f32;
    let sy = max_h as f32 / src_h as f32;
    let k = sx.min(sy);
    let w = ((src_w as f32 * k).round() as u32).clamp(1, max_w);
    let h = ((src_h as f32 * k).round() as u32).clamp(1, max_h);
    (w, h)
}

fn draw_footer(pix: &mut Pixmap, view: &SearchView, layout: &WindowLayout, p: &Palette, s: f32) {
    let tr = Transform::identity();
    let fr = layout.footer_rect;

    // 底部圆角区域填充 `p.surface`，顶缘 1px 分隔线
    let inner = SelRect {
        x: fr.x + 1,
        y: fr.y,
        w: fr.w - 2,
        h: fr.h - 1,
    };
    if let Some(path) = bottom_rounded_path(inner, (CORNER - 1.0) * s) {
        pix.fill_path(
            &path,
            &paint_of(p.surface),
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }
    fill_solid_rect(
        pix,
        fr.x + 1,
        fr.y,
        fr.w - 2,
        (1.0 * s).round().max(1.0) as i32,
        p.divider,
    );

    let key_spec = dwrite::FontSpec::mono_medium(10.0 * s);
    let lbl_spec = dwrite::FontSpec::ui(11.0 * s);
    let hints: [(&str, &str); 5] = [
        ("Enter", "贴图"),
        ("Ctrl+C", "复制图"),
        ("Ctrl+Shift+C", "复制文字"),
        ("Shift+Del", "删除"),
        ("Esc", "关闭"),
    ];

    // 若右侧存在轻提示胶囊，先测出其宽度，让左侧快捷键提示不与它重叠
    let toast_spec = dwrite::FontSpec::ui_medium(11.0 * s);
    let toast_box = view.toast.as_ref().map(|t| {
        let (tw, th) = dwrite::measure(&t.text, &toast_spec);
        let pw = tw.ceil() as i32 + (16.0 * s).round() as i32;
        let ph = (22.0 * s).round() as i32;
        (
            t,
            SelRect {
                x: fr.x + fr.w - (PAD_X as f32 * s).round() as i32 - pw,
                y: fr.y + (fr.h - ph) / 2,
                w: pw,
                h: ph,
            },
            tw,
            th,
        )
    });

    let right_limit = toast_box
        .as_ref()
        .map(|(_, r, _, _)| r.x as f32 - 10.0 * s)
        .unwrap_or((fr.x + fr.w) as f32 - PAD_X as f32 * s);

    let mut x = fr.x as f32 + PAD_X as f32 * s;
    let cy = fr.y as f32 + fr.h as f32 * 0.5;
    let cap_h = (18.0 * s).round() as i32;
    for (k, lbl) in hints {
        let (kw, kh) = dwrite::measure(k, &key_spec);
        let (lw, lh) = dwrite::measure(lbl, &lbl_spec);
        let cap_w = kw.ceil() as i32 + (10.0 * s).round() as i32;
        let pair_w = cap_w as f32 + 5.0 * s + lw;
        if x + pair_w > right_limit {
            break;
        }
        let cap_rect = SelRect {
            x: x.round() as i32,
            y: (cy - cap_h as f32 * 0.5).round() as i32,
            w: cap_w,
            h: cap_h,
        };
        rounded_rect(pix, cap_rect, 4.5 * s, p.bg, Some(p.border));
        dwrite::draw(
            pix,
            FPoint::new(
                cap_rect.x as f32 + (cap_rect.w as f32 - kw) * 0.5,
                cap_rect.y as f32 + (cap_rect.h as f32 - kh) * 0.5 - 0.5 * s,
            ),
            k,
            &key_spec,
            p.text,
            tr,
        );
        dwrite::draw(
            pix,
            FPoint::new((cap_rect.x + cap_rect.w) as f32 + 5.0 * s, cy - lh * 0.5 - 0.5 * s),
            lbl,
            &lbl_spec,
            p.text_dim,
            tr,
        );
        x += pair_w + 11.0 * s;
    }

    if let Some((toast, rect, tw, th)) = toast_box {
        let (fill, border, fg) = if toast.is_error {
            (p.error_soft, p.error_border, p.error)
        } else {
            (p.success_soft, p.success_border, p.success)
        };
        rounded_rect(pix, rect, 6.0 * s, fill, Some(border));
        dwrite::draw(
            pix,
            FPoint::new(
                rect.x as f32 + (rect.w as f32 - tw) * 0.5,
                rect.y as f32 + (rect.h as f32 - th) * 0.5 - 0.5 * s,
            ),
            &toast.text,
            &toast_spec,
            fg,
            tr,
        );
    }
}

fn bottom_rounded_path(r: SelRect, radius: f32) -> Option<tiny_skia::Path> {
    let rect = Rect::from_ltrb(r.x as f32, r.y as f32, (r.x + r.w) as f32, (r.y + r.h) as f32)?;
    let rad = radius.min(rect.width() * 0.5).min(rect.height());
    let k = rad * 0.552_284_8;
    let (x0, y0, x1, y1) = (rect.left(), rect.top(), rect.right(), rect.bottom());
    let mut pb = PathBuilder::new();
    pb.move_to(x0, y0);
    pb.line_to(x1, y0);
    pb.line_to(x1, y1 - rad);
    pb.cubic_to(x1, y1 - rad + k, x1 - rad + k, y1, x1 - rad, y1);
    pb.line_to(x0 + rad, y1);
    pb.cubic_to(x0 + rad - k, y1, x0, y1 - rad + k, x0, y1 - rad);
    pb.close();
    pb.finish()
}

fn fill_solid_rect(pix: &mut Pixmap, x: i32, y: i32, w: i32, h: i32, rgba: [u8; 4]) {
    if w <= 0 || h <= 0 {
        return;
    }
    let Some(rect) = Rect::from_xywh(x as f32, y as f32, w as f32, h as f32) else {
        return;
    };
    pix.fill_rect(rect, &paint_of(rgba), Transform::identity(), None);
}

fn draw_cross_icon(pix: &mut Pixmap, cx: f32, cy: f32, arm: f32, stroke_w: f32, rgba: [u8; 4]) {
    let mut pb = PathBuilder::new();
    pb.move_to(cx - arm, cy - arm);
    pb.line_to(cx + arm, cy + arm);
    pb.move_to(cx + arm, cy - arm);
    pb.line_to(cx - arm, cy + arm);
    let Some(path) = pb.finish() else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color_rgba8(rgba[0], rgba[1], rgba[2], rgba[3]);
    paint.anti_alias = true;
    let stroke = Stroke {
        width: stroke_w,
        line_cap: LineCap::Round,
        ..Default::default()
    };
    pix.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
}

fn blend_rgba(base: [u8; 4], over: [u8; 4]) -> [u8; 4] {
    let a = over[3] as u32;
    let inv = 255 - a;
    [
        ((base[0] as u32 * inv + over[0] as u32 * a) / 255) as u8,
        ((base[1] as u32 * inv + over[1] as u32 * a) / 255) as u8,
        ((base[2] as u32 * inv + over[2] as u32 * a) / 255) as u8,
        255,
    ]
}

impl SearchCtx {
    fn layout(&self) -> WindowLayout {
        compute_layout(
            self.scale,
            &self.view.ocr_button_label(),
            &self.view.count_badge_label(),
            !self.view.input.is_empty(),
        )
    }

    fn rebuild_dib(&mut self, w: i32, h: i32) -> bool {
        if w <= 0 || h <= 0 {
            return false;
        }
        unsafe {
            if !self.dib_bmp.0.is_null() {
                let _ = DeleteObject(self.dib_bmp.into());
                self.dib_bmp = Default::default();
            }
            if !self.mem_dc.0.is_null() {
                let _ = DeleteDC(self.mem_dc);
                self.mem_dc = Default::default();
            }
        }
        self.dib_bits = std::ptr::null_mut();
        self.dib_size = (0, 0);
        match create_dib_surface(w as u32, h as u32) {
            Ok((dc, bmp, bits)) => {
                self.mem_dc = dc;
                self.dib_bmp = bmp;
                self.dib_bits = bits;
                self.dib_size = (w, h);
                true
            }
            Err(_) => false,
        }
    }

    fn show_toast(&mut self, text: impl Into<String>, is_error: bool) {
        self.show_toast_for(text, is_error, TOAST_MS);
    }

    fn show_toast_for(&mut self, text: impl Into<String>, is_error: bool, duration_ms: u32) {
        self.view.toast = Some(Toast {
            text: text.into(),
            is_error,
        });
        unsafe {
            let _ = SetTimer(Some(self.hwnd), TIMER_TOAST, duration_ms, None);
        }
    }

    fn reload_entries(&mut self, keep_selection: bool) {
        let keep_name = keep_selection
            .then(|| self.view.selected_entry().map(|e| e.filename.clone()))
            .flatten();
        self.view.now_ms = history::now_unix_ms();
        self.view.entries = history::list_entries();
        self.view
            .thumbs
            .retain(|name, _| self.view.entries.iter().any(|e| e.filename == *name));
        self.view.refilter(keep_name.as_deref());
        let layout = self.layout();
        self.view.clamp_scroll(&layout);
        self.start_thumb_loader();
    }

    fn handle_history_cleared(&mut self) {
        if let Some(job) = self.index_job.take() {
            job.cancel_now();
        }
        self.thumb_loader = None;
        self.undo_deleted.clear();
        self.view.clear_all();
        self.show_toast("截图历史已清空", false);
    }

    /// 异步解码当前缺失的缩略图（永不触发 OCR，关闭窗口或切 DPI 自动取消）。
    fn start_thumb_loader(&mut self) {
        let layout = self.layout();
        let target_w = (layout.thumb_w - 2).max(16) as u32;
        let target_h = (layout.thumb_h - 2).max(16) as u32;
        let missing: Vec<String> = self
            .view
            .entries
            .iter()
            .filter(|e| !self.view.thumbs.contains_key(&e.filename))
            .map(|e| e.filename.clone())
            .collect();
        if missing.is_empty() {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let ready: Arc<Mutex<Vec<(String, Pixmap)>>> = Arc::new(Mutex::new(Vec::new()));
        let cancel_bg = cancel.clone();
        let ready_bg = ready.clone();
        let hwnd_raw = self.hwnd.0 as usize;

        std::thread::spawn(move || {
            let mut pending = 0usize;
            for filename in missing {
                if cancel_bg.load(Ordering::Acquire) {
                    return;
                }
                let Ok(pm) = history::load_shot_pixmap(&filename) else {
                    continue;
                };
                if cancel_bg.load(Ordering::Acquire) {
                    return;
                }
                let (tw, th) = aspect_fit_size(pm.width(), pm.height(), target_w, target_h);
                let Some(thumb) = crate::pin::resample_pixmap(&pm, tw, th) else {
                    continue;
                };
                if let Ok(mut guard) = ready_bg.lock() {
                    guard.push((filename, thumb));
                }
                pending += 1;
                if pending >= 3 {
                    pending = 0;
                    unsafe {
                        let _ = PostMessageW(
                            Some(HWND(hwnd_raw as *mut _)),
                            WM_HISTORY_THUMB_READY,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                }
            }
            if pending > 0 && !cancel_bg.load(Ordering::Acquire) {
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(hwnd_raw as *mut _)),
                        WM_HISTORY_THUMB_READY,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
        });
        self.thumb_loader = Some(ThumbLoader { cancel, ready });
    }

    fn drain_ready_thumbs(&mut self) -> bool {
        let Some(loader) = self.thumb_loader.as_ref() else {
            return false;
        };
        let batch: Vec<(String, Pixmap)> = loader
            .ready
            .lock()
            .map(|mut g| std::mem::take(&mut *g))
            .unwrap_or_default();
        if batch.is_empty() {
            return false;
        }
        for (name, pm) in batch {
            self.view.thumbs.insert(name, pm);
        }
        true
    }

    /// 显式按需点击「补齐 OCR 索引」：顺序运行本地离线 OCR 子进程，按批落盘并增量更新内存列表。
    fn toggle_on_demand_ocr_index(&mut self) {
        if let Some(job) = self.index_job.take() {
            job.cancel_now();
            self.view.indexing_progress = None;
            self.show_toast("已停止 OCR 索引", false);
            return;
        }
        let targets: Vec<String> = self
            .view
            .entries
            .iter()
            .filter(|e| !e.is_ocr_indexed())
            .map(|e| e.filename.clone())
            .collect();
        if targets.is_empty() {
            self.show_toast("全部截图已完成 OCR 索引", false);
            return;
        }
        let total = targets.len();
        let cancel = Arc::new(AtomicBool::new(false));
        let ocr_cancel = OcrCancellationToken::new();
        let state = Arc::new(Mutex::new(IndexJobState {
            done: 0,
            total,
            with_text: 0,
            no_text: 0,
            failed: 0,
            pending_ui: Vec::new(),
            finished: false,
            cancelled: false,
            error: None,
        }));

        let cancel_bg = cancel.clone();
        let ocr_cancel_bg = ocr_cancel.clone();
        let state_bg = state.clone();
        let hwnd_raw = self.hwnd.0 as usize;

        std::thread::spawn(move || {
            let mut done = 0usize;
            let mut with_text = 0usize;
            let mut no_text = 0usize;
            let mut failed = 0usize;
            let mut error: Option<String> = None;
            let mut cancelled = false;
            let mut pending_disk: Vec<(String, String)> = Vec::with_capacity(INDEX_BATCH_SIZE);

            for filename in targets {
                if cancel_bg.load(Ordering::Acquire) || ocr_cancel_bg.is_cancelled() {
                    cancelled = true;
                    break;
                }
                let mut completed_entry: Option<(String, String)> = None;
                match history::load_shot_pixmap(&filename) {
                    Ok(pm) => match crate::ocr::recognize(&pm, &ocr_cancel_bg) {
                        crate::ocr::OcrOutcome::Ready(doc) => {
                            let trimmed = crate::ocr::layout::extract_text(&doc, None, true).trim().to_string();
                            if trimmed.is_empty() {
                                no_text += 1;
                            } else {
                                with_text += 1;
                            }
                            pending_disk.push((filename.clone(), trimmed.clone()));
                            completed_entry = Some((filename, trimmed));
                        }
                        crate::ocr::OcrOutcome::MissingModels(_) => {
                            error = Some("未找到本地离线 OCR 模型".to_string());
                            break;
                        }
                        crate::ocr::OcrOutcome::Failed(_) => {
                            if cancel_bg.load(Ordering::Acquire) || ocr_cancel_bg.is_cancelled() {
                                cancelled = true;
                                break;
                            }
                            failed += 1;
                        }
                    },
                    Err(_) => {
                        failed += 1;
                    }
                }
                done += 1;

                if pending_disk.len() >= INDEX_BATCH_SIZE {
                    if let Err(e) = history::update_entries_ocr_batch(&pending_disk) {
                        error = Some(e);
                        break;
                    }
                    pending_disk.clear();
                }

                if let Ok(mut st) = state_bg.lock() {
                    st.done = done;
                    st.with_text = with_text;
                    st.no_text = no_text;
                    st.failed = failed;
                    if let Some(item) = completed_entry {
                        st.pending_ui.push(item);
                    }
                }
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(hwnd_raw as *mut _)),
                        WM_HISTORY_INDEX_UPDATE,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }

            if !pending_disk.is_empty()
                && let Err(e) = history::update_entries_ocr_batch(&pending_disk)
                && error.is_none()
            {
                error = Some(e);
            }

            if let Ok(mut st) = state_bg.lock() {
                st.done = done;
                st.with_text = with_text;
                st.no_text = no_text;
                st.failed = failed;
                st.finished = true;
                st.cancelled = cancelled || cancel_bg.load(Ordering::Acquire);
                st.error = error;
            }
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(hwnd_raw as *mut _)),
                    WM_HISTORY_INDEX_UPDATE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        });

        self.view.indexing_progress = Some((0, total));
        self.index_job = Some(IndexHandle {
            cancel,
            ocr_cancel,
            state,
        });
    }

    fn handle_index_update(&mut self) {
        let Some(job) = self.index_job.as_ref() else {
            return;
        };
        let snap = job.state.lock().ok().map(|mut s| {
            let updates = std::mem::take(&mut s.pending_ui);
            (
                s.done,
                s.total,
                s.with_text,
                s.no_text,
                s.failed,
                updates,
                s.finished,
                s.cancelled,
                s.error.clone(),
            )
        });
        let Some((done, total, with_text, no_text, failed, updates, finished, cancelled, error)) = snap else {
            return;
        };
        if self.view.apply_in_memory_ocr_updates(&updates) {
            let layout = self.layout();
            self.view.clamp_scroll(&layout);
        }
        if finished {
            self.index_job = None;
            self.view.indexing_progress = None;
            if let Some(err) = error {
                self.show_toast(err, true);
            } else {
                let (msg, is_error) = format_index_summary(with_text, no_text, failed, cancelled);
                self.show_toast(msg, is_error);
            }
        } else {
            self.view.indexing_progress = Some((done, total));
        }
    }

    fn undo_last_delete(&mut self) -> bool {
        let Some(snap) = self.undo_deleted.last() else {
            return false;
        };
        match history::restore_entry(snap.entry.clone(), &snap.png_bytes) {
            Ok(()) => {
                if let Some(snap) = self.undo_deleted.pop() {
                    self.view.restore_entry_in_memory(snap.entry, snap.thumb);
                    let layout = self.layout();
                    self.view.ensure_selected_visible(&layout);
                    self.show_toast("已撤销删除", false);
                }
            }
            Err(e) => {
                self.show_toast(format!("撤销删除失败：{e}"), true);
            }
        }
        true
    }

    fn perform_row_action(&mut self, row: usize, action: CardAction) -> bool {
        let Some(&entry_idx) = self.view.filtered.get(row) else {
            return false;
        };
        let entry = self.view.entries[entry_idx].clone();
        match action {
            CardAction::Pin => {
                match history::load_shot_pixmap(&entry.filename) {
                    Ok(pm) => {
                        let pin_border = Config::load().map(|c| c.pin_border).unwrap_or(true);
                        match crate::pin::create(pm, self.hinstance, PinPosition::Center, None, pin_border) {
                            Ok(_) => {
                                self.close();
                                return true;
                            }
                            Err(e) => self.show_toast(format!("贴图失败：{e}"), true),
                        }
                    }
                    Err(e) => self.show_toast(e, true),
                }
                false
            }
            CardAction::CopyImage => {
                let filename = entry.filename;
                let hwnd_raw = self.hwnd.0 as usize;
                std::thread::spawn(move || {
                    let msg = match history::load_shot_pixmap(&filename)
                        .and_then(|pm| crate::output::copy_to_clipboard(&pm))
                    {
                        Ok(()) => ("已复制图像".to_string(), false),
                        Err(e) => (format!("复制图像失败：{e}"), true),
                    };
                    if let Ok(mut slot) = ASYNC_TOAST.lock() {
                        *slot = Some(msg);
                    }
                    unsafe {
                        let _ = PostMessageW(Some(HWND(hwnd_raw as *mut _)), WM_HISTORY_TOAST, WPARAM(0), LPARAM(0));
                    }
                });
                false
            }
            CardAction::CopyText => {
                let text = entry.ocr_text.trim();
                if text.is_empty() {
                    self.show_toast("该截图尚未识别文字", true);
                    return false;
                }
                match crate::output::copy_text_to_clipboard(text) {
                    Ok(()) => self.show_toast(format!("已复制 {} 字", text.chars().count()), false),
                    Err(e) => self.show_toast(format!("复制文字失败：{e}"), true),
                }
                false
            }
            CardAction::Delete => {
                let backup_bytes = history::read_shot_bytes(&entry.filename).ok();
                match history::delete_entry(&entry.filename) {
                    Ok(()) => {
                        let thumb = self.view.thumbs.remove(&entry.filename);
                        self.view.remove_entry_in_memory(&entry.filename, row);
                        let layout = self.layout();
                        self.view.ensure_selected_visible(&layout);
                        if let Some(png_bytes) = backup_bytes {
                            if self.undo_deleted.len() >= UNDO_STACK_CAP {
                                self.undo_deleted.remove(0);
                            }
                            self.undo_deleted.push(DeletedSnapshot {
                                entry,
                                png_bytes,
                                thumb,
                            });
                            self.show_toast_for("已删除 · Ctrl+Z 撤销", false, TOAST_UNDO_MS);
                        } else {
                            self.show_toast("已删除记录", false);
                        }
                    }
                    Err(e) => self.show_toast(e, true),
                }
                false
            }
        }
    }

    fn sync_ime_pos(&self) {
        let layout = self.layout();
        let input_spec = dwrite::FontSpec::ui(13.2 * self.scale);
        let prefix: String = self.view.input.chars[..self.view.input.caret].iter().collect();
        let prefix_w = measure_advance(&prefix, &input_spec);
        let x = (layout.search_text_x as f32 + prefix_w)
            .min(layout.search_text_max_x as f32)
            .round() as i32;
        let y = layout.search_box.y + layout.search_box.h - (4.0 * self.scale).round() as i32;
        unsafe {
            let h = ImmGetContext(self.hwnd);
            if h.0.is_null() {
                return;
            }
            let cand = CANDIDATEFORM {
                dwIndex: 0,
                dwStyle: CFS_CANDIDATEPOS,
                ptCurrentPos: POINT { x, y },
                rcArea: Default::default(),
            };
            let comp = COMPOSITIONFORM {
                dwStyle: CFS_POINT,
                ptCurrentPos: POINT { x, y },
                rcArea: Default::default(),
            };
            let _ = ImmSetCandidateWindow(h, &cand);
            let _ = ImmSetCompositionWindow(h, &comp);
            let _ = ImmReleaseContext(self.hwnd, h);
        }
    }

    fn on_query_changed(&mut self) {
        let keep = self.view.selected_entry().map(|e| e.filename.clone());
        self.view.refilter(keep.as_deref());
        if self.view.filtered.is_empty() {
            self.view.selected = 0;
            self.view.scroll_y = 0;
        } else {
            let layout = self.layout();
            self.view.ensure_selected_visible(&layout);
        }
        self.sync_ime_pos();
    }

    fn on_dpi_changed(&mut self, wparam: WPARAM, lparam: LPARAM) {
        let hi_dpi = ((wparam.0 >> 16) & 0xFFFF) as u32;
        let dpi = if hi_dpi == 0 { 96 } else { hi_dpi };
        self.scale = scale_for_dpi(self.ui_scale, dpi);
        self.view.hover = None;
        self.view.thumbs.clear();
        let layout = self.layout();
        self.view.clamp_scroll(&layout);
        if !self.rebuild_dib(layout.w, layout.h) {
            return;
        }
        let suggested = (lparam.0 != 0).then(|| unsafe { *(lparam.0 as *const RECT) });
        let (work_area, tx, ty) = if let Some(sug) = suggested {
            let mon_work = unsafe {
                let hmon = MonitorFromRect(&sug, MONITOR_DEFAULTTONEAREST);
                let mut mi = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if !hmon.0.is_null() && GetMonitorInfoW(hmon, &mut mi).as_bool() {
                    mi.rcWork
                } else {
                    window_work_area(self.hwnd)
                }
            };
            (mon_work, sug.left, sug.top)
        } else {
            let mut wr = RECT::default();
            unsafe {
                let _ = GetWindowRect(self.hwnd, &mut wr);
            }
            (window_work_area(self.hwnd), wr.left, wr.top)
        };
        let (nx, ny) = clamp_to_work_area(work_area, tx, ty, layout.w, layout.h);
        self.start_thumb_loader();
        present(self, Some((nx, ny)));
        self.sync_ime_pos();
    }

    fn close(&self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

fn present(ctx: &mut SearchCtx, move_to: Option<(i32, i32)>) {
    if let Some(job) = ctx.index_job.as_ref() {
        ctx.view.indexing_progress = Some(job.progress());
    }
    let Some(pix) = render_window_pixmap(&ctx.view, ctx.palette, ctx.scale) else {
        return;
    };
    let (w, h) = (pix.width() as i32, pix.height() as i32);
    if ctx.dib_size != (w, h) && !ctx.rebuild_dib(w, h) {
        return;
    }
    if ctx.dib_bits.is_null() {
        return;
    }
    convert_rgba_to_bgra(pix.data(), ctx.dib_bits as usize, w, 0, 0, w, h, 1);

    unsafe {
        let hdc_screen = GetDC(None);
        if hdc_screen.0.is_null() {
            return;
        }
        let pt = match move_to {
            Some((x, y)) => POINT { x, y },
            None => {
                let mut wr = RECT::default();
                let _ = GetWindowRect(ctx.hwnd, &mut wr);
                POINT { x: wr.left, y: wr.top }
            }
        };
        let size = SIZE { cx: w, cy: h };
        let pt_src = POINT::default();
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let _ = UpdateLayeredWindow(
            ctx.hwnd,
            Some(hdc_screen),
            Some(&pt as *const POINT),
            Some(&size as *const SIZE),
            Some(ctx.mem_dc),
            Some(&pt_src as *const POINT),
            COLORREF(0),
            Some(&blend as *const BLENDFUNCTION),
            ULW_ALPHA,
        );
        let _ = ReleaseDC(None, hdc_screen);
    }
}

fn ctrl_down() -> bool {
    unsafe { GetKeyState(0x11) as u16 & 0x8000 != 0 }
}

fn shift_down() -> bool {
    unsafe { GetKeyState(0x10) as u16 & 0x8000 != 0 }
}

fn resolve_vk(hwnd: HWND, wparam: WPARAM) -> u32 {
    if wparam.0 as u32 == 0xE5 {
        unsafe { ImmGetVirtualKey(hwnd) }
    } else {
        wparam.0 as u32
    }
}

fn read_ime_string(hwnd: HWND, kind: windows::Win32::UI::Input::Ime::IME_COMPOSITION_STRING) -> String {
    let mut text = String::new();
    unsafe {
        let h = ImmGetContext(hwnd);
        if !h.0.is_null() {
            let len = ImmGetCompositionStringW(h, kind, None, 0);
            if len > 0 {
                let mut buf = vec![0u16; (len / 2) as usize];
                ImmGetCompositionStringW(h, kind, Some(buf.as_mut_ptr() as *mut core::ffi::c_void), len as u32);
                text = String::from_utf16_lossy(&buf);
            }
            let _ = ImmReleaseContext(hwnd, h);
        }
    }
    text
}

/// 格式化批量 OCR 索引完成 / 中止反馈，明确区分含字、无字与失败条数。
fn format_index_summary(with_text: usize, no_text: usize, failed: usize, cancelled: bool) -> (String, bool) {
    let prefix = if cancelled { "已停止索引" } else { "索引完成" };
    if failed > 0 && with_text == 0 && no_text == 0 {
        return (format!("{prefix}：失败 {failed} 条"), true);
    }
    let mut parts = Vec::with_capacity(3);
    if with_text > 0 || (no_text == 0 && failed == 0) {
        parts.push(format!("含字 {with_text}"));
    }
    if no_text > 0 {
        parts.push(format!("无字 {no_text}"));
    }
    if failed > 0 {
        parts.push(format!("失败 {failed}"));
    }
    (format!("{prefix}：{}", parts.join(" · ")), failed > 0)
}

/// 键盘分发结果（纯逻辑，供单测和 `wndproc` 共用）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeyAction {
    None,
    Redraw,
    QueryChanged,
    CloseWindow,
    RunRowAction(CardAction),
    UndoDelete,
    CopyQueryText,
    PasteQueryText,
    CutQueryText,
}

fn decide_key_action(view: &mut SearchView, layout: &WindowLayout, vk: u32, ctrl: bool, shift: bool) -> KeyAction {
    match vk {
        // Esc：先清搜索词并回到输入框焦点，再关窗
        0x1B => {
            view.focus = FocusArea::SearchInput;
            if view.input.clear() {
                KeyAction::QueryChanged
            } else {
                KeyAction::CloseWindow
            }
        }
        // Enter：贴图当前选中项并关闭
        0x0D => {
            if !view.filtered.is_empty() {
                KeyAction::RunRowAction(CardAction::Pin)
            } else {
                KeyAction::None
            }
        }
        // 上下导航与翻页（搜索词为空时将键盘焦点显式切至列表）
        0x26 => {
            view.move_selection(-1, layout);
            if view.input.is_empty() && !view.filtered.is_empty() {
                view.focus = FocusArea::List;
            }
            KeyAction::Redraw
        }
        0x28 => {
            view.move_selection(1, layout);
            if view.input.is_empty() && !view.filtered.is_empty() {
                view.focus = FocusArea::List;
            }
            KeyAction::Redraw
        }
        0x21 => {
            let step = view.page_step(layout);
            view.move_selection(-step, layout);
            if view.input.is_empty() && !view.filtered.is_empty() {
                view.focus = FocusArea::List;
            }
            KeyAction::Redraw
        }
        0x22 => {
            let step = view.page_step(layout);
            view.move_selection(step, layout);
            if view.input.is_empty() && !view.filtered.is_empty() {
                view.focus = FocusArea::List;
            }
            KeyAction::Redraw
        }
        // Ctrl+Z：撤销最近删除的历史截图
        0x5A if ctrl && !shift => KeyAction::UndoDelete,
        // Ctrl+Shift+C：复制选中项 OCR 文字
        0x43 if ctrl && shift => {
            if !view.filtered.is_empty() {
                KeyAction::RunRowAction(CardAction::CopyText)
            } else {
                KeyAction::None
            }
        }
        // Ctrl+C：搜索框无选区时复制选中项图像；有选区时复制选中的搜索词
        0x43 if ctrl => {
            if view.input.has_selection() {
                KeyAction::CopyQueryText
            } else if !view.filtered.is_empty() {
                KeyAction::RunRowAction(CardAction::CopyImage)
            } else {
                KeyAction::None
            }
        }
        0x56 if ctrl => {
            view.focus = FocusArea::SearchInput;
            KeyAction::PasteQueryText
        }
        0x58 if ctrl && view.input.has_selection() => {
            view.focus = FocusArea::SearchInput;
            KeyAction::CutQueryText
        }
        0x41 if ctrl => {
            view.focus = FocusArea::SearchInput;
            view.input.select_all();
            KeyAction::Redraw
        }
        0x08 => {
            view.focus = FocusArea::SearchInput;
            let changed = if ctrl {
                view.input.delete_word_backward()
            } else {
                view.input.backspace()
            };
            if changed {
                KeyAction::QueryChanged
            } else {
                KeyAction::None
            }
        }
        // Shift+Delete：始终删除当前选中历史条目
        // Ctrl+Delete：仅向前删词（绝不删除截图）
        // Delete：仅当搜索词为空且焦点显式在列表时删除选中条目；其余情况仅编辑输入文本
        0x2E => {
            if shift && !ctrl {
                if !view.filtered.is_empty() {
                    KeyAction::RunRowAction(CardAction::Delete)
                } else {
                    KeyAction::None
                }
            } else if ctrl {
                view.focus = FocusArea::SearchInput;
                if view.input.delete_word_forward() {
                    KeyAction::QueryChanged
                } else {
                    KeyAction::None
                }
            } else if view.input.is_empty() && view.focus == FocusArea::List {
                if !view.filtered.is_empty() {
                    KeyAction::RunRowAction(CardAction::Delete)
                } else {
                    KeyAction::None
                }
            } else {
                view.focus = FocusArea::SearchInput;
                if view.input.delete_forward() {
                    KeyAction::QueryChanged
                } else {
                    KeyAction::None
                }
            }
        }
        0x25 => {
            view.focus = FocusArea::SearchInput;
            view.input.move_left(shift);
            KeyAction::Redraw
        }
        0x27 => {
            view.focus = FocusArea::SearchInput;
            view.input.move_right(shift);
            KeyAction::Redraw
        }
        0x24 => {
            view.focus = FocusArea::SearchInput;
            view.input.move_home(shift);
            KeyAction::Redraw
        }
        0x23 => {
            view.focus = FocusArea::SearchInput;
            view.input.move_end(shift);
            KeyAction::Redraw
        }
        _ => KeyAction::None,
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    if msg == WM_NCDESTROY {
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
        if ptr != 0 {
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = KillTimer(Some(hwnd), TIMER_TOAST);
                drop(Box::from_raw(ptr as *mut SearchCtx));
            }
        }
        let _ = ACTIVE_HWND.compare_exchange(hwnd.0 as usize, 0, Ordering::AcqRel, Ordering::Acquire);
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    let Some(ctx) = ctx_from(hwnd) else {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };

    let mouse = |lp: LPARAM| {
        (
            (lp.0 & 0xFFFF) as u16 as i16 as i32,
            ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as i32,
        )
    };

    match msg {
        WM_HISTORY_REFRESH => {
            ctx.reload_entries(true);
            present(ctx, None);
            LRESULT(0)
        }
        WM_HISTORY_THUMB_READY => {
            if ctx.drain_ready_thumbs() {
                present(ctx, None);
            }
            LRESULT(0)
        }
        WM_HISTORY_INDEX_UPDATE => {
            ctx.handle_index_update();
            present(ctx, None);
            LRESULT(0)
        }
        WM_HISTORY_TOAST => {
            if let Ok(mut slot) = ASYNC_TOAST.lock()
                && let Some((text, is_error)) = slot.take()
            {
                ctx.show_toast(text, is_error);
                present(ctx, None);
            }
            LRESULT(0)
        }
        WM_HISTORY_CLEARED => {
            ctx.handle_history_cleared();
            present(ctx, None);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_TOAST => {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_TOAST);
            }
            if ctx.view.toast.take().is_some() {
                present(ctx, None);
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            ctx.on_dpi_changed(wparam, lparam);
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            if theme::is_theme_change(lparam.0 as usize) {
                let next = theme::palette(theme::resolve(ctx.theme_setting));
                if !std::ptr::eq(ctx.palette, next) {
                    ctx.palette = next;
                    present(ctx, None);
                }
            }
            LRESULT(0)
        }
        WM_SETFOCUS => {
            ctx.sync_ime_pos();
            LRESULT(0)
        }
        WM_IME_STARTCOMPOSITION => {
            ctx.sync_ime_pos();
            LRESULT(0)
        }
        WM_IME_COMPOSITION => {
            let flags = lparam.0 as u32;
            let mut dirty = false;
            if flags & GCS_RESULTSTR.0 != 0 {
                let committed = read_ime_string(hwnd, GCS_RESULTSTR);
                ctx.view.input.ime_comp.clear();
                if !committed.is_empty() {
                    ctx.view.focus = FocusArea::SearchInput;
                    ctx.view.input.insert_str(&committed);
                    ctx.on_query_changed();
                }
                dirty = true;
            }
            if flags & GCS_COMPSTR.0 != 0 {
                ctx.view.focus = FocusArea::SearchInput;
                ctx.view.input.ime_comp = read_ime_string(hwnd, GCS_COMPSTR);
                ctx.sync_ime_pos();
                dirty = true;
            }
            if dirty {
                present(ctx, None);
            }
            LRESULT(0)
        }
        WM_IME_ENDCOMPOSITION => {
            if !ctx.view.input.ime_comp.is_empty() {
                ctx.view.input.ime_comp.clear();
                present(ctx, None);
            }
            LRESULT(0)
        }
        WM_CHAR => {
            if ctrl_down() {
                return LRESULT(0);
            }
            let unit = (wparam.0 & 0xFFFF) as u16;
            if ctx.view.input.insert_utf16_unit(unit) {
                ctx.view.focus = FocusArea::SearchInput;
                ctx.on_query_changed();
                present(ctx, None);
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            // 输入法组合期间或原始 VK_PROCESSKEY(0xE5) 直接放行给 IME，不经 resolve_vk 误转实键
            if !ctx.view.input.ime_comp.is_empty() || wparam.0 as u32 == 0xE5 {
                return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
            }
            let vk = resolve_vk(hwnd, wparam);
            let layout = ctx.layout();
            match decide_key_action(&mut ctx.view, &layout, vk, ctrl_down(), shift_down()) {
                KeyAction::None => {}
                KeyAction::Redraw => {
                    ctx.sync_ime_pos();
                    present(ctx, None);
                }
                KeyAction::QueryChanged => {
                    ctx.on_query_changed();
                    present(ctx, None);
                }
                KeyAction::CloseWindow => ctx.close(),
                KeyAction::RunRowAction(act) => {
                    let row = ctx.view.selected;
                    if !ctx.perform_row_action(row, act) {
                        present(ctx, None);
                    }
                }
                KeyAction::UndoDelete => {
                    if ctx.undo_last_delete() {
                        present(ctx, None);
                    }
                }
                KeyAction::CopyQueryText => {
                    if let Some(sel) = ctx.view.input.selected_text() {
                        let _ = crate::output::copy_text_to_clipboard(&sel);
                    }
                }
                KeyAction::PasteQueryText => {
                    if let Some(text) = crate::output::read_text_from_clipboard() {
                        ctx.view.input.insert_str(&text);
                        ctx.on_query_changed();
                        present(ctx, None);
                    }
                }
                KeyAction::CutQueryText => {
                    if let Some(sel) = ctx.view.input.selected_text() {
                        let _ = crate::output::copy_text_to_clipboard(&sel);
                        ctx.view.input.delete_selection();
                        ctx.on_query_changed();
                        present(ctx, None);
                    }
                }
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = (wparam.0 >> 16) as u16 as i16;
            let layout = ctx.layout();
            let step = (36.0 * ctx.scale).round() as i32;
            let prev = ctx.view.scroll_y;
            ctx.view.scroll_y -= (delta as i32 * step) / 120;
            ctx.view.clamp_scroll(&layout);
            if ctx.view.scroll_y != prev {
                let mut pt = POINT::default();
                let mut wr = RECT::default();
                if unsafe { GetCursorPos(&mut pt).is_ok() && GetWindowRect(hwnd, &mut wr).is_ok() } {
                    let (cx, cy) = (pt.x - wr.left, pt.y - wr.top);
                    if cx >= 0 && cy >= 0 && cx < layout.w && cy < layout.h {
                        ctx.view.hover = hit_test(&ctx.view, &layout, ctx.scale, cx, cy);
                    }
                }
                present(ctx, None);
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            if HWND(lparam.0 as *mut _) != hwnd {
                ctx.dragging_scrollbar = false;
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if !ctx.tracking_leave {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                unsafe {
                    let _ = TrackMouseEvent(&mut tme);
                }
                ctx.tracking_leave = true;
            }
            let (x, y) = mouse(lparam);
            let layout = ctx.layout();
            if ctx.dragging_scrollbar {
                if let Some(thumb) = scrollbar_thumb_rect(&ctx.view, &layout) {
                    let travel = (layout.scrollbar_track.h - thumb.h).max(1);
                    let target_top = (y - ctx.scrollbar_drag_offset - layout.scrollbar_track.y).clamp(0, travel);
                    let max_scroll = ctx.view.max_scroll(&layout);
                    let next = ((target_top as f32 / travel as f32) * max_scroll as f32).round() as i32;
                    if next != ctx.view.scroll_y {
                        ctx.view.scroll_y = next;
                        present(ctx, None);
                    }
                }
                return LRESULT(0);
            }
            let next_hover = hit_test(&ctx.view, &layout, ctx.scale, x, y);
            if next_hover != ctx.view.hover {
                ctx.view.hover = next_hover;
                present(ctx, None);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            ctx.tracking_leave = false;
            if ctx.view.hover.take().is_some() {
                present(ctx, None);
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let mut pt = POINT::default();
            let cursor_id = if unsafe { GetCursorPos(&mut pt) }.is_ok() {
                let mut wr = RECT::default();
                unsafe {
                    let _ = GetWindowRect(hwnd, &mut wr);
                }
                let (cx, cy) = (pt.x - wr.left, pt.y - wr.top);
                let layout = ctx.layout();
                if in_rect(layout.search_box, cx, cy)
                    && cx >= layout.search_text_x - 4
                    && cx <= layout.search_text_max_x
                {
                    IDC_IBEAM
                } else if matches!(
                    ctx.view.hover,
                    Some(
                        HoverTarget::CloseWin
                            | HoverTarget::ClearQuery
                            | HoverTarget::OcrButton
                            | HoverTarget::RowAction(_, _)
                    )
                ) {
                    IDC_HAND
                } else {
                    IDC_ARROW
                }
            } else {
                IDC_ARROW
            };
            unsafe {
                if let Ok(h) = LoadCursorW(None, cursor_id) {
                    let _ = SetCursor(Some(h));
                }
            }
            LRESULT(1)
        }
        WM_LBUTTONDOWN => {
            let (x, y) = mouse(lparam);
            let layout = ctx.layout();
            if in_rect(layout.drag_strip, x, y) && !in_rect(layout.close_btn, x, y) {
                unsafe {
                    let _ = ReleaseCapture();
                    let _ = SendMessageW(
                        hwnd,
                        WM_NCLBUTTONDOWN,
                        Some(WPARAM(HTCAPTION as usize)),
                        Some(LPARAM(0)),
                    );
                }
                return LRESULT(0);
            }
            match hit_test(&ctx.view, &layout, ctx.scale, x, y) {
                Some(HoverTarget::CloseWin) => {
                    ctx.close();
                    return LRESULT(0);
                }
                Some(HoverTarget::ClearQuery) => {
                    ctx.view.focus = FocusArea::SearchInput;
                    if ctx.view.input.clear() {
                        ctx.on_query_changed();
                        present(ctx, None);
                    }
                    return LRESULT(0);
                }
                Some(HoverTarget::OcrButton) => {
                    ctx.toggle_on_demand_ocr_index();
                    present(ctx, None);
                    return LRESULT(0);
                }
                Some(HoverTarget::Scrollbar) => {
                    if let Some(thumb) = scrollbar_thumb_rect(&ctx.view, &layout) {
                        ctx.dragging_scrollbar = true;
                        let on_thumb = y >= thumb.y && y < thumb.y + thumb.h;
                        ctx.scrollbar_drag_offset = if on_thumb { y - thumb.y } else { thumb.h / 2 };
                        if !on_thumb {
                            let travel = (layout.scrollbar_track.h - thumb.h).max(1);
                            let target_top = (y - thumb.h / 2 - layout.scrollbar_track.y).clamp(0, travel);
                            let max_scroll = ctx.view.max_scroll(&layout);
                            let next = ((target_top as f32 / travel as f32) * max_scroll as f32).round() as i32;
                            if next != ctx.view.scroll_y {
                                ctx.view.scroll_y = next;
                                present(ctx, None);
                            }
                        }
                        unsafe {
                            let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetCapture(hwnd);
                        }
                    }
                    return LRESULT(0);
                }
                Some(HoverTarget::RowAction(row, act)) => {
                    ctx.view.selected = row;
                    if !ctx.perform_row_action(row, act) {
                        present(ctx, None);
                    }
                    return LRESULT(0);
                }
                Some(HoverTarget::Row(row)) => {
                    ctx.view.selected = row;
                    if ctx.view.input.is_empty() {
                        ctx.view.focus = FocusArea::List;
                    }
                    ctx.view.ensure_selected_visible(&layout);
                    present(ctx, None);
                    return LRESULT(0);
                }
                None => {
                    if in_rect(layout.search_box, x, y) && ctx.view.focus != FocusArea::SearchInput {
                        ctx.view.focus = FocusArea::SearchInput;
                        present(ctx, None);
                    }
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if ctx.dragging_scrollbar {
                ctx.dragging_scrollbar = false;
                unsafe {
                    let _ = ReleaseCapture();
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            let (x, y) = mouse(lparam);
            let layout = ctx.layout();
            if let Some(HoverTarget::Row(row)) = hit_test(&ctx.view, &layout, ctx.scale, x, y) {
                ctx.view.selected = row;
                if !ctx.perform_row_action(row, CardAction::Pin) {
                    present(ctx, None);
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            ctx.close();
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn ctx_from(hwnd: HWND) -> Option<&'static mut SearchCtx> {
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
        if ptr == 0 {
            None
        } else {
            Some(&mut *(ptr as *mut SearchCtx))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{DARK, LIGHT};

    fn sample_entries(now_ms: u64) -> Vec<HistoryEntry> {
        vec![
            HistoryEntry {
                filename: "shot-0001763000500000-0000000005.png".into(),
                unix_ms: now_ms.saturating_sub(25_000),
                width: 1920,
                height: 1080,
                process: "Code".into(),
                title: "history_search.rs - Loupe".into(),
                ocr_text: "Loupe v0.18 截图历史支持 OCR 全文搜索与按需补齐索引，Enter 一键贴图，Ctrl+C 复制原图，Ctrl+Shift+C 复制识别文字。".into(),
                ocr_indexed: true,
            },
            HistoryEntry {
                filename: "shot-0001763000400000-0000000004.png".into(),
                unix_ms: now_ms.saturating_sub(8 * 60_000),
                width: 1280,
                height: 720,
                process: "chrome".into(),
                title: "DirectWrite Mixed-DPI Rendering Notes".into(),
                ocr_text: "WM_DPICHANGED updates scale factor and rebuilds crisp OCR preview thumbnails".into(),
                ocr_indexed: true,
            },
            HistoryEntry {
                filename: "shot-0001763000300000-0000000003.png".into(),
                unix_ms: now_ms.saturating_sub(42 * 60_000),
                width: 1440,
                height: 900,
                process: "WeChat".into(),
                title: "设计评审群".into(),
                ocr_text: String::new(),
                ocr_indexed: false,
            },
            HistoryEntry {
                filename: "shot-0001763000200000-0000000002.png".into(),
                unix_ms: now_ms.saturating_sub(3 * 3_600_000),
                width: 1600,
                height: 960,
                process: "WindowsTerminal".into(),
                title: "cargo test -- output::history".into(),
                ocr_text: "running 12 tests ... OCR index reconciliation passed in 0.04s".into(),
                ocr_indexed: true,
            },
            HistoryEntry {
                filename: "shot-0001763000100000-0000000001.png".into(),
                unix_ms: now_ms.saturating_sub(28 * 3_600_000),
                width: 2560,
                height: 1440,
                process: "Figma".into(),
                title: "Editorial Surface Tokens v0.18".into(),
                ocr_text: String::new(),
                ocr_indexed: false,
            },
        ]
    }

    /// 构造带 UI 块与线条的逼真测试缩略图，供视觉检查验证等比适配和对比度。
    fn mock_thumb(w: u32, h: u32, bg: [u8; 4], bar: [u8; 4], accent: [u8; 4], line: [u8; 4]) -> Pixmap {
        let mut pm = Pixmap::new(w, h).unwrap();
        pm.fill(tiny_skia::Color::from_rgba8(bg[0], bg[1], bg[2], bg[3]));
        fill_solid_rect(&mut pm, 0, 0, w as i32, (h / 5).max(8) as i32, bar);
        fill_solid_rect(&mut pm, 8, (h / 3) as i32, (w / 3) as i32, 6, accent);
        fill_solid_rect(&mut pm, 8, (h / 3 + 12) as i32, (w * 3 / 4) as i32, 4, line);
        fill_solid_rect(&mut pm, 8, (h / 3 + 22) as i32, (w * 3 / 5) as i32, 4, line);
        fill_solid_rect(&mut pm, 8, (h / 3 + 32) as i32, (w * 2 / 3) as i32, 4, line);
        pm
    }

    #[test]
    fn search_input_handles_editing_selection_and_utf16_surrogates() {
        let mut input = SearchInput::default();
        input.insert_str("Hello\n世界");
        assert_eq!(input.text(), "Hello 世界");
        assert_eq!(input.caret, 8);

        input.move_left(true);
        input.move_left(true);
        assert_eq!(input.selected_text().as_deref(), Some("世界"));
        input.insert_str("Loupe");
        assert_eq!(input.text(), "Hello Loupe");

        input.select_all();
        assert_eq!(input.selected_text().as_deref(), Some("Hello Loupe"));
        assert!(input.backspace());
        assert!(input.is_empty());

        // UTF-16 代理对（U+1F50D 🔍 = 0xD83D 0xDD0D）应完整合成单个字符
        assert!(!input.insert_utf16_unit(0xD83D));
        assert!(input.insert_utf16_unit(0xDD0D));
        assert_eq!(input.text(), "🔍");
    }

    #[test]
    fn keyboard_navigation_esc_and_safe_delete_follow_expected_flow() {
        let now = 1_763_000_600_000u64;
        let mut view = SearchView::new(sample_entries(now), now);
        let layout = compute_layout(1.0, &view.ocr_button_label(), &view.count_badge_label(), false);

        // 刚打开时焦点在输入框：搜索词为空时裸按 Delete / Ctrl+Delete 绝不能删图
        assert_eq!(view.focus, FocusArea::SearchInput);
        assert_eq!(
            decide_key_action(&mut view, &layout, 0x2E, false, false),
            KeyAction::None
        );
        assert_eq!(
            decide_key_action(&mut view, &layout, 0x2E, true, false),
            KeyAction::None
        );
        // Shift+Delete 任何时候都能显式删除当前选中项
        assert_eq!(
            decide_key_action(&mut view, &layout, 0x2E, false, true),
            KeyAction::RunRowAction(CardAction::Delete)
        );
        // Ctrl+Z 触发撤销删除
        assert_eq!(
            decide_key_action(&mut view, &layout, 0x5A, true, false),
            KeyAction::UndoDelete
        );

        assert_eq!(view.selected, 0);
        assert_eq!(
            decide_key_action(&mut view, &layout, 0x28, false, false),
            KeyAction::Redraw
        );
        assert_eq!(view.selected, 1);
        assert_eq!(view.focus, FocusArea::List, "空查询按 Down 后焦点应显式切至列表");
        assert_eq!(
            decide_key_action(&mut view, &layout, 0x22, false, false),
            KeyAction::Redraw
        );
        assert_eq!(view.selected, 4);
        assert_eq!(
            decide_key_action(&mut view, &layout, 0x26, false, false),
            KeyAction::Redraw
        );
        assert_eq!(view.selected, 3);

        // 列表显式聚焦且搜索词为空时，Delete 触发删除；Ctrl+C 复制图，Ctrl+Shift+C 复制文字，Enter 贴图
        assert_eq!(
            decide_key_action(&mut view, &layout, 0x2E, false, false),
            KeyAction::RunRowAction(CardAction::Delete)
        );
        assert_eq!(
            decide_key_action(&mut view, &layout, 0x43, true, false),
            KeyAction::RunRowAction(CardAction::CopyImage)
        );
        assert_eq!(
            decide_key_action(&mut view, &layout, 0x43, true, true),
            KeyAction::RunRowAction(CardAction::CopyText)
        );
        assert_eq!(
            decide_key_action(&mut view, &layout, 0x0D, false, false),
            KeyAction::RunRowAction(CardAction::Pin)
        );

        // 有搜索词时：Delete / Ctrl+Delete 只编辑文本，绝不删除历史截图
        view.input.insert_str("hello world");
        view.input.move_home(false);
        assert_eq!(
            decide_key_action(&mut view, &layout, 0x2E, true, false),
            KeyAction::QueryChanged
        );
        assert_eq!(view.input.text(), " world", "Ctrl+Delete 应只删当前词");
        assert_eq!(
            decide_key_action(&mut view, &layout, 0x2E, false, false),
            KeyAction::QueryChanged
        );
        assert_eq!(view.input.text(), "world", "Delete 应只前删单字符");
        // 有搜索词时即使在列表按过 Down，裸 Delete / Ctrl+Delete 仍绝不能删截图
        assert_eq!(
            decide_key_action(&mut view, &layout, 0x28, false, false),
            KeyAction::Redraw
        );
        assert_eq!(
            decide_key_action(&mut view, &layout, 0x2E, true, false),
            KeyAction::QueryChanged
        );
        assert_eq!(view.input.text(), "");
        assert_eq!(view.focus, FocusArea::SearchInput);

        // 有搜索词时：Esc 先清搜索词，再按一次 Esc 才关闭窗口
        view.input.insert_str("OCR");
        assert_eq!(
            decide_key_action(&mut view, &layout, 0x1B, false, false),
            KeyAction::QueryChanged
        );
        assert!(view.input.is_empty());
        assert_eq!(
            decide_key_action(&mut view, &layout, 0x1B, false, false),
            KeyAction::CloseWindow
        );
    }

    #[test]
    fn batch_indexing_in_memory_updates_counters_and_clear_sync_work() {
        let now = 1_763_000_600_000u64;
        let mut view = SearchView::new(sample_entries(now), now);
        assert_eq!(view.unindexed_count(), 2);

        let f_chat = view.entries[2].filename.clone();
        let f_figma = view.entries[4].filename.clone();
        assert!(view.apply_in_memory_ocr_updates(&[
            (f_chat.clone(), String::new()),
            (f_figma.clone(), "Editorial Design Tokens".into()),
        ]));
        assert_eq!(view.unindexed_count(), 0, "无字条目索引后也应从待索引计数扣除");
        assert!(view.entries[2].is_ocr_indexed());
        assert_eq!(view.entries[4].ocr_text, "Editorial Design Tokens");

        assert_eq!(
            format_index_summary(3, 2, 0, false),
            ("索引完成：含字 3 · 无字 2".to_string(), false)
        );
        assert_eq!(
            format_index_summary(2, 1, 1, false),
            ("索引完成：含字 2 · 无字 1 · 失败 1".to_string(), true)
        );
        assert_eq!(
            format_index_summary(0, 0, 2, false),
            ("索引完成：失败 2 条".to_string(), true)
        );
        assert_eq!(
            format_index_summary(1, 1, 0, true),
            ("已停止索引：含字 1 · 无字 1".to_string(), false)
        );

        view.thumbs
            .insert(f_chat, mock_thumb(16, 16, [0, 0, 0, 255], [0; 4], [0; 4], [0; 4]));
        view.clear_all();
        assert!(view.entries.is_empty());
        assert!(view.filtered.is_empty());
        assert!(view.thumbs.is_empty());
    }

    #[test]
    fn title_and_process_highlight_spans_render_cleanly_in_light_and_dark() {
        let now = 1_763_000_600_000u64;
        let mut view = SearchView::new(sample_entries(now), now);
        view.entries[2].title = "OCR 需求评审群".into();
        let tokens = vec!["ocr".to_string(), "wechat".to_string()];
        assert_eq!(find_highlight_spans(&view.entries[2].title, &tokens), vec![(0, 3)]);
        assert_eq!(find_highlight_spans(&view.entries[2].process, &tokens), vec![(0, 6)]);

        view.input.insert_str("WeChat OCR");
        view.refilter(None);
        assert_eq!(view.filtered.len(), 1);
        for pal in [&LIGHT, &DARK] {
            let pm = render_window_pixmap(&view, pal, 1.5).expect("标题与进程高亮渲染应成功");
            assert!(pm.width() > 680 && pm.height() > 520);
        }
    }

    #[test]
    fn layout_invariants_hold_without_overlap_across_dpi_scales() {
        for s in [1.0f32, 1.25, 1.5, 2.0] {
            let layout = compute_layout(s, "补齐 OCR 索引 (12)", "12 / 34", true);
            assert!(
                layout.search_box.x + layout.search_box.w < layout.ocr_btn.x,
                "@{s}x 搜索框与 OCR 按钮不能重叠"
            );
            assert!(
                layout.ocr_btn.x + layout.ocr_btn.w <= layout.card.x + layout.card.w,
                "@{s}x OCR 按钮不能越出卡片右缘"
            );
            let clear = layout.clear_btn.expect("有查询词应存在清除按钮");
            assert!(
                layout.search_text_max_x <= clear.x && clear.x + clear.w < layout.count_pill.x,
                "@{s}x 搜索文字、清除按钮与计数徽章不能重叠"
            );
            assert!(
                layout.list_rect.y + layout.list_rect.h <= layout.footer_rect.y,
                "@{s}x 列表区不能压住底部提示栏"
            );
            let card_rect = SelRect {
                x: layout.card_x_in_list,
                y: layout.item_pad_v,
                w: layout.card_w_in_list,
                h: layout.item_h,
            };
            let actions = compute_card_action_rects(card_rect, s);
            for pair in actions.windows(2) {
                assert!(
                    pair[0].1.x + pair[0].1.w < pair[1].1.x,
                    "@{s}x 卡片动作按钮之间不能重叠"
                );
            }
            assert!(
                actions[0].1.y > card_rect.y + (58.0 * s).round() as i32,
                "@{s}x 动作按钮应位于 OCR 摘要两行下方"
            );
        }
    }

    #[test]
    fn highlight_spans_and_offscreen_render_succeed_in_light_and_dark() {
        let spans = find_highlight_spans("Loupe 支持 OCR 全文搜索与 ocr 索引", &["ocr".into(), "搜索".into()]);
        assert_eq!(spans.len(), 3, "应命中两处大小写不同的 OCR 与一处中文搜索词：{spans:?}");

        let now = 1_763_000_600_000u64;
        let mut view = SearchView::new(sample_entries(now), now);
        view.input.insert_str("OCR");
        view.refilter(None);
        for pal in [&LIGHT, &DARK] {
            let pm = render_window_pixmap(&view, pal, 1.0).expect("渲染应成功");
            assert!(pm.width() > 680 && pm.height() > 520);
            let center = pm.pixel(pm.width() / 2, pm.height() / 2).unwrap();
            assert_eq!(center.alpha(), 255);
        }
    }

    /// 导出 Light / Dark 历史搜索浮窗视觉检查图至 `%TEMP%\loupe-visual-qa\history_search_{light,dark}.png`。
    /// 运行方式：`cargo test history_search_visual_dump -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn history_search_visual_dump() {
        let out_dir = std::env::temp_dir().join("loupe-visual-qa");
        std::fs::create_dir_all(&out_dir).unwrap();

        let now = 1_763_000_600_000u64;
        let scale = 2.0f32;
        let entries = sample_entries(now);

        for (tag, palette, backdrop) in [
            ("light", &LIGHT, [229u8, 226, 218, 255]),
            ("dark", &DARK, [22u8, 22, 21, 255]),
        ] {
            let mut view = SearchView::new(entries.clone(), now);
            // 构造丰富真实态：搜索框有查询词（匹配 3/5），保留 1 条未索引卡片展示「尚未 OCR」与「补齐 OCR 索引」按钮，
            // 同时模拟首条被选中（展示焦点环 + 动作胶囊）并给出顶部匹配高亮。
            view.entries[2].title = "OCR 需求评审群".into();
            view.input.insert_str("OCR");
            view.refilter(None);
            view.selected = 0;
            view.hover = Some(HoverTarget::RowAction(0, CardAction::Pin));
            view.toast = Some(Toast {
                text: "已复制图像".into(),
                is_error: false,
            });

            view.thumbs.insert(
                entries[0].filename.clone(),
                mock_thumb(
                    220,
                    132,
                    [34, 36, 40, 255],
                    [46, 48, 54, 255],
                    [217, 119, 87, 255],
                    [168, 174, 184, 255],
                ),
            );
            view.thumbs.insert(
                entries[1].filename.clone(),
                mock_thumb(
                    220,
                    132,
                    [248, 247, 242, 255],
                    [232, 229, 220, 255],
                    [58, 118, 180, 255],
                    [130, 130, 126, 255],
                ),
            );
            view.thumbs.insert(
                entries[2].filename.clone(),
                mock_thumb(
                    220,
                    132,
                    [242, 245, 240, 255],
                    [216, 228, 214, 255],
                    [76, 154, 96, 255],
                    [140, 152, 142, 255],
                ),
            );
            view.thumbs.insert(
                entries[3].filename.clone(),
                mock_thumb(
                    220,
                    132,
                    [26, 28, 30, 255],
                    [40, 42, 46, 255],
                    [107, 196, 146, 255],
                    [180, 184, 180, 255],
                ),
            );

            let win_pm = render_window_pixmap(&view, palette, scale).expect("渲染历史搜索浮窗");
            let margin = 32u32;
            let mut canvas = Pixmap::new(win_pm.width() + margin * 2, win_pm.height() + margin * 2).unwrap();
            canvas.fill(tiny_skia::Color::from_rgba8(
                backdrop[0],
                backdrop[1],
                backdrop[2],
                backdrop[3],
            ));
            canvas.draw_pixmap(
                margin as i32,
                margin as i32,
                win_pm.as_ref(),
                &PixmapPaint::default(),
                Transform::identity(),
                None,
            );
            let out_path = out_dir.join(format!("history_search_{tag}.png"));
            std::fs::write(&out_path, canvas.encode_png().expect("png 编码")).expect("写入 PNG");
            eprintln!("已输出 {out_path:?}");
        }
    }
}
