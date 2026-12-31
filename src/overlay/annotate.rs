// SPDX-License-Identifier: GPL-3.0-only
//! 标注状态与输出：当前工具与样式、工具栏动作、
//! 撤销/重做、复制与保存。

mod cancel;
mod output;
pub(super) mod style;

use cancel::{CancelStep, cancel_step};
pub(in crate::overlay) use style::{fill_enabled_for, gradient_enabled_for, has_stroke, line_enabled_for};

// 画布 ↔ 屏幕坐标换算：贴图 / 长截图 / 快速选区共用一份
pub(in crate::overlay) use output::to_screen;

use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};

use super::{geometry::SelRect, toolbar};
use crate::editor::Style;

impl super::Overlay {
    /// 推进到下一套渐变：**落笔成对象**与**切换工具**都调用它。
    /// 用「基准 + 计数」生成，不拿上一套终点当起点（否则经 u8 往返逐套漂、步长越走越小）。
    pub(super) fn advance_gradient(&mut self) {
        self.gradient_count = self.gradient_count.wrapping_add(1);
        self.gradient = crate::editor::Gradient::nth(self.gradient_base, self.gradient_count);
    }

    /// 当前标注色：渐变色块时用渐变中点作代表色（取色面板 / 提示 / 徽标对比度）。
    pub(super) fn current_color(&self) -> [u8; 4] {
        if self.color_index >= crate::editor::GRADIENT_SWATCH {
            self.gradient.representative()
        } else {
            self.colors[self.color_index]
        }
    }

    /// 当前样式（颜色 + 连续线宽；：线型；：渐变）。
    /// 渐变的**推进不在这里**：只在草稿真的提交成对象时推进（见 `commit_draft`），
    /// 否则「点一下只选中对象」也会白吐一套（的退化丢弃）。
    pub(super) fn current_style(&self) -> Style {
        let style = Style::new(self.current_color(), self.line_width)
            .with_opacity(self.opacity)
            .with_line(self.line_style)
            .with_arrow(self.arrow_style)
            .with_glow_opacity(self.glow_opacity);
        if self.color_index >= crate::editor::GRADIENT_SWATCH {
            style.with_gradient(self.gradient)
        } else {
            style
        }
    }

    /// 按下键对应的标注工具（工具切换键配置）。
    pub(super) fn tool_by_key(&self, vk: u32) -> Option<crate::editor::Tool> {
        let k = &self.tool_keys;
        if vk == k.rect {
            Some(crate::editor::Tool::Rect)
        } else if vk == k.arrow {
            Some(crate::editor::Tool::Arrow)
        } else if vk == k.text {
            Some(crate::editor::Tool::Text)
        } else if vk == k.blur {
            Some(crate::editor::Tool::Blur)
        } else if vk == k.highlight {
            Some(crate::editor::Tool::Highlight)
        } else if vk == k.glow {
            Some(crate::editor::Tool::Glow)
        } else if vk == k.number {
            Some(crate::editor::Tool::Number)
        } else if vk == k.line {
            Some(crate::editor::Tool::Line)
        } else if vk == k.ellipse {
            Some(crate::editor::Tool::Ellipse)
        } else if vk == k.freehand {
            Some(crate::editor::Tool::Freehand)
        } else if k.loupe != crate::settings::UNBOUND && vk == k.loupe {
            Some(crate::editor::Tool::Loupe)
        } else {
            None
        }
    }

    /// 鼠标键 / 仅在松键才发现的功能键（#67）：落到长截图键或工具切换键时执行。
    /// 覆盖层的 PrtScn（只有 WM_KEYUP）与中键/侧键（只有鼠标消息）共用。
    pub(super) fn on_aux_key(&mut self, vk: u32) {
        // 贴图编辑模式：输出组（贴图 / 长截图）不适用；长截图独立标注开放贴图，工具切换仍生效
        let outputs = !self.locked_selection;
        let export_outputs = self.can_export_outputs();
        if export_outputs
            && super::quicksave::combo_match(
                self.pin_key,
                self.pin_modifiers,
                vk,
                super::wndproc::ctrl_down(),
                super::wndproc::shift_down(),
                super::wndproc::alt_down(),
                super::wndproc::win_down(),
            )
        {
            self.on_pin(); // 贴选区
        } else if outputs && vk == self.longshot_key {
            self.on_longshot();
        } else if outputs && vk == self.fullscreen_key {
            // F 全屏（鼠标键 / PrtScn 绑上去时也走这里）
            self.on_select_fullscreen();
        } else if outputs && vk == self.last_area_key {
            self.on_select_last_area();
        } else if let Some(m) = self.mode_by_key(vk) {
            self.switch_mode(m);
        }
    }

