// SPDX-License-Identifier: GPL-3.0-only
//! 绘制草稿：在选区内拖拽时的临时对象与提交。
//! 文本工具不产生草稿（走输入状态机，见 `textinput`）。

use crate::editor::{Badge, BadgeMark, Kind, LineShape, Object, Point, Tool};
use crate::render;

use super::super::geometry::{SelRect, expand_rect, union_rect};
use super::super::pick::is_degenerate;

/// 手绘采样最小间距（物理像素）：相邻点距离超过它才追加，
/// 避免同一像素内高频率移动产生海量点。
const FREEHAND_MIN_STEP: f32 = 2.0;

/// 手绘增量脏区：只覆盖「上一采样点 → 新采样点」这一段，外扩半个线宽。
/// 笔画只追加，已画好的段不会变，无需每帧重绘整笔包围盒。
/// 取整与 `render::bounds_to_clip` 一致（floor / ceil 后再多 1px）。
#[cfg(test)]
fn segment_region(a: Point, b: Point, width: f32) -> SelRect {
    segment_region_pad(a, b, width * 0.5 + 1.0)
}

fn segment_region_pad(a: Point, b: Point, pad: f32) -> SelRect {
    let x0 = (a.x.min(b.x) - pad).floor() as i32;
    let y0 = (a.y.min(b.y) - pad).floor() as i32;
    let x1 = (a.x.max(b.x) + pad).ceil() as i32 + 1;
    let y1 = (a.y.max(b.y) + pad).ceil() as i32 + 1;
    SelRect {
        x: x0,
        y: y0,
        w: x1 - x0,
        h: y1 - y0,
    }
}

fn reverse_endpoints(kind: &mut Kind) -> bool {
    match kind {
        Kind::Arrow { from, to, c1, c2 } => {
            std::mem::swap(from, to);
            std::mem::swap(c1, c2);
        }
        Kind::Number { center, tip, .. } => std::mem::swap(center, tip),
        _ => return false,
    }
    true
}

impl super::super::Overlay {
    /// 先点要说明的对象，再往留白处拉出箭尾或序号。已有曲线同时交换两个控制点。
    pub(in crate::overlay) fn reverse_leader(&mut self) -> bool {
        if self.draft.is_some() {
            let before = self.draft_region();
            if !self.draft.as_mut().is_some_and(|d| reverse_endpoints(&mut d.kind)) {
                return false;
            }
            self.reversed_draft = !self.reversed_draft;
            if let Some(rect) = union_rect(before, self.draft_region()) {
                self.repaint(expand_rect(rect, 2));
            }
            return true;
        }
        if self.dragging() {
            return false;
        }
        let Some(i) = self.selected else {
            return false;
        };
        let Some(obj) = self.doc.objects().get(i) else {
            return false;
        };
        if !matches!(obj.kind, Kind::Arrow { .. } | Kind::Number { .. }) {
            return false;
        }
        self.doc.begin();
        reverse_endpoints(&mut self.doc.objects_mut()[i].kind);
        self.doc.commit(true);
        self.refresh_toolbar();
        if let Some(sel) = self.selection {
            self.repaint(expand_rect(sel, 8));
        }
        true
    }

