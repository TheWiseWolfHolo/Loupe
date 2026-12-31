// SPDX-License-Identifier: GPL-3.0-only
//! 录屏按键回显 HUD：仅在录制中安装低级键盘钩子（`WH_KEYBOARD_LL`），
//! 暂停、停止、取消或销毁时立刻卸载，保证待机零占用且无钩子泄漏；
//! 支持组合键格式化、修饰键合并、连按去重计数（如 `A ×3`）与 1400ms 自动淡出。

use std::collections::VecDeque;
use std::sync::Mutex;

use tiny_skia::{Pixmap, Transform};
use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_BACK, VK_CAPITAL, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_F24, VK_HOME,
    VK_INSERT, VK_LCONTROL, VK_LEFT, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_NEXT, VK_NUMPAD0, VK_NUMPAD9, VK_OEM_1,
    VK_OEM_2, VK_OEM_3, VK_OEM_4, VK_OEM_5, VK_OEM_6, VK_OEM_7, VK_OEM_COMMA, VK_OEM_MINUS, VK_OEM_PERIOD, VK_OEM_PLUS,
    VK_PRIOR, VK_RCONTROL, VK_RETURN, VK_RIGHT, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_SNAPSHOT, VK_SPACE, VK_TAB,
    VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, HC_ACTION, HHOOK, KBDLLHOOKSTRUCT, LLKHF_EXTENDED, SetWindowsHookExW, UnhookWindowsHookEx,
    WH_KEYBOARD_LL, WM_KEYDOWN, WM_SYSKEYDOWN,
};

use crate::editor::Point;
use crate::overlay::geometry::SelRect;
use crate::overlay::shape::rounded_rect;
use crate::render::text as dwrite;

/// 同时显示的最大键帽数量。
pub const MAX_ACTIVE_PILLS: usize = 3;
/// 单个键帽总存活时长（毫秒）。
pub const PILL_TTL_MS: u32 = 1400;
/// 当前生效的存活时长与个数上限（设置里可调，默认即上面两个常量）。
fn pill_ttl_ms() -> u32 {
    crate::settings::tuning::get().keys.show_ms
}

fn max_active_pills() -> usize {
    usize::from(crate::settings::tuning::get().keys.max)
}

/// 键帽末尾淡出过渡时长（毫秒）。
pub const PILL_FADE_MS: u32 = 300;
/// 仅按修饰键后升级为组合键的合并时间窗口（毫秒）。
const MODIFIER_UPGRADE_WINDOW_MS: u32 = 700;
/// 同键连按合并为 `×N` 的时间窗口（毫秒）。
const REPEAT_COALESCE_WINDOW_MS: u32 = 1000;
/// 连按计数显示上限。
const MAX_REPEAT_COUNT: u32 = 99;
/// 钩子回调无阻塞队列容量上限。
const MAX_QUEUE_LEN: usize = 64;

/// 暖炭色半透明键帽底色（Claude Editorial）。
const PILL_BG_RGB: [u8; 3] = [28, 28, 26];
const PILL_BG_ALPHA: f32 = 226.0;
/// 普通按键细描边（暖石灰）。
const PILL_BORDER_RGB: [u8; 3] = [118, 114, 106];
const PILL_BORDER_ALPHA: f32 = 190.0;
/// 组合键细描边（暖陶土强调色）。
const COMBO_BORDER_RGB: [u8; 3] = [217, 119, 87];
const COMBO_BORDER_ALPHA: f32 = 210.0;
/// 键帽柔阴影。
const PILL_SHADOW_RGB: [u8; 3] = [12, 12, 11];
const PILL_SHADOW_ALPHA: f32 = 72.0;
/// 键帽象牙白文字。
const PILL_TEXT_RGB: [u8; 3] = [250, 249, 245];

/// 跨钩子回调共享的按键事件队列。
static FULL_KEYS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(super) fn include_typing(enabled: bool) {
    FULL_KEYS.store(enabled, std::sync::atomic::Ordering::Relaxed);
}

pub(super) fn typing_enabled() -> bool {
    FULL_KEYS.load(std::sync::atomic::Ordering::Relaxed)
}

