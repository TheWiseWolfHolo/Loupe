// SPDX-License-Identifier: GPL-3.0-only
//! 鼠标交互接线：按下 / 移动 / 松开的命中分发与拖动状态推进。
//! 从 `interaction` 拆出，控制单文件规模；阶段与拖动上下文类型见 `super`，
//! 命中判定见 `pick`，草稿绘制见 `draft`。

use crate::overlay::geometry::SelRect;
use crate::overlay::objedit::ObjHandle;
use crate::overlay::pick::{Handle, PickTarget};

use super::{Drag, PendingClick, Phase, beyond_slop};

impl super::super::Overlay {
    pub(in crate::overlay) fn on_lbutton_down(&mut self, x: i32, y: i32) {
        self.last_cursor = (x, y);
        // 顶部选区模式胶囊优先：仅无选区阶段展示，点击只切模式或完成多窗口，绝不穿透到底层框选
        if self.mode_pill_visible()
            && let Some(pill) = self.mode_pill.clone()
            && pill.contains(x, y)
        {
            if let Some(hit) = pill.hit(x, y) {
                match hit {
                    crate::overlay::irregular::ModePillHit::Mode(mode) => self.set_capture_mode(mode),
                    crate::overlay::irregular::ModePillHit::ConfirmMultiWindow => self.commit_multi_windows(),
                }
            }
            return;
        }
        // 已展开的浮层绘制在工具栏之上：鼠标落在浮层本体内时优先消费点击
        if self.over_toolbar_popover(x, y) && self.on_toolbar_popover_down(x, y) {
            return;
        }
        if self.over_color_panel(x, y) && self.on_color_panel_down(x, y) {
            return;
        }
        if self.over_line_menu(x, y) && self.on_line_menu_down(x, y) {
            return;
        }
        if self.over_badge_menu(x, y) && self.on_badge_menu_down(x, y) {
            return;
        }
        if self.over_font_list(x, y) && self.on_font_list_down(x, y) {
            return;
        }
        // 工具栏优先：仅命中第一/二行胶囊本体才拦截（透明缝隙穿透到底层）
        let bar = self.bar.clone();
        if let Some(bar) = &bar
            && bar.contains_chrome(x, y)
        {
            if let Some(action) = bar.hit(x, y) {
                if action == crate::overlay::toolbar::Action::BlurSlider
                    && let Some((slider_rect, _)) = bar
                        .hits
                        .iter()
                        .find(|(_, a)| *a == crate::overlay::toolbar::Action::BlurSlider)
                        .copied()
                {
                    self.clear_auto_mosaic_feedback();
                    self.close_color_panel();
                    self.close_line_menu();
                    self.close_badge_menu();
                    self.close_all_toolbar_popovers();
                    self.begin_blur_slider_drag(slider_rect, x);
                    return;
                }
                self.apply_action(action);
            } else {
                self.begin_bar_drag(x, y);
            }
            return;
        }
        // 点击浮层之外：收起展开中的弹出控件并退回常规流程
        if self.on_toolbar_popover_down(x, y) {
            return;
        }
        // 取色面板：不覆盖工具栏，排在工具栏之后；
        // 命中即取样，点面板之外则收起并退回常规流程
        if self.on_color_panel_down(x, y) {
            return;
        }
        // 线型下拉：同样不覆盖工具栏；命中项换线型，点面板之外收起并退回常规流程
        if self.on_line_menu_down(x, y) {
            return;
        }
        // 徽标形态下拉：同上
        if self.on_badge_menu_down(x, y) {
            return;
        }
        // 字体面板：不覆盖工具栏，故排在工具栏之后；命中行选字体，
        // 点面板之外则收起面板并退回常规流程
        if self.on_font_list_down(x, y) {
            return;
        }
        // 外置浮动滚动条：拖动滑块或点击轨道跳转（不穿透到底层标注）
        if self.on_edit_scroll_down(x, y) {
            return;
        }
        // 文本输入中：任何左键先提交当前输入，再按常规流程（Text 工具点击空白会开启新输入）
        if self.text_edit.is_some() {
            self.commit_text();
        }
        // 折线多顶点绘制中：选区内左键追加顶点，选区外结束当前折线
        if self.polyline_drawing {
            if self.selection.is_some_and(|s| s.contains(x, y)) {
                self.polyline_add_vertex(x, y);
                return;
            }
            self.finish_polyline();
        }
        // 橡皮擦模式：在选区内按下或拖动直接擦除命中的标注对象（整笔合为一步撤销）
        if self.mode.is_erase()
            && let Some(sel) = self.selection
            && sel.contains(x, y)
            && (self.locked_selection || crate::overlay::pick::hit_handle(sel, x, y, self.ui).is_none())
        {
            self.set_selected(None);
            self.doc.begin();
            self.erasing = true;
            self.erased_any = false;
            self.begin_canvas_capture();
            self.erase_at(x, y);
            return;
        }
        self.down_started_draw = false;
        let target = self.pick_target(
            x,
            y,
            crate::overlay::wndproc::ctrl_down() || crate::overlay::wndproc::alt_down(),
        );
        match target {
            PickTarget::ObjHandle(i, h) => {
                self.begin_obj_drag(i, h, x, y);
                self.begin_canvas_capture();
            }
            PickTarget::CurveCtrl(index) => {
                self.begin_control_drag(index);
                self.begin_canvas_capture();
            }
            PickTarget::SelHandle(h) => {
                self.drag_orig_mask = self.irregular_mask.clone();
                self.drag = Some(Drag {
                    handle: h,
                    orig: sel_of(self.selection),
                    px: x,
                    py: y,
                });
                self.phase = Phase::Adjusting;
            }
            // 平移整个选区：按住空格拖，或移动态下直接拖选区内空白。
            // `down_started_draw` 也在这里置位：双击空白的动作（复制 / 贴图）靠它区分
            // 「双击空白」与「双击对象」，与绘制态的行为一致。
            PickTarget::MoveSelection => {
                self.down_started_draw = true;
                self.drag_orig_mask = self.irregular_mask.clone();
                self.drag = Some(Drag {
                    handle: Handle::Move,
                    orig: sel_of(self.selection),
                    px: x,
                    py: y,
                });
                self.phase = Phase::Adjusting;
            }
            // 移动对象：无位移的松手退化为单击选中（不进撤销栈）
            PickTarget::ObjBody(i) => {
                self.begin_obj_drag(i, ObjHandle::Move, x, y);
                self.begin_canvas_capture();
            }
            // 绘制优先：对象内部按下不立即建草稿——
            // 聚光灯按下即暗化全选区，按下就建草稿会闪一下；也不在此改选中，
            // 否则按下瞬间旧手柄会跳一下。改选中与起笔都推到“确实要画”之后。
            PickTarget::Inside(i) => {
                // 智能打码细框交互态下，单击候选项逐块开关、拖出阈值仍可正常手画新打码
                if let Some(ci) = self.hit_smart_mask_candidate(x, y) {
                    self.pending_cand_toggle = Some((x, y, ci));
                // 文本工具是「点击即放置」，不能延迟：否则对象内部永远放不下文字。
                // 序号标记不在此列：对象内部按下走常规「绘制优先」，
                // 否则双击改编号时第一次按下会先落下一个多余徽标。
                } else if self.mode.tool() == Some(crate::editor::Tool::Text) {
                    self.set_selected(None);
                    self.start_draw(x, y);
                } else {
                    self.pending_click = Some(PendingClick { x, y, index: i });
                }
            }
            // 空白处按下就是绘制（含文本工具点击放置）：立即置位，
            // `down_started_draw` 兼作「双击完成截图」的判据
            PickTarget::InsideEmpty => {
                if let Some(ci) = self.hit_smart_mask_candidate(x, y) {
                    self.pending_cand_toggle = Some((x, y, ci));
                } else {
                    self.down_started_draw = true;
                    self.set_selected(None);
                    self.start_draw(x, y);
                    if self.draft.is_some() && !self.polyline_drawing {
                        self.begin_canvas_capture();
                    }
                }
            }
            // 贴图编辑模式：选区锁定，点选区外不改选区
            PickTarget::None if self.locked_selection => {}
            PickTarget::None => {
                // 在已有选区外重新起笔：清除旧的不规则掩码；非矩形模式直接回到采集态并按当前模式起笔
                if self.selection.is_some() {
                    self.irregular_mask = None;
                    self.drag_orig_mask = None;
                    if self.capture_mode != crate::overlay::irregular::CaptureMode::Rect {
                        self.set_selection(None);
                    }
                }
                if self.selection.is_none() {
                    match self.capture_mode {
                        crate::overlay::irregular::CaptureMode::Freehand => {
                            self.lasso_pts.clear();
                            crate::overlay::irregular::sample_freehand_point(&mut self.lasso_pts, (x as f32, y as f32));
                            self.lasso_dragging = true;
                            let pad = self.ui.px(14.0);
                            self.repaint(SelRect {
                                x: x - pad,
                                y: y - pad,
                                w: pad * 2,
                                h: pad * 2,
                            });
                            return;
                        }
                        crate::overlay::irregular::CaptureMode::Polygon => {
                            if crate::overlay::irregular::near_polygon_start(
                                &self.poly_pts,
                                (x as f32, y as f32),
                                self.ui.f(crate::overlay::irregular::POLYGON_CLOSE_RADIUS),
                            ) {
                                self.commit_polygon();
                                return;
                            }
                            let pad = self.ui.px(18.0);
                            let old_dirty =
                                crate::overlay::irregular::points_dirty_rect(&self.poly_pts, self.poly_hover, pad);
                            let _ = crate::overlay::irregular::push_polygon_vertex(
                                &mut self.poly_pts,
                                (x as f32, y as f32),
                            );
                            self.poly_hover = Some((x as f32, y as f32));
                            let new_dirty =
                                crate::overlay::irregular::points_dirty_rect(&self.poly_pts, self.poly_hover, pad);
                            if let Some(d) = crate::overlay::geometry::union_rect(old_dirty, new_dirty) {
                                self.repaint(d);
                            }
                            return;
                        }
                        crate::overlay::irregular::CaptureMode::MultiWindow => {
                            let _ = self.toggle_multi_window_at(x, y);
                            return;
                        }
                        crate::overlay::irregular::CaptureMode::Rect => {
                            if crate::overlay::wndproc::ctrl_down()
                                && self.mode_pill_eligible()
                                && self.toggle_multi_window_at(x, y)
                            {
                                return;
                            }
                        }
                    }
                }
                // 窗口吸附：光标下已有候选 → 先不建选区，
                // 无位移松手就选中整窗，拖出 `CLICK_SLOP` 再退回自由框选（见 `on_mouse_move`）
                if self.begin_snap_pending(x, y) {
                    return;
                }
                self.set_selected(None);
                let sel = self.begin_select(x, y);
                self.set_selection(Some(sel));
            }
        }
    }