    /// 在选区内开始拖拽绘制标注；文本工具转为点击放置。
    /// 移动态不可绘制：调用方已按模式分流，这里再守一道，免得丢工具后默默画错东西。
    pub(super) fn start_draw(&mut self, x: i32, y: i32) {
        self.reversed_draft = false;
        let (dx, dy) = self.canvas_to_doc(x, y);
        let p = Point::new(dx as f32, dy as f32);
        let Some(tool) = self.mode.tool() else {
            return;
        };
        let kind = match tool {
            Tool::Text => {
                self.begin_text_input(dx, dy);
                return;
            }
            Tool::Rect => Kind::Rect {
                a: p,
                b: p,
                // 圆角不再由工具栏开关控制：新建为直角，选中后拖内侧角的控制柄调
                radius: 0.0,
                filled: self.filled,
            },
            Tool::Arrow => Kind::arrow(p, p),
            Tool::Highlight if crate::overlay::wndproc::shift_down() || self.highlight_brush => Kind::HighlightBrush {
                pts: std::sync::Arc::new(vec![p]),
                width: self.highlight_width,
            },
            Tool::Highlight => Kind::Highlight {
                a: p,
                b: p,
                // 新建默认直角，选中后拖内侧角手柄调（同一套）
                corner: 0.0,
            },
            Tool::Blur if self.blur_brush => Kind::BlurBrush {
                pts: std::sync::Arc::new(vec![p]),
                brush_size: (self.blur_radius * 2.0).clamp(18.0, 72.0),
                radius: self.blur_radius,
                mode: self.blur_mode,
            },
            Tool::Blur => Kind::Blur {
                a: p,
                b: p,
                radius: self.blur_radius,
                corner: 0.0,
                mode: self.blur_mode,
            },
            Tool::Glow => Kind::Glow {
                a: p,
                b: p,
                corner: 0.0,
            },
            Tool::Loupe => Kind::Loupe {
                center: p,
                radius: 0.0,
                zoom: self.loupe_zoom,
            },
            // 序号标记 /徽标：按下即在 p 处放徽标（支持 5 种外观 + 5 种序号格式 + Z/X 手动起号）
            Tool::Number => {
                let mark = if self.badge_mark == BadgeMark::Num {
                    if let Some(n) = self.next_number_override.take() {
                        Badge::Num(n)
                    } else {
                        Badge::create(self.badge_mark, self.doc.objects())
                    }
                } else {
                    Badge::create(self.badge_mark, self.doc.objects())
                };
                let font_size = self.number_font_size;
                Kind::Number {
                    center: p,
                    tip: p,
                    mark,
                    font_size,
                    radius: render::number_radius_formatted(font_size, mark, self.serial_format),
                    style: self.badge_style,
                    format: self.serial_format,
                }
            }
            // 直线 / 波浪线 / 折线
            Tool::Line => match self.line_shape {
                LineShape::Straight => Kind::Line {
                    from: p,
                    to: p,
                    wavy: false,
                },
                LineShape::Wavy => Kind::Line {
                    from: p,
                    to: p,
                    wavy: true,
                },
                LineShape::Polyline => {
                    self.doc.begin();
                    self.draft = Some(Object {
                        kind: Kind::Polyline {
                            pts: std::sync::Arc::new(vec![p, p]),
                            arrow: false,
                        },
                        style: self.current_style(),
                    });
                    self.polyline_drawing = true;
                    return;
                }
            },
            // 椭圆：外接矩形对角同点，拖动时更新 b；填充跟当前开关
            Tool::Ellipse => Kind::Ellipse {
                a: p,
                b: p,
                filled: self.filled,
            },
            // 手绘：从按下点开始采样
            Tool::Freehand => Kind::Freehand {
                pts: std::sync::Arc::new(vec![p]),
            },
        };
        self.doc.begin();
        let style = if tool == Tool::Blur {
            self.current_blur_style()
        } else {
            self.current_style()
        };
        self.draft = Some(Object { kind, style });
        // 按下即需立即重绘的情形：
        // 聚光灯——进入暗化态（选区其余区域变暗、本区域亮）；
        // 序号标记——徽标应随按下立刻出现，不等鼠标移动。
        if matches!(tool, Tool::Glow | Tool::Number)
            && let Some(sel) = self.selection
        {
            self.repaint(sel);
        } else if tool == Tool::Blur
            && self.blur_brush
            && let Some(r) = self.draft_region()
        {
            self.repaint(expand_rect(r, 4));
        }
    }

