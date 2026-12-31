// SPDX-License-Identifier: GPL-3.0-only
//! 录屏鼠标指针与点击波纹标注：录制中安装轻量低级鼠标钩子（`WH_MOUSE_LL`）采集带时间戳的左右键按下事件，
//! 避免低帧率（10-15 fps）GIF/WebP 帧间快速点击漏检，并按点击时刻精确计算波纹年龄；
//! 暂停、停止或销毁时立即卸载钩子，待机零占用。

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use tiny_skia::{FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, Stroke, Transform};
use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetCursorPos, HC_ACTION, HHOOK, MSLLHOOKSTRUCT, SetWindowsHookExW, UnhookWindowsHookEx,
    WH_MOUSE_LL, WM_LBUTTONDOWN, WM_RBUTTONDOWN,
};

/// 钩子回调有界点击队列容量上限。
const MAX_CLICK_QUEUE_LEN: usize = 64;

/// 跨低级鼠标钩子共享的点击事件队列。
static CLICK_QUEUE: Mutex<VecDeque<ClickEvent>> = Mutex::new(VecDeque::new());
/// 低级鼠标钩子当前是否已安装（已安装时以事件队列为准，避免与轮询边沿重复起波纹）。
static CLICK_HOOK_ACTIVE: AtomicBool = AtomicBool::new(false);

/// 单次低级鼠标钩子捕获的左右键按下事件（屏幕物理坐标 + 单调时间戳）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClickEvent {
    pub x: i32,
    pub y: i32,
    pub right: bool,
    pub at: Instant,
}

/// 控制条线程拥有的低级鼠标钩子：仅在录制中且开启鼠标高亮时激活，暂停/停止/销毁即刻卸载。
#[derive(Debug, Default)]
pub(super) struct ClickHook {
    hook: Option<HHOOK>,
}

impl ClickHook {
    /// 仅在录制态启动全局低级鼠标钩子（重复调用安全幂等）。
    pub(super) fn start(&mut self) {
        if self.hook.is_some() {
            return;
        }
        drain_click_queue_discard();
        unsafe {
            let hmod: Option<HINSTANCE> = GetModuleHandleW(None).ok().map(Into::into);
            if let Ok(hhook) = SetWindowsHookExW(WH_MOUSE_LL, Some(ll_mouse_proc), hmod, 0) {
                self.hook = Some(hhook);
                CLICK_HOOK_ACTIVE.store(true, Ordering::Release);
            }
        }
    }

    /// 立即卸载鼠标钩子但保留队列里尚未消费的在途点击事件（供停止录屏前尾帧冲刷使用）。
    pub(super) fn unhook_preserve_queue(&mut self) {
        CLICK_HOOK_ACTIVE.store(false, Ordering::Release);
        if let Some(hhook) = self.hook.take() {
            unsafe {
                let _ = UnhookWindowsHookEx(hhook);
            }
        }
    }

    /// 立即卸载鼠标钩子并清空队列残余事件（暂停、取消、关闭或销毁时调用）。
    pub(super) fn stop(&mut self) {
        self.unhook_preserve_queue();
        drain_click_queue_discard();
    }
}

impl Drop for ClickHook {
    fn drop(&mut self) {
        self.stop();
    }
}

fn push_global_click(ev: ClickEvent) {
    if let Ok(mut q) = CLICK_QUEUE.try_lock() {
        if q.len() >= MAX_CLICK_QUEUE_LEN {
            q.pop_front();
        }
        q.push_back(ev);
    }
}

pub(super) fn drain_click_queue() -> Vec<ClickEvent> {
    let mut out = Vec::new();
    if let Ok(mut q) = CLICK_QUEUE.lock() {
        out.extend(q.drain(..));
    }
    out
}

fn drain_click_queue_discard() {
    if let Ok(mut q) = CLICK_QUEUE.lock() {
        q.clear();
    }
}