    pub(in crate::overlay) fn on_mouse_move(&mut self, x: i32, y: i32) {
        self.last_cursor = (x, y);
        if self.update_bar_drag(x, y) {
            return;
        }
        // 外置滚动条滑块拖拽中：优先处理，不触碰选区与草稿
        if self.on_edit_scroll_move(x, y) {
            return;
        }
        // 模糊第二行强度滑条实时拖动：不改动选区与草稿
        if self.blur_slider_drag.is_some() {
            self.update_blur_slider_drag(x);
            return;
        }
        // 尺寸滑条弹出条实时拖动：不改动选区与草稿
        if self.on_size_slider_move(x) {
            return;
        }
        // 取色面板拖动 / 悬停：覆盖面板期间不改动选区与草稿
        if self.on_color_panel_move(x, y) {
            return;
        }
        // 自由套索采集拖拽中：抽稀追加轨迹点并实时局部重绘预览
        if self.lasso_dragging {
            let pad = self.ui.px(16.0);
            let old_dirty = crate::overlay::irregular::points_dirty_rect(&self.lasso_pts, None, pad);
            if crate::overlay::irregular::sample_freehand_point(&mut self.lasso_pts, (x as f32, y as f32)) {
                let new_dirty = crate::overlay::irregular::points_dirty_rect(&self.lasso_pts, None, pad);
                if let Some(d) = crate::overlay::geometry::union_rect(old_dirty, new_dirty) {
                    self.repaint(d);
                }
            }
            return;
        }
        // 多边形点选预览中：更新橡皮筋终点与起点闭合吸附状态
        if self.selection.is_none()
            && self.capture_mode == crate::overlay::irregular::CaptureMode::Polygon
            && !self.poly_pts.is_empty()
        {
            let pad = self.ui.px(18.0);
            let old_dirty = crate::overlay::irregular::points_dirty_rect(&self.poly_pts, self.poly_hover, pad);
            self.poly_hover = Some((x as f32, y as f32));
            let new_dirty = crate::overlay::irregular::points_dirty_rect(&self.poly_pts, self.poly_hover, pad);
            if let Some(d) = crate::overlay::geometry::union_rect(old_dirty, new_dirty) {
                self.repaint(d);
            }
            return;
        }
        // 橡皮擦拖动中：扫过的标注对象逐个擦除
        if self.erasing {
            self.erase_at(x, y);
            self.sync_edge_autoscroll(x, y);
            return;
        }
        // 窗口吸附的「候选待定」：拖出阈值就作废候选、
        // 从按下点开始自由框选，然后继续走下面的拖动分支
        self.take_snap_drag(x, y);
        // Shift 约束：新建与二次编辑共用同一状态
        let shift = crate::overlay::wndproc::shift_down();
        // 智能打码候选框上按下后拖出阈值：按常规流程手画新打码
        if let Some((px, py, _)) = self.pending_cand_toggle {
            if beyond_slop((px, py), (x, y)) {
                self.pending_cand_toggle = None;
                self.set_selected(None);
                self.start_draw(px, py);
                if self.draft.is_some() && !self.polyline_drawing {
                    self.begin_canvas_capture();
                }
                self.update_draft(x, y, shift);
                self.sync_edge_autoscroll(x, y);
            }
            return;
        }
        // 对象内部按下后拖出阈值：转为绘制新标注
        if let Some(p) = self.pending_click {
            if beyond_slop((p.x, p.y), (x, y)) {
                self.pending_click = None;
                self.begin_pending_draw(p, x, y);
            }
            return;
        }
        // 拖动选中对象
        if self.obj_drag.is_some() {
            self.drag_obj(x, y, shift);
            self.sync_edge_autoscroll(x, y);
            return;
        }
        // 拖动曲线控制柄
        if self.ctrl_drag.is_some() {
            self.drag_control(x, y);
            self.sync_edge_autoscroll(x, y);
            return;
        }
        // 绘制中：草稿终点跟随鼠标（限制在选区内）；Shift 施加正方形/方向约束
        if self.draft.is_some() {
            self.update_draft(x, y, shift);
            self.sync_edge_autoscroll(x, y);
            return;
        }
        let Some(drag) = &mut self.drag else {
            return;
        };
        let (dx, dy) = (x - drag.px, y - drag.py);
        let handle = drag.handle;
        let orig = drag.orig;
        let phase = self.phase;
        let (vw, vh) = (self.display.width() as i32, self.display.height() as i32);
        // 内部使用半开区间。最右和最下的指针像素对应画布边界。
        let edge = |pos: i32, limit: i32| if pos >= limit - 1 { limit } else { pos.max(0) };
        let new = if phase == Phase::Selecting {
            drag.px = x;
            drag.py = y;
            if (crate::overlay::wndproc::space_down() || (dx == 0 && dy == 0))
                && let Some(mut bounds) = self.selection
            {
                let mx = dx.clamp(-bounds.x, (vw - bounds.x - bounds.w).max(0));
                let my = dy.clamp(-bounds.y, (vh - bounds.y - bounds.h).max(0));
                drag.orig.x += mx;
                drag.orig.y += my;
                bounds.x += mx;
                bounds.y += my;
                bounds
            } else {
                SelRect::normalized(edge(orig.x, vw), edge(orig.y, vh), edge(x, vw), edge(y, vh))
            }
        } else {
            resize_selection_by_handle(orig, handle, edge(x, vw), edge(y, vh), dx, dy, vw, vh)
        };
        if phase != Phase::Selecting && handle != Handle::Move && (new.w < 2 || new.h < 2) {
            return;
        }
        // 平移选区时标注跟着一起走（缩放 / 拖动框角不跟随）。
        // 增量取「当前选区 → 新选区」：每帧从按下时的几何重算，不能用 `orig`（否则累加）。
        if phase != Phase::Selecting
            && handle == Handle::Move
            && let Some(cur) = self.selection
        {
            self.doc.translate(new.x - cur.x, new.y - cur.y);
        }
        // 不规则 / 多窗口掩码与选区平移及八向缩放锁步重映射（始终从按下时快照映射，无累计漂移）
        if phase != Phase::Selecting
            && let Some(orig_mask) = self.drag_orig_mask.as_ref()
        {
            let mut mapped = orig_mask.clone();
            mapped.remap(orig, new);
            self.irregular_mask = Some(mapped);
        }
        self.set_selection(Some(new));
    }

