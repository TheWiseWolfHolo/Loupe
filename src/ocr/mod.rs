// SPDX-License-Identifier: GPL-3.0-only
//! 本地离线 OCR 与二维码识别引擎（PP-OCRv5 / PP-OCRv6 ONNX + rqrr + PixPin 级空间排版与原位选字）。
//!
//! 设计红线：
//! - 零联网与零遥测（编译关闭 reqwest / tokio），全部推理在本地离线完成；
//! - 推理在按需启动、闲置即退的子进程里做（`worker.rs`），未使用 OCR 时待机 0% CPU、零额外内存；
//! - 后台线程执行识别并通过自定义窗口消息回包，不阻塞覆盖层或贴图交互线程。

pub mod avatar;
pub mod barcode;
pub(crate) mod columns;
pub mod document;
pub mod inpaint_onnx;
pub mod inplace_translate;
pub mod layout;
mod links;
pub mod markup;
pub mod omml;
pub mod privacy;
pub mod qr;
pub mod qr_gen;
pub mod rapid;
pub mod select;
pub mod select_draw;
pub mod table;
pub mod worker;

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use rapidocr_core::OcrCancellationToken;
use tiny_skia::Pixmap;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

/// 单个字符（或紧凑词元）的图像像素包围盒 `[x0, y0, x1, y1]`。
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct CharBox {
    /// 对应所属行 `text` 的 UTF-8 起始字节偏移。
    pub byte_start: usize,
    /// 对应所属行 `text` 的 UTF-8 结束字节偏移（半开）。
    pub byte_end: usize,
    /// 图像局部坐标 `[x0, y0, x1, y1]`。
    pub rect: [f32; 4],
}

/// 一条已识别文本行（带四点框、轴对齐包围盒与逐字符选区框）。
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct OcrLine {
    pub text: String,
    pub quad: [[f32; 2]; 4],
    pub bbox: [f32; 4],
    pub chars: Vec<CharBox>,
    pub score: f32,
    /// 该行是否与上一行处于同一视觉行（横排并列片段或表格列）。
    pub same_row_as_prev: bool,
    /// 与上一同视觉行片段的水平间距（像素）。
    pub row_gap_px: f32,
    /// 所属段落下标。
    pub paragraph: usize,
}

/// 重排后的逻辑段落。
#[derive(Clone, Debug)]
pub struct OcrParagraph {
    pub lines: Vec<usize>,
    pub text: String,
    pub bbox: [f32; 4],
}

/// 二维码解码结果。
#[derive(Clone, Debug)]
pub struct QrResult {
    pub text: String,
    pub quad: [[f32; 2]; 4],
    pub is_url: bool,
}

/// 完整识别文档（按阅读顺序排好行与段落，附带二维码、一维条码与耗时）。
#[derive(Clone, Debug)]
pub struct OcrDocument {
    pub lines: Vec<OcrLine>,
    pub paragraphs: Vec<OcrParagraph>,
    pub qrs: Vec<QrResult>,
    pub barcodes: Vec<barcode::BarcodeResult>,
    pub engine: String,
    pub elapsed_ms: u32,
    pub img_w: u32,
    pub img_h: u32,
}

impl OcrDocument {
    /// 文档中的首个 URL（优先二维码链接，其次正文中的 http/https 链接）。
    pub fn first_url(&self) -> Option<String> {
        if let Some(q) = self.qrs.iter().find(|q| q.is_url) {
            return Some(q.text.clone());
        }
        self.lines
            .iter()
            .find_map(|line| links::first(&line.text))
            .map(str::to_owned)
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty() && self.qrs.is_empty() && self.barcodes.is_empty()
    }

    /// 尝试从识别行几何排布重建二维表格。
    pub fn extract_table(&self) -> Option<table::TableGrid> {
        table::extract_table(self, None)
    }

    /// 结合原图像素框线提示重建二维表格。
    pub fn extract_table_with_pixmap(&self, pixmap: &Pixmap) -> Option<table::TableGrid> {
        table::extract_table(self, Some(pixmap))
    }

    /// 提取结构化文档（标题、段落、列表与内嵌表格）。
    pub fn to_structured_doc(&self) -> document::StructuredDoc {
        document::extract_document(self, None)
    }

    /// 若文档包含表格，导出可直接粘贴进 Excel / WPS 的 TSV 文本。
    pub fn copy_table_tsv(&self) -> Option<String> {
        self.extract_table().map(|t| t.to_tsv())
    }

