// SPDX-License-Identifier: GPL-3.0-only
//! 贴图窗口内的原位 OCR 选字模式：
//! - 静默直选（PixPin 风格）：贴图后台离线识别，无遮罩无边框干扰，悬停文字切 I-Beam 直接拖选，`Alt+拖动` 始终移窗；
//! - `Shift+C` 一键智能排版复制全文（未识别时自动升格显式识别）；`E` 开关当前贴图直接选字。

mod interaction;
use tiny_skia::Pixmap;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, IDC_ARROW, IDC_IBEAM, KillTimer, LoadCursorW, SetCursor, SetTimer, WM_APP,
};

use crate::ocr::inplace_translate::{self, InplaceJob, InplaceOutcome};
use crate::ocr::markup::{self, GeoOp, TextMarkupKind};
use crate::ocr::select::{OcrState, OcrView, SelectEvent};
use crate::ocr::{self, OcrJob, OcrOutcome, select_draw};
use crate::overlay::geometry::SelRect;
use crate::overlay::ui::Ui;

use super::transform::TransformKind;
use super::window::PinWindow;

/// 贴图窗口后台 OCR 完成消息（wparam = 任务代次 `gen`）。
pub(super) const WM_PIN_OCR_RESULT: u32 = WM_APP + 21;
/// 高位标记：区分 `WM_PIN_OCR_RESULT` 回包来自原位翻译后台任务，避免改动 `pin/wndproc.rs`。
const INPLACE_SEQ_MASK: u64 = 1u64 << 63;
/// 复制成功闪现到期的一次性定时器 ID（2s 后恢复干净画面，待机 0% CPU）。
pub(super) const TIMER_OCR_FLASH: usize = 1002;
const FLASH_DISMISS_MS: u32 = 2050;
/// 给选字操作条留的画布余量（像素）。
const BAR_ROOM: i32 = 2048;

pub(super) struct PinOcr {
    pub(super) view: OcrView,
    pub(super) job: Option<OcrJob>,
    pub(super) inplace_job: Option<InplaceJob>,
    /// 本次 OCR 会话中通过即时标注推入 `PinWindow::annotations` 的每批对象数量（供 `Ctrl+Z` 逐批撤销）。
    pub(super) markup_undo: Vec<usize>,
}

impl PinWindow {
    pub(super) fn ocr_active(&self) -> bool {
        self.ocr.is_some()
    }

    pub(super) fn ocr_active_interactive(&self) -> bool {
        self.ocr.as_ref().is_some_and(|o| !o.view.quiet)
    }

    pub(super) fn is_ocr_quiet(&self) -> bool {
        self.ocr.as_ref().is_some_and(|o| o.view.quiet)
    }

    pub(super) fn ocr_dragging(&self) -> bool {
        self.ocr.as_ref().is_some_and(|o| o.view.is_drag_armed())
    }

    /// 触发贴图显式 OCR：折叠态先展开；若启用了云端直通且为图像贴图则一步直达云端 OCR，
    /// 否则用全分辨率 `self.raw` 跑后台离线识别并显示屏幕可见操作条。
    pub(super) fn show_document(&mut self, doc: ocr::OcrDocument) {
        let mut view = OcrView::loading();
        view.apply_outcome(OcrOutcome::Ready(doc));
        let (_, host, viewport, ui) = self.ocr_metrics();
        view.layout_bar_in_viewport(host, viewport, ui);
        self.ocr = Some(PinOcr {
            view,
            job: None,
            inplace_job: None,
            markup_undo: Vec::new(),
        });
        let _ = self.rebind();
    }

    pub(super) fn start_ocr(&mut self) {
        if self.is_collapsed() {
            self.toggle_collapse();
        }
        self.finalize_preview();
        let mut view = OcrView::loading();
        let (_, visible_host, viewport, ui) = self.ocr_metrics();
        view.layout_bar_in_viewport(visible_host, viewport, ui);
        if let Some(doc) = self.exact_text_document() {
            self.show_document(doc);
            return;
        }
        if !self.private
            && crate::ocr::select::should_direct_cloud_ocr_now()
            && let Some(png) = self.encode_ocr_png()
        {
            self.dispatch_cloud_job(crate::translate::Job::Ocr(png), "正在云端 OCR…");
            return;
        }
        let Some(pm) = self.ocr_source_pixmap() else {
            return;
        };
        let job = ocr::spawn_for_hwnd(pm, self.hwnd(), WM_PIN_OCR_RESULT);
        self.ocr = Some(PinOcr {
            view,
            job: Some(job),
            inplace_job: None,
            markup_undo: Vec::new(),
        });
        let _ = self.rebind();
    }

