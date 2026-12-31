// SPDX-License-Identifier: GPL-3.0-only
//! 字体设置：字体族 / 粗体 / 斜体 / 字号的目标与默认值管理。
//! 作用目标优先级：正在输入的文本 > 选中的文本对象 > 新建文本的默认值
//! （前两者即时生效并进撤销栈，默认值供下一次放置文本沿用）。
//! 工具栏与字体面板的显隐、脏区合并与面板交互见 `panel`。

mod panel;

use std::sync::Arc;

use super::geometry::{SelRect, expand_rect, union_rect};
use super::toolbar;
use crate::editor::{self, Kind};

/// 字号每步增量（第二行 − / + 按钮；滚轮仍为 1px 连续调节）。
pub(super) const SIZE_STEP: f32 = 2.0;

/// 一次字体变更（绝对值，非增量）。
pub(super) enum FontChange {
    Family(Arc<str>),
    Bold(bool),
    Italic(bool),
    Size(f32),
}

/// 把变更写入一组字体字段；返回是否真的改变。
fn apply_fields(
    change: &FontChange,
    family: &mut Arc<str>,
    size: &mut f32,
    bold: &mut bool,
    italic: &mut bool,
) -> bool {
    match change {
        FontChange::Family(new) => {
            if family.as_ref() == new.as_ref() {
                return false;
            }
            *family = new.clone();
            true
        }
        FontChange::Bold(v) => std::mem::replace(bold, *v) != *v,
        FontChange::Italic(v) => std::mem::replace(italic, *v) != *v,
        FontChange::Size(v) => {
            let v = v.clamp(editor::FONT_SIZE_RANGE.0, editor::FONT_SIZE_RANGE.1);
            if (*size - v).abs() < 0.01 {
                return false;
            }
            *size = v;
            true
        }
    }
}

/// 工具栏三层柔影对应的脏区外扩像素（覆盖底边 5px 投影与 2px 两侧外溢）。
pub(super) const CHROME_PAD: i32 = 6;

/// 工具栏布局重建判据：第二行类型、形状 / 箭头 / 直线子切换器开关与向上尖角锚点工具。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct BarKey {
    second: toolbar::SecondRow,
    shape_row: bool,
    arrow_row: bool,
    line_row: bool,
    blur_solid: bool,
    anchor: Option<editor::Tool>,
}

fn norm_anchor(
    second: toolbar::SecondRow,
    anchor: Option<editor::Tool>,
    vis: &crate::settings::ToolbarConfig,
) -> Option<editor::Tool> {
    if second == toolbar::SecondRow::None {
        return None;
    }
    let grouped = |tools: &[editor::Tool]| {
        tools
            .iter()
            .filter(|&&t| vis.visible(crate::settings::ToolbarSlot::Tool(t)))
            .count()
            >= 2
    };
    anchor.map(|t| match toolbar::group_for_tool(t) {
        Some(toolbar::ToolGroup::Shapes)
            if grouped(&[editor::Tool::Rect, editor::Tool::Ellipse, editor::Tool::Glow]) =>
        {
            editor::Tool::Rect
        }
        Some(toolbar::ToolGroup::Pen) if grouped(&[editor::Tool::Freehand, editor::Tool::Highlight]) => {
            editor::Tool::Freehand
        }
        Some(toolbar::ToolGroup::ArrowLine)
            if grouped(&[editor::Tool::Arrow, editor::Tool::Line, editor::Tool::Loupe]) =>
        {
            editor::Tool::Arrow
        }
        _ => t,
    })
}

fn bar_stale(cur: Option<BarKey>, want: BarKey) -> bool {
    cur.is_none_or(|k| k != want)
}

impl super::Overlay {
    /// 工具栏与当前唯一弹出浮层（`ActivePopover`）的合并脏区。
    pub(super) fn chrome_rect(&self) -> Option<SelRect> {
        union_rect(
            self.bar.as_ref().map(|b| b.rect),
            self.popover.as_ref().map(|p| p.rect()),
        )
    }

