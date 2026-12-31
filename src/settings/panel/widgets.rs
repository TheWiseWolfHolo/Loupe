// SPDX-License-Identifier: GPL-3.0-only
//! 面板右侧「控件」类自绘：开关胶囊、只读说明文本。
//! 从 `draw` 拆出（的保存页与子页签把那边撑过 300 行）：
//! 那边只保留「整体构图 + 行分发」，具体控件怎么画在这里。

use tiny_skia::{PathBuilder, Pixmap, Transform};

use crate::overlay::geometry::{SelRect, in_rect};
use crate::overlay::shape::{paint_of, rounded_rect};
use crate::render::glass::{GlassStyle, LensStyle, render_glass_lens, render_glass_surface, render_glass_toggle};
use crate::render::text::FontSpec;

use super::Panel;
use super::controls::{Row, RowId};
use super::draw::{draw_right_text, draw_spec_centered, draw_spec_vcenter};

/// 开关轨道矩形（绘制与聚焦框共用）。
pub(super) fn toggle_track_rect(panel: &Panel, row: &Row) -> SelRect {
    let s = panel.scale;
    let c = &row.control;
    let tw = (super::controls::TOGGLE_W as f32 * s) as i32;
    let th = (18.0 * s) as i32;
    SelRect {
        x: c.x + c.w - tw,
        y: c.y + (c.h - th) / 2,
        w: tw,
        h: th,
    }
}

/// 步进控件几何：`(外框, 减号按钮, 加号按钮)`。绘制、点击与聚焦框共用。
pub(super) fn stepper_rects(panel: &Panel, row: &Row) -> (SelRect, SelRect, SelRect) {
    let s = panel.scale;
    let inset = (3.0 * s) as i32;
    let btn_w = (26.0 * s) as i32;
    let val_w = (52.0 * s) as i32;
    let total_w = btn_w * 2 + val_w + inset * 2;
    let h = (26.0 * s) as i32;
    let frame = SelRect {
        x: row.control.x + row.control.w - total_w,
        y: row.rect.y + (row.rect.h - h) / 2,
        w: total_w,
        h,
    };
    let inner_h = h - inset * 2;
    let minus = SelRect {
        x: frame.x + inset,
        y: frame.y + inset,
        w: btn_w,
        h: inner_h,
    };
    let plus = SelRect {
        x: frame.x + frame.w - inset - btn_w,
        y: frame.y + inset,
        w: btn_w,
        h: inner_h,
    };
    (frame, minus, plus)
}

/// 点击步进控件时返回步长方向（`-GAIN_STEP_PCT` 或 `+GAIN_STEP_PCT`）。
pub(super) fn hit_stepper(panel: &Panel, row: &Row, x: i32, y: i32) -> Option<i32> {
    let (_, minus, plus) = stepper_rects(panel, row);
    if in_rect(minus, x, y) {
        Some(-super::tuning_page::GAIN_STEP_PCT)
    } else if in_rect(plus, x, y) {
        Some(super::tuning_page::GAIN_STEP_PCT)
    } else {
        None
    }
}

/// 绘制步进数值控件（`- 100% +`）：液态玻璃外槽 + 晶透活动透镜读数窗。
pub(super) fn draw_stepper(pixmap: &mut Pixmap, panel: &Panel, row: &Row) {
    let (p, s) = (panel.palette, panel.scale);
    let dark = p.bg[0] < 128;
    let gain = super::tuning_page::gain_of(panel, row.id).unwrap_or(crate::settings::DEFAULT_RECORD_GAIN);
    let pct = super::tuning_page::gain_percent(gain);
    let label = super::tuning_page::gain_label(gain);
    let (frame, minus, plus) = stepper_rects(panel, row);
    render_glass_surface(pixmap, frame, frame.h as f32 * 0.48, dark, s, GlassStyle::Dock);
    let val_rect = SelRect {
        x: minus.x + minus.w,
        y: minus.y,
        w: (plus.x - (minus.x + minus.w)).max(1),
        h: minus.h,
    };
    render_glass_lens(pixmap, val_rect, val_rect.h as f32 * 0.44, dark, s, LensStyle::Active);
    let btn_spec = FontSpec::ui_medium(14.0 * s);
    let val_spec = FontSpec::mono_medium(12.5 * s);
    draw_spec_centered(pixmap, minus, "-", &btn_spec, if pct > 0 { p.text } else { p.icon_dim });
    draw_spec_centered(pixmap, val_rect, &label, &val_spec, p.text);
    draw_spec_centered(
        pixmap,
        plus,
        "+",
        &btn_spec,
        if pct < 200 { p.text } else { p.icon_dim },
    );
}

