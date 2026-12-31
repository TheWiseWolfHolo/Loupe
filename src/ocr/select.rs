// SPDX-License-Identifier: GPL-3.0-only
//! 截图覆盖层与贴图窗口共用的原位 OCR 选字状态机：
//! - 悬停文字切 I-Beam 光标，拖拽精确按字框选，双击选整行/再双击选整段；
//! - `Ctrl+A` 全选、`Ctrl+C` 按记住格式复制、`Enter` 始终复制、`1/2/3/C/T/F/D` 单键直达、`Esc` 先收菜单再退出；
//! - 浮动 Claude Editorial 分裂主按钮操作条支持切换并跨会话记住主动作。

use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::overlay::geometry::{SelRect, in_rect};
use crate::overlay::ui::Ui;
use crate::settings::tuning::{self, OcrCopyMode, OcrPrimaryAction, Tuning};
use crate::translate::CloudOcrEngine;

use super::columns::{hit_line_index, nearest_char_pos, to_image};
use super::layout::{CharPos, TextFormatOpts, extract_text, format_markdown, format_text};
use super::markup::TextMarkupKind;
use super::{OcrDocument, OcrOutcome};

/// 曼哈顿拖选启动阈值（像素）：读取系统 `SM_CXDRAG` 并保底 4px；单元测试固定 4px。
#[cfg(not(test))]
fn drag_start_threshold() -> i32 {
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXDRAG};
    unsafe { GetSystemMetrics(SM_CXDRAG) }.max(4)
}

#[cfg(test)]
fn drag_start_threshold() -> i32 {
    4
}

/// 触发显式识字时是否应一步直达云端 OCR：
/// 仅当云端 OCR 已配置，且主按钮固定为云端 OCR 或所选云端引擎启用了「识字时默认直通云端」时生效。
pub fn should_direct_cloud_ocr(tuning: &Tuning, engine: CloudOcrEngine, cloud_configured: bool) -> bool {
    if !cloud_configured {
        return false;
    }
    tuning.effective_ocr_primary_action() == OcrPrimaryAction::CloudOcr
        || (engine != CloudOcrEngine::Local && tuning.cloud_ocr_direct)
}

/// 按当前运行时同步的 `Tuning`、`CloudOcrConfig` 与视觉模型状态，判断触发显式识字是否直通云端 OCR：
/// - `Local` 时仅当主按钮钉在 `CloudOcr` 且任意云端通道已配置时直通；
/// - `MistralOcr` / `VisionLlm` 时严格核对所选引擎自身已配置，避免跨引擎误判。
pub fn should_direct_cloud_ocr_now() -> bool {
    let tuning = tuning::get();
    let engine = crate::translate::cloud_ocr_engine();
    let ready = match engine {
        CloudOcrEngine::Local => crate::translate::cloud_ocr_configured(),
        CloudOcrEngine::MistralOcr | CloudOcrEngine::VisionLlm => crate::translate::cloud_ocr_ready_for_engine(engine),
    };
    should_direct_cloud_ocr(&tuning, engine, ready)
}

/// 解析当前状态下真正可执行的主按钮动作：
/// 若记住的 AI 动作当前未配置（例如移除了密钥），自动回退到记住的复制格式。
pub fn resolve_primary_action(
    tuning: &Tuning,
    doc_non_empty: bool,
    cloud_ocr_ready: bool,
    translate_ready: bool,
) -> OcrPrimaryAction {
    let pref = tuning.effective_ocr_primary_action();
    let fallback_copy = tuning.effective_ocr_copy_mode().primary_action();
    let available = match pref {
        OcrPrimaryAction::CopySmart | OcrPrimaryAction::CopyRaw | OcrPrimaryAction::CopyMarkdown => doc_non_empty,
        OcrPrimaryAction::CloudOcr => cloud_ocr_ready,
        OcrPrimaryAction::Translate | OcrPrimaryAction::Formula | OcrPrimaryAction::Document => translate_ready,
    };
    if available {
        return pref;
    }
    fallback_copy
}

/// 浮动操作条上的按钮类型。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BarButton {
    /// 左侧分裂主按钮（点击直接执行主动作或复制选区）。
    Primary,
    /// 分裂主按钮右侧 `▾` 下拉触发区。
    PrimaryMenu,
    /// 中间无边框快捷「复制」（当主按钮切到模型动作时出现，使用记住的复制格式）。
    Copy,
    /// 选中文本即时荧光笔高亮。
    MarkupHighlight,
    /// 选中文本即时波浪线。
    MarkupWavy,
    /// 选中文本即时直线下划线。
    MarkupUnderline,
    /// 选中文本即时删除线。
    MarkupStrike,
    CopyTable,
    CloudOcr,
    Translate,
    /// 原位翻译已生成后的瞬切胶囊（「原文 / 译文」零开销秒切）。
    ToggleInplace,
    Formula,
    Document,
    OpenUrl,
    OpenModels,
    Close,
}

/// `▾` 分裂下拉菜单中的可选项。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MenuAction {
    CopySmart,
    CopyRaw,
    CopyMarkdown,
    CopyTable,
    CyclePunctuation,
    ToggleStripSpaces,
    CloudOcr,
    Translate,
    InplaceTranslate,
    Formula,
    FormulaOmml,
    Document,
}

/// 下拉菜单单行命中几何与元数据。
#[derive(Clone, Copy, Debug)]
pub struct MenuItemHit {
    pub rect: SelRect,
    pub action: MenuAction,
    pub label: &'static str,
    pub shortcut: &'static str,
    pub active: bool,
}

/// OCR 覆盖视图状态。
#[derive(Clone, Debug)]
pub enum OcrState {
    Loading,
    Ready(OcrDocument),
    MissingModels(PathBuf),
    Failed(String),
}

/// 交互事件返回值（供宿主执行剪贴板写入、打开链接或退出 OCR 模式）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SelectEvent {
    None,
    /// 未命中文字或操作条（贴图窗口可据此继续拖动窗口）。
    PassThrough,
    Redraw,
    Copied(String),
    /// 导出表格 TSV（由宿主传入源 `Pixmap` 进行像素框线检测后再写入剪贴板）。
    CopyTable,
    /// 把这段文字送去翻译。
    Translate(String),
    /// 看图直译（1 次视觉模型调用直接把图翻译成目标语言）。
    TranslateImage,
    /// 原位翻译（批量翻译当前文档全部段落并直接覆写绘制在原图位置）。
    InplaceTranslate,
    /// 云端 OCR（调用已配置的视觉模型或 Mistral OCR 提取文字）。
    CloudOcr,
    /// 把选区图片送去识别：`true` 为公式转 LaTeX，`false` 为文档转 Markdown。
    Vision(bool),
    /// 识别公式并转为 Microsoft Word / WPS 原生可编辑 OMML XML 写入剪贴板。
    FormulaOmml,
    OpenUrl(String),
    OpenModels(PathBuf),
    /// 对当前选中 OCR 文字一键施加矢量标注（荧光笔 / 波浪线 / 下划线 / 删除线）。
    ApplyTextMarkup(TextMarkupKind),
    /// 撤销最近一次 OCR 即时标注（`Ctrl+Z`）。
    UndoMarkup,
    Close,
}

