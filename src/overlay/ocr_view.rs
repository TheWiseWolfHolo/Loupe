// SPDX-License-Identifier: GPL-3.0-only
//! 截图覆盖层内的原位 OCR 选字模式：
//! 点击工具栏「识字」按钮或按 `O` 后，后台线程对当前选区执行 PP-OCRv5 + 二维码识别，
//! 完成后直接在选区画面上高亮文字行与字符选区，支持拖选、双击选行/段、Ctrl+A/C、打开链接与 Esc 返回。

use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::Input::Ime::ImmGetVirtualKey;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::ocr::inplace_translate::{self, InplaceJob, InplaceOutcome};
use crate::ocr::markup::{self, TextMarkupKind};
use crate::ocr::select::{OcrState, OcrView, SelectEvent};
use crate::ocr::{self, OcrJob, select_draw};
use crate::settings::OcrAfterCopy;

use super::Overlay;
use super::geometry::{SelRect, expand_rect, union_rect};
use super::wndproc::{ctrl_down, shift_down};

/// 取回真实虚拟键码：中文 IME 活动时系统会上报 `VK_PROCESSKEY(0xE5)`，经 `ImmGetVirtualKey` 还原。
fn resolve_vk(hwnd: HWND, wparam: WPARAM) -> u32 {
    if wparam.0 as u32 == 0xE5 {
        unsafe { ImmGetVirtualKey(hwnd) }
    } else {
        wparam.0 as u32
    }
}

/// 自定义消息：后台 OCR 完成，wparam = 任务代次 `gen`。
pub(super) const WM_OCR_RESULT: u32 = WM_APP + 5;
/// 自定义消息：后台原位翻译渲染完成，wparam = 任务代次 `seq`（在 `ocr_handle_msg` 中拦截）。
const WM_OCR_INPLACE_RESULT: u32 = WM_APP + 0x35;
/// 复制闪现到期的一次性定时器 ID（避开覆盖层其他 WM_TIMER 编号）。
const TIMER_OCR_FLASH: usize = 0x0C01;
const FLASH_DISMISS_MS: u32 = 2050;

/// 复制 OCR 文本后的覆盖层动作分类（供单测直接验证三种设置行为）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AfterCopyEffect {
    CloseOverlay,
    PinTextAndClose,
    StayInOcr,
}

fn resolve_ocr_after_copy(ocr_pin_text: bool, loaded: Option<OcrAfterCopy>) -> OcrAfterCopy {
    if ocr_pin_text {
        OcrAfterCopy::PinText
    } else if loaded == Some(OcrAfterCopy::Stay) {
        OcrAfterCopy::Stay
    } else {
        OcrAfterCopy::Close
    }
}

fn decide_after_copy_effect(mode: OcrAfterCopy) -> AfterCopyEffect {
    match mode {
        OcrAfterCopy::Close => AfterCopyEffect::CloseOverlay,
        OcrAfterCopy::PinText => AfterCopyEffect::PinTextAndClose,
        OcrAfterCopy::Stay => AfterCopyEffect::StayInOcr,
    }
}

/// 覆盖层上的原位 OCR 会话状态。
pub(super) struct OverlayOcr {
    pub(super) sel: SelRect,
    pub(super) view: OcrView,
    pub(super) job: Option<OcrJob>,
    pub(super) inplace_job: Option<InplaceJob>,
    pub(super) after_copy: OcrAfterCopy,
    /// 上一帧浮动条与展开菜单矩形，防止选区清空导致浮动条缩窄时在画布留下残影。
    prev_bar_rect: Option<SelRect>,
    prev_menu_rect: Option<SelRect>,
}

impl Overlay {
    pub(super) fn ocr_active(&self) -> bool {
        self.ocr.is_some()
    }

    pub(super) fn ocr_wants_ibeam(&self) -> bool {
        self.ocr.as_ref().is_some_and(|o| o.view.wants_ibeam())
    }

