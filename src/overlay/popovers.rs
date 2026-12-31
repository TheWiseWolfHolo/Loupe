// SPDX-License-Identifier: GPL-3.0-only
//! 覆盖层浮层统一控制器：
//! 通过单一枚举 `ActivePopover` 统一管理 10 种浮层（尺寸滑条、分组下拉、更多菜单、识字引擎菜单、
//! 序号样式条、序号格式下拉、取色面板、线型下拉、徽标形态下拉、字体列表），在类型层面保证互斥。

mod entries;
use crate::editor::{BadgeMark, Kind, Mode, Tool};
use crate::overlay::geometry::{SelRect, expand_rect, intersect_rect, union_rect};
use crate::overlay::toolbar::badgemenu::BadgeMenu;
use crate::overlay::toolbar::colorpanel::ColorPanel;
use crate::overlay::toolbar::fontlist::FontPanel;
use crate::overlay::toolbar::linemenu::LineMenu;
use crate::overlay::toolbar::moremenu::{MoreAction, MoreMenu, MoreMenuEntry};
use crate::overlay::toolbar::numpop::{NumberFormatMenu, NumberStyleHit, NumberStylePopover};
use crate::overlay::toolbar::ocrmenu::OcrMenu;
use crate::overlay::toolbar::sizepop::{SizeKind, SizePopover};
use crate::overlay::toolbar::toolmenu::{ToolGroup, ToolMenu, ToolMenuAction, ToolMenuEntry};
use crate::overlay::toolbar::{self, Action, AutoMosaicMode};
use crate::render::icon::Icon;
use crate::settings::hotkey::{key_name, vk_name};
use crate::settings::{ToolbarSlot, UNBOUND};

use super::Overlay;

/// 覆盖层当前唯一展开的浮层（由类型系统保证任意两类浮层绝不同时存在）。
pub(in crate::overlay) enum ActivePopover {
    Size(SizePopover),
    ToolMenu(ToolMenu),
    MoreMenu(MoreMenu),
    OcrMenu(OcrMenu),
    NumberStyle(NumberStylePopover),
    NumberFormat(NumberFormatMenu),
    ColorPanel(ColorPanel),
    LineMenu(LineMenu),
    BadgeMenu(BadgeMenu),
    FontList(FontPanel),
}

mod sizing;

impl ActivePopover {
    /// 浮层包围矩形（脏区合并与重绘用）。
    pub(in crate::overlay) fn rect(&self) -> SelRect {
        match self {
            Self::Size(p) => p.rect,
            Self::ToolMenu(m) => m.rect,
            Self::MoreMenu(m) => m.rect,
            Self::OcrMenu(m) => m.rect,
            Self::NumberStyle(p) => p.rect,
            Self::NumberFormat(m) => m.rect(),
            Self::ColorPanel(p) => p.rect,
            Self::LineMenu(m) => m.rect(),
            Self::BadgeMenu(m) => m.rect(),
            Self::FontList(p) => p.rect,
        }
    }

    /// 鼠标是否落在当前浮层内。
    pub(in crate::overlay) fn contains(&self, x: i32, y: i32) -> bool {
        match self {
            Self::Size(p) => p.contains(x, y),
            Self::ToolMenu(m) => m.contains(x, y),
            Self::MoreMenu(m) => m.contains(x, y),
            Self::OcrMenu(m) => m.contains(x, y),
            Self::NumberStyle(p) => p.contains(x, y),
            Self::NumberFormat(m) => m.contains(x, y),
            Self::ColorPanel(p) => p.contains(x, y),
            Self::LineMenu(m) => m.contains(x, y),
            Self::BadgeMenu(m) => m.contains(x, y),
            Self::FontList(p) => p.contains(x, y),
        }
    }

    /// 是否属于新版工具栏浮层（尺寸 / 分组 / 更多 / 识字引擎 / 序号样式 / 序号格式）。
    pub(in crate::overlay) fn is_toolbar_popover(&self) -> bool {
        matches!(
            self,
            Self::Size(_)
                | Self::ToolMenu(_)
                | Self::MoreMenu(_)
                | Self::OcrMenu(_)
                | Self::NumberStyle(_)
                | Self::NumberFormat(_)
        )
    }
}