    /// 拖动中：草稿终点跟随鼠标（限制在完整文档边界内）并重绘。
    /// `shift` 为真时施加绘制约束：矩形 → 正方形，箭头 → 水平 / 垂直 / 45° 吸附。
    pub(in crate::overlay) fn update_draft(&mut self, x: i32, y: i32, shift: bool) {
        let Some(sel) = self.doc_bounds() else {
            return;
        };
        let (dx, dy) = self.canvas_to_doc(x, y);
        let cx = dx.clamp(sel.x, (sel.x + sel.w - 1).max(sel.x));
        let cy = dy.clamp(sel.y, (sel.y + sel.h - 1).max(sel.y));
        let before = self.draft_region();
        if self.reversed_draft
            && let Some(d) = self.draft.as_mut()
        {
            reverse_endpoints(&mut d.kind);
        }
        let end = self.constrained_end(cx, cy, shift, sel);
        // 手绘 / 画笔打码追加段：(起点, 终点, 脏区外扩像素)
        let mut appended: Option<(Point, Point, f32)> = None;
        if let Some(draft) = self.draft.as_mut() {
            // 手绘：按住 Shift 吸附为「起点 → 当前光标」直线；松开 Shift 恢复自由采样追加
            if let Kind::Freehand { pts } = &mut draft.kind {
                if shift && let Some(&first) = pts.first() {
                    let v = std::sync::Arc::make_mut(pts);
                    v.clear();
                    v.push(first);
                    v.push(end);
                } else {
                    let last = pts.last().copied();
                    let append = match last {
                        Some(l) => {
                            let (dx, dy) = (end.x - l.x, end.y - l.y);
                            dx * dx + dy * dy >= FREEHAND_MIN_STEP * FREEHAND_MIN_STEP
                        }
                        None => true,
                    };
                    if !append {
                        // 步距未到：笔画没有变化，不必重绘
                        return;
                    }
                    // 点列 `Arc` 共享（撤销快照靠引用计数），只有真正追加时才拷贝
                    std::sync::Arc::make_mut(pts).push(end);
                    appended = last.map(|l| (l, end, draft.style.width * 0.5 + 1.0));
                }
            } else if let Kind::HighlightBrush { pts, width } = &mut draft.kind {
                let last = pts.last().copied();
                let append = match last {
                    Some(l) => {
                        let (dx, dy) = (end.x - l.x, end.y - l.y);
                        dx * dx + dy * dy >= FREEHAND_MIN_STEP * FREEHAND_MIN_STEP
                    }
                    None => true,
                };
                if !append {
                    return;
                }
                std::sync::Arc::make_mut(pts).push(end);
                appended = last.map(|l| (l, end, *width * 0.5 + 2.0));
            } else if let Kind::Polyline { pts, .. } = &mut draft.kind {
                if let Some(last) = std::sync::Arc::make_mut(pts).last_mut() {
                    *last = end;
                }
            } else if let Kind::BlurBrush {
                pts,
                brush_size,
                radius,
                ..
            } = &mut draft.kind
            {
                let last = pts.last().copied();
                let append = match last {
                    Some(l) => {
                        let (dx, dy) = (end.x - l.x, end.y - l.y);
                        dx * dx + dy * dy >= FREEHAND_MIN_STEP * FREEHAND_MIN_STEP
                    }
                    None => true,
                };
                if !append {
                    return;
                }
                std::sync::Arc::make_mut(pts).push(end);
                appended = last.map(|l| (l, end, *brush_size * 0.5 + *radius + 4.0));
            } else {
                draft.kind = match &draft.kind {
                    Kind::Rect { a, radius, filled, .. } => Kind::Rect {
                        a: *a,
                        b: end,
                        radius: *radius,
                        filled: *filled,
                    },
                    // 拖动中重建箭头：控制点保持在 1/3、2/3 处（从直线开始）
                    Kind::Arrow { from, .. } => Kind::arrow(*from, end),
                    // 区域类（高亮/模糊）：只更新对角点，半径/圆角/样式不变
                    Kind::Highlight { a, corner, .. } => Kind::Highlight {
                        a: *a,
                        b: end,
                        corner: *corner,
                    },
                    Kind::Blur {
                        a,
                        radius,
                        corner,
                        mode,
                        ..
                    } => Kind::Blur {
                        a: *a,
                        b: end,
                        radius: *radius,
                        corner: *corner,
                        mode: *mode,
                    },
                    // 聚光：同区域类，只更新对角点
                    Kind::Glow { a, corner, .. } => Kind::Glow {
                        a: *a,
                        b: end,
                        corner: *corner,
                    },
                    // 标注放大镜：按下点为圆心，拖动距离为镜头半径
                    Kind::Loupe { center, zoom, .. } => Kind::Loupe {
                        center: *center,
                        radius: (end.x - center.x).hypot(end.y - center.y).clamp(0.0, 320.0),
                        zoom: *zoom,
                    },
                    // 序号徽标：只更新引线尖端（圆心 / 内容 / 字号 / 半径 / 样式 / 格式不变）
                    Kind::Number {
                        center,
                        mark,
                        font_size,
                        radius,
                        style,
                        format,
                        ..
                    } => Kind::Number {
                        center: *center,
                        tip: end,
                        mark: *mark,
                        font_size: *font_size,
                        radius: *radius,
                        style: *style,
                        format: *format,
                    },
                    // 直线 / 波浪线：只更新终点（起点与波浪标记不变）
                    Kind::Line { from, wavy, .. } => Kind::Line {
                        from: *from,
                        to: end,
                        wavy: *wavy,
                    },
                    // 椭圆：只更新对角 b（a 不变）
                    Kind::Ellipse { a, filled, .. } => Kind::Ellipse {
                        a: *a,
                        b: end,
                        filled: *filled,
                    },
                    Kind::Freehand { .. }
                    | Kind::HighlightBrush { .. }
                    | Kind::Polyline { .. }
                    | Kind::BlurBrush { .. }
                    | Kind::Text { .. }
                    | Kind::Watermark { .. } => return,
                };
            }
        }
        // 手绘 / 画笔打码只追加：脏区取新增段的局部，避免长笔画每帧重绘整笔包围盒；
        // 其余草稿形状会整体变（矩形 / 箭头 / 椭圆 / 放大镜…），仍按整块包围盒重绘。
        if self.reversed_draft
            && let Some(d) = self.draft.as_mut()
        {
            reverse_endpoints(&mut d.kind);
        }
        let dirty = match appended {
            Some((a, b, pad)) => Some(self.doc_rect_to_canvas(segment_region_pad(a, b, pad))),
            None => union_rect(before, self.draft_region()),
        };
        if let Some(d) = dirty {
            self.repaint(expand_rect(d, 2));
        }
    }