/// 开关：胶囊轨道 + 白色滑钮。状态按行类型取。
pub(super) fn draw_toggle(pixmap: &mut Pixmap, panel: &Panel, row: &Row) {
    let p = panel.palette;
    let s = panel.scale;
    let on = match row.id {
        RowId::Autostart => panel.autostart_on,
        RowId::ConfirmCancel => panel.config.confirm_cancel,
        // 贴图位置：开 = 屏幕中间，关 = 截图原位置
        RowId::PinPosCenter => panel.config.pin_position == crate::settings::PinPosition::Center,
        // 双击贴图：开 = 缩略图折叠，关 = 关闭贴图
        RowId::PinDoubleClick => panel.config.pin_double_click == crate::settings::PinDoubleClick::Thumbnail,
        // 双击选区空白：开 = 贴图，关 = 复制
        RowId::DoubleClick => panel.config.double_click_action == crate::settings::DoubleClickAction::Pin,
        RowId::OcrAfterCopy => panel.config.ocr_after_copy == crate::settings::OcrAfterCopy::PinText,
        // 窗口吸附：开 = 悬停预览窗口矩形，关 = 只有自由框选
        RowId::WindowSnap => panel.config.window_snap,
        // 控件级捕捉：开 = 在整窗上再下钻到 UIA 子控件
        RowId::ControlSnap => panel.config.control_snap,
        // 全屏游戏时暂停热键（默认关闭）
        RowId::FullscreenPauseHotkeys => panel.config.fullscreen_pause_hotkeys,
        // 启动时恢复未关闭贴图（默认开启）
        RowId::RestorePinsOnStartup => panel.config.restore_pins_on_startup,
        RowId::ShotHistory => panel.config.shot_history_max != 0,
        // 资源管理器图片右键菜单（实时反映 HKCU 状态）
        RowId::ExplorerContextMenu => panel.shell_menu_on,
        // 启动时自动检查更新（默认关闭）
        RowId::AutoCheckUpdate => panel.config.auto_check_update,
        // 快速保存的两个开关
        RowId::SaveNotify => panel.config.quick_save.notify,
        RowId::SaveCopy => panel.config.quick_save.also_copy,
        // 云端 OCR 直通开关
        RowId::CloudOcrDirect => panel.config.tuning.cloud_ocr_direct,
        // 工具栏元素显隐：纯视觉开关，默认全开
        RowId::Toolbar(slot) => panel.config.toolbar.visible(slot),
        id => super::tuning_page::toggle_state(panel, id).unwrap_or(false),
    };
    if row.id == RowId::ShotHistory {
        super::link::paint_button(pixmap, panel, row.clear, "清空", false, false, true);
    }
    let track = toggle_track_rect(panel, row);
    render_glass_toggle(pixmap, track, on, p.bg[0] < 128, s);
}

/// 云端 OCR 状态说明卡片文案（本地离线 / 视觉模型两档各两行，保持安静留白）。
pub(super) fn cloud_ocr_note_lines(engine: crate::translate::CloudOcrEngine) -> (&'static str, &'static str) {
    match engine {
        crate::translate::CloudOcrEngine::Local => (
            "默认使用本地离线 PP-OCRv5 引擎，零联网请求。",
            "识别后可直接在截图或贴图原位拖选文字、按行复制。",
        ),
        crate::translate::CloudOcrEngine::VisionLlm => (
            "直接复用「接口」中的接口与密钥，无需重复配置。",
            "兼容 GPT / Gemini / Claude / DeepSeek-OCR / PaddleOCR-VL / Qwen-VL / New API。",
        ),
        crate::translate::CloudOcrEngine::MistralOcr => ("", ""),
    }
}

/// 只读行：右侧说明文本或安静的 Editorial 卡片说明。
pub(super) fn draw_readonly(pixmap: &mut Pixmap, panel: &Panel, row: &Row) {
    if row.id == RowId::PrintScreenHint {
        let (p, s) = (panel.palette, panel.scale);
        let rect = row.control;
        rounded_rect(pixmap, rect, 7.0 * s, p.warning_soft, Some(p.warning_border));
        let dot_r = 3.0 * s;
        let cx = rect.x as f32 + 12.0 * s + dot_r;
        let cy = rect.y as f32 + rect.h as f32 * 0.5;
        let mut pb = PathBuilder::new();
        pb.push_circle(cx, cy, dot_r);
        if let Some(path) = pb.finish() {
            pixmap.fill_path(
                &path,
                &paint_of(p.warning),
                tiny_skia::FillRule::Winding,
                Transform::identity(),
                None,
            );
        }
        let spec = FontSpec::ui_medium(12.0 * s);
        let tx = cx + dot_r + 7.0 * s;
        draw_spec_vcenter(
            pixmap,
            tx,
            rect.y,
            rect.h,
            super::keycap::PRINTSCREEN_HINT_TEXT,
            &spec,
            p.warning,
        );
        return;
    }
    if row.id == RowId::CloudOcrNote {
        let (p, s) = (panel.palette, panel.scale);
        render_glass_surface(pixmap, row.control, 12.0 * s, p.bg[0] < 128, s, GlassStyle::Dock);
        let (line1, line2) = cloud_ocr_note_lines(panel.config.cloud_ocr.engine);
        let spec = crate::render::text::FontSpec::ui(12.5 * s);
        let (_, lh) = crate::render::text::measure(line1, &spec);
        let gap = 6.0 * s;
        let total_h = lh * 2.0 + gap;
        let x = row.control.x as f32 + 14.0 * s;
        let y1 = row.control.y as f32 + (row.control.h as f32 - total_h) * 0.5;
        let y2 = y1 + lh + gap;
        crate::render::text::draw(
            pixmap,
            crate::editor::Point::new(x, y1),
            line1,
            &spec,
            p.text_dim,
            tiny_skia::Transform::identity(),
        );
        crate::render::text::draw(
            pixmap,
            crate::editor::Point::new(x, y2),
            line2,
            &spec,
            p.text_dim,
            tiny_skia::Transform::identity(),
        );
        return;
    }
    // 保存位置 / 预览两行的值由 `savepage` 绘（右对齐 + 尾部截断；）
    if matches!(row.id, RowId::QuickPreview | RowId::QuickDir) {
        super::savepage::draw(pixmap, panel, row);
        return;
    }
    draw_right_text(pixmap, panel, row, "");
}
