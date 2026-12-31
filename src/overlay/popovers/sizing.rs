// SPDX-License-Identifier: GPL-3.0-only
use super::*;

impl Overlay {
    /// 根据当前选中对象或工具推断第二行 `SizePill` 对应的参数类别。
    pub(in crate::overlay) fn active_size_pill_kind(&self) -> SizeKind {
        if let Some(obj) = self.selected_object() {
            return match obj.kind {
                Kind::Highlight { .. } | Kind::HighlightBrush { .. } => SizeKind::HighlightWidth,
                Kind::Loupe { .. } => SizeKind::LoupeZoom,
                Kind::Number { .. } => SizeKind::NumberSize,
                Kind::Text { .. } | Kind::Watermark { .. } => SizeKind::FontSize,
                Kind::Glow { .. } => SizeKind::GlowOpacity,
                _ => SizeKind::LineWidth,
            };
        }
        match self.mode.tool() {
            Some(Tool::Highlight) => SizeKind::HighlightWidth,
            Some(Tool::Loupe) => SizeKind::LoupeZoom,
            Some(Tool::Number) => SizeKind::NumberSize,
            Some(Tool::Text) => SizeKind::FontSize,
            Some(Tool::Glow) => SizeKind::GlowOpacity,
            _ => SizeKind::LineWidth,
        }
    }

    /// 读取当前尺寸参数的生效值（优先选中对象或输入态，其次新建默认值）。
    pub(in crate::overlay) fn current_size_value(&self, kind: SizeKind) -> f32 {
        match kind {
            SizeKind::LineWidth => self.effective_line_width(),
            SizeKind::HighlightWidth => self.effective_highlight_width(),
            SizeKind::FontSize => self.font_state().1,
            SizeKind::NumberSize => self.effective_number_font_size(),
            SizeKind::LoupeZoom => self.effective_loupe_zoom(),
            SizeKind::GlowOpacity => self.glow_opacity as f32,
        }
    }

    /// 当前是否有需要写入撤销栈的目标对象（用于滑条拖拽单步撤销）。
    pub(super) fn size_has_undo_target(&self, kind: SizeKind) -> bool {
        match kind {
            SizeKind::LineWidth => self.selected_object().is_some_and(|o| is_stroke_width_kind(&o.kind)),
            SizeKind::HighlightWidth => self
                .selected_object()
                .is_some_and(|o| matches!(o.kind, Kind::HighlightBrush { .. })),
            SizeKind::FontSize => {
                self.text_edit.is_none()
                    && self
                        .selected_object()
                        .is_some_and(|o| matches!(o.kind, Kind::Text { .. } | Kind::Watermark { .. }))
            }
            SizeKind::NumberSize => self
                .selected_object()
                .is_some_and(|o| matches!(o.kind, Kind::Number { .. })),
            SizeKind::LoupeZoom => self
                .selected_object()
                .is_some_and(|o| matches!(o.kind, Kind::Loupe { .. })),
            SizeKind::GlowOpacity => self.doc.objects().iter().any(|o| matches!(o.kind, Kind::Glow { .. })),
        }
    }

