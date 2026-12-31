// SPDX-License-Identifier: GPL-3.0-only
//! 长截图预览窗：在视口左侧或右侧的屏幕剩余空间里显示拼接结果的等比缩略图，
//! 并支持直接拖动上下裁切线（横向模式为左右裁切线）做 1px 精度裁剪、滚轮微调与双击归零。
//!
//! 保留 `WS_EX_NOACTIVATE` 不抢目标滚动窗口焦点；缩略图以外区域 alpha=0 自动透传点击，
//! 缩略图与裁切抓手区域可直接悬停与拖动。

#[path = "crop_loupe.rs"]
mod crop_loupe;

use tiny_skia::{Pixmap, Rect, Stroke, Transform};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    DeleteDC, DeleteObject, GetMonitorInfoW, HBITMAP, HDC, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

use crate::editor::Point;
use crate::overlay::geometry::SelRect;
use crate::overlay::shape::{paint_of, rounded_path, rounded_rect};
use crate::overlay::surface::create_dib_surface;
use crate::overlay::ui::Ui;
use crate::render::text as dwrite;
use crate::theme::Palette;

use super::engine::MIN_CROPPED_HEIGHT;
use super::present::{premul_bgra, present_at, shift_down};
use super::session::Session;

/// 预览窗与屏幕边缘 / 视口之间的间距基准值。
const MARGIN_BASE: f32 = 10.0;
/// 预览窗最大宽度基准值。
const MAX_W_BASE: f32 = 240.0;
/// 预览窗最大高度基准值。
const MAX_H_BASE: f32 = 560.0;
/// 最小可用宽度基准值（低于此值不显示预览）。
const MIN_W_BASE: f32 = 120.0;
/// 预览窗最小高度基准值。
const MIN_H_BASE: f32 = 120.0;
/// 内容内边距基准值（为顶部/底部裁切抓手胶囊留足空间避免裁切）。
const PAD_BASE: f32 = 10.0;
/// 裁切线命中容差基准值（像素，±8px）。
const EDGE_HIT_BASE: f32 = 8.0;
/// 鼠标移出窗口消息（与 `events.rs` 一致）。
const WM_MOUSELEAVE: u32 = 0x02A3;
/// 键盘热键或菜单触发裁切后，隐藏 1:1 放大镜的一次性定时器 ID。
const TIMER_LOUPE_HIDE: usize = 0x5101;
/// 键盘/菜单触发裁切后 1:1 放大镜的短时停留时长（毫秒，到时立即 `KillTimer` 零常驻）。
const LOUPE_NUDGE_MS: u32 = 1200;

/// 预览窗向主状态条发送的自定义消息：直接设置顶/底裁剪像素值。
/// `wparam`: `0 = Top, 1 = Bottom`，`lparam`: 目标裁剪像素值。
pub(super) const WM_APP_CROP_SET: u32 = WM_APP + 12;
/// 预览窗向主状态条发送的自定义消息：按增量微调顶/底裁剪像素值。
/// `wparam`: `0 = Top, 1 = Bottom`，`lparam`: 有符号增量（i32 as isize）。
pub(super) const WM_APP_CROP_DELTA: u32 = WM_APP + 13;
/// 预览窗悬停或拖拽态变化时请求主状态条触发一次预览重绘。
pub(super) const WM_APP_PREVIEW_REDRAW: u32 = WM_APP + 14;

/// 窗口类名。
const CLASS: windows::core::PCWSTR = w!("loupe.longshot.preview");

/// 预览窗可拖拽的裁剪边（纵向为上/下，横向为左/右）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CropEdge {
    Top,
    Bottom,
}

impl CropEdge {
    pub(super) fn to_wparam(self) -> WPARAM {
        WPARAM(match self {
            Self::Top => 0,
            Self::Bottom => 1,
        })
    }

    pub(super) fn from_wparam(wp: WPARAM) -> Self {
        if wp.0 == 0 { Self::Top } else { Self::Bottom }
    }
}

/// 当前绘制到预览窗中的缩略图几何与画布裁剪快照（用于鼠标命中与坐标换算）。
#[derive(Debug, Clone, Copy, Default)]
pub struct ThumbMetrics {
    pub dx: i32,
    pub dy: i32,
    pub tw: i32,
    pub th: i32,
    pub total_h: u32,
    pub crop_top: u32,
    pub crop_bottom: u32,
    pub horizontal: bool,
}

/// 计算指定裁剪边在预览窗客户区内的主轴像素位置（纵向为 Y，横向为 X）。
pub fn seam_pos(m: &ThumbMetrics, edge: CropEdge) -> f32 {
    if m.total_h == 0 || m.tw <= 0 || m.th <= 0 {
        return 0.0;
    }
    let (origin, span) = if m.horizontal {
        (m.dx as f32, m.tw as f32)
    } else {
        (m.dy as f32, m.th as f32)
    };
    match edge {
        CropEdge::Top => origin + (m.crop_top as f32 / m.total_h as f32) * span,
        CropEdge::Bottom => origin + span - (m.crop_bottom as f32 / m.total_h as f32) * span,
    }
}

/// 命中裁切线（±8px 经 DPI 缩放）：双线距离都落入容差时取更近的一侧。
pub fn hit_crop_edge(m: &ThumbMetrics, mx: i32, my: i32, ui: Ui) -> Option<CropEdge> {
    if m.total_h == 0 || m.tw <= 0 || m.th <= 0 {
        return None;
    }
    let hit_r = ui.f(EDGE_HIT_BASE).max(6.0);
    let cross_pad = ui.px(6.0);
    let in_cross = if m.horizontal {
        my >= m.dy - cross_pad && my <= m.dy + m.th + cross_pad
    } else {
        mx >= m.dx - cross_pad && mx <= m.dx + m.tw + cross_pad
    };
    if !in_cross {
        return None;
    }
    let pos = if m.horizontal { mx as f32 } else { my as f32 };
    let d_top = (pos - seam_pos(m, CropEdge::Top)).abs();
    let d_bot = (pos - seam_pos(m, CropEdge::Bottom)).abs();
    let hit_top = d_top <= hit_r;
    let hit_bot = d_bot <= hit_r;
    match (hit_top, hit_bot) {
        (true, true) => Some(if d_top <= d_bot {
            CropEdge::Top
        } else {
            CropEdge::Bottom
        }),
        (true, false) => Some(CropEdge::Top),
        (false, true) => Some(CropEdge::Bottom),
        (false, false) => None,
    }
}

/// 命中裁切线或其已裁阴影带（供滚轮微调与双击归零使用）。
pub fn hit_crop_band(m: &ThumbMetrics, mx: i32, my: i32, ui: Ui) -> Option<CropEdge> {
    if let Some(edge) = hit_crop_edge(m, mx, my, ui) {
        return Some(edge);
    }
    if m.total_h == 0 || m.tw <= 0 || m.th <= 0 {
        return None;
    }
    if mx < m.dx || mx > m.dx + m.tw || my < m.dy || my > m.dy + m.th {
        return None;
    }
    let pos = if m.horizontal { mx as f32 } else { my as f32 };
    if m.crop_top > 0 && pos <= seam_pos(m, CropEdge::Top) {
        return Some(CropEdge::Top);
    }
    if m.crop_bottom > 0 && pos >= seam_pos(m, CropEdge::Bottom) {
        return Some(CropEdge::Bottom);
    }
    None
}