pub(super) fn key_label() -> &'static str {
    if typing_enabled() { "全键" } else { "组合" }
}

static KEY_QUEUE: Mutex<VecDeque<RawKeyEvent>> = Mutex::new(VecDeque::new());

/// 修饰键状态快照。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub win: bool,
}

impl Modifiers {
    /// 是否没有任何修饰键按下。
    pub const fn is_empty(self) -> bool {
        !self.ctrl && !self.shift && !self.alt && !self.win
    }

    /// `self` 的全部修饰键是否都包含在 `other` 中。
    pub const fn is_subset_of(self, other: Self) -> bool {
        (!self.ctrl || other.ctrl)
            && (!self.shift || other.shift)
            && (!self.alt || other.alt)
            && (!self.win || other.win)
    }

    /// 若 `vk` 本身属于修饰键，则补齐对应位（避免钩子触发早于系统异步键态更新）。
    pub fn with_vk(mut self, vk: u16) -> Self {
        match vk {
            x if x == VK_CONTROL.0 || x == VK_LCONTROL.0 || x == VK_RCONTROL.0 => self.ctrl = true,
            x if x == VK_SHIFT.0 || x == VK_LSHIFT.0 || x == VK_RSHIFT.0 => self.shift = true,
            x if x == VK_MENU.0 || x == VK_LMENU.0 || x == VK_RMENU.0 => self.alt = true,
            x if x == VK_LWIN.0 || x == VK_RWIN.0 => self.win = true,
            _ => {}
        }
        self
    }

    fn format_parts(self) -> Vec<&'static str> {
        let mut parts = Vec::with_capacity(4);
        if self.ctrl {
            parts.push("Ctrl");
        }
        if self.shift {
            parts.push("Shift");
        }
        if self.alt {
            parts.push("Alt");
        }
        if self.win {
            parts.push("Win");
        }
        parts
    }
}

/// 钩子采集到的原始按下事件。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawKeyEvent {
    pub vk: u16,
    pub mods: Modifiers,
    pub is_extended: bool,
}

/// 屏幕底部活跃键帽状态。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyPill {
    pub base_label: String,
    pub repeat: u32,
    pub modifier_only: bool,
    pub mods: Modifiers,
    pub age_ms: u32,
}

impl KeyPill {
    /// 生成带重复计数的显示文本（如 `A ×3`）。
    pub fn display_label(&self) -> String {
        if self.repeat > 1 {
            format!("{} ×{}", self.base_label, self.repeat)
        } else {
            self.base_label.clone()
        }
    }

    /// 计算当前存活年龄对应的透明度系数（`0.0..=1.0`，最后 300ms 平滑淡出）。
    pub fn fade_alpha(&self) -> f32 {
        if self.age_ms >= pill_ttl_ms() {
            return 0.0;
        }
        let fade_start = pill_ttl_ms().saturating_sub(PILL_FADE_MS);
        if self.age_ms <= fade_start {
            return 1.0;
        }
        let t = (self.age_ms - fade_start) as f32 / PILL_FADE_MS as f32;
        (1.0 - t).clamp(0.0, 1.0)
    }

    fn is_combo(&self) -> bool {
        !self.modifier_only && !self.mods.is_empty()
    }
}

/// 判断虚拟键码是否为修饰键。
pub fn is_modifier_vk(vk: u16) -> bool {
    vk == VK_CONTROL.0
        || vk == VK_LCONTROL.0
        || vk == VK_RCONTROL.0
        || vk == VK_SHIFT.0
        || vk == VK_LSHIFT.0
        || vk == VK_RSHIFT.0
        || vk == VK_MENU.0
        || vk == VK_LMENU.0
        || vk == VK_RMENU.0
        || vk == VK_LWIN.0
        || vk == VK_RWIN.0
}