impl SelectEvent {
    pub(crate) fn uses_network(&self) -> bool {
        matches!(
            self,
            Self::Translate(_)
                | Self::TranslateImage
                | Self::InplaceTranslate
                | Self::CloudOcr
                | Self::Vision(_)
                | Self::FormulaOmml
        )
    }
}

/// 共享原位 OCR 交互视图。
pub struct OcrView {
    pub state: OcrState,
    /// 静默模式（贴图自动直选）：无选区且无提示时完全不绘制遮罩、行框或操作条。
    pub quiet: bool,
    pub anchor: Option<CharPos>,
    pub cursor: Option<CharPos>,
    pub dragging: bool,
    /// 左键按下在文字行上时的待启拖起点（客户区像素坐标 + 命中字符位置），
    /// 超过曼哈顿拖选阈值后才正式置 `dragging = true`，防止单击/双击 1-2px 抖动误选单字。
    drag_pending: Option<((i32, i32), CharPos)>,
    /// 后台识别中（`Loading`）时用户已按 `Ctrl+C` / `Enter` / `Shift+C` 挂起复制，结果就绪后立即执行。
    pub pending_copy: bool,
    copy_ticket: Option<crate::output::clipboard::CopyTicket>,
    /// 是否合并段落软换行（随记住的复制格式同步）。
    pub smart_wrap: bool,
    /// 已生成的原位译文叠加图层（与源识别图同分辨率，切换「原文 / 译文」零额外 API 调用）。
    pub inplace_overlay: Option<tiny_skia::Pixmap>,
    /// 当前是否显示原位译文叠加层（`false` 显示原文，`true` 显示译文）。
    pub inplace_visible: bool,
    /// 原位翻译后台请求是否进行中。
    pub inplace_loading: bool,
    pub hover_btn: Option<BarButton>,
    pub hover_menu: Option<MenuAction>,
    pub hover_text: bool,
    /// `▾` 分裂下拉菜单是否展开。
    pub menu_open: bool,
    /// 短暂内联反馈（例如 `"已复制 28 字"`）。
    pub flash: Option<(String, Instant)>,
    /// 浮动操作条整体矩形（画布坐标）。
    pub bar_rect: Option<SelRect>,
    /// 分裂主按钮完整外框（绘制统一填充、内部细线与滚轮悬停检测用）。
    pub primary_group_rect: Option<SelRect>,
    /// 操作条内各分组间 1px 竖向细线 x 坐标。
    pub bar_dividers: Vec<i32>,
    /// 操作条按钮命中区与文案。
    pub bar_hits: Vec<(SelRect, BarButton, &'static str)>,
    /// 右侧等宽状态文本槽位（画布坐标）。
    pub status_rect: Option<SelRect>,
    /// 下拉菜单整体矩形（画布坐标）。
    pub menu_rect: Option<SelRect>,
    /// 下拉菜单行命中区。
    pub menu_hits: Vec<MenuItemHit>,
    /// 下拉菜单内 1px 横向分隔线 y 坐标。
    pub menu_dividers: Vec<i32>,
}

impl OcrView {
    pub fn loading() -> Self {
        let copy_mode = tuning::get().effective_ocr_copy_mode();
        Self {
            state: OcrState::Loading,
            quiet: false,
            anchor: None,
            cursor: None,
            dragging: false,
            drag_pending: None,
            pending_copy: false,
            copy_ticket: None,
            smart_wrap: copy_mode != OcrCopyMode::Raw,
            inplace_overlay: None,
            inplace_visible: false,
            inplace_loading: false,
            hover_btn: None,
            hover_menu: None,
            hover_text: false,
            menu_open: false,
            flash: None,
            bar_rect: None,
            primary_group_rect: None,
            bar_dividers: Vec::new(),
            bar_hits: Vec::new(),
            status_rect: None,
            menu_rect: None,
            menu_hits: Vec::new(),
            menu_dividers: Vec::new(),
        }
    }

    pub fn loading_quiet() -> Self {
        let mut v = Self::loading();
        v.quiet = true;
        v
    }

    /// 当前是否处于拖选或已落点待启拖（供贴图窗口配对 `SetCapture` / `ReleaseCapture`）。
    pub fn is_drag_armed(&self) -> bool {
        self.dragging || self.drag_pending.is_some()
    }

    /// 当前是否需要叠加绘制 OCR 视觉层：显式模式始终绘制；静默模式仅在有选区、原位译文、待自动复制或短暂提示时绘制。
    pub fn should_render(&self) -> bool {
        !self.quiet
            || self.selection_span().is_some()
            || self.active_flash().is_some()
            || self.pending_copy
            || self.inplace_visible
            || self.inplace_loading
    }

    /// 是否已有缓存好的原位译文图层。
    pub fn has_inplace_translation(&self) -> bool {
        self.inplace_overlay.is_some()
    }

    /// 在「原文」与「原位译文」之间零开销瞬切；无缓存译文时返回 `false`。
    pub fn toggle_inplace_view(&mut self) -> bool {
        if self.inplace_overlay.is_none() {
            return false;
        }
        self.inplace_visible = !self.inplace_visible;
        true
    }

    /// 写入原位译文图层并立即切到译文态。
    pub fn set_inplace_translation(&mut self, overlay: tiny_skia::Pixmap) {
        self.inplace_loading = false;
        self.inplace_overlay = Some(overlay);
        self.inplace_visible = true;
        self.set_flash("原位翻译完成".into());
    }

    /// 原位翻译失败时清理加载态并给出轻提示。
    pub fn set_inplace_error(&mut self, msg: String) {
        self.inplace_loading = false;
        self.set_flash(msg);
    }

    /// 清空已缓存的原位译文图层与加载状态。
    pub fn clear_inplace_translation(&mut self) {
        self.inplace_overlay = None;
        self.inplace_visible = false;
        self.inplace_loading = false;
    }

    /// 清空浮动操作条与下拉菜单布局（静默模式退出选区或隐藏操作条时避免残余命中）。
    pub fn clear_bar_layout(&mut self) {
        self.bar_rect = None;
        self.primary_group_rect = None;
        self.bar_dividers.clear();
        self.bar_hits.clear();
        self.status_rect = None;
        self.hover_btn = None;
        self.menu_open = false;
        self.clear_menu_layout();
    }