/// 把预览窗内的拖拽坐标映射为原分辨率画布上的裁剪像素值（1px 精度，保底 32px 可见）。
pub fn preview_pos_to_crop(m: &ThumbMetrics, edge: CropEdge, mx: i32, my: i32) -> u32 {
    if m.total_h == 0 || m.tw <= 0 || m.th <= 0 {
        return 0;
    }
    let (origin, span, pos) = if m.horizontal {
        (m.dx as f32, m.tw as f32, mx as f32)
    } else {
        (m.dy as f32, m.th as f32, my as f32)
    };
    let raw_ratio = match edge {
        CropEdge::Top => (pos - origin) / span,
        CropEdge::Bottom => (origin + span - pos) / span,
    };
    let raw_px = (raw_ratio.clamp(0.0, 1.0) * m.total_h as f32).round() as u32;
    let max_trim = m.total_h.saturating_sub(MIN_CROPPED_HEIGHT);
    let other = match edge {
        CropEdge::Top => m.crop_bottom,
        CropEdge::Bottom => m.crop_top,
    };
    raw_px.min(max_trim.saturating_sub(other))
}

/// 预览窗裁剪区滚轮微调步长（常规 ±4px，Shift+滚轮 ±1px，方向贴合裁切线物理移动）。
pub fn wheel_crop_delta(edge: CropEdge, wheel_delta: i16, shift: bool) -> i32 {
    if wheel_delta == 0 {
        return 0;
    }
    let step = if shift { 1 } else { 4 };
    match edge {
        // 顶/左裁切线：向下滚（wheel < 0）使裁切线内移（增加裁剪），向上滚减少裁剪
        CropEdge::Top => {
            if wheel_delta < 0 {
                step
            } else {
                -step
            }
        }
        // 底/右裁切线：向上滚（wheel > 0）使裁切线内移（增加裁剪），向下滚减少裁剪
        CropEdge::Bottom => {
            if wheel_delta > 0 {
                step
            } else {
                -step
            }
        }
    }
}

/// 计算光标沿次轴在缩略图上的归一化聚焦位置 `[0.0, 1.0]`（纵向取 X，横向取 Y），
/// 供 1:1 裁切放大镜对宽图或高图做实时平移巡检。
pub fn focus_frac_from_pos(m: &ThumbMetrics, mx: i32, my: i32) -> f32 {
    if m.tw <= 0 || m.th <= 0 {
        return 0.5;
    }
    let raw = if m.horizontal {
        (my - m.dy) as f32 / m.th as f32
    } else {
        (mx - m.dx) as f32 / m.tw as f32
    };
    raw.clamp(0.0, 1.0)
}

/// 将 `focus_frac` 量化到约 2px 缩略图步长，兼顾宽图平移顺滑度与重绘去抖。
fn focus_bucket(m: &ThumbMetrics, focus_frac: f32) -> i32 {
    let span = if m.horizontal { m.th } else { m.tw }.max(1);
    let steps = (span as f32 / 2.0).round().max(1.0);
    (focus_frac.clamp(0.0, 1.0) * steps).round() as i32
}

fn current_crop_for_edge(m: &ThumbMetrics, edge: CropEdge) -> u32 {
    match edge {
        CropEdge::Top => m.crop_top,
        CropEdge::Bottom => m.crop_bottom,
    }
}

fn max_crop_for_edge(m: &ThumbMetrics, edge: CropEdge) -> u32 {
    let max_trim = m.total_h.saturating_sub(MIN_CROPPED_HEIGHT);
    let other = match edge {
        CropEdge::Top => m.crop_bottom,
        CropEdge::Bottom => m.crop_top,
    };
    max_trim.saturating_sub(other)
}

fn drag_axis_pos(m: &ThumbMetrics, mx: i32, my: i32) -> i32 {
    if m.horizontal { mx } else { my }
}

/// 裁切线拖拽一步的纯状态计算：
/// - 常规态按缩略图比例映射（若中途曾启用 Shift，则从切出锚点按比例顺滑接续，零跳变）；
/// - 按住 `Shift` 时切换为 1:1 逐像素精调（鼠标移动 1px 对应原图裁剪 1px）；
/// - `Shift` 开/关状态切换时自动以当前 `(last_drag_pos, cur_crop)` 重设锚点，零跳变；
/// - 撞到 0 或保底上限边界后刷新锚点，反向拖动立即响应无死区。
#[allow(clippy::too_many_arguments)]
pub fn compute_drag_crop(
    m: &ThumbMetrics,
    edge: CropEdge,
    mx: i32,
    my: i32,
    last_drag_pos: i32,
    prev_shift: bool,
    now_shift: bool,
    anchor: Option<(i32, u32)>,
) -> (u32, Option<(i32, u32)>) {
    if m.total_h == 0 || m.tw <= 0 || m.th <= 0 {
        return (0, None);
    }
    let pos = drag_axis_pos(m, mx, my);
    let max_crop = max_crop_for_edge(m, edge);
    let cur_crop = current_crop_for_edge(m, edge).min(max_crop);
    let dir: i64 = match edge {
        CropEdge::Top => 1,
        CropEdge::Bottom => -1,
    };

    let active_anchor = if now_shift != prev_shift {
        Some((last_drag_pos, cur_crop))
    } else {
        anchor
    };

    if now_shift {
        let (a_pos, a_crop) = active_anchor.unwrap_or((pos, cur_crop));
        let delta = i64::from(pos - a_pos) * dir;
        let raw = i64::from(a_crop) + delta;
        let clamped = raw.clamp(0, i64::from(max_crop)) as u32;
        let next_anchor = if raw < 0 || raw > i64::from(max_crop) {
            Some((pos, clamped))
        } else {
            Some((a_pos, a_crop))
        };
        (clamped, next_anchor)
    } else if let Some((a_pos, a_crop)) = active_anchor {
        let span = if m.horizontal { m.tw } else { m.th }.max(1) as f64;
        let delta = i64::from(pos - a_pos) * dir;
        let scaled = (delta as f64 * (f64::from(m.total_h) / span)).round() as i64;
        let raw = i64::from(a_crop) + scaled;
        let clamped = raw.clamp(0, i64::from(max_crop)) as u32;
        let next_anchor = if raw < 0 || raw > i64::from(max_crop) {
            Some((pos, clamped))
        } else {
            Some((a_pos, a_crop))
        };
        (clamped, next_anchor)
    } else {
        (preview_pos_to_crop(m, edge, mx, my), None)
    }
}

/// 判定非悬停/拖拽态下是否由键盘热键（K/J）或菜单触发了单边裁剪微调。
/// 返回 `Some(Some(edge))` 表示需要短暂弹出该边放大镜，`Some(None)` 表示清空，
/// `None` 表示维持当前短暂展示态不变。
fn detect_nudge_edge(
    prev_crop: (u32, u32),
    crop: (u32, u32),
    prev_h: u32,
    h: u32,
    prev_horizontal: bool,
    horizontal: bool,
) -> Option<Option<CropEdge>> {
    if h == 0 || prev_crop == (u32::MAX, u32::MAX) || horizontal != prev_horizontal {
        return Some(None);
    }
    if prev_h != u32::MAX && h < prev_h {
        return None;
    }
    match (crop.0 != prev_crop.0, crop.1 != prev_crop.1) {
        (true, false) => Some(Some(CropEdge::Top)),
        (false, true) => Some(Some(CropEdge::Bottom)),
        (true, true) => Some(None),
        (false, false) => None,
    }
}

fn seam_screen_pos(preview_x: i32, preview_y: i32, m: &ThumbMetrics, edge: CropEdge) -> (i32, i32) {
    let seam = seam_pos(m, edge).round() as i32;
    if m.horizontal {
        (preview_x + seam, preview_y + m.dy + m.th / 2)
    } else {
        (preview_x + m.dx + m.tw / 2, preview_y + seam)
    }
}

