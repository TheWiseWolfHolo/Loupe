// SPDX-License-Identifier: GPL-3.0-only
//! 滚轮调整：悬停对象上时连续调整该对象的线宽 / 模糊半径 / 字号，
//! 悬停空白时只改下一次绘制的默认值（`Ctrl` 3 倍步进）。
//! 命中用整块命中（`pick::hit_object`）：与「画还是拖」无关，不参与的通道分流。
//! 从 `pick` 拆出：那里是命中测试，这里是属性调整。

use crate::editor::Kind;

use super::geometry::{expand_rect, union_rect};

/// 判断画布滚轮是否允许调整标注工具/对象尺寸参数。
/// 开启 `tuning.shot.disable_wheel_tool_switch` 后屏蔽画布普通滚轮修改标注尺寸与工具参数，
/// 弹出列表滚动及 `Ctrl` 修饰手势仍按原路径工作。
pub(crate) fn canvas_wheel_tool_adjust_enabled(disable_wheel_tool_switch: bool, ctrl: bool) -> bool {
    !disable_wheel_tool_switch || ctrl
}

impl super::Overlay {
    /// 鼠标滚轮（美化圆角 + 不透明度）：
    /// - `Ctrl+Shift+滚轮`（美化开启时）：调整导出美化圆角半径（0..=100）；
    /// - `Ctrl+滚轮`：调整水印 / 悬停或选中对象 / 当前工具不透明度；
    /// - 普通滚轮：调整线宽、模糊半径、字号、放大倍率或聚光透明度（受 `disable_wheel_tool_switch` 开关约束）。
    pub(super) fn on_mouse_wheel(&mut self, sx: i32, sy: i32, delta: i16, ctrl: bool, shift: bool) {
        let (x, y) = (sx - self.capture.origin_x, sy - self.capture.origin_y);
        let (c, s, rest) = self.wheel_remainder;
        let sum = if (ctrl, shift) == (c, s) { rest } else { 0 } + i32::from(delta);
        self.wheel_remainder = (ctrl, shift, sum % 120);
        let dir = sum / 120;
        if dir == 0 {
            return;
        }
        // Ctrl+Shift+滚轮：调节导出美化圆角半径
        if ctrl && shift && self.beautify.enabled {
            self.beautify.radius = (self.beautify.radius as i32 + dir * 4).clamp(0, 100) as u32;
            self.repaint_info_pill();
            self.show_notice_toast(&format!("美化圆角 R{}", self.beautify.radius));
            return;
        }
        // Ctrl+滚轮：调节水印 / 对象 / 当前工具不透明度
        if ctrl && !shift {
            self.adjust_opacity_wheel(x, y, dir as f32 * 0.08);
            return;
        }
        if !super::wndproc::alt_down()
            && !canvas_wheel_tool_adjust_enabled(crate::settings::tuning::get().shot.disable_wheel_tool_switch, ctrl)
        {
            return;
        }
        let step = if shift { 3.0 } else { 1.0 } * dir as f32;
        // 文本输入中：滚轮调整输入字号
        if let Some(edit) = self.text_edit.as_mut() {
            edit.font_size = (edit.font_size + step).clamp(10.0, 96.0);
            self.font_size = edit.font_size;
            self.repaint_text_edit();
            self.repaint_toolbar_chrome();
            return;
        }
        if let Some(i) = self.hit_object(x, y) {
            self.adjust_object(i, step);
            return;
        }
        // 空白处滚动：只改默认值，供下一次绘制沿用。
        // 移动态没有待用工具，滚轮不调整任何东西，避免改动不可见参数。
        let Some(tool) = self.mode.tool() else {
            return;
        };
        match tool {
            // 描边类工具（含直线 / 折线 / 椭圆 / 手绘）：线宽连续可调
            crate::editor::Tool::Rect
            | crate::editor::Tool::Arrow
            | crate::editor::Tool::Line
            | crate::editor::Tool::Ellipse
            | crate::editor::Tool::Freehand => {
                self.line_width = (self.line_width + step).clamp(1.0, 32.0);
                self.repaint_toolbar_chrome();
            }
            crate::editor::Tool::Highlight => {
                self.highlight_width = (self.highlight_width + step * 2.0).clamp(8.0, 64.0);
                self.repaint_toolbar_chrome();
            }
            crate::editor::Tool::Text => {
                self.font_size = (self.font_size + step).clamp(10.0, 96.0);
                self.repaint_toolbar_chrome();
            }
            crate::editor::Tool::Blur => {
                let next = (self.blur_radius + step).clamp(4.0, 48.0);
                self.apply_blur_radius(next);
            }
            crate::editor::Tool::Loupe => {
                let r = crate::editor::LOUPE_ZOOM_RANGE;
                self.loupe_zoom = (self.loupe_zoom + step * crate::editor::LOUPE_ZOOM_STEP).clamp(r.0, r.1);
                self.repaint_toolbar_chrome();
            }
            // 序号徽标随字号缩放
            crate::editor::Tool::Number => {
                let r = crate::editor::FONT_SIZE_RANGE;
                self.number_font_size = (self.number_font_size + step).clamp(r.0, r.1);
                self.repaint_toolbar_chrome();
            }
            crate::editor::Tool::Glow => {
                let delta_pct = dir * crate::editor::GLOW_OPACITY_WHEEL_STEP;
                self.adjust_glow_opacity(delta_pct);
            }
        }
    }