    /// 静默启动贴图后台直接选字（PixPin 风格）：不重绘无闪烁，识别到文字后可直接悬停拖选。
    /// 若由长截图「识字」触发，直接切入显式交互 OCR 模式。
    pub(super) fn start_quiet_ocr(&mut self) {
        if self.is_collapsed() {
            return;
        }
        // 文本贴图不用识别：字和位置直接取自排版，立刻可选，也不依赖 OCR 模型
        if let Some(doc) = self.exact_text_document() {
            ocr::discard_replies(self.hwnd());
            let mut view = OcrView::loading_quiet();
            view.apply_outcome(OcrOutcome::Ready(doc));
            self.ocr = Some(PinOcr {
                view,
                job: None,
                inplace_job: None,
                markup_undo: Vec::new(),
            });
            return;
        }
        // 仅跳过极小图标；不再以 4096px 截断超长贴图（分片识别保证高分辨率文字清晰度）
        if self.raw.width() < 48 || self.raw.height() < 24 {
            return;
        }
        if ocr::rapid::detect_model_set(&ocr::model_dir()).is_none() {
            return;
        }
        let Some(pm) = self.ocr_source_pixmap() else {
            return;
        };
        let view = OcrView::loading_quiet();
        let job = ocr::spawn_for_hwnd(pm, self.hwnd(), WM_PIN_OCR_RESULT);
        self.ocr = Some(PinOcr {
            view,
            job: Some(job),
            inplace_job: None,
            markup_undo: Vec::new(),
        });
    }

    /// 文本贴图在当前缩放下的可选文字（坐标相对内容区左上角）。
    fn exact_text_document(&self) -> Option<ocr::OcrDocument> {
        let (card, base) = self.text.as_ref()?;
        let scale = self.scale();
        let off = (self.pad as f32 * scale).round() as u32;
        let (vw, vh) = self.virtual_size();
        let w = vw.checked_sub(off * 2)?;
        let h = vh.checked_sub(off * 2)?;
        Some(card.document(base * scale, w, h))
    }

    /// `Shift+C`：已有文字选区时直接复制选区；否则若启用云端 OCR 直通则一步直发云端；
    /// 静默就绪时立即按智能排版复制全文并闪现提示（静默加载中则挂起自动复制）；
    /// 复制选中的文字或全文。仅在本地识别，显式云端入口独立处理。
    pub(super) fn copy_all_or_start_ocr(&mut self) {
        if self.is_collapsed() {
            self.toggle_collapse();
        }
        self.pending_ocr_action = None;
        if self.ocr.is_none() {
            self.start_background_ocr_for_action();
        }
        let Some(o) = self.ocr.as_mut() else { return };
        if matches!(&o.view.state, OcrState::Loading) && o.job.is_some() {
            o.view.defer_copy();
            let _ = self.rebind();
            return;
        }
        let text = if o.view.quiet && o.view.selection_span().is_none() {
            o.view.copy_with_mode(crate::settings::tuning::OcrCopyMode::Smart)
        } else {
            o.view.copy_active_mode()
        };
        if let Some(text) = text {
            o.view.set_flash(format!("已复制 {} 字", text.chars().count()));
            self.handle_ocr_event(SelectEvent::Copied(text));
        } else {
            self.show_toast("未识别到文字");
        }
    }

    /// `O` / `Ctrl+O`：进入或退出显式交互 OCR 模式（静默就绪/识别中直接升格，零重复推理）。
    pub(super) fn toggle_interactive_ocr(&mut self) {
        if self.ocr_active_interactive() {
            self.exit_ocr();
            return;
        }
        if self.is_collapsed() {
            self.toggle_collapse();
        }
        if self.is_ocr_quiet()
            && self
                .ocr
                .as_ref()
                .is_some_and(|o| matches!(o.view.state, OcrState::Ready(_) | OcrState::Loading))
        {
            let (_, visible_host, viewport, ui) = self.ocr_metrics();
            if let Some(o) = self.ocr.as_mut() {
                o.view.quiet = false;
                o.view.layout_bar_in_viewport(visible_host, viewport, ui);
            }
            let _ = self.rebind();
            return;
        }
        self.start_ocr();
    }