    /// 切换交互模式（工具栏动作统一入口，使其重绘）。
    pub(super) fn switch_mode(&mut self, m: crate::editor::Mode) {
        let action = match m {
            crate::editor::Mode::Move => toolbar::Action::Move,
            crate::editor::Mode::Draw(t) => toolbar::Action::Tool(t),
            crate::editor::Mode::Erase => toolbar::Action::Eraser,
        };
        self.apply_action(action);
    }

    /// 按下键对应的交互模式（移动键 / 工具切换键）。
    /// 移动键优先匹配：它是「回到指针」，不应被工具键抢走。
    pub(super) fn mode_by_key(&self, vk: u32) -> Option<crate::editor::Mode> {
        if vk == self.tool_keys.move_key {
            return Some(crate::editor::Mode::Move);
        }
        self.tool_by_key(vk).map(crate::editor::Mode::Draw)
    }

    /// 当前工具或选中对象是否允许调节线宽与颜色（聚光灯下置灰，保持第二行宽度稳定不跳动）。
    pub(in crate::overlay) fn stroke_and_color_enabled(&self) -> bool {
        if let Some(obj) = self.selected_object() {
            return !matches!(obj.kind, crate::editor::Kind::Glow { .. });
        }
        self.mode.tool() != Some(crate::editor::Tool::Glow)
    }

    pub(super) fn bar_state(&self) -> toolbar::State {
        let (font_family, font_size, bold, italic) = self.font_state();
        let (text_card_bg, text_outlined) = self.text_card_and_outline_state();
        let (blur_mode, blur_radius) = self.blur_state();
        let (auto_mosaic_busy, auto_mosaic_feedback) = self.auto_mosaic_state();
        let tool = self.mode.tool();
        let sc_enabled = self.stroke_and_color_enabled();
        toolbar::State {
            tool,
            last_shape: self.last_shape,
            last_pen: self.last_pen,
            last_arrow_line: self.last_arrow_line,
            color: self.color_index,
            colors: self.colors,
            gradient: self.gradient,
            gradient_enabled: gradient_enabled_for(tool, self.selected_object()),
            stroke_enabled: sc_enabled,
            color_enabled: sc_enabled,
            size_kind: self.active_size_pill_kind(),
            line_width: self.effective_line_width(),
            highlight_width: self.effective_highlight_width(),
            loupe_zoom: self.effective_loupe_zoom(),
            number_font_size: self.effective_number_font_size(),
            next_serial: self.effective_next_serial(),
            filled: self.filled,
            fill_enabled: fill_enabled_for(tool, self.selected_object()),
            line_style: self.line_style,
            line_shape: self.effective_line_shape(),
            arrow_style: self.effective_arrow_style(),
            glow_opacity: self.glow_opacity,
            erasing: self.mode.is_erase(),
            line_enabled: line_enabled_for(tool, self.selected_object(), self.filled),
            line_open: self.line_menu_open(),
            can_undo: self.doc.can_undo(),
            can_redo: self.doc.can_redo(),
            font_family,
            bold,
            italic,
            text_card_bg,
            text_outlined,
            watermark_on: self.has_watermark(),
            font_size,
            font_open: self.font_list_open(),
            hover: self.tip.hover_button(),
            badge_mark: self.badge_mark,
            badge_style: self.effective_badge_style(),
            serial_format: self.effective_serial_format(),
            badge_open: self.badge_menu_open(),
            open_tool_group: self.open_tool_group(),
            more_open: self.more_menu_open(),
            size_pop_open: self.size_pop_open(),
            num_style_open: self.num_style_open(),
            num_format_open: self.num_format_open(),
            ocr_engine: crate::translate::cloud_ocr_engine(),
            ocr_direct_cloud: crate::ocr::select::should_direct_cloud_ocr_now(),
            ocr_menu_open: self.ocr_menu_open(),
            blur_mode,
            blur_brush: self.blur_brush,
            blur_radius,
            blur_solid_auto_bg: self.blur_solid_auto_bg_state(),
            auto_mosaic_active: self.smart_mask.as_ref().map(|s| s.mode),
            auto_mosaic_busy,
            auto_mosaic_feedback,
        }
    }

    fn effective_line_shape(&self) -> crate::editor::LineShape {
        if let Some(obj) = self.selected_object() {
            match obj.kind {
                crate::editor::Kind::Line { wavy: true, .. } => return crate::editor::LineShape::Wavy,
                crate::editor::Kind::Line { wavy: false, .. } => return crate::editor::LineShape::Straight,
                crate::editor::Kind::Polyline { .. } => return crate::editor::LineShape::Polyline,
                _ => {}
            }
        }
        self.line_shape
    }

    pub(in crate::overlay) fn effective_badge_style(&self) -> crate::editor::BadgeStyle {
        if let Some(crate::editor::Kind::Number { style, .. }) = self.selected_object().map(|o| &o.kind) {
            return *style;
        }
        self.badge_style
    }