    /// 按当前选区排工具栏，并叠加用户拖出来的偏移。
    pub(super) fn layout_toolbar(&mut self, sel: SelRect) -> Option<toolbar::Toolbar> {
        let (vw, vh) = (self.display.width() as i32, self.display.height() as i32);
        let h_gutter = self.edit_scroll_bottom_gutter();
        let anchor_sel = if h_gutter > 0 {
            SelRect {
                h: sel.h + h_gutter,
                ..sel
            }
        } else {
            sel
        };
        let mut bar = toolbar::layout_ex(anchor_sel, vw, vh, &self.toolbar_shown(), self.ui)?;
        // 窄长图滚动编辑时，让底部工具栏相对编辑窗口居中对齐，避免视觉偏向一侧
        if self.edit_scroll.is_some() && self.bar_offset == (0, 0) {
            let ideal_x = ((vw - bar.rect.w) / 2).max(self.ui.px(4.0));
            let dx = ideal_x - bar.rect.x;
            if dx != 0 {
                let _ = bar.nudge((dx, 0), vw, vh);
            }
        }
        self.bar_offset = bar.nudge(self.bar_offset, vw, vh);
        Some(bar)
    }

    /// 按在工具栏的把手或空白处：开始拖动工具栏。依附工具栏的面板先收起。
    pub(super) fn begin_bar_drag(&mut self, x: i32, y: i32) {
        self.close_color_panel();
        self.close_line_menu();
        self.close_badge_menu();
        self.close_font_list();
        self.close_all_toolbar_popovers();
        self.hide_tip();
        self.bar_drag = Some(((x, y), self.bar_offset));
    }

    /// 拖动工具栏中；返回 true 表示这次鼠标移动已被消费。
    pub(super) fn update_bar_drag(&mut self, x: i32, y: i32) -> bool {
        let Some(((sx, sy), (ox, oy))) = self.bar_drag else {
            return false;
        };
        let Some(sel) = self.selection else {
            self.bar_drag = None;
            return false;
        };
        let old = self.chrome_rect();
        self.bar_offset = (ox + x - sx, oy + y - sy);
        self.bar = self.layout_toolbar(sel);
        if let Some(dirty) = union_rect(old, self.chrome_rect()) {
            let pad = self.popover_dirty_pad();
            self.repaint(expand_rect(dirty, pad));
        }
        true
    }

    pub(super) fn repaint_toolbar_chrome(&mut self) {
        if let Some(rect) = self.chrome_rect() {
            let pad = self.popover_dirty_pad();
            self.repaint(expand_rect(rect, pad));
        }
    }

    /// 文本第二行是否展开：文本工具、选中文本或水印对象、或正在输入文本。
    pub(super) fn text_row_visible(&self) -> bool {
        self.text_edit.is_some()
            || self.mode.tool() == Some(editor::Tool::Text)
            || self
                .selected_object()
                .is_some_and(|o| matches!(o.kind, Kind::Text { .. } | Kind::Watermark { .. }))
    }

    /// 文本底框与描边状态：输入态 > 选中文本对象 > 默认值。
    pub(super) fn text_card_and_outline_state(&self) -> (bool, bool) {
        if let Some(edit) = &self.text_edit {
            return (edit.card_bg, edit.outlined);
        }
        match self.selected_object().map(|o| &o.kind) {
            Some(Kind::Text { card_bg, outlined, .. }) => return (*card_bg, *outlined),
            Some(Kind::Watermark { outlined, .. }) => return (false, *outlined),
            _ => {}
        }
        (self.text_card_bg, self.text_outlined)
    }

    /// 文档中是否存在置顶水印对象。
    pub(super) fn has_watermark(&self) -> bool {
        self.doc
            .objects()
            .iter()
            .any(|o| matches!(o.kind, Kind::Watermark { .. }))
    }