/// 将虚拟键码映射为可读键帽名；未映射的控制码返回 `None`。
pub fn vk_name(vk: u16, _is_extended: bool) -> Option<String> {
    if (0x41..=0x5A).contains(&vk) {
        return Some((vk as u8 as char).to_string());
    }
    if (0x30..=0x39).contains(&vk) {
        return Some((vk as u8 as char).to_string());
    }
    if (VK_NUMPAD0.0..=VK_NUMPAD9.0).contains(&vk) {
        return Some(format!("Num {}", vk - VK_NUMPAD0.0));
    }
    if (VK_F1.0..=VK_F24.0).contains(&vk) {
        return Some(format!("F{}", vk - VK_F1.0 + 1));
    }
    let name = match vk {
        x if x == VK_RETURN.0 => "Enter",
        x if x == VK_ESCAPE.0 => "Esc",
        x if x == VK_BACK.0 => "Backspace",
        x if x == VK_TAB.0 => "Tab",
        x if x == VK_SPACE.0 => "Space",
        x if x == VK_DELETE.0 => "Del",
        x if x == VK_INSERT.0 => "Ins",
        x if x == VK_HOME.0 => "Home",
        x if x == VK_END.0 => "End",
        x if x == VK_PRIOR.0 => "PgUp",
        x if x == VK_NEXT.0 => "PgDn",
        x if x == VK_UP.0 => "↑",
        x if x == VK_DOWN.0 => "↓",
        x if x == VK_LEFT.0 => "←",
        x if x == VK_RIGHT.0 => "→",
        x if x == VK_CAPITAL.0 => "Caps",
        x if x == VK_SNAPSHOT.0 => "PrtSc",
        x if x == VK_OEM_1.0 => ";",
        x if x == VK_OEM_PLUS.0 => "=",
        x if x == VK_OEM_COMMA.0 => ",",
        x if x == VK_OEM_MINUS.0 => "-",
        x if x == VK_OEM_PERIOD.0 => ".",
        x if x == VK_OEM_2.0 => "/",
        x if x == VK_OEM_3.0 => "`",
        x if x == VK_OEM_4.0 => "[",
        x if x == VK_OEM_5.0 => "\\",
        x if x == VK_OEM_6.0 => "]",
        x if x == VK_OEM_7.0 => "'",
        0x6A => "Num *",
        0x6B => "Num +",
        0x6D => "Num -",
        0x6E => "Num .",
        0x6F => "Num /",
        _ => return None,
    };
    Some(name.to_string())
}

/// 将原始按键事件格式化为 `(键帽文本, 是否纯修饰键, 生效修饰键集合)`。
pub fn format_key_event(ev: RawKeyEvent) -> Option<(String, bool, Modifiers)> {
    let mods = ev.mods.with_vk(ev.vk);
    if is_modifier_vk(ev.vk) {
        let parts = mods.format_parts();
        if parts.is_empty() {
            return None;
        }
        return Some((parts.join(" + "), true, mods));
    }
    let main_key = vk_name(ev.vk, ev.is_extended)?;
    let mut parts: Vec<String> = mods.format_parts().into_iter().map(str::to_string).collect();
    parts.push(main_key);
    Some((parts.join(" + "), false, mods))
}

/// 控制条线程拥有低级键盘钩子，复用它的 Win32 消息循环。
#[derive(Debug, Default)]
pub(super) struct KeystrokeHook {
    hook: Option<HHOOK>,
}

impl KeystrokeHook {
    /// 仅在录制态启动全局低级键盘钩子（重复调用安全幂等）。
    pub(super) fn start(&mut self) {
        if self.hook.is_some() {
            return;
        }
        drain_queue_discard();
        unsafe {
            let hmod: Option<HINSTANCE> = GetModuleHandleW(None).ok().map(Into::into);
            if let Ok(hhook) = SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_keyboard_proc), hmod, 0) {
                self.hook = Some(hhook);
            }
        }
    }

    /// 立即卸载键盘钩子但保留队列里尚未消费的在途按键事件（供停止录屏前尾帧冲刷使用）。
    pub(super) fn unhook_preserve_queue(&mut self) {
        if let Some(hhook) = self.hook.take() {
            unsafe {
                let _ = UnhookWindowsHookEx(hhook);
            }
        }
    }

    /// 立即卸载键盘钩子并丢弃队列残余事件（暂停、取消、销毁均调用）。
    pub(super) fn stop(&mut self) {
        self.unhook_preserve_queue();
        drain_queue_discard();
    }
}