    /// 触发当前选区离线 OCR：立即进入识别中状态并在后台线程运行推理。
    pub(super) fn on_ocr(&mut self) {
        if self.agent_pick.is_some() {
            return;
        }
        let Some(sel) = self.selection else {
            return;
        };
        let Some(cropped) = self.raw_baked_selection(sel) else {
            return;
        };
        self.close_color_panel();
        self.close_line_menu();
        self.close_badge_menu();
        self.close_font_list();
        self.close_all_toolbar_popovers();
        self.auto_mosaic = None;
        self.hide_tip();

        // 若启用了云端 OCR 直通（或主按钮钉在云端 OCR），一步直达云端，不再多按一次 Enter
        self.history.clear_staged_ocr();
        if !self.private
            && crate::ocr::select::should_direct_cloud_ocr_now()
            && let Ok(png) = crate::output::encode_png(&cropped)
        {
            crate::translate::spawn(
                crate::translate::Job::Ocr(png),
                self.main_hwnd,
                crate::app::WM_TRANSLATE_DONE,
            );
            self.cancelled = true;
            self.close();
            return;
        }

        let after_copy =
            resolve_ocr_after_copy(self.ocr_after_copy == OcrAfterCopy::PinText, Some(self.ocr_after_copy));

        let (vw, vh) = (self.display.width() as i32, self.display.height() as i32);
        let mut view = OcrView::loading();
        view.layout_bar(sel, vw, vh, self.ui);
        let job = ocr::spawn_for_hwnd(cropped, self.hwnd, WM_OCR_RESULT);
        self.ocr = Some(OverlayOcr {
            sel,
            view,
            job: Some(job),
            inplace_job: None,
            after_copy,
            prev_bar_rect: None,
            prev_menu_rect: None,
        });
        self.repaint_ocr_area();
    }

    /// 后台识别线程回包：匹配当前任务代次后渲染原位选字层。
    pub(super) fn on_ocr_reply(&mut self, seq: u64) {
        let Some(outcome) = ocr::take_reply(self.hwnd, seq) else {
            return;
        };
        let (vw, vh) = (self.display.width() as i32, self.display.height() as i32);
        let Some(state) = self.ocr.as_mut() else {
            return;
        };
        if state.job.as_ref().is_none_or(|j| j.seq != seq) {
            return;
        }
        state.job = None;
        state.view.apply_outcome(outcome);
        let extracted_text = match &state.view.state {
            OcrState::Ready(doc) => {
                let text = crate::ocr::layout::extract_text(doc, None, true);
                (!text.trim().is_empty()).then_some(text)
            }
            _ => None,
        };
        let pending_ev = state.view.take_pending_copy();
        state.view.layout_bar(state.sel, vw, vh, self.ui);
        if let Some(text) = extracted_text
            && !self.private
            && self.history_idx.is_none()
        {
            self.history.set_staged_ocr(&text);
        }
        if let Some(ev) = pending_ev {
            self.handle_ocr_event(ev);
        } else {
            self.repaint_ocr_area();
        }
    }

    fn on_inplace_reply(&mut self, seq: u64) {
        let Some(outcome) = inplace_translate::take_reply(self.hwnd, seq) else {
            return;
        };
        let (vw, vh) = (self.display.width() as i32, self.display.height() as i32);
        let Some(state) = self.ocr.as_mut() else {
            return;
        };
        if state.inplace_job.as_ref().is_some_and(|j| j.seq != seq) {
            return;
        }
        state.inplace_job = None;
        match outcome {
            InplaceOutcome::Ready(pm) => state.view.set_inplace_translation(pm),
            InplaceOutcome::Failed(err) => {
                let brief: String = err.chars().take(24).collect();
                state.view.set_inplace_error(format!("原位翻译失败：{brief}"));
            }
        }
        state.view.layout_bar(state.sel, vw, vh, self.ui);
        unsafe {
            let _ = SetTimer(Some(self.hwnd), TIMER_OCR_FLASH, FLASH_DISMISS_MS, None);
        }
        self.repaint_ocr_area();
    }