    /// 切换文本底框开关（输入中 / 选中文本对象 / 默认值）。
    fn toggle_text_card(&mut self) {
        let (cur, _) = self.text_card_and_outline_state();
        let next = !cur;
        self.text_card_bg = next;
        if let Some(edit) = self.text_edit.as_mut() {
            edit.card_bg = next;
            self.repaint_text_edit();
            self.repaint_toolbar_chrome();
            return;
        }
        if let Some(i) = self
            .selected
            .filter(|i| matches!(self.doc.objects().get(*i).map(|o| &o.kind), Some(Kind::Text { .. })))
        {
            let before = self.selected_clip();
            self.doc.begin();
            if let Kind::Text { card_bg, .. } = &mut self.doc.objects_mut()[i].kind {
                *card_bg = next;
            }
            self.doc.commit(true);
            if let Some(d) = union_rect(before, self.selected_clip()) {
                self.repaint(expand_rect(d, 10));
            }
        }
        self.repaint_toolbar_chrome();
    }

    /// 切换文本外描边开关（输入中 / 选中文本对象 / 默认值）。
    fn toggle_text_outline(&mut self) {
        let (_, cur) = self.text_card_and_outline_state();
        let next = !cur;
        self.text_outlined = next;
        if let Some(edit) = self.text_edit.as_mut() {
            edit.outlined = next;
            self.repaint_text_edit();
            self.repaint_toolbar_chrome();
            return;
        }
        if let Some(i) = self.selected.filter(|i| {
            matches!(
                self.doc.objects().get(*i).map(|o| &o.kind),
                Some(Kind::Text { .. } | Kind::Watermark { .. })
            )
        }) {
            let is_wm = matches!(self.doc.objects()[i].kind, Kind::Watermark { .. });
            let before = if is_wm { self.selection } else { self.selected_clip() };
            self.doc.begin();
            match &mut self.doc.objects_mut()[i].kind {
                Kind::Text { outlined, .. } | Kind::Watermark { outlined, .. } => *outlined = next,
                _ => {}
            }
            self.doc.commit(true);
            let after = if is_wm { self.selection } else { self.selected_clip() };
            if let Some(d) = union_rect(before, after) {
                self.repaint(expand_rect(d, 10));
            }
        }
        self.repaint_toolbar_chrome();
    }

    /// 切换置顶水印（`Shift+W` / 文本第二行「水印」按钮）：无 → 平铺 → 右下角 → 移除，单步可撤销。
    pub(super) fn toggle_watermark(&mut self) {
        let Some(sel) = self.selection else {
            return;
        };
        let existing = self
            .doc
            .objects()
            .iter()
            .rposition(|o| matches!(o.kind, Kind::Watermark { .. }));
        match existing {
            None => {
                let mut style = self.current_style();
                style.color = [255, 255, 255, 255];
                style.gradient = None;
                self.doc.begin();
                self.doc.push(editor::Object {
                    kind: Kind::Watermark {
                        text: Arc::from("Loupe · $yyyy-MM-dd$"),
                        tiled: true,
                        anchor: crate::render::watermark::WatermarkAnchor::BottomRight,
                        opacity: 0.28,
                        font_size: 24.0,
                        outlined: true,
                    },
                    style,
                });
                self.doc.commit(true);
                self.selected = Some(self.doc.objects().len() - 1);
                self.refresh_toolbar();
                self.repaint(expand_rect(sel, 4));
                self.repaint_toolbar_chrome();
                self.show_notice_toast("水印已开启：平铺（Shift+W 切换位置 / Alt+W 编辑文字）");
            }
            Some(idx) => {
                let is_tiled = matches!(self.doc.objects()[idx].kind, Kind::Watermark { tiled: true, .. });
                if is_tiled {
                    self.doc.begin();
                    if let Kind::Watermark { tiled, anchor, .. } = &mut self.doc.objects_mut()[idx].kind {
                        *tiled = false;
                        *anchor = crate::render::watermark::WatermarkAnchor::BottomRight;
                    }
                    self.doc.commit(true);
                    self.selected = Some(idx);
                    self.refresh_toolbar();
                    self.repaint(expand_rect(sel, 4));
                    self.repaint_toolbar_chrome();
                    self.show_notice_toast("水印：右下角（再按 Shift+W 关闭 / Alt+W 编辑文字）");
                } else {
                    self.doc.begin();
                    self.doc.remove(idx);
                    self.doc.commit(true);
                    if self.selected == Some(idx) {
                        self.selected = None;
                    }
                    self.refresh_toolbar();
                    self.repaint(expand_rect(sel, 4));
                    self.repaint_toolbar_chrome();
                    self.show_notice_toast("水印已关闭");
                }
            }
        }
    }

