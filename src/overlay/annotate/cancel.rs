// SPDX-License-Identifier: GPL-3.0-only
//! 取消截图的**分层回退**决策。
//! 从 `annotate` 拆出，控制单文件规模；纯函数便于单测，调用方见 `annotate::on_cancel`。

/// 取消截图的分层步骤：由内向外逐层回退，
/// 只有会丢标注时才需确认。
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum CancelStep {
    /// 收起取色面板。
    ColorPanel,
    /// 收起线型下拉。
    LineMenu,
    /// 收起徽标形态下拉。
    BadgeMenu,
    /// 收起字体面板。
    FontPanel,
    /// 收起尺寸滑条、工具分组下拉、更多菜单或序号样式/格式浮层。
    ToolbarPopover,
    /// 完成当前文本 / 序号输入（右键语义：保留已输入内容）。
    CommitText,
    /// 有未保存标注，进入二次确认（同键连按两次，见 `cancel_hint`）。
    Confirm,
    /// 直接退出。
    Exit,
}

/// 取消分层决策（纯函数，便于单测）：面板优先于输入，输入优先于退出；
/// 有标注时进入二次确认。
pub(super) fn cancel_step(
    color_panel: bool,
    line_menu: bool,
    badge_menu: bool,
    font_panel: bool,
    toolbar_popover: bool,
    editing: bool,
    has_annotations: bool,
) -> CancelStep {
    if color_panel {
        CancelStep::ColorPanel
    } else if line_menu {
        CancelStep::LineMenu
    } else if badge_menu {
        CancelStep::BadgeMenu
    } else if font_panel {
        CancelStep::FontPanel
    } else if toolbar_popover {
        CancelStep::ToolbarPopover
    } else if editing {
        CancelStep::CommitText
    } else if has_annotations {
        CancelStep::Confirm
    } else {
        CancelStep::Exit
    }
}

/// 不规则 / 多窗口采集或已确认不规则选区的取消动作（纯函数，便于单测）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum IrregularCancelAction {
    /// 不由不规则逻辑接管，交还常规分层取消流程。
    PassThrough,
    /// 取消当前进行中的自由套索轨迹。
    ClearLasso,
    /// 多边形步退最后一个顶点（右键）。
    PopPolygonVertex,
    /// 清空全部多边形顶点（Esc）。
    ClearPolygon,
    /// 多窗口移除最后一个已选窗口（右键）。
    PopMultiWindow,
    /// 清空全部已选多窗口（Esc）。
    ClearMultiWindows,
    /// 从已确认的无标注不规则选区退回采集阶段并清空全部不规则状态。
    ResetSelectionToSelecting,
}

/// 根据当前不规则采集 / 掩码状态与按键计算回退动作（纯函数，便于单测）。
#[allow(clippy::too_many_arguments)]
pub(super) fn irregular_cancel_action(
    has_blocking_ui: bool,
    has_selection: bool,
    has_irregular_mask: bool,
    locked_selection: bool,
    has_annotations: bool,
    has_lasso: bool,
    has_poly: bool,
    has_multi_windows: bool,
    is_rbutton: bool,
) -> IrregularCancelAction {
    if has_blocking_ui {
        return IrregularCancelAction::PassThrough;
    }
    if !has_selection {
        if has_lasso {
            return IrregularCancelAction::ClearLasso;
        }
        if has_poly {
            return if is_rbutton {
                IrregularCancelAction::PopPolygonVertex
            } else {
                IrregularCancelAction::ClearPolygon
            };
        }
        if has_multi_windows {
            return if is_rbutton {
                IrregularCancelAction::PopMultiWindow
            } else {
                IrregularCancelAction::ClearMultiWindows
            };
        }
        return IrregularCancelAction::PassThrough;
    }
    if has_irregular_mask && !locked_selection && !has_annotations {
        return IrregularCancelAction::ResetSelectionToSelecting;
    }
    IrregularCancelAction::PassThrough
}

impl super::super::Overlay {
    /// 清空全部不规则选区掩码与采集暂存状态（`irregular_mask`、`lasso_pts`、`poly_pts`、`multi_windows`）。
    pub(in crate::overlay) fn clear_irregular_state(&mut self) {
        self.irregular_mask = None;
        self.drag_orig_mask = None;
        self.lasso_pts.clear();
        self.lasso_dragging = false;
        self.poly_pts.clear();
        self.poly_hover = None;
        self.multi_windows.clear();
    }

    /// 弹出多窗口预选列表中的最后一个窗口并刷新画布与顶部胶囊（`Backspace` / 右键）。
    pub(in crate::overlay) fn pop_multi_window(&mut self) -> bool {
        if self.multi_windows.is_empty() {
            return false;
        }
        let pad = self.ui.px(28.0);
        let old_dirty = super::super::irregular::multi_windows_dirty_rect(&self.multi_windows, pad);
        let _ = self.multi_windows.pop();
        if let Some(d) = old_dirty {
            self.repaint(d);
        }
        self.repaint_mode_pill_now();
        true
    }