    /// 退出 OCR 模式，恢复普通截图标注态。
    pub(super) fn exit_ocr(&mut self) {
        if let Some(old) = self.ocr.take() {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_OCR_FLASH);
            }
            ocr::discard_replies(self.hwnd);
            inplace_translate::discard_replies(self.hwnd);
            let mut dirty = old.sel;
            for r in [
                old.prev_bar_rect,
                old.prev_menu_rect,
                old.view.bar_rect,
                old.view.menu_rect,
            ]
            .into_iter()
            .flatten()
            {
                dirty = union_rect(Some(dirty), Some(r)).unwrap_or(dirty);
            }
            if let Some(bar) = self.bar.as_ref() {
                dirty = union_rect(Some(dirty), Some(bar.rect)).unwrap_or(dirty);
            }
            self.repaint(expand_rect(dirty, 8));
        }
    }

    /// OCR 激活期间拦截鼠标与键盘消息；返回 true 表示已消费。
    pub(super) fn ocr_handle_msg(&mut self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> bool {
        if self.ocr.is_none() {
            return false;
        }
        if msg == WM_OCR_INPLACE_RESULT {
            self.on_inplace_reply(wparam.0 as u64);
            return true;
        }
        if msg == WM_TIMER && wparam.0 == TIMER_OCR_FLASH {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_OCR_FLASH);
            }
            let (vw, vh) = (self.display.width() as i32, self.display.height() as i32);
            if let Some(o) = self.ocr.as_mut() {
                if o.view.active_flash().is_none() {
                    o.view.flash = None;
                }
                o.view.layout_bar(o.sel, vw, vh, self.ui);
            }
            self.repaint_ocr_area();
            return true;
        }
        let (vw, vh) = (self.display.width() as i32, self.display.height() as i32);
        match msg {
            WM_MOUSEMOVE => {
                let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                let dirty = if let Some(o) = self.ocr.as_mut() {
                    let origin = (o.sel.x as f32, o.sel.y as f32);
                    let d = o.view.on_mouse_move(x, y, origin, 1.0);
                    if d {
                        o.view.layout_bar(o.sel, vw, vh, self.ui);
                    }
                    d
                } else {
                    false
                };
                self.apply_cursor_at(x, y);
                if dirty {
                    self.repaint_ocr_area();
                }
                true
            }
            WM_LBUTTONDOWN => {
                let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                let ev = if let Some(o) = self.ocr.as_mut() {
                    let origin = (o.sel.x as f32, o.sel.y as f32);
                    let ev = o.view.on_lbutton_down(x, y, origin, 1.0);
                    o.view.layout_bar(o.sel, vw, vh, self.ui);
                    ev
                } else {
                    SelectEvent::None
                };
                self.handle_ocr_event(ev);
                true
            }
            WM_LBUTTONUP => {
                let dirty = if let Some(o) = self.ocr.as_mut() {
                    let d = o.view.on_lbutton_up();
                    if d {
                        o.view.layout_bar(o.sel, vw, vh, self.ui);
                    }
                    d
                } else {
                    false
                };
                if dirty {
                    self.repaint_ocr_area();
                }
                true
            }
            WM_LBUTTONDBLCLK => {
                let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                let ev = if let Some(o) = self.ocr.as_mut() {
                    let origin = (o.sel.x as f32, o.sel.y as f32);
                    let ev = o.view.on_dblclick(x, y, origin, 1.0);
                    o.view.layout_bar(o.sel, vw, vh, self.ui);
                    ev
                } else {
                    SelectEvent::None
                };
                self.handle_ocr_event(ev);
                true
            }
            WM_RBUTTONUP => {
                self.exit_ocr();
                true
            }
            WM_KEYDOWN => {
                let vk = resolve_vk(hwnd, wparam);
                let (ctrl, shift) = (ctrl_down(), shift_down());
                if vk == 0x4A && ctrl && !shift {
                    if let Some(text) = self.ocr.as_ref().and_then(|s| s.view.copy_text()) {
                        match crate::app::services::local_text(hwnd, self.palette, &text) {
                            Ok(Some(value)) => {
                                if let Some(o) = self.ocr.as_mut() {
                                    o.view.set_flash(format!("已复制 {} 字", value.chars().count()));
                                }
                                self.publish_ocr_copy(&value);
                            }
                            Ok(None) => {}
                            Err(e) => self.show_notice_toast(&e),
                        }
                    } else {
                        self.show_notice_toast("还没有可处理的文字");
                    }
                    return true;
                }
                let ev = if let Some(o) = self.ocr.as_mut() {
                    let ev = o.view.on_key(vk, ctrl, shift);
                    o.view.layout_bar(o.sel, vw, vh, self.ui);
                    ev
                } else {
                    SelectEvent::None
                };
                self.handle_ocr_event(ev);
                true
            }
            WM_SETCURSOR => {
                self.apply_cursor_now(hwnd);
                true
            }
            WM_MOUSEWHEEL => {
                let mut pt = POINT {
                    x: (lparam.0 & 0xFFFF) as u16 as i16 as i32,
                    y: ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32,
                };
                unsafe {
                    let _ = ScreenToClient(hwnd, &mut pt);
                }
                let delta = (wparam.0 >> 16) as u16 as i16;
                let changed = if let Some(o) = self.ocr.as_mut() {
                    if o.view.on_mouse_wheel(pt.x, pt.y, delta) {
                        o.view.layout_bar(o.sel, vw, vh, self.ui);
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                if changed {
                    self.repaint_ocr_area();
                }
                true
            }
            _ => false,
        }
    }

    fn publish_ocr_copy(&mut self, text: &str) {
        let Some(state) = self.ocr.as_mut() else { return };
        if let Err(e) = state.view.ticket(self.private).text(text) {
            if let Some(o) = self.ocr.as_mut() {
                o.view.set_flash(format!("复制失败，选字已保留。{e}"));
            }
            self.repaint_ocr_area();
            return;
        }
        self.finish_ocr_copy(text);
    }

    fn finish_ocr_copy(&mut self, text: &str) {
        let mode = self.ocr.as_ref().map(|o| o.after_copy).unwrap_or(self.ocr_after_copy);
        match decide_after_copy_effect(mode) {
            AfterCopyEffect::StayInOcr => {
                let (vw, vh) = (self.display.width() as i32, self.display.height() as i32);
                if let Some(o) = self.ocr.as_mut() {
                    o.view.layout_bar(o.sel, vw, vh, self.ui);
                }
                unsafe {
                    let _ = SetTimer(Some(self.hwnd), TIMER_OCR_FLASH, FLASH_DISMISS_MS, None);
                }
                self.repaint_ocr_area();
            }
            AfterCopyEffect::PinTextAndClose => {
                if self.private {
                    self.show_notice_toast("私密截图已复制，不创建持久贴图");
                } else if let Err(e) =
                    crate::app::delivery::post(self.main_hwnd, crate::app::delivery::Delivery::Text(text.to_owned()))
                {
                    self.show_notice_toast(&e);
                    return;
                }
                self.history.clear_staged_ocr();
                self.cancelled = true;
                self.close();
            }
            AfterCopyEffect::CloseOverlay => {
                self.history.clear_staged_ocr();
                self.cancelled = true;
                self.close();
            }
        }
    }

    fn start_inplace_translate(&mut self) {
        let (vw, vh) = (self.display.width() as i32, self.display.height() as i32);
        let Some((sel, doc)) = self.ocr.as_ref().and_then(|o| match &o.view.state {
            OcrState::Ready(doc) if !doc.paragraphs.is_empty() => Some((o.sel, doc.clone())),
            _ => None,
        }) else {
            if let Some(o) = self.ocr.as_mut() {
                o.view.set_flash("未识别到可翻译段落".into());
                o.view.layout_bar(o.sel, vw, vh, self.ui);
            }
            unsafe {
                let _ = SetTimer(Some(self.hwnd), TIMER_OCR_FLASH, FLASH_DISMISS_MS, None);
            }
            self.repaint_ocr_area();
            return;
        };
        let Some(cfg) = crate::translate::active_config() else {
            if let Some(o) = self.ocr.as_mut() {
                o.view.set_flash("请先在设置中配置翻译模型".into());
                o.view.layout_bar(o.sel, vw, vh, self.ui);
            }
            unsafe {
                let _ = SetTimer(Some(self.hwnd), TIMER_OCR_FLASH, FLASH_DISMISS_MS, None);
            }
            self.repaint_ocr_area();
            return;
        };
        let Some(base) = self.raw_baked_selection(sel) else {
            return;
        };
        let theme_dark = self.palette.bg[0] < 128;
        let job = inplace_translate::spawn_for_hwnd(base, doc, cfg, theme_dark, self.hwnd, WM_OCR_INPLACE_RESULT, 0);
        if let Some(o) = self.ocr.as_mut() {
            o.inplace_job = Some(job);
            o.view.inplace_loading = true;
            o.view.layout_bar(o.sel, vw, vh, self.ui);
        }
        self.repaint_ocr_area();
    }

    fn handle_ocr_event(&mut self, ev: SelectEvent) {
        if self.private && ev.uses_network() {
            self.show_notice_toast("私密模式只使用本地识字");
            return;
        }

        match ev {
            SelectEvent::None | SelectEvent::PassThrough => {}
            SelectEvent::Redraw => self.repaint_ocr_area(),
            SelectEvent::Copied(text) => {
                if !self.private && self.history_idx.is_none() {
                    self.history.stage_ocr_if_longer(&text);
                }
                self.publish_ocr_copy(&text);
            }
            SelectEvent::CopyTable => {
                let pm = self.ocr.as_ref().and_then(|o| self.raw_baked_selection(o.sel));
                let tsv = self
                    .ocr
                    .as_mut()
                    .and_then(|o| o.view.copy_table_tsv_with_pixmap(pm.as_ref()));
                if let Some(tsv) = tsv {
                    if !self.private && self.history_idx.is_none() {
                        self.history.stage_ocr_if_longer(&tsv);
                    }
                    self.publish_ocr_copy(&tsv);
                }
            }
            // 译文要等接口返回，截图不陪着等：交给主窗口，译文回来后贴到屏幕
            SelectEvent::Translate(text) => {
                let job = crate::translate::Job::Translate(text);
                crate::translate::spawn(job, self.main_hwnd, crate::app::WM_TRANSLATE_DONE);
                self.history.clear_staged_ocr();
                self.cancelled = true;
                self.close();
            }
            SelectEvent::TranslateImage => {
                let png = self
                    .ocr
                    .as_ref()
                    .and_then(|o| self.raw_baked_selection(o.sel))
                    .and_then(|pm| crate::output::encode_png(&pm).ok());
                if let Some(png) = png {
                    let job = crate::translate::Job::TranslateImage(png);
                    crate::translate::spawn(job, self.main_hwnd, crate::app::WM_TRANSLATE_DONE);
                    self.history.clear_staged_ocr();
                    self.cancelled = true;
                    self.close();
                }
            }
            SelectEvent::InplaceTranslate => self.start_inplace_translate(),
            SelectEvent::CloudOcr => {
                let png = self
                    .ocr
                    .as_ref()
                    .and_then(|o| self.raw_baked_selection(o.sel))
                    .and_then(|pm| crate::output::encode_png(&pm).ok());
                if let Some(png) = png {
                    let job = crate::translate::Job::Ocr(png);
                    crate::translate::spawn(job, self.main_hwnd, crate::app::WM_TRANSLATE_DONE);
                    self.history.clear_staged_ocr();
                    self.cancelled = true;
                    self.close();
                }
            }
            SelectEvent::Vision(formula) => {
                let png = self
                    .ocr
                    .as_ref()
                    .and_then(|o| self.raw_baked_selection(o.sel))
                    .and_then(|pm| crate::output::encode_png(&pm).ok());
                if let Some(png) = png {
                    let job = if formula {
                        crate::translate::Job::Formula(png)
                    } else {
                        crate::translate::Job::Document(png)
                    };
                    crate::translate::spawn(job, self.main_hwnd, crate::app::WM_TRANSLATE_DONE);
                    self.history.clear_staged_ocr();
                    self.cancelled = true;
                    self.close();
                }
            }
            SelectEvent::FormulaOmml => {
                let png = self
                    .ocr
                    .as_ref()
                    .and_then(|o| self.raw_baked_selection(o.sel))
                    .and_then(|pm| crate::output::encode_png(&pm).ok());
                if let Some(png) = png {
                    let job = crate::translate::Job::FormulaOmml(png);
                    crate::translate::spawn(job, self.main_hwnd, crate::app::WM_TRANSLATE_DONE);
                    self.history.clear_staged_ocr();
                    self.cancelled = true;
                    self.close();
                }
            }
            SelectEvent::OpenUrl(url) => {
                crate::app::open::url(&url);
                self.exit_ocr();
            }
            SelectEvent::OpenModels(dir) => {
                let _ = std::fs::create_dir_all(&dir);
                crate::output::quick::open_folder(&dir);
                self.exit_ocr();
            }
            SelectEvent::ApplyTextMarkup(kind) => {
                let (vw, vh) = (self.display.width() as i32, self.display.height() as i32);
                let applied = if let Some(o) = self.ocr.as_ref()
                    && let (OcrState::Ready(ocr_doc), Some(span)) = (&o.view.state, o.view.selection_span())
                {
                    apply_ocr_markup_to_doc(&mut self.doc, ocr_doc, span, o.sel, kind)
                } else {
                    0
                };
                if let Some(o) = self.ocr.as_mut() {
                    o.view.clear_selection();
                    if applied > 0 {
                        o.view.set_flash(kind.flash_message().into());
                    }
                    o.view.layout_bar(o.sel, vw, vh, self.ui);
                }
                if applied > 0 {
                    unsafe {
                        let _ = SetTimer(Some(self.hwnd), TIMER_OCR_FLASH, FLASH_DISMISS_MS, None);
                    }
                }
                self.repaint_ocr_area();
            }
            SelectEvent::UndoMarkup => {
                if self.doc.undo() {
                    let (vw, vh) = (self.display.width() as i32, self.display.height() as i32);
                    if let Some(o) = self.ocr.as_mut() {
                        o.view.set_flash("已撤销标注".into());
                        o.view.layout_bar(o.sel, vw, vh, self.ui);
                    }
                    unsafe {
                        let _ = SetTimer(Some(self.hwnd), TIMER_OCR_FLASH, FLASH_DISMISS_MS, None);
                    }
                    self.repaint_ocr_area();
                }
            }
            SelectEvent::Close => self.exit_ocr(),
        }
    }

    /// 绘制 OCR 原位选字层与浮动操作条（盖在选区与工具栏之上）。
    pub(super) fn draw_ocr_overlay(&mut self) {
        let Some(o) = self.ocr.as_ref() else {
            return;
        };
        let origin = (o.sel.x as f32, o.sel.y as f32);
        select_draw::render(&mut self.display, &o.view, o.sel, origin, 1.0, self.palette, self.ui);
    }

    fn repaint_ocr_area(&mut self) {
        let dirty = {
            let Some(o) = self.ocr.as_mut() else {
                return;
            };
            let mut d = o.sel;
            for r in [o.prev_bar_rect, o.prev_menu_rect, o.view.bar_rect, o.view.menu_rect]
                .into_iter()
                .flatten()
            {
                d = union_rect(Some(d), Some(r)).unwrap_or(d);
            }
            o.prev_bar_rect = o.view.bar_rect;
            o.prev_menu_rect = o.view.menu_rect;
            if let Some(bar) = self.bar.as_ref() {
                d = union_rect(Some(d), Some(bar.rect)).unwrap_or(d);
            }
            d
        };
        self.repaint(expand_rect(dirty, 8));
    }
}