    pub(in crate::overlay) fn effective_serial_format(&self) -> crate::editor::SerialFormat {
        if let Some(crate::editor::Kind::Number { format, .. }) = self.selected_object().map(|o| &o.kind) {
            return *format;
        }
        self.serial_format
    }

    pub(in crate::overlay) fn effective_highlight_width(&self) -> f32 {
        if let Some(crate::editor::Kind::HighlightBrush { width, .. }) = self.selected_object().map(|o| &o.kind) {
            return *width;
        }
        self.highlight_width
    }

    pub(in crate::overlay) fn effective_loupe_zoom(&self) -> f32 {
        if let Some(crate::editor::Kind::Loupe { zoom, .. }) = self.selected_object().map(|o| &o.kind) {
            return *zoom;
        }
        self.loupe_zoom
    }

    pub(in crate::overlay) fn effective_number_font_size(&self) -> f32 {
        if let Some(crate::editor::Kind::Number { font_size, .. }) = self.selected_object().map(|o| &o.kind) {
            return *font_size;
        }
        self.number_font_size
    }

    pub(in crate::overlay) fn effective_next_serial(&self) -> u32 {
        if let Some(crate::editor::Kind::Number {
            mark: crate::editor::Badge::Num(n),
            ..
        }) = self.selected_object().map(|o| &o.kind)
        {
            return *n;
        }
        self.next_number_override
            .unwrap_or_else(|| crate::editor::next_number(self.doc.objects()))
    }

    /// 记住各第一行折叠分组最近使用的工具，供再次点击分组按钮沿用。
    pub(in crate::overlay) fn remember_group_tool(&mut self, t: crate::editor::Tool) {
        match t {
            crate::editor::Tool::Rect | crate::editor::Tool::Ellipse | crate::editor::Tool::Glow => {
                self.last_shape = t;
            }
            crate::editor::Tool::Freehand | crate::editor::Tool::Highlight => {
                self.last_pen = t;
            }
            crate::editor::Tool::Arrow | crate::editor::Tool::Line | crate::editor::Tool::Loupe => {
                self.last_arrow_line = t;
            }
            _ => {}
        }
    }

    fn remembered_tool_for_group(&self, group: toolbar::ToolGroup) -> crate::editor::Tool {
        use crate::editor::Tool;
        use crate::settings::ToolbarSlot;
        let pick = |preferred: Tool, members: &[Tool]| {
            if self.visibility.visible(ToolbarSlot::Tool(preferred)) {
                preferred
            } else {
                members
                    .iter()
                    .copied()
                    .find(|&t| self.visibility.visible(ToolbarSlot::Tool(t)))
                    .unwrap_or(preferred)
            }
        };
        match group {
            toolbar::ToolGroup::Shapes => pick(self.last_shape, &[Tool::Rect, Tool::Ellipse, Tool::Glow]),
            toolbar::ToolGroup::Pen => pick(self.last_pen, &[Tool::Freehand, Tool::Highlight]),
            toolbar::ToolGroup::ArrowLine => pick(self.last_arrow_line, &[Tool::Arrow, Tool::Line, Tool::Loupe]),
            toolbar::ToolGroup::Text => Tool::Text,
            toolbar::ToolGroup::Blur => Tool::Blur,
        }
    }

    /// 快捷键 `Shift+B` 循环切换序号徽标外观样式。
    pub(super) fn cycle_badge_style(&mut self) {
        let next = self.effective_badge_style().next();
        self.apply_action(toolbar::Action::BadgeStyle(next));
        self.show_notice_toast(&format!("序号样式：{}", next.label()));
    }

    fn apply_badge_style_to_selected(&mut self, next: crate::editor::BadgeStyle) {
        let Some(i) = self.selected else { return };
        if !matches!(
            self.doc.objects().get(i).map(|o| &o.kind),
            Some(crate::editor::Kind::Number { .. })
        ) {
            return;
        }
        let before = self.selected_clip();
        self.doc.begin();
        let changed = match &mut self.doc.objects_mut()[i].kind {
            crate::editor::Kind::Number { style, .. } if *style != next => {
                *style = next;
                true
            }
            _ => false,
        };
        self.doc.commit(changed);
        if changed && let Some(d) = super::geometry::union_rect(before, self.selected_clip()) {
            self.repaint(super::geometry::expand_rect(d, 8));
        }
    }

    fn apply_serial_format_to_selected(&mut self, next: crate::editor::SerialFormat) {
        let Some(i) = self.selected else { return };
        if !matches!(
            self.doc.objects().get(i).map(|o| &o.kind),
            Some(crate::editor::Kind::Number { .. })
        ) {
            return;
        }
        let before = self.selected_clip();
        self.doc.begin();
        let changed = match &mut self.doc.objects_mut()[i].kind {
            crate::editor::Kind::Number { format, .. } if *format != next => {
                *format = next;
                true
            }
            _ => false,
        };
        if changed {
            crate::render::text::remeasure(&mut self.doc.objects_mut()[i].kind);
        }
        self.doc.commit(changed);
        if changed && let Some(d) = super::geometry::union_rect(before, self.selected_clip()) {
            self.repaint(super::geometry::expand_rect(d, 8));
        }
    }