unsafe extern "system" fn ll_mouse_proc(ncode: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if ncode == HC_ACTION as i32 {
        let msg = wparam.0 as u32;
        if msg == WM_LBUTTONDOWN || msg == WM_RBUTTONDOWN {
            let ms = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
            push_global_click(ClickEvent {
                x: ms.pt.x,
                y: ms.pt.y,
                right: msg == WM_RBUTTONDOWN,
                at: Instant::now(),
            });
        }
    }
    unsafe { CallNextHookEx(None, ncode, wparam, lparam) }
}

/// 点击波纹总生命周期（毫秒）。
const RIPPLE_LIFETIME_MS: u32 = 420;
/// 波纹起始半径（像素）。
const RIPPLE_START_R: f32 = 6.0;
/// 波纹结束半径（像素）。
const RIPPLE_END_R: f32 = 26.0;
/// 波纹初始不透明度。
const RIPPLE_START_ALPHA: f32 = 210.0;
/// 左键点击色：暖陶土 #D97757。
const LEFT_RGB: [u8; 3] = [217, 119, 87];
/// 右键点击色：清朗蓝 #3B82F6。
const RIGHT_RGB: [u8; 3] = [59, 130, 246];
/// 指针主填色：暖炭墨 #141413。
const CURSOR_FILL: [u8; 4] = [20, 20, 19, 255];
/// 指针高对比描边：暖象牙白 #FAF9F5。
const CURSOR_OUTLINE: [u8; 4] = [250, 249, 245, 255];
/// 指针微阴影：在纯白底上保持清晰轮廓。
const CURSOR_SHADOW: [u8; 4] = [20, 20, 19, 64];

/// 标准箭头指针轮廓顶点（以尖端热点 (0, 0) 为原点）。
const ARROW_POINTS: [(f32, f32); 7] = [
    (0.0, 0.0),
    (0.0, 17.0),
    (4.2, 13.4),
    (7.2, 19.6),
    (9.6, 18.5),
    (6.7, 12.3),
    (12.2, 12.2),
];

/// 单次鼠标点击产生的扩散波纹。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ripple {
    pub x: f32,
    pub y: f32,
    pub right: bool,
    pub age_ms: u32,
}

/// 静止自动淡出阈值：光标连续静止超过 2.0 秒后平滑淡出（参考 Screen Studio 质感），动一下立即还原。
const IDLE_FADE_DELAY_MS: u32 = 2_000;
const IDLE_FADE_DURATION_MS: u32 = 350;
const IDLE_MOVE_EPS_PX: f32 = 1.5;

/// 鼠标指针与点击波纹状态机。
#[derive(Debug, Default)]
pub struct CursorAnnotator {
    ripples: Vec<Ripple>,
    pending_clicks: VecDeque<ClickEvent>,
    prev_left: bool,
    prev_right: bool,
    /// 画出来的指针位置；开启平滑时它追着真实位置走。
    shown: Option<(f32, f32)>,
    /// 上一帧真实光标位置与连续静止时长（毫秒），用于静止 2s 后自动淡出指针。
    last_raw: Option<(f32, f32)>,
    idle_ms: u32,
}

/// 平滑的时间常数：指针用这么久追上真实位置的约 63%。
const SMOOTH_TAU_MS: f32 = 45.0;
/// 一帧里跳得比这远就不追了，直接到位（切窗口、瞬移）。
const SMOOTH_SNAP_PX: f32 = 600.0;

/// 画出来的指针从 `shown` 朝 `target` 走一帧。
fn eased(shown: Option<(f32, f32)>, target: (f32, f32), dt_ms: u32) -> (f32, f32) {
    let Some((sx, sy)) = shown else {
        return target;
    };
    let (dx, dy) = (target.0 - sx, target.1 - sy);
    if dx.hypot(dy) > SMOOTH_SNAP_PX || dx.hypot(dy) < 0.5 {
        return target;
    }
    let k = 1.0 - (-(dt_ms as f32) / SMOOTH_TAU_MS).exp();
    (sx + dx * k, sy + dy * k)
}

impl CursorAnnotator {
    /// 创建空白标注器。
    pub fn new() -> Self {
        Self::default()
    }