    /// 为表格/文档导出按需启动后台静默 OCR（缺模型时给出明确轻提示）。
    pub(super) fn start_background_ocr_for_action(&mut self) {
        if self.is_collapsed() {
            self.toggle_collapse();
        }
        self.finalize_preview();
        if ocr::rapid::detect_model_set(&ocr::model_dir()).is_none() {
            self.pending_ocr_action = None;
            self.show_toast("未检测到离线 OCR 模型");
            return;
        }
        let Some(pm) = self.ocr_source_pixmap() else {
            self.pending_ocr_action = None;
            return;
        };
        let view = OcrView::loading_quiet();
        let job = ocr::spawn_for_hwnd(pm, self.hwnd(), WM_PIN_OCR_RESULT);
        self.ocr = Some(PinOcr {
            view,
            job: Some(job),
            inplace_job: None,
            markup_undo: Vec::new(),
        });
    }

    /// 后台识别线程回包：静默模式无感就绪（空/失败静默丢弃），显式模式刷新操作条并重绘；
    /// 若存在挂起的表格 TSV / 文档 Markdown 导出动作，则在就绪后自动复制并轻提示。
    /// 携带 `INPLACE_SEQ_MASK` 高位标记的回包路由到原位翻译处理分支。
    pub(super) fn on_ocr_reply(&mut self, seq: u64) {
        if seq & INPLACE_SEQ_MASK != 0 {
            self.on_inplace_translate_reply(seq);
            return;
        }
        let Some(outcome) = ocr::take_reply(self.hwnd(), seq) else {
            return;
        };
        let Some(state) = self.ocr.as_mut() else {
            return;
        };
        if state.job.as_ref().is_none_or(|j| j.seq != seq) {
            return;
        }
        state.job = None;
        let pending = self.pending_ocr_action.take();
        if let Some((act, ticket)) = pending {
            match outcome {
                OcrOutcome::Ready(doc) => {
                    state.view.apply_outcome(OcrOutcome::Ready(doc));
                    self.finish_document_copy(act, ticket);
                }
                OcrOutcome::MissingModels(_) => {
                    if self.is_ocr_quiet() {
                        self.ocr = None;
                    }
                    self.show_toast("未检测到离线 OCR 模型");
                }
                OcrOutcome::Failed(msg) => {
                    if self.is_ocr_quiet() {
                        self.ocr = None;
                    }
                    self.show_toast(format!("识别失败：{}", super::tools::truncate_chars(&msg, 20)));
                }
            }
            return;
        }
        if state.view.quiet {
            let had_pending = state.view.pending_copy;
            match outcome {
                OcrOutcome::Ready(doc) if !doc.is_empty() => {
                    state.view.apply_outcome(OcrOutcome::Ready(doc));
                    let pending_ev = state.view.take_pending_copy();
                    if let Some(ev) = pending_ev {
                        self.handle_ocr_event(ev);
                    }
                }
                OcrOutcome::Ready(_) => {
                    self.ocr = None;
                    if had_pending {
                        self.show_toast("未识别到文字");
                    }
                }
                OcrOutcome::MissingModels(_) => {
                    self.ocr = None;
                    if had_pending {
                        self.show_toast("未检测到离线 OCR 模型");
                    }
                }
                OcrOutcome::Failed(msg) => {
                    self.ocr = None;
                    if had_pending {
                        self.show_toast(format!("识别失败：{}", super::tools::truncate_chars(&msg, 20)));
                    }
                }
            }
            return;
        }
        let (_, visible_host, viewport, ui) = self.ocr_metrics();
        let pending_ev = if let Some(state) = self.ocr.as_mut() {
            state.view.apply_outcome(outcome);
            let ev = state.view.take_pending_copy();
            state.view.layout_bar_in_viewport(visible_host, viewport, ui);
            ev
        } else {
            None
        };
        if let Some(ev) = pending_ev {
            self.handle_ocr_event(ev);
        } else {
            let _ = self.rebind();
        }
    }

