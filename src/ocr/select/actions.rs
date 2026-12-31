// SPDX-License-Identifier: GPL-3.0-only
use super::*;

impl OcrView {
    pub(crate) fn defer_copy(&mut self) {
        self.pending_copy = true;
        self.copy_ticket = Some(crate::output::clipboard::CopyTicket::begin(false));
    }

    pub(super) fn cancel_copy(&mut self) {
        self.pending_copy = false;
        self.copy_ticket = None;
    }

    pub(crate) fn ticket(&mut self, private: bool) -> crate::output::clipboard::CopyTicket {
        self.copy_ticket
            .take()
            .map(|t| t.with_privacy(private))
            .unwrap_or_else(|| crate::output::clipboard::CopyTicket::begin(private))
    }

    pub fn on_key(&mut self, vk: u32, ctrl: bool, shift: bool) -> SelectEvent {
        match vk {
            0x1B => {
                if self.menu_open {
                    self.menu_open = false;
                    self.clear_menu_layout();
                    return SelectEvent::Redraw;
                }
                if self.quiet {
                    if self.selection_span().is_some() || self.pending_copy {
                        self.clear_selection();
                        self.cancel_copy();
                        return SelectEvent::Redraw;
                    }
                    return SelectEvent::None;
                }
                self.cancel_copy();
                SelectEvent::Close
            }
            0x41 if ctrl && !shift => {
                if let OcrState::Ready(doc) = &self.state
                    && let Some(last) = doc.lines.last()
                {
                    self.anchor = Some(CharPos { line: 0, ch: 0 });
                    self.cursor = Some(CharPos {
                        line: doc.lines.len() - 1,
                        ch: last.chars.len(),
                    });
                    return SelectEvent::Redraw;
                }
                SelectEvent::None
            }
            0x43 if ctrl && !shift => {
                if self.quiet && self.selection_span().is_none() {
                    return SelectEvent::None;
                }
                self.menu_open = false;
                self.clear_menu_layout();
                if matches!(self.state, OcrState::Loading) {
                    self.defer_copy();
                    return SelectEvent::Redraw;
                }
                self.activate_button(BarButton::Copy)
            }
            // 显式模式下按 `Shift+C` 直接复制（加载中自动挂起），绝不误触发单键 `C` 的云端 OCR
            0x43 if !self.quiet && !ctrl && shift => {
                self.menu_open = false;
                self.clear_menu_layout();
                if matches!(self.state, OcrState::Loading) {
                    self.defer_copy();
                    return SelectEvent::Redraw;
                }
                self.activate_button(BarButton::Copy)
            }
            0x0D => {
                if self.quiet && self.selection_span().is_none() {
                    return SelectEvent::None;
                }
                self.menu_open = false;
                self.clear_menu_layout();
                if matches!(self.state, OcrState::Loading) {
                    self.defer_copy();
                    return SelectEvent::Redraw;
                }
                self.activate_button(BarButton::Copy)
            }
            // 显式模式无冲突单键直达（严格要求 `!ctrl && !shift`）
            0x31 if !self.quiet && !ctrl && !shift => self.activate_menu_action(MenuAction::CopySmart),
            0x32 if !self.quiet && !ctrl && !shift => self.activate_menu_action(MenuAction::CopyRaw),
            0x33 if !self.quiet && !ctrl && !shift => self.activate_menu_action(MenuAction::CopyMarkdown),
            0x43 if !self.quiet && !ctrl && !shift && crate::translate::cloud_ocr_configured() => {
                self.menu_open = false;
                self.clear_menu_layout();
                self.activate_button(BarButton::CloudOcr)
            }
            0x54 if !self.quiet && !ctrl && !shift && crate::translate::available() => {
                self.menu_open = false;
                self.clear_menu_layout();
                self.activate_button(BarButton::Translate)
            }
            0x49 if !self.quiet && !ctrl && !shift => {
                self.menu_open = false;
                self.clear_menu_layout();
                if self.toggle_inplace_view() {
                    SelectEvent::Redraw
                } else if crate::translate::available() {
                    SelectEvent::InplaceTranslate
                } else {
                    SelectEvent::None
                }
            }
            0x46 if !self.quiet && !ctrl && !shift && crate::translate::available() => {
                self.menu_open = false;
                self.clear_menu_layout();
                self.activate_button(BarButton::Formula)
            }
            0x57 if !self.quiet && !ctrl && !shift && crate::translate::available() => {
                self.menu_open = false;
                self.clear_menu_layout();
                SelectEvent::FormulaOmml
            }
            0x44 if !self.quiet && !ctrl && !shift && crate::translate::available() => {
                self.menu_open = false;
                self.clear_menu_layout();
                self.activate_button(BarButton::Document)
            }
            0x5A if ctrl && !shift => {
                self.menu_open = false;
                self.clear_menu_layout();
                SelectEvent::UndoMarkup
            }
            _ => SelectEvent::None,
        }
    }