    fn apply_line_shape_to_selected(&mut self, shape: crate::editor::LineShape) {
        let Some(i) = self.selected else { return };
        let want_wavy = match shape {
            crate::editor::LineShape::Straight => false,
            crate::editor::LineShape::Wavy => true,
            crate::editor::LineShape::Polyline => return,
        };
        let before = self.selected_clip();
        self.doc.begin();
        let changed = match &mut self.doc.objects_mut()[i].kind {
            crate::editor::Kind::Line { wavy, .. } if *wavy != want_wavy => {
                *wavy = want_wavy;
                true
            }
            _ => false,
        };
        self.doc.commit(changed);
        if changed && let Some(d) = super::geometry::union_rect(before, self.selected_clip()) {
            self.repaint(super::geometry::expand_rect(d, 12));
        }
    }

    /// 工具栏展示的当前箭头样式：选中箭头对象时取对象样式，否则取新建默认值。
    fn effective_arrow_style(&self) -> crate::editor::ArrowStyle {
        if let Some(obj) = self.selected_object()
            && matches!(obj.kind, crate::editor::Kind::Arrow { .. })
        {
            return obj.style.arrow;
        }
        self.arrow_style
    }

    /// 调节聚光灯背景暗化透明度（步进百分比，同步更新已有聚光对象并跨截图记忆）。
    pub(super) fn adjust_glow_opacity(&mut self, delta_pct: i32) {
        let next = crate::editor::clamp_glow_opacity(self.glow_opacity as i32 + delta_pct);
        let has_glow = self
            .doc
            .objects()
            .iter()
            .any(|o| matches!(o.kind, crate::editor::Kind::Glow { .. }));
        if next == self.glow_opacity
            && (!has_glow
                || self
                    .doc
                    .objects()
                    .iter()
                    .all(|o| !matches!(o.kind, crate::editor::Kind::Glow { .. }) || o.style.glow_opacity == next))
        {
            return;
        }
        self.glow_opacity = next;
        crate::editor::glow_opacity_store(next);
        if has_glow {
            self.doc.begin();
            let mut changed = false;
            for o in self.doc.objects_mut() {
                if matches!(o.kind, crate::editor::Kind::Glow { .. }) && o.style.glow_opacity != next {
                    o.style.glow_opacity = next;
                    changed = true;
                }
            }
            self.doc.commit(changed);
            if let Some(sel) = self.selection {
                self.repaint(sel);
            }
        }
        self.repaint_toolbar_chrome();
    }

    /// 工具栏展示的当前线宽：选中描边对象时取对象线宽，否则取新建默认值。
    pub(in crate::overlay) fn effective_line_width(&self) -> f32 {
        if let Some(obj) = self.selected_object()
            && has_stroke(&obj.kind)
        {
            return obj.style.width;
        }
        self.line_width
    }

