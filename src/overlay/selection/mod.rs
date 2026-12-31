// SPDX-License-Identifier: GPL-3.0-only
//! 选区更新与统一脏区重绘：
//! 底图复位 → 标注对象 → 选中箭头的控制柄 → 选区装饰 → 工具栏，一次 `repaint` 完成并上屏。
//! 选区边框、手柄与聚光恢复的绘制见 `draw`。

mod draw;
mod overlays;

use super::font::CHROME_PAD;
use super::geometry::{SelRect, expand_rect, intersect_rect, same_rect, text_rect, union_rect};
use super::objedit;
use super::pick::draw_curve_handles;
use super::surface::{blit_region, restore_region};
use super::{textinput, toolbar};
use crate::render;

use draw::{
    draw_handles, draw_info_pill, draw_masked_bounds_rect, draw_masked_handles, draw_rect, draw_rule_of_thirds,
    restore_glow,
};

/// 脏区域外扩基准值（覆盖边框、手柄与信息文字）。
const DIRTY_PAD_BASE: f32 = 60.0;
/// 对象包围框与控制柄的脏区外扩基准值（手柄画在包围盒之外）。
const HANDLE_PAD_BASE: f32 = 12.0;

impl super::Overlay {
    /// 选区脏区外扩量（手柄、边框与信息文字都画在选区之外）。
    pub(super) fn dirty_pad(&self) -> i32 {
        self.ui.px(DIRTY_PAD_BASE)
    }