    pub(super) fn execute_copy_mode(&mut self, mode: OcrCopyMode) -> SelectEvent {
        let Some(text) = self.copy_with_mode(mode) else {
            return SelectEvent::None;
        };
        let flash = if self.selection_span().is_none() && mode == OcrCopyMode::Markdown {
            "已复制 Markdown".into()
        } else {
            format!("已复制 {} 字", text.chars().count())
        };
        self.set_flash(flash);
        SelectEvent::Copied(text)
    }

    /// 执行当前主按钮动作：若已拖选文字则优先复制选区，否则执行记住的主动作。
    pub(crate) fn execute_primary(&mut self) -> SelectEvent {
        if self.quiet || self.selection_span().is_some() {
            let mode = self.active_copy_mode();
            return self.execute_copy_mode(mode);
        }
        match self.resolved_primary() {
            OcrPrimaryAction::CopySmart => self.execute_copy_mode(OcrCopyMode::Smart),
            OcrPrimaryAction::CopyRaw => self.execute_copy_mode(OcrCopyMode::Raw),
            OcrPrimaryAction::CopyMarkdown => self.execute_copy_mode(OcrCopyMode::Markdown),
            OcrPrimaryAction::CloudOcr => self.activate_button(BarButton::CloudOcr),
            OcrPrimaryAction::Translate => self.activate_button(BarButton::Translate),
            OcrPrimaryAction::Formula => self.activate_button(BarButton::Formula),
            OcrPrimaryAction::Document => self.activate_button(BarButton::Document),
        }
    }

    /// 选中 `▾` 菜单项：排版选项项原地切换保持菜单展开；主动作项更新记忆并立即执行一次。
    pub(crate) fn activate_menu_action(&mut self, action: MenuAction) -> SelectEvent {
        match action {
            MenuAction::CyclePunctuation => {
                let next = tuning::get().ocr_punctuation.cycle();
                tuning::update_ocr_punctuation(next);
                return SelectEvent::Redraw;
            }
            MenuAction::ToggleStripSpaces => {
                let next = !tuning::get().ocr_strip_spaces;
                tuning::update_ocr_strip_spaces(next);
                return SelectEvent::Redraw;
            }
            _ => {}
        }
        self.menu_open = false;
        self.clear_menu_layout();
        let cur_copy = tuning::get().effective_ocr_copy_mode();
        match action {
            MenuAction::CopySmart => {
                self.smart_wrap = true;
                tuning::update_ocr_prefs(OcrPrimaryAction::CopySmart, OcrCopyMode::Smart);
                self.execute_copy_mode(OcrCopyMode::Smart)
            }
            MenuAction::CopyRaw => {
                self.smart_wrap = false;
                tuning::update_ocr_prefs(OcrPrimaryAction::CopyRaw, OcrCopyMode::Raw);
                self.execute_copy_mode(OcrCopyMode::Raw)
            }
            MenuAction::CopyMarkdown => {
                self.smart_wrap = true;
                tuning::update_ocr_prefs(OcrPrimaryAction::CopyMarkdown, OcrCopyMode::Markdown);
                self.execute_copy_mode(OcrCopyMode::Markdown)
            }
            MenuAction::CopyTable => self.activate_button(BarButton::CopyTable),
            MenuAction::CloudOcr => {
                tuning::update_ocr_prefs(OcrPrimaryAction::CloudOcr, cur_copy);
                self.activate_button(BarButton::CloudOcr)
            }
            MenuAction::Translate => {
                tuning::update_ocr_prefs(OcrPrimaryAction::Translate, cur_copy);
                self.activate_button(BarButton::Translate)
            }
            MenuAction::InplaceTranslate => {
                if self.toggle_inplace_view() {
                    SelectEvent::Redraw
                } else {
                    SelectEvent::InplaceTranslate
                }
            }
            MenuAction::Formula => {
                tuning::update_ocr_prefs(OcrPrimaryAction::Formula, cur_copy);
                self.activate_button(BarButton::Formula)
            }
            MenuAction::FormulaOmml => SelectEvent::FormulaOmml,
            MenuAction::Document => {
                tuning::update_ocr_prefs(OcrPrimaryAction::Document, cur_copy);
                self.activate_button(BarButton::Document)
            }
            MenuAction::CyclePunctuation | MenuAction::ToggleStripSpaces => unreachable!(),
        }
    }

