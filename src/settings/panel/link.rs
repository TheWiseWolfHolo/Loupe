// SPDX-License-Identifier: GPL-3.0-only
//! 设置面板右侧按钮绘制（恢复默认 / 打开文件夹 / 变量说明 / 复制诊断信息 / 开源链接）。

use tiny_skia::Pixmap;

use crate::overlay::geometry::SelRect;
use crate::overlay::shape::rounded_rect;
use crate::render::glass::{LensStyle, render_glass_lens};
use crate::render::text::{self as dwrite, FontSpec};

use super::Panel;
use super::controls::{LABEL_FONT, Row, RowId};
use super::draw::{draw_spec_centered, draw_spec_vcenter};

/// MI-GAN 离线擦除模型行右侧控件状态分类。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MiganBadgeTone {
    Action,
    Busy,
    Ready,
}

/// MI-GAN 离线擦除模型行视图模型（纯函数计算，便于单测全状态）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct MiganRowView {
    pub status_text: String,
    pub status_is_error: bool,
    pub button_text: &'static str,
    pub tone: MiganBadgeTone,
    pub actionable: bool,
}

/// 根据安装态、ONNX Runtime 可用性与后台下载状态计算 MI-GAN 行文案、徽章样式与可点击性。
pub(super) fn migan_row_view(
    installed: bool,
    runtime_ready: bool,
    status: &crate::ocr::inpaint_onnx::DownloadStatus,
) -> MiganRowView {
    use crate::ocr::inpaint_onnx::DownloadStatus;
    if installed || matches!(status, DownloadStatus::Ready) {
        if runtime_ready {
            return MiganRowView {
                status_text: "已就绪".to_string(),
                status_is_error: false,
                button_text: "已就绪",
                tone: MiganBadgeTone::Ready,
                actionable: false,
            };
        }
        return MiganRowView {
            status_text: "缺 ONNX Runtime · 请运行 install-models.ps1".to_string(),
            status_is_error: true,
            button_text: "缺运行时",
            tone: MiganBadgeTone::Busy,
            actionable: false,
        };
    }
    match status {
        DownloadStatus::Idle => MiganRowView {
            status_text: "未下载 · 使用快速算法".to_string(),
            status_is_error: false,
            button_text: "下载",
            tone: MiganBadgeTone::Action,
            actionable: true,
        },
        DownloadStatus::Downloading(pct) => MiganRowView {
            status_text: format!("下载中 {}%", (*pct).min(100)),
            status_is_error: false,
            button_text: "下载中…",
            tone: MiganBadgeTone::Busy,
            actionable: false,
        },
        DownloadStatus::Failed(err) => {
            let brief = crate::app::cloud_pill::truncate_notice(err, 22);
            let msg = if brief.is_empty() {
                "下载失败".to_string()
            } else {
                brief
            };
            MiganRowView {
                status_text: msg,
                status_is_error: true,
                button_text: "下载",
                tone: MiganBadgeTone::Action,
                actionable: true,
            }
        }
        DownloadStatus::Ready => unreachable!("handled above"),
    }
}

/// 读取当前真实的 MI-GAN 模型行状态。
pub(super) fn migan_current_view() -> MiganRowView {
    let installed = crate::ocr::inpaint_onnx::is_model_installed();
    let runtime_ready = crate::ocr::inpaint_onnx::is_runtime_available();
    let status = crate::ocr::inpaint_onnx::download_status();
    migan_row_view(installed, runtime_ready, &status)
}

/// MI-GAN 模型按钮当前是否可点击下载。
pub(super) fn migan_is_actionable() -> bool {
    migan_current_view().actionable
}

/// 按可用像素宽度截断状态文案，确保与左侧长标签零重叠。
fn fit_text_to_width(text: &str, spec: &FontSpec, max_w: f32) -> String {
    if max_w <= 0.0 {
        return String::new();
    }
    if dwrite::measure(text, spec).0 <= max_w {
        return text.to_string();
    }
    let mut out = String::new();
    for ch in text.chars() {
        let mut candidate = out.clone();
        candidate.push(ch);
        candidate.push('…');
        if dwrite::measure(&candidate, spec).0 > max_w {
            break;
        }
        out.push(ch);
    }
    if out.is_empty() {
        String::new()
    } else {
        out.push('…');
        out
    }
}