    pub fn clear_menu_layout(&mut self) {
        self.menu_rect = None;
        self.menu_hits.clear();
        self.menu_dividers.clear();
        self.hover_menu = None;
    }

    pub fn apply_outcome(&mut self, outcome: OcrOutcome) {
        self.anchor = None;
        self.cursor = None;
        self.dragging = false;
        self.drag_pending = None;
        self.menu_open = false;
        self.clear_menu_layout();
        self.clear_inplace_translation();
        if !matches!(outcome, OcrOutcome::Ready(_)) {
            self.cancel_copy();
        }
        self.state = match outcome {
            OcrOutcome::Ready(doc) => OcrState::Ready(doc),
            OcrOutcome::MissingModels(dir) => OcrState::MissingModels(dir),
            OcrOutcome::Failed(msg) => OcrState::Failed(msg),
        };
    }

    /// 若加载期间已挂起复制（`pending_copy`），在结果就绪后消费并立即生成 `SelectEvent::Copied`。
    pub fn take_pending_copy(&mut self) -> Option<SelectEvent> {
        if !self.pending_copy {
            return None;
        }
        self.pending_copy = false;
        let mode = self.active_copy_mode();
        match self.execute_copy_mode(mode) {
            SelectEvent::None => None,
            ev => Some(ev),
        }
    }

    pub fn wants_ibeam(&self) -> bool {
        !self.menu_open && (self.hover_text || self.dragging || self.drag_pending.is_some())
    }

    /// 收起当前选区（连同正在进行的拖选）。
    pub fn clear_selection(&mut self) {
        self.anchor = None;
        self.cursor = None;
        self.dragging = false;
        self.drag_pending = None;
    }

    pub fn set_flash(&mut self, msg: String) {
        self.flash = Some((msg, Instant::now()));
    }

    pub fn active_flash(&self) -> Option<&str> {
        let (msg, at) = self.flash.as_ref()?;
        (at.elapsed() < Duration::from_secs(2)).then_some(msg.as_str())
    }

    /// 规范化后的选中区间 `(start <= end)`；空选区返回 `None`。
    pub fn selection_span(&self) -> Option<(CharPos, CharPos)> {
        let (a, b) = (self.anchor?, self.cursor?);
        if a == b {
            return None;
        }
        Some(if a <= b { (a, b) } else { (b, a) })
    }

    /// 当前应复制的文本：有拖选则只复制选中部分，否则复制全文。
    pub fn copy_text(&self) -> Option<String> {
        let OcrState::Ready(doc) = &self.state else {
            return None;
        };
        if doc.is_empty() {
            return None;
        }
        let text = extract_text(doc, self.selection_span(), self.smart_wrap);
        (!text.is_empty()).then_some(text)
    }

    fn active_copy_mode(&self) -> OcrCopyMode {
        if self.quiet {
            if self.smart_wrap {
                OcrCopyMode::Smart
            } else {
                OcrCopyMode::Raw
            }
        } else {
            tuning::get().effective_ocr_copy_mode()
        }
    }

