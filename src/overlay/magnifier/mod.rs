// SPDX-License-Identifier: GPL-3.0-only
//! 像素放大镜与取色器（选区前 / 框选 / 缩放手柄期间自动跟随光标）：
//! 读取未暗化原图 `original` 的 13×13 像素网格放大显示，`C` 复制当前色值，
//! `Shift` 切换 `HEX / RGB` 格式，确认选区进入标注后自动收起不挡画面。

mod draw;

use std::time::Instant;

use windows::Win32::Foundation::POINT;
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, KillTimer, SetTimer};

use super::Overlay;
use super::geometry::{SelRect, expand_rect, union_rect};
use super::interaction::Phase;
use super::pick::Handle;

pub(super) use draw::draw;

/// 放大镜磨砂边框与发丝线的脏区外扩像素（对齐 `GlassStyle::FloatingBar`）。
pub(super) const DIRTY_PAD: i32 = 3;

/// 复制反馈自动消失定时器 ID（与现有 2..=6 错开，由 `wndproc::tests::timer_ids_are_unique` 守门）。
pub(super) const TIMER_ID: usize = 20;
const COPY_FEEDBACK_MS: u32 = 1100;

/// 色值展示与复制格式（`Shift` 循环切换：HEX 大写 → hex 小写 → RGB → HSL → HSV → CMYK → OKLCH）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(super) enum ColorFmt {
    #[default]
    Hex,
    HexLower,
    Rgb,
    Hsl,
    Hsv,
    Cmyk,
    Oklch,
}

impl ColorFmt {
    pub(super) fn toggle(self) -> Self {
        match self {
            ColorFmt::Hex => ColorFmt::HexLower,
            ColorFmt::HexLower => ColorFmt::Rgb,
            ColorFmt::Rgb => ColorFmt::Hsl,
            ColorFmt::Hsl => ColorFmt::Hsv,
            ColorFmt::Hsv => ColorFmt::Cmyk,
            ColorFmt::Cmyk => ColorFmt::Oklch,
            ColorFmt::Oklch => ColorFmt::Hex,
        }
    }
}

/// 放大镜运行态。
#[derive(Default)]
pub(super) struct Magnifier {
    /// 光标在画布内的物理坐标。
    pub(super) cursor: Option<(i32, i32)>,
    /// 上一次绘制占据的卡片矩形（用于精准脏区擦除）。
    pub(super) rect: Option<SelRect>,
    /// 当前色值格式（HEX / hex / RGB / HSL / HSV / CMYK）。
    pub(super) fmt: ColorFmt,
    /// 最近一次按 `C` 复制的反馈文案（短暂显示后自动恢复色值）。
    pub(super) copied: Option<(String, Instant)>,
    /// 相对坐标原点（`P` 键开启相对选区坐标且有选区时为 `Some((sel.x, sel.y))`）。
    pub(super) rel_origin: Option<(i32, i32)>,
    /// 选区确认后按住 `Alt` 临时呼出的放大镜与十字参考线模式。
    pub(super) alt_peek: bool,
}

/// 穿过 `(cx, cy)` 的一横一竖两条细带（各留 2 像素余量），十字辅助线的脏区。
fn guide_strips(cx: i32, cy: i32, vw: i32, vh: i32) -> [SelRect; 2] {
    [
        SelRect {
            x: 0,
            y: cy - 2,
            w: vw,
            h: 5,
        },
        SelRect {
            x: cx - 2,
            y: 0,
            w: 5,
            h: vh,
        },
    ]
}

impl Overlay {
    /// 放大镜是否应在当前状态可见：未锁定选区、未输入文本，且尚未确认选区、正在框选/调边，或按住 `Alt` 临时取色。
    pub(super) fn magnifier_active(&self) -> bool {
        if self.locked_selection || self.text_edit.is_some() {
            return false;
        }
        if self.selection.is_none() {
            return true;
        }
        self.magnifier.alt_peek
            || self.phase == Phase::Selecting
            || matches!(self.drag, Some(d) if d.handle != Handle::Move)
    }

    /// 同步放大镜的相对坐标原点（`P` 键与选区变更后刷新）。
    pub(super) fn sync_magnifier_rel_origin(&mut self) {
        self.magnifier.rel_origin = if self.relative_coords {
            self.selection.map(|s| (s.x, s.y))
        } else {
            None
        };
    }