    /// 草稿终点：鼠标点已夹在选区内，再按 Shift 施加几何约束；
    /// 约束结果仍要落在选区内，故再夹一次（贴边时正方形/45° 会被裁到边界）。
    fn constrained_end(&self, cx: i32, cy: i32, shift: bool, sel: SelRect) -> Point {
        let end = Point::new(cx as f32, cy as f32);
        if !shift {
            return end;
        }
        let snapped = match self.draft.as_ref().map(|d| &d.kind) {
            Some(Kind::Rect { a, .. }) => crate::editor::square_corner(*a, end),
            // 箭头：Shift 15 度角度吸附（保持半径）
            Some(Kind::Arrow { from, .. }) => {
                let (sx, sy) = crate::editor::snap_angle_15((from.x, from.y), (end.x, end.y));
                Point::new(sx, sy)
            }
            Some(Kind::Number { center, .. }) => crate::editor::snap_direction(*center, end),
            // 直线：Shift 15 度角度吸附（保持半径）
            Some(Kind::Line { from, .. }) => {
                let (sx, sy) = crate::editor::snap_angle_15((from.x, from.y), (end.x, end.y));
                Point::new(sx, sy)
            }
            // 折线：Shift 相对上一顶点 15 度角度吸附
            Some(Kind::Polyline { pts, .. }) if pts.len() >= 2 => {
                let prev = pts[pts.len() - 2];
                let (sx, sy) = crate::editor::snap_angle_15((prev.x, prev.y), (end.x, end.y));
                Point::new(sx, sy)
            }
            // 椭圆：Shift 画正圆（外接矩形为正方形，与矩形同款）
            Some(Kind::Ellipse { a, .. }) => crate::editor::square_corner(*a, end),
            // 手绘 Shift 直线：保留起点，可沿任意方向或直接连线
            _ => return end,
        };
        Point::new(
            snapped.x.clamp(sel.x as f32, (sel.x + sel.w - 1).max(sel.x) as f32),
            snapped.y.clamp(sel.y as f32, (sel.y + sel.h - 1).max(sel.y) as f32),
        )
    }

    /// 放开：过短视为误触丢弃；保存并选中，入撤销栈。
    pub(super) fn commit_draft(&mut self) {
        let Some(draft) = self.draft.take() else {
            return;
        };
        // 先取几何（对象非 Copy，push 会移动），再决定是否保留
        let draft_bounds = render::bounds_to_clip(&draft.bounds());
        let was_glow = matches!(draft.kind, Kind::Glow { .. });
        let kept = !is_degenerate(&draft);
        if kept {
            let is_blur = matches!(draft.kind, Kind::Blur { .. } | Kind::BlurBrush { .. });
            self.doc.push(draft);
            let idx = self.doc.objects().len() - 1;
            // 新建的箭头随即选中，控制柄落在 1/3、2/3 处
            self.selected = Some(idx);
            if is_blur {
                self.last_blur_obj = Some(idx);
            }
            // 渐变色块下“真的多了一个对象”才推进一套（退化丢弃不算）
            if self.color_index >= crate::editor::GRADIENT_SWATCH {
                self.advance_gradient();
            }
        }
        self.doc.commit(kept);
        let c = draft_bounds;
        let mut region = self.doc_rect_to_canvas(SelRect {
            x: c.0,
            y: c.1,
            w: c.2 - c.0,
            h: c.3 - c.1,
        });
        // 聚光灯单击未拖动被退化丢弃时，按下阶段已把全选区压暗，必须重绘整个选区恢复亮度。
        if !kept
            && was_glow
            && let Some(sel) = self.selection
        {
            region = union_rect(Some(region), Some(sel)).unwrap_or(sel);
        }
        if let Some(bar) = self.bar.as_ref() {
            // 撤销/重做按钮的可用性随之变化
            region = union_rect(Some(region), Some(expand_rect(bar.rect, 2))).unwrap_or(region);
        }
        self.repaint(expand_rect(region, 2));
    }