    /// 工具栏布局条件：元素显隐来自设置，文本第二行的需求与贴图编辑模式叠加在其上。
    /// 放在这里而不是 `font`：它描述的是**整个工具栏**的显隐条件，不是字体的事。
    pub(super) fn toolbar_shown(&self) -> toolbar::Shown<'_> {
        toolbar::Shown {
            vis: &self.visibility,
            stroke_row: self.stroke_row_visible(),
            number_row: self.number_row_visible(),
            shape_row: self.shape_row_visible(),
            arrow_row: self.arrow_row_visible(),
            glow_row: self.glow_row_visible(),
            text_row: self.text_row_visible(),
            blur_row: self.blur_row_visible(),
            blur_mode: self.blur_state().0,
            show_output: !self.locked_selection,
            show_move: !self.locked_selection,
            standalone_edit: self.standalone_edit,
            anchor_tool: self.anchor_tool(),
        }
    }

    /// 混合 DPI 多屏动态重算：当 `UiScale::Auto` 且屏幕物理点离开缓存显示器范围时，
    /// 重新计算目标显示器的 `self.ui`；若缩放倍率变化，无闪烁重建工具栏并局部重绘。
    pub(super) fn sync_ui_for_point(&mut self, ox: i32, oy: i32, repaint_if_changed: bool) -> bool {
        if self.ui_scale != crate::settings::UiScale::Auto {
            return false;
        }
        let sx = ox + self.capture.origin_x;
        let sy = oy + self.capture.origin_y;
        if let Some((l, t, r, b)) = self.ui_monitor_rect
            && sx >= l
            && sx < r
            && sy >= t
            && sy < b
        {
            return false;
        }
        let (mon_rect, next_ui) = super::ui::Ui::monitor_rect_and_ui(self.ui_scale, (sx, sy));
        self.ui_monitor_rect = mon_rect;
        if (next_ui.scale() - self.ui.scale()).abs() < 0.01 {
            return false;
        }
        let old_chrome = self.chrome_rect();
        let old_tip = self.reset_tip().map(|r| expand_rect(r, 2));
        let old_pad = self.dirty_pad();
        let old_bar_h = self.bar.as_ref().map(|b| b.rect.h).unwrap_or(0);
        let old_ui = self.ui;

        self.ui = next_ui;
        if let Some((_, _, begun)) = self.size_slider_drag.take()
            && begun
        {
            self.doc.commit(false);
        }
        self.popover = None;
        if repaint_if_changed {
            let (vw, vh) = (self.display.width() as i32, self.display.height() as i32);
            self.bar = self.selection.and_then(|s| self.layout_toolbar(s));
            let new_chrome = self.chrome_rect();
            let chrome_pad = self.popover_dirty_pad();
            let mut dirty = union_rect(
                old_chrome.map(|b| expand_rect(b, chrome_pad)),
                new_chrome.map(|b| expand_rect(b, chrome_pad)),
            );
            dirty = union_rect(dirty, old_tip);
            for r in self.sync_protected_hint_state(None).into_iter().flatten() {
                dirty = union_rect(dirty, Some(r));
            }
            for r in self.sync_mode_pill_state(None).into_iter().flatten() {
                dirty = union_rect(dirty, Some(r));
            }
            if let Some(sel) = self.selection {
                let new_bar_h = self.bar.as_ref().map(|b| b.rect.h).unwrap_or(0);
                let pad = old_pad.max(self.dirty_pad());
                dirty = union_rect(dirty, Some(expand_rect(sel, pad)));
                let mut old_tr = text_rect(sel, vw, vh, old_bar_h, old_ui);
                old_tr.w += old_ui.px(92.0);
                let mut new_tr = text_rect(sel, vw, vh, new_bar_h, self.ui);
                new_tr.w += self.ui.px(92.0);
                dirty = union_rect(dirty, Some(expand_rect(old_tr, 2)));
                dirty = union_rect(dirty, Some(expand_rect(new_tr, 2)));
            }
            if let Some(d) = dirty {
                self.repaint(d);
            }
        }
        true
    }

    /// 更新选区并做脏矩形增量重绘：
    /// 只处理旧/新选区的装饰与工具栏区域，避免每次鼠标移动全屏重绘。
    pub(super) fn set_selection(&mut self, new: Option<SelRect>) {
        if same_rect(self.selection, new) {
            return;
        }
        let (vw, vh) = (self.display.width() as i32, self.display.height() as i32);
        let old = self.selection;
        let old_pad = self.dirty_pad();
        let old_ui = self.ui;
        let old_bar_h = self.bar.as_ref().map(|b| b.rect.h).unwrap_or(0);
        self.selection = new;
        self.history.clear_staged_ocr();
        self.quick_ocr = None;
        self.auto_mosaic = None;
        self.smart_mask_cache = None;
        let staging_dirty = if new.is_some() {
            self.clear_staging_irregular_dirty()
        } else {
            self.irregular_mask = None;
            self.drag_orig_mask = None;
            None
        };
        self.invalidate_smart_mask_session();
        self.sync_magnifier_rel_origin();
        // 工具栏随选区重建：悬停目标与气泡作废
        let old_tip = self.reset_tip().map(|r| expand_rect(r, 2));
        // 选区变化后所有浮层的位置失效：统一清空并连旧区域一起重绘
        let old_chrome = self.chrome_rect();
        if let Some((_, _, begun)) = self.size_slider_drag.take()
            && begun
        {
            self.doc.commit(false);
        }
        self.popover = None;
        if let Some(s) = new {
            self.sync_ui_for_point(s.x + s.w / 2, s.y + s.h / 2, false);
        }
        self.bar = new.and_then(|s| self.layout_toolbar(s));
        let new_chrome = self.chrome_rect();
        let protected_dirty = self.sync_protected_hint_state(None);
        let mode_pill_dirty = self.sync_mode_pill_state(None);

        let mut dirty: Option<SelRect> = None;
        let bar_h = self.bar.as_ref().map(|b| b.rect.h).unwrap_or(0);
        let pad = old_pad.max(self.dirty_pad());
        let old_extra_pill = old_ui.px(92.0);
        let extra_pill = self.ui.px(92.0);
        let chrome_pad = self.popover_dirty_pad();
        for r in [
            old.map(|o| expand_rect(o, pad)),
            new.map(|n| expand_rect(n, pad)),
            old.map(|o| {
                let mut tr = text_rect(o, vw, vh, old_bar_h, old_ui);
                tr.w += old_extra_pill;
                expand_rect(tr, 4)
            }),
            new.map(|n| {
                let mut tr = text_rect(n, vw, vh, bar_h, self.ui);
                tr.w += extra_pill;
                expand_rect(tr, 4)
            }),
            old_chrome.map(|b| expand_rect(b, chrome_pad)),
            new_chrome.map(|b| expand_rect(b, chrome_pad)),
            old_tip,
            protected_dirty[0],
            protected_dirty[1],
            mode_pill_dirty[0],
            mode_pill_dirty[1],
            staging_dirty,
        ]
        .into_iter()
        .flatten()
        {
            dirty = union_rect(dirty, Some(r));
        }
        if let Some(d) = dirty {
            self.repaint(d);
        }
    }

    /// 仅重绘顶部信息胶囊（切换美化圆角 / 相对坐标时调用）。
    pub(super) fn repaint_info_pill(&mut self) {
        let Some(sel) = self.selection else { return };
        if self.locked_selection {
            return;
        }
        let (vw, vh) = (self.display.width() as i32, self.display.height() as i32);
        let bar_h = self.bar.as_ref().map(|b| b.rect.h).unwrap_or(0);
        let mut tr = text_rect(sel, vw, vh, bar_h, self.ui);
        tr.w = (tr.w + self.ui.px(96.0)).min((vw - tr.x).max(tr.w));
        self.repaint(expand_rect(tr, 4));
    }

    /// 开启单条输入消息内的脏区合批（合并重叠脏区，不把屏顶与屏底两个分离小脏区拼成全屏）。
    pub(super) fn begin_repaint_batch(&mut self) {
        if self.repaint_batch.is_none() {
            self.repaint_batch = Some(Vec::with_capacity(4));
        }
    }

    /// 结束合批并按合并后的脏矩形逐块绘制上屏。
    pub(super) fn end_repaint_batch(&mut self) {
        let Some(batch) = self.repaint_batch.take() else {
            return;
        };
        for r in batch {
            if let Some(region) = self.draw_region(r) {
                self.present_region(region);
            }
        }
    }

    /// 重绘指定区域并上屏（脏矩形）：
    /// 1) 底图复位（选区外恢复暗图、选区内回贴原图）2) 重绘标注 3) 选区装饰 4) 工具栏。
    pub(super) fn repaint(&mut self, r: SelRect) {
        if let Some(batch) = &mut self.repaint_batch {
            merge_dirty_rect(batch, r);
            return;
        }
        if let Some(region) = self.draw_region(r) {
            self.present_region(region);
        }
    }

    /// 只把区域画进 `display`、不上屏。
    /// 覆盖层**尚未显示**时先把首帧内容备好：否则首帧先上一次全暗（`UpdateWindow` 的全窗 WM_PAINT）、
    /// 紧接着窗口吸附再把候选区改成半亮，用户会看到「明亮 → 极暗 → 半暗」两步变化。
    /// 返回实际生效的脏区（已被夹到画布内）；全在画布外时返回 `None`。
    pub(super) fn draw_region(&mut self, r: SelRect) -> Option<SelRect> {
        let _frame = crate::perf::frame();
        let r = self.expand_for_objects(r);
        let r = self.expand_for_selected(r);
        let r = self.expand_for_hint(r);
        let (w, h) = (self.display.width() as i32, self.display.height() as i32);
        let x0 = r.x.clamp(0, w);
        let y0 = r.y.clamp(0, h);
        let x1 = (r.x + r.w).clamp(0, w);
        let y1 = (r.y + r.h).clamp(0, h);
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        let region = SelRect {
            x: x0,
            y: y0,
            w: x1 - x0,
            h: y1 - y0,
        };

        // 1) 底图复位（预生成暗图 + 选区回贴原图）
        // 首帧例外：`display` 初始内容就是 `dimmed`，无需回贴（省一次全屏拷贝）。
        // 聚光模式：选区内保持暗图，仅聚光对象/草稿区域恢复原图亮度（其余区域继续暗化）。
        // 判断包含正在拖拽的草稿，保证第一笔拖动时即进入暗化状态。
        let first_paint = self.first_paint;
        self.first_paint = false;
        if !first_paint {
            restore_region(&mut self.display, &self.dimmed, region);
        }
        if let Some(sel) = self.selection {
            if self.edit_scroll.is_some() {
                let edit_color = self.current_color();
                let blur_row_vis = self.blur_row_visible();
                let glow_on = self
                    .doc
                    .objects()
                    .iter()
                    .chain(self.draft.iter())
                    .any(|o| matches!(o.kind, crate::editor::Kind::Glow { .. }));
                let glow_op = self
                    .doc
                    .objects()
                    .iter()
                    .chain(self.draft.iter())
                    .rev()
                    .find(|o| matches!(o.kind, crate::editor::Kind::Glow { .. }))
                    .map(|o| o.style.glow_opacity)
                    .unwrap_or(self.glow_opacity);
                let selected_obj = self.selected.and_then(|i| self.doc.objects().get(i)).cloned();
                let skip_text_idx = self.text_edit.as_ref().and_then(|e| e.obj_index);

                if let Some(overlap) = intersect_rect(region, sel)
                    && let Some(es) = self.edit_scroll.as_mut()
                {
                    let (scroll_x, scroll_y) = (es.scroll_x, es.scroll_y);
                    let (full_w, full_h) = (es.full_w, es.full_h);
                    super::edit_scroll::blit_full_slice_to_viewport(
                        &mut es.viewport_buf,
                        &self.original,
                        sel,
                        &es.full_image,
                        scroll_x,
                        scroll_y,
                        es.has_transparency,
                    );
                    if glow_on {
                        let clean_vp = es.viewport_buf.clone();
                        let vp_full = SelRect {
                            x: 0,
                            y: 0,
                            w: sel.w,
                            h: sel.h,
                        };
                        super::surface::dim_region(&mut es.viewport_buf, vp_full, crate::editor::glow_dim_k(glow_op));
                        let ox = (sel.x + scroll_x) as f32;
                        let oy = (sel.y + scroll_y) as f32;
                        for obj in self.doc.objects().iter().chain(self.draft.iter()) {
                            if let crate::editor::Kind::Glow { a, b, corner } = obj.kind {
                                let (gx0, gy0) = ((a.x.min(b.x) - ox).floor(), (a.y.min(b.y) - oy).floor());
                                let (gx1, gy1) = ((a.x.max(b.x) - ox).ceil(), (a.y.max(b.y) - oy).ceil());
                                let gr = SelRect {
                                    x: gx0 as i32,
                                    y: gy0 as i32,
                                    w: (gx1 - gx0) as i32,
                                    h: (gy1 - gy0) as i32,
                                };
                                if let Some(part) = intersect_rect(vp_full, gr) {
                                    restore_glow(&mut es.viewport_buf, &clean_vp, part, (gx0, gy0, gx1, gy1), corner);
                                }
                            }
                        }
                    }
                    let doc_clip = (
                        sel.x + scroll_x,
                        sel.y + scroll_y,
                        sel.x + scroll_x + sel.w,
                        sel.y + scroll_y + sel.h,
                    );
                    let wm_target = (-scroll_x, -scroll_y, -scroll_x + full_w, -scroll_y + full_h);
                    let wm_dirty = (0, 0, sel.w, sel.h);
                    let tr =
                        tiny_skia::Transform::from_translate(-(sel.x + scroll_x) as f32, -(sel.y + scroll_y) as f32);
                    render::draw_objects_transformed(
                        &mut es.viewport_buf,
                        self.doc.objects(),
                        self.draft.as_ref(),
                        skip_text_idx,
                        doc_clip,
                        wm_target,
                        wm_dirty,
                        tr,
                    );
                    if self.show_grid {
                        draw_rule_of_thirds(
                            &mut es.viewport_buf,
                            SelRect {
                                x: 0,
                                y: 0,
                                w: sel.w,
                                h: sel.h,
                            },
                            self.ui,
                        );
                    }
                    if let Some(mut obj) = selected_obj
                        && render::intersects(&obj.bounds(), doc_clip)
                    {
                        obj.kind
                            .translate(-(sel.x + scroll_x) as f32, -(sel.y + scroll_y) as f32);
                        objedit::draw_frame(&mut es.viewport_buf, &obj, self.ui);
                        draw_curve_handles(&mut es.viewport_buf, &obj, self.ui);
                    }
                    if blur_row_vis && let Some(sess) = self.smart_mask.as_ref() {
                        super::blur_bar::draw_smart_mask_guides_on(
                            &mut es.viewport_buf,
                            sess,
                            (sel.x + scroll_x, sel.y + scroll_y),
                            SelRect {
                                x: 0,
                                y: 0,
                                w: sel.w,
                                h: sel.h,
                            },
                            self.palette,
                            self.ui,
                        );
                    }
                    if let Some(edit) = &self.text_edit {
                        textinput::draw_edit_offset(
                            &mut es.viewport_buf,
                            edit,
                            edit_color,
                            -(sel.x + scroll_x) as f32,
                            -(sel.y + scroll_y) as f32,
                        );
                    }
                    super::edit_scroll::copy_viewport_overlap_to_display(
                        &mut self.display,
                        &es.viewport_buf,
                        sel,
                        overlap,
                    );
                }
                // 外缘克制边框、外置浮动滚动条与顶部位置胶囊
                if intersect_rect(expand_rect(sel, 4), region).is_some() {
                    super::edit_scroll::draw_scroll_frame(&mut self.display, sel, self.palette, self.ui);
                }
                if let Some(es) = self.edit_scroll.as_ref() {
                    super::edit_scroll::draw_scrollbars(&mut self.display, sel, es, region, self.palette, self.ui);
                    super::edit_scroll::draw_position_pill(&mut self.display, sel, es, region, self.palette, self.ui);
                }
            } else {
                if let Some(overlap) = intersect_rect(region, sel) {
                    let glow_on = self
                        .doc
                        .objects()
                        .iter()
                        .chain(self.draft.iter())
                        .any(|o| matches!(o.kind, crate::editor::Kind::Glow { .. }));
                    if glow_on {
                        // 选区内先按聚光透明度压暗原图，再逐个恢复聚光亮区（与导出烘焙 pixel-exact 一致）
                        let glow_op = self
                            .doc
                            .objects()
                            .iter()
                            .chain(self.draft.iter())
                            .rev()
                            .find(|o| matches!(o.kind, crate::editor::Kind::Glow { .. }))
                            .map(|o| o.style.glow_opacity)
                            .unwrap_or(self.glow_opacity);
                        blit_region(&mut self.display, &self.original, overlap);
                        super::surface::dim_region(&mut self.display, overlap, crate::editor::glow_dim_k(glow_op));
                        // 逐个恢复聚光区域（草稿也包含在内；与 overlap 求交后回贴原图）
                        for obj in self.doc.objects().iter().chain(self.draft.iter()) {
                            if let crate::editor::Kind::Glow { a, b, corner } = obj.kind {
                                // 重新计算区域四边（floor/ceil 取整，不能用截断：浮点值可能为负或非整数）
                                let (gx0, gy0) = (a.x.min(b.x).floor(), a.y.min(b.y).floor());
                                let (gx1, gy1) = (a.x.max(b.x).ceil(), a.y.max(b.y).ceil());
                                let gr = SelRect {
                                    x: gx0 as i32,
                                    y: gy0 as i32,
                                    w: (gx1 - gx0) as i32,
                                    h: (gy1 - gy0) as i32,
                                };
                                if let Some(part) = intersect_rect(overlap, gr) {
                                    restore_glow(&mut self.display, &self.original, part, (gx0, gy0, gx1, gy1), corner);
                                }
                            }
                        }
                    } else if let Some(mask) = self.irregular_mask.as_ref() {
                        if self.show_cursor && self.captured_cursor.is_some() {
                            blit_region(&mut self.display, &self.original, overlap);
                        } else {
                            super::irregular::blit_masked_region(
                                &mut self.display,
                                &self.original,
                                &self.dimmed,
                                overlap,
                                mask,
                            );
                        }
                    } else {
                        blit_region(&mut self.display, &self.original, overlap);
                    }
                    // 反引号键开启鼠标指针显示：把抓取的指针精灵合成到选区底图上（置于标注之下）
                    if self.show_cursor
                        && let Some(cur) = self.captured_cursor.as_ref()
                    {
                        super::cursor_capture::composite_cursor_clipped(&mut self.display, cur, 0, 0, overlap);
                    }
                    // 聚光或鼠标指针叠加后，不规则掩码外部必须恢复为暗图
                    if (glow_on || (self.show_cursor && self.captured_cursor.is_some()))
                        && let Some(mask) = self.irregular_mask.as_ref()
                    {
                        super::irregular::reapply_dim_outside_mask(&mut self.display, &self.dimmed, overlap, mask);
                    }
                }
                // 2) 标注对象（含正在拖拽的草稿；水印在第二遍始终置顶渲染，不受模糊/马赛克影响）
                let sel_clip = Some((sel.x, sel.y, sel.x + sel.w, sel.y + sel.h));
                render::draw_objects_in_selection(
                    &mut self.display,
                    self.doc.objects(),
                    self.draft.as_ref(),
                    self.text_edit.as_ref().and_then(|e| e.obj_index),
                    (x0, y0, x1, y1),
                    sel_clip,
                );
                // 2a) 三分法构图参考线（G 键开关，仅屏幕显示，不进导出烘焙）
                if self.show_grid && intersect_rect(sel, region).is_some() {
                    draw_rule_of_thirds(&mut self.display, sel, self.ui);
                }
                // 2b) 选中对象的包围框与八向控制柄，箭头另画曲线控制柄；
                // 仅屏幕显示，不进导出烘焙
                if let Some(obj) = self.selected_object().cloned()
                    && render::intersects(&obj.bounds(), (x0, y0, x1, y1))
                {
                    objedit::draw_frame(&mut self.display, &obj, self.ui);
                    draw_curve_handles(&mut self.display, &obj, self.ui);
                }
                // 2b+) 智能打码候选细框与悬停类别标签（位于标注之上、工具栏之下，仅屏幕显示，不进导出烘焙）
                self.draw_smart_mask_guides(region);
                // 2c) 文本输入框（；仅屏幕显示，提交后为对象）
                let edit_color = self.current_color();
                if let Some(edit) = &self.text_edit
                    && intersect_rect(expand_rect(edit.region(), 2), region).is_some()
                {
                    textinput::draw_edit(&mut self.display, edit, edit_color);
                }
                // 3) 选区边框与手柄（只在与选区装饰区域相交时重画）
                if intersect_rect(expand_rect(sel, self.dirty_pad()), region).is_some() {
                    if let Some(mask) = self.irregular_mask.as_ref() {
                        draw_masked_bounds_rect(&mut self.display, sel, self.ui);
                        super::irregular::draw_confirmed_mask_outline(&mut self.display, mask, self.ui);
                        draw_masked_handles(&mut self.display, sel, self.ui);
                    } else {
                        draw_rect(&mut self.display, sel, self.ui);
                        draw_handles(&mut self.display, sel, self.ui);
                    }
                }
            }
        } else {
            if self.snap.candidate.is_some() {
                // 1b) 窗口吸附候选：亮度三档
                //     「桌面暗 < 窗口半亮 < 控件全亮」，细节见 `snap::shade_candidate`。
                //     候选只在没有选区时存在（`Overlay::snap_enabled`），与选区互斥。
                super::snap::shade_candidate(&mut self.display, &self.original, region, &self.snap);
            }
            if !self.multi_windows.is_empty() {
                super::irregular::shade_multi_windows(&mut self.display, &self.original, region, &self.multi_windows);
            }
            if self.lasso_dragging && !self.lasso_pts.is_empty() {
                super::irregular::shade_lasso_preview(
                    &mut self.display,
                    &self.original,
                    &self.dimmed,
                    region,
                    &self.lasso_pts,
                );
            }
            if !self.poly_pts.is_empty() {
                super::irregular::shade_polygon_preview(
                    &mut self.display,
                    &self.original,
                    &self.dimmed,
                    region,
                    &self.poly_pts,
                    self.poly_hover,
                    self.ui,
                );
            }
            if let Some(cand) = self.snap.candidate
                && intersect_rect(expand_rect(cand, 2), region).is_some()
            {
                // 3b) 候选框：只有一条强调色细边，不画手柄（预览不是已确认）
                if self.capture_mode == super::irregular::CaptureMode::MultiWindow {
                    let picked = self
                        .multi_windows
                        .iter()
                        .any(|&(h, r)| (self.snap.hwnd() != 0 && h == self.snap.hwnd()) || r == cand);
                    super::snap::draw_candidate_multi_hover(&mut self.display, cand, picked, self.ui);
                } else {
                    super::snap::draw_candidate(&mut self.display, cand, self.ui);
                }
            }
            if !self.multi_windows.is_empty() {
                super::irregular::draw_multi_windows(&mut self.display, region, &self.multi_windows, self.ui);
            }
            if self.lasso_dragging && !self.lasso_pts.is_empty() {
                super::irregular::draw_lasso_preview(&mut self.display, &self.lasso_pts, self.ui);
            }
            if !self.poly_pts.is_empty() {
                super::irregular::draw_polygon_preview(&mut self.display, &self.poly_pts, self.poly_hover, self.ui);
            }
        }
        // 4) 工具栏
        let state = self.bar_state();
        // 原位选字期间工具栏不响应操作，位置让给识别操作条
        if let Some(bar) = &self.bar
            && self.ocr.is_none()
            && intersect_rect(expand_rect(bar.rect, CHROME_PAD), region).is_some()
        {
            toolbar::draw(&mut self.display, bar, &state, self.palette);
        }
        // 5) 当前唯一展开的覆盖层浮层（字体 / 取色 / 线型 / 徽标 / 尺寸滑条 / 分组 / 更多 / 识字 / 序号样式与格式）
        self.draw_active_popover(region);
        // 6) 选区坐标与尺寸信息胶囊（HUD）：支持相对坐标（P 键）与美化圆角标签（B 键）。
        //    贴图编辑模式不需要尺寸提示；工具栏也不再为它预留空间（见 toolbar::layout_ex）
        let origin = (self.capture.origin_x, self.capture.origin_y);
        let pill_pad = self.ui.px(4.0).max(3);
        if let Some(sel) = self.selection
            && !self.locked_selection
        {
            let beautify_tag = self.beautify.enabled.then(|| format!("美化 R{}", self.beautify.radius));
            if let Some(tr) = self.info_pill_rect()
                && intersect_rect(expand_rect(tr, pill_pad), region).is_some()
            {
                draw_info_pill(
                    &mut self.display,
                    tr,
                    sel,
                    origin,
                    self.palette,
                    self.ui,
                    self.relative_coords,
                    beautify_tag.as_deref(),
                );
            }
        } else if let Some(cand) = self.snap.candidate
            && let Some(r) = self.info_pill_rect()
            && intersect_rect(expand_rect(r, pill_pad), region).is_some()
        {
            draw_info_pill(&mut self.display, r, cand, origin, self.palette, self.ui, false, None);
        }
        // 7) 屏显悬浮元素（提示气泡 / 二次确认 / 快速保存轻提示 / 放大镜）：见 `overlays`
        self.draw_floaters(region);
        Some(region)
    }

    /// 当前可见的选区 / 候选尺寸信息胶囊外框（供 `expand_for_hint` 与 `draw_region` 共享同一几何）。
    pub(super) fn info_pill_rect(&self) -> Option<SelRect> {
        let (w, h) = (self.display.width() as i32, self.display.height() as i32);
        if let Some(sel) = self.selection
            && !self.locked_selection
        {
            let bar_h = self.bar.as_ref().map(|b| b.rect.h).unwrap_or(0);
            let mut tr = text_rect(sel, w, h, bar_h, self.ui);
            if self.beautify.enabled {
                tr.w = (tr.w + self.ui.px(92.0)).min((w - tr.x - self.ui.px(4.0)).max(tr.w));
            }
            Some(tr)
        } else {
            self.snap
                .candidate
                .map(|cand| super::snap::candidate_text_rect(cand, w, h, self.ui))
        }
    }

    /// 选中对象的手柄画在包围盒之外，脏区需一并覆盖（否则手柄残缺或残留）。
    fn expand_for_selected(&self, r: SelRect) -> SelRect {
        let Some(obj) = self.selected_object() else {
            return r;
        };
        let (sx, sy) = self.edit_scroll_offset();
        let doc_clip = (r.x + sx, r.y + sy, r.x + r.w + sx, r.y + r.h + sy);
        if render::intersects(&obj.bounds(), doc_clip) {
            let expanded = expand_rect(r, self.ui.px(HANDLE_PAD_BASE));
            if self.edit_scroll.is_some()
                && let Some(sel) = self.selection
                && let Some(clipped) = intersect_rect(expanded, sel)
            {
                return union_rect(Some(r), Some(clipped)).unwrap_or(r);
            }
            expanded
        } else {
            r
        }
    }

    /// 把脏区扩展到与它相交的所有标注对象的完整包围盒：
    /// 保证被绘制的对象不会画到 `region` 之外，避免像素图与窗口显示不一致。
    fn expand_for_objects(&self, r: SelRect) -> SelRect {
        // 滚动视口模式使用与 `sel` 等大的离屏视口缓冲统一裁剪，脏区绝不需要跨出视口边界
        if self.edit_scroll.is_some() {
            return r;
        }
        let mut r = r;
        loop {
            let clip = (r.x, r.y, r.x + r.w, r.y + r.h);
            let mut changed = false;
            for obj in self.doc.objects().iter().chain(self.draft.iter()) {
                // 水印渲染按脏区精确裁剪，不扩大脏区避免每次微动都全选区重绘
                if matches!(obj.kind, crate::editor::Kind::Watermark { .. }) {
                    continue;
                }
                let bounds = obj.bounds();
                if render::intersects(&bounds, clip) {
                    let c = render::bounds_to_clip(&bounds);
                    let b = SelRect {
                        x: c.0,
                        y: c.1,
                        w: c.2 - c.0,
                        h: c.3 - c.1,
                    };
                    if let Some(u) = union_rect(Some(r), Some(b))
                        && u != r
                    {
                        r = u;
                        changed = true;
                    }
                }
            }
            if !changed {
                return r;
            }
        }
    }
}