impl Drop for KeystrokeHook {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 工作线程持有当前回显的键帽并把它们画到视频帧上。
#[derive(Debug, Default)]
pub struct KeystrokeAnnotator {
    pills: VecDeque<KeyPill>,
}

impl KeystrokeAnnotator {
    pub fn new() -> Self {
        Self::default()
    }

    /// 当前活跃键帽列表（用于状态检查与单元测试）。
    pub fn active_pills(&self) -> &VecDeque<KeyPill> {
        &self.pills
    }

    /// 控制条线程负责清理钩子的原始输入队列。
    pub(super) fn clear(&mut self) {
        self.pills.clear();
    }

    /// 将单个按键事件合并进活跃键帽队列（纯 Rust 状态机，供钩子消费与单测共用）。
    pub fn push_event(&mut self, ev: RawKeyEvent) {
        let Some((label, modifier_only, mods)) = format_key_event(ev) else {
            return;
        };

        if let Some(last) = self.pills.back_mut() {
            // 1. 纯修饰键按住连发或追加另一修饰键：原地刷新或升级，不刷屏也不加 ×N
            if modifier_only
                && last.modifier_only
                && last.age_ms < MODIFIER_UPGRADE_WINDOW_MS
                && (last.base_label == label || last.mods.is_subset_of(mods))
            {
                last.base_label = label;
                last.mods = mods;
                last.age_ms = 0;
                return;
            }
            // 2. 紧跟在纯修饰键后的完整组合键（如 Ctrl -> Ctrl + C）：原地升级成单颗组合键帽
            if !modifier_only
                && !mods.is_empty()
                && last.modifier_only
                && last.age_ms < MODIFIER_UPGRADE_WINDOW_MS
                && last.mods.is_subset_of(mods)
            {
                last.base_label = label;
                last.repeat = 1;
                last.modifier_only = false;
                last.mods = mods;
                last.age_ms = 0;
                return;
            }
            // 3. 非修饰键快速连按 / 自动重复：合并为 `键 ×N` 并重置存活计时
            if !modifier_only
                && !last.modifier_only
                && last.base_label == label
                && last.age_ms < REPEAT_COALESCE_WINDOW_MS
            {
                last.repeat = last.repeat.saturating_add(1).min(MAX_REPEAT_COUNT);
                last.age_ms = 0;
                return;
            }
        }

        while self.pills.len() >= max_active_pills() {
            self.pills.pop_front();
        }
        self.pills.push_back(KeyPill {
            base_label: label,
            repeat: 1,
            modifier_only,
            mods,
            age_ms: 0,
        });
    }

    /// 推进所有键帽年龄、清理过期项、消费钩子队列并在当前录制帧底部居中绘制键帽。
    pub fn draw_on_frame(&mut self, frame: &mut Pixmap, dt_ms: u32) {
        self.advance_age(dt_ms);
        let pending = drain_queue();
        for ev in pending {
            self.push_event(ev);
        }
        render_pills(frame, &self.pills);
    }

    /// 纯 Rust 推进与绘制入口（不读写 Win32 钩子队列，供确定性单元测试使用）。
    pub fn advance_and_render(&mut self, frame: &mut Pixmap, dt_ms: u32) {
        self.advance_age(dt_ms);
        render_pills(frame, &self.pills);
    }

    /// 停止录制收尾前消费全局 `KEY_QUEUE` 全部在途事件，将最终键帽状态冲刷绘制到 `frame` 并清空内部状态。
    /// 返回本次冲刷是否输出了可见键帽。
    pub fn flush_final_onto_frame(&mut self, frame: &mut Pixmap, dt_ms: u32) -> bool {
        let pending = drain_queue();
        self.flush_final_with_events(frame, dt_ms, pending)
    }

    /// 纯 Rust 尾帧按键冲刷入口：合并全部 `pending` 在途事件、绘出最终可见键帽并彻底清空活跃队列。
    pub fn flush_final_with_events(
        &mut self,
        frame: &mut Pixmap,
        dt_ms: u32,
        pending: impl IntoIterator<Item = RawKeyEvent>,
    ) -> bool {
        self.advance_age(dt_ms);
        for ev in pending {
            self.push_event(ev);
        }
        let has_visible = self.pills.iter().any(|p| p.fade_alpha() > 0.01);
        if has_visible {
            render_pills(frame, &self.pills);
        }
        self.pills.clear();
        has_visible
    }