impl Overlay {
    /// 按当前显示器 DPI 计算浮层（`GlassStyle::Popover`）完整外晕所需的脏区外扩像素。
    pub(in crate::overlay) fn popover_dirty_pad(&self) -> i32 {
        self.ui.px(10.0).max(10)
    }

    /// 当前展开的第一行工具分组（供工具栏按钮高亮使用）。
    pub(in crate::overlay) fn open_tool_group(&self) -> Option<ToolGroup> {
        match self.popover.as_ref() {
            Some(ActivePopover::ToolMenu(m)) => Some(m.group),
            _ => None,
        }
    }

    pub(in crate::overlay) fn more_menu_open(&self) -> bool {
        matches!(self.popover, Some(ActivePopover::MoreMenu(_)))
    }

    pub(in crate::overlay) fn size_pop_open(&self) -> bool {
        matches!(self.popover, Some(ActivePopover::Size(_)))
    }

    pub(in crate::overlay) fn num_style_open(&self) -> bool {
        matches!(self.popover, Some(ActivePopover::NumberStyle(_)))
    }

    pub(in crate::overlay) fn num_format_open(&self) -> bool {
        matches!(self.popover, Some(ActivePopover::NumberFormat(_)))
    }

    pub(in crate::overlay) fn ocr_menu_open(&self) -> bool {
        matches!(self.popover, Some(ActivePopover::OcrMenu(_)))
    }

    /// 任意一个新版工具栏浮层是否处于展开状态（供 `Esc` 分层回退使用）。
    pub(in crate::overlay) fn toolbar_popover_open(&self) -> bool {
        self.popover.as_ref().is_some_and(ActivePopover::is_toolbar_popover)
    }

    /// 鼠标是否落在任意新版工具栏浮层内（光标形状与滚轮拦截共用）。
    pub(in crate::overlay) fn over_toolbar_popover(&self, x: i32, y: i32) -> bool {
        self.popover
            .as_ref()
            .is_some_and(|p| p.is_toolbar_popover() && p.contains(x, y))
    }

    /// 收起全部新版工具栏浮层并重绘旧区域与工具栏高亮态。
    pub(in crate::overlay) fn close_all_toolbar_popovers(&mut self) {
        if let Some((_, _, begun)) = self.size_slider_drag.take()
            && begun
        {
            self.doc.commit(false);
        }
        if self.toolbar_popover_open()
            && let Some(old) = self.popover.take()
        {
            let dirty = union_rect(Some(old.rect()), self.bar.as_ref().map(|b| b.rect));
            let pad = self.popover_dirty_pad();
            if let Some(d) = dirty {
                self.repaint(expand_rect(d, pad));
            }
        }
    }

    /// 打开任意新浮层前，先收起当前展开的其它浮层，确保全局严格互斥。
    pub(in crate::overlay) fn close_all_popups_for_switch(&mut self) {
        if let Some((_, _, begun)) = self.size_slider_drag.take()
            && begun
        {
            self.doc.commit(false);
        }
        if let Some(old) = self.popover.take() {
            let dirty = union_rect(Some(old.rect()), self.bar.as_ref().map(|b| b.rect));
            let pad = self.popover_dirty_pad();
            if let Some(d) = dirty {
                self.repaint(expand_rect(d, pad));
            }
        }
    }

    /// 展开或收起尺寸滑条弹出条。
    pub(in crate::overlay) fn toggle_size_popover(&mut self, kind: SizeKind, anchor_action: Action) {
        if matches!(self.popover.as_ref(), Some(ActivePopover::Size(p)) if p.kind == kind) {
            self.close_all_toolbar_popovers();
            return;
        }
        self.close_all_popups_for_switch();
        let Some(bar) = self.bar.as_ref() else {
            return;
        };
        let Some(anchor) = bar.action_rect(anchor_action) else {
            return;
        };
        let (vw, vh) = (self.display.width() as i32, self.display.height() as i32);
        let pop = SizePopover::open(kind, anchor, bar.rect, vw, vh, self.ui);
        let dirty = union_rect(Some(pop.rect), Some(bar.rect));
        let pad = self.popover_dirty_pad();
        self.popover = Some(ActivePopover::Size(pop));
        if let Some(d) = dirty {
            self.repaint(expand_rect(d, pad));
        }
    }

