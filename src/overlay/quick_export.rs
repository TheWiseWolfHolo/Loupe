// SPDX-License-Identifier: GPL-3.0-only
//! 覆盖层 VIP 快捷导出：
//! - `Shift+Q`：后台离线 OCR 识别表格 → 复制 TSV（直接粘贴到 Excel / WPS）；
//! - `Shift+E`：后台离线 OCR 识别文档结构 → 复制 Markdown；
//! - `Ctrl+Shift+C`：将选区编码为 PNG Base64 Data URI → 复制 Markdown 图片语法。

use tiny_skia::Pixmap;
use windows::Win32::UI::WindowsAndMessaging::WM_APP;

use crate::ocr::{self, OcrJob, OcrOutcome};

use super::Overlay;

/// 自定义消息：后台快捷 OCR 导出完成（wparam = 任务序号 `seq`）。
pub(super) const WM_QUICK_OCR_EXPORT: u32 = WM_APP + 0x33;

/// 后台快捷 OCR 导出类型。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum QuickOcrKind {
    TableTsv,
    DocumentMarkdown,
    Translate,
}

/// 在途快捷 OCR 导出上下文。
pub(super) struct QuickOcrPending {
    pub(super) job: OcrJob,
    ticket: crate::output::clipboard::CopyTicket,
    pub(super) kind: QuickOcrKind,
    pub(super) pixmap: Option<Pixmap>,
}

impl Overlay {
    fn copy_export_text(&mut self, ticket: crate::output::clipboard::CopyTicket, text: &str, notice: &str) {
        match ticket.text(text) {
            Ok(()) => self.show_notice_toast(notice),
            Err(e) => self.show_notice_toast(&format!("复制失败，选区已保留。{e}")),
        }
    }

    /// `Shift+Q`：后台离线识别表格并复制 TSV。
    pub(super) fn on_quick_export_table(&mut self) {
        self.start_quick_ocr_export(QuickOcrKind::TableTsv, "正在识别表格…");
    }

    /// `Shift+E`：后台离线识别结构化文档并复制 Markdown。
    pub(super) fn on_quick_export_markdown(&mut self) {
        self.start_quick_ocr_export(QuickOcrKind::DocumentMarkdown, "正在识别文档…");
    }

    /// 文字入口永远只提交本地识别的文字。
    pub(super) fn on_quick_translate(&mut self) {
        if self.private {
            self.show_notice_toast("私密模式只使用本地识字");
            return;
        }
        if self.locked_selection || self.agent_pick.is_some() {
            return;
        }
        if !crate::translate::available() {
            self.show_notice_toast("请先在设置中配置翻译服务");
            return;
        }
        self.start_quick_ocr_export(QuickOcrKind::Translate, "正在识字并准备翻译…");
    }

    pub(super) fn dispatch_vision_translate_selection(&mut self) {
        if self.private {
            self.show_notice_toast("私密模式只使用本地识字");
            return;
        }
        if self.locked_selection || self.agent_pick.is_some() {
            return;
        }
        if !crate::translate::available() {
            self.show_notice_toast("请先在设置中配置看图翻译服务");
            return;
        }
        let Some(sel) = self.selection else {
            return;
        };
        let Some(cropped) = self.raw_baked_selection(sel) else {
            return;
        };
        let Ok(png) = crate::output::encode_png(&cropped) else {
            self.show_notice_toast("选区图像编码失败");
            return;
        };
        crate::translate::spawn(
            crate::translate::Job::TranslateImage(png),
            self.main_hwnd,
            crate::app::WM_TRANSLATE_DONE,
        );
        self.cancelled = true;
        self.close();
    }

    /// 工具栏「更多」菜单直接触发视觉模型识别（`formula = true` 为 LaTeX 公式，`false` 为 Markdown 文档）。
    pub(super) fn on_quick_vision(&mut self, formula: bool) {
        if self.private {
            self.show_notice_toast("私密模式只使用本地识字");
            return;
        }
        if self.locked_selection || self.agent_pick.is_some() {
            return;
        }
        let Some(sel) = self.selection else {
            return;
        };
        let Some(cropped) = self.raw_baked_selection(sel) else {
            return;
        };
        let Ok(png) = crate::output::encode_png(&cropped) else {
            self.show_notice_toast("选区图像编码失败");
            return;
        };
        let job = if formula {
            crate::translate::Job::Formula(png)
        } else {
            crate::translate::Job::Document(png)
        };
        crate::translate::spawn(job, self.main_hwnd, crate::app::WM_TRANSLATE_DONE);
        self.cancelled = true;
        self.close();
    }