    fn advance_age(&mut self, dt_ms: u32) {
        for pill in &mut self.pills {
            pill.age_ms = pill.age_ms.saturating_add(dt_ms);
        }
        let ttl = pill_ttl_ms();
        self.pills.retain(|p| p.age_ms < ttl);
    }
}

pub(super) fn drain_queue() -> Vec<RawKeyEvent> {
    let mut out = Vec::new();
    if let Ok(mut q) = KEY_QUEUE.lock() {
        out.extend(q.drain(..));
    }
    out
}

#[cfg(test)]
fn enqueue_for_test(ev: RawKeyEvent) {
    if let Ok(mut q) = KEY_QUEUE.lock() {
        if q.len() >= MAX_QUEUE_LEN {
            q.pop_front();
        }
        q.push_back(ev);
    }
}

fn drain_queue_discard() {
    if let Ok(mut q) = KEY_QUEUE.lock() {
        q.clear();
    }
}

unsafe fn sample_modifiers() -> Modifiers {
    Modifiers {
        ctrl: unsafe { GetAsyncKeyState(VK_CONTROL.0 as i32) } < 0,
        shift: unsafe { GetAsyncKeyState(VK_SHIFT.0 as i32) } < 0,
        alt: unsafe { GetAsyncKeyState(VK_MENU.0 as i32) } < 0,
        win: unsafe { GetAsyncKeyState(VK_LWIN.0 as i32) } < 0 || unsafe { GetAsyncKeyState(VK_RWIN.0 as i32) } < 0,
    }
}

unsafe extern "system" fn ll_keyboard_proc(ncode: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if ncode == HC_ACTION as i32 {
        let msg = wparam.0 as u32;
        if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN {
            let kb = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
            let vk = (kb.vkCode & 0xFFFF) as u16;
            let is_extended = (kb.flags.0 & LLKHF_EXTENDED.0) != 0;
            let mods = unsafe { sample_modifiers() };
            // 普通文字在钩子入口丢弃，避免排队时暂存输入。AltGr 也可能输入字符。
            let printable = matches!(vk,0x20|0x30..=0x39|0x41..=0x5a|0x60..=0x6f|0xba..=0xe2);
            let shortcut = mods.win || (mods.alt ^ mods.ctrl);
            if (typing_enabled() || !printable || shortcut)
                && let Ok(mut q) = KEY_QUEUE.try_lock()
            {
                if q.len() >= MAX_QUEUE_LEN {
                    q.pop_front();
                }
                q.push_back(RawKeyEvent { vk, mods, is_extended });
            }
        }
    }
    unsafe { CallNextHookEx(None, ncode, wparam, lparam) }
}

/// 将活跃键帽列表绘制到录制帧底部居中（小录制区自动按比例收敛并防越界）。
pub fn render_pills(frame: &mut Pixmap, pills: &VecDeque<KeyPill>) {
    if pills.is_empty() {
        return;
    }
    let fw = frame.width() as i32;
    let fh = frame.height() as i32;
    if fw < 32 || fh < 24 {
        return;
    }

    let scale = (fw.min(fh) as f32 / 240.0).clamp(0.68, 1.0);
    let font_size = (13.5 * scale).max(10.0);
    let spec = dwrite::FontSpec::ui_medium(font_size);
    let pad_x = (11.0 * scale).round() as i32;
    let pad_y = (5.0 * scale).round() as i32;
    let gap = (8.0 * scale).round() as i32;
    let side_margin = (8.0 * scale).round() as i32;
    let bottom_margin = (16.0 * scale).round() as i32;
    let radius = 7.5 * scale;
    let max_row_w = (fw - side_margin * 2).max(20);

    struct Measured<'a> {
        pill: &'a KeyPill,
        label: String,
        tw: f32,
        th: f32,
        w: i32,
        h: i32,
    }