    /// 若文档包含表格，导出 RFC 4180 CSV 文本。
    pub fn copy_table_csv(&self) -> Option<String> {
        self.extract_table().map(|t| t.to_csv())
    }

    /// 导出结构化 Markdown（含标题、列表与表格）；无正文行时回退条码/二维码文本。
    pub fn copy_markdown(&self) -> String {
        if self.lines.is_empty() {
            return layout::extract_text(self, None, true);
        }
        self.to_structured_doc().to_markdown()
    }

    /// 导出 Word / WPS 原生可打开的 RTF 1.0 文档文本。
    pub fn copy_rtf(&self) -> String {
        self.to_structured_doc().to_rtf()
    }
}

/// 识别执行结果。
#[derive(Clone, Debug)]
pub enum OcrOutcome {
    Ready(OcrDocument),
    MissingModels(PathBuf),
    Failed(String),
}

/// 离线模型目录：优先 `%APPDATA%\loupe\models`，若其中无模型则回退至可执行文件旁 `models\`。
pub fn model_dir() -> PathBuf {
    let primary = crate::settings::Config::config_dir().join("models");
    if rapid::detect_model_set(&primary).is_some() {
        return primary;
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent().map(|p| p.join("models"))
        && rapid::detect_model_set(&dir).is_some()
    {
        return dir;
    }
    primary
}

/// 同步执行离线 OCR、二维码与一维条码识别（供后台线程与单测调用）。
pub fn recognize(pixmap: &Pixmap, cancel: &OcrCancellationToken) -> OcrOutcome {
    recognize_impl(pixmap, cancel, true)
}

pub(crate) fn recognize_text(pixmap: &Pixmap, cancel: &OcrCancellationToken) -> OcrOutcome {
    recognize_impl(pixmap, cancel, false)
}

fn recognize_impl(pixmap: &Pixmap, cancel: &OcrCancellationToken, allow_code_only: bool) -> OcrOutcome {
    let t0 = std::time::Instant::now();
    let qrs = qr::decode(pixmap);
    let barcodes = barcode::decode_barcodes(pixmap);
    let dir = model_dir();
    match rapid::recognize_pixmap(pixmap, &dir, cancel) {
        Ok((mut raw_lines, engine)) => {
            for line in &mut raw_lines {
                links::check_slashes(line, pixmap);
            }
            let ms = t0.elapsed().as_millis().min(u32::MAX as u128) as u32;
            let mut doc = layout::reconstruct(raw_lines, qrs, engine, ms, pixmap.width(), pixmap.height());
            doc.barcodes = barcodes;
            OcrOutcome::Ready(doc)
        }
        Err(rapid::RapidError::MissingModels) => {
            if allow_code_only && (!qrs.is_empty() || !barcodes.is_empty()) {
                let ms = t0.elapsed().as_millis().min(u32::MAX as u128) as u32;
                let engine = if barcodes.is_empty() {
                    "二维码（未安装 OCR 模型）"
                } else if qrs.is_empty() {
                    "条码（未安装 OCR 模型）"
                } else {
                    "条码与二维码（未安装 OCR 模型）"
                };
                let mut doc = layout::reconstruct(Vec::new(), qrs, engine.into(), ms, pixmap.width(), pixmap.height());
                doc.barcodes = barcodes;
                return OcrOutcome::Ready(doc);
            }
            OcrOutcome::MissingModels(dir)
        }
        Err(rapid::RapidError::Cancelled) => OcrOutcome::Failed("已取消".into()),
        Err(rapid::RapidError::Failed(msg)) => OcrOutcome::Failed(msg),
    }
}

/// 在途异步识别任务句柄：销毁时自动触发协作取消。
pub struct OcrJob {
    pub seq: u64,
    cancel: OcrCancellationToken,
}

impl Drop for OcrJob {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

static NEXT_SEQ: AtomicU64 = AtomicU64::new(1);
static REPLIES: Mutex<Vec<(usize, u32, u64, OcrOutcome)>> = Mutex::new(Vec::new());
static PREWARM_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
static IDLE_ARM_HWND: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// 主窗口自定义消息：通知主进程内后备 CPU OCR 已加载/使用，需挂载 120s 闲置卸载定时器。
pub const WM_OCR_ARM_IDLE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 0x39;

/// 登记主消息窗口句柄，供本进程内后备 OCR 在任何调用入口（贴图 / 全局识字 / 长图等）触发闲置卸载计时。
pub fn register_idle_arm_hwnd(hwnd: HWND) {
    IDLE_ARM_HWND.store(hwnd.0 as usize, Ordering::Release);
}

pub(crate) fn notify_local_fallback_used() {
    let raw = IDLE_ARM_HWND.load(Ordering::Acquire);
    if raw != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(raw as *mut _)), WM_OCR_ARM_IDLE, WPARAM(0), LPARAM(0));
        }
    }
}