    pub(in crate::overlay) fn on_lbutton_up(&mut self) {
        if self.bar_drag.take().is_some() {
            return;
        }
        // 结束外置滚动条滑块拖拽
        if self.on_edit_scroll_up() {
            return;
        }
        self.end_canvas_capture();
        // 模糊强度滑条拖动结束：整次拖动合为单步撤销
        if self.end_blur_slider_drag() {
            return;
        }
        // 尺寸滑条弹出条拖动结束：整次拖动合为单步撤销
        if self.on_size_slider_up() {
            return;
        }
        // 取色面板取样结束：提交并消费
        if self.on_color_panel_up() {
            return;
        }
        // 智能打码候选框单击（未拖出阈值）：逐块开关打码
        if let Some((_, _, ci)) = self.pending_cand_toggle.take() {
            self.toggle_smart_mask_candidate(ci);
            return;
        }
        // 自由套索松手闭合：满足最小顶点与面积则生成紧致选区和透明掩码，否则清除轨迹
        if self.lasso_dragging {
            self.lasso_dragging = false;
            let pad = self.ui.px(16.0);
            let old_dirty = crate::overlay::irregular::points_dirty_rect(&self.lasso_pts, None, pad);
            let pts = std::mem::take(&mut self.lasso_pts);
            self.commit_polygon_points(pts, old_dirty);
            return;
        }
        // 结束橡皮擦一笔：整笔合为一步撤销
        if self.erasing {
            self.erasing = false;
            let erased = std::mem::take(&mut self.erased_any);
            self.doc.commit(erased);
            if erased {
                self.refresh_toolbar();
                self.repaint_toolbar_chrome();
            }
            return;
        }
        // 窗口吸附：无位移松手 → 整窗作选区，直接进标注流程。
        // `down_started_draw` 一并置位：双击窗口就等于「双击选区空白」的完成动作（默认复制）。
        if let Some(p) = self.snap.pending.take() {
            // 候选本身不单独重绘：随后 `set_selection` 会把候选矩形整块重画成选区。
            let (_, window) = self.snap.clear();
            self.down_started_draw = true;
            self.set_selected(None);
            self.phase = Phase::Adjusting;
            // 窗口吸附单击是用户自己确定的选区：计入「上次区域」
            self.remember_selection(p.rect);
            self.region_hist_idx = None;
            self.set_selection(Some(p.rect));
            // 但**窗口**那一块（半亮区）没有装饰、也不在选区脏区里（三档亮度）：
            // 选区内已回贴原图，选区外要回到暗图，否则标题栏 / 状态栏会一直是半亮。
            self.repaint_snap(None, None, [window, None], true);
            if self.pick_record {
                self.on_record();
            }
            return;
        }
        // 对象内部「单击」（未拖出阈值）：退化为选中，不画任何东西
        if let Some(p) = self.pending_click.take() {
            self.set_selected(Some(p.index));
            return;
        }
        // 结束对象拖动：无位移视为单击（仅选中），不进撤销栈
        if self.obj_drag.is_some() {
            self.end_obj_drag();
            return;
        }
        // 结束控制柄拖动
        if self.ctrl_drag.is_some() {
            self.end_control_drag();
            return;
        }
        // 折线多顶点模式不随左键松开结束（需双击 / Enter / 右键完成）
        if self.polyline_drawing {
            return;
        }
        // 结束绘制：过短视为误触，丢弃；提交后进入撤销栈
        if self.draft.is_some() {
            self.commit_draft();
            return;
        }
        self.drag = None;
        self.drag_orig_mask = None;
        let new = match self.selection {
            Some(sel) if sel.w < 2 || sel.h < 2 => None, // 误触，放弃
            other => {
                if let Some(sel) = other {
                    self.phase = Phase::Adjusting;
                    // 手框 / 移动 / 手柄缩放松手：用户自己确定的选区，计入「上次区域」
                    self.remember_selection(sel);
                    self.region_hist_idx = None;
                }
                other
            }
        };
        self.set_selection(new);
        if self.pick_record
            && let Some(sel) = new
            && sel.w >= 16
            && sel.h >= 16
        {
            self.on_record();
        }
    }