struct PreviewInteract {
    owner_hwnd: HWND,
    ui: Ui,
    metrics: ThumbMetrics,
    hover_edge: Option<CropEdge>,
    dragging: Option<CropEdge>,
    /// 次轴聚焦归一化位置 `[0.0, 1.0]`，默认居中 `0.5`。
    focus_frac: f32,
    /// 拖拽期间 Shift 1:1 逐像素精调是否激活。
    shift_fine: bool,
    /// 拖拽锚点 `(mouse_axis_px, crop_px)`，用于 Shift 开关无缝零跳变衔接。
    fine_anchor: Option<(i32, u32)>,
    /// 拖拽期间最近一次光标主轴坐标。
    last_drag_pos: i32,
    /// 键盘热键或菜单触发的单边短暂放大镜展示边（1.2s 后一次性定时器清除）。
    nudge_edge: Option<CropEdge>,
}

/// 预览窗。
pub struct Preview {
    hwnd: HWND,
    hinstance: HINSTANCE,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    /// 内容内边距（按 DPI 缩放）。
    pad: i32,
    mem_dc: HDC,
    dib_bmp: HBITMAP,
    dib_bits: *mut u8,
    palette: &'static Palette,
    /// 与窗口过程共享的交互状态（固定堆地址，由 `GWLP_USERDATA` 指向）。
    interact: Box<PreviewInteract>,
    /// 1:1 全分辨率裁切放大镜（按需懒创建，非激活时隐藏，随预览窗销毁）。
    loupe: Option<crop_loupe::CropLoupe>,
    /// 上次绘制时的拼接高度（未变化则跳过重绘）。
    last_h: u32,
    /// 上次绘制时的手动上下裁剪量（裁剪变化时需重绘阴影带）。
    last_crop: (u32, u32),
    /// 上次绘制时的横向模式状态（切换方向时需重绘）。
    last_horizontal: bool,
    /// 上次绘制时的激活裁切边（悬停、拖拽或键盘微调态变化时需重绘抓手与放大镜）。
    last_active_edge: Option<CropEdge>,
    /// 上次绘制时的次轴平移量化桶（约 2px 步长）。
    last_focus_bucket: i32,
    /// 上次绘制时的 Shift 1:1 精调标记。
    last_shift_fine: bool,
}

impl Preview {
    /// 计算预览窗矩形（屏幕坐标）：优先视口右侧，其次左侧；剩余宽度不足返回 None。
    pub fn layout(vp: SelRect, screen: SelRect, ui: Ui) -> Option<SelRect> {
        let margin = ui.px(MARGIN_BASE);
        let (max_w, max_h, min_w, min_h) = (
            ui.px(MAX_W_BASE),
            ui.px(MAX_H_BASE),
            ui.px(MIN_W_BASE),
            ui.px(MIN_H_BASE),
        );
        let right = screen.x + screen.w - (vp.x + vp.w) - margin * 2;
        let left = vp.x - screen.x - margin * 2;
        // 宽度已定，再算左边位置：左侧时右缘贴视口左边缘
        let w = right.max(left).min(max_w);
        let (x, w) = if right >= left {
            (vp.x + vp.w + margin, w)
        } else {
            (vp.x - margin - w, w)
        };
        if w < min_w {
            return None;
        }
        let screen_h = (screen.h - margin * 2).max(min_h);
        let h = vp.h.clamp(min_h, max_h).min(screen_h);
        // 底边与视口底边对齐；超出屏幕时夹回屏幕内
        let y = (vp.y + vp.h - h)
            .min(screen.y + screen.h - margin - h)
            .max(screen.y + margin);
        Some(SelRect { x, y, w, h })
    }