/// 异步预热离线 OCR 引擎（覆盖层打开时调用）：
/// 子进程已在运行、正在预热或未安装模型时直接零开销返回；否则在后台拉起子进程并跑一次 32×32 哑图，
/// 让 DirectML 首次编译与用户框选重叠，消除首用冷启动卡顿。
pub fn prewarm_async() {
    if worker::is_alive() {
        return;
    }
    let dir = model_dir();
    if rapid::detect_model_set(&dir).is_none() {
        return;
    }
    if PREWARM_IN_FLIGHT
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    std::thread::spawn(move || {
        struct ResetGuard;
        impl Drop for ResetGuard {
            fn drop(&mut self) {
                PREWARM_IN_FLIGHT.store(false, Ordering::Release);
            }
        }
        let _guard = ResetGuard;
        rapid::prewarm(&dir);
    });
}

/// 若本进程内的后备引擎闲置时间达到 `max_idle`，卸载 ONNX 会话；返回卸载后是否仍有会话驻留。
pub fn unload_idle_fallback(max_idle: Duration) -> bool {
    rapid::maybe_unload_idle(max_idle);
    rapid::is_loaded()
}

/// 启动后台 OCR 任务，完成后投递 `reply_msg(wparam = seq)` 到目标窗口。
pub fn spawn_for_hwnd(pixmap: Pixmap, hwnd: HWND, reply_msg: u32) -> OcrJob {
    let seq = NEXT_SEQ.fetch_add(1, Ordering::Relaxed);
    let cancel = OcrCancellationToken::new();
    let worker_cancel = cancel.clone();
    let target = hwnd.0 as usize;
    std::thread::spawn(move || {
        let outcome = recognize(&pixmap, &worker_cancel);
        let posted = if let Ok(mut guard) = REPLIES.lock() {
            if worker_cancel.is_cancelled() {
                false
            } else {
                // 仅替换同一窗口、同一消息通道上的未消费旧回包，绝不冲掉并发功能通道（如原位选字 vs 智能打码）
                guard.retain(|(h, m, _, _)| !(*h == target && *m == reply_msg));
                guard.push((target, reply_msg, seq, outcome));
                true
            }
        } else {
            false
        };
        if posted {
            let sent =
                unsafe { PostMessageW(Some(HWND(target as *mut _)), reply_msg, WPARAM(seq as usize), LPARAM(0)) };
            if sent.is_err()
                && let Ok(mut guard) = REPLIES.lock()
            {
                guard.retain(|(h, _, s, _)| !(*h == target && *s == seq));
            }
        }
    });
    OcrJob { seq, cancel }
}

/// 窗口主线程取回与 `seq` 匹配的识别结果。
pub fn take_reply(hwnd: HWND, seq: u64) -> Option<OcrOutcome> {
    let target = hwnd.0 as usize;
    let mut guard = REPLIES.lock().ok()?;
    let idx = guard.iter().position(|(h, _, s, _)| *h == target && *s == seq)?;
    Some(guard.swap_remove(idx).3)
}