    /// 双击：命中对象 → 编辑文本 / 恢复直线；命中色块 → 改色面板；
    /// 否则选区空白内双击 = 按设置的动作完成（默认复制，可改为贴图）。
    pub(in crate::overlay) fn on_lbutton_dblclick(&mut self, x: i32, y: i32) {
        // 双击也是用户新动作，解除取消待命
        self.clear_cancel_arm();
        // 顶部模式胶囊上的双击只当作切换操作，不透传给画布
        if self.mode_pill_visible() && self.mode_pill.as_ref().is_some_and(|p| p.contains(x, y)) {
            return;
        }
        // 多边形点选中双击：立即闭合当前多边形
        if self.selection.is_none()
            && self.capture_mode == crate::overlay::irregular::CaptureMode::Polygon
            && self.poly_pts.len() >= 3
        {
            self.commit_polygon();
            return;
        }
        // 折线绘制中双击：完成当前折线
        if self.polyline_drawing {
            self.finish_polyline();
            return;
        }
        // 双击色块：展开取色面板改写该色块；第一击已选用该色
        if self.on_swatch_dblclick(x, y) {
            return;
        }
        let edited = self
            .hit_object(x, y)
            .map(|i| self.begin_edit_object(i))
            .unwrap_or(false);
        let handled = if edited { true } else { self.reset_curve_at(x, y) };
        if handled {
            return;
        }
        // 双击第一击按在选区内空白处（绘制态起笔 / 移动态开始平移）：
        // 作废可能产生的草稿，并按设置执行双击动作。
        if let Some(sel) = self.selection
            && sel.contains(x, y)
            && self.down_started_draw
        {
            self.draft = None;
            match self.double_click {
                crate::settings::DoubleClickAction::Copy => self.finish_output(),
                crate::settings::DoubleClickAction::Pin if self.can_export_outputs() => self.on_pin(),
                crate::settings::DoubleClickAction::Pin => self.finish_output(),
            }
        }
    }