    fn start_quick_ocr_export(&mut self, kind: QuickOcrKind, busy_msg: &str) {
        if self.locked_selection {
            return;
        }
        let Some(sel) = self.selection else {
            return;
        };
        let Some(cropped) = self.raw_baked_selection(sel) else {
            return;
        };
        let ticket = crate::output::clipboard::CopyTicket::begin(self.private);
        let pixmap = (!matches!(kind, QuickOcrKind::Translate)).then(|| cropped.clone());
        let job = ocr::spawn_for_hwnd(cropped, self.hwnd, WM_QUICK_OCR_EXPORT);
        self.quick_ocr = Some(QuickOcrPending {
            job,
            ticket,
            kind,
            pixmap,
        });
        self.show_notice_toast(busy_msg);
    }

    /// 后台快捷 OCR 回包：按导出模式提取表格 TSV 或文档 Markdown 并写入剪贴板。
    pub(super) fn on_quick_ocr_export_reply(&mut self, seq: u64) {
        let Some(outcome) = ocr::take_reply(self.hwnd, seq) else {
            return;
        };
        let Some(pending) = self.quick_ocr.as_ref() else {
            return;
        };
        if pending.job.seq != seq {
            return;
        }
        let pending = self.quick_ocr.take().unwrap();
        match outcome {
            OcrOutcome::Ready(doc) => match pending.kind {
                QuickOcrKind::TableTsv => {
                    if let Some(grid) = ocr::table::extract_table(&doc, pending.pixmap.as_ref()) {
                        self.copy_export_text(pending.ticket, &grid.to_tsv(), "已复制表格（TSV）");
                    } else if !doc.lines.is_empty() {
                        let fallback: String = doc
                            .lines
                            .iter()
                            .map(|l| l.text.trim())
                            .filter(|s| !s.is_empty())
                            .collect::<Vec<_>>()
                            .join("\n");
                        self.copy_export_text(pending.ticket, &fallback, "未检出表格结构，已复制纯文本");
                    } else {
                        self.show_notice_toast("选区内未识别到文字");
                    }
                }
                QuickOcrKind::DocumentMarkdown => {
                    let sdoc = ocr::document::extract_document(&doc, pending.pixmap.as_ref());
                    let md = sdoc.to_markdown();
                    if md.trim().is_empty() {
                        self.show_notice_toast("选区内未识别到文字");
                    } else {
                        self.copy_export_text(pending.ticket, &md, "已复制 Markdown");
                    }
                }
                QuickOcrKind::Translate => {
                    let text = ocr::layout::extract_text(&doc, None, true);
                    if text.trim().is_empty() {
                        self.show_notice_toast("未识别到文字，未发送图片");
                    } else {
                        crate::translate::spawn_with_ticket(
                            crate::translate::Job::Translate(text),
                            self.main_hwnd,
                            crate::app::WM_TRANSLATE_DONE,
                            pending.ticket,
                        );
                        self.cancelled = true;
                        self.close();
                    }
                }
            },
            OcrOutcome::MissingModels(_) => self.show_notice_toast("缺少本地 OCR 模型，未发送图片"),
            OcrOutcome::Failed(_) => {
                self.show_notice_toast("离线识别失败");
            }
        }
    }

    /// `Ctrl+Shift+C`：将烘焙选区编码为 Markdown Base64 图片并复制到剪贴板。
    pub(super) fn on_copy_markdown_image(&mut self) {
        let Some(sel) = self.selection else {
            return;
        };
        let Some(cropped) = self.baked_selection(sel) else {
            return;
        };
        match encode_markdown_data_uri(&cropped) {
            Ok(md) => {
                self.copy_export_text(
                    crate::output::clipboard::CopyTicket::begin(self.private),
                    &md,
                    "已复制 Markdown 图片",
                );
            }
            Err(_) => {
                self.show_notice_toast("Markdown 图片编码失败");
            }
        }
    }
}

/// 将像素图编码为标准 `![loupe](data:image/png;base64,...)` 字符串。
pub(super) fn encode_markdown_data_uri(pixmap: &Pixmap) -> Result<String, String> {
    let png = crate::output::encode_bytes(pixmap, crate::output::ExportFormat::Png, 90)?;
    Ok(format!(
        "![loupe](data:image/png;base64,{})",
        crate::output::encode_base64(&png)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_data_uri_wraps_valid_png_prefix() {
        let mut pm = Pixmap::new(4, 4).unwrap();
        pm.fill(tiny_skia::Color::from_rgba8(217, 119, 87, 255));
        let md = encode_markdown_data_uri(&pm).expect("PNG Base64 编码应成功");
        assert!(md.starts_with("![loupe](data:image/png;base64,iVBORw0KGgo"));
        assert!(md.ends_with(')'));
    }
}