/// 清空指定窗口尚未消费的识别回包（含在途原位翻译结果，防窗口销毁时泄漏像素图）。
pub fn discard_replies(hwnd: HWND) {
    let target = hwnd.0 as usize;
    if let Ok(mut guard) = REPLIES.lock() {
        guard.retain(|(h, _, _, _)| *h != target);
    }
    inplace_translate::discard_replies(hwnd);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::Point;
    use crate::overlay::geometry::SelRect;
    use crate::overlay::ui::Ui;
    use crate::render::text::{self as dwrite, FontSpec};

    /// 端到端实测 PP-OCRv5 本地推理精度、耗时与原位选字层视觉渲染：
    /// `cargo test ocr_live_e2e_and_visual_dump -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn ocr_live_e2e_and_visual_dump() {
        let mut pm = Pixmap::new(720, 320).expect("画布");
        pm.fill(tiny_skia::Color::from_rgba8(250, 249, 245, 255));
        let ink = [20, 20, 19, 255];
        let h_spec = FontSpec::display(24.0);
        let b_spec = FontSpec::ui(18.0);
        dwrite::draw(
            &mut pm,
            Point::new(36.0, 28.0),
            "Loupe 本地离线识别测试",
            &h_spec,
            ink,
            tiny_skia::Transform::identity(),
        );
        dwrite::draw(
            &mut pm,
            Point::new(36.0, 82.0),
            "支持 PP-OCRv5 中文与 English 混排，",
            &b_spec,
            ink,
            tiny_skia::Transform::identity(),
        );
        dwrite::draw(
            &mut pm,
            Point::new(36.0, 110.0),
            "自动合并折行段落且不插入多余空格。",
            &b_spec,
            ink,
            tiny_skia::Transform::identity(),
        );
        dwrite::draw(
            &mut pm,
            Point::new(36.0, 166.0),
            "项目主页 https://example.com/loupe",
            &b_spec,
            ink,
            tiny_skia::Transform::identity(),
        );

        let cancel = OcrCancellationToken::new();
        let cold = match recognize(&pm, &cancel) {
            OcrOutcome::Ready(d) => d,
            other => panic!("期望 Ready，实际 {other:?}"),
        };
        let doc = match recognize(&pm, &cancel) {
            OcrOutcome::Ready(d) => d,
            other => panic!("期望热启动 Ready，实际 {other:?}"),
        };
        let smart = layout::extract_text(&doc, None, true);
        eprintln!(
            "引擎: {} | 冷启动: {}ms | 热推理: {}ms | 行数: {} | 段数: {}",
            doc.engine,
            cold.elapsed_ms,
            doc.elapsed_ms,
            doc.lines.len(),
            doc.paragraphs.len()
        );
        eprintln!("智能排版输出:\n{smart}");
        assert!(smart.contains("Loupe"), "应识别出 Loupe：{smart}");
        assert!(
            smart.contains("中文") && smart.contains("English"),
            "应识别中英混排：{smart}"
        );
        assert!(
            doc.first_url().as_deref() == Some("https://example.com/loupe"),
            "应提取出 URL：{:?}",
            doc.first_url()
        );

        // 模拟原位拖选第二段前几个字，并输出视觉检查图
        let mut view = select::OcrView::loading();
        view.apply_outcome(OcrOutcome::Ready(doc.clone()));
        if doc.lines.len() >= 3 {
            view.anchor = Some(layout::CharPos { line: 1, ch: 2 });
            view.cursor = Some(layout::CharPos {
                line: 2,
                ch: doc.lines[2].chars.len().min(8),
            });
        }
        let mut canvas = Pixmap::new(820, 420).expect("大画布");
        canvas.fill(tiny_skia::Color::from_rgba8(24, 24, 23, 255));
        canvas.draw_pixmap(
            50,
            30,
            pm.as_ref(),
            &tiny_skia::PixmapPaint::default(),
            tiny_skia::Transform::identity(),
            None,
        );
        let host = SelRect {
            x: 50,
            y: 30,
            w: 720,
            h: 320,
        };
        let ui = Ui::from_dpi(96);
        view.layout_bar(host, 820, 420, ui);
        select_draw::render(
            &mut canvas,
            &view,
            host,
            (50.0, 30.0),
            1.0,
            crate::theme::palette(crate::theme::Theme::Light),
            ui,
        );
        let dir = std::env::temp_dir().join("loupe-visual-qa");
        let _ = std::fs::create_dir_all(&dir);
        let out_path = dir.join("ocr-overlay-light.png");
        std::fs::write(&out_path, canvas.encode_png().expect("png")).expect("写入");
        eprintln!("已输出 {out_path:?}");
    }

    #[test]
    fn discard_replies_also_drains_pending_inplace_replies() {
        let hwnd = HWND(0x0016_0042usize as *mut _);
        let seq = 42u64;
        let pm = Pixmap::new(4, 4).unwrap();
        inplace_translate::push_test_reply(hwnd, seq, inplace_translate::InplaceOutcome::Ready(pm));
        discard_replies(hwnd);
        assert!(
            inplace_translate::take_reply(hwnd, seq).is_none(),
            "ocr::discard_replies 必须同时清空 INPLACE_REPLIES 避免窗口销毁泄漏"
        );
    }
}