    /// 选区确认后按住 / 松开 `Alt` 临时显示 / 收起放大镜与十字参考线。
    pub(super) fn set_alt_peek_magnifier(&mut self, on: bool) {
        if self.magnifier.alt_peek == on {
            return;
        }
        if on
            && (self.locked_selection
                || self.text_edit.is_some()
                || self.obj_drag.is_some()
                || self.selection.is_none())
        {
            return;
        }
        let prev_sel = self.selection;
        let old_rect = self.magnifier.rect;
        self.magnifier.alt_peek = on;
        self.sync_magnifier_rel_origin();
        if on {
            let mut pt = POINT::default();
            if unsafe { GetCursorPos(&mut pt) }.is_ok() {
                let (cx, cy) = (pt.x - self.capture.origin_x, pt.y - self.capture.origin_y);
                let (vw, vh) = (self.display.width() as i32, self.display.height() as i32);
                let card = draw::card_rect(cx, cy, vw, vh, self.ui);
                self.magnifier.cursor = Some((cx, cy));
                self.magnifier.rect = Some(card);
                let dirty = union_rect(prev_sel, Some(expand_rect(card, DIRTY_PAD)));
                if let Some(d) = dirty {
                    self.repaint(d);
                }
            }
        } else {
            self.magnifier.rect = None;
            let dirty = union_rect(prev_sel, old_rect.map(|r| expand_rect(r, DIRTY_PAD)));
            if let Some(d) = dirty {
                self.repaint(d);
            }
        }
    }

    /// 窗口显示前按当前光标预画放大镜（避免首帧闪烁）。
    pub(super) fn prime_magnifier_at_cursor(&mut self) {
        if !self.magnifier_active() {
            return;
        }
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_err() {
            return;
        }
        let (x, y) = (pt.x - self.capture.origin_x, pt.y - self.capture.origin_y);
        let (vw, vh) = (self.display.width() as i32, self.display.height() as i32);
        if x < 0 || y < 0 || x >= vw || y >= vh {
            return;
        }
        let rect = draw::card_rect(x, y, vw, vh, self.ui);
        self.magnifier.cursor = Some((x, y));
        self.magnifier.rect = Some(rect);
        let _ = self.draw_region(expand_rect(rect, DIRTY_PAD));
    }

    /// 鼠标移动时更新放大镜位置，仅重绘旧/新卡片脏区（Alt 临时预览时同步重绘选区十字线）。
    pub(super) fn update_magnifier(&mut self, x: i32, y: i32) {
        if !self.magnifier_active() {
            self.hide_magnifier();
            return;
        }
        self.sync_magnifier_rel_origin();
        let old = self.magnifier.rect;
        let old_cursor = self.magnifier.cursor;
        let (vw, vh) = (self.display.width() as i32, self.display.height() as i32);
        let new = draw::card_rect(x, y, vw, vh, self.ui);
        self.magnifier.cursor = Some((x, y));
        self.magnifier.rect = Some(new);
        // 全屏十字辅助线：只重画旧位置和新位置各一横一竖四条细带
        if self.selection.is_none() && crate::settings::tuning::get().shot.guides {
            for (cx, cy) in old_cursor.into_iter().chain([(x, y)]) {
                for strip in guide_strips(cx, cy, vw, vh) {
                    self.repaint(strip);
                }
            }
        }
        let mut dirty = union_rect(
            old.map(|r| expand_rect(r, DIRTY_PAD)),
            Some(expand_rect(new, DIRTY_PAD)),
        );
        if self.magnifier.alt_peek
            && let Some(sel) = self.selection
        {
            dirty = union_rect(dirty, Some(sel));
        }
        if let Some(d) = dirty {
            self.repaint(d);
        }
    }

    /// 状态切换（如松开选区、全屏选区）后同步放大镜显隐。
    pub(super) fn sync_magnifier_visibility(&mut self) {
        if !self.magnifier_active() {
            self.hide_magnifier();
        }
    }

    /// 隐藏放大镜并擦除旧矩形。
    pub(super) fn hide_magnifier(&mut self) {
        if let Some(old) = self.magnifier.rect.take() {
            self.repaint(expand_rect(old, DIRTY_PAD));
            // 辅助线跟着放大镜一起收起
            if crate::settings::tuning::get().shot.guides
                && let Some((cx, cy)) = self.magnifier.cursor
            {
                let (vw, vh) = (self.display.width() as i32, self.display.height() as i32);
                for strip in guide_strips(cx, cy, vw, vh) {
                    self.repaint(strip);
                }
            }
        }
    }