    /// 应用尺寸参数值到默认值与当前目标对象；`wrap_undo = true` 时单独包裹一步撤销。
    pub(in crate::overlay) fn apply_size_value(&mut self, kind: SizeKind, raw_val: f32, wrap_undo: bool) {
        let val = kind.snap(raw_val);
        match kind {
            SizeKind::LineWidth => {
                self.line_width = val;
                if let Some(i) = self.selected
                    && is_stroke_width_kind(&self.doc.objects()[i].kind)
                {
                    let before = self.selected_clip();
                    if wrap_undo {
                        self.doc.begin();
                    }
                    let changed = {
                        let obj = &mut self.doc.objects_mut()[i];
                        if (obj.style.width - val).abs() > 0.01 {
                            obj.style.width = val;
                            true
                        } else {
                            false
                        }
                    };
                    if wrap_undo {
                        self.doc.commit(changed);
                    }
                    if changed && let Some(d) = union_rect(before, self.selected_clip()) {
                        self.repaint(expand_rect(d, 10));
                    }
                }
                self.repaint_toolbar_chrome();
            }
            SizeKind::HighlightWidth => {
                self.highlight_width = val;
                if let Some(i) = self.selected
                    && matches!(self.doc.objects()[i].kind, Kind::HighlightBrush { .. })
                {
                    let before = self.selected_clip();
                    if wrap_undo {
                        self.doc.begin();
                    }
                    let changed = if let Kind::HighlightBrush { width, .. } = &mut self.doc.objects_mut()[i].kind {
                        if (*width - val).abs() > 0.01 {
                            *width = val;
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    if wrap_undo {
                        self.doc.commit(changed);
                    }
                    if changed && let Some(d) = union_rect(before, self.selected_clip()) {
                        self.repaint(expand_rect(d, 12));
                    }
                }
                self.repaint_toolbar_chrome();
            }
            SizeKind::FontSize => {
                self.font_size = val;
                if let Some(edit) = self.text_edit.as_mut() {
                    if (edit.font_size - val).abs() > 0.01 {
                        edit.font_size = val;
                        self.repaint_text_edit();
                    }
                    self.repaint_toolbar_chrome();
                    return;
                }
                if let Some(i) = self.selected
                    && matches!(self.doc.objects()[i].kind, Kind::Text { .. } | Kind::Watermark { .. })
                {
                    let is_wm = matches!(self.doc.objects()[i].kind, Kind::Watermark { .. });
                    let before = if is_wm { self.selection } else { self.selected_clip() };
                    if wrap_undo {
                        self.doc.begin();
                    }
                    let changed = match &mut self.doc.objects_mut()[i].kind {
                        Kind::Text { font_size, .. } | Kind::Watermark { font_size, .. }
                            if (*font_size - val).abs() > 0.01 =>
                        {
                            *font_size = val;
                            true
                        }
                        _ => false,
                    };
                    if changed && !is_wm {
                        crate::render::text::remeasure(&mut self.doc.objects_mut()[i].kind);
                    }
                    if wrap_undo {
                        self.doc.commit(changed);
                    }
                    let after = if is_wm { self.selection } else { self.selected_clip() };
                    if changed && let Some(d) = union_rect(before, after) {
                        self.repaint(expand_rect(d, 8));
                    }
                }
                self.repaint_toolbar_chrome();
            }
            SizeKind::NumberSize => {
                self.number_font_size = val;
                if let Some(i) = self.selected
                    && matches!(self.doc.objects()[i].kind, Kind::Number { .. })
                {
                    let before = self.selected_clip();
                    if wrap_undo {
                        self.doc.begin();
                    }
                    let changed = if let Kind::Number { font_size, .. } = &mut self.doc.objects_mut()[i].kind {
                        if (*font_size - val).abs() > 0.01 {
                            *font_size = val;
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    if changed {
                        crate::render::text::remeasure(&mut self.doc.objects_mut()[i].kind);
                    }
                    if wrap_undo {
                        self.doc.commit(changed);
                    }
                    if changed && let Some(d) = union_rect(before, self.selected_clip()) {
                        self.repaint(expand_rect(d, 10));
                    }
                }
                self.repaint_toolbar_chrome();
            }
            SizeKind::LoupeZoom => {
                self.loupe_zoom = val;
                if let Some(i) = self.selected
                    && matches!(self.doc.objects()[i].kind, Kind::Loupe { .. })
                {
                    let before = self.selected_clip();
                    if wrap_undo {
                        self.doc.begin();
                    }
                    let changed = if let Kind::Loupe { zoom, .. } = &mut self.doc.objects_mut()[i].kind {
                        if (*zoom - val).abs() > 0.001 {
                            *zoom = val;
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    if wrap_undo {
                        self.doc.commit(changed);
                    }
                    if changed && let Some(d) = union_rect(before, self.selected_clip()) {
                        self.repaint(expand_rect(d, 8));
                    }
                }
                self.repaint_toolbar_chrome();
            }
            SizeKind::GlowOpacity => {
                let target = crate::editor::clamp_glow_opacity(val.round() as i32);
                if wrap_undo {
                    let delta = target as i32 - self.glow_opacity as i32;
                    self.adjust_glow_opacity(delta);
                } else {
                    self.glow_opacity = target;
                    crate::editor::glow_opacity_store(target);
                    let mut changed = false;
                    for o in self.doc.objects_mut() {
                        if matches!(o.kind, Kind::Glow { .. }) && o.style.glow_opacity != target {
                            o.style.glow_opacity = target;
                            changed = true;
                        }
                    }
                    if changed && let Some(sel) = self.selection {
                        self.repaint(sel);
                    }
                    self.repaint_toolbar_chrome();
                }
            }
        }
    }
}
