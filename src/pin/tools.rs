// SPDX-License-Identifier: GPL-3.0-only
//! 贴图增强工具集：
//! - 离线表格识别复制 TSV（`Shift+Q`）、文档识别复制 Markdown（`Shift+E`）、二维码/条码解码（`Shift+D`）；
//! - 贴图原位取色（`Alt+C`）、复制为图片文件（`CF_HDROP`）、复制为 Markdown Base64 Data URI；
//! - 快速保存（`Ctrl+Shift+S`）、剪贴板替换内容（`Ctrl+V`）、非破坏性标注图层切换（`H`）；
//! - 统一暖绿胶囊轻提示（一次性 2 秒定时器，静止 0% CPU）与多贴图水平/垂直对齐布局计算。

use std::sync::Mutex;
use std::time::{Duration, Instant};

use tiny_skia::{Pixmap, Transform};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetWindowRect, KillTimer, PostMessageW, SetTimer, WM_APP};

use crate::editor::{Object, Point};
use crate::ocr::select::OcrState;
use crate::output::encode_base64;
use crate::overlay::geometry::SelRect;
use crate::overlay::shape::rounded_rect;
use crate::overlay::ui::Ui;
use crate::render::text::{self as dwrite, FontSpec};
use crate::settings::QuickSaveConfig;

use super::window::PinWindow;
use super::{anim, border, clipboard, drag_out, scale};

/// 后台任务（如快速保存）完成后的轻提示消息。
pub(super) const WM_PIN_TOAST: u32 = WM_APP + 22;
/// 贴图轻提示自动消失定时器 ID（2 秒后清理，空闲 0% CPU）。
pub(super) const TIMER_TOAST: usize = 1003;
const TOAST_MS: u32 = 2050;

/// 贴图异步轻提示投递队列（用于后台线程完成后把提示文案送回主线程窗口）。
static PENDING_TOASTS: Mutex<Vec<(usize, String)>> = Mutex::new(Vec::new());

/// 当 OCR 尚未就绪时挂起的后续自动复制动作。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum PendingOcrAction {
    CopyTableTsv,
    CopyDocMarkdown,
}

/// 将 straight RGBA `Pixmap` 编码为 Markdown 内嵌图片 Data URI：`![pin](data:image/png;base64,...)`。
pub(super) fn encode_markdown_data_uri(pixmap: &Pixmap) -> Result<String, String> {
    let png = crate::output::encode_bytes(pixmap, crate::output::ExportFormat::Png, 100)?;
    Ok(format!("![pin](data:image/png;base64,{})", encode_base64(&png)))
}

/// 按字符数截断超长提示文本，避免胶囊溢出小尺寸贴图。
pub(super) fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let taken: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{taken}…")
    } else {
        taken
    }
}

/// 从 premultiplied `raw` 像素图中采样 `(rx, ry)` 并格式化为 `#RRGGBB`。
pub(super) fn sample_hex_from_premul(raw: &Pixmap, rx: u32, ry: u32) -> Option<String> {
    if rx >= raw.width() || ry >= raw.height() {
        return None;
    }
    let off = (ry as usize * raw.width() as usize + rx as usize) * 4;
    let d = raw.data();
    let (r, g, b) = if let Some(alpha) = std::num::NonZeroU16::new(u16::from(d[off + 3])) {
        let a = alpha.get();
        (
            (d[off] as u16 * 255 / a).min(255) as u8,
            (d[off + 1] as u16 * 255 / a).min(255) as u8,
            (d[off + 2] as u16 * 255 / a).min(255) as u8,
        )
    } else {
        (0, 0, 0)
    };
    Some(format!("#{r:02X}{g:02X}{b:02X}"))
}

/// 将 `clean_raw`（预乘）与矢量标注列表烘焙成新的预乘像素图。
pub(super) fn bake_clean_with_annotations(clean_premul: &Pixmap, objects: &[Object]) -> Pixmap {
    let mut baked = clean_premul.clone();
    if !objects.is_empty() {
        crate::render::bake_objects(&mut baked, objects, (0, 0));
    }
    baked
}