    let mut items: Vec<Measured<'_>> = pills
        .iter()
        .filter(|p| p.fade_alpha() > 0.01)
        .map(|pill| {
            let label = pill.display_label();
            let (tw, th) = dwrite::measure(&label, &spec);
            let w = (tw.ceil() as i32 + pad_x * 2).max((26.0 * scale).round() as i32);
            let h = (th.ceil() as i32 + pad_y * 2).max((22.0 * scale).round() as i32);
            Measured {
                pill,
                label,
                tw,
                th,
                w,
                h,
            }
        })
        .collect();

    if items.is_empty() {
        return;
    }

    // 超宽时从最旧键帽开始裁剪，至少保留最新一颗并夹紧宽度
    while items.len() > 1 {
        let total: i32 = items.iter().map(|m| m.w).sum::<i32>() + gap * (items.len() as i32 - 1);
        if total <= max_row_w {
            break;
        }
        items.remove(0);
    }
    if items.len() == 1 && items[0].w > max_row_w {
        items[0].w = max_row_w;
    }

    let total_w: i32 = items.iter().map(|m| m.w).sum::<i32>() + gap * (items.len() as i32 - 1);
    let row_h = items.iter().map(|m| m.h).max().unwrap_or(24).min(fh - 4);
    let mut cur_x = ((fw - total_w) / 2).clamp(side_margin, (fw - total_w - side_margin).max(0));
    let y = (fh - bottom_margin - row_h).max(2);