    /// 窗口吸附：左键按在候选窗口上 → 只记下待定，不立即建选区。
    /// 直接在按下时确认会让「按下即拖」的自由框选无法开始（每按一下就跳成整窗）。
    fn begin_snap_pending(&mut self, x: i32, y: i32) -> bool {
        // 过渡中的候选是插值矩形，必须先落到终点，否则会选中一个中间尺寸
        self.snap.finish_anim();
        let Some(rect) = self.snap.candidate else {
            return false;
        };
        if !rect.contains(x, y) {
            return false;
        }
        self.snap.pending = Some(super::super::snap::Pending { x, y, rect });
        true
    }

    /// 候选待定后拖出阈值：作废候选、从按下点开始自由框选。
    /// 返回是否发生了转换（调用方随后按常规拖动逻辑继续）。
    fn take_snap_drag(&mut self, x: i32, y: i32) {
        let Some(p) = self.snap.pending else {
            return;
        };
        if !beyond_slop((p.x, p.y), (x, y)) {
            return;
        }
        self.snap.pending = None;
        // 候选框作废，回贴暗图；随后 1px 选区开始拉伸（与直接按空白处一致）
        self.drop_snap();
        self.set_selected(None);
        let sel = self.begin_select(p.x, p.y);
        self.set_selection(Some(sel));
    }

