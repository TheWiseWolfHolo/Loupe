// SPDX-License-Identifier: GPL-3.0-only
//! 光标：按鼠标位置实时选择形状——
//! 手柄 → 对应方向缩放光标、空格 → 抓手、对象内部 → 十字（要画新标注）、
//! `Ctrl` + 对象与选中对象包围框边缘 → 四向移动。
//! 判定直接复用 `pick::pick_target`，保证「看到的光标 = 按下会发生的事」。
//! 自绘形状（十字 / 抓手）见 `paint`，方向与移动光标用系统内置。

mod paint;
mod radius;

use paint::cross_cursor;

use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, HCURSOR, IDC_ARROW, IDC_CROSS, IDC_HAND, IDC_IBEAM, IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS,
    IDC_SIZENWSE, IDC_SIZEWE, LoadCursorW, SetCursor,
};
use windows::core::PCWSTR;

use super::objedit::ObjHandle;
use super::pick::{Handle, PickTarget};
use super::ui::Ui;
use super::wndproc::space_down;

/// 光标画布基准边长（100% DPI）：各形状按 `ui.px(CANVAS_BASE)` 等比缩放。
pub(super) const CANVAS_BASE: f32 = 32.0;

/// 光标形状：箭头（工具栏）、十字（默认）、抓手（空格移动选区）、移动与四个方向缩放。
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Shape {
    /// 系统箭头：覆盖层工具栏上（按钮是点击目标，不是绘制区）。
    Arrow,
    /// 文本选字 I-Beam 光标（原位 OCR 悬停文字行时）。
    IBeam,
    /// 系统手型点击指针（智能打码候选细框可单击开关）。
    Pointer,
    Cross,
    Hand,
    /// 四向移动（对象本体、曲线控制柄、选区移动）。
    Move,
    NS,
    WE,
    Nwse,
    Nesw,
    /// 圆角控制柄：自绘圆弧光标，Win32 没有内置对应形状。
    Radius,
}

impl Shape {
    fn cursor(self, ui: Ui) -> HCURSOR {
        match self {
            Shape::Arrow => load(IDC_ARROW),
            Shape::IBeam => load(IDC_IBEAM),
            Shape::Pointer => load(IDC_HAND),
            Shape::Cross => cross_cursor(ui),
            Shape::Hand => paint::hand_cursor(ui),
            Shape::Move => load(IDC_SIZEALL),
            Shape::NS => load(IDC_SIZENS),
            Shape::WE => load(IDC_SIZEWE),
            Shape::Nwse => load(IDC_SIZENWSE),
            Shape::Nesw => load(IDC_SIZENESW),
            Shape::Radius => radius::radius_cursor(ui),
        }
    }
}

/// 系统光标句柄（进程共享，`LoadCursorW` 只是查表，无需额外缓存）。
fn load(id: PCWSTR) -> HCURSOR {
    unsafe { LoadCursorW(None, id).unwrap_or_default() }
}

/// 窗口类默认光标（系统十字）：真正的光标由 `WM_SETCURSOR` 主动 `SetCursor`，
/// 这里只做兜底——窗口类不持有会随 DPI 重建的自绘光标句柄。
pub(in crate::overlay) fn class_cursor() -> HCURSOR {
    load(IDC_CROSS)
}

/// 选区手柄 → 光标形状。
fn sel_shape(h: Handle) -> Shape {
    match h {
        Handle::N | Handle::S => Shape::NS,
        Handle::E | Handle::W => Shape::WE,
        Handle::NW | Handle::SE => Shape::Nwse,
        Handle::NE | Handle::SW => Shape::Nesw,
        Handle::Move => Shape::Move,
    }
}

/// 对象手柄 → 光标形状。
fn obj_shape(h: ObjHandle) -> Shape {
    match h {
        ObjHandle::N | ObjHandle::S => Shape::NS,
        ObjHandle::E | ObjHandle::W => Shape::WE,
        ObjHandle::NW | ObjHandle::SE => Shape::Nwse,
        ObjHandle::NE | ObjHandle::SW => Shape::Nesw,
        // 箭头端点：拖动即拉长 / 改向；直线端点与折线顶点同理；圆角控制柄：自绘圆弧光标
        ObjHandle::ArrowFrom
        | ObjHandle::ArrowTo
        | ObjHandle::LineFrom
        | ObjHandle::LineTo
        | ObjHandle::Vertex(_)
        | ObjHandle::Move => Shape::Move,
        ObjHandle::Radius => Shape::Radius,
    }
}

impl super::Overlay {
    /// 按鼠标位置设置光标。
    pub(super) fn apply_cursor_at(&self, x: i32, y: i32) {
        unsafe {
            let _ = SetCursor(Some(self.cursor_at(x, y).cursor(self.ui)));
        }
    }