    /// 快捷键 `Alt+W` 进入水印文字内联编辑（若当前无水印则先放置平铺水印）。
    pub(super) fn begin_edit_watermark(&mut self) {
        let Some(sel) = self.selection else {
            return;
        };
        if !self.has_watermark() {
            self.toggle_watermark();
        }
        let Some(idx) = self
            .doc
            .objects()
            .iter()
            .rposition(|o| matches!(o.kind, Kind::Watermark { .. }))
        else {
            return;
        };
        let (text, font_size, outlined) = match &self.doc.objects()[idx].kind {
            Kind::Watermark {
                text,
                font_size,
                outlined,
                ..
            } => (text.to_string(), *font_size, *outlined),
            _ => return,
        };
        let pos = editor::Point::new(sel.x as f32 + 24.0, sel.y as f32 + (sel.h as f32 * 0.45).max(16.0));
        self.start_watermark_edit(idx, pos, text, font_size, outlined);
    }

    /// 文本第二行实际是否出现（与工具栏显隐开关求交）。
    pub(super) fn text_row_shown(&self) -> bool {
        self.text_row_visible() && self.visibility.visible(crate::settings::ToolbarSlot::TextRow)
    }

    /// 第二行展示的字体状态：输入态 > 选中文本对象 > 默认值。
    pub(super) fn font_state(&self) -> (Arc<str>, f32, bool, bool) {
        if let Some(edit) = &self.text_edit {
            return (edit.font_family.clone(), edit.font_size, edit.bold, edit.italic);
        }
        match self.selected_object().map(|o| &o.kind) {
            Some(Kind::Text {
                font_family,
                font_size,
                bold,
                italic,
                ..
            }) => return (font_family.clone(), *font_size, *bold, *italic),
            Some(Kind::Watermark { font_size, .. }) => {
                return (self.font_family.clone(), *font_size, self.bold, self.italic);
            }
            _ => {}
        }
        (self.font_family.clone(), self.font_size, self.bold, self.italic)
    }

    /// 聚光灯第二行是否展开（与文本 / 模糊互斥）：聚光工具激活或选中聚光对象。
    pub(super) fn glow_row_visible(&self) -> bool {
        if self.text_row_visible() || self.blur_row_visible() {
            return false;
        }
        if let Some(obj) = self.selected_object() {
            return matches!(obj.kind, Kind::Glow { .. });
        }
        self.mode.tool() == Some(editor::Tool::Glow)
    }

    /// 箭头多样式子切换器是否展开：箭头工具激活或选中箭头对象。
    pub(super) fn arrow_row_visible(&self) -> bool {
        if self.text_row_visible() || self.blur_row_visible() || self.glow_row_visible() {
            return false;
        }
        if let Some(obj) = self.selected_object() {
            return matches!(obj.kind, Kind::Arrow { .. });
        }
        self.mode.tool() == Some(editor::Tool::Arrow)
    }

    /// 直线子形态切换器（直线 / 波浪线 / 折线）是否展开。
    pub(super) fn line_row_visible(&self) -> bool {
        if self.text_row_visible() || self.blur_row_visible() || self.glow_row_visible() {
            return false;
        }
        if let Some(obj) = self.selected_object() {
            return matches!(obj.kind, Kind::Line { .. } | Kind::Polyline { .. });
        }
        self.mode.tool() == Some(editor::Tool::Line)
    }