    /// 开始新的框选（返回初始 1px 选区）。
    fn begin_select(&mut self, x: i32, y: i32) -> SelRect {
        let sel = SelRect { x, y, w: 1, h: 1 };
        self.phase = Phase::Selecting;
        self.drag = Some(Drag {
            handle: Handle::Move,
            orig: sel,
            px: x,
            py: y,
        });
        sel
    }

    /// 对象内部按下后拖出阈值：在按下点起笔，再按当前鼠标位置走一帧草稿。
    /// 注意不能设 `down_started_draw`：它兼作「双击选区空白完成截图」的判据，
    /// 在这里置位会让“双击对象”误触发完成截图。
    fn begin_pending_draw(&mut self, p: PendingClick, x: i32, y: i32) {
        self.set_selected(None);
        self.start_draw(p.x, p.y);
        if self.draft.is_some() && !self.polyline_drawing {
            self.begin_canvas_capture();
        }
        self.on_mouse_move(x, y);
    }

    /// 橡皮擦：在 `(x, y)` 处命中标注则移除并立即局部重绘；跳过置顶水印（PixPin 3.6.5.1）。
    pub(in crate::overlay) fn erase_at(&mut self, x: i32, y: i32) {
        let (dx, dy) = self.canvas_to_doc(x, y);
        let q = crate::editor::Point::new(dx as f32, dy as f32);
        let tol = crate::overlay::pick::pick_radius(self.ui) as f32;
        let Some(i) = self
            .doc
            .objects()
            .iter()
            .rposition(|o| !matches!(o.kind, crate::editor::Kind::Watermark { .. }) && o.hit(q, tol))
        else {
            return;
        };
        let removed = self.doc.remove(i);
        self.selected = None;
        self.invalidate_smart_mask_session();
        self.erased_any = true;
        if matches!(removed.kind, crate::editor::Kind::Glow { .. }) {
            if let Some(sel) = self.selection {
                self.repaint(sel);
            }
        } else {
            let c = crate::render::bounds_to_clip(&removed.bounds());
            let dirty = self.doc_rect_to_canvas(SelRect {
                x: c.0,
                y: c.1,
                w: c.2 - c.0,
                h: c.3 - c.1,
            });
            self.repaint(crate::overlay::geometry::expand_rect(dirty, 6));
        }
        self.repaint_toolbar_chrome();
    }
}