    /// 展开或收起第一行工具分组下拉菜单。
    pub(in crate::overlay) fn toggle_tool_menu(&mut self, group: ToolGroup) {
        if matches!(self.popover.as_ref(), Some(ActivePopover::ToolMenu(m)) if m.group == group) {
            self.close_all_toolbar_popovers();
            return;
        }
        self.close_all_popups_for_switch();
        let Some(bar) = self.bar.as_ref() else {
            return;
        };
        let anchor = bar
            .group_rect(group)
            .or_else(|| bar.action_rect(Action::ToolGroupMenu(group)));
        let Some(anchor) = anchor else {
            return;
        };
        let entries = self.build_tool_menu_entries(group);
        if entries.is_empty() {
            return;
        }
        let (vw, vh) = (self.display.width() as i32, self.display.height() as i32);
        let menu = ToolMenu::open(group, entries, anchor, bar.rect, vw, vh, self.ui);
        let dirty = union_rect(Some(menu.rect), Some(bar.rect));
        let pad = self.popover_dirty_pad();
        self.popover = Some(ActivePopover::ToolMenu(menu));
        if let Some(d) = dirty {
            self.repaint(expand_rect(d, pad));
        }
    }

    /// 展开或收起第一行末尾 `...` 更多动作菜单。
    pub(in crate::overlay) fn toggle_more_menu(&mut self) {
        if self.more_menu_open() {
            self.close_all_toolbar_popovers();
            return;
        }
        self.close_all_popups_for_switch();
        let Some(bar) = self.bar.as_ref() else {
            return;
        };
        let Some(anchor) = bar.action_rect(Action::MoreMenu) else {
            return;
        };
        let entries = self.build_more_menu_entries();
        let (vw, vh) = (self.display.width() as i32, self.display.height() as i32);
        let menu = MoreMenu::open(entries, anchor, bar.rect, vw, vh, self.ui);
        let dirty = union_rect(Some(menu.rect), Some(bar.rect));
        let pad = self.popover_dirty_pad();
        self.popover = Some(ActivePopover::MoreMenu(menu));
        if let Some(d) = dirty {
            self.repaint(expand_rect(d, pad));
        }
    }

    /// 展开或收起第一行识字引擎切换下拉菜单（本地离线 / Mistral OCR / 视觉模型）。
    pub(in crate::overlay) fn toggle_ocr_menu(&mut self) {
        if self.ocr_menu_open() {
            self.close_all_toolbar_popovers();
            return;
        }
        self.close_all_popups_for_switch();
        let Some(bar) = self.bar.as_ref() else {
            return;
        };
        let anchor = bar.ocr_group_rect().or_else(|| bar.action_rect(Action::OcrMenu));
        let Some(anchor) = anchor else {
            return;
        };
        let entries = OcrMenu::build_entries(
            crate::translate::cloud_ocr_engine(),
            crate::ocr::select::should_direct_cloud_ocr_now(),
            crate::translate::mistral_ocr_configured(),
            crate::translate::available(),
        );
        let (vw, vh) = (self.display.width() as i32, self.display.height() as i32);
        let menu = OcrMenu::open(entries, anchor, bar.rect, vw, vh, self.ui);
        let dirty = union_rect(Some(menu.rect), Some(bar.rect));
        let pad = self.popover_dirty_pad();
        self.popover = Some(ActivePopover::OcrMenu(menu));
        if let Some(d) = dirty {
            self.repaint(expand_rect(d, pad));
        }
    }