/// 跨线程投递贴图轻提示（后台线程用，传原生指针值规避 `HWND: !Send`）。
pub(super) fn post_toast(hwnd_raw: usize, msg: String) {
    if let Ok(mut q) = PENDING_TOASTS.lock() {
        q.retain(|(h, _)| *h != hwnd_raw);
        q.push((hwnd_raw, msg));
    }
    unsafe {
        let _ = PostMessageW(Some(HWND(hwnd_raw as *mut _)), WM_PIN_TOAST, WPARAM(0), LPARAM(0));
    }
}

pub(super) fn take_pending_toast(hwnd: HWND) -> Option<String> {
    let key = hwnd.0 as usize;
    let mut q = PENDING_TOASTS.lock().ok()?;
    let idx = q.iter().position(|(h, _)| *h == key)?;
    Some(q.swap_remove(idx).1)
}

pub(super) fn discard_pending_toast(hwnd: HWND) {
    let key = hwnd.0 as usize;
    if let Ok(mut q) = PENDING_TOASTS.lock() {
        q.retain(|(h, _)| *h != key);
    }
}

/// 贴图多窗口水平并排对齐纯算法（按 `gap` 像素间隔排成整齐横排，超出工作区宽度自动折行）。
/// 输入：`[(left, top, width, height)]`，返回各窗口的新 `(left, top)`。
pub(super) fn compute_horizontal_alignment(
    rects: &[(i32, i32, i32, i32)],
    work_area: (i32, i32, i32, i32),
    gap: i32,
) -> Vec<(i32, i32)> {
    if rects.is_empty() {
        return Vec::new();
    }
    let (wx, wy, ww, wh) = work_area;
    let max_right = wx + ww - 8;
    let start_x = rects
        .iter()
        .map(|r| r.0)
        .min()
        .unwrap_or(wx + 12)
        .clamp(wx + 8, (wx + ww - 80).max(wx + 8));
    let start_y = rects
        .iter()
        .map(|r| r.1)
        .min()
        .unwrap_or(wy + 12)
        .clamp(wy + 8, (wy + wh - 80).max(wy + 8));

    let mut out = Vec::with_capacity(rects.len());
    let mut cx = start_x;
    let mut cy = start_y;
    let mut row_h = 0i32;

    for &(_, _, w, h) in rects {
        if cx > start_x && cx + w > max_right {
            cx = start_x;
            cy += row_h + gap;
            row_h = 0;
        }
        out.push((cx, cy));
        cx += w + gap;
        row_h = row_h.max(h);
    }
    out
}

/// 贴图多窗口左缘垂直堆叠对齐纯算法（按 `gap` 像素间隔纵排，超出工作区高度自动换列）。
pub(super) fn compute_vertical_alignment(
    rects: &[(i32, i32, i32, i32)],
    work_area: (i32, i32, i32, i32),
    gap: i32,
) -> Vec<(i32, i32)> {
    if rects.is_empty() {
        return Vec::new();
    }
    let (wx, wy, ww, wh) = work_area;
    let max_bottom = wy + wh - 8;
    let start_x = rects
        .iter()
        .map(|r| r.0)
        .min()
        .unwrap_or(wx + 12)
        .clamp(wx + 8, (wx + ww - 80).max(wx + 8));
    let start_y = rects
        .iter()
        .map(|r| r.1)
        .min()
        .unwrap_or(wy + 12)
        .clamp(wy + 8, (wy + wh - 80).max(wy + 8));

    let mut out = Vec::with_capacity(rects.len());
    let mut cx = start_x;
    let mut cy = start_y;
    let mut col_w = 0i32;

    for &(_, _, w, h) in rects {
        if cy > start_y && cy + h > max_bottom {
            cy = start_y;
            cx += col_w + gap;
            col_w = 0;
        }
        out.push((cx, cy));
        cy += h + gap;
        col_w = col_w.max(w);
    }
    out
}