    /// 复制提示 2 秒到期：停掉一次性定时器并重绘恢复干净贴图。
    pub(super) fn on_ocr_flash_expired(&mut self) {
        self.disarm_ocr_flash_timer();
        if let Some(o) = self.ocr.as_mut()
            && o.view.active_flash().is_none()
        {
            o.view.flash = None;
        }
        let _ = self.rebind();
    }

    /// `E` / 右键开关：已启用（静默或显式）则关闭当前贴图选字；未启用则静默启动直接选字。
    pub(super) fn toggle_ocr(&mut self) {
        if self.ocr_active() {
            self.exit_ocr();
        } else {
            self.start_quiet_ocr();
        }
    }

    /// 静默清除 OCR 状态与在途任务回包（供即将自行 `rebind` 的变换/缩放/重置调用）。
    pub(super) fn clear_ocr(&mut self) {
        self.disarm_ocr_flash_timer();
        self.pending_ocr_action = None;
        if let Some(old) = self.ocr.take() {
            if old.view.is_drag_armed() {
                unsafe {
                    let _ = ReleaseCapture();
                }
            }
            ocr::discard_replies(self.hwnd());
            inplace_translate::discard_replies(self.hwnd());
        }
        // 操作条曾把窗口撑大：马上收回贴图当前窗口视口尺寸（含滚动态外置滑槽），后面按窗口矩形算位置的操作才不会算偏
        let (vw, vh) = self.viewport_window_size();
        if !self.is_collapsed() && (self.dib_w, self.dib_h) != (vw, vh) {
            let _ = self.rebind();
        }
    }

    fn on_inplace_translate_reply(&mut self, seq: u64) {
        let Some(outcome) = inplace_translate::take_reply(self.hwnd(), seq) else {
            return;
        };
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
                let brief = super::tools::truncate_chars(&err, 24);
                state.view.set_inplace_error(format!("原位翻译失败：{brief}"));
            }
        }
        self.arm_ocr_flash_timer();
        let _ = self.rebind();
    }

    fn start_inplace_translate(&mut self) {
        let Some(doc) = self.ocr.as_ref().and_then(|o| match &o.view.state {
            OcrState::Ready(doc) if !doc.paragraphs.is_empty() => Some(doc.clone()),
            _ => None,
        }) else {
            if let Some(o) = self.ocr.as_mut() {
                o.view.set_flash("未识别到可翻译段落".into());
            }
            self.arm_ocr_flash_timer();
            let _ = self.rebind();
            return;
        };
        let Some(cfg) = crate::translate::active_config() else {
            if let Some(o) = self.ocr.as_mut() {
                o.view.set_flash("请先在设置中配置翻译模型".into());
            }
            self.arm_ocr_flash_timer();
            let _ = self.rebind();
            return;
        };
        let Some(base) = self.ocr_source_pixmap() else {
            return;
        };
        let theme_dark = super::theme_palette().bg[0] < 128;
        let job = inplace_translate::spawn_for_hwnd(
            base,
            doc,
            cfg,
            theme_dark,
            self.hwnd(),
            WM_PIN_OCR_RESULT,
            INPLACE_SEQ_MASK,
        );
        if let Some(o) = self.ocr.as_mut() {
            o.inplace_job = Some(job);
            o.view.inplace_loading = true;
        }
        let _ = self.rebind();
    }

    /// 退出 OCR 模式，贴图立刻恢复原样。
    pub(super) fn exit_ocr(&mut self) {
        if self.ocr.is_some() {
            self.clear_ocr();
            let _ = self.rebind();
        }
    }

    fn dispatch_cloud_job(&mut self, job: crate::translate::Job, toast: &str) {
        let Ok(main_hwnd) = (unsafe { FindWindowW(crate::app::WINDOW_CLASS, None) }) else {
            return;
        };
        crate::translate::spawn(job, main_hwnd, crate::app::WM_TRANSLATE_DONE);
        self.exit_ocr();
        self.show_toast(toast);
    }

    /// OCR 与云端视觉识别统一输入：全分辨率无边框内容图（straight RGBA），避免缩小的超长贴图丢失文字清晰度。
    fn ocr_source_pixmap(&self) -> Option<Pixmap> {
        super::scale::unpremultiply_pixmap(&self.raw)
    }

    fn encode_ocr_png(&self) -> Option<Vec<u8>> {
        let pm = self.ocr_source_pixmap()?;
        crate::output::encode_png(&pm).ok()
    }

    fn ocr_coord_mapping(&self) -> ((f32, f32), f32) {
        let s = self.scale();
        let off = (self.pad as f32 * s).round();
        // 文本贴图直接由当前显示尺寸生成字符框（比例 1.0）；图像贴图用全分辨率 `self.raw` 识别后按缩放比映射，
        // 滚动视口下纵坐标同步扣减 `viewport_scroll_y`，确保高亮绘制与鼠标命中精准对齐。
        let map_scale = if self.text.is_some() { 1.0 } else { s };
        compute_ocr_coord_mapping(off, self.viewport_scroll_y(), map_scale)
    }

    /// 选字层布局参数：返回 `(内容矩形, 屏幕可见内容矩形, 可见视口矩形, Ui)`。
    /// 贴图正常尺寸时可向右下扩展透明区放操作条；贴图超长或拖出屏边时，将操作条与提示胶囊夹紧回显示器 `rcWork` 内。
    fn ocr_metrics(&self) -> (SelRect, SelRect, SelRect, Ui) {
        let (vw, vh) = self.viewport_size();
        let sw = vw as i32;
        let sh = vh as i32;
        let off = (self.pad as f32 * self.scale()).round() as i32;
        let dpi = unsafe { GetDpiForWindow(self.hwnd()) };
        let ui = Ui::from_dpi(if dpi == 0 { 96 } else { dpi });
        let (win_origin, work_area) = unsafe {
            use windows::Win32::Graphics::Gdi::{
                GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
            };
            let mut rect = windows::Win32::Foundation::RECT::default();
            let _ = windows::Win32::UI::WindowsAndMessaging::GetWindowRect(self.hwnd(), &mut rect);
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let work = if GetMonitorInfoW(MonitorFromWindow(self.hwnd(), MONITOR_DEFAULTTONEAREST), &mut info).as_bool()
            {
                Some((info.rcWork.left, info.rcWork.top, info.rcWork.right, info.rcWork.bottom))
            } else {
                None
            };
            ((rect.left, rect.top), work)
        };
        let (content_host, visible_host, viewport) = compute_visible_host_and_viewport(
            win_origin,
            (sw, sh),
            off,
            self.viewport_scroll_y(),
            self.virtual_size().1 as i32,
            self.show_border,
            work_area,
        );
        (content_host, visible_host, viewport, ui)
    }
}