/// 按钮行固定文案。
pub(super) fn fixed_button_text(id: RowId) -> Option<&'static str> {
    match id {
        RowId::ResetKeys => Some("全部恢复默认"),
        RowId::SaveOpenFolder => Some("打开文件夹"),
        RowId::OpenLogFolder => Some("打开文件夹"),
        RowId::ExportConfig => Some("导出…"),
        RowId::ImportConfig => Some("导入…"),
        RowId::VarHelp => Some("变量说明"),
        RowId::ResetPrompts => Some("恢复默认"),
        RowId::AboutRepo => Some("GitHub"),
        RowId::AboutThirdParty => Some("查看声明"),
        RowId::AboutIssue => Some("提交 Issue"),
        _ => None,
    }
}

/// 按钮行当前文案（含动态更新与 MI-GAN 模型下载状态按钮）。
pub(super) fn button_text(id: RowId) -> String {
    if id == RowId::CheckUpdate {
        return crate::update::state::button(&crate::update::state::phase()).0;
    }
    if id == RowId::MiganModel {
        return migan_current_view().button_text.to_string();
    }
    fixed_button_text(id).unwrap_or("").to_string()
}

/// 「关于」行右侧的诊断复制按钮文案（本地离线，不跳外部网站）。
pub(super) const ABOUT_BTN_TEXT: &str = "复制诊断信息";

fn btn_font(s: f32) -> FontSpec {
    FontSpec::ui_medium(13.5 * s)
}

/// 按钮几何（纯计算，绘制与命中共用）。
fn btn_geom(control: SelRect, text_w: f32, s: f32) -> SelRect {
    let pad = 14.0 * s;
    // 行高 46 的页面用 30 高按钮；通用页行高 32，按钮收到 26 才留得出上下间隙
    let bh = ((30.0 * s) as i32).min(control.h - (6.0 * s) as i32);
    let bw = ((text_w + pad * 2.0) as i32).clamp((72.0 * s) as i32, control.w);
    SelRect {
        x: control.x + control.w - bw,
        y: control.y + (control.h - bh) / 2,
        w: bw,
        h: bh,
    }
}

/// 按钮行的按钮矩形（绘制与鼠标命中共用）。
pub(super) fn button_rect(panel: &Panel, row: &Row) -> SelRect {
    let text = button_text(row.id);
    let (tw, _) = dwrite::measure(&text, &btn_font(panel.scale));
    btn_geom(row.control, tw, panel.scale)
}

/// 「关于」行诊断按钮的矩形（绘制与命中共用）。
pub(super) fn about_button_rect(panel: &Panel, row: &Row) -> SelRect {
    let (tw, _) = dwrite::measure(ABOUT_BTN_TEXT, &btn_font(panel.scale));
    btn_geom(row.control, tw, panel.scale)
}

/// 「关于」行右侧按钮。
pub(super) fn draw_about_button(pixmap: &mut Pixmap, panel: &Panel, row: &Row, hovered: bool) {
    let btn = about_button_rect(panel, row);
    paint_button(pixmap, panel, btn, ABOUT_BTN_TEXT, hovered, false, true);
}

/// 通用按钮外观：雕塑透光液态玻璃胶囊；悬停抬升反光，主强调态采用光学湛蓝染色玻璃。
pub(super) fn paint_button(
    pixmap: &mut Pixmap,
    panel: &Panel,
    btn: SelRect,
    text: &str,
    hovered: bool,
    emphasized: bool,
    enabled: bool,
) {
    let p = panel.palette;
    let s = panel.scale;
    let dark = p.bg[0] < 128;
    let rad = (btn.h as f32 * 0.46).min(12.0 * s);
    let (style, fg) = if !enabled {
        (LensStyle::Field { focused: false }, p.text_dim)
    } else if emphasized {
        (LensStyle::TintedAccent, p.on_accent)
    } else if hovered {
        (LensStyle::Active, p.accent_text)
    } else {
        (
            LensStyle::Keycap {
                hovered: false,
                capturing: false,
            },
            p.text,
        )
    };
    render_glass_lens(pixmap, btn, rad, dark, s, style);
    draw_spec_centered(pixmap, btn, text, &btn_font(s), fg);
}