/// 根据选区八向手柄或整体平移计算拖拽后的目标选区矩形（纯函数，便于单测验证四角与四边）。
#[allow(clippy::too_many_arguments)]
fn resize_selection_by_handle(
    orig: SelRect,
    handle: Handle,
    x: i32,
    y: i32,
    dx: i32,
    dy: i32,
    max_x: i32,
    max_y: i32,
) -> SelRect {
    match handle {
        Handle::Move => {
            let lim_x = (max_x - orig.w).max(0);
            let lim_y = (max_y - orig.h).max(0);
            SelRect {
                x: (orig.x + dx).clamp(0, lim_x),
                y: (orig.y + dy).clamp(0, lim_y),
                w: orig.w,
                h: orig.h,
            }
        }
        Handle::N => SelRect::normalized(orig.x, y, orig.x + orig.w, orig.y + orig.h),
        Handle::S => SelRect::normalized(orig.x, orig.y, orig.x + orig.w, y),
        Handle::W => SelRect::normalized(x, orig.y, orig.x + orig.w, orig.y + orig.h),
        Handle::E => SelRect::normalized(orig.x, orig.y, x, orig.y + orig.h),
        Handle::NE => SelRect::normalized(orig.x, y, x, orig.y + orig.h),
        Handle::NW => SelRect::normalized(x, y, orig.x + orig.w, orig.y + orig.h),
        Handle::SE => SelRect::normalized(orig.x, orig.y, x, y),
        Handle::SW => SelRect::normalized(x, orig.y, orig.x + orig.w, y),
    }
}