    /// 展开或收起序号第二行徽标样式与勾叉弹出条。
    pub(in crate::overlay) fn toggle_num_style_pop(&mut self) {
        if self.num_style_open() {
            self.close_all_toolbar_popovers();
            return;
        }
        self.close_all_popups_for_switch();
        let Some(bar) = self.bar.as_ref() else {
            return;
        };
        let Some(anchor) = bar.action_rect(Action::NumberStyleMenu) else {
            return;
        };
        let (vw, vh) = (self.display.width() as i32, self.display.height() as i32);
        let pop = NumberStylePopover::open(anchor, bar.rect, vw, vh, self.ui);
        let dirty = union_rect(Some(pop.rect), Some(bar.rect));
        let pad = self.popover_dirty_pad();
        self.popover = Some(ActivePopover::NumberStyle(pop));
        if let Some(d) = dirty {
            self.repaint(expand_rect(d, pad));
        }
    }

    /// 展开或收起序号第二行格式下拉菜单。
    pub(in crate::overlay) fn toggle_num_format_menu(&mut self) {
        if self.num_format_open() {
            self.close_all_toolbar_popovers();
            return;
        }
        self.close_all_popups_for_switch();
        let Some(bar) = self.bar.as_ref() else {
            return;
        };
        let Some(anchor) = bar.action_rect(Action::NumberFormatMenu) else {
            return;
        };
        let (vw, vh) = (self.display.width() as i32, self.display.height() as i32);
        let menu = NumberFormatMenu::open(anchor, bar.rect, vw, vh, self.ui);
        let dirty = union_rect(Some(menu.rect()), Some(bar.rect));
        let pad = self.popover_dirty_pad();
        self.popover = Some(ActivePopover::NumberFormat(menu));
        if let Some(d) = dirty {
            self.repaint(expand_rect(d, pad));
        }
    }

    /// 处理全部新版工具栏浮层的左键按下；点击浮层外部时收起并返回 `false` 以便穿透到画布。
    pub(in crate::overlay) fn on_toolbar_popover_down(&mut self, x: i32, y: i32) -> bool {
        if let Some(ActivePopover::Size(pop)) = self.popover.as_ref() {
            let pop = pop.clone();
            if !pop.contains(x, y) {
                self.close_all_toolbar_popovers();
                return false;
            }
            if pop.hit_slider(x, y) {
                let start_val = self.current_size_value(pop.kind);
                let begun = self.size_has_undo_target(pop.kind);
                if begun {
                    self.doc.begin();
                }
                self.size_slider_drag = Some((pop.kind, start_val, begun));
                let next_val = pop.value_from_x(x);
                self.apply_size_value(pop.kind, next_val, false);
            }
            return true;
        }

        if let Some(ActivePopover::ToolMenu(menu)) = self.popover.as_ref() {
            if !menu.contains(x, y) {
                self.close_all_toolbar_popovers();
                return false;
            }
            let hit = menu.hit_action(x, y);
            self.close_all_toolbar_popovers();
            if let Some(act) = hit {
                self.dispatch_tool_menu_action(act);
            }
            return true;
        }

        if let Some(ActivePopover::MoreMenu(menu)) = self.popover.as_ref() {
            if !menu.contains(x, y) {
                self.close_all_toolbar_popovers();
                return false;
            }
            let hit = menu.hit_action(x, y);
            self.close_all_toolbar_popovers();
            if let Some(act) = hit {
                self.dispatch_more_action(act);
            }
            return true;
        }

        if let Some(ActivePopover::OcrMenu(menu)) = self.popover.as_ref() {
            if !menu.contains(x, y) {
                self.close_all_toolbar_popovers();
                return false;
            }
            if let Some(engine) = menu.hit_engine(x, y) {
                self.close_all_toolbar_popovers();
                crate::settings::tuning::switch_ocr_engine(engine);
                self.repaint_toolbar_chrome();
                self.on_ocr();
            }
            return true;
        }

        if let Some(ActivePopover::NumberStyle(pop)) = self.popover.as_ref() {
            if !pop.contains(x, y) {
                self.close_all_toolbar_popovers();
                return false;
            }
            let hit = pop.hit(x, y);
            if let Some(item) = hit {
                self.close_all_toolbar_popovers();
                match item {
                    NumberStyleHit::Style(style) => {
                        self.badge_mark = BadgeMark::Num;
                        crate::editor::badge_store(BadgeMark::Num);
                        let _ = self.apply_mark_to_selected(BadgeMark::Num);
                        self.apply_action(Action::BadgeStyle(style));
                    }
                    NumberStyleHit::Mark(mark) => self.apply_action(Action::BadgeMark(mark)),
                    NumberStyleHit::Renumber => self.renumber_serials(),
                }
            }
            return true;
        }

        if let Some(ActivePopover::NumberFormat(menu)) = self.popover.as_ref() {
            if !menu.contains(x, y) {
                self.close_all_toolbar_popovers();
                return false;
            }
            let hit = menu.hit(x, y);
            self.close_all_toolbar_popovers();
            if let Some(fmt) = hit {
                self.apply_action(Action::SerialFormat(fmt));
            }
            return true;
        }

        false
    }