/// 按钮风格行绘制。
pub(super) fn draw_button(pixmap: &mut Pixmap, panel: &Panel, row: &Row, hovered: bool) {
    if row.id == RowId::CheckUpdate {
        let phase = crate::update::state::phase();
        let (text, enabled) = crate::update::state::button(&phase);
        let emphasized = crate::update::state::button_emphasis(&phase);
        let btn = button_rect(panel, row);
        // 按钮左侧给出简洁状态副文（失败原因或最新提示）
        let note = match &phase {
            crate::update::state::Phase::UpToDate => Some(("当前已是最新版本", panel.palette.success)),
            crate::update::state::Phase::Failed(err) => Some((err.as_str(), panel.palette.error)),
            _ => None,
        };
        if let Some((msg, color)) = note {
            let spec = FontSpec::ui(12.5 * panel.scale);
            let (mw, _) = dwrite::measure(msg, &spec);
            let max_left = (row.rect.x + row.label_pad) as f32 + 96.0 * panel.scale;
            let x = (btn.x as f32 - 12.0 * panel.scale - mw).max(max_left);
            if x + 16.0 * panel.scale < btn.x as f32 {
                draw_spec_vcenter(pixmap, x, row.rect.y, row.rect.h, msg, &spec, color);
            }
        }
        paint_button(pixmap, panel, btn, &text, hovered, emphasized, enabled);
        return;
    }
    if row.id == RowId::MiganModel {
        let view = migan_current_view();
        let p = panel.palette;
        let s = panel.scale;
        let btn = button_rect(panel, row);
        let label_spec = FontSpec::ui(LABEL_FONT * s);
        let (label_w, _) = dwrite::measure(row.label, &label_spec);
        let min_left = (row.rect.x + row.label_pad) as f32 + label_w + 12.0 * s;
        let avail_w = (btn.x as f32 - 12.0 * s - min_left).max(0.0);

        if view.tone == MiganBadgeTone::Ready {
            rounded_rect(pixmap, btn, 8.0 * s, p.success_soft, Some(p.success_border));
            draw_spec_centered(pixmap, btn, view.button_text, &btn_font(s), p.success);
        } else {
            let status_spec = FontSpec::ui(12.5 * s);
            let fitted = fit_text_to_width(&view.status_text, &status_spec, avail_w);
            if !fitted.is_empty() {
                let (sw, _) = dwrite::measure(&fitted, &status_spec);
                let sx = (btn.x as f32 - 12.0 * s - sw).max(min_left);
                let color = if view.status_is_error { p.error } else { p.text_dim };
                draw_spec_vcenter(pixmap, sx, row.rect.y, row.rect.h, &fitted, &status_spec, color);
            }
            paint_button(
                pixmap,
                panel,
                btn,
                view.button_text,
                hovered && view.actionable,
                false,
                view.actionable,
            );
        }
        return;
    }
    if row.id == RowId::ResetPrompts {
        let p = panel.palette;
        let s = panel.scale;
        let (custom, status) = super::multiline::status_indicator(panel);
        let dot_d = (6.0 * s).round().max(4.0) as i32;
        let dot = SelRect {
            x: row.rect.x + row.label_pad,
            y: row.rect.y + (row.rect.h - dot_d) / 2,
            w: dot_d,
            h: dot_d,
        };
        let dot_color = if custom { p.accent } else { p.icon_dim };
        rounded_rect(pixmap, dot, dot_d as f32 * 0.5, dot_color, None);
        let spec = FontSpec::ui(12.5 * s);
        let text_x = (dot.x + dot.w) as f32 + 7.0 * s;
        let text_color = if custom { p.accent_text } else { p.text_dim };
        draw_spec_vcenter(pixmap, text_x, row.rect.y, row.rect.h, status, &spec, text_color);
        let btn = button_rect(panel, row);
        paint_button(pixmap, panel, btn, "恢复默认", hovered && custom, false, custom);
        return;
    }
    let text = fixed_button_text(row.id).unwrap_or("");
    let btn = button_rect(panel, row);
    paint_button(pixmap, panel, btn, text, hovered, false, true);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::panel::controls::{Item, RowKind, Section, layout};

    #[test]
    fn fixed_buttons_keep_their_text() {
        let mut seen = Vec::new();
        for sec in Section::ALL {
            for item in layout(sec, 1.0).items {
                let Item::Row(r) = item else { continue };
                if r.kind != RowKind::Button {
                    continue;
                }
                let text = button_text(r.id);
                match r.id {
                    RowId::ResetKeys => assert_eq!(text, "全部恢复默认"),
                    RowId::SaveOpenFolder => assert_eq!(text, "打开文件夹"),
                    RowId::OpenLogFolder => assert_eq!(text, "打开文件夹"),
                    RowId::VarHelp => assert_eq!(text, "变量说明"),
                    _ => assert!(!text.is_empty(), "{:?} 按钮文案为空", r.id),
                }
                seen.push(r.id);
            }
        }
        assert!(seen.contains(&RowId::ResetKeys));
        assert!(seen.contains(&RowId::SaveOpenFolder));
        assert!(seen.contains(&RowId::OpenLogFolder));
        assert!(seen.contains(&RowId::CheckUpdate));
    }

    #[test]
    fn button_rect_stays_inside_control() {
        let c = SelRect {
            x: 400,
            y: 0,
            w: 260,
            h: 46,
        };
        let r = btn_geom(c, 60.0, 1.0);
        assert_eq!(r.x + r.w, c.x + c.w);
        assert!(r.x > c.x);
        assert!(r.h < c.h);
        let wide = btn_geom(c, 999.0, 1.0);
        assert_eq!(wide.w, c.w);
        assert_eq!(wide.x + wide.w, c.x + c.w);
    }

    #[test]
    fn about_button_fits_control_width() {
        let c = SelRect {
            x: 400,
            y: 0,
            w: 260,
            h: 46,
        };
        let (tw, _) = dwrite::measure(ABOUT_BTN_TEXT, &btn_font(1.0));
        let r = btn_geom(c, tw, 1.0);
        assert!(r.x > c.x && r.x + r.w <= c.x + c.w, "{r:?}");
        let ver = format!("v{} · {}", env!("CARGO_PKG_VERSION"), crate::brand::BUILD_TAG);
        let (vw, _) = dwrite::measure(&ver, &FontSpec::mono(13.5));
        let left_after_text = r.x as f32 - 12.0 - vw;
        assert!(left_after_text > c.x as f32 - 40.0, "版本文字与按钮间距过紧");
    }

    #[test]
    fn migan_row_view_covers_idle_downloading_ready_and_failed_states() {
        use crate::ocr::inpaint_onnx::DownloadStatus;

        let idle = migan_row_view(false, true, &DownloadStatus::Idle);
        assert_eq!(idle.status_text, "未下载 · 使用快速算法");
        assert_eq!(idle.button_text, "下载");
        assert_eq!(idle.tone, MiganBadgeTone::Action);
        assert!(idle.actionable);
        assert!(!idle.status_is_error);

        let dl = migan_row_view(false, true, &DownloadStatus::Downloading(42));
        assert_eq!(dl.status_text, "下载中 42%");
        assert_eq!(dl.button_text, "下载中…");
        assert_eq!(dl.tone, MiganBadgeTone::Busy);
        assert!(!dl.actionable);

        let ready_disk = migan_row_view(true, true, &DownloadStatus::Idle);
        assert_eq!(ready_disk.status_text, "已就绪");
        assert_eq!(ready_disk.button_text, "已就绪");
        assert_eq!(ready_disk.tone, MiganBadgeTone::Ready);
        assert!(!ready_disk.actionable);

        let ready_status = migan_row_view(false, true, &DownloadStatus::Ready);
        assert_eq!(ready_status.tone, MiganBadgeTone::Ready);
        assert!(!ready_status.actionable);

        let missing_rt = migan_row_view(true, false, &DownloadStatus::Idle);
        assert!(missing_rt.status_is_error);
        assert_eq!(missing_rt.button_text, "缺运行时");
        assert_eq!(missing_rt.tone, MiganBadgeTone::Busy);
        assert!(!missing_rt.actionable);
        assert!(missing_rt.status_text.contains("install-models.ps1"));

        let failed = migan_row_view(
            false,
            true,
            &DownloadStatus::Failed("连接 HuggingFace 超时，请检查本地代理或网络环境配置".into()),
        );
        assert!(failed.status_is_error);
        assert_eq!(failed.button_text, "下载");
        assert_eq!(failed.tone, MiganBadgeTone::Action);
        assert!(failed.actionable);
        assert!(failed.status_text.chars().count() <= 22, "错误信息应被截断");
    }
}