    /// 序号第二行是否展开（与文本 / 模糊 / 聚光互斥）：序号工具激活或选中序号对象。
    pub(super) fn number_row_visible(&self) -> bool {
        if self.text_row_visible() || self.blur_row_visible() || self.glow_row_visible() {
            return false;
        }
        if let Some(obj) = self.selected_object() {
            return matches!(obj.kind, Kind::Number { .. });
        }
        self.mode.tool() == Some(editor::Tool::Number)
    }

    /// 描边样式第二行是否展开：描边 / 形状 / 画笔 / 放大镜工具激活，或选中对应对象。
    pub(super) fn stroke_row_visible(&self) -> bool {
        if self.text_row_visible() || self.blur_row_visible() || self.glow_row_visible() || self.number_row_visible() {
            return false;
        }
        if let Some(obj) = self.selected_object() {
            return !matches!(
                obj.kind,
                Kind::Text { .. }
                    | Kind::Watermark { .. }
                    | Kind::Blur { .. }
                    | Kind::BlurBrush { .. }
                    | Kind::Glow { .. }
                    | Kind::Number { .. }
            );
        }
        matches!(
            self.mode.tool(),
            Some(
                editor::Tool::Rect
                    | editor::Tool::Ellipse
                    | editor::Tool::Loupe
                    | editor::Tool::Line
                    | editor::Tool::Arrow
                    | editor::Tool::Freehand
                    | editor::Tool::Highlight
            )
        )
    }

    /// 第二行左侧是否附带形状子切换器（`[□ | ○ | ☀]`）。
    pub(super) fn shape_row_visible(&self) -> bool {
        if self.text_row_visible() || self.blur_row_visible() {
            return false;
        }
        if let Some(obj) = self.selected_object() {
            return matches!(obj.kind, Kind::Rect { .. } | Kind::Ellipse { .. } | Kind::Glow { .. });
        }
        matches!(
            self.mode.tool(),
            Some(editor::Tool::Rect | editor::Tool::Ellipse | editor::Tool::Glow)
        )
    }

    /// 第一行向上尖角 `▲` 要对准的工具。
    pub(super) fn anchor_tool(&self) -> Option<editor::Tool> {
        if self.text_edit.is_some() {
            return Some(editor::Tool::Text);
        }
        if let Some(obj) = self.selected_object() {
            return Some(match obj.kind {
                Kind::Rect { .. } => editor::Tool::Rect,
                Kind::Ellipse { .. } => editor::Tool::Ellipse,
                Kind::Glow { .. } => editor::Tool::Glow,
                Kind::Loupe { .. } => editor::Tool::Loupe,
                Kind::Line { .. } | Kind::Polyline { .. } => editor::Tool::Line,
                Kind::Arrow { .. } => editor::Tool::Arrow,
                Kind::Freehand { .. } => editor::Tool::Freehand,
                Kind::Highlight { .. } | Kind::HighlightBrush { .. } => editor::Tool::Highlight,
                Kind::Blur { .. } | Kind::BlurBrush { .. } => editor::Tool::Blur,
                Kind::Text { .. } | Kind::Watermark { .. } => editor::Tool::Text,
                Kind::Number { .. } => editor::Tool::Number,
            });
        }
        self.mode.tool()
    }