    /// 按视口位置创建预览窗（放不下时返回 None，长截图照常进行）。
    pub fn spawn(
        vp: SelRect,
        owner_hwnd: HWND,
        hinstance: HINSTANCE,
        palette: &'static Palette,
        ui: Ui,
    ) -> Option<Self> {
        let rect = Self::layout(vp, monitor_rect_for_viewport(vp), ui)?;
        let (mem_dc, dib_bmp, dib_bits) = create_dib_surface(rect.w as u32, rect.h as u32).ok()?;
        unsafe {
            let wc = WNDCLASSW {
                style: CS_DBLCLKS,
                lpfnWndProc: Some(preview_wndproc),
                hInstance: hinstance,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: CLASS,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                // LAYERED：UpdateLayeredWindow 提交带透明底的缩略图（alpha=0 区域天然透传点击）；
                // NOACTIVATE：拖动裁切抓手时不抢目标滚动窗口的焦点。
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                CLASS,
                w!("长截图预览"),
                WS_POPUP,
                rect.x,
                rect.y,
                rect.w,
                rect.h,
                None,
                None,
                Some(hinstance),
                None,
            )
            .ok()?;
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
            let mut interact = Box::new(PreviewInteract {
                owner_hwnd,
                ui,
                metrics: ThumbMetrics::default(),
                hover_edge: None,
                dragging: None,
                focus_frac: 0.5,
                shift_fine: false,
                fine_anchor: None,
                last_drag_pos: 0,
                nudge_edge: None,
            });
            let ptr = (&mut *interact as *mut PreviewInteract) as isize;
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr);
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                rect.x,
                rect.y,
                rect.w,
                rect.h,
                SWP_SHOWWINDOW | SWP_NOACTIVATE,
            );
            Some(Self {
                hwnd,
                hinstance,
                x: rect.x,
                y: rect.y,
                w: rect.w,
                h: rect.h,
                pad: ui.px(PAD_BASE),
                mem_dc,
                dib_bmp,
                dib_bits,
                palette,
                interact,
                loupe: None,
                // 初值取 MAX：首帧即使高度为 0 也要先提交一次，否则窗口不显示
                last_h: u32::MAX,
                last_crop: (u32::MAX, u32::MAX),
                last_horizontal: false,
                last_active_edge: None,
                last_focus_bucket: i32::MIN,
                last_shift_fine: false,
            })
        }
    }

    /// 绑定主状态条句柄（当预览窗早于状态条创建时调用）。
    pub fn set_owner(&mut self, owner_hwnd: HWND) {
        self.interact.owner_hwnd = owner_hwnd;
    }

    /// 视口平移或缩放后重新布局预览窗；若屏幕两侧空间不足则返回 `false` 供调用方收起预览。
    pub fn reposition(&mut self, vp: SelRect, ui: Ui) -> bool {
        let Some(rect) = Self::layout(vp, monitor_rect_for_viewport(vp), ui) else {
            return false;
        };
        self.x = rect.x;
        self.y = rect.y;
        self.pad = ui.px(PAD_BASE);
        self.interact.ui = ui;
        if rect.w != self.w || rect.h != self.h {
            let Ok((dc, bmp, bits)) = create_dib_surface(rect.w as u32, rect.h as u32) else {
                return false;
            };
            unsafe {
                if !self.mem_dc.0.is_null() {
                    let _ = DeleteDC(self.mem_dc);
                }
                if !self.dib_bmp.0.is_null() {
                    let _ = DeleteObject(self.dib_bmp.into());
                }
            }
            self.mem_dc = dc;
            self.dib_bmp = bmp;
            self.dib_bits = bits;
            self.w = rect.w;
            self.h = rect.h;
        }
        // 强制下次 `update` 刷新像素与窗口位置
        self.last_h = u32::MAX;
        true
    }

    /// 重绘预览：居中的等比缩略图 + 手动裁剪遮罩带 + 交互式裁切抓手，并同步 1:1 裁切放大镜。
    pub fn update(&mut self, session: &Session) {
        let h = session.height();
        let crop = (session.crop_top(), session.crop_bottom());
        let horizontal = session.horizontal();

        // 拖拽期间若鼠标静止但按住/松开 Shift，同步刷新锚点与 1px 精调徽标
        if let Some(edge) = self.interact.dragging {
            let now_shift = shift_down();
            if now_shift != self.interact.shift_fine {
                let cur_crop = match edge {
                    CropEdge::Top => crop.0,
                    CropEdge::Bottom => crop.1,
                };
                self.interact.fine_anchor = Some((self.interact.last_drag_pos, cur_crop));
                self.interact.shift_fine = now_shift;
            }
        }

        let pointer_edge = self.interact.dragging.or(self.interact.hover_edge);
        if pointer_edge.is_some() || h == 0 {
            if self.interact.nudge_edge.take().is_some() && !self.hwnd.0.is_null() {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), TIMER_LOUPE_HIDE);
                }
            }
        } else if let Some(next_nudge) =
            detect_nudge_edge(self.last_crop, crop, self.last_h, h, self.last_horizontal, horizontal)
        {
            self.interact.nudge_edge = next_nudge;
            if !self.hwnd.0.is_null() {
                unsafe {
                    if next_nudge.is_some() {
                        let _ = SetTimer(Some(self.hwnd), TIMER_LOUPE_HIDE, LOUPE_NUDGE_MS, None);
                    } else {
                        let _ = KillTimer(Some(self.hwnd), TIMER_LOUPE_HIDE);
                    }
                }
            }
        }

        let active_edge = pointer_edge.or(self.interact.nudge_edge);
        let shift_fine = self.interact.dragging.is_some() && self.interact.shift_fine;
        let pre_focus_bucket = focus_bucket(&self.interact.metrics, self.interact.focus_frac);

        let preview_dirty = h != self.last_h
            || crop != self.last_crop
            || horizontal != self.last_horizontal
            || active_edge != self.last_active_edge;
        let loupe_dirty = preview_dirty
            || (active_edge.is_some()
                && (pre_focus_bucket != self.last_focus_bucket || shift_fine != self.last_shift_fine));
        if !preview_dirty && !loupe_dirty {
            return;
        }

        if preview_dirty {
            // 不铺底板：Pixmap 新分配即为全透明，只画缩略图与抓手
            let Some(mut pixmap) = Pixmap::new(self.w as u32, self.h as u32) else {
                return;
            };
            let inner_w = (self.w - self.pad * 2).max(1) as u32;
            let inner_h = (self.h - self.pad * 2).max(1) as u32;
            if let Some(thumb) = session.thumbnail(inner_w, inner_h) {
                let (tw, th) = (thumb.width() as i32, thumb.height() as i32);
                let dx = (self.w - tw) / 2;
                // 缩略图底部与窗口底部对齐：图的底端即拼接进度末端
                let dy = self.h - self.pad - th;
                let metrics = ThumbMetrics {
                    dx,
                    dy,
                    tw,
                    th,
                    total_h: h,
                    crop_top: crop.0,
                    crop_bottom: crop.1,
                    horizontal,
                };
                self.interact.metrics = metrics;
                // 在缩略图边缘外扩 6px 的 alpha=1 隐形命中带，确保鼠标停在裁切边外侧数像素也能顺利命中抓手
                draw_edge_hit_apron(&mut pixmap, &metrics);
                pixmap.draw_pixmap(
                    dx,
                    dy,
                    thumb.as_ref(),
                    &tiny_skia::PixmapPaint::default(),
                    Transform::identity(),
                    None,
                );
                // 手动裁剪阴影带：纵向画上下带，横向画左右带
                draw_crop_bands(
                    &mut pixmap,
                    dx,
                    dy,
                    tw,
                    th,
                    h,
                    crop.0,
                    crop.1,
                    horizontal,
                    self.palette.accent,
                );
                // 1px 边框：围在缩略图外侧，随缩略图尺寸同步变化（图越长越窄）
                let outline = SelRect {
                    x: dx - 1,
                    y: dy - 1,
                    w: tw + 2,
                    h: th + 2,
                };
                if let Some(path) = rounded_path(outline, 4.0) {
                    let stroke = Stroke {
                        width: 1.0,
                        ..Default::default()
                    };
                    pixmap.stroke_path(
                        &path,
                        &paint_of(self.palette.border),
                        &stroke,
                        Transform::identity(),
                        None,
                    );
                }
                // 悬停、拖拽或键盘微调裁切边时，在裁切线中央绘制暖陶土胶囊抓手 + 实时裁剪像素读数
                if let Some(edge) = active_edge {
                    draw_crop_handle_overlay(&mut pixmap, &metrics, edge, self.interact.ui, self.palette);
                }
            } else {
                self.interact.metrics = ThumbMetrics::default();
            }
            // RGBA（premultiplied）→ BGRA 写入 DIB，再原子提交位置与像素
            let bgra = premul_bgra(pixmap.data());
            unsafe {
                std::ptr::copy_nonoverlapping(bgra.as_ptr(), self.dib_bits, bgra.len());
                present_at(self.hwnd, self.mem_dc, self.x, self.y, self.w, self.h);
            }
        }

        let post_focus_bucket = focus_bucket(&self.interact.metrics, self.interact.focus_frac);
        self.last_h = h;
        self.last_crop = crop;
        self.last_horizontal = horizontal;
        self.last_active_edge = active_edge;
        self.last_focus_bucket = post_focus_bucket;
        self.last_shift_fine = shift_fine;

        // 同步 1:1 全分辨率裁切放大镜（激活且画布非空时懒创建并展示，失活立刻隐藏）
        if let Some(edge) = active_edge
            && h > 0
            && self.interact.metrics.tw > 0
            && self.interact.metrics.th > 0
        {
            if self.loupe.is_none() {
                self.loupe = crop_loupe::CropLoupe::spawn(self.hinstance);
            }
            if let Some(loupe) = self.loupe.as_mut() {
                let preview_rect = SelRect {
                    x: self.x,
                    y: self.y,
                    w: self.w,
                    h: self.h,
                };
                let seam = seam_screen_pos(self.x, self.y, &self.interact.metrics, edge);
                loupe.show(
                    session,
                    edge,
                    preview_rect,
                    seam,
                    self.interact.focus_frac,
                    shift_fine,
                    self.interact.ui,
                    self.palette,
                );
            }
        } else if let Some(loupe) = self.loupe.as_mut() {
            loupe.hide();
        }
    }
}

/// 在缩略图两条裁切边外侧绘制不可见的 alpha=1 命中延展带，让分层窗口在边缘外 ±6px 也能收到鼠标消息。
fn draw_edge_hit_apron(pixmap: &mut Pixmap, m: &ThumbMetrics) {
    let apron = paint_of([0, 0, 0, 1]);
    let w = pixmap.width() as f32;
    let h = pixmap.height() as f32;
    let pad = 6.0f32;
    let rect = if m.horizontal {
        Rect::from_ltrb(
            (m.dx as f32 - pad).max(0.0),
            (m.dy as f32 - 2.0).max(0.0),
            ((m.dx + m.tw) as f32 + pad).min(w),
            ((m.dy + m.th) as f32 + 2.0).min(h),
        )
    } else {
        Rect::from_ltrb(
            (m.dx as f32 - 2.0).max(0.0),
            (m.dy as f32 - pad).max(0.0),
            ((m.dx + m.tw) as f32 + 2.0).min(w),
            ((m.dy + m.th) as f32 + pad).min(h),
        )
    };
    if let Some(r) = rect {
        pixmap.fill_rect(r, &apron, Transform::identity(), None);
    }
}