    /// 尺寸滑条拖拽推进；返回 `true` 表示当前鼠标移动已被滑条消费。
    pub(in crate::overlay) fn on_size_slider_move(&mut self, x: i32) -> bool {
        let Some((kind, _, _)) = self.size_slider_drag else {
            return false;
        };
        if let Some(ActivePopover::Size(pop)) = self.popover.as_ref() {
            let next_val = pop.value_from_x(x);
            self.apply_size_value(kind, next_val, false);
        }
        true
    }

    /// 结束尺寸滑条拖拽并提交单步撤销。
    pub(in crate::overlay) fn on_size_slider_up(&mut self) -> bool {
        let Some((kind, start_val, begun)) = self.size_slider_drag.take() else {
            return false;
        };
        if begun {
            let changed = (self.current_size_value(kind) - start_val).abs() > 0.001;
            self.doc.commit(changed);
        }
        self.repaint_toolbar_chrome();
        true
    }

    /// 更新新版工具栏菜单与浮层的悬停高亮（仅悬停项变化时局部重绘）。
    pub(in crate::overlay) fn on_toolbar_popover_hover(&mut self, x: i32, y: i32) {
        let dirty = match self.popover.as_mut() {
            Some(ActivePopover::ToolMenu(menu)) => menu.hover_at(x, y).then_some(menu.rect),
            Some(ActivePopover::MoreMenu(menu)) => menu.hover_at(x, y).then_some(menu.rect),
            Some(ActivePopover::OcrMenu(menu)) => menu.hover_at(x, y).then_some(menu.rect),
            Some(ActivePopover::NumberStyle(pop)) => pop.hover_at(x, y).then_some(pop.rect),
            Some(ActivePopover::NumberFormat(menu)) => menu.hover_at(x, y).then_some(menu.rect()),
            _ => None,
        };
        let pad = self.popover_dirty_pad();
        if let Some(r) = dirty {
            self.repaint(expand_rect(r, pad));
        }
    }

    /// 工具栏与尺寸弹出条上的滚轮联动：
    /// 1) 光标在 `SizePopover` 上直接调节对应参数；
    /// 2) 光标在其它弹出菜单上拦截滚轮，防止穿透到画布；
    /// 3) 光标在工具栏数字/滑条控件上直接调节对应参数并即时刷新工具栏与已开浮层。
    pub(in crate::overlay) fn on_toolbar_wheel(&mut self, ox: i32, oy: i32, delta: i16, shift: bool) -> bool {
        let dir = if delta > 0 { 1.0 } else { -1.0 };
        let mult = if shift { 3.0 } else { 1.0 };

        if let Some(ActivePopover::Size(pop)) = self.popover.as_ref()
            && pop.contains(ox, oy)
        {
            let kind = pop.kind;
            let next = kind.snap(self.current_size_value(kind) + dir * kind.step() * mult);
            self.apply_size_value(kind, next, true);
            return true;
        }

        if let Some(ActivePopover::MoreMenu(menu)) = self.popover.as_mut()
            && menu.contains(ox, oy)
        {
            let rect = menu.rect;
            if menu.scroll(ox, oy, delta) {
                let pad = self.popover_dirty_pad();
                self.repaint(expand_rect(rect, pad));
            }
            return true;
        }
        if self.over_toolbar_popover(ox, oy) {
            return true;
        }

        let Some(action) = self.bar.as_ref().and_then(|b| b.hit(ox, oy)) else {
            return false;
        };
        match action {
            Action::SizePill => {
                let kind = self.active_size_pill_kind();
                let next = kind.snap(self.current_size_value(kind) + dir * kind.step() * mult);
                self.apply_size_value(kind, next, true);
                true
            }
            Action::FontSize => {
                let kind = SizeKind::FontSize;
                let next = kind.snap(self.current_size_value(kind) + dir * kind.step() * mult);
                self.apply_size_value(kind, next, true);
                true
            }
            Action::GlowOpacity => {
                let kind = SizeKind::GlowOpacity;
                let next = kind.snap(self.current_size_value(kind) + dir * kind.step() * mult);
                self.apply_size_value(kind, next, true);
                true
            }
            Action::BlurSlider | Action::BlurSize => {
                let step = dir * mult;
                let (_, cur_r) = self.blur_state();
                let next = (cur_r + step).clamp(4.0, 48.0);
                self.apply_blur_radius(next);
                true
            }
            Action::NumberDec | Action::NumberInc => {
                let delta_n = if delta > 0 { 1 } else { -1 };
                self.adjust_serial_number(delta_n);
                true
            }
            _ => false,
        }
    }