    for item in items {
        let alpha = item.pill.fade_alpha();
        let rect = SelRect {
            x: cur_x,
            y,
            w: item.w,
            h: row_h,
        };
        let shadow_rect = SelRect {
            x: rect.x,
            y: (rect.y + 2).min(fh - rect.h),
            w: rect.w,
            h: rect.h,
        };
        let shadow = [
            PILL_SHADOW_RGB[0],
            PILL_SHADOW_RGB[1],
            PILL_SHADOW_RGB[2],
            (PILL_SHADOW_ALPHA * alpha).round().clamp(0.0, 255.0) as u8,
        ];
        rounded_rect(frame, shadow_rect, radius, shadow, None);

        let bg = [
            PILL_BG_RGB[0],
            PILL_BG_RGB[1],
            PILL_BG_RGB[2],
            (PILL_BG_ALPHA * alpha).round().clamp(0.0, 255.0) as u8,
        ];
        let (brgb, ba) = if item.pill.is_combo() {
            (COMBO_BORDER_RGB, COMBO_BORDER_ALPHA)
        } else {
            (PILL_BORDER_RGB, PILL_BORDER_ALPHA)
        };
        let border = [brgb[0], brgb[1], brgb[2], (ba * alpha).round().clamp(0.0, 255.0) as u8];
        rounded_rect(frame, rect, radius, bg, Some(border));

        let fg = [
            PILL_TEXT_RGB[0],
            PILL_TEXT_RGB[1],
            PILL_TEXT_RGB[2],
            (255.0 * alpha).round().clamp(0.0, 255.0) as u8,
        ];
        let tx = rect.x as f32 + (rect.w as f32 - item.tw) / 2.0;
        let ty = rect.y as f32 + (rect.h as f32 - item.th) / 2.0;
        dwrite::draw(frame, Point::new(tx, ty), &item.label, &spec, fg, Transform::identity());

        cur_x += item.w + gap;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(vk: u16, mods: Modifiers) -> RawKeyEvent {
        RawKeyEvent {
            vk,
            mods,
            is_extended: false,
        }
    }

    #[test]
    fn formats_common_combos_and_special_keys() {
        let ctrl = Modifiers {
            ctrl: true,
            ..Default::default()
        };
        let ctrl_shift = Modifiers {
            ctrl: true,
            shift: true,
            ..Default::default()
        };
        let alt = Modifiers {
            alt: true,
            ..Default::default()
        };

        assert_eq!(format_key_event(ev(b'C' as u16, ctrl)).unwrap().0, "Ctrl + C");
        assert_eq!(
            format_key_event(ev(b'S' as u16, ctrl_shift)).unwrap().0,
            "Ctrl + Shift + S"
        );
        assert_eq!(format_key_event(ev(VK_TAB.0, alt)).unwrap().0, "Alt + Tab");
        assert_eq!(
            format_key_event(ev(VK_RETURN.0, Modifiers::default())).unwrap().0,
            "Enter"
        );
        assert_eq!(
            format_key_event(ev(VK_ESCAPE.0, Modifiers::default())).unwrap().0,
            "Esc"
        );
        assert_eq!(
            format_key_event(ev(VK_BACK.0, Modifiers::default())).unwrap().0,
            "Backspace"
        );
        assert_eq!(
            format_key_event(ev(VK_SPACE.0, Modifiers::default())).unwrap().0,
            "Space"
        );
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_F12;
        assert_eq!(format_key_event(ev(VK_F1.0, Modifiers::default())).unwrap().0, "F1");
        assert_eq!(format_key_event(ev(VK_F12.0, Modifiers::default())).unwrap().0, "F12");
        assert_eq!(format_key_event(ev(VK_UP.0, Modifiers::default())).unwrap().0, "↑");
        assert_eq!(format_key_event(ev(VK_DOWN.0, Modifiers::default())).unwrap().0, "↓");
        assert_eq!(format_key_event(ev(VK_LEFT.0, Modifiers::default())).unwrap().0, "←");
        assert_eq!(format_key_event(ev(VK_RIGHT.0, Modifiers::default())).unwrap().0, "→");
        assert_eq!(format_key_event(ev(b'9' as u16, Modifiers::default())).unwrap().0, "9");
        // 修饰键自身不拼出 "Ctrl + Ctrl"
        let (lbl, mod_only, eff) = format_key_event(ev(VK_LCONTROL.0, Modifiers::default())).unwrap();
        assert_eq!(lbl, "Ctrl");
        assert!(mod_only);
        assert!(eff.ctrl);
    }

    #[test]
    fn coalesces_modifier_repeats_upgrades_combos_and_dedups_autorepeat() {
        let mut ks = KeystrokeAnnotator::new();
        let ctrl = Modifiers {
            ctrl: true,
            ..Default::default()
        };

        // 长按 Ctrl 连发只保留一颗 "Ctrl"，不产生 "Ctrl ×2"
        ks.push_event(ev(VK_LCONTROL.0, Modifiers::default()));
        ks.push_event(ev(VK_LCONTROL.0, ctrl));
        assert_eq!(ks.active_pills().len(), 1);
        assert_eq!(ks.active_pills()[0].display_label(), "Ctrl");

        // 随后按下 C 升级成单一 "Ctrl + C" 键帽
        ks.push_event(ev(b'C' as u16, ctrl));
        assert_eq!(ks.active_pills().len(), 1);
        assert_eq!(ks.active_pills()[0].display_label(), "Ctrl + C");

        // 快速连按 A 三次合并为 "A ×3"
        ks.push_event(ev(b'A' as u16, Modifiers::default()));
        ks.push_event(ev(b'A' as u16, Modifiers::default()));
        ks.push_event(ev(b'A' as u16, Modifiers::default()));
        assert_eq!(ks.active_pills().len(), 2);
        assert_eq!(ks.active_pills()[1].display_label(), "A ×3");

        // 超过 3 颗自动淘汰最旧项
        ks.push_event(ev(b'B' as u16, Modifiers::default()));
        ks.push_event(ev(b'D' as u16, Modifiers::default()));
        assert_eq!(ks.active_pills().len(), MAX_ACTIVE_PILLS);
        let labels: Vec<String> = ks.active_pills().iter().map(KeyPill::display_label).collect();
        assert_eq!(labels, vec!["A ×3", "B", "D"]);
    }

    #[test]
    fn ttl_fade_curve_and_expiration() {
        let mut ks = KeystrokeAnnotator::new();
        ks.push_event(ev(VK_RETURN.0, Modifiers::default()));
        assert!((ks.active_pills()[0].fade_alpha() - 1.0).abs() < 1e-5);

        let mut frame = Pixmap::new(320, 180).unwrap();
        frame.fill(tiny_skia::Color::from_rgba8(245, 245, 245, 255));

        // 1100ms 时仍保持完全不透明
        ks.advance_and_render(&mut frame, 1100);
        assert_eq!(ks.active_pills().len(), 1);
        assert!((ks.active_pills()[0].fade_alpha() - 1.0).abs() < 1e-5);

        // 1250ms（淡出中点）约为 0.5
        ks.advance_and_render(&mut frame, 150);
        assert_eq!(ks.active_pills().len(), 1);
        let mid = ks.active_pills()[0].fade_alpha();
        assert!((0.45..=0.55).contains(&mid), "中段透明度应接近 0.5，实际 {mid}");

        // 达到 1400ms 后自动移除
        ks.advance_and_render(&mut frame, 150);
        assert!(ks.active_pills().is_empty());
    }

    #[test]
    fn renders_keycap_pills_onto_normal_and_small_pixmaps() {
        let mut ks = KeystrokeAnnotator::new();
        ks.push_event(ev(
            b'S' as u16,
            Modifiers {
                ctrl: true,
                shift: true,
                ..Default::default()
            },
        ));
        ks.push_event(ev(VK_SPACE.0, Modifiers::default()));

        let mut frame = Pixmap::new(400, 240).unwrap();
        frame.fill(tiny_skia::Color::from_rgba8(245, 245, 245, 255));
        ks.advance_and_render(&mut frame, 16);

        // 底部区域应绘出暖炭色键帽底色与象牙文字
        let bottom_start = 170 * 400 * 4;
        let dark_pills = frame.data()[bottom_start..]
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[0] < 80 && px[1] < 80 && px[2] < 80)
            .count();
        assert!(dark_pills > 150, "底部应绘制暖炭键帽：dark_pills={dark_pills}");

        // 极小录制区域自动夹紧不崩溃
        let mut tiny = Pixmap::new(96, 60).unwrap();
        tiny.fill(tiny_skia::Color::from_rgba8(240, 240, 240, 255));
        ks.advance_and_render(&mut tiny, 16);
        let any_dark = tiny
            .data()
            .as_chunks::<4>()
            .0
            .iter()
            .any(|px| px[0] < 90 && px[1] < 90 && px[2] < 90);
        assert!(any_dark, "小录制区也应安全绘出裁剪后的键帽");
    }