    /// 按当前鼠标屏幕位置刷新光标（`WM_SETCURSOR`、空格按下/松开时用）。
    pub(super) fn apply_cursor_now(&self, hwnd: HWND) {
        let mut p = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut p);
            let _ = ScreenToClient(hwnd, &mut p);
        }
        self.apply_cursor_at(p.x, p.y);
    }

    /// 当前位置的光标形状。直接复用 `interaction::on_lbutton_down` 的命中判定
    /// （`pick::pick_target`），保证「看到的光标 = 按下会发生的事」。
    pub(super) fn cursor_at(&self, x: i32, y: i32) -> Shape {
        if self.ocr_active() {
            return if self.ocr_wants_ibeam() {
                Shape::IBeam
            } else {
                Shape::Arrow
            };
        }
        // 拖动中：沿用按下时对应的形状，不因鼠标暂时离开手柄而变回十字
        if let Some(d) = &self.obj_drag {
            return obj_shape(d.handle);
        }
        if self.ctrl_drag.is_some() {
            return Shape::Move;
        }
        if let Some(d) = &self.drag {
            return sel_shape(d.handle);
        }
        if self.draft.is_some() {
            return Shape::Cross;
        }
        // 工具栏与弹出面板（字体列表 / 取色 / 线型 / 徽标形态 / 新版工具栏浮层）是点击目标而非绘制区
        if self.over_font_list(x, y)
            || self.over_color_panel(x, y)
            || self.over_line_menu(x, y)
            || self.over_badge_menu(x, y)
            || self.over_toolbar_popover(x, y)
        {
            return Shape::Arrow;
        }
        // 取色拖动或滑条拖动中即使移出控件也保持箭头，避免拖出边界时闪回十字
        if self.color_panel_dragging() || self.blur_slider_drag.is_some() || self.size_slider_drag.is_some() {
            return Shape::Arrow;
        }
        if self.bar_drag.is_some() {
            return Shape::Move;
        }
        if let Some(bar) = &self.bar
            && bar.contains_chrome(x, y)
        {
            return if bar.grip.is_some_and(|g| super::geometry::in_rect(g, x, y)) {
                Shape::Move
            } else {
                Shape::Arrow
            };
        }
        // 外置浮动滚动条：悬停或拖拽滑块时保持系统箭头，不切十字画笔
        if self.edit_scrollbar_dragging() || self.over_edit_scrollbar(x, y) {
            return Shape::Arrow;
        }
        // 空格按住时抓手优先：此时鼠标在哪都能拖选区（cursor_at 先跳过工具栏判定）
        if space_down() {
            return Shape::Hand;
        }
        match self.pick_target(x, y, super::wndproc::ctrl_down()) {
            PickTarget::ObjHandle(_, h) => obj_shape(h),
            // 曲线控制柄：拖动改变弯曲程度，用四向移动光标
            PickTarget::CurveCtrl(_) => Shape::Move,
            PickTarget::SelHandle(h) => sel_shape(h),
            PickTarget::MoveSelection | PickTarget::ObjBody(_) => Shape::Move,
            // 智能打码候选细框悬停时显示手型，提示单击可逐块开关；其余区域走十字绘制
            PickTarget::Inside(_) | PickTarget::InsideEmpty => {
                if self.hit_smart_mask_candidate(x, y).is_some() {
                    Shape::Pointer
                } else {
                    Shape::Cross
                }
            }
            PickTarget::None => Shape::Cross,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 手柄 → 光标形状映射（光标必须与按下左键会发生的事一致）。
    #[test]
    fn handle_shapes_map_to_directions() {
        for (h, s) in [
            (ObjHandle::N, Shape::NS),
            (ObjHandle::S, Shape::NS),
            (ObjHandle::E, Shape::WE),
            (ObjHandle::W, Shape::WE),
            (ObjHandle::NW, Shape::Nwse),
            (ObjHandle::SE, Shape::Nwse),
            (ObjHandle::NE, Shape::Nesw),
            (ObjHandle::SW, Shape::Nesw),
            (ObjHandle::Move, Shape::Move),
            (ObjHandle::ArrowFrom, Shape::Move),
            (ObjHandle::ArrowTo, Shape::Move),
            (ObjHandle::LineFrom, Shape::Move),
            (ObjHandle::LineTo, Shape::Move),
            (ObjHandle::Vertex(0), Shape::Move),
            (ObjHandle::Radius, Shape::Radius),
        ] {
            assert_eq!(obj_shape(h), s, "对象手柄 {h:?} 光标映射错误");
        }
        assert_eq!(sel_shape(Handle::N), Shape::NS);
        assert_eq!(sel_shape(Handle::W), Shape::WE);
        assert_eq!(sel_shape(Handle::NW), Shape::Nwse);
        assert_eq!(sel_shape(Handle::SE), Shape::Nwse);
        assert_eq!(sel_shape(Handle::NE), Shape::Nesw);
        assert_eq!(sel_shape(Handle::SW), Shape::Nesw);
        assert_eq!(sel_shape(Handle::Move), Shape::Move);
    }
}