    /// 放大镜可见时按 `C` 复制当前像素色值，返回是否消费按键。
    pub(super) fn on_magnifier_copy(&mut self) -> bool {
        if !self.magnifier_active() {
            return false;
        }
        let Some((x, y)) = self.magnifier.cursor else {
            return false;
        };
        let rgb = draw::sample_rgb(&self.original, x, y);
        let code = draw::format_color(rgb, self.magnifier.fmt);
        self.flash_magnifier_copy(&code);
        true
    }

    /// 放大镜可见时按 `Alt+C` 复制当前光标坐标（支持相对选区坐标与全局坐标），返回是否消费按键。
    pub(super) fn on_magnifier_copy_coords(&mut self) -> bool {
        if !self.magnifier_active() {
            return false;
        }
        let Some((x, y)) = self.magnifier.cursor else {
            return false;
        };
        let (sx, sy) = match self.magnifier.rel_origin {
            Some((rx, ry)) => (x - rx, y - ry),
            None => (x + self.capture.origin_x, y + self.capture.origin_y),
        };
        let coords = format!("{sx}, {sy}");
        self.flash_magnifier_copy(&coords);
        true
    }

    /// 绘制模式下按 `C` 直接吸取光标下原图像素色写入当前色块并作用于选中对象。
    pub(super) fn on_eyedropper_pick(&mut self) -> bool {
        if self.selection.is_none() || self.mode.tool().is_none() {
            return false;
        }
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_err() {
            return false;
        }
        let (x, y) = (pt.x - self.capture.origin_x, pt.y - self.capture.origin_y);
        // 滚动长图编辑模式下从 1:1 原图采样（而非窗口背后被遮挡的桌面截屏）
        let rgb = if let Some(sel) = self.selection
            && let Some(es) = self.edit_scroll.as_ref()
            && sel.contains(x, y)
        {
            draw::sample_rgb(&es.full_image, x - sel.x + es.scroll_x, y - sel.y + es.scroll_y)
        } else {
            draw::sample_rgb(&self.original, x, y)
        };
        let color = [rgb[0], rgb[1], rgb[2], 255];
        let slot = if self.color_index < crate::editor::SOLID_COUNT {
            self.color_index
        } else {
            0
        };
        self.colors[slot] = color;
        self.color_index = slot;
        crate::editor::colors_store(self.colors);
        crate::editor::color_index_store(slot);
        self.style_selected();
        self.repaint_toolbar_chrome();
        let hex = draw::format_color(rgb, ColorFmt::Hex);
        self.show_notice_toast(&format!("颜色已吸取 {hex}"));
        true
    }

    fn flash_magnifier_copy(&mut self, value: &str) {
        if let Err(e) = crate::output::clipboard::CopyTicket::begin(self.private).text(value) {
            self.show_notice_toast(&e);
            return;
        }
        self.magnifier.copied = Some((format!("已复制 {value}"), Instant::now()));
        unsafe {
            let _ = SetTimer(Some(self.hwnd), TIMER_ID, COPY_FEEDBACK_MS, None);
        }
        if let Some(r) = self.magnifier.rect {
            self.repaint(expand_rect(r, DIRTY_PAD));
        }
    }

    /// 放大镜可见时按 `Shift` 切换 `HEX / RGB` 色值格式，返回是否消费按键。
    pub(super) fn on_magnifier_toggle_fmt(&mut self) -> bool {
        if !self.magnifier_active() {
            return false;
        }
        self.magnifier.fmt = self.magnifier.fmt.toggle();
        self.magnifier.copied = None;
        if let Some(r) = self.magnifier.rect {
            self.repaint(expand_rect(r, DIRTY_PAD));
        }
        true
    }

    /// 复制反馈定时器到期：恢复正常色值显示。
    pub(super) fn on_magnifier_timer(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_ID);
        }
        if self.magnifier.copied.take().is_some()
            && let Some(r) = self.magnifier.rect
        {
            self.repaint(expand_rect(r, DIRTY_PAD));
        }
    }
}