/// 在贴图底部居中绘制暖绿胶囊轻提示（Claude Editorial 视觉风格）。
pub(super) fn draw_toast_pill(pm: &mut Pixmap, text: &str, pad_px: i32, (cw, ch): (i32, i32), hwnd: HWND) {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    let ui = Ui::from_dpi(if dpi == 0 { 96 } else { dpi });
    let palette = super::theme_palette();
    let spec = FontSpec::mono(ui.f(11.5));
    let (tw, th) = dwrite::measure(text, &spec);
    let pad_x = ui.px(10.0);
    let bar_h = ui.px(26.0);
    let margin = (pad_px + ui.px(6.0)).min(cw / 4).max(4);
    let w = (tw.ceil() as i32 + pad_x * 2).min((cw - margin * 2).max(48));
    let x = ((cw - w) / 2).clamp(2, (cw - w - 2).max(2));
    let y = (ch - pad_px - bar_h - ui.px(6.0)).clamp(2, (ch - bar_h - 2).max(2));
    let rect = SelRect { x, y, w, h: bar_h };
    rounded_rect(pm, rect, ui.f(8.0), palette.bg, Some(palette.success_border));
    let tx = x as f32 + ((w as f32 - tw) / 2.0).max(pad_x as f32 * 0.5);
    let ty = y as f32 + (bar_h as f32 - th) / 2.0;
    dwrite::draw(
        pm,
        Point::new(tx, ty),
        text,
        &spec,
        palette.success,
        Transform::identity(),
    );
}

/// 在贴图内容左上角绘制克制的「共享/截屏时隐藏」微型圆角角标，避开右侧细滚动条与底部轻提示。
pub(super) fn draw_capture_exclude_badge(pm: &mut Pixmap, pad_px: i32, (vw, vh): (u32, u32), hwnd: HWND) {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    let k = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };
    draw_capture_exclude_badge_with_palette(pm, pad_px, (vw, vh), k, super::theme_palette());
}

/// 纯绘制入口（供视觉自检测试在 Light / Dark 调色板下直接复用）。
pub(super) fn draw_capture_exclude_badge_with_palette(
    pm: &mut Pixmap,
    pad_px: i32,
    (vw, vh): (u32, u32),
    dpi_scale: f32,
    palette: &crate::theme::Palette,
) {
    let k = dpi_scale.max(1.0);
    let content_w = (vw as i32 - pad_px * 2).max(0);
    let content_h = (vh as i32 - pad_px * 2).max(0);
    let bw = (22.0 * k).round() as i32;
    let bh = (20.0 * k).round() as i32;
    let inset = (6.0 * k).round() as i32;
    if content_w < bw + inset * 2 + 8 || content_h < bh + inset * 2 + 6 {
        return;
    }
    let x = pad_px + inset;
    let y = pad_px + inset;
    let rect = SelRect { x, y, w: bw, h: bh };
    rounded_rect(
        pm,
        rect,
        6.0 * k,
        [palette.bg[0], palette.bg[1], palette.bg[2], 222],
        Some([palette.border[0], palette.border[1], palette.border[2], 210]),
    );
    let icon_sz = 12.0 * k;
    crate::render::icon::draw_glyph(
        pm,
        crate::render::icon::Icon::EyeOff,
        x as f32 + bw as f32 * 0.5,
        y as f32 + bh as f32 * 0.5,
        icon_sz,
        palette.accent,
    );
}