    /// 清空进行中的波纹并重置按键边沿（暂停后恢复时调用，避免误触发）。
    pub fn reset(&mut self) {
        self.ripples.clear();
        self.pending_clicks.clear();
        self.prev_left = false;
        self.prev_right = false;
        self.shown = None;
        self.last_raw = None;
        self.idle_ms = 0;
    }

    /// 注入带时间戳的鼠标点击事件（纯 Rust 入口，供低级鼠标钩子消费与单元测试共用）。
    pub fn push_click_event(&mut self, event: ClickEvent) {
        if self.pending_clicks.len() >= MAX_CLICK_QUEUE_LEN {
            self.pending_clicks.pop_front();
        }
        self.pending_clicks.push_back(event);
    }

    /// 当前活跃波纹列表（便于单测断言）。
    #[cfg(test)]
    pub fn active_ripples(&self) -> &[Ripple] {
        &self.ripples
    }

    /// 读取系统光标与低级鼠标点击队列，在当前录屏帧上绘制波纹与指针。
    pub fn sample_and_draw(&mut self, frame: &mut Pixmap, region: (i32, i32, u32, u32), dt_ms: u32) {
        let (rx, ry, rw, rh) = region;
        let mut pt = POINT::default();
        let rel_pos = if unsafe { GetCursorPos(&mut pt) }.is_ok()
            && pt.x >= rx
            && pt.x < rx + rw as i32
            && pt.y >= ry
            && pt.y < ry + rh as i32
        {
            Some(((pt.x - rx) as f32, (pt.y - ry) as f32))
        } else {
            None
        };
        for ev in drain_click_queue() {
            self.push_click_event(ev);
        }
        if CLICK_HOOK_ACTIVE.load(Ordering::Acquire) || !self.pending_clicks.is_empty() {
            self.prev_left = false;
            self.prev_right = false;
            self.draw_with_events_at(frame, region, rel_pos, dt_ms, Instant::now());
        } else {
            let left_down = unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) } < 0;
            let right_down = unsafe { GetAsyncKeyState(VK_RBUTTON.0 as i32) } < 0;
            self.draw_at(frame, rel_pos, left_down, right_down, dt_ms);
        }
    }

    /// 停录尾帧收尾绘制：仅消费已入队点击事件并绘出当前指针，不再轮询按键状态以免误把点击停止按钮当成选区点击。
    pub(super) fn flush_and_draw(&mut self, frame: &mut Pixmap, region: (i32, i32, u32, u32), dt_ms: u32) {
        let (rx, ry, rw, rh) = region;
        let mut pt = POINT::default();
        let rel_pos = if unsafe { GetCursorPos(&mut pt) }.is_ok()
            && pt.x >= rx
            && pt.x < rx + rw as i32
            && pt.y >= ry
            && pt.y < ry + rh as i32
        {
            Some(((pt.x - rx) as f32, (pt.y - ry) as f32))
        } else {
            None
        };
        for ev in drain_click_queue() {
            self.push_click_event(ev);
        }
        self.prev_left = false;
        self.prev_right = false;
        self.draw_with_events_at(frame, region, rel_pos, dt_ms, Instant::now());
    }

    /// 纯 Rust 事件队列驱动绘制入口：按每条点击事件相对 `now` 的真实流逝毫秒数生成波纹，
    /// 保证低帧率（10-15 fps）帧间快速点击绝不遗漏且波纹年龄精确。
    pub fn draw_with_events_at(
        &mut self,
        frame: &mut Pixmap,
        region: (i32, i32, u32, u32),
        rel_pos: Option<(f32, f32)>,
        dt_ms: u32,
        now: Instant,
    ) {
        self.advance_ripples(dt_ms);
        let (rx, ry, rw, rh) = region;
        while let Some(ev) = self.pending_clicks.pop_front() {
            if ev.x < rx || ev.x >= rx + rw as i32 || ev.y < ry || ev.y >= ry + rh as i32 {
                continue;
            }
            let age_ms = now.saturating_duration_since(ev.at).as_millis().min(u32::MAX as u128) as u32;
            if age_ms < RIPPLE_LIFETIME_MS {
                self.ripples.push(Ripple {
                    x: (ev.x - rx) as f32,
                    y: (ev.y - ry) as f32,
                    right: ev.right,
                    age_ms,
                });
            }
        }
        self.paint_ripples_and_cursor(frame, rel_pos, dt_ms);
    }

    /// 纯 Rust 绘制入口：不访问 Win32 状态，供确定性单元测试与轮询回退路径共用。
    pub fn draw_at(
        &mut self,
        frame: &mut Pixmap,
        rel_pos: Option<(f32, f32)>,
        left_down: bool,
        right_down: bool,
        dt_ms: u32,
    ) {
        // 先推进已有波纹并清理过期项，再在当前帧生成新波纹，确保点击当帧立即可见
        self.advance_ripples(dt_ms);

        if let Some((x, y)) = rel_pos {
            if left_down && !self.prev_left {
                self.ripples.push(Ripple {
                    x,
                    y,
                    right: false,
                    age_ms: 0,
                });
            }
            if right_down && !self.prev_right {
                self.ripples.push(Ripple {
                    x,
                    y,
                    right: true,
                    age_ms: 0,
                });
            }
        }
        self.prev_left = left_down;
        self.prev_right = right_down;

        self.paint_ripples_and_cursor(frame, rel_pos, dt_ms);
    }

    fn advance_ripples(&mut self, dt_ms: u32) {
        for r in &mut self.ripples {
            r.age_ms = r.age_ms.saturating_add(dt_ms);
        }
        self.ripples.retain(|r| r.age_ms < RIPPLE_LIFETIME_MS);
    }

    fn paint_ripples_and_cursor(&mut self, frame: &mut Pixmap, rel_pos: Option<(f32, f32)>, dt_ms: u32) {
        for r in &self.ripples {
            draw_ripple(frame, *r);
        }
        // 静止自动淡出判定：光标移动超过 1.5px 或正在产生点击波纹时立即唤醒
        match rel_pos {
            Some(raw) => {
                let moved = self
                    .last_raw
                    .is_none_or(|(px, py)| (raw.0 - px).hypot(raw.1 - py) > IDLE_MOVE_EPS_PX);
                if moved || !self.ripples.is_empty() {
                    self.idle_ms = 0;
                } else {
                    self.idle_ms = self.idle_ms.saturating_add(dt_ms);
                }
                self.last_raw = Some(raw);
            }
            None => {
                self.last_raw = None;
                self.idle_ms = 0;
            }
        }
        // 点击波纹落在真实位置；指针本身可以平滑，手抖和小幅回摆不会原样录进去
        self.shown = rel_pos.map(|target| {
            if crate::settings::tuning::get().smooth_cursor {
                eased(self.shown, target, dt_ms)
            } else {
                target
            }
        });
        let alpha = cursor_idle_alpha(self.idle_ms);
        if alpha > 0.01
            && let Some((x, y)) = self.shown
        {
            draw_cursor_arrow(frame, x, y, alpha);
        }
    }
}