    /// 执行工具栏动作。
    /// **这里不得查「工具栏可见性」**：隐藏只是不绘制，能力必须照旧；
    /// 隐藏的工具仍可由工具切换键切过来，隐藏的按钮对应的快捷键也照旧生效。
    /// （可见性只有 `overlay::toolbar::layout` 与设置面板两个消费方）
    pub(super) fn apply_action(&mut self, action: toolbar::Action) {
        // 任何工具栏动作都收起取色面板、下拉与浮层；
        // 双击色块时第一击走这里（选用该色），第二击经 WM_LBUTTONDBLCLK 再展开面板。
        // 各类下拉与滑条触发按钮自己走 toggle，不能被这里先关掉。
        self.clear_auto_mosaic_feedback();
        self.close_color_panel();
        if action != toolbar::Action::LineMenu {
            self.close_line_menu();
        }
        if action != toolbar::Action::BadgeMenu {
            self.close_badge_menu();
        }
        if !matches!(
            action,
            toolbar::Action::SizePill
                | toolbar::Action::FontSize
                | toolbar::Action::GlowOpacity
                | toolbar::Action::ToolGroupMenu(_)
                | toolbar::Action::MoreMenu
                | toolbar::Action::OcrMenu
                | toolbar::Action::NumberStyleMenu
                | toolbar::Action::NumberFormatMenu
        ) {
            self.close_all_toolbar_popovers();
        }
        if self.polyline_drawing
            && !matches!(
                action,
                toolbar::Action::Color(_)
                    | toolbar::Action::PresetColor(_)
                    | toolbar::Action::SizePill
                    | toolbar::Action::LineStyle(_)
                    | toolbar::Action::LineMenu
            )
        {
            self.finish_polyline();
        }
        match action {
            toolbar::Action::ToolGroup(group) => {
                let cur_group = self.mode.tool().and_then(toolbar::group_for_tool);
                if cur_group == Some(group) && !self.locked_selection {
                    self.mode = crate::editor::Mode::Move;
                } else if cur_group != Some(group) {
                    let target = self.remembered_tool_for_group(group);
                    self.mode = crate::editor::Mode::Draw(target);
                    self.remember_group_tool(target);
                    if self.color_index >= crate::editor::GRADIENT_SWATCH {
                        self.advance_gradient();
                    }
                }
            }
            toolbar::Action::ToolGroupMenu(group) => return self.toggle_tool_menu(group),
            toolbar::Action::MoreMenu => return self.toggle_more_menu(),
            toolbar::Action::Tool(t) => {
                // PixPin 习惯：再次点击已激活的工具切回移动态（同时收起上下文第二行）
                if self.mode == crate::editor::Mode::Draw(t) && !self.locked_selection {
                    self.mode = crate::editor::Mode::Move;
                } else {
                    self.mode = crate::editor::Mode::Draw(t);
                    self.remember_group_tool(t);
                    // 换工具也换一套：用户口径「换成箭头时就应该改变颜色」
                    if self.color_index >= crate::editor::GRADIENT_SWATCH {
                        self.advance_gradient();
                    }
                }
            }
            // 回到指针（移动选区）态；贴图编辑模式选区锁定，指针模式无意义，忽略
            toolbar::Action::Move if self.locked_selection => {}
            toolbar::Action::Move => self.mode = crate::editor::Mode::Move,
            toolbar::Action::Eraser => {
                if self.mode.is_erase() {
                    self.mode = if self.locked_selection {
                        crate::editor::Mode::Draw(self.last_shape)
                    } else {
                        crate::editor::Mode::Move
                    };
                } else {
                    self.set_selected(None);
                    self.mode = crate::editor::Mode::Erase;
                }
            }
            toolbar::Action::ArrowStyle(style) => {
                self.arrow_style = style;
                crate::editor::arrow_style_store(style);
                self.style_selected();
            }
            toolbar::Action::GlowDimLess => {
                self.adjust_glow_opacity(-crate::editor::GLOW_OPACITY_BTN_STEP);
                return;
            }
            toolbar::Action::GlowDimMore => {
                self.adjust_glow_opacity(crate::editor::GLOW_OPACITY_BTN_STEP);
                return;
            }
            toolbar::Action::GlowOpacity => {
                return self.toggle_size_popover(toolbar::sizepop::SizeKind::GlowOpacity, toolbar::Action::GlowOpacity);
            }
            toolbar::Action::SizePill => {
                if !self.stroke_and_color_enabled() {
                    return;
                }
                let kind = self.active_size_pill_kind();
                return self.toggle_size_popover(kind, toolbar::Action::SizePill);
            }
            toolbar::Action::NumberStyleMenu => return self.toggle_num_style_pop(),
            toolbar::Action::NumberFormatMenu => return self.toggle_num_format_menu(),
            toolbar::Action::NumberDec => {
                self.adjust_serial_number(-1);
                return;
            }
            toolbar::Action::NumberInc => {
                self.adjust_serial_number(1);
                return;
            }
            toolbar::Action::PresetColor(i) => {
                if !self.stroke_and_color_enabled() {
                    return;
                }
                if let Some(&c) = crate::editor::palette::PRESET_COLORS.get(i) {
                    let slot = if self.color_index < crate::editor::SOLID_COUNT {
                        self.color_index
                    } else {
                        0
                    };
                    self.colors[slot] = c;
                    self.color_index = slot;
                    crate::editor::colors_store(self.colors);
                    crate::editor::color_index_store(slot);
                    self.style_selected();
                    self.on_blur_solid_color_picked(c);
                    if self.text_edit.is_some() {
                        self.repaint_text_edit();
                    }
                }
            }
            toolbar::Action::Color(i) => {
                if !self.stroke_and_color_enabled() {
                    return;
                }
                // 渐变色块置灰时点了不生效（文本 / 荧光笔 / 效果类不支持渐变），
                // 不能把 `color_index` 悄悄改成渐变而对象毫无变化
                if i >= crate::editor::GRADIENT_SWATCH
                    && !gradient_enabled_for(self.mode.tool(), self.selected_object())
                {
                    return;
                }
                self.color_index = i;
                // 记住选中的色块（含渐变），下次截图沿用
                crate::editor::color_index_store(i);
                // 颜色（或渐变）同时作用于选中的对象
                self.style_selected();
                if i < crate::editor::GRADIENT_SWATCH {
                    self.on_blur_solid_color_picked(self.colors[i]);
                }
                if self.text_edit.is_some() {
                    self.repaint_text_edit();
                }
            }
            toolbar::Action::ToggleFill => {
                // 填充仅对矩形 / 椭圆有意义：文本、序号、直线、手绘无背景，忽略
                if fill_enabled_for(self.mode.tool(), self.selected_object()) {
                    self.filled = !self.filled;
                    self.style_selected();
                }
            }
            // 线型格子只是展开 / 收起下拉，取值在 `LineStyle` 分支（由下拉点击分发）
            toolbar::Action::LineMenu => return self.toggle_line_menu(),
            // 序号格子右下角三角只展开 / 收起形态下拉，取值在 `BadgeMark` 分支
            toolbar::Action::BadgeMenu => return self.toggle_badge_menu(),
            toolbar::Action::BadgeMark(mark) => {
                self.badge_mark = mark;
                // 跨截图记忆：主线程在 WM_OVERLAY_DONE 写回配置
                crate::editor::badge_store(mark);
                // 选完形态就切到序号工具：不切的话用户点画布会发现画出来的还是上一个工具
                // （线型不必切，它对多个工具都生效，徽标形态只对序号有意义）
                self.mode = crate::editor::Mode::Draw(crate::editor::Tool::Number);
                // 有选中徽标时直接改它（与颜色 / 线型 / 渐变同一套语义），
                // 没选中就只影响下一次绘制；工具栏统一刷新在 `apply_action` 末尾
                let _ = self.apply_mark_to_selected(mark);
            }
            toolbar::Action::BadgeStyle(style) => {
                self.badge_style = style;
                self.mode = crate::editor::Mode::Draw(crate::editor::Tool::Number);
                self.apply_badge_style_to_selected(style);
            }
            toolbar::Action::SerialFormat(fmt) => {
                self.serial_format = fmt;
                self.badge_mark = crate::editor::BadgeMark::Num;
                self.mode = crate::editor::Mode::Draw(crate::editor::Tool::Number);
                let _ = self.apply_mark_to_selected(crate::editor::BadgeMark::Num);
                self.apply_serial_format_to_selected(fmt);
            }
            toolbar::Action::LineShape(shape) => {
                self.line_shape = shape;
                self.apply_line_shape_to_selected(shape);
            }
            toolbar::Action::LineStyle(style) => {
                // 只有存在可见描边时才有意义（填充矩形 / 文本 / 效果类对象置灰，见 `line_enabled_for`）
                if line_enabled_for(self.mode.tool(), self.selected_object(), self.filled) {
                    self.line_style = style;
                    // 跨截图记忆：主线程在 WM_OVERLAY_DONE 写回配置
                    crate::editor::line_store(style);
                    self.style_selected();
                }
            }
            // 无删除/层级按钮（用户取舍：删除仅能靠 Ctrl+Z 撤销）
            toolbar::Action::Undo => return self.on_undo(),
            toolbar::Action::Redo => return self.on_redo(),
            // 识字主按钮 (本地离线 / 云端直通) 与右侧引擎切换下拉
            toolbar::Action::Ocr => return self.on_ocr(),
            toolbar::Action::OcrMenu => return self.toggle_ocr_menu(),
            // 贴图按钮 → 选区贴图后覆盖层自行关闭（不复绘）
            toolbar::Action::Pin => return self.on_pin(),
            // 长截图按钮 → 选区作为视口进入拼接（不复绘）
            toolbar::Action::Longshot => return self.on_longshot(),
            // 本地原生录屏 → 选区直接进入录屏控制条
            toolbar::Action::Record => return self.on_record(),
            // 复制按钮 → 复制到剪贴板并关闭覆盖层（不复绘）
            toolbar::Action::Copy => return self.on_copy(),
            // 保存按钮 → 弹另存为对话框并关闭覆盖层（不复绘）
            toolbar::Action::Save => return self.on_save(),
            // 关闭 / 取消按钮（Esc 同效）
            toolbar::Action::Close => return self.on_cancel(super::cancel_hint::KEY_ESCAPE),
            // 文本第二行（字体族 / 粗斜体 / 字号 / 底框 / 描边 / 水印）见 `font`
            toolbar::Action::FontPick
            | toolbar::Action::ToggleBold
            | toolbar::Action::ToggleItalic
            | toolbar::Action::ToggleTextCard
            | toolbar::Action::ToggleTextOutline
            | toolbar::Action::ToggleWatermark
            | toolbar::Action::FontSmaller
            | toolbar::Action::FontLarger
            | toolbar::Action::FontSize => return self.on_font_action(action),
            // 扩展：7 种模糊 / 纹理马赛克 / 纯色（含自动底色） / 智能擦除第二行（含滑条与离线智能打码）
            toolbar::Action::BlurGaussian
            | toolbar::Action::BlurMosaic
            | toolbar::Action::BlurDiamond
            | toolbar::Action::BlurHexagon
            | toolbar::Action::BlurFrosted
            | toolbar::Action::BlurSolid
            | toolbar::Action::BlurInpaint
            | toolbar::Action::BlurRect
            | toolbar::Action::BlurBrush
            | toolbar::Action::BlurSlider
            | toolbar::Action::BlurSolidAutoBg
            | toolbar::Action::BlurSize
            | toolbar::Action::AutoMosaicPrivacy
            | toolbar::Action::AutoMosaicAvatar
            | toolbar::Action::AutoMosaicAll => return self.on_blur_action(action),
        }
        // 工具栏自身外观或第二行显隐可能变化
        self.refresh_toolbar();
        self.repaint_toolbar_chrome();
    }