    #[test]
    fn final_keystroke_flush_drains_inflight_events_renders_and_clears_state() {
        let mut ks = KeystrokeAnnotator::new();
        // 已有修饰键在途等待组合，停录瞬间到达主键 S 与 Enter
        ks.push_event(ev(VK_LCONTROL.0, Modifiers::default()));
        let ctrl = Modifiers {
            ctrl: true,
            ..Default::default()
        };

        let mut frame = Pixmap::new(400, 240).unwrap();
        frame.fill(tiny_skia::Color::from_rgba8(245, 245, 245, 255));
        let rendered = ks.flush_final_with_events(
            &mut frame,
            40,
            [ev(b'S' as u16, ctrl), ev(VK_RETURN.0, Modifiers::default())],
        );
        assert!(rendered, "在途按键应被合入并冲刷绘出到尾帧");
        assert!(ks.active_pills().is_empty(), "冲刷收尾后应清空残留键帽状态");

        let bottom_start = 170 * 400 * 4;
        let dark_pills = frame.data()[bottom_start..]
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[0] < 80 && px[1] < 80 && px[2] < 80)
            .count();
        assert!(
            dark_pills > 150,
            "尾帧底部应保留冲刷出的按键提示：dark_pills={dark_pills}"
        );

        // 无在途事件且无活跃键帽时返回 false 且不污染画布
        let mut clean = Pixmap::new(200, 120).unwrap();
        clean.fill(tiny_skia::Color::from_rgba8(245, 245, 245, 255));
        assert!(!ks.flush_final_with_events(&mut clean, 40, []));
    }

    #[test]
    fn flush_final_onto_frame_consumes_global_key_queue_before_discard() {
        drain_queue_discard();
        enqueue_for_test(ev(VK_RETURN.0, Modifiers::default()));

        let mut ks = KeystrokeAnnotator::new();
        let mut frame = Pixmap::new(320, 180).unwrap();
        frame.fill(tiny_skia::Color::from_rgba8(245, 245, 245, 255));
        assert!(ks.flush_final_onto_frame(&mut frame, 16));
        assert!(ks.active_pills().is_empty());
        assert!(drain_queue().is_empty(), "全局 KEY_QUEUE 在冲刷后应被彻底清空");
    }
}