    /// 按指定复制格式导出选区或全文（自动应用当前标点规范化与去空格偏好）。
    pub fn copy_with_mode(&self, mode: OcrCopyMode) -> Option<String> {
        let OcrState::Ready(doc) = &self.state else {
            return None;
        };
        if doc.is_empty() {
            return None;
        }
        let prefs = tuning::get();
        let opts = TextFormatOpts {
            smart_merge: mode != OcrCopyMode::Raw,
            punctuation: prefs.ocr_punctuation,
            strip_line_breaks: false,
            strip_spaces: prefs.ocr_strip_spaces,
        };
        if self.selection_span().is_some() {
            let text = format_text(doc, self.selection_span(), opts);
            return (!text.is_empty()).then_some(text);
        }
        match mode {
            OcrCopyMode::Smart | OcrCopyMode::Raw => {
                let text = format_text(doc, None, opts);
                (!text.is_empty()).then_some(text)
            }
            OcrCopyMode::Markdown => self
                .copy_markdown()
                .map(|md| format_markdown(&md, opts.punctuation, opts.strip_spaces))
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    let text = format_text(
                        doc,
                        None,
                        TextFormatOpts {
                            smart_merge: true,
                            ..opts
                        },
                    );
                    (!text.is_empty()).then_some(text)
                }),
        }
    }

    /// 按当前记住的复制格式导出选区或全文。
    pub fn copy_active_mode(&self) -> Option<String> {
        self.copy_with_mode(self.active_copy_mode())
    }

    /// 带排版的文字：没有选区时是整篇的 Markdown，有选区时是选中的文字。
    pub fn structured_text(&self) -> Option<String> {
        if self.selection_span().is_none()
            && let Some(md) = self.copy_markdown()
        {
            return Some(md);
        }
        self.copy_text()
    }

    /// 按指定标点/排版选项导出当前选中文本或全文。
    pub fn copy_formatted(&self, opts: TextFormatOpts) -> Option<String> {
        let OcrState::Ready(doc) = &self.state else {
            return None;
        };
        if doc.is_empty() {
            return None;
        }
        let text = format_text(doc, self.selection_span(), opts);
        (!text.is_empty()).then_some(text)
    }

    /// 若当前文档可识别为表格，导出 TSV 供直接粘贴到 Excel / WPS。
    pub fn copy_table_tsv(&self) -> Option<String> {
        let OcrState::Ready(doc) = &self.state else {
            return None;
        };
        doc.copy_table_tsv()
    }

    /// 结合可选原图像素框线导出表格 TSV，并设置内联复制提示。
    pub fn copy_table_tsv_with_pixmap(&mut self, pixmap: Option<&tiny_skia::Pixmap>) -> Option<String> {
        let OcrState::Ready(doc) = &self.state else {
            return None;
        };
        let grid = match pixmap {
            Some(pm) => doc.extract_table_with_pixmap(pm),
            None => doc.extract_table(),
        }?;
        let tsv = grid.to_tsv();
        self.set_flash(format!("已复制表格 ({}×{})", grid.rows, grid.cols));
        Some(tsv)
    }

    /// 将当前文档导出为结构化 Markdown。
    pub fn copy_markdown(&self) -> Option<String> {
        let OcrState::Ready(doc) = &self.state else {
            return None;
        };
        if doc.is_empty() {
            return None;
        }
        let md = doc.copy_markdown();
        (!md.is_empty()).then_some(md)
    }

    /// 计算浮动操作条在画布中的位置与各按钮命中区（实现在 `select_draw`）。
    pub fn layout_bar(&mut self, host: SelRect, canvas_w: i32, canvas_h: i32, ui: Ui) {
        super::select_draw::layout_bar(self, host, canvas_w, canvas_h, ui);
    }

    /// 在指定可见视口内计算浮动操作条的位置与各按钮命中区（贴图超长时不落出屏幕工作区）。
    pub fn layout_bar_in_viewport(&mut self, host: SelRect, viewport: SelRect, ui: Ui) {
        super::select_draw::layout_bar_in_viewport(self, host, viewport, ui);
    }

    /// 当前浮动条应显示的主动作（已按配置与识别结果自动回退）。
    pub(crate) fn resolved_primary(&self) -> OcrPrimaryAction {
        let doc_non_empty = matches!(&self.state, OcrState::Ready(doc) if !doc.is_empty());
        let cloud_ocr_ready = !self.quiet && crate::translate::cloud_ocr_configured();
        let translate_ready = !self.quiet && crate::translate::available();
        resolve_primary_action(&tuning::get(), doc_non_empty, cloud_ocr_ready, translate_ready)
    }

    pub fn status_text(&self) -> String {
        if self.inplace_loading {
            return "正在原位翻译…".into();
        }
        if let Some(msg) = self.active_flash() {
            return msg.to_string();
        }
        if self.quiet {
            if self.pending_copy && matches!(self.state, OcrState::Loading) {
                return "识别中 · 完成后复制…".into();
            }
            return String::new();
        }
        match &self.state {
            OcrState::Loading => {
                if self.pending_copy {
                    "识别中 · 完成后复制…".into()
                } else {
                    "正在识别文字…".into()
                }
            }
            OcrState::Ready(doc) => {
                if doc.is_empty() {
                    "未识别到文字".into()
                } else if doc.lines.is_empty() {
                    if !doc.qrs.is_empty() && !doc.barcodes.is_empty() {
                        format!(
                            "二维码 ×{} · 条码 ×{} · {}ms",
                            doc.qrs.len(),
                            doc.barcodes.len(),
                            doc.elapsed_ms
                        )
                    } else if !doc.barcodes.is_empty() {
                        format!("条码 ×{} · {}ms", doc.barcodes.len(), doc.elapsed_ms)
                    } else {
                        format!("二维码 ×{} · {}ms", doc.qrs.len(), doc.elapsed_ms)
                    }
                } else {
                    format!("{} · {}ms · {}行", doc.engine, doc.elapsed_ms, doc.lines.len())
                }
            }
            OcrState::MissingModels(_) => "未检测到离线 OCR 模型".into(),
            OcrState::Failed(msg) => msg.clone(),
        }
    }

    /// 鼠标滚轮悬停在分裂主按钮上时，平滑轮换三种复制格式（排版 / 原样 / Markdown）并立即持久化。
    pub fn on_mouse_wheel(&mut self, x: i32, y: i32, delta: i16) -> bool {
        if self.quiet || !self.should_render() || delta == 0 || !matches!(self.state, OcrState::Ready(_)) {
            return false;
        }
        let Some(group) = self.primary_group_rect else {
            return false;
        };
        if !in_rect(group, x, y) {
            return false;
        }
        let step = if delta < 0 { 1 } else { -1 };
        let next = tuning::get().effective_ocr_copy_mode().cycle(step);
        self.smart_wrap = next != OcrCopyMode::Raw;
        tuning::update_ocr_prefs(next.primary_action(), next);
        true
    }

    pub fn on_mouse_move(&mut self, x: i32, y: i32, origin: (f32, f32), scale: f32) -> bool {
        let mut dirty = false;
        if self.menu_open {
            let new_menu = self.menu_hits.iter().find(|m| in_rect(m.rect, x, y)).map(|m| m.action);
            if new_menu != self.hover_menu {
                self.hover_menu = new_menu;
                dirty = true;
            }
        }
        let new_btn = if self.should_render() {
            self.bar_hits
                .iter()
                .find(|(r, _, _)| in_rect(*r, x, y))
                .map(|(_, b, _)| *b)
        } else {
            None
        };
        if new_btn != self.hover_btn {
            self.hover_btn = new_btn;
            dirty = true;
        }
        if self.menu_open {
            self.hover_text = false;
            return dirty;
        }
        let (ix, iy) = to_image(x, y, origin, scale);
        if !self.dragging
            && let Some(((sx, sy), start_pos)) = self.drag_pending
            && (x - sx).abs() + (y - sy).abs() >= drag_start_threshold()
        {
            self.dragging = true;
            self.drag_pending = None;
            self.anchor = Some(start_pos);
            self.cursor = Some(start_pos);
            dirty = true;
        }
        if self.dragging
            && let OcrState::Ready(doc) = &self.state
            && let Some(pos) = nearest_char_pos(&doc.lines, ix, iy)
            && self.cursor != Some(pos)
        {
            self.cursor = Some(pos);
            dirty = true;
        }
        let over_text = new_btn.is_none()
            && match &self.state {
                OcrState::Ready(doc) => hit_line_index(&doc.lines, ix, iy).is_some(),
                _ => false,
            };
        if over_text != self.hover_text {
            self.hover_text = over_text;
        }
        dirty
    }

    pub fn on_lbutton_down(&mut self, x: i32, y: i32, origin: (f32, f32), scale: f32) -> SelectEvent {
        // 下拉菜单展开时优先处理菜单内点击或点击外部收起菜单（不穿透退出 OCR）
        if self.menu_open {
            if let Some(action) = self.menu_hits.iter().find(|m| in_rect(m.rect, x, y)).map(|m| m.action) {
                return self.activate_menu_action(action);
            }
            if self
                .bar_hits
                .iter()
                .any(|(r, b, _)| *b == BarButton::PrimaryMenu && in_rect(*r, x, y))
            {
                self.menu_open = false;
                self.clear_menu_layout();
                return SelectEvent::Redraw;
            }
            self.menu_open = false;
            self.clear_menu_layout();
            return SelectEvent::Redraw;
        }

        if self.should_render()
            && let Some((_, btn, _)) = self.bar_hits.iter().find(|(r, _, _)| in_rect(*r, x, y))
        {
            return self.activate_button(*btn);
        }
        let (ix, iy) = to_image(x, y, origin, scale);
        let had_sel = self.selection_span().is_some();
        if let OcrState::Ready(doc) = &self.state
            && hit_line_index(&doc.lines, ix, iy).is_some()
            && let Some(pos) = nearest_char_pos(&doc.lines, ix, iy)
        {
            self.anchor = None;
            self.cursor = None;
            self.dragging = false;
            self.drag_pending = Some(((x, y), pos));
            return if had_sel {
                SelectEvent::Redraw
            } else {
                SelectEvent::None
            };
        }
        self.anchor = None;
        self.cursor = None;
        self.dragging = false;
        self.drag_pending = None;
        if had_sel {
            return SelectEvent::Redraw;
        }
        SelectEvent::PassThrough
    }

    pub fn on_lbutton_up(&mut self) -> bool {
        let was_pending = self.drag_pending.take().is_some();
        if self.dragging {
            self.dragging = false;
            if self.selection_span().is_none() {
                self.anchor = None;
                self.cursor = None;
            }
            return true;
        }
        was_pending
    }

    /// 双击某行：先选整行；若整行已选中则扩选至整段。
    pub fn on_dblclick(&mut self, x: i32, y: i32, origin: (f32, f32), scale: f32) -> SelectEvent {
        self.drag_pending = None;
        if self.menu_open {
            self.menu_open = false;
            self.clear_menu_layout();
            return SelectEvent::Redraw;
        }
        let (ix, iy) = to_image(x, y, origin, scale);
        let OcrState::Ready(doc) = &self.state else {
            return SelectEvent::None;
        };
        let Some(li) = hit_line_index(&doc.lines, ix, iy) else {
            return SelectEvent::None;
        };
        let line_start = CharPos { line: li, ch: 0 };
        let line_end = CharPos {
            line: li,
            ch: doc.lines[li].chars.len(),
        };
        if self.selection_span() == Some((line_start, line_end))
            && let Some(para) = doc.paragraphs.get(doc.lines[li].paragraph)
            && let (Some(&first), Some(&last)) = (para.lines.first(), para.lines.last())
        {
            self.anchor = Some(CharPos { line: first, ch: 0 });
            self.cursor = Some(CharPos {
                line: last,
                ch: doc.lines[last].chars.len(),
            });
        } else {
            self.anchor = Some(line_start);
            self.cursor = Some(line_end);
        }
        self.dragging = false;
        SelectEvent::Redraw
    }
}