/// 根据连续静止时长计算指针不透明度（0..2s 满不透明，2.0..2.35s 平滑淡出至 0）。
fn cursor_idle_alpha(idle_ms: u32) -> f32 {
    if idle_ms <= IDLE_FADE_DELAY_MS {
        1.0
    } else {
        let t = ((idle_ms - IDLE_FADE_DELAY_MS) as f32 / IDLE_FADE_DURATION_MS as f32).clamp(0.0, 1.0);
        let smooth = t * t * (3.0 - 2.0 * t);
        (1.0 - smooth).clamp(0.0, 1.0)
    }
}

#[cfg(test)]
mod smooth_tests {
    use super::*;

    #[test]
    fn eased_pointer_trails_then_converges_and_snaps_on_big_jumps() {
        assert_eq!(eased(None, (10.0, 20.0), 33), (10.0, 20.0), "第一帧直接到位");
        let mut at = (0.0, 0.0);
        let first = eased(Some(at), (100.0, 0.0), 33);
        assert!(first.0 > 40.0 && first.0 < 70.0, "一帧走一半左右：{first:?}");
        for _ in 0..12 {
            at = eased(Some(at), (100.0, 0.0), 33);
        }
        assert_eq!(at, (100.0, 0.0), "几帧后停在目标上");
        assert_eq!(eased(Some((0.0, 0.0)), (900.0, 0.0), 33), (900.0, 0.0), "大跳变不追");
    }
}