    /// `Ctrl+滚轮` 调整不透明度：优先悬停/选中对象（水印单独调水印透明度），其次全局默认不透明度。
    fn adjust_opacity_wheel(&mut self, x: i32, y: i32, delta: f32) {
        let target = self.hit_object(x, y).or(self.selected).or_else(|| {
            self.doc
                .objects()
                .iter()
                .rposition(|o| matches!(o.kind, Kind::Watermark { .. }))
        });
        if let Some(i) = target {
            if matches!(self.doc.objects()[i].kind, Kind::Watermark { .. }) {
                self.doc.begin();
                let mut new_op = 0.28f32;
                let changed = if let Kind::Watermark { opacity, .. } = &mut self.doc.objects_mut()[i].kind {
                    let next = (*opacity + delta).clamp(0.05, 0.95);
                    let c = (next - *opacity).abs() > 0.005;
                    *opacity = next;
                    new_op = next;
                    c
                } else {
                    false
                };
                self.doc.commit(changed);
                if changed && let Some(sel) = self.selection {
                    self.repaint(expand_rect(sel, 4));
                }
                self.show_notice_toast(&format!("水印不透明度 {}%", (new_op * 100.0).round() as i32));
                return;
            }
            let before = self.object_clip(i);
            self.doc.begin();
            let (lo, hi) = crate::editor::OPACITY_RANGE;
            let obj = &mut self.doc.objects_mut()[i];
            let next = (obj.style.opacity + delta).clamp(lo, hi);
            let changed = (next - obj.style.opacity).abs() > 0.005;
            if changed {
                obj.style.opacity = next;
                self.opacity = next;
            }
            self.doc.commit(changed);
            if changed && let Some(d) = union_rect(before, self.object_clip(i)) {
                self.repaint(expand_rect(d, 6));
            }
            self.show_notice_toast(&format!("不透明度 {}%", (next * 100.0).round() as i32));
            return;
        }
        let (lo, hi) = crate::editor::OPACITY_RANGE;
        self.opacity = (self.opacity + delta).clamp(lo, hi);
        self.show_notice_toast(&format!("不透明度 {}%", (self.opacity * 100.0).round() as i32));
    }

    /// 指定对象在画布坐标系下的脏区（水印铺满选区，普通对象经滚动偏移映射回可见画布）。
    fn object_clip(&self, i: usize) -> Option<super::geometry::SelRect> {
        let obj = self.doc.objects().get(i)?;
        if matches!(obj.kind, Kind::Watermark { .. }) {
            return self.selection;
        }
        let c = crate::render::bounds_to_clip(&obj.bounds());
        Some(self.doc_rect_to_canvas(super::geometry::SelRect {
            x: c.0,
            y: c.1,
            w: c.2 - c.0,
            h: c.3 - c.1,
        }))
    }