    /// 撤销（Ctrl+Z）。
    pub(super) fn on_undo(&mut self) {
        if self.doc.undo() {
            self.selected = None; // 索引已变，控制柄不再对应
            self.invalidate_smart_mask_session();
            self.refresh_toolbar(); // 选中文本对象消失时第二行随之收起
            self.repaint_after_history();
        }
    }

    /// 重做（Ctrl+Y / Ctrl+Shift+Z）。
    pub(super) fn on_redo(&mut self) {
        if self.doc.redo() {
            self.selected = None;
            self.invalidate_smart_mask_session();
            self.refresh_toolbar();
            self.repaint_after_history();
        }
    }

    /// 撤销/重做后重绘：被撤销的对象可能位于选区之外，而另一份历史快照里的
    /// 对象包围盒不可得，故整屏重绘（仅按键/按钮触发，不在拖拽路径上）。
    fn repaint_after_history(&mut self) {
        let (vw, vh) = (self.display.width() as i32, self.display.height() as i32);
        self.repaint(SelRect {
            x: 0,
            y: 0,
            w: vw,
            h: vh,
        });
    }

    /// 取消截图：`Esc` 与右键共用。分层回退，
    /// 只有会丢失已完成的标注时才二次确认，避免一次误触清空全部工作。
    /// 二次确认是**同一键连按两次**（非模态提示，见 `cancel_hint`），不再弹系统确认框；
    /// 设置里关掉「连按两次退出」后，有标注也直接退出。
    pub(super) fn on_cancel(&mut self, key: u32) {
        // 快速保存在途：编码在后台线程里跑，这时关掉覆盖层只会让
        // 文件照旧落盘、回包没人接——「我取消了，但文件还是出现了」。直接不响应，
        // 几十毫秒后就出结果（成功 → 提示或直接收尾；失败 → 错误框）。
        if self.quick.pending.is_some() {
            return;
        }
        match cancel_step(
            self.color_panel_open(),
            self.line_menu_open(),
            self.badge_menu_open(),
            self.font_list_open(),
            self.toolbar_popover_open(),
            self.is_editing_text(),
            self.confirm_cancel && (!self.doc.is_empty() || !self.series.pieces.is_empty()),
        ) {
            CancelStep::ColorPanel => self.close_color_panel(),
            CancelStep::LineMenu => self.close_line_menu(),
            CancelStep::BadgeMenu => self.close_badge_menu(),
            CancelStep::FontPanel => self.close_font_list(),
            CancelStep::ToolbarPopover => self.close_all_toolbar_popovers(),
            // 文本 / 序号输入中右键 = 完成本次输入（保留文字），而非丢弃；
            // Esc 取消输入走 `on_text_key`（键盘路径），不经过这里。
            CancelStep::CommitText => self.commit_text(),
            // 有未保存标注：第一次弹出「再按一次」提示，同键在时间窗内再按才退出
            CancelStep::Confirm => {
                if self.arm_cancel(key) {
                    self.exit_cancel();
                }
            }
            CancelStep::Exit => self.exit_cancel(),
        }
    }