/// 纯函数：将 OCR 选区构造的矢量文字标注平移至覆盖层选区坐标并作为单次撤销事务提交到 `Document`。
fn apply_ocr_markup_to_doc(
    doc: &mut crate::editor::Document,
    ocr_doc: &crate::ocr::OcrDocument,
    span: (crate::ocr::layout::CharPos, crate::ocr::layout::CharPos),
    sel: SelRect,
    kind: TextMarkupKind,
) -> usize {
    let mut objs = markup::build_markup_objects(ocr_doc, span, kind);
    if objs.is_empty() {
        return 0;
    }
    let (dx, dy) = (sel.x as f32, sel.y as f32);
    for obj in &mut objs {
        obj.kind.translate(dx, dy);
    }
    let count = objs.len();
    doc.begin();
    for obj in objs {
        doc.push(obj);
    }
    doc.commit(true);
    count
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ocr::OcrLine;
    use crate::ocr::layout::reconstruct;
    use crate::ocr::rapid::build_char_boxes_weighted;
    use crate::ocr::select::OCR_GLOBAL_TEST_LOCK;
    use crate::settings::tuning::{self, Tuning};

    #[test]
    fn ocr_after_copy_resolves_close_pin_text_and_stay() {
        assert_eq!(
            resolve_ocr_after_copy(false, Some(OcrAfterCopy::Close)),
            OcrAfterCopy::Close
        );
        assert_eq!(
            resolve_ocr_after_copy(true, Some(OcrAfterCopy::Close)),
            OcrAfterCopy::PinText
        );
        assert_eq!(resolve_ocr_after_copy(true, None), OcrAfterCopy::PinText);
        assert_eq!(
            resolve_ocr_after_copy(false, Some(OcrAfterCopy::Stay)),
            OcrAfterCopy::Stay
        );
        // 贴图二次编辑显式关闭 ocr_pin_text 时，即使全局配置是 PinText 也不误贴出
        assert_eq!(
            resolve_ocr_after_copy(false, Some(OcrAfterCopy::PinText)),
            OcrAfterCopy::Close
        );

        assert_eq!(
            decide_after_copy_effect(OcrAfterCopy::Close),
            AfterCopyEffect::CloseOverlay
        );
        assert_eq!(
            decide_after_copy_effect(OcrAfterCopy::PinText),
            AfterCopyEffect::PinTextAndClose
        );
        assert_eq!(decide_after_copy_effect(OcrAfterCopy::Stay), AfterCopyEffect::StayInOcr);
    }

    #[test]
    fn stay_mode_copy_shortcuts_flash_copied_count_while_keeping_view_alive() {
        let _g = OCR_GLOBAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        tuning::set(Tuning::default());

        let bbox = [10.0, 10.0, 160.0, 34.0];
        let line = OcrLine {
            text: "留在选字态".into(),
            quad: [[10.0, 10.0], [160.0, 10.0], [160.0, 34.0], [10.0, 34.0]],
            bbox,
            chars: build_char_boxes_weighted("留在选字态", bbox),
            score: 0.99,
            same_row_as_prev: false,
            row_gap_px: 0.0,
            paragraph: 0,
        };
        let doc = reconstruct(vec![line], vec![], "PP-OCRv5".into(), 10, 200, 60);
        let mut view = OcrView::loading();
        view.apply_outcome(crate::ocr::OcrOutcome::Ready(doc));

        // Ctrl+C、Enter、Shift+C 均触发 Copied 并写入「已复制 N 字」闪现，供 Stay 模式留在选字态展示
        for (vk, ctrl, shift) in [(0x43, true, false), (0x0D, false, false), (0x43, false, true)] {
            assert_eq!(view.on_key(vk, ctrl, shift), SelectEvent::Copied("留在选字态".into()));
            assert_eq!(view.active_flash(), Some("已复制 5 字"));
            assert_eq!(decide_after_copy_effect(OcrAfterCopy::Stay), AfterCopyEffect::StayInOcr);
            assert!(matches!(view.state, OcrState::Ready(_)), "Stay 模式不退出 OCR 态");
        }
    }

    #[test]
    fn overlay_ocr_markup_translates_into_selection_and_undoes_as_single_transaction() {
        let mk = |text: &str, bbox: [f32; 4]| OcrLine {
            text: text.into(),
            quad: [
                [bbox[0], bbox[1]],
                [bbox[2], bbox[1]],
                [bbox[2], bbox[3]],
                [bbox[0], bbox[3]],
            ],
            bbox,
            chars: build_char_boxes_weighted(text, bbox),
            score: 0.99,
            same_row_as_prev: false,
            row_gap_px: 0.0,
            paragraph: 0,
        };
        let ocr_doc = reconstruct(
            vec![
                mk("覆盖层第一行", [10.0, 12.0, 130.0, 34.0]),
                mk("覆盖层第二行", [10.0, 42.0, 130.0, 64.0]),
            ],
            vec![],
            "PP-OCRv5".into(),
            10,
            200,
            100,
        );
        let sel = SelRect {
            x: 300,
            y: 180,
            w: 200,
            h: 100,
        };
        let span = (
            crate::ocr::layout::CharPos { line: 0, ch: 0 },
            crate::ocr::layout::CharPos { line: 1, ch: 6 },
        );
        let mut doc = crate::editor::Document::new();

        // 跨 2 行施加波浪线 -> 精确平移至 (300, 180) 偏移并作为 1 次可撤销事务入栈
        let added = apply_ocr_markup_to_doc(&mut doc, &ocr_doc, span, sel, TextMarkupKind::WavyUnderline);
        assert_eq!(added, 2);
        assert_eq!(doc.objects().len(), 2);
        match doc.objects()[0].kind {
            crate::editor::Kind::Line { from, to, wavy } => {
                assert!(wavy);
                assert!((from.x - 310.0).abs() < 1e-4);
                assert!((to.x - 430.0).abs() < 1e-4);
                assert!((from.y - (180.0 + 33.5)).abs() < 1e-4);
            }
            ref other => panic!("期望平移后的波浪线，实际 {other:?}"),
        }

        // 单次标准 Overlay Ctrl+Z 撤销全部 2 条线，重做可恢复
        assert!(doc.undo());
        assert!(doc.objects().is_empty());
        assert!(doc.redo());
        assert_eq!(doc.objects().len(), 2);
    }
}