/// 选区存在性已在 `pick_target` 里保证，这里取默认值只为避免 `Option` 字段传染。
fn sel_of(sel: Option<SelRect>) -> SelRect {
    sel.unwrap_or(SelRect { x: 0, y: 0, w: 0, h: 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_eight_selection_handles_resize_expected_axes() {
        let orig = SelRect {
            x: 100,
            y: 200,
            w: 300,
            h: 200,
        };
        assert_eq!(
            resize_selection_by_handle(orig, Handle::NE, 460, 150, 0, 0, 1919, 1079),
            SelRect {
                x: 100,
                y: 150,
                w: 360,
                h: 250,
            },
            "NE 手柄必须同时更新右边界 x 与上边界 y"
        );
        assert_eq!(
            resize_selection_by_handle(orig, Handle::SW, 60, 480, 0, 0, 1919, 1079),
            SelRect {
                x: 60,
                y: 200,
                w: 340,
                h: 280,
            },
            "SW 手柄必须同时更新左边界 x 与下边界 y"
        );
        assert_eq!(
            resize_selection_by_handle(orig, Handle::NW, 80, 170, 0, 0, 1919, 1079),
            SelRect {
                x: 80,
                y: 170,
                w: 320,
                h: 230,
            }
        );
        assert_eq!(
            resize_selection_by_handle(orig, Handle::SE, 450, 450, 0, 0, 1919, 1079),
            SelRect {
                x: 100,
                y: 200,
                w: 350,
                h: 250,
            }
        );
        assert_eq!(
            resize_selection_by_handle(orig, Handle::N, 250, 160, 0, 0, 1919, 1079),
            SelRect {
                x: 100,
                y: 160,
                w: 300,
                h: 240,
            }
        );
        assert_eq!(
            resize_selection_by_handle(orig, Handle::S, 250, 430, 0, 0, 1919, 1079),
            SelRect {
                x: 100,
                y: 200,
                w: 300,
                h: 230,
            }
        );
        assert_eq!(
            resize_selection_by_handle(orig, Handle::W, 130, 300, 0, 0, 1919, 1079),
            SelRect {
                x: 130,
                y: 200,
                w: 270,
                h: 200,
            }
        );
        assert_eq!(
            resize_selection_by_handle(orig, Handle::E, 430, 300, 0, 0, 1919, 1079),
            SelRect {
                x: 100,
                y: 200,
                w: 330,
                h: 200,
            }
        );
        assert_eq!(
            resize_selection_by_handle(orig, Handle::Move, 0, 0, 25, -30, 1919, 1079),
            SelRect {
                x: 125,
                y: 170,
                w: 300,
                h: 200,
            }
        );
    }
}