    /// 第二行显隐、形状 / 箭头 / 直线子切换器或向上尖角锚点变化时重建布局并合并脏区重绘。
    pub(super) fn refresh_toolbar(&mut self) {
        let Some(sel) = self.selection else { return };
        let want_second = if self.text_row_shown() {
            toolbar::SecondRow::Text
        } else if self.blur_row_visible() {
            toolbar::SecondRow::Blur
        } else if self.glow_row_visible() {
            toolbar::SecondRow::Glow
        } else if self.number_row_visible() {
            toolbar::SecondRow::Number
        } else if self.stroke_row_visible() {
            toolbar::SecondRow::Stroke
        } else {
            toolbar::SecondRow::None
        };
        let grouped_shapes = [editor::Tool::Rect, editor::Tool::Ellipse, editor::Tool::Glow]
            .into_iter()
            .filter(|&t| self.visibility.visible(crate::settings::ToolbarSlot::Tool(t)))
            .count()
            >= 2;
        let want = BarKey {
            second: want_second,
            shape_row: matches!(want_second, toolbar::SecondRow::Stroke | toolbar::SecondRow::Glow)
                && self.shape_row_visible()
                && grouped_shapes,
            arrow_row: want_second == toolbar::SecondRow::Stroke && self.arrow_row_visible(),
            line_row: want_second == toolbar::SecondRow::Stroke && self.line_row_visible(),
            blur_solid: want_second == toolbar::SecondRow::Blur && self.blur_state().0 == editor::BlurMode::Solid,
            anchor: norm_anchor(want_second, self.anchor_tool(), &self.visibility),
        };
        let cur = self.bar.as_ref().map(|b| BarKey {
            second: b.second_kind,
            shape_row: b.shape_row,
            arrow_row: b.arrow_row,
            line_row: b.line_row,
            blur_solid: b.second_kind == toolbar::SecondRow::Blur && b.blur_mode == editor::BlurMode::Solid,
            anchor: norm_anchor(b.second_kind, b.anchor_tool, &self.visibility),
        });
        if !bar_stale(cur, want) {
            return;
        }
        let old = self.chrome_rect();
        self.bar = self.layout_toolbar(sel);
        if let Some((_, _, begun)) = self.size_slider_drag.take()
            && begun
        {
            self.doc.commit(false);
        }
        self.popover = None;
        let old_tip = self.reset_tip().map(|r| expand_rect(r, self.ui.px(4.0).max(3)));
        if let Some(dirty) = union_rect(union_rect(old, self.chrome_rect()), old_tip) {
            let pad = self.popover_dirty_pad();
            self.repaint(expand_rect(dirty, pad));
        }
    }

    /// 应用字体变更：输入态 / 选中文本对象 / 默认值。
    pub(super) fn apply_font(&mut self, change: FontChange) {
        // 1) 正在输入：改输入态，立即重绘
        if self.text_edit.is_some() {
            let changed = match self.text_edit.as_mut() {
                Some(edit) => apply_fields(
                    &change,
                    &mut edit.font_family,
                    &mut edit.font_size,
                    &mut edit.bold,
                    &mut edit.italic,
                ),
                None => false,
            };
            if changed {
                self.sync_defaults(&change);
                self.repaint_text_edit();
            }
            return;
        }
        // 2) 选中的文本或水印对象：改对象（进撤销栈，文本尺寸缓存重测）
        if let Some(i) = self.selected.filter(|i| {
            matches!(
                self.doc.objects().get(*i).map(|o| &o.kind),
                Some(Kind::Text { .. } | Kind::Watermark { .. })
            )
        }) {
            let is_wm = matches!(self.doc.objects()[i].kind, Kind::Watermark { .. });
            let before = if is_wm { self.selection } else { self.selected_clip() };
            self.doc.begin();
            let changed = match &mut self.doc.objects_mut()[i].kind {
                Kind::Text {
                    font_family,
                    font_size,
                    bold,
                    italic,
                    ..
                } => apply_fields(&change, font_family, font_size, bold, italic),
                Kind::Watermark { font_size, .. } => match &change {
                    FontChange::Size(v) => {
                        let v = v.clamp(editor::FONT_SIZE_RANGE.0, editor::FONT_SIZE_RANGE.1);
                        if (*font_size - v).abs() < 0.01 {
                            false
                        } else {
                            *font_size = v;
                            true
                        }
                    }
                    _ => false,
                },
                _ => false,
            };
            if changed && !is_wm {
                crate::render::text::remeasure(&mut self.doc.objects_mut()[i].kind);
            }
            self.doc.commit(changed);
            if changed {
                self.sync_defaults(&change);
                let after = if is_wm { self.selection } else { self.selected_clip() };
                if let Some(d) = union_rect(before, after) {
                    self.repaint(expand_rect(d, 6));
                }
                self.repaint_toolbar_chrome();
            }
            return;
        }
        // 3) 只改默认值（下一次放置文本沿用）
        if apply_fields(
            &change,
            &mut self.font_family,
            &mut self.font_size,
            &mut self.bold,
            &mut self.italic,
        ) {
            self.repaint_toolbar_chrome();
        }
    }