mod actions;

#[cfg(test)]
pub(crate) static OCR_GLOBAL_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ocr::OcrLine;
    use crate::ocr::layout::reconstruct;
    use crate::ocr::rapid::build_char_boxes_weighted;

    fn sample_doc() -> OcrDocument {
        let bbox = [20.0, 20.0, 140.0, 44.0];
        let line = OcrLine {
            text: "你好Loupe".into(),
            quad: [[20.0, 20.0], [140.0, 20.0], [140.0, 44.0], [20.0, 44.0]],
            bbox,
            chars: build_char_boxes_weighted("你好Loupe", bbox),
            score: 0.99,
            same_row_as_prev: false,
            row_gap_px: 0.0,
            paragraph: 0,
        };
        reconstruct(vec![line], vec![], "test".into(), 12, 200, 80)
    }

    fn two_line_doc() -> OcrDocument {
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
        reconstruct(
            vec![
                mk("第一行内容", [10.0, 10.0, 140.0, 28.0]),
                mk("第二行内容", [10.0, 32.0, 140.0, 50.0]),
            ],
            vec![],
            "PP-OCRv5".into(),
            16,
            240,
            100,
        )
    }

    #[test]
    fn quiet_view_renders_only_with_selection_or_flash() {
        let _g = OCR_GLOBAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        tuning::set(Tuning::default());
        let mut v = OcrView::loading_quiet();
        assert!(v.quiet);
        assert!(!v.should_render());

        v.apply_outcome(OcrOutcome::Ready(sample_doc()));
        assert!(!v.should_render());

        assert_eq!(v.on_key(0x1B, false, false), SelectEvent::None);
        assert_eq!(v.on_key(0x43, true, false), SelectEvent::None);

        // Ctrl+A 选中全文后才渲染；首次 Esc 清选区而不关闭贴图
        assert_eq!(v.on_key(0x41, true, false), SelectEvent::Redraw);
        assert!(v.should_render());
        assert_eq!(v.on_key(0x43, true, false), SelectEvent::Copied("你好Loupe".into()));
        assert_eq!(v.on_key(0x1B, false, false), SelectEvent::Redraw);
        assert!(v.selection_span().is_none());
        // 复制闪现期间仍需要渲染提示，之后再 Esc 返回 None 交给贴图关闭
        assert!(v.should_render());
        assert_eq!(v.on_key(0x1B, false, false), SelectEvent::None);
    }

    #[test]
    fn quiet_click_outside_clears_selection_then_passes_through() {
        let mut v = OcrView::loading_quiet();
        v.apply_outcome(OcrOutcome::Ready(sample_doc()));
        // 无选区点空白直接 PassThrough 拖动贴图
        assert_eq!(v.on_lbutton_down(180, 70, (0.0, 0.0), 1.0), SelectEvent::PassThrough);
        // 选中文字后点空白先清选区，再次点空白 PassThrough
        assert_eq!(v.on_key(0x41, true, false), SelectEvent::Redraw);
        assert_eq!(v.on_lbutton_down(180, 70, (0.0, 0.0), 1.0), SelectEvent::Redraw);
        assert!(v.selection_span().is_none());
        assert_eq!(v.on_lbutton_down(180, 70, (0.0, 0.0), 1.0), SelectEvent::PassThrough);
    }

    #[test]
    fn view_helpers_copy_table_markdown_and_formatted() {
        let _g = OCR_GLOBAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        tuning::set(Tuning::default());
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
        let doc = reconstruct(
            vec![
                mk("列A", [10.0, 10.0, 60.0, 28.0]),
                mk("列B", [120.0, 10.0, 170.0, 28.0]),
                mk("值1", [10.0, 44.0, 60.0, 62.0]),
                mk("值2", [120.0, 44.0, 170.0, 62.0]),
            ],
            vec![],
            "test".into(),
            8,
            240,
            100,
        );
        let mut v = OcrView::loading();
        v.apply_outcome(OcrOutcome::Ready(doc));
        assert_eq!(v.copy_table_tsv().as_deref(), Some("列A\t列B\n值1\t值2"));
        assert!(v.copy_markdown().unwrap().contains("| 列A | 列B |"));
        assert_eq!(v.activate_button(BarButton::CopyTable), SelectEvent::CopyTable);
        assert_eq!(
            v.copy_table_tsv_with_pixmap(None).as_deref(),
            Some("列A\t列B\n值1\t值2")
        );
        assert_eq!(v.active_flash(), Some("已复制表格 (2×2)"));
    }

    #[test]
    fn cloud_ocr_and_translate_button_dispatch() {
        let mut v = OcrView::loading();
        v.apply_outcome(OcrOutcome::Ready(sample_doc()));
        assert_eq!(v.activate_button(BarButton::CloudOcr), SelectEvent::CloudOcr);

        // 选中特定片段时翻译应发送选中文本
        v.anchor = Some(CharPos { line: 0, ch: 0 });
        v.cursor = Some(CharPos { line: 0, ch: 2 });
        assert_eq!(
            v.activate_button(BarButton::Translate),
            SelectEvent::Translate("你好".into())
        );

        // 未识别到文字不能将文字翻译变成图片请求
        let empty_doc = reconstruct(vec![], vec![], "test".into(), 5, 200, 80);
        v.apply_outcome(OcrOutcome::Ready(empty_doc));
        assert_eq!(v.activate_button(BarButton::Translate), SelectEvent::Redraw);
    }

    #[test]
    fn single_key_shortcuts_menu_esc_and_wheel_cycling() {
        let _g = OCR_GLOBAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        tuning::set(Tuning::default());
        let tr = crate::translate::TranslateConfig {
            model: "gpt-4o-mini".into(),
            ..Default::default()
        };
        crate::translate::set_config(&tr);
        let cloud = crate::translate::CloudOcrConfig {
            engine: CloudOcrEngine::VisionLlm,
            ..Default::default()
        };
        crate::translate::set_cloud_ocr_config(&cloud);

        let mut v = OcrView::loading();
        v.apply_outcome(OcrOutcome::Ready(two_line_doc()));
        let host = SelRect {
            x: 20,
            y: 20,
            w: 500,
            h: 200,
        };
        v.layout_bar(host, 800, 600, Ui::from_dpi(96));

        // 1 / 2 / 3 切换并立即复制
        assert_eq!(
            v.on_key(0x32, false, false),
            SelectEvent::Copied("第一行内容\n第二行内容".into())
        );
        assert_eq!(tuning::get().effective_ocr_primary_action(), OcrPrimaryAction::CopyRaw);
        assert_eq!(tuning::get().effective_ocr_copy_mode(), OcrCopyMode::Raw);

        assert_eq!(
            v.on_key(0x31, false, false),
            SelectEvent::Copied("第一行内容第二行内容".into())
        );
        assert_eq!(
            tuning::get().effective_ocr_primary_action(),
            OcrPrimaryAction::CopySmart
        );

        let md_ev = v.on_key(0x33, false, false);
        assert!(matches!(md_ev, SelectEvent::Copied(_)));
        assert_eq!(
            tuning::get().effective_ocr_primary_action(),
            OcrPrimaryAction::CopyMarkdown
        );

        // C / T / F / D 单键直达不覆盖记住的主按钮
        assert_eq!(v.on_key(0x43, false, false), SelectEvent::CloudOcr);
        assert!(matches!(v.on_key(0x54, false, false), SelectEvent::Translate(_)));
        assert_eq!(v.on_key(0x46, false, false), SelectEvent::Vision(true));
        assert_eq!(v.on_key(0x44, false, false), SelectEvent::Vision(false));
        assert_eq!(
            tuning::get().effective_ocr_primary_action(),
            OcrPrimaryAction::CopyMarkdown
        );

        // 滚轮在分裂主按钮上轮换三种复制格式
        let grp = v.primary_group_rect.expect("应有分裂主按钮外框");
        assert!(v.on_mouse_wheel(grp.x + 8, grp.y + 8, -120));
        assert_eq!(tuning::get().effective_ocr_copy_mode(), OcrCopyMode::Smart);
        assert!(v.on_mouse_wheel(grp.x + 8, grp.y + 8, -120));
        assert_eq!(tuning::get().effective_ocr_copy_mode(), OcrCopyMode::Raw);

        // 展开下拉菜单后，Esc 先收菜单不退出 OCR；再次 Esc 退出
        assert_eq!(v.activate_button(BarButton::PrimaryMenu), SelectEvent::Redraw);
        assert!(v.menu_open);
        v.layout_bar(host, 800, 600, Ui::from_dpi(96));
        assert!(v.menu_rect.is_some());
        assert_eq!(v.on_key(0x1B, false, false), SelectEvent::Redraw);
        assert!(!v.menu_open);
        assert_eq!(v.on_key(0x1B, false, false), SelectEvent::Close);

        // 主按钮可固定为云端 OCR，Enter 在识别前后都只复制
        assert_eq!(v.activate_menu_action(MenuAction::CloudOcr), SelectEvent::CloudOcr);
        assert_eq!(tuning::get().effective_ocr_primary_action(), OcrPrimaryAction::CloudOcr);
        assert_eq!(v.execute_primary(), SelectEvent::CloudOcr);
        assert_eq!(v.on_key(0x0D, false, false), v.activate_button(BarButton::Copy));

        // 清理全局状态
        tuning::set(Tuning::default());
        crate::translate::set_config(&crate::translate::TranslateConfig::default());
        crate::translate::set_cloud_ocr_config(&crate::translate::CloudOcrConfig::default());
    }

    #[test]
    fn loading_ctrl_c_and_enter_latch_pending_copy_and_emit_on_ready() {
        let _g = OCR_GLOBAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        tuning::set(Tuning::default());

        // 显式 Loading 态按 Ctrl+C 挂起，就绪后立即产出 Copied
        let mut v1 = OcrView::loading();
        assert_eq!(v1.on_key(0x43, true, false), SelectEvent::Redraw);
        assert!(v1.pending_copy);
        assert!(v1.status_text().contains("完成后复制"));
        v1.apply_outcome(OcrOutcome::Ready(sample_doc()));
        assert_eq!(v1.take_pending_copy(), Some(SelectEvent::Copied("你好Loupe".into())));
        assert!(!v1.pending_copy);
        assert_eq!(v1.take_pending_copy(), None);

        // 显式 Loading 态按 Enter 同样挂起，就绪后立即产出 Copied
        let mut v2 = OcrView::loading();
        assert_eq!(v2.on_key(0x0D, false, false), SelectEvent::Redraw);
        assert!(v2.pending_copy);
        v2.apply_outcome(OcrOutcome::Ready(sample_doc()));
        assert_eq!(v2.take_pending_copy(), Some(SelectEvent::Copied("你好Loupe".into())));

        // 识别失败时自动清空 pending_copy，不会残留
        let mut v3 = OcrView::loading();
        assert_eq!(v3.on_key(0x43, true, false), SelectEvent::Redraw);
        v3.apply_outcome(OcrOutcome::Failed("boom".into()));
        assert!(!v3.pending_copy);
        assert_eq!(v3.take_pending_copy(), None);

        // 静默 Loading 无选区按 Ctrl+C 仍放行（返回 None 交给贴图复制图像）
        let mut quiet = OcrView::loading_quiet();
        assert_eq!(quiet.on_key(0x43, true, false), SelectEvent::None);
        assert!(!quiet.pending_copy);
    }

    #[test]
    fn overlay_explicit_shift_c_copies_instead_of_misfiring_cloud_ocr() {
        let _g = OCR_GLOBAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        tuning::set(Tuning::default());
        let tr = crate::translate::TranslateConfig {
            model: "gpt-4o-mini".into(),
            ..Default::default()
        };
        crate::translate::set_config(&tr);
        let cloud = crate::translate::CloudOcrConfig {
            engine: CloudOcrEngine::VisionLlm,
            ..Default::default()
        };
        crate::translate::set_cloud_ocr_config(&cloud);

        let mut v = OcrView::loading();
        // Loading 态按 Shift+C 挂起复制，不误触发 CloudOcr
        assert_eq!(v.on_key(0x43, false, true), SelectEvent::Redraw);
        assert!(v.pending_copy);

        v.apply_outcome(OcrOutcome::Ready(sample_doc()));
        v.pending_copy = false;
        // Ready 态按 Shift+C 直接复制全文，不误触发 CloudOcr
        assert_eq!(v.on_key(0x43, false, true), SelectEvent::Copied("你好Loupe".into()));
        // 裸按 C 仍触发 CloudOcr，Shift+T/F/D/1/2/3 不误触发单键动作
        assert_eq!(v.on_key(0x43, false, false), SelectEvent::CloudOcr);
        assert_eq!(v.on_key(0x49, false, false), SelectEvent::InplaceTranslate);
        assert_eq!(v.on_key(0x57, false, false), SelectEvent::FormulaOmml);
        assert_eq!(v.on_key(0x54, false, true), SelectEvent::None);
        assert_eq!(v.on_key(0x49, false, true), SelectEvent::None);
        assert_eq!(v.on_key(0x57, false, true), SelectEvent::None);
        assert_eq!(v.on_key(0x46, false, true), SelectEvent::None);
        assert_eq!(v.on_key(0x44, false, true), SelectEvent::None);
        assert_eq!(v.on_key(0x31, false, true), SelectEvent::None);

        // 原位译文缓存就绪后，按 I 直接在原文 / 译文之间秒切（零新请求）
        v.set_inplace_translation(tiny_skia::Pixmap::new(4, 4).unwrap());
        assert!(v.inplace_visible);
        assert_eq!(v.on_key(0x49, false, false), SelectEvent::Redraw);
        assert!(!v.inplace_visible);
        assert_eq!(v.on_key(0x49, false, false), SelectEvent::Redraw);
        assert!(v.inplace_visible);

        tuning::set(Tuning::default());
        crate::translate::set_config(&crate::translate::TranslateConfig::default());
        crate::translate::set_cloud_ocr_config(&crate::translate::CloudOcrConfig::default());
    }

    #[test]
    fn drag_start_manhattan_deadzone_ignores_jitter_and_starts_on_real_drag() {
        let mut v = OcrView::loading_quiet();
        v.apply_outcome(OcrOutcome::Ready(sample_doc()));

        // 按下文字行：进入待启拖态但不立即选中，也不弹窗
        assert_eq!(v.on_lbutton_down(30, 30, (0.0, 0.0), 1.0), SelectEvent::None);
        assert!(!v.dragging);
        assert!(v.is_drag_armed());
        assert!(v.selection_span().is_none());
        assert!(!v.should_render());

        // 2px 抖动：不触发拖选、不弹出浮动条
        assert!(!v.on_mouse_move(32, 30, (0.0, 0.0), 1.0));
        assert!(!v.dragging);
        assert!(v.selection_span().is_none());
        assert!(!v.should_render());

        // 松手结束单击：仍无选区，但通知宿主配对释放捕获
        assert!(v.on_lbutton_up());
        assert!(!v.is_drag_armed());
        assert!(v.selection_span().is_none());

        // 再次按下并拖动 >= 5px（曼哈顿距离 25px）：正式进入拖选并选中文字
        assert_eq!(v.on_lbutton_down(28, 30, (0.0, 0.0), 1.0), SelectEvent::None);
        assert!(v.on_mouse_move(85, 30, (0.0, 0.0), 1.0));
        assert!(v.dragging);
        assert!(v.selection_span().is_some());
        assert!(v.should_render());
        assert!(v.on_lbutton_up());
        assert!(!v.dragging);
    }

    #[test]
    fn copy_with_mode_applies_punctuation_and_strip_spaces_and_copy_table_uses_pixmap() {
        let _g = OCR_GLOBAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        tuning::set(Tuning::default());

        let bbox = [10.0, 10.0, 220.0, 32.0];
        let line = OcrLine {
            text: "你 好, 世 界!".into(),
            quad: [[10.0, 10.0], [220.0, 10.0], [220.0, 32.0], [10.0, 32.0]],
            bbox,
            chars: build_char_boxes_weighted("你 好, 世 界!", bbox),
            score: 0.99,
            same_row_as_prev: false,
            row_gap_px: 0.0,
            paragraph: 0,
        };
        let mut v = OcrView::loading();
        v.apply_outcome(OcrOutcome::Ready(reconstruct(
            vec![line],
            vec![],
            "test".into(),
            6,
            240,
            60,
        )));
        v.menu_open = true;

        // 切 2 次标点：Keep -> HalfWidth -> FullWidth（菜单保持展开）
        assert_eq!(
            v.activate_menu_action(MenuAction::CyclePunctuation),
            SelectEvent::Redraw
        );
        assert!(v.menu_open);
        assert_eq!(tuning::get().ocr_punctuation, tuning::PunctuationMode::HalfWidth);
        assert_eq!(
            v.activate_menu_action(MenuAction::CyclePunctuation),
            SelectEvent::Redraw
        );
        assert_eq!(tuning::get().ocr_punctuation, tuning::PunctuationMode::FullWidth);
        // 打开去除多余空格
        assert_eq!(
            v.activate_menu_action(MenuAction::ToggleStripSpaces),
            SelectEvent::Redraw
        );
        assert!(v.menu_open);
        assert!(tuning::get().ocr_strip_spaces);
        assert_eq!(v.copy_with_mode(OcrCopyMode::Smart).as_deref(), Some("你好，世界！"));

        // 带框线的表格像素图：通过 CopyTable + copy_table_tsv_with_pixmap(Some(&pm)) 识别紧邻双列
        let mut pm = tiny_skia::Pixmap::new(220, 100).unwrap();
        pm.fill(tiny_skia::Color::from_rgba8(255, 255, 255, 255));
        let black = tiny_skia::Paint {
            shader: tiny_skia::Shader::SolidColor(tiny_skia::Color::from_rgba8(20, 20, 20, 255)),
            ..Default::default()
        };
        for y in [10.0, 48.0, 88.0] {
            pm.fill_rect(
                tiny_skia::Rect::from_xywh(10.0, y, 200.0, 2.0).unwrap(),
                &black,
                tiny_skia::Transform::identity(),
                None,
            );
        }
        for x in [10.0, 110.0, 208.0] {
            pm.fill_rect(
                tiny_skia::Rect::from_xywh(x, 10.0, 2.0, 80.0).unwrap(),
                &black,
                tiny_skia::Transform::identity(),
                None,
            );
        }
        let mk = |text: &str, b: [f32; 4]| OcrLine {
            text: text.into(),
            quad: [[b[0], b[1]], [b[2], b[1]], [b[2], b[3]], [b[0], b[3]]],
            bbox: b,
            chars: build_char_boxes_weighted(text, b),
            score: 0.99,
            same_row_as_prev: false,
            row_gap_px: 0.0,
            paragraph: 0,
        };
        let tdoc = reconstruct(
            vec![
                mk("项目", [20.0, 20.0, 95.0, 38.0]),
                mk("数值", [120.0, 20.0, 195.0, 38.0]),
                mk("内存", [20.0, 58.0, 95.0, 76.0]),
                mk("12MB", [120.0, 58.0, 195.0, 76.0]),
            ],
            vec![],
            "test".into(),
            6,
            220,
            100,
        );
        let mut tv = OcrView::loading();
        tv.apply_outcome(OcrOutcome::Ready(tdoc));
        assert_eq!(tv.activate_button(BarButton::CopyTable), SelectEvent::CopyTable);
        assert_eq!(
            tv.copy_table_tsv_with_pixmap(Some(&pm)).as_deref(),
            Some("项目\t数值\n内存\t12MB")
        );

        tuning::set(Tuning::default());
    }

    #[test]
    fn direct_cloud_ocr_decision_and_fallback_work() {
        let mut t = Tuning::default();
        // 本地引擎且未固定云端主按钮 -> 不直通
        assert!(!should_direct_cloud_ocr(&t, CloudOcrEngine::Local, true));
        // 选了云端引擎且默认 cloud_ocr_direct = true -> 已配置时直通，未配置时不直通
        assert!(should_direct_cloud_ocr(&t, CloudOcrEngine::MistralOcr, true));
        assert!(!should_direct_cloud_ocr(&t, CloudOcrEngine::MistralOcr, false));
        // 关掉直通开关 -> 不直通，除非用户把主按钮固定到了云端 OCR
        t.cloud_ocr_direct = false;
        assert!(!should_direct_cloud_ocr(&t, CloudOcrEngine::VisionLlm, true));
        t.ocr_primary_action = Some(OcrPrimaryAction::CloudOcr);
        assert!(should_direct_cloud_ocr(&t, CloudOcrEngine::Local, true));

        // 记住的 AI 主动作未配置时平滑回退到复制格式
        t.ocr_copy_mode = Some(OcrCopyMode::Raw);
        assert_eq!(
            resolve_primary_action(&t, true, false, false),
            OcrPrimaryAction::CopyRaw
        );
    }

    #[test]
    fn switch_ocr_engine_updates_should_direct_cloud_ocr_now() {
        let _g = OCR_GLOBAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        // 仅配置 Mistral (无 [translate]), 且此前主按钮钉在 CloudOcr、直通关闭
        crate::translate::set_config(&crate::translate::TranslateConfig::default());
        crate::translate::set_cloud_ocr_config(&crate::translate::CloudOcrConfig {
            engine: CloudOcrEngine::Local,
            mistral_api_key: "mk-switch".into(),
            ..Default::default()
        });
        tuning::set(Tuning {
            ocr_primary_action: Some(OcrPrimaryAction::CloudOcr),
            ocr_copy_mode: Some(OcrCopyMode::Raw),
            cloud_ocr_direct: false,
            ..Default::default()
        });
        assert!(should_direct_cloud_ocr_now());

        // 通过工具栏下拉切回 Local: 解除 CloudOcr 主按钮, 立刻不再直通云端
        tuning::switch_ocr_engine(CloudOcrEngine::Local);
        assert_eq!(crate::translate::cloud_ocr_engine(), CloudOcrEngine::Local);
        assert_eq!(tuning::get().effective_ocr_primary_action(), OcrPrimaryAction::CopyRaw);
        assert!(!should_direct_cloud_ocr_now());

        // 切到已配置的 Mistral: 开启直通, 立刻直通云端
        tuning::switch_ocr_engine(CloudOcrEngine::MistralOcr);
        assert_eq!(crate::translate::cloud_ocr_engine(), CloudOcrEngine::MistralOcr);
        assert!(tuning::get().cloud_ocr_direct);
        assert!(should_direct_cloud_ocr_now());

        // 安全检查: 若强行切到未配置的 VisionLlm, 即使 Mistral 有密钥也不会误直通
        tuning::switch_ocr_engine(CloudOcrEngine::VisionLlm);
        assert!(!should_direct_cloud_ocr_now());

        // 还原全局状态
        tuning::set(Tuning::default());
        crate::translate::set_config(&crate::translate::TranslateConfig::default());
        crate::translate::set_cloud_ocr_config(&crate::translate::CloudOcrConfig::default());
    }

    #[test]
    fn explicit_ocr_is_never_inherited_by_a_quiet_pin() {
        let mut pin = OcrView::loading_quiet();
        pin.apply_outcome(OcrOutcome::Ready(sample_doc()));
        assert!(pin.quiet);
        assert_eq!(pin.on_key(0x0D, false, false), SelectEvent::None);
        assert_eq!(pin.on_key(0x43, false, false), SelectEvent::None);
    }

    #[test]
    fn markup_buttons_and_ctrl_z_emit_expected_events() {
        let _g = OCR_GLOBAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        tuning::set(Tuning::default());

        for quiet in [false, true] {
            let mut v = if quiet {
                OcrView::loading_quiet()
            } else {
                OcrView::loading()
            };
            v.apply_outcome(OcrOutcome::Ready(sample_doc()));

            // 无选区时点击标注按钮安全返回 None
            assert_eq!(v.activate_button(BarButton::MarkupHighlight), SelectEvent::None);

            // 选中文字后四种标注按钮分别产出对应 TextMarkupKind
            v.anchor = Some(CharPos { line: 0, ch: 0 });
            v.cursor = Some(CharPos { line: 0, ch: 4 });
            assert_eq!(
                v.activate_button(BarButton::MarkupHighlight),
                SelectEvent::ApplyTextMarkup(TextMarkupKind::Highlight)
            );
            assert_eq!(
                v.activate_button(BarButton::MarkupWavy),
                SelectEvent::ApplyTextMarkup(TextMarkupKind::WavyUnderline)
            );
            assert_eq!(
                v.activate_button(BarButton::MarkupUnderline),
                SelectEvent::ApplyTextMarkup(TextMarkupKind::Underline)
            );
            assert_eq!(
                v.activate_button(BarButton::MarkupStrike),
                SelectEvent::ApplyTextMarkup(TextMarkupKind::Strikethrough)
            );

            // Ctrl+Z 产出 UndoMarkup，Shift+Ctrl+Z 不误触发
            assert_eq!(v.on_key(0x5A, true, false), SelectEvent::UndoMarkup);
            assert_eq!(v.on_key(0x5A, true, true), SelectEvent::None);
        }
    }
}