fn paint_rgba(rgba: [u8; 4]) -> Paint<'static> {
    let mut paint = Paint {
        anti_alias: true,
        ..Default::default()
    };
    paint.set_color_rgba8(rgba[0], rgba[1], rgba[2], rgba[3]);
    paint
}

fn draw_ripple(frame: &mut Pixmap, r: Ripple) {
    let t = (r.age_ms as f32 / RIPPLE_LIFETIME_MS as f32).clamp(0.0, 1.0);
    // 二次缓出：起势利落、尾段舒展
    let ease = 1.0 - (1.0 - t) * (1.0 - t);
    let radius = RIPPLE_START_R + (RIPPLE_END_R - RIPPLE_START_R) * ease;
    let alpha = ((1.0 - t) * RIPPLE_START_ALPHA).round().clamp(0.0, 255.0) as u8;
    if alpha == 0 {
        return;
    }
    let rgb = if r.right { RIGHT_RGB } else { LEFT_RGB };

    // 1. 中心淡光晕
    let glow_a = ((alpha as u32 * 44) / 255) as u8;
    if glow_a > 0 {
        let mut pb = PathBuilder::new();
        pb.push_circle(r.x, r.y, radius * 0.72);
        if let Some(path) = pb.finish() {
            frame.fill_path(
                &path,
                &paint_rgba([rgb[0], rgb[1], rgb[2], glow_a]),
                FillRule::Winding,
                Transform::identity(),
                None,
            );
        }
    }

    // 2. 主扩散外环
    let mut pb = PathBuilder::new();
    pb.push_circle(r.x, r.y, radius);
    if let Some(path) = pb.finish() {
        let stroke = Stroke {
            width: 2.4,
            ..Default::default()
        };
        frame.stroke_path(
            &path,
            &paint_rgba([rgb[0], rgb[1], rgb[2], alpha]),
            &stroke,
            Transform::identity(),
            None,
        );
    }

    // 3. 柔和同心内环（展开中段显现）
    if t > 0.12 {
        let inner_a = ((alpha as u32 * 135) / 255) as u8;
        let mut inner_pb = PathBuilder::new();
        inner_pb.push_circle(r.x, r.y, radius * 0.62);
        if let Some(path) = inner_pb.finish() {
            let stroke = Stroke {
                width: 1.3,
                ..Default::default()
            };
            frame.stroke_path(
                &path,
                &paint_rgba([rgb[0], rgb[1], rgb[2], inner_a]),
                &stroke,
                Transform::identity(),
                None,
            );
        }
    }
}

fn build_arrow_path(x: f32, y: f32) -> Option<tiny_skia::Path> {
    let mut pb = PathBuilder::new();
    let (x0, y0) = ARROW_POINTS[0];
    pb.move_to(x + x0, y + y0);
    for &(dx, dy) in &ARROW_POINTS[1..] {
        pb.line_to(x + dx, y + dy);
    }
    pb.close();
    pb.finish()
}

fn scale_alpha(mut rgba: [u8; 4], factor: f32) -> [u8; 4] {
    rgba[3] = ((rgba[3] as f32) * factor).round().clamp(0.0, 255.0) as u8;
    rgba
}