    /// 调整指定对象的线宽 / 模糊半径 / 字号 / 聚光透明度（差分入撤销栈），并同步全局默认值。
    fn adjust_object(&mut self, i: usize, step: f32) {
        if matches!(self.doc.objects()[i].kind, Kind::Glow { .. }) {
            let delta_pct = (step.round() as i32) * crate::editor::GLOW_OPACITY_WHEEL_STEP;
            self.adjust_glow_opacity(delta_pct);
            return;
        }
        let before = self.object_clip(i);
        self.doc.begin();
        let changed = {
            let obj = &mut self.doc.objects_mut()[i];
            let changed = match &mut obj.kind {
                // 描边类工具（含直线 / 折线 / 椭圆 / 手绘）：线宽连续可调
                Kind::Rect { .. }
                | Kind::Arrow { .. }
                | Kind::Line { .. }
                | Kind::Polyline { .. }
                | Kind::Ellipse { .. }
                | Kind::Freehand { .. } => {
                    let w = (obj.style.width + step).clamp(1.0, 32.0);
                    let changed = (w - obj.style.width).abs() > 0.01;
                    if changed {
                        obj.style.width = w;
                        self.line_width = w;
                    }
                    changed
                }
                Kind::HighlightBrush { width, .. } => {
                    let w = (*width + step * 2.0).clamp(8.0, 64.0);
                    let changed = (w - *width).abs() > 0.01;
                    if changed {
                        *width = w;
                        self.highlight_width = w;
                    }
                    changed
                }
                Kind::Watermark { font_size, .. } => {
                    let fs = (*font_size + step).clamp(12.0, 96.0);
                    let changed = (fs - *font_size).abs() > 0.01;
                    if changed {
                        *font_size = fs;
                    }
                    changed
                }
                Kind::Blur { radius, .. } => {
                    let r = (*radius + step).clamp(4.0, 64.0);
                    let changed = (r - *radius).abs() > 0.01;
                    if changed {
                        *radius = r;
                        self.blur_radius = r;
                    }
                    changed
                }
                Kind::BlurBrush { radius, brush_size, .. } => {
                    let r = (*radius + step).clamp(4.0, 64.0);
                    let changed = (r - *radius).abs() > 0.01;
                    if changed {
                        *radius = r;
                        *brush_size = (r * 2.0).clamp(18.0, 72.0);
                        self.blur_radius = r;
                    }
                    changed
                }
                Kind::Loupe { zoom, .. } => {
                    let r = crate::editor::LOUPE_ZOOM_RANGE;
                    let z = (*zoom + step * crate::editor::LOUPE_ZOOM_STEP).clamp(r.0, r.1);
                    let changed = (z - *zoom).abs() > 0.001;
                    if changed {
                        *zoom = z;
                        self.loupe_zoom = z;
                    }
                    changed
                }
                // 高亮无滚轮属性（聚光已在函数顶部统一分发）
                Kind::Highlight { .. } | Kind::Glow { .. } => false,
                // 序号标记：字号连续可调（徽标圆半径由 remeasure 重算）
                Kind::Number { font_size, .. } => {
                    let r = crate::editor::FONT_SIZE_RANGE;
                    let fs = (*font_size + step).clamp(r.0, r.1);
                    let changed = (*font_size - fs).abs() > 0.01;
                    if changed {
                        *font_size = fs;
                        self.number_font_size = fs;
                    }
                    changed
                }
                // 文本：字号连续可调，同步重建测量缓存
                Kind::Text { font_size, .. } => {
                    let fs =
                        (*font_size + step).clamp(crate::editor::FONT_SIZE_RANGE.0, crate::editor::FONT_SIZE_RANGE.1);
                    let changed = (*font_size - fs).abs() > 0.01;
                    if changed {
                        *font_size = fs;
                        self.font_size = fs;
                    }
                    changed
                }
            };
            // 非文本对象与未变字号下 remeasure 无操作
            if changed {
                crate::render::text::remeasure(&mut obj.kind);
            }
            changed
        };
        self.doc.commit(changed);
        if !changed {
            return;
        }
        let after = self.object_clip(i);
        let dirty = union_rect(before, after);
        if let Some(d) = dirty {
            self.repaint(expand_rect(d, 4));
        }
        // 撤销可用性、工具栏读数与已展开的尺寸滑条浮层同步刷新
        self.repaint_toolbar_chrome();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::tuning::{self, Tuning};

    #[test]
    fn disable_wheel_tool_switch_blocks_canvas_adjust_and_preserves_ctrl() {
        assert!(canvas_wheel_tool_adjust_enabled(false, false));
        assert!(canvas_wheel_tool_adjust_enabled(false, true));
        assert!(!canvas_wheel_tool_adjust_enabled(true, false));
        assert!(canvas_wheel_tool_adjust_enabled(true, true));

        let _guard = crate::ocr::select::OCR_GLOBAL_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let prev = tuning::get();
        let mut t = Tuning::default();
        t.shot.disable_wheel_tool_switch = true;
        tuning::set(t);
        assert!(!canvas_wheel_tool_adjust_enabled(
            tuning::get().shot.disable_wheel_tool_switch,
            false
        ));
        t.shot.disable_wheel_tool_switch = false;
        tuning::set(t);
        assert!(canvas_wheel_tool_adjust_enabled(
            tuning::get().shot.disable_wheel_tool_switch,
            false
        ));
        tuning::set(prev);
    }
}