/// 两块脏矩形是否重叠或间距在 `gap` 像素以内（用于 `WM_MOUSEMOVE` 合批去重）。
fn rects_overlap_or_near(a: SelRect, b: SelRect, gap: i32) -> bool {
    a.x <= b.x + b.w + gap && b.x <= a.x + a.w + gap && a.y <= b.y + b.h + gap && b.y <= a.y + a.h + gap
}

/// 将新脏区并入当前帧合批队列：仅合并重叠或紧邻的脏区，远距小区域保持独立。
fn merge_dirty_rect(batch: &mut Vec<SelRect>, mut rect: SelRect) {
    if rect.w <= 0 || rect.h <= 0 {
        return;
    }
    const MERGE_GAP: i32 = 8;
    while let Some(pos) = batch.iter().position(|&b| rects_overlap_or_near(b, rect, MERGE_GAP)) {
        let other = batch.swap_remove(pos);
        rect = union_rect(Some(other), Some(rect)).unwrap_or(rect);
    }
    batch.push(rect);
}

#[cfg(test)]
mod tests {
    use super::super::geometry::same_rect;
    use super::{SelRect, merge_dirty_rect};

    #[test]
    fn selection_dirty_covers_old_and_new() {
        // 简单回归：set_selection 依赖 same_rect 判断无变化
        assert!(same_rect(None, None));
        assert!(same_rect(
            Some(SelRect { x: 0, y: 0, w: 1, h: 1 }),
            Some(SelRect { x: 0, y: 0, w: 1, h: 1 })
        ));
        assert!(!same_rect(None, Some(SelRect { x: 0, y: 0, w: 1, h: 1 })));
    }

    #[test]
    fn dirty_batch_merges_overlapping_but_keeps_distant_rects_separate() {
        let mut batch = Vec::new();
        let top_pill = SelRect {
            x: 700,
            y: 16,
            w: 320,
            h: 40,
        };
        let snap = SelRect {
            x: 200,
            y: 400,
            w: 300,
            h: 220,
        };
        let mag = SelRect {
            x: 340,
            y: 520,
            w: 200,
            h: 260,
        };
        merge_dirty_rect(&mut batch, top_pill);
        merge_dirty_rect(&mut batch, snap);
        merge_dirty_rect(&mut batch, mag);
        assert_eq!(batch.len(), 2, "顶部胶囊与底部吸附/放大镜不应拼成整屏");
        assert!(batch.contains(&top_pill));
        assert!(batch.contains(&SelRect {
            x: 200,
            y: 400,
            w: 340,
            h: 380,
        }));
    }
}