    /// 直接取消：置标志并投递关闭消息，由消息循环退出覆盖层。
    fn exit_cancel(&mut self) {
        self.cancelled = true;
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }

    /// 结束覆盖层：取消标志已由调用方设置，这里只投递关闭消息。
    pub(super) fn close(&self) {
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

/// 取消截图的分层步骤与决策见 `cancel`。
#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::{Kind, Object};

    /// 渐变可用性：移动态无选中时**仍可用**（只是设定下次绘制的样式），
    /// 只有当前工具 / 选中对象本身不支持时才灰。
    #[test]
    fn gradient_available_in_move_mode() {
        use crate::editor::{Point, Tool};
        let text = obj(Kind::Text {
            pos: Point::new(0.0, 0.0),
            text: "a".into(),
            size: (8.0, 8.0),
            font_size: 16.0,
            font_family: "x".into(),
            bold: false,
            italic: false,
            card_bg: false,
            outlined: true,
        });
        assert!(gradient_enabled_for(None, None), "移动态无选中时渐变色块应彩色可用");
        assert!(gradient_enabled_for(Some(Tool::Rect), None));
        assert!(!gradient_enabled_for(Some(Tool::Text), None), "文本不支持渐变");
        assert!(!gradient_enabled_for(None, Some(&text)));
    }

    /// 线型可用性：有可见描边才能切换——填充矩形 / 椭圆、文本、效果类都不行。
    #[test]
    fn line_enabled_needs_visible_stroke() {
        use crate::editor::{Point, Tool};
        let mk = |filled: bool| {
            obj(Kind::Rect {
                a: Point::new(0.0, 0.0),
                b: Point::new(10.0, 10.0),
                radius: 0.0,
                filled,
            })
        };
        let text = obj(Kind::Text {
            pos: Point::new(0.0, 0.0),
            text: "a".into(),
            size: (8.0, 8.0),
            font_size: 16.0,
            font_family: "x".into(),
            bold: false,
            italic: false,
            card_bg: false,
            outlined: true,
        });
        let arrow = obj(Kind::arrow(Point::new(0.0, 0.0), Point::new(10.0, 10.0)));

        // 工具本身会画出描边
        for t in [
            Tool::Rect,
            Tool::Arrow,
            Tool::Line,
            Tool::Ellipse,
            Tool::Freehand,
            Tool::Number,
        ] {
            assert!(line_enabled_for(Some(t), None, false), "{t:?} 应有描边");
        }
        // 无描边工具：置灰
        for t in [Tool::Text, Tool::Highlight, Tool::Blur, Tool::Glow, Tool::Loupe] {
            assert!(!line_enabled_for(Some(t), None, false), "{t:?} 无描边");
        }
        // 填充的矩形 / 椭圆不描边，工具开着填充时线型无处可见
        assert!(!line_enabled_for(Some(Tool::Rect), None, true));
        assert!(!line_enabled_for(Some(Tool::Ellipse), None, true));
        assert!(!line_enabled_for(None, None, false), "移动态无选中对象时置灰");
        // 选中对象自己有没有描边（与当前工具无关）
        assert!(line_enabled_for(Some(Tool::Arrow), Some(&mk(false)), false));
        assert!(
            !line_enabled_for(Some(Tool::Arrow), Some(&mk(true)), false),
            "填充矩形无描边"
        );
        assert!(!line_enabled_for(None, Some(&text), false));
        assert!(line_enabled_for(None, Some(&arrow), false));
    }

    fn obj(kind: Kind) -> Object {
        Object {
            kind,
            style: Style::new([255, 0, 0, 255], 4.0),
        }
    }

    /// 填充开关可用性：当前工具或选中对象任一是矩形 / 椭圆即可用。
    /// 重点守住「工具是箭头、但选中的是矩形」——这里曾经只能看工具，导致按钮置灰、
    /// 选中的矩形改不了填充。
    #[test]
    fn fill_enabled_for_tool_or_selection() {
        use crate::editor::{Point, Tool};
        let rect = obj(Kind::Rect {
            a: Point::new(0.0, 0.0),
            b: Point::new(10.0, 10.0),
            radius: 0.0,
            filled: false,
        });
        let ellipse = obj(Kind::Ellipse {
            a: Point::new(0.0, 0.0),
            b: Point::new(10.0, 10.0),
            filled: false,
        });
        let text = obj(Kind::Text {
            pos: Point::new(0.0, 0.0),
            text: "a".into(),
            size: (8.0, 8.0),
            font_size: 16.0,
            font_family: "x".into(),
            bold: false,
            italic: false,
            card_bg: false,
            outlined: true,
        });

        // 工具本身可填充
        assert!(fill_enabled_for(Some(Tool::Rect), None));
        assert!(fill_enabled_for(Some(Tool::Ellipse), None));
        // 无填充概念的工具（未选中任何对象）
        for t in [
            Tool::Arrow,
            Tool::Text,
            Tool::Highlight,
            Tool::Number,
            Tool::Line,
            Tool::Freehand,
        ] {
            assert!(!fill_enabled_for(Some(t), None), "{t:?} 无填充概念");
        }
        // 移动态没有待用工具：空白处一律不可用
        assert!(!fill_enabled_for(None, None), "移动态下无选中对象时填充应置灰");
        // 工具不是矩形 / 椭圆，但选中了可填充对象：仍应可用（否则选中的对象没法改填充）
        assert!(fill_enabled_for(Some(Tool::Arrow), Some(&rect)), "选中矩形时填充应可用");
        assert!(
            fill_enabled_for(Some(Tool::Line), Some(&ellipse)),
            "选中椭圆时填充应可用"
        );
        assert!(fill_enabled_for(Some(Tool::Highlight), Some(&rect)));
        assert!(fill_enabled_for(None, Some(&ellipse)), "移动态下选中的椭圆仍应能改填充");
        // 选中对象不可填充时仍返回不可用
        assert!(!fill_enabled_for(Some(Tool::Arrow), Some(&text)));
    }
}