    /// 渲染当前唯一展开的覆盖层浮层（位于工具栏之后、HUD 与气泡提示之前）。
    pub(in crate::overlay) fn draw_active_popover(&mut self, region: SelRect) {
        let Some(rect) = self.popover.as_ref().map(ActivePopover::rect) else {
            return;
        };
        if intersect_rect(expand_rect(rect, self.popover_dirty_pad()), region).is_none() {
            return;
        }
        match self.popover.as_ref() {
            Some(ActivePopover::Size(pop)) => {
                let kind = pop.kind;
                let value = self.current_size_value(kind);
                if let Some(ActivePopover::Size(pop)) = self.popover.as_ref() {
                    toolbar::sizepop::render(&mut self.display, pop, value, self.palette);
                }
            }
            Some(ActivePopover::ToolMenu(menu)) => {
                toolbar::toolmenu::render(&mut self.display, menu, self.palette);
            }
            Some(ActivePopover::MoreMenu(menu)) => {
                toolbar::moremenu::render(&mut self.display, menu, self.palette);
            }
            Some(ActivePopover::OcrMenu(menu)) => {
                toolbar::ocrmenu::render(&mut self.display, menu, self.palette);
            }
            Some(ActivePopover::NumberStyle(_)) => {
                let badge_style = self.effective_badge_style();
                if let Some(ActivePopover::NumberStyle(pop)) = self.popover.as_ref() {
                    toolbar::numpop::render_style_popover(
                        &mut self.display,
                        pop,
                        self.badge_mark,
                        badge_style,
                        self.palette,
                    );
                }
            }
            Some(ActivePopover::NumberFormat(_)) => {
                let serial_fmt = self.effective_serial_format();
                if let Some(ActivePopover::NumberFormat(menu)) = self.popover.as_ref() {
                    toolbar::numpop::render_format_menu(&mut self.display, menu, serial_fmt, self.palette);
                }
            }
            Some(ActivePopover::ColorPanel(panel)) => {
                toolbar::colorpanel::render(&mut self.display, panel, self.palette);
            }
            Some(ActivePopover::LineMenu(menu)) => {
                toolbar::linemenu::render(&mut self.display, menu, self.line_style, self.palette);
            }
            Some(ActivePopover::BadgeMenu(menu)) => {
                toolbar::badgemenu::render_ex(
                    &mut self.display,
                    menu,
                    self.badge_mark,
                    self.badge_style,
                    self.serial_format,
                    self.palette,
                );
            }
            Some(ActivePopover::FontList(panel)) => {
                let panel = panel.clone();
                let (family, ..) = self.font_state();
                toolbar::fontlist::render(&mut self.display, &panel, &family, self.palette);
            }
            None => {}
        }
    }