    pub(crate) fn activate_button(&mut self, btn: BarButton) -> SelectEvent {
        match btn {
            BarButton::Primary => self.execute_primary(),
            BarButton::PrimaryMenu => {
                self.menu_open = !self.menu_open;
                if !self.menu_open {
                    self.clear_menu_layout();
                }
                SelectEvent::Redraw
            }
            BarButton::Copy => {
                let mode = self.active_copy_mode();
                self.execute_copy_mode(mode)
            }
            BarButton::MarkupHighlight => self.emit_markup(TextMarkupKind::Highlight),
            BarButton::MarkupWavy => self.emit_markup(TextMarkupKind::WavyUnderline),
            BarButton::MarkupUnderline => self.emit_markup(TextMarkupKind::Underline),
            BarButton::MarkupStrike => self.emit_markup(TextMarkupKind::Strikethrough),
            BarButton::CopyTable => {
                if matches!(&self.state, OcrState::Ready(doc) if !doc.is_empty()) {
                    SelectEvent::CopyTable
                } else {
                    SelectEvent::None
                }
            }
            BarButton::CloudOcr => SelectEvent::CloudOcr,
            // 有拖选时按选中文字翻译；仅在用户已选择看图直译时发送图片，
            // 否则带上整段排版文字翻译，避免译文糊成一团
            BarButton::Translate => {
                if self.selection_span().is_some() {
                    match self.copy_text() {
                        Some(text) => SelectEvent::Translate(text),
                        None => SelectEvent::None,
                    }
                } else if crate::translate::vision_translate_enabled() {
                    SelectEvent::TranslateImage
                } else {
                    match self.structured_text() {
                        Some(text) => SelectEvent::Translate(text),
                        None => {
                            self.set_flash("未识别到文字，未发送图片".into());
                            SelectEvent::Redraw
                        }
                    }
                }
            }
            BarButton::ToggleInplace => {
                if self.toggle_inplace_view() {
                    SelectEvent::Redraw
                } else {
                    SelectEvent::None
                }
            }
            BarButton::Formula => SelectEvent::Vision(true),
            BarButton::Document => SelectEvent::Vision(false),
            BarButton::OpenUrl => {
                if let OcrState::Ready(doc) = &self.state
                    && let Some(url) = doc.first_url()
                {
                    return SelectEvent::OpenUrl(url);
                }
                SelectEvent::None
            }
            BarButton::OpenModels => {
                if let OcrState::MissingModels(dir) = &self.state {
                    return SelectEvent::OpenModels(dir.clone());
                }
                SelectEvent::None
            }
            BarButton::Close => {
                if self.quiet {
                    self.clear_selection();
                    self.cancel_copy();
                    SelectEvent::Redraw
                } else {
                    self.cancel_copy();
                    SelectEvent::Close
                }
            }
        }
    }

    fn emit_markup(&mut self, kind: TextMarkupKind) -> SelectEvent {
        if self.selection_span().is_none() || !matches!(self.state, OcrState::Ready(_)) {
            return SelectEvent::None;
        }
        self.menu_open = false;
        self.clear_menu_layout();
        SelectEvent::ApplyTextMarkup(kind)
    }
}