/// 将贴图几何变换枚举映射为 `ocr::markup::GeoOp`。
fn geo_op_from_transform(op: TransformKind) -> GeoOp {
    match op {
        TransformKind::RotateCw => GeoOp::RotateCw,
        TransformKind::RotateCcw => GeoOp::RotateCcw,
        TransformKind::FlipH => GeoOp::FlipH,
        TransformKind::FlipV => GeoOp::FlipV,
    }
}

/// 纯函数：从贴图矢量标注列表中弹出最近一批 OCR 即时标注（保留既有历史标注不误删）。
fn pop_markup_undo_batch(annotations: &mut Vec<crate::editor::Object>, undo_stack: &mut Vec<usize>) -> bool {
    let Some(count) = undo_stack.pop() else {
        return false;
    };
    let next_len = annotations.len().saturating_sub(count);
    annotations.truncate(next_len);
    true
}

/// 纯函数：将贴图边框偏移、滚动偏移与缩放系数换算为 OCR 坐标映射 `(origin, scale)`。
fn compute_ocr_coord_mapping(pad_off: f32, scroll_y: i32, map_scale: f32) -> ((f32, f32), f32) {
    ((pad_off, pad_off - scroll_y as f32), map_scale)
}

/// 纯函数：将贴图内容区与显示器工作区 `rcWork` 求交并换算为贴图客户区坐标，
/// 返回 `(content_host, visible_host, viewport)`，供操作条与闪现胶囊始终锚定在屏幕可见范围内。
/// 滚动视口下按 `scroll_y` 与 `full_h` 精确计算可见内容纵坐标范围，仅避让 1px 裁切边线而不误裁顶部/底部真实内容。
fn compute_visible_host_and_viewport(
    win_origin: (i32, i32),
    scaled_size: (i32, i32),
    pad_px: i32,
    scroll_y: i32,
    full_h: i32,
    show_border: bool,
    work_area: Option<(i32, i32, i32, i32)>,
) -> (SelRect, SelRect, SelRect) {
    let (sw, sh) = (scaled_size.0.max(1), scaled_size.1.max(1));
    let full_h = full_h.max(sh);
    let scroll_y = scroll_y.clamp(0, (full_h - sh).max(0));
    let hairline = i32::from(show_border && pad_px > 0);
    let top = (pad_px - scroll_y).max(if scroll_y > 0 { hairline } else { 0 });
    let bot = (full_h - pad_px - scroll_y).min(sh - if scroll_y + sh < full_h { hairline } else { 0 });
    let content_host = SelRect {
        x: pad_px,
        y: top,
        w: (sw - pad_px * 2).max(1),
        h: (bot - top).max(1),
    };
    let Some((wl, wt, wr, wb)) = work_area else {
        let viewport = SelRect {
            x: 0,
            y: 0,
            w: sw,
            h: sh,
        };
        return (content_host, content_host, viewport);
    };
    let (win_left, win_top) = win_origin;
    let vl = wl - win_left;
    let vt = wt - win_top;
    let vr = wr - win_left;
    let vb = wb - win_top;

    let room_w = (vr - sw).clamp(0, BAR_ROOM);
    let room_h = (vb - sh).clamp(0, BAR_ROOM);
    let max_cw = sw + room_w;
    let max_ch = sh + room_h;

    let vx0 = vl.clamp(0, (max_cw - 1).max(0));
    let vy0 = vt.clamp(0, (max_ch - 1).max(0));
    let vx1 = vr.clamp(vx0 + 1, max_cw.max(vx0 + 1));
    let vy1 = vb.clamp(vy0 + 1, max_ch.max(vy0 + 1));
    let viewport = SelRect {
        x: vx0,
        y: vy0,
        w: vx1 - vx0,
        h: vy1 - vy0,
    };

    let ix0 = content_host.x.max(viewport.x);
    let iy0 = content_host.y.max(viewport.y);
    let ix1 = (content_host.x + content_host.w).min(viewport.x + viewport.w);
    let iy1 = (content_host.y + content_host.h).min(viewport.y + viewport.h);
    let visible_host = if ix1 > ix0 && iy1 > iy0 {
        SelRect {
            x: ix0,
            y: iy0,
            w: ix1 - ix0,
            h: iy1 - iy0,
        }
    } else {
        content_host
    };
    (content_host, visible_host, viewport)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_pin_retains_room_below_for_bar() {
        let (content, visible, viewport) =
            compute_visible_host_and_viewport((400, 200), (400, 300), 8, 0, 300, true, Some((0, 0, 1920, 1040)));
        assert_eq!(content, visible);
        assert_eq!(viewport.x, 0);
        assert_eq!(viewport.y, 0);
        assert!(viewport.h > 300, "普通贴图下方应留出画布余量放操作条：{viewport:?}");
    }

    #[test]
    fn tall_pin_clamps_visible_host_and_viewport_to_monitor_work_area() {
        // 800x6000 未启用滚动的超高贴图放在屏幕顶部 y=20，显示器工作区 0..1040
        let (_, visible, viewport) =
            compute_visible_host_and_viewport((300, 20), (800, 6000), 8, 0, 6000, true, Some((0, 0, 1920, 1040)));
        assert_eq!(viewport.y, 0);
        assert_eq!(viewport.h, 1020);
        assert_eq!(visible.y, 8);
        assert_eq!(visible.y + visible.h, 1020);

        // 将同一张超长贴图向上拖 2000px（win_top = -2000），屏幕可见区对应客户区 2000..3040
        let (_, visible_scrolled, viewport_scrolled) =
            compute_visible_host_and_viewport((300, -2000), (800, 6000), 8, 0, 6000, true, Some((0, 0, 1920, 1040)));
        assert_eq!(viewport_scrolled.y, 2000);
        assert_eq!(viewport_scrolled.h, 1040);
        assert_eq!(visible_scrolled.y, 2000);
        assert_eq!(visible_scrolled.y + visible_scrolled.h, 3040);
    }

    #[test]
    fn scrolled_tall_pin_content_host_spans_full_visible_content_without_pad_clip() {
        let work = Some((0, 0, 1920, 1040));
        // 1) 非滚动普通贴图（full_h == sh）：上下各留 pad_px = 12
        let (c_plain, _, _) = compute_visible_host_and_viewport((100, 100), (400, 300), 12, 0, 300, true, work);
        assert_eq!((c_plain.y, c_plain.h), (12, 276));

        // 2) 滚动贴图停在顶部（scroll_y = 0, sh = 800, full_h = 3000, show_border = true）：
        // 顶部保留 pad_px = 12，底部仅避让 1px 裁切边线到 799
        let (c_top, _, _) = compute_visible_host_and_viewport((100, 40), (400, 800), 12, 0, 3000, true, work);
        assert_eq!((c_top.y, c_top.y + c_top.h), (12, 799));

        // 3) 滚动贴图位于中段（scroll_y = 600）：上下均仅避让 1px 裁切边线（1..799），绝不裁掉 12px 真实内容
        let (c_mid, _, _) = compute_visible_host_and_viewport((100, 40), (400, 800), 12, 600, 3000, true, work);
        assert_eq!((c_mid.y, c_mid.y + c_mid.h), (1, 799));

        // 无边框（show_border = false）中段占满整个 0..800 视口
        let (c_mid_noborder, _, _) =
            compute_visible_host_and_viewport((100, 40), (400, 800), 12, 600, 3000, false, work);
        assert_eq!((c_mid_noborder.y, c_mid_noborder.y + c_mid_noborder.h), (0, 800));

        // 4) 滚动贴图滚到底部（scroll_y = 2200）：顶部避让 1px 裁切边线，底部保留 pad_px = 12（1..788）
        let (c_bot, _, _) = compute_visible_host_and_viewport((100, 40), (400, 800), 12, 2200, 3000, true, work);
        assert_eq!((c_bot.y, c_bot.y + c_bot.h), (1, 788));
    }

    #[test]
    fn scrolled_pin_ocr_coord_mapping_aligns_draw_and_hit_testing() {
        let (origin, scale) = compute_ocr_coord_mapping(8.0, 240, 1.0);
        assert_eq!(origin, (8.0, -232.0));
        assert_eq!(scale, 1.0);
        // 原图 y=280 处的文本行在 scroll_y=240 的视口内应绘制于 y = 8 - 240 + 280 = 48
        let client_y = origin.1 + 280.0 * scale;
        assert!((client_y - 48.0).abs() < 1e-4);
        // 反向鼠标命中还原到原图 y=280
        let mapped_y = (client_y - origin.1) / scale;
        assert!((mapped_y - 280.0).abs() < 1e-4);

        // 1.5x 缩放下同样精确对齐
        let (origin_z, scale_z) = compute_ocr_coord_mapping(12.0, 150, 1.5);
        assert_eq!(origin_z, (12.0, -138.0));
        let cy_z = origin_z.1 + 200.0 * scale_z;
        assert!((cy_z - 162.0).abs() < 1e-4);
        assert!(((cy_z - origin_z.1) / scale_z - 200.0).abs() < 1e-4);
    }

    #[test]
    fn markup_undo_batch_pops_lifo_and_preserves_preexisting_annotations() {
        let base_obj = crate::editor::Object {
            kind: crate::editor::Kind::Rect {
                a: crate::editor::Point::new(1.0, 1.0),
                b: crate::editor::Point::new(10.0, 10.0),
                radius: 0.0,
                filled: false,
            },
            style: crate::editor::Style::new([255, 0, 0, 255], 2.0),
        };
        let mut annotations = vec![base_obj.clone()];
        let mut undo_stack = Vec::new();

        // 第 1 批：跨 2 行荧光笔
        let hl = crate::editor::Object {
            kind: crate::editor::Kind::Highlight {
                a: crate::editor::Point::new(5.0, 5.0),
                b: crate::editor::Point::new(50.0, 25.0),
                corner: 3.0,
            },
            style: crate::editor::Style::new([255, 224, 92, 255], 2.0).with_opacity(0.92),
        };
        annotations.push(hl.clone());
        annotations.push(hl.clone());
        undo_stack.push(2);

        // 第 2 批：单行波浪线
        let wavy = crate::editor::Object {
            kind: crate::editor::Kind::Line {
                from: crate::editor::Point::new(5.0, 48.0),
                to: crate::editor::Point::new(90.0, 48.0),
                wavy: true,
            },
            style: crate::editor::Style::new([217, 119, 87, 255], 2.4),
        };
        annotations.push(wavy);
        undo_stack.push(1);
        assert_eq!(annotations.len(), 4);

        // 校验生成的标注对象可经 pin/edit v2 载荷无损往返序列化
        let mut dummy = Pixmap::new(16, 16).unwrap();
        dummy.fill(tiny_skia::Color::from_rgba8(255, 255, 255, 255));
        let encoded = super::super::edit::encode_pin_payload_bytes(&dummy, (10, 20), &annotations).unwrap();
        let decoded = super::super::edit::decode_pin_payload_bytes(&encoded).unwrap();
        assert_eq!(decoded.objects, annotations);

        // 连续两次 Ctrl+Z 严格按批撤销，不伤及原有手绘矩形
        assert!(pop_markup_undo_batch(&mut annotations, &mut undo_stack));
        assert_eq!(annotations.len(), 3);
        assert!(pop_markup_undo_batch(&mut annotations, &mut undo_stack));
        assert_eq!(annotations, vec![base_obj]);
        assert!(!pop_markup_undo_batch(&mut annotations, &mut undo_stack));
    }

    #[test]
    fn rotated_and_tall_sliced_pin_markup_preserves_scroll_zoom_and_alignment() {
        // 1) 几何变换映射覆盖全部 4 种 TransformKind
        assert_eq!(geo_op_from_transform(TransformKind::RotateCw), GeoOp::RotateCw);
        assert_eq!(geo_op_from_transform(TransformKind::RotateCcw), GeoOp::RotateCcw);
        assert_eq!(geo_op_from_transform(TransformKind::FlipH), GeoOp::FlipH);
        assert_eq!(geo_op_from_transform(TransformKind::FlipV), GeoOp::FlipV);

        // 2) 模拟 200x1600 超长贴图（滚动至 scroll_y=400, 视口高 400, 缩放 1.5x -> 虚拟 300x2400）
        //    对 y=500..524 区域施加荧光笔，烘焙后按切片模式重采可见视口，验证缩放/滚动/切片均精确对齐
        let mut clean = Pixmap::new(200, 1600).unwrap();
        clean.fill(tiny_skia::Color::from_rgba8(250, 249, 245, 255));
        let bbox = [20.0, 500.0, 180.0, 524.0];
        let line = ocr::OcrLine {
            text: "超长贴图标注".into(),
            quad: [[20.0, 500.0], [180.0, 500.0], [180.0, 524.0], [20.0, 524.0]],
            bbox,
            chars: ocr::rapid::build_char_boxes_weighted("超长贴图标注", bbox),
            score: 0.99,
            same_row_as_prev: false,
            row_gap_px: 0.0,
            paragraph: 0,
        };
        let doc = ocr::layout::reconstruct(vec![line], vec![], "PP-OCRv5".into(), 10, 200, 1600);
        let span = (
            ocr::layout::CharPos { line: 0, ch: 0 },
            ocr::layout::CharPos { line: 0, ch: 6 },
        );
        let objs = markup::build_markup_objects(&doc, span, TextMarkupKind::Highlight);
        let baked = super::super::tools::bake_clean_with_annotations(&clean, &objs);
        // 1.5x 缩放下原图 y=512 落在虚拟 y=768；当 scroll_y=600, view_h=400 时，落在切片 y=168
        let slice = super::super::scroll::resample_viewport_slice(&baked, 300, 2400, 600, 400, false).unwrap();
        assert_eq!((slice.width(), slice.height()), (300, 400));
        let marked = slice.pixel(150, 168).unwrap();
        assert!(
            marked.blue() < 190 && marked.red() > 235,
            "缩放超长切片视口内应可见荧光笔黄：got={marked:?}"
        );
        let unmarked = slice.pixel(150, 40).unwrap();
        assert_eq!((unmarked.red(), unmarked.green(), unmarked.blue()), (250, 249, 245));
    }
}