    /// 折线绘制中追加新顶点（单步点击连线）。
    pub(in crate::overlay) fn polyline_add_vertex(&mut self, x: i32, y: i32) {
        let Some(sel) = self.doc_bounds() else {
            return;
        };
        let (dx, dy) = self.canvas_to_doc(x, y);
        let cx = dx.clamp(sel.x, (sel.x + sel.w - 1).max(sel.x));
        let cy = dy.clamp(sel.y, (sel.y + sel.h - 1).max(sel.y));
        let pt = self.constrained_end(cx, cy, crate::overlay::wndproc::shift_down(), sel);
        let before = self.draft_region();
        if let Some(draft) = self.draft.as_mut()
            && let Kind::Polyline { pts, .. } = &mut draft.kind
        {
            let v = std::sync::Arc::make_mut(pts);
            if let Some(last) = v.last_mut() {
                *last = pt;
            }
            v.push(pt);
        }
        if let Some(d) = union_rect(before, self.draft_region()) {
            self.repaint(expand_rect(d, 4));
        }
    }

    /// 折线绘制中按 `Tab` 切换末端箭头（PixPin 3.5.0.8）。
    pub(in crate::overlay) fn toggle_polyline_arrow(&mut self) -> bool {
        if !self.polyline_drawing {
            return false;
        }
        let before = self.draft_region();
        let mut enabled = false;
        if let Some(draft) = self.draft.as_mut()
            && let Kind::Polyline { arrow, .. } = &mut draft.kind
        {
            *arrow = !*arrow;
            enabled = *arrow;
        }
        if let Some(d) = union_rect(before, self.draft_region()) {
            self.repaint(expand_rect(d, 10));
        }
        self.show_notice_toast(if enabled {
            "折线末端箭头：开"
        } else {
            "折线末端箭头：关"
        });
        true
    }

    /// 结束当前多段折线并单步提交入撤销栈（双击 / Enter / 右键）。
    pub(in crate::overlay) fn finish_polyline(&mut self) {
        if !self.polyline_drawing {
            return;
        }
        self.polyline_drawing = false;
        if let Some(draft) = self.draft.as_mut()
            && let Kind::Polyline { pts, .. } = &mut draft.kind
        {
            let v = std::sync::Arc::make_mut(pts);
            while v.len() > 2 {
                let a = v[v.len() - 2];
                let b = v[v.len() - 1];
                if (a.x - b.x).hypot(a.y - b.y) < 2.0 {
                    v.pop();
                } else {
                    break;
                }
            }
        }
        self.commit_draft();
    }

    /// 取消当前未提交的折线草稿（Esc）。
    pub(in crate::overlay) fn cancel_polyline(&mut self) {
        if !self.polyline_drawing {
            return;
        }
        self.polyline_drawing = false;
        let region = self.draft_region();
        self.draft = None;
        self.doc.commit(false);
        if let Some(r) = region {
            self.repaint(expand_rect(r, 8));
        }
    }

    /// 草稿对象当前占据的画布像素区域。
    pub(super) fn draft_region(&self) -> Option<SelRect> {
        let c = render::bounds_to_clip(&self.draft.as_ref()?.bounds());
        Some(self.doc_rect_to_canvas(SelRect {
            x: c.0,
            y: c.1,
            w: c.2 - c.0,
            h: c.3 - c.1,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 手绘增量脏区：只覆盖新采样段 + 半个线宽，不覆盖整笔历史，
    /// 否则长笔画每帧都要回贴 + 重绘整个笔画包围盒（4K 选区下等于每帧全屏重绘）。
    #[test]
    fn freehand_dirty_region_covers_only_new_segment() {
        let (a, b) = (Point::new(100.0, 100.0), Point::new(110.0, 100.0));
        let r = segment_region(a, b, 4.0);
        // 段两端 + 半个线宽（2px）都要落在脏区内，否则笔画会被截断
        assert!(r.x <= 98 && r.x + r.w >= 113, "应覆盖整段含端帽：{r:?}");
        assert!(r.y <= 98 && r.y + r.h >= 103, "纵向应覆盖线宽：{r:?}");
        assert!(r.w <= 20 && r.h <= 10, "脏区不应扩到整笔包围盒：{r:?}");

        // 与整笔包围盒对比：长笔画的脏区面积必须远小于整笔
        let whole = segment_region(Point::new(0.0, 0.0), Point::new(1000.0, 800.0), 4.0);
        assert!(r.w * r.h * 100 < whole.w * whole.h, "增量脏区应远小于整笔包围盒");
    }
}