impl PinWindow {
    /// 显示 2 秒轻提示胶囊（自动启动一次性定时器，到期后 0% CPU）。
    pub(super) fn show_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now()));
        unsafe {
            let _ = SetTimer(Some(self.hwnd()), TIMER_TOAST, TOAST_MS, None);
        }
        let _ = self.rebind();
    }

    pub(super) fn active_toast(&self) -> Option<&str> {
        let (msg, at) = self.toast.as_ref()?;
        (at.elapsed() < Duration::from_secs(2)).then_some(msg.as_str())
    }

    pub(super) fn on_toast_expired(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_TOAST);
        }
        if self.active_toast().is_none() {
            self.toast = None;
        }
        let _ = self.rebind();
    }

    pub(super) fn on_async_toast(&mut self) {
        if let Some(msg) = take_pending_toast(self.hwnd()) {
            self.show_toast(msg);
        }
    }

    /// `L` 键 / 右键切换锁定贴图状态。
    pub(super) fn toggle_lock(&mut self) {
        self.locked = !self.locked;
        if self.locked {
            self.show_toast("贴图已锁定 (按 L 解锁)");
        } else {
            self.show_toast("已解锁贴图");
        }
    }

    /// `H` 键 / 右键非破坏性切换隐藏/显示矢量标注层。
    pub(super) fn toggle_annotations(&mut self) {
        if self.annotations.is_empty() {
            self.show_toast("当前贴图无标注图层");
            return;
        }
        self.hide_annotations = !self.hide_annotations;
        self.rebuild_from_annotation_toggle();
        if self.hide_annotations {
            self.show_toast("已隐藏标注层");
        } else {
            self.show_toast("已显示标注层");
        }
    }

    /// 切换标注可见性后重建 `base_raw -> geo_raw -> raw -> original -> scaled`（保留旋转/滤镜/缩放）。
    pub(super) fn rebuild_from_annotation_toggle(&mut self) {
        let next_base = if self.hide_annotations {
            self.clean_raw.clone()
        } else {
            bake_clean_with_annotations(&self.clean_raw, &self.annotations)
        };
        let next_geo = super::edit::apply_geo_ops_to(&next_base, &self.geo_ops);
        let Some(next_raw) = super::fx::apply_color_fx(&next_geo, &self.fx) else {
            return;
        };
        let Some((next_orig, new_pad)) = border::frame_for_pin(
            &next_raw,
            self.show_border,
            border::min_interactive_frame_px(),
            super::theme_palette(),
        ) else {
            return;
        };
        self.base_raw = next_base;
        self.geo_raw = next_geo;
        self.raw = next_raw;
        self.pad = new_pad;
        self.original = next_orig;
        if self.is_collapsed() {
            self.rebuild_collapsed_thumbnail();
            return;
        }
        let (w, h) = (self.scaled.width(), self.scaled.height());
        if let Some(ns) = self.resample_final(w, h) {
            self.scaled = ns;
            let _ = self.rebind();
        }
    }

    /// 复制未烘焙标注的原始底图（`clean_raw`）。
    pub(super) fn copy_clean_image(&mut self) {
        if let Some(pm) = scale::unpremultiply_pixmap(&self.clean_raw) {
            let hwnd = self.hwnd().0 as usize;
            let ticket = crate::output::clipboard::CopyTicket::begin(self.private);
            std::thread::spawn(move || match ticket.image(&pm, None) {
                Ok(()) => post_toast(hwnd, "已复制原图（不含标注）".into()),
                Err(e) => post_toast(hwnd, format!("复制原图失败：{e}")),
            });
        }
    }

    /// 复制为图片文件（写临时 PNG 并写入 `CF_HDROP` 剪贴板）。
    pub(super) fn copy_as_file(&mut self) {
        if self.private {
            self.show_toast("私密贴图不生成临时文件，可直接复制图片");
            return;
        }
        self.finalize_preview();
        let Some(pm) = self.export_content() else {
            return;
        };
        let hwnd = self.hwnd().0 as usize;
        let ticket = crate::output::clipboard::CopyTicket::begin(self.private);
        std::thread::spawn(move || {
            let res = drag_out::export_temp_png(&pm)
                .and_then(|path| ticket.files(&crate::output::clipboard::dropfiles_bytes(&[path])?));
            match res {
                Ok(()) => post_toast(hwnd, "已复制为图片文件".into()),
                Err(e) => post_toast(hwnd, format!("复制文件失败：{e}")),
            }
        });
    }

    /// 复制为 Markdown Base64 Data URI（`![pin](data:image/png;base64,...)`）。
    pub(super) fn copy_as_markdown_uri(&mut self) {
        self.finalize_preview();
        let Some(pm) = self.export_content() else {
            return;
        };
        let hwnd = self.hwnd().0 as usize;
        let ticket = crate::output::clipboard::CopyTicket::begin(self.private);
        std::thread::spawn(move || {
            let res = encode_markdown_data_uri(&pm).and_then(|md| ticket.text(&md));
            match res {
                Ok(()) => post_toast(hwnd, "已复制 Markdown 图片".into()),
                Err(e) => post_toast(hwnd, format!("编码 Markdown 失败：{e}")),
            }
        });
    }

    /// `Ctrl+Shift+S`：按用户 `config.toml` 中的快速保存设置与 JPEG 画质保存贴图。
    pub(super) fn quick_save_pin(&mut self) {
        self.finalize_preview();
        let Some(pm) = self.export_content() else {
            return;
        };
        let hwnd = self.hwnd().0 as usize;
        let now = crate::output::quick::TimeParts::now();
        let ticket = crate::output::clipboard::CopyTicket::observe(self.private);
        std::thread::spawn(move || {
            let (cfg, jpeg_quality) = load_pin_quick_save_prefs();
            match save_pin_quickly_with_config(&pm, &cfg, jpeg_quality, &now) {
                Ok(path) => {
                    if cfg.also_copy
                        && let Err(e) = ticket.image(&pm, None)
                    {
                        post_toast(hwnd, format!("已保存，复制失败。{e}"));
                        return;
                    }
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "图像".into());
                    post_toast(hwnd, format!("已保存 {}", truncate_chars(&name, 26)));
                }
                Err(e) => post_toast(hwnd, format!("快速保存失败：{}", truncate_chars(&e, 24))),
            }
        });
    }

    /// `Ctrl+V`：从剪贴板图片（或复制的图片/动图文件）替换当前贴图内容。
    pub(super) fn paste_replace_from_clipboard(&mut self) {
        if !self.private && crate::output::clipboard::private_content() {
            self.show_toast("请直接从剪贴板创建私密贴图");
            return;
        }
        if let Ok(pm) = clipboard::read_image() {
            if self.replace_content(pm).is_ok() {
                self.start_quiet_ocr();
                self.show_toast("已从剪贴板替换");
            }
            return;
        }
        if let Some(path) = clipboard::read_image_file_path_from_hdrop()
            && let Ok(loaded) = anim::load_image_from_path(&path)
        {
            match loaded {
                anim::LoadedImage::Static(pm) => {
                    if self.replace_content(pm).is_ok() {
                        self.start_quiet_ocr();
                        self.show_toast("已从剪贴板文件替换");
                    }
                }
                anim::LoadedImage::Animated(pin_anim) => {
                    if let Some(first) = pin_anim.frames.first()
                        && let Some(straight) = scale::unpremultiply_pixmap(&first.raw_premul)
                        && self.replace_content(straight).is_ok()
                    {
                        self.attach_anim(pin_anim);
                        self.show_toast("已替换为动图");
                    }
                }
            }
            return;
        }
        self.show_toast("剪贴板无可用图像");
    }

    /// `Shift+Q` / 右键「表格识别复制 (TSV)」。
    pub(super) fn copy_table_tsv_action(&mut self) {
        self.request_document_copy(PendingOcrAction::CopyTableTsv);
    }
    pub(super) fn copy_doc_markdown_action(&mut self) {
        self.request_document_copy(PendingOcrAction::CopyDocMarkdown);
    }

    fn request_document_copy(&mut self, act: PendingOcrAction) {
        let ticket = crate::output::clipboard::CopyTicket::begin(self.private);
        if self
            .ocr
            .as_ref()
            .is_some_and(|o| matches!(&o.view.state, OcrState::Ready(_)))
        {
            self.finish_document_copy(act, ticket);
            return;
        }
        self.pending_ocr_action = Some((act, ticket));
        if !self.ocr.as_ref().is_some_and(|o| o.job.is_some()) {
            self.start_background_ocr_for_action();
        }
        if self.pending_ocr_action.is_some() {
            self.show_toast("正在本地识字…");
        }
    }

    pub(super) fn finish_document_copy(&mut self, act: PendingOcrAction, ticket: crate::output::clipboard::CopyTicket) {
        let Some(OcrState::Ready(doc)) = self.ocr.as_ref().map(|o| &o.view.state) else {
            return;
        };
        let pm = self.export_content();
        let (text, notice) = match act {
            PendingOcrAction::CopyTableTsv => {
                let Some(grid) = crate::ocr::table::extract_table(doc, pm.as_ref()) else {
                    self.show_toast("未检测到表格结构");
                    return;
                };
                (grid.to_tsv(), format!("已复制表格 ({}×{})", grid.rows, grid.cols))
            }
            PendingOcrAction::CopyDocMarkdown => {
                let sdoc = crate::ocr::document::extract_document(doc, pm.as_ref());
                (
                    sdoc.to_markdown(),
                    format!("已复制 Markdown ({} 块)", sdoc.blocks.len()),
                )
            }
        };
        if text.is_empty() {
            self.show_toast("未识别到文档内容");
            return;
        }
        match ticket.text(&text) {
            Ok(()) => self.show_toast(notice),
            Err(e) => self.show_toast(e),
        }
    }

    pub(super) fn decode_qr_or_barcode_action(&mut self) {
        self.finalize_preview();
        let Some(pm) = self.export_content() else {
            return;
        };
        let qrs = crate::ocr::qr::decode(&pm);
        let barcodes = crate::ocr::barcode::decode_barcodes(&pm);
        if qrs.is_empty() && barcodes.is_empty() {
            self.show_toast("未检测到二维码或条码");
            return;
        }
        let mut payloads = Vec::with_capacity(qrs.len() + barcodes.len());
        for q in &qrs {
            payloads.push(q.text.as_str());
        }
        for b in &barcodes {
            payloads.push(b.text.as_str());
        }
        let joined = payloads.join("\n");
        if let Err(e) = crate::output::clipboard::CopyTicket::begin(self.private).text(&joined) {
            self.show_toast(e);
            return;
        }

        let toast = if qrs.len() + barcodes.len() > 1 {
            format!("已复制 {} 个码值", qrs.len() + barcodes.len())
        } else if let Some(q) = qrs.first() {
            format!("QR: {}", truncate_chars(&q.text, 28))
        } else {
            let b = &barcodes[0];
            format!("{}: {}", b.format, truncate_chars(&b.text, 26))
        };
        self.show_toast(toast);
    }

    /// `Alt+C`：采样贴图内光标所指像素并复制 `#RRGGBB`。
    pub(super) fn pick_color_under_cursor(&mut self) {
        if self.is_collapsed() {
            self.show_toast("请先展开缩略图再取色");
            return;
        }
        let (pt, rect) = unsafe {
            let mut p = POINT::default();
            let mut r = RECT::default();
            let _ = GetCursorPos(&mut p);
            let _ = GetWindowRect(self.hwnd(), &mut r);
            (p, r)
        };
        let cx = pt.x - rect.left;
        let cy = pt.y - rect.top + self.viewport_scroll_y();
        let s = self.scale();
        let off = self.pad as f32 * s;
        let rx_f = (cx as f32 - off) / s;
        let ry_f = (cy as f32 - off) / s;
        if rx_f < 0.0 || ry_f < 0.0 || rx_f >= self.raw.width() as f32 || ry_f >= self.raw.height() as f32 {
            self.show_toast("请将光标移至贴图内取色");
            return;
        }
        let rx = (rx_f.floor() as u32).min(self.raw.width().saturating_sub(1));
        let ry = (ry_f.floor() as u32).min(self.raw.height().saturating_sub(1));
        if let Some(hex) = sample_hex_from_premul(&self.raw, rx, ry) {
            if let Err(e) = crate::output::clipboard::CopyTicket::begin(self.private).text(&hex) {
                self.show_toast(e);
                return;
            }
            self.show_toast(format!("已取色 {hex}"));
        }
    }

    /// 提取生成二维码贴图的候选文本（优先本贴图 OCR 选中/全文，其次剪贴板文本）。
    pub(super) fn candidate_qr_text(&self) -> Option<String> {
        if let Some(ocr) = self.ocr.as_ref()
            && let Some(text) = ocr.view.copy_text()
        {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        if let Some(txt) = clipboard::read_text() {
            let trimmed = txt.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        None
    }
}

/// 从用户持久化的 `config.toml` 加载快速保存设置与 JPEG 导出画质（读取失败时平滑回退默认值）。
pub(super) fn load_pin_quick_save_prefs() -> (QuickSaveConfig, u8) {
    match crate::settings::Config::load() {
        Ok(cfg) => (cfg.quick_save, cfg.jpeg_quality.clamp(1, 100)),
        Err(_) => {
            let def = crate::settings::Config::default();
            (def.quick_save, def.jpeg_quality.clamp(1, 100))
        }
    }
}

/// 按给定 `QuickSaveConfig` 与 `jpeg_quality` 执行贴图快速保存：
/// 遵循配置的保存目录、文件名模板、图片格式、同名策略与 JPEG 画质。
pub(super) fn save_pin_quickly_with_config(
    pixmap: &Pixmap,
    cfg: &QuickSaveConfig,
    jpeg_quality: u8,
    now: &crate::output::quick::TimeParts,
) -> Result<std::path::PathBuf, String> {
    let ctx = crate::output::quick::TemplateContext {
        width: pixmap.width(),
        height: pixmap.height(),
        ..Default::default()
    };
    crate::output::quick::save_encoded(pixmap, cfg, now, Some(&ctx), jpeg_quality.clamp(1, 100)).map(|(path, _)| path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::SaveFormat;

    #[test]
    fn base64_matches_rfc4648_test_vectors() {
        assert_eq!(encode_base64(b""), "");
        assert_eq!(encode_base64(b"f"), "Zg==");
        assert_eq!(encode_base64(b"fo"), "Zm8=");
        assert_eq!(encode_base64(b"foo"), "Zm9v");
        assert_eq!(encode_base64(b"foob"), "Zm9vYg==");
        assert_eq!(encode_base64(b"fooba"), "Zm9vYmE=");
        assert_eq!(encode_base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn markdown_data_uri_starts_with_valid_png_prefix() {
        let mut pm = Pixmap::new(4, 4).unwrap();
        pm.fill(tiny_skia::Color::from_rgba8(20, 20, 19, 255));
        let md = encode_markdown_data_uri(&pm).expect("应生成 Markdown Data URI");
        assert!(md.starts_with("![pin](data:image/png;base64,iVBORw0KGgo"));
        assert!(md.ends_with(')'));
    }

    #[test]
    fn sample_hex_unpremultiplies_opaque_and_semitransparent_pixels() {
        // premul: straight [200, 100, 50, 128] -> [100, 50, 25, 128]
        let data = vec![217, 119, 87, 255, 100, 50, 25, 128];
        let pm = Pixmap::from_vec(data, tiny_skia::IntSize::from_wh(2, 1).unwrap()).unwrap();
        assert_eq!(sample_hex_from_premul(&pm, 0, 0).as_deref(), Some("#D97757"));
        let semi = sample_hex_from_premul(&pm, 1, 0).unwrap();
        assert!(semi.starts_with('#') && semi.len() == 7);
        assert!(sample_hex_from_premul(&pm, 2, 0).is_none());
    }

    #[test]
    fn alignment_layouts_place_pins_with_exact_gaps_and_wrap() {
        let rects = vec![(100, 80, 200, 100), (500, 300, 220, 140), (20, 40, 240, 90)];
        let h = compute_horizontal_alignment(&rects, (0, 0, 1920, 1080), 12);
        assert_eq!(h[0], (20, 40));
        assert_eq!(h[1], (20 + 200 + 12, 40));
        assert_eq!(h[2], (20 + 200 + 12 + 220 + 12, 40));

        // 窄屏幕触发自动折行
        let wrapped = compute_horizontal_alignment(&rects, (0, 0, 480, 1080), 12);
        assert_eq!(wrapped[0], (20, 40));
        assert_eq!(wrapped[1], (232, 40));
        assert_eq!(wrapped[2], (20, 40 + 140 + 12));

        let v = compute_vertical_alignment(&rects, (0, 0, 1920, 1080), 12);
        assert_eq!(v[0], (20, 40));
        assert_eq!(v[1], (20, 40 + 100 + 12));
        assert_eq!(v[2], (20, 40 + 100 + 12 + 140 + 12));
    }

    #[test]
    fn non_destructive_bake_leaves_clean_raw_untouched() {
        let mut clean = Pixmap::new(40, 40).unwrap();
        clean.fill(tiny_skia::Color::from_rgba8(250, 249, 245, 255));
        let obj = Object {
            kind: crate::editor::Kind::Rect {
                a: Point::new(5.0, 5.0),
                b: Point::new(35.0, 35.0),
                radius: 0.0,
                filled: true,
            },
            style: crate::editor::Style::new([217, 119, 87, 255], 2.0),
        };
        let baked = bake_clean_with_annotations(&clean, &[obj]);
        // clean 中心保持暖白，baked 中心变为暖陶土
        let mid = (20 * 40 + 20) * 4;
        assert_eq!(&clean.data()[mid..mid + 4], &[250, 249, 245, 255]);
        assert_eq!(&baked.data()[mid..mid + 4], &[217, 119, 87, 255]);
    }

    #[test]
    fn quick_save_pin_helper_respects_user_dir_template_format_and_jpeg_quality() {
        let root = std::env::temp_dir().join(format!("loupe-pin-qsave-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);

        let mut pm = Pixmap::new(64, 64).unwrap();
        for y in 0..64u32 {
            for x in 0..64u32 {
                let o = ((y * 64 + x) * 4) as usize;
                pm.data_mut()[o..o + 4].copy_from_slice(&[
                    ((x * 9 + y * 5) % 256) as u8,
                    (((x * 7) ^ (y * 13)) % 256) as u8,
                    ((y * 11 + x * 3) % 256) as u8,
                    255,
                ]);
            }
        }
        let t = crate::output::quick::TimeParts {
            y: 2026,
            mo: 11,
            d: 25,
            h: 20,
            mi: 5,
            s: 9,
            unix_ms: 1_795_000_000_000,
        };

        let cfg_jpg_low = QuickSaveConfig {
            dir: Some(root.join("custom").to_string_lossy().into_owned()),
            name: Some("pin_$yyyy-MM-dd$".into()),
            format: SaveFormat::Jpeg,
            on_exist: crate::settings::ExistingFile::Rename,
            notify: false,
            also_copy: false,
            legacy_template: None,
        };
        let low_path = save_pin_quickly_with_config(&pm, &cfg_jpg_low, 25, &t).expect("低画质 JPEG 应保存成功");
        let hi_path = save_pin_quickly_with_config(&pm, &cfg_jpg_low, 96, &t).expect("高画质 JPEG 应保存成功");

        assert_eq!(low_path, root.join("custom").join("pin_2026-11-25.jpg"));
        assert_eq!(hi_path, root.join("custom").join("pin_2026-11-25-1.jpg"));
        let low_bytes = std::fs::read(&low_path).unwrap();
        let hi_bytes = std::fs::read(&hi_path).unwrap();
        assert!(low_bytes.starts_with(&[0xFF, 0xD8]) && hi_bytes.starts_with(&[0xFF, 0xD8]));
        assert!(
            low_bytes.len() < hi_bytes.len(),
            "JPEG 画质设置应实际生效：low={} hi={}",
            low_bytes.len(),
            hi_bytes.len()
        );

        // WebP 格式与覆盖策略同样生效
        let cfg_webp = QuickSaveConfig {
            dir: Some(root.join("webp").to_string_lossy().into_owned()),
            name: Some("card_$HH$-$mm$".into()),
            format: SaveFormat::Webp,
            on_exist: crate::settings::ExistingFile::Overwrite,
            notify: false,
            also_copy: false,
            legacy_template: None,
        };
        let p1 = save_pin_quickly_with_config(&pm, &cfg_webp, 92, &t).expect("WebP 应保存成功");
        let p2 = save_pin_quickly_with_config(&pm, &cfg_webp, 92, &t).expect("Overwrite 应复用原路径");
        assert_eq!(p1, root.join("webp").join("card_20-05.webp"));
        assert_eq!(p2, p1);
        let webp_bytes = std::fs::read(&p1).unwrap();
        assert_eq!(&webp_bytes[0..4], b"RIFF");
        assert_eq!(&webp_bytes[8..12], b"WEBP");

        let _ = std::fs::remove_dir_all(&root);
    }
}