/// 在悬停或拖拽的裁切边上绘制暖陶土胶囊抓手与实时像素徽标。
fn draw_crop_handle_overlay(pixmap: &mut Pixmap, m: &ThumbMetrics, edge: CropEdge, ui: Ui, p: &Palette) {
    let seam = seam_pos(m, edge);
    let accent = paint_of(p.accent);
    // 2px 强调裁切线，拖到 0px 时也能看清操作边
    if m.horizontal {
        let lx = seam.round().clamp(m.dx as f32, (m.dx + m.tw - 1) as f32);
        if let Some(r) = Rect::from_xywh(lx - 0.5, m.dy as f32, 2.0, m.th as f32) {
            pixmap.fill_rect(r, &accent, Transform::identity(), None);
        }
    } else {
        let ly = seam.round().clamp(m.dy as f32, (m.dy + m.th - 1) as f32);
        if let Some(r) = Rect::from_xywh(m.dx as f32, ly - 0.5, m.tw as f32, 2.0) {
            pixmap.fill_rect(r, &accent, Transform::identity(), None);
        }
    }

    // 居中暖陶土胶囊抓手
    let grip_long = ui.px(28.0).min(if m.horizontal { m.th } else { m.tw }.max(12));
    let grip_short = ui.px(6.0).max(5);
    let grip = if m.horizontal {
        SelRect {
            x: (seam.round() as i32 - grip_short / 2).clamp(1, (pixmap.width() as i32 - grip_short - 1).max(1)),
            y: m.dy + (m.th - grip_long) / 2,
            w: grip_short,
            h: grip_long,
        }
    } else {
        SelRect {
            x: m.dx + (m.tw - grip_long) / 2,
            y: (seam.round() as i32 - grip_short / 2).clamp(1, (pixmap.height() as i32 - grip_short - 1).max(1)),
            w: grip_long,
            h: grip_short,
        }
    };
    rounded_rect(pixmap, grip, grip_short as f32 / 2.0, p.accent, Some(p.bg));

    // 实时像素读数徽标（如「顶裁 84px」「底裁 56px」，横向为「左裁 / 右裁」）
    let (prefix, val) = match (m.horizontal, edge) {
        (false, CropEdge::Top) => ("顶裁", m.crop_top),
        (false, CropEdge::Bottom) => ("底裁", m.crop_bottom),
        (true, CropEdge::Top) => ("左裁", m.crop_top),
        (true, CropEdge::Bottom) => ("右裁", m.crop_bottom),
    };
    let text = format!("{prefix} {val}px");
    let spec = dwrite::FontSpec::ui_medium(ui.f(11.0));
    let (tw, th) = dwrite::measure(&text, &spec);
    let pad_x = ui.px(6.0);
    let pad_y = ui.px(2.0);
    let bw = tw.ceil() as i32 + pad_x * 2;
    let bh = th.ceil() as i32 + pad_y * 2;
    let pw = pixmap.width() as i32;
    let ph = pixmap.height() as i32;
    let gap = ui.px(6.0);
    let (bx, by) = if m.horizontal {
        let bx = match edge {
            CropEdge::Top => seam.round() as i32 + gap,
            CropEdge::Bottom => seam.round() as i32 - gap - bw,
        }
        .clamp(2, (pw - bw - 2).max(2));
        let by = (m.dy + gap).clamp(2, (ph - bh - 2).max(2));
        (bx, by)
    } else {
        let bx = (m.dx + (m.tw - bw) / 2).clamp(2, (pw - bw - 2).max(2));
        let by = match edge {
            CropEdge::Top => seam.round() as i32 + gap,
            CropEdge::Bottom => seam.round() as i32 - gap - bh,
        }
        .clamp(2, (ph - bh - 2).max(2));
        (bx, by)
    };
    let badge = SelRect {
        x: bx,
        y: by,
        w: bw,
        h: bh,
    };
    rounded_rect(pixmap, badge, ui.f(5.0), p.bg, Some(p.accent));
    dwrite::draw(
        pixmap,
        Point::new(
            badge.x as f32 + (badge.w as f32 - tw) / 2.0,
            badge.y as f32 + (badge.h as f32 - th) / 2.0,
        ),
        &text,
        &spec,
        p.text,
        Transform::identity(),
    );
}

/// 在缩略图两端绘制半透明裁剪阴影带与 1px 陶土裁切线（纵向为上下两端，横向为左右两端）。
#[allow(clippy::too_many_arguments)]
fn draw_crop_bands(
    pixmap: &mut Pixmap,
    dx: i32,
    dy: i32,
    tw: i32,
    th: i32,
    total_h: u32,
    crop_top: u32,
    crop_bottom: u32,
    horizontal: bool,
    accent: [u8; 4],
) {
    if total_h == 0 || tw <= 0 || th <= 0 || (crop_top == 0 && crop_bottom == 0) {
        return;
    }
    let shade = paint_of([20, 20, 19, 132]);
    let cut_paint = paint_of(accent);
    if horizontal {
        if crop_top > 0 {
            let band_w = ((crop_top as f32 / total_h as f32) * tw as f32)
                .round()
                .clamp(1.0, tw as f32);
            if let Some(r) = Rect::from_xywh(dx as f32, dy as f32, band_w, th as f32) {
                pixmap.fill_rect(r, &shade, Transform::identity(), None);
            }
            let line_x = (dx as f32 + band_w - 1.0).clamp(dx as f32, (dx + tw - 1) as f32);
            if let Some(r) = Rect::from_xywh(line_x, dy as f32, 1.0, th as f32) {
                pixmap.fill_rect(r, &cut_paint, Transform::identity(), None);
            }
        }
        if crop_bottom > 0 {
            let band_w = ((crop_bottom as f32 / total_h as f32) * tw as f32)
                .round()
                .clamp(1.0, tw as f32);
            let x0 = dx as f32 + tw as f32 - band_w;
            if let Some(r) = Rect::from_xywh(x0, dy as f32, band_w, th as f32) {
                pixmap.fill_rect(r, &shade, Transform::identity(), None);
            }
            let line_x = x0.clamp(dx as f32, (dx + tw - 1) as f32);
            if let Some(r) = Rect::from_xywh(line_x, dy as f32, 1.0, th as f32) {
                pixmap.fill_rect(r, &cut_paint, Transform::identity(), None);
            }
        }
        return;
    }
    if crop_top > 0 {
        let band_h = ((crop_top as f32 / total_h as f32) * th as f32)
            .round()
            .clamp(1.0, th as f32);
        if let Some(r) = Rect::from_xywh(dx as f32, dy as f32, tw as f32, band_h) {
            pixmap.fill_rect(r, &shade, Transform::identity(), None);
        }
        let line_y = (dy as f32 + band_h - 1.0).clamp(dy as f32, (dy + th - 1) as f32);
        if let Some(r) = Rect::from_xywh(dx as f32, line_y, tw as f32, 1.0) {
            pixmap.fill_rect(r, &cut_paint, Transform::identity(), None);
        }
    }
    if crop_bottom > 0 {
        let band_h = ((crop_bottom as f32 / total_h as f32) * th as f32)
            .round()
            .clamp(1.0, th as f32);
        let y0 = dy as f32 + th as f32 - band_h;
        if let Some(r) = Rect::from_xywh(dx as f32, y0, tw as f32, band_h) {
            pixmap.fill_rect(r, &shade, Transform::identity(), None);
        }
        let line_y = y0.clamp(dy as f32, (dy + th - 1) as f32);
        if let Some(r) = Rect::from_xywh(dx as f32, line_y, tw as f32, 1.0) {
            pixmap.fill_rect(r, &cut_paint, Transform::identity(), None);
        }
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        self.loupe = None;
        unsafe {
            if !self.hwnd.0.is_null() {
                let _ = KillTimer(Some(self.hwnd), TIMER_LOUPE_HIDE);
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(self.hwnd);
            }
            if !self.dib_bmp.0.is_null() {
                let _ = DeleteObject(self.dib_bmp.into());
            }
            if !self.mem_dc.0.is_null() {
                let _ = DeleteDC(self.mem_dc);
            }
        }
    }
}

fn interact_from(hwnd: HWND) -> Option<&'static mut PreviewInteract> {
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
        if ptr == 0 {
            None
        } else {
            Some(&mut *(ptr as *mut PreviewInteract))
        }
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

fn notify_owner(owner: HWND, msg: u32, wp: WPARAM, lp: LPARAM) {
    if !owner.0.is_null() {
        unsafe {
            let _ = SendMessageW(owner, msg, Some(wp), Some(lp));
        }
    }
}