    /// 切换导出美化圆角开关并跨会话持久化。
    pub(in crate::overlay) fn toggle_beautify(&mut self) {
        self.beautify.enabled = !self.beautify.enabled;
        unsafe {
            use windows::Win32::Foundation::{LPARAM, WPARAM};
            if windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                Some(self.main_hwnd),
                crate::app::WM_BEAUTIFY_CHANGED,
                WPARAM(usize::from(self.beautify.enabled)),
                LPARAM(0),
            )
            .is_err()
            {
                self.show_notice_toast("美化开关只在本次截图生效");
                self.repaint_info_pill();
                return;
            }
        }
        self.repaint_info_pill();
        if self.beautify.enabled {
            let r = self.beautify.radius;
            self.show_notice_toast(&format!("导出美化已开启（圆角 R{r}，[ / ] 调圆角）"));
        } else {
            self.show_notice_toast("导出美化已关闭");
        }
    }

    fn dispatch_tool_menu_action(&mut self, act: ToolMenuAction) {
        match act {
            ToolMenuAction::Tool(t) => {
                // 从下拉菜单显式点选工具：直接激活该工具，不触发「再点退出回移动态」
                let changed = self.mode != Mode::Draw(t);
                self.mode = Mode::Draw(t);
                self.remember_group_tool(t);
                if changed && self.color_index >= crate::editor::GRADIENT_SWATCH {
                    self.advance_gradient();
                }
                self.refresh_toolbar();
                self.repaint_toolbar_chrome();
            }
            ToolMenuAction::Watermark => self.toggle_watermark(),
            ToolMenuAction::AutoMosaic(mode) => {
                self.mode = Mode::Draw(Tool::Blur);
                self.refresh_toolbar();
                let action = match mode {
                    AutoMosaicMode::Privacy => Action::AutoMosaicPrivacy,
                    AutoMosaicMode::Avatar => Action::AutoMosaicAvatar,
                    AutoMosaicMode::All => Action::AutoMosaicAll,
                };
                self.on_blur_action(action);
            }
        }
    }

    fn dispatch_more_action(&mut self, act: MoreAction) {
        match act {
            MoreAction::Private => self.enable_private(),
            MoreAction::Collect => self.collect_selection(true),
            MoreAction::Continue => self.collect_selection(false),
            MoreAction::ExactSize => self.start_size_input(),
            MoreAction::Translate => self.on_quick_translate(),
            MoreAction::TranslateImage => self.dispatch_vision_translate_selection(),
            MoreAction::TableOcr => self.on_quick_export_table(),
            MoreAction::LatexFormula => self.on_quick_vision(true),
            MoreAction::DocMarkdown => self.on_quick_export_markdown(),
            MoreAction::QuickSave => self.on_quick_save(),
            MoreAction::CopyMdImage => self.on_copy_markdown_image(),
            MoreAction::ToggleBeautify => self.toggle_beautify(),
        }
    }
}

fn is_stroke_width_kind(kind: &Kind) -> bool {
    matches!(
        kind,
        Kind::Rect { .. }
            | Kind::Ellipse { .. }
            | Kind::Line { .. }
            | Kind::Polyline { .. }
            | Kind::Arrow { .. }
            | Kind::Freehand { .. }
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overlay::ui::Ui;

    #[test]
    fn active_popover_unifies_geometry_and_classification() {
        let ui = Ui::from_dpi(96);
        let anchor = SelRect {
            x: 240,
            y: 300,
            w: 36,
            h: 28,
        };
        let bar = SelRect {
            x: 160,
            y: 300,
            w: 440,
            h: 38,
        };
        let size = ActivePopover::Size(SizePopover::open(SizeKind::LineWidth, anchor, bar, 1366, 768, ui));
        assert!(size.is_toolbar_popover());
        let sr = size.rect();
        assert!(size.contains(sr.x + 10, sr.y + 10));
        assert!(!size.contains(sr.x - 5, sr.y));

        let color = ActivePopover::ColorPanel(ColorPanel::open(anchor, bar, [217, 119, 87, 200], 1366, 768, ui));
        assert!(!color.is_toolbar_popover());
        let cr = color.rect();
        assert!(color.contains(cr.x + 10, cr.y + 10));

        let num = ActivePopover::NumberStyle(NumberStylePopover::open(anchor, bar, 1366, 768, ui));
        assert!(num.is_toolbar_popover());
        let nr = num.rect();
        assert!(num.contains(nr.x + 10, nr.y + 10));
    }
}