fn draw_cursor_arrow(frame: &mut Pixmap, x: f32, y: f32, alpha: f32) {
    // 微偏移投影，避免浅色背景下象牙描边融进底色
    if let Some(shadow_path) = build_arrow_path(x + 1.0, y + 1.4) {
        let stroke = Stroke {
            width: 2.6,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Default::default()
        };
        frame.stroke_path(
            &shadow_path,
            &paint_rgba(scale_alpha(CURSOR_SHADOW, alpha)),
            &stroke,
            Transform::identity(),
            None,
        );
    }
    let Some(path) = build_arrow_path(x, y) else {
        return;
    };
    // 先绘宽象牙外描边，再铺暖炭实心填色，留下锐利高对比边缘
    let outline_stroke = Stroke {
        width: 2.6,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Default::default()
    };
    frame.stroke_path(
        &path,
        &paint_rgba(scale_alpha(CURSOR_OUTLINE, alpha)),
        &outline_stroke,
        Transform::identity(),
        None,
    );
    frame.fill_path(
        &path,
        &paint_rgba(scale_alpha(CURSOR_FILL, alpha)),
        FillRule::Winding,
        Transform::identity(),
        None,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blank_frame() -> Pixmap {
        let mut pm = Pixmap::new(100, 100).unwrap();
        pm.fill(tiny_skia::Color::from_rgba8(245, 245, 245, 255));
        pm
    }

    #[test]
    fn click_edge_spawns_once_and_expires_after_lifetime() {
        let mut ann = CursorAnnotator::new();
        let mut frame = blank_frame();

        // 左键按下边沿生成 1 个波纹
        ann.draw_at(&mut frame, Some((50.0, 50.0)), true, false, 40);
        assert_eq!(ann.active_ripples().len(), 1);
        assert!(!ann.active_ripples()[0].right);
        assert_eq!(ann.active_ripples()[0].age_ms, 0);

        // 持续按住不重复生成，仅推进年龄
        ann.draw_at(&mut frame, Some((50.0, 50.0)), true, false, 100);
        assert_eq!(ann.active_ripples().len(), 1);
        assert_eq!(ann.active_ripples()[0].age_ms, 100);

        // 右键按下边沿生成第二个波纹（标记 right=true）
        ann.draw_at(&mut frame, Some((52.0, 52.0)), false, true, 100);
        assert_eq!(ann.active_ripples().len(), 2);
        assert_eq!(ann.active_ripples()[0].age_ms, 200);
        assert!(ann.active_ripples()[1].right);

        // 推进超过 420ms 后波纹全部清理
        ann.draw_at(&mut frame, None, false, false, 450);
        assert!(ann.active_ripples().is_empty());
    }

    #[test]
    fn draws_high_contrast_cursor_and_colored_ripples() {
        let mut ann = CursorAnnotator::new();
        let base = blank_frame();
        let mut frame = base.clone();

        ann.draw_at(&mut frame, Some((40.0, 40.0)), true, false, 50);

        // 指针内部应出现暖炭墨色像素，周围出现暖陶土点击波纹
        let dark_pixels = frame
            .data()
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[0] < 40 && px[1] < 40 && px[2] < 40)
            .count();
        let warm_pixels = frame
            .data()
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[0] > 210 && px[1] < 190 && px[2] < 170)
            .count();
        assert!(dark_pixels > 20, "应绘出高对比炭墨箭头：dark={dark_pixels}");
        assert!(warm_pixels > 10, "左键点击应绘出暖陶土波纹：warm={warm_pixels}");
    }

    #[test]
    fn right_click_paints_blue_ripple() {
        let mut ann = CursorAnnotator::new();
        let mut frame = blank_frame();

        ann.draw_at(&mut frame, Some((50.0, 50.0)), false, true, 50);
        ann.draw_at(&mut frame, None, false, false, 80);

        let blue_pixels = frame
            .data()
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[2] > 210 && px[0] < 180)
            .count();
        assert!(blue_pixels > 15, "右键点击应绘出蓝色波纹：blue={blue_pixels}");
    }

    #[test]
    fn low_fps_click_queue_retains_fast_between_frame_clicks_with_accurate_age() {
        use std::time::Duration;

        let mut ann = CursorAnnotator::new();
        let region = (100, 200, 100, 100);
        let t_frame = Instant::now();
        // 模拟 12 fps（83ms 帧间隔）之间发生了两次已完成抬起的快速左右键点击，外加一次选区外点击
        let left_at = t_frame - Duration::from_millis(60);
        let right_at = t_frame - Duration::from_millis(20);
        let expired_at = t_frame - Duration::from_millis(500);
        ann.push_click_event(ClickEvent {
            x: 130,
            y: 240,
            right: false,
            at: left_at,
        });
        ann.push_click_event(ClickEvent {
            x: 170,
            y: 260,
            right: true,
            at: right_at,
        });
        // 选区外点击与已过期点击都应自动忽略
        ann.push_click_event(ClickEvent {
            x: 50,
            y: 250,
            right: false,
            at: right_at,
        });
        ann.push_click_event(ClickEvent {
            x: 150,
            y: 250,
            right: false,
            at: expired_at,
        });

        let mut frame = blank_frame();
        ann.draw_with_events_at(&mut frame, region, Some((80.0, 80.0)), 83, t_frame);

        let ripples = ann.active_ripples();
        assert_eq!(ripples.len(), 2, "帧间两次有效快速点击都应保留为波纹");
        assert_eq!(
            (ripples[0].x, ripples[0].y, ripples[0].right, ripples[0].age_ms),
            (30.0, 40.0, false, 60)
        );
        assert_eq!(
            (ripples[1].x, ripples[1].y, ripples[1].right, ripples[1].age_ms),
            (70.0, 60.0, true, 20)
        );

        // 下一帧（+83ms）准确推进各自年龄
        let mut frame2 = blank_frame();
        ann.draw_with_events_at(
            &mut frame2,
            region,
            Some((80.0, 80.0)),
            83,
            t_frame + Duration::from_millis(83),
        );
        assert_eq!(ann.active_ripples().len(), 2);
        assert_eq!(ann.active_ripples()[0].age_ms, 143);
        assert_eq!(ann.active_ripples()[1].age_ms, 103);
    }

    #[test]
    fn global_click_queue_is_bounded_and_drains_cleanly() {
        drain_click_queue_discard();
        let now = Instant::now();
        for i in 0..(MAX_CLICK_QUEUE_LEN + 10) {
            push_global_click(ClickEvent {
                x: i as i32,
                y: 0,
                right: i % 2 == 1,
                at: now,
            });
        }
        let drained = drain_click_queue();
        assert_eq!(drained.len(), MAX_CLICK_QUEUE_LEN);
        assert_eq!(drained.first().unwrap().x, 10);
        assert_eq!(drained.last().unwrap().x, (MAX_CLICK_QUEUE_LEN + 9) as i32);
        assert!(drain_click_queue().is_empty());
    }

    #[test]
    fn idle_cursor_fades_out_after_two_seconds_and_wakes_on_move() {
        let mut ann = CursorAnnotator::new();
        let mut frame = blank_frame();
        // 首次出现指针清晰可见
        ann.draw_at(&mut frame, Some((40.0, 40.0)), false, false, 50);
        let dark_initial = frame
            .data()
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[0] < 40 && px[1] < 40 && px[2] < 40)
            .count();
        assert!(dark_initial > 20);

        // 原地静止超过 2.4 秒后自动淡出，不遮挡画面
        let mut faded = blank_frame();
        ann.draw_at(&mut faded, Some((40.0, 40.0)), false, false, 2_500);
        let dark_faded = faded
            .data()
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[0] < 40 && px[1] < 40 && px[2] < 40)
            .count();
        assert_eq!(dark_faded, 0, "静止超过 2.35s 指针应完全淡出");

        // 鼠标轻轻一动立刻满不透明唤醒
        let mut awake = blank_frame();
        ann.draw_at(&mut awake, Some((48.0, 40.0)), false, false, 33);
        let dark_awake = awake
            .data()
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[0] < 40 && px[1] < 40 && px[2] < 40)
            .count();
        assert!(dark_awake > 20, "移动光标后应立刻恢复清晰指针");
    }
}