    /// 把本次选择记为新建文本的默认字体。
    fn sync_defaults(&mut self, change: &FontChange) {
        match change {
            FontChange::Family(f) => self.font_family = f.clone(),
            FontChange::Bold(v) => self.bold = *v,
            FontChange::Italic(v) => self.italic = *v,
            FontChange::Size(v) => self.font_size = v.clamp(editor::FONT_SIZE_RANGE.0, editor::FONT_SIZE_RANGE.1),
        }
    }

    /// 第二行按钮的动作分发（由 `apply_action` 转调，避免标注模块膨胀）。
    pub(super) fn on_font_action(&mut self, action: toolbar::Action) {
        match action {
            toolbar::Action::FontPick => self.toggle_font_list(),
            toolbar::Action::FontSize => {
                self.close_font_list();
                self.toggle_size_popover(toolbar::sizepop::SizeKind::FontSize, toolbar::Action::FontSize);
            }
            // 其余按钮操作时收起面板（面板与按钮不同时占用注意力）
            _ => {
                self.close_font_list();
                self.close_all_toolbar_popovers();
                match action {
                    toolbar::Action::ToggleBold => {
                        let (_, _, bold, _) = self.font_state();
                        self.apply_font(FontChange::Bold(!bold));
                    }
                    toolbar::Action::ToggleItalic => {
                        let (_, _, _, italic) = self.font_state();
                        self.apply_font(FontChange::Italic(!italic));
                    }
                    toolbar::Action::ToggleTextCard => self.toggle_text_card(),
                    toolbar::Action::ToggleTextOutline => self.toggle_text_outline(),
                    toolbar::Action::ToggleWatermark => self.toggle_watermark(),
                    toolbar::Action::FontSmaller => {
                        let (_, size, _, _) = self.font_state();
                        self.apply_font(FontChange::Size(size - SIZE_STEP));
                    }
                    toolbar::Action::FontLarger => {
                        let (_, size, _, _) = self.font_state();
                        self.apply_font(FontChange::Size(size + SIZE_STEP));
                    }
                    _ => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields() -> (Arc<str>, f32, bool, bool) {
        (Arc::from(editor::DEFAULT_FONT_FAMILY), 24.0, false, false)
    }
    /// 工具栏重建判据：没有布局必须重建，尖角锚点或形状子栏变化也必须重建。
    #[test]
    fn bar_rebuilds_when_missing_even_without_second_row() {
        use editor::Tool;
        use toolbar::SecondRow;
        let vis = crate::settings::ToolbarConfig::default();
        let k = |second, shape_row, anchor| BarKey {
            second,
            shape_row,
            arrow_row: second == SecondRow::Stroke && anchor == Some(Tool::Arrow),
            line_row: second == SecondRow::Stroke && anchor == Some(Tool::Line),
            blur_solid: false,
            anchor: norm_anchor(second, anchor, &vis),
        };
        assert!(bar_stale(None, k(SecondRow::None, false, None)), "没建过布局就必须重建");
        assert!(
            bar_stale(
                Some(k(SecondRow::Blur, false, Some(Tool::Blur))),
                BarKey {
                    blur_solid: true,
                    ..k(SecondRow::Blur, false, Some(Tool::Blur))
                }
            ),
            "模糊第二行切入纯色遮盖（滑条换自动底色+色点）必须重建布局"
        );
        assert!(
            bar_stale(None, k(SecondRow::Text, false, Some(Tool::Text))),
            "需要第二行时同样要重建"
        );
        assert!(
            !bar_stale(Some(k(SecondRow::None, false, None)), k(SecondRow::None, false, None)),
            "单行且不需要第二行：无需重建"
        );
        assert!(
            !bar_stale(
                Some(k(SecondRow::Stroke, true, Some(Tool::Rect))),
                k(SecondRow::Stroke, true, Some(Tool::Ellipse))
            ),
            "形状组内切换（矩形 / 椭圆）共享同一第一行锚点：无需重建布局"
        );
        assert!(
            !bar_stale(
                Some(k(SecondRow::Stroke, false, Some(Tool::Freehand))),
                k(SecondRow::Stroke, false, Some(Tool::Highlight))
            ),
            "画笔组内切换（画笔 / 荧光笔）共享同一第一行锚点：无需重建布局"
        );
        assert!(
            bar_stale(
                Some(k(SecondRow::Stroke, false, Some(Tool::Arrow))),
                k(SecondRow::Stroke, false, Some(Tool::Line))
            ),
            "切换箭头与直线时子切换器改变：必须重建"
        );
        assert!(
            bar_stale(
                Some(k(SecondRow::Stroke, true, Some(Tool::Rect))),
                k(SecondRow::Number, false, Some(Tool::Number))
            ),
            "切入序号第二行：必须重建"
        );
        assert!(
            bar_stale(
                Some(k(SecondRow::Stroke, true, Some(Tool::Rect))),
                k(SecondRow::Stroke, false, Some(Tool::Arrow))
            ),
            "形状子切换器显隐变化：必须重建"
        );
        assert!(
            bar_stale(
                Some(k(SecondRow::Blur, false, Some(Tool::Blur))),
                k(SecondRow::None, false, None)
            ),
            "不需要第二行但当前是两行：重建"
        );
    }

    #[test]
    fn family_change_detects_noop() {
        let (mut family, mut size, mut bold, mut italic) = fields();
        let same = family.clone();
        assert!(!apply_fields(
            &FontChange::Family(same),
            &mut family,
            &mut size,
            &mut bold,
            &mut italic
        ));
        let other: Arc<str> = Arc::from("SimSun");
        assert!(apply_fields(
            &FontChange::Family(other.clone()),
            &mut family,
            &mut size,
            &mut bold,
            &mut italic
        ));
        assert_eq!(&*family, "SimSun");
    }

    #[test]
    fn bold_italic_toggle_and_size_clamp() {
        let (mut family, mut size, mut bold, mut italic) = fields();
        assert!(apply_fields(
            &FontChange::Bold(true),
            &mut family,
            &mut size,
            &mut bold,
            &mut italic
        ));
        assert!(bold);
        assert!(!apply_fields(
            &FontChange::Bold(true),
            &mut family,
            &mut size,
            &mut bold,
            &mut italic
        ));
        assert!(apply_fields(
            &FontChange::Italic(true),
            &mut family,
            &mut size,
            &mut bold,
            &mut italic
        ));
        assert!(italic);

        // 字号：越界被夹住，且不产生伪变化
        assert!(apply_fields(
            &FontChange::Size(1000.0),
            &mut family,
            &mut size,
            &mut bold,
            &mut italic
        ));
        assert_eq!(size, editor::FONT_SIZE_RANGE.1);
        assert!(!apply_fields(
            &FontChange::Size(1000.0),
            &mut family,
            &mut size,
            &mut bold,
            &mut italic
        ));
        assert!(apply_fields(
            &FontChange::Size(1.0),
            &mut family,
            &mut size,
            &mut bold,
            &mut italic
        ));
        assert_eq!(size, editor::FONT_SIZE_RANGE.0);
    }
}