/// 预览窗窗口过程：处理裁切线悬停、拖拽、滚轮微调与双击归零。
/// 所有同步通知主窗口的 `SendMessageW` 都在释放 `&mut PreviewInteract` 借用之后执行，避免重入别名。
unsafe extern "system" fn preview_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_SETCURSOR => {
            let cursor_id = {
                interact_from(hwnd).map(|st| {
                    let active = st.dragging.or(st.hover_edge);
                    if active.is_some() {
                        if st.metrics.horizontal { IDC_SIZEWE } else { IDC_SIZENS }
                    } else {
                        IDC_ARROW
                    }
                })
            };
            if let Some(id) = cursor_id {
                unsafe {
                    if let Ok(cur) = LoadCursorW(None, id) {
                        SetCursor(Some(cur));
                    }
                }
                return LRESULT(1);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_TIMER => {
            if wparam.0 == TIMER_LOUPE_HIDE {
                let owner = {
                    unsafe {
                        let _ = KillTimer(Some(hwnd), TIMER_LOUPE_HIDE);
                    }
                    if let Some(st) = interact_from(hwnd) {
                        st.nudge_edge = None;
                        Some(st.owner_hwnd)
                    } else {
                        None
                    }
                };
                if let Some(owner) = owner {
                    notify_owner(owner, WM_APP_PREVIEW_REDRAW, WPARAM(0), LPARAM(0));
                }
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_LBUTTONDOWN => {
            let pending = {
                if let Some(st) = interact_from(hwnd) {
                    let (mx, my) = client_pos(lparam);
                    if let Some(edge) = hit_crop_edge(&st.metrics, mx, my, st.ui) {
                        st.dragging = Some(edge);
                        st.hover_edge = Some(edge);
                        let kill_nudge = st.nudge_edge.take().is_some();
                        st.focus_frac = focus_frac_from_pos(&st.metrics, mx, my);
                        let now_shift = shift_down();
                        let pos = drag_axis_pos(&st.metrics, mx, my);
                        st.shift_fine = now_shift;
                        st.last_drag_pos = pos;
                        if now_shift {
                            // 按住 Shift 点下时从当前裁剪值直接 1:1 锚定，不发生跳变
                            let cur = current_crop_for_edge(&st.metrics, edge);
                            st.fine_anchor = Some((pos, cur));
                            Some((st.owner_hwnd, edge, None, kill_nudge))
                        } else {
                            st.fine_anchor = None;
                            let px = preview_pos_to_crop(&st.metrics, edge, mx, my);
                            Some((st.owner_hwnd, edge, Some(px), kill_nudge))
                        }
                    } else {
                        None
                    }
                } else {
                    None
                }
            };
            if let Some((owner, edge, maybe_px, kill_nudge)) = pending {
                if kill_nudge {
                    unsafe {
                        let _ = KillTimer(Some(hwnd), TIMER_LOUPE_HIDE);
                    }
                }
                unsafe {
                    let _ = SetCapture(hwnd);
                }
                if let Some(px) = maybe_px {
                    notify_owner(owner, WM_APP_CROP_SET, edge.to_wparam(), LPARAM(px as isize));
                }
                notify_owner(owner, WM_APP_PREVIEW_REDRAW, WPARAM(0), LPARAM(0));
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            enum MoveAction {
                Drag {
                    owner: HWND,
                    edge: CropEdge,
                    px: u32,
                    send_set: bool,
                    send_redraw: bool,
                },
                Hover {
                    owner: HWND,
                    redraw: bool,
                },
                None,
            }
            let action = {
                if let Some(st) = interact_from(hwnd) {
                    let (mx, my) = client_pos(lparam);
                    if let Some(edge) = st.dragging {
                        let prev_bucket = focus_bucket(&st.metrics, st.focus_frac);
                        let next_focus = focus_frac_from_pos(&st.metrics, mx, my);
                        let next_bucket = focus_bucket(&st.metrics, next_focus);
                        st.focus_frac = next_focus;

                        let prev_shift = st.shift_fine;
                        let now_shift = shift_down();
                        let prev_crop = current_crop_for_edge(&st.metrics, edge);
                        let (px, next_anchor) = compute_drag_crop(
                            &st.metrics,
                            edge,
                            mx,
                            my,
                            st.last_drag_pos,
                            prev_shift,
                            now_shift,
                            st.fine_anchor,
                        );
                        st.shift_fine = now_shift;
                        st.fine_anchor = next_anchor;
                        st.last_drag_pos = drag_axis_pos(&st.metrics, mx, my);

                        let crop_changed = px != prev_crop;
                        let loupe_changed = next_bucket != prev_bucket || now_shift != prev_shift;
                        if crop_changed || loupe_changed {
                            MoveAction::Drag {
                                owner: st.owner_hwnd,
                                edge,
                                px,
                                send_set: crop_changed,
                                send_redraw: loupe_changed,
                            }
                        } else {
                            MoveAction::None
                        }
                    } else {
                        let next_hover = hit_crop_edge(&st.metrics, mx, my, st.ui);
                        let hover_changed = next_hover != st.hover_edge;
                        let mut focus_changed = false;
                        if next_hover.is_some() {
                            let prev_bucket = focus_bucket(&st.metrics, st.focus_frac);
                            let next_focus = focus_frac_from_pos(&st.metrics, mx, my);
                            let next_bucket = focus_bucket(&st.metrics, next_focus);
                            st.focus_frac = next_focus;
                            focus_changed = next_bucket != prev_bucket;
                        }
                        st.hover_edge = next_hover;
                        MoveAction::Hover {
                            owner: st.owner_hwnd,
                            redraw: hover_changed || focus_changed,
                        }
                    }
                } else {
                    MoveAction::None
                }
            };
            match action {
                MoveAction::Drag {
                    owner,
                    edge,
                    px,
                    send_set,
                    send_redraw,
                } => {
                    if send_set {
                        notify_owner(owner, WM_APP_CROP_SET, edge.to_wparam(), LPARAM(px as isize));
                    }
                    if send_redraw {
                        notify_owner(owner, WM_APP_PREVIEW_REDRAW, WPARAM(0), LPARAM(0));
                    }
                }
                MoveAction::Hover { owner, redraw } => {
                    track_leave(hwnd);
                    if redraw {
                        notify_owner(owner, WM_APP_PREVIEW_REDRAW, WPARAM(0), LPARAM(0));
                    }
                }
                MoveAction::None => {}
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let owner = {
                if let Some(st) = interact_from(hwnd)
                    && st.dragging.take().is_some()
                {
                    st.shift_fine = false;
                    st.fine_anchor = None;
                    let (mx, my) = client_pos(lparam);
                    st.hover_edge = hit_crop_edge(&st.metrics, mx, my, st.ui);
                    Some(st.owner_hwnd)
                } else {
                    None
                }
            };
            if let Some(owner) = owner {
                unsafe {
                    let _ = ReleaseCapture();
                }
                notify_owner(owner, WM_APP_PREVIEW_REDRAW, WPARAM(0), LPARAM(0));
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            let owner = {
                if let Some(st) = interact_from(hwnd)
                    && st.dragging.take().is_some()
                {
                    st.shift_fine = false;
                    st.fine_anchor = None;
                    Some(st.owner_hwnd)
                } else {
                    None
                }
            };
            if let Some(owner) = owner {
                notify_owner(owner, WM_APP_PREVIEW_REDRAW, WPARAM(0), LPARAM(0));
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            let owner = {
                if let Some(st) = interact_from(hwnd)
                    && st.dragging.is_none()
                    && st.hover_edge.take().is_some()
                {
                    Some(st.owner_hwnd)
                } else {
                    None
                }
            };
            if let Some(owner) = owner {
                notify_owner(owner, WM_APP_PREVIEW_REDRAW, WPARAM(0), LPARAM(0));
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            let pending = {
                if let Some(st) = interact_from(hwnd) {
                    let (mx, my) = client_pos(lparam);
                    hit_crop_band(&st.metrics, mx, my, st.ui).map(|edge| (st.owner_hwnd, edge))
                } else {
                    None
                }
            };
            if let Some((owner, edge)) = pending {
                notify_owner(owner, WM_APP_CROP_SET, edge.to_wparam(), LPARAM(0));
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let (sx, sy) = client_pos(lparam);
            let mut rc = RECT::default();
            let _ = unsafe { GetWindowRect(hwnd, &mut rc) };
            let (mx, my) = (sx - rc.left, sy - rc.top);
            let wheel = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16;
            let shift = shift_down();
            let pending = {
                if let Some(st) = interact_from(hwnd) {
                    hit_crop_band(&st.metrics, mx, my, st.ui).and_then(|edge| {
                        st.focus_frac = focus_frac_from_pos(&st.metrics, mx, my);
                        let delta = wheel_crop_delta(edge, wheel, shift);
                        (delta != 0).then_some((st.owner_hwnd, edge, delta))
                    })
                } else {
                    None
                }
            };
            if let Some((owner, edge, delta)) = pending {
                notify_owner(owner, WM_APP_CROP_DELTA, edge.to_wparam(), LPARAM(delta as isize));
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// 视口中心所在显示器的物理像素矩形（异形多屏下防预览窗飘到死区），失败时回退虚拟屏。
fn monitor_rect_for_viewport(vp: SelRect) -> SelRect {
    let pt = POINT {
        x: vp.x + vp.w / 2,
        y: vp.y + vp.h / 2,
    };
    unsafe {
        let monitor = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        if !monitor.0.is_null() {
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(monitor, &mut info).as_bool() {
                let rc = info.rcMonitor;
                let w = rc.right - rc.left;
                let h = rc.bottom - rc.top;
                if w > 0 && h > 0 {
                    return SelRect {
                        x: rc.left,
                        y: rc.top,
                        w,
                        h,
                    };
                }
            }
        }
    }
    virtual_screen()
}

/// 虚拟屏幕矩形（物理像素，多屏时为并集）。
fn virtual_screen() -> SelRect {
    unsafe {
        SelRect {
            x: GetSystemMetrics(SM_XVIRTUALSCREEN),
            y: GetSystemMetrics(SM_YVIRTUALSCREEN),
            w: GetSystemMetrics(SM_CXVIRTUALSCREEN),
            h: GetSystemMetrics(SM_CYVIRTUALSCREEN),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Ui {
        Ui::from_dpi(96)
    }

    fn screen() -> SelRect {
        SelRect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1080,
        }
    }

    #[test]
    fn prefers_right_side_when_wider() {
        let vp = SelRect {
            x: 400,
            y: 100,
            w: 800,
            h: 600,
        };
        let r = Preview::layout(vp, screen(), base()).expect("右侧有空间");
        assert!(r.x >= vp.x + vp.w, "应放在视口右侧");
        assert_eq!(r.w, base().px(MAX_W_BASE));
        assert!(r.x + r.w <= screen().x + screen().w);
    }

    #[test]
    fn falls_back_to_left_side() {
        // 视口贴右边缘，右侧放不下，左侧空间充足
        let vp = SelRect {
            x: 1200,
            y: 100,
            w: 700,
            h: 600,
        };
        let r = Preview::layout(vp, screen(), base()).expect("左侧有空间");
        assert!(r.x + r.w <= vp.x, "应放在视口左侧");
        assert!(r.x >= screen().x);
    }

    #[test]
    fn hides_when_no_room() {
        // 视口几乎占满屏幕宽度，两侧都不足最小宽度
        let vp = SelRect {
            x: 30,
            y: 0,
            w: 1860,
            h: 900,
        };
        assert_eq!(Preview::layout(vp, screen(), base()), None);
    }

    #[test]
    fn stays_inside_screen_vertically() {
        let vp = SelRect {
            x: 400,
            y: 900,
            w: 800,
            h: 170,
        };
        let r = Preview::layout(vp, screen(), base()).expect("有空间");
        assert!(r.y >= 0 && r.y + r.h <= 1080, "预览窗不得超出屏幕：{r:?}");
    }

    #[test]
    fn aligns_to_viewport_bottom() {
        let vp = SelRect {
            x: 400,
            y: 100,
            w: 800,
            h: 600,
        };
        let r = Preview::layout(vp, screen(), base()).expect("有空间");
        assert_eq!(r.y + r.h, vp.y + vp.h, "预览窗底边应与视口底边对齐");
    }

    /// 高 DPI 下预览窗整体放大。
    #[test]
    fn preview_scales_with_dpi() {
        let vp = SelRect {
            x: 400,
            y: 100,
            w: 800,
            h: 600,
        };
        let hidpi_screen = SelRect {
            x: 0,
            y: 0,
            w: 3840,
            h: 2160,
        };
        let ui = Ui::from_dpi(192);
        let r = Preview::layout(vp, hidpi_screen, ui).expect("有空间");
        assert_eq!(r.w, ui.px(MAX_W_BASE), "预览窗宽度应按 DPI 放大");
        assert_eq!(r.h, 600, "高度跟随视口，不缩放");
    }

    /// 预览窗手动裁剪遮罩带：顶部和底部应压暗并绘出裁切线，中间保留区保持原色。
    #[test]
    fn draw_crop_bands_shades_top_and_bottom_only() {
        let mut pm = Pixmap::new(60, 100).unwrap();
        pm.fill(tiny_skia::Color::from_rgba8(240, 240, 240, 255));
        let before = pm.data().to_vec();
        draw_crop_bands(&mut pm, 10, 10, 40, 80, 400, 80, 80, false, crate::theme::ACCENT_RGBA);
        let px = |x: u32, y: u32| -> &[u8] {
            let o = ((y * 60 + x) * 4) as usize;
            &pm.data()[o..o + 4]
        };
        let orig = |x: u32, y: u32| -> &[u8] {
            let o = ((y * 60 + x) * 4) as usize;
            &before[o..o + 4]
        };
        // 顶部裁剪区 (y=12) 与底部裁剪区 (y=87) 均应压暗
        assert_ne!(px(25, 12), orig(25, 12), "顶部裁剪带应绘制阴影");
        assert_ne!(px(25, 87), orig(25, 87), "底部裁剪带应绘制阴影");
        // 中间未裁剪区 (y=50) 保持原像素不变
        assert_eq!(px(25, 50), orig(25, 50), "未裁剪中间区域不应被遮挡");
    }

    /// 横向模式预览窗手动裁剪遮罩带：左右两端压暗并绘出裁切线，中间区保持原色。
    #[test]
    fn draw_crop_bands_horizontal_shades_left_and_right_only() {
        let mut pm = Pixmap::new(100, 60).unwrap();
        pm.fill(tiny_skia::Color::from_rgba8(240, 240, 240, 255));
        let before = pm.data().to_vec();
        draw_crop_bands(&mut pm, 10, 10, 80, 40, 400, 80, 80, true, crate::theme::ACCENT_RGBA);
        let px = |x: u32, y: u32| -> &[u8] {
            let o = ((y * 100 + x) * 4) as usize;
            &pm.data()[o..o + 4]
        };
        let orig = |x: u32, y: u32| -> &[u8] {
            let o = ((y * 100 + x) * 4) as usize;
            &before[o..o + 4]
        };
        assert_ne!(px(12, 30), orig(12, 30), "左侧裁剪带应绘制阴影");
        assert_ne!(px(87, 30), orig(87, 30), "右侧裁剪带应绘制阴影");
        assert_eq!(px(50, 30), orig(50, 30), "未裁剪中间区域不应被遮挡");
    }

    /// 预览坐标 -> 全分辨率裁剪像素映射与 32px 保底钳位（含纵向与横向）。
    #[test]
    fn preview_crop_drag_maps_accurately_and_clamps_to_min_height() {
        let m = ThumbMetrics {
            dx: 20,
            dy: 10,
            tw: 100,
            th: 200,
            total_h: 1000,
            crop_top: 0,
            crop_bottom: 100,
            horizontal: false,
        };
        // 纵向：预览 y=60 -> (60-10)/200 * 1000 = 250px
        assert_eq!(preview_pos_to_crop(&m, CropEdge::Top, 70, 60), 250);
        // 拖到底部超过上限：必须保留 32px（1000 - 32 - 100 = 868）
        assert_eq!(preview_pos_to_crop(&m, CropEdge::Top, 70, 220), 868);
        // 拖到顶边上方：归零
        assert_eq!(preview_pos_to_crop(&m, CropEdge::Top, 70, -10), 0);
        // 底部裁切：预览 y=170 -> (210-170)/200 * 1000 = 200px
        assert_eq!(preview_pos_to_crop(&m, CropEdge::Bottom, 70, 170), 200);

        // 横向模式
        let mh = ThumbMetrics {
            dx: 10,
            dy: 20,
            tw: 200,
            th: 80,
            total_h: 800,
            crop_top: 100,
            crop_bottom: 0,
            horizontal: true,
        };
        // 左裁：x=60 -> (60-10)/200 * 800 = 200px
        assert_eq!(preview_pos_to_crop(&mh, CropEdge::Top, 60, 50), 200);
        // 右裁拖过头：保底 32px（800 - 32 - 100 = 668）
        assert_eq!(preview_pos_to_crop(&mh, CropEdge::Bottom, 0, 50), 668);
    }

    /// 裁切边命中（±8px）、阴影带命中与滚轮微调步长（±4px / Shift ±1px）。
    #[test]
    fn crop_edge_hit_test_and_wheel_fine_tune() {
        let m = ThumbMetrics {
            dx: 20,
            dy: 10,
            tw: 100,
            th: 200,
            total_h: 1000,
            crop_top: 100,    // seam y = 10 + 20 = 30
            crop_bottom: 150, // seam y = 210 - 30 = 180
            horizontal: false,
        };
        let ui = base();
        assert_eq!(hit_crop_edge(&m, 70, 30, ui), Some(CropEdge::Top));
        assert_eq!(hit_crop_edge(&m, 70, 37, ui), Some(CropEdge::Top));
        assert_eq!(hit_crop_edge(&m, 70, 180, ui), Some(CropEdge::Bottom));
        assert_eq!(hit_crop_edge(&m, 70, 100, ui), None);
        // 阴影带内部（远离裁切线 > 8px）应由 hit_crop_band 命中
        assert_eq!(hit_crop_band(&m, 70, 15, ui), Some(CropEdge::Top));
        assert_eq!(hit_crop_band(&m, 70, 200, ui), Some(CropEdge::Bottom));
        assert_eq!(hit_crop_band(&m, 70, 100, ui), None);

        // 滚轮微调：常规 ±4px，Shift ±1px
        assert_eq!(wheel_crop_delta(CropEdge::Top, -120, false), 4);
        assert_eq!(wheel_crop_delta(CropEdge::Top, 120, true), -1);
        assert_eq!(wheel_crop_delta(CropEdge::Bottom, 120, false), 4);
        assert_eq!(wheel_crop_delta(CropEdge::Bottom, -120, true), -1);
    }

    /// Shift 1:1 逐像素精调拖拽与中途切换 Shift 开/关零跳变回归验证。
    #[test]
    fn shift_fine_drag_moves_one_to_one_and_transitions_with_zero_jump() {
        let mut m = ThumbMetrics {
            dx: 20,
            dy: 10,
            tw: 100,
            th: 500,
            total_h: 6000, // 常规比例 12px/px
            crop_top: 0,
            crop_bottom: 0,
            horizontal: false,
        };
        // 常规拖动到 y=110 -> (100/500)*6000 = 1200px
        let (px, anchor) = compute_drag_crop(&m, CropEdge::Top, 70, 110, 10, false, false, None);
        assert_eq!((px, anchor), (1200, None));
        m.crop_top = px;

        // 拖拽中途按下 Shift（光标停在 y=110）：锚定 (110, 1200)，零跳变
        let (px, anchor) = compute_drag_crop(&m, CropEdge::Top, 70, 110, 110, false, true, anchor);
        assert_eq!((px, anchor), (1200, Some((110, 1200))));
        m.crop_top = px;

        // Shift 下移动 +17px（y=127）-> 精确移动 +17px（而非 +204px）
        let (px, anchor) = compute_drag_crop(&m, CropEdge::Top, 70, 127, 110, true, true, anchor);
        assert_eq!(px, 1217);
        m.crop_top = px;

        // Shift 下继续微退 -5px（y=122）-> 精确回退到 1212px
        let (px, anchor) = compute_drag_crop(&m, CropEdge::Top, 70, 122, 127, true, true, anchor);
        assert_eq!(px, 1212);
        m.crop_top = px;

        // 中途松开 Shift（光标停在 y=122）：以 (122, 1212) 重设锚点，零跳变（不会跳回 1344）
        let (px, anchor) = compute_drag_crop(&m, CropEdge::Top, 70, 122, 122, true, false, anchor);
        assert_eq!((px, anchor), (1212, Some((122, 1212))));
        m.crop_top = px;

        // 松开 Shift 后继续下移 +2px（y=124）：按 12px/px 增量移动 +24px -> 1236px
        let (px, _) = compute_drag_crop(&m, CropEdge::Top, 70, 124, 122, false, false, anchor);
        assert_eq!(px, 1236);

        // 底边 Shift 1:1 精调：鼠标上移 -9px（y 减小）使底裁增加 +9px
        m.crop_top = 0;
        m.crop_bottom = 200;
        let (px, anchor) = compute_drag_crop(&m, CropEdge::Bottom, 70, 400, 400, false, true, None);
        assert_eq!(px, 200);
        let (px, _) = compute_drag_crop(&m, CropEdge::Bottom, 70, 391, 400, true, true, anchor);
        assert_eq!(px, 209);
    }

    #[test]
    fn focus_frac_and_nudge_edge_detection_work() {
        let m = ThumbMetrics {
            dx: 20,
            dy: 10,
            tw: 100,
            th: 200,
            total_h: 1000,
            crop_top: 0,
            crop_bottom: 0,
            horizontal: false,
        };
        assert_eq!(focus_frac_from_pos(&m, 20, 50), 0.0);
        assert_eq!(focus_frac_from_pos(&m, 70, 50), 0.5);
        assert_eq!(focus_frac_from_pos(&m, 120, 50), 1.0);
        assert_eq!(focus_frac_from_pos(&m, -10, 50), 0.0);
        assert_eq!(focus_frac_from_pos(&m, 999, 50), 1.0);

        // 单边裁剪变更应弹出对应边，双边同时重置清空，初始哨兵不误弹
        assert_eq!(
            detect_nudge_edge((u32::MAX, u32::MAX), (0, 0), u32::MAX, 1000, false, false),
            Some(None)
        );
        assert_eq!(
            detect_nudge_edge((0, 0), (24, 0), 1000, 1000, false, false),
            Some(Some(CropEdge::Top))
        );
        assert_eq!(
            detect_nudge_edge((24, 0), (24, 24), 1000, 1000, false, false),
            Some(Some(CropEdge::Bottom))
        );
        assert_eq!(
            detect_nudge_edge((24, 24), (0, 0), 1000, 1000, false, false),
            Some(None)
        );
        assert_eq!(detect_nudge_edge((24, 24), (24, 24), 1000, 1000, false, false), None);
    }
}