    /// 处理不规则采集态与已确认不规则选区的取消 / 回退；返回 `true` 表示本次取消已被消费。
    pub(in crate::overlay) fn try_cancel_irregular(&mut self, key: u32) -> bool {
        if self.quick.pending.is_some() {
            return false;
        }
        let blocking = self.color_panel_open()
            || self.line_menu_open()
            || self.badge_menu_open()
            || self.font_list_open()
            || self.toolbar_popover_open()
            || self.is_editing_text();
        let action = irregular_cancel_action(
            blocking,
            self.selection.is_some(),
            self.irregular_mask.is_some(),
            self.locked_selection,
            !self.doc.is_empty(),
            self.lasso_dragging || !self.lasso_pts.is_empty(),
            !self.poly_pts.is_empty(),
            !self.multi_windows.is_empty(),
            key == super::super::cancel_hint::KEY_RBUTTON,
        );
        match action {
            IrregularCancelAction::PassThrough => false,
            IrregularCancelAction::ClearLasso => {
                if let Some(d) = self.clear_staging_irregular_dirty() {
                    self.repaint(d);
                }
                true
            }
            IrregularCancelAction::PopPolygonVertex => self.pop_polygon_vertex(),
            IrregularCancelAction::ClearPolygon => {
                if let Some(d) = self.clear_staging_irregular_dirty() {
                    self.repaint(d);
                }
                true
            }
            IrregularCancelAction::PopMultiWindow => self.pop_multi_window(),
            IrregularCancelAction::ClearMultiWindows => {
                if let Some(d) = self.clear_staging_irregular_dirty() {
                    self.repaint(d);
                }
                self.repaint_mode_pill_now();
                true
            }
            IrregularCancelAction::ResetSelectionToSelecting => {
                self.clear_irregular_state();
                self.set_selected(None);
                self.phase = super::super::interaction::Phase::Adjusting;
                self.set_selection(None);
                self.sync_magnifier_visibility();
                if self.capture_mode.uses_window_snap() {
                    self.update_snap_at_cursor();
                }
                self.refresh_mode_pill(None, true);
                self.apply_cursor_now(self.hwnd);
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 分层优先级：取色面板 > 线型下拉 > 徽标下拉 > 字体面板 > 工具栏浮层 > 文本输入 > （有标注？确认）> 退出。
    #[test]
    fn cancel_step_recedes_layer_by_layer() {
        assert_eq!(
            cancel_step(true, true, true, true, true, true, true),
            CancelStep::ColorPanel
        );
        assert_eq!(
            cancel_step(false, true, true, true, true, true, true),
            CancelStep::LineMenu
        );
        assert_eq!(
            cancel_step(false, false, true, true, true, true, true),
            CancelStep::BadgeMenu
        );
        assert_eq!(
            cancel_step(false, false, false, true, true, true, true),
            CancelStep::FontPanel
        );
        assert_eq!(
            cancel_step(false, false, false, false, true, true, true),
            CancelStep::ToolbarPopover
        );
        assert_eq!(
            cancel_step(false, false, false, false, false, true, true),
            CancelStep::CommitText
        );
        // 无面板 / 无输入：有标注需确认，否则直接退出
        assert_eq!(
            cancel_step(false, false, false, false, false, false, true),
            CancelStep::Confirm
        );
        assert_eq!(
            cancel_step(false, false, false, false, false, false, false),
            CancelStep::Exit
        );
        // 有标注不会绕过前面的层
        assert_eq!(
            cancel_step(false, false, false, true, false, false, true),
            CancelStep::FontPanel
        );
    }

    #[test]
    fn irregular_cancel_handles_staging_and_selection_reset() {
        // 默认矩形模式直接透传给常规取消
        assert_eq!(
            irregular_cancel_action(false, true, false, false, false, false, false, false, false),
            IrregularCancelAction::PassThrough
        );
        // 多边形：右键步退单点，Esc 清空全部
        assert_eq!(
            irregular_cancel_action(false, false, false, false, false, false, true, false, true),
            IrregularCancelAction::PopPolygonVertex
        );
        assert_eq!(
            irregular_cancel_action(false, false, false, false, false, false, true, false, false),
            IrregularCancelAction::ClearPolygon
        );
        // 多窗口：右键弹出最后一个窗口，Esc 全部清空
        assert_eq!(
            irregular_cancel_action(false, false, false, false, false, false, false, true, true),
            IrregularCancelAction::PopMultiWindow
        );
        assert_eq!(
            irregular_cancel_action(false, false, false, false, false, false, false, true, false),
            IrregularCancelAction::ClearMultiWindows
        );
        // 已确认的无标注不规则选区回退到采集阶段；已有标注或存在浮层则交还常规分层取消
        assert_eq!(
            irregular_cancel_action(false, true, true, false, false, false, false, false, true),
            IrregularCancelAction::ResetSelectionToSelecting
        );
        assert_eq!(
            irregular_cancel_action(false, true, true, false, true, false, false, false, true),
            IrregularCancelAction::PassThrough
        );
        assert_eq!(
            irregular_cancel_action(true, true, true, false, false, false, false, false, true),
            IrregularCancelAction::PassThrough
        );
    }
}
