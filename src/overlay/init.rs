// SPDX-License-Identifier: GPL-3.0-only
//! 覆盖层初始化：原图 / 暗图 / 上屏图三份像素缓冲与 DIB 上屏面，
//! 以及运行时字段的初始值。从 `mod.rs` 拆出，控制单文件规模。

use tiny_skia::Pixmap;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::Ime::HIMC;

use crate::capture::CapturedScreen;
use crate::editor::{self, Document};

use super::Overlay;
use super::OverlayOpts;
use super::interaction::Phase;
use super::surface;
use super::toolbar;

impl Overlay {
    pub(super) fn new(mut capture: CapturedScreen, opts: OverlayOpts) -> Result<Self, String> {
        let OverlayOpts {
            palette,
            tool_keys,
            longshot_key,
            fullscreen_key,
            last_area_key,
            save_key,
            save_modifiers,
            quick_save_key,
            quick_save_modifiers,
            quick_save,
            visibility,
            confirm_cancel,
            pin_key,
            pin_modifiers,
            // 再次截图键只用于 `run` 里注册热键（`recapture::register`），覆盖层自身不保存
            recapture_key: _,
            recapture_modifiers: _,
            double_click,
            ocr_after_copy,
            beautify_enabled,
            window_snap,
            control_snap,
            colors,
            color_index: start_color_hint,
            save,
            ui_scale,
            shot_history,
            line_style,
            arrow_style,
            glow_opacity,
            badge_mark,
            pin_edit,
            pick_record,
            agent_pick,
            protected_windows,
        } = opts;
        let private = pin_edit.as_ref().is_some_and(|p| p.private);
        let protected_windows = if pin_edit.is_some() {
            Vec::new()
        } else {
            crate::capture::protected::to_canvas_coords(&protected_windows, capture.origin_x, capture.origin_y)
        };
        let (w, h) = (capture.width, capture.height);
        // 普通截图在创建遮罩前抓取当前鼠标指针精灵，供反引号键实时开关与导出烘焙
        let captured_cursor = if pin_edit.is_none() {
            super::cursor_capture::capture_live_cursor(capture.origin_x, capture.origin_y)
        } else {
            None
        };
        let Some(size) = tiny_skia::IntSize::from_wh(w, h) else {
            return Err("虚拟屏幕尺寸非法".into());
        };
        let rgba = std::mem::take(&mut capture.rgba);
        let mut original = Pixmap::from_vec(rgba, size).ok_or("创建原图像素图失败")?;
        let timing = crate::perf::enabled();
        let t_init = std::time::Instant::now();
        let mut dimmed = original.clone();
        let t_clone1 = t_init.elapsed();
        // 暗化（预生成暗图）：覆盖黑色 alpha=120，多线程分块整数乘法。
        // 贴图编辑模式不暗化：窗口外桌面不受影响，窗口内只多出一点余量。
        if pin_edit.is_none() {
            surface::dim_pixmap(&mut dimmed, surface::dim_k());
        }
        let t_dim = t_init.elapsed();
        let mut display = dimmed.clone();
        let t_clone2 = t_init.elapsed();

        // 贴图编辑 / 长图独立标注模式：
        // - 若原图尺寸与可见视口一致，直接盖印到三份底图（经典紧致路径）；
        // - 若原图宽或高超出可见视口，交由 `EditScroll` 持有 1:1 完整原图，底图保持干净窗口背景。
        let mut edit_source = None;
        let (selection, locked_selection, standalone_edit, pin_edit_target, edit_scroll) = match pin_edit {
            Some(pe) => {
                let rect = super::geometry::SelRect {
                    x: pe.rect.0,
                    y: pe.rect.1,
                    w: pe.rect.2 as i32,
                    h: pe.rect.3 as i32,
                };
                let es = if pe.pixels.width() > pe.rect.2 || pe.pixels.height() > pe.rect.3 {
                    Some(
                        super::edit_scroll::EditScroll::new(pe.pixels, pe.rect.2, pe.rect.3, pe.initial_scroll)
                            .ok_or("无法分配编辑视口")?,
                    )
                } else {
                    for dst in [&mut original, &mut dimmed, &mut display] {
                        surface::stamp(dst, &pe.pixels, rect.x, rect.y);
                    }
                    edit_source = Some(pe.pixels);
                    None
                };
                (Some(rect), true, pe.standalone_outputs, Some(pe.target), es)
            }
            None => (None, false, false, None, None),
        };

        // 创建上屏用 DIB section（BGRA、top-down），像素直接写入其内存。
        let (mem_dc, dib_bmp, dib_bits) = surface::create_dib_surface(w, h)?;
        if timing {
            eprintln!(
                "[loupe] 初始化：原图 clone {t_clone1:?}，暗化 {:?}，暗图 clone {:?}，DIB {:?}",
                t_dim - t_clone1,
                t_clone2 - t_dim,
                t_init.elapsed() - t_clone2
            );
        }

        // 开局模式：普通截图 = 移动选区；贴图编辑模式选区锁定、挪不了，
        // 直接进绘制态（否则拖拽无反应），工具固定矩形。
        let start_mode = if locked_selection {
            editor::Mode::Draw(editor::Tool::Rect)
        } else {
            editor::Mode::Move
        };
        let start_color = visibility.settle_color(start_color_hint.min(editor::SWATCH_COUNT - 1));
        // 渐变只存在运行时：基准色取当前纯色，套数从 0 起
        let gradient_base = colors[start_color.min(editor::SOLID_COUNT - 1)];
        let gradient = editor::Gradient::nth(gradient_base, 0);

        let beautify = crate::render::beautify::BeautifyConfig {
            enabled: beautify_enabled,
            ..Default::default()
        };

        Ok(Self {
            capture,
            original,
            dimmed,
            display,
            palette,
            ui_scale,
            ui_monitor_rect: None,
            // 界面缩放：手动倍率或按光标所在显示器的 DPI + 分辨率自动
            ui: super::ui::Ui::resolve(ui_scale),
            selection,
            capture_mode: super::irregular::CaptureMode::Rect,
            irregular_mask: None,
            drag_orig_mask: None,
            lasso_pts: Vec::new(),
            lasso_dragging: false,
            poly_pts: Vec::new(),
            poly_hover: None,
            multi_windows: Vec::new(),
            mode_pill: None,
            mode_pill_hover: None,
            first_paint: true,
            phase: Phase::Adjusting,
            drag: None,
            doc: Document::new(),
            // 开局回落（R5）：默认色块被隐藏时落到第一个可见色块
            mode: start_mode,
            last_shape: editor::Tool::Rect,
            last_pen: editor::Tool::Freehand,
            last_arrow_line: editor::Tool::Arrow,
            double_click,
            ocr_after_copy,
            window_snap,
            snap: super::snap::Snap::default(),
            control_snap,
            uia: super::uia::Uia::default(),
            fade_step: 0,
            tool_keys,
            longshot_key,
            fullscreen_key,
            last_area_key,
            // 保存 / 快速保存：键位、配置、在途与提示收在一个字段里
            quick: super::quicksave::QuickSave {
                save_key,
                save_modifiers,
                key: quick_save_key,
                modifiers: quick_save_modifiers,
                config: quick_save,
                pending: None,
                keep_open: false,
                repeat: None,
            },
            visibility,
            confirm_cancel,
            cancel_arm: None,
            cancel_hint: None,
            pin_key,
            pin_modifiers,
            save,
            color_index: start_color,
            colors,
            gradient,
            gradient_base,
            gradient_count: 0,
            line_width: editor::DEFAULT_LINE_WIDTH,
            highlight_width: 24.0,
            opacity: 1.0,
            line_style,
            line_shape: editor::LineShape::Straight,
            polyline_drawing: false,
            highlight_brush: false,
            arrow_style,
            glow_opacity: editor::clamp_glow_opacity(glow_opacity as i32),
            erasing: false,
            erased_any: false,
            blur_radius: editor::DEFAULT_BLUR_RADIUS,
            blur_mode: editor::BlurMode::Mosaic,
            blur_solid_auto_bg: false,
            blur_brush: false,
            bar_offset: (0, 0),
            bar_drag: None,
            blur_slider_drag: None,
            auto_mosaic: None,
            smart_mask_cache: None,
            smart_mask: None,
            pending_cand_toggle: None,
            last_blur_obj: None,
            loupe_zoom: editor::DEFAULT_LOUPE_ZOOM,
            font_size: editor::DEFAULT_FONT_SIZE,
            number_font_size: editor::DEFAULT_NUMBER_FONT_SIZE,
            badge_mark,
            badge_style: editor::BadgeStyle::FilledCircle,
            serial_format: editor::SerialFormat::Arabic,
            next_number_override: None,
            size_slider_drag: None,
            popover: None,
            font_family: std::sync::Arc::from(editor::DEFAULT_FONT_FAMILY),
            bold: false,
            italic: false,
            text_card_bg: false,
            text_outlined: true,
            beautify,
            show_grid: false,
            relative_coords: false,
            captured_cursor,
            show_cursor: crate::settings::tuning::get().shot.cursor,
            history: shot_history,
            frame_id: 1,
            private,
            series: Default::default(),
            history_live: None,
            history_idx: None,
            region_hist_idx: None,
            notice_toast: None,
            protected_windows,
            active_protected_hint: None,
            active_protected_rect: None,
            protected_cursor: None,
            protected_monitor_rect: None,
            quick_ocr: None,
            color_edit: false,
            color_edit_before: None,
            filled: false,
            draft: None,
            reversed_draft: false,
            pending_click: None,
            down_started_draw: false,
            selected: None,
            ctrl_drag: None,
            obj_drag: None,
            locked_selection,
            standalone_edit,
            pin_edit_target,
            edit_scroll,
            edit_source,
            last_cursor: (0, 0),
            wheel_remainder: Default::default(),
            text_edit: None,
            bar: None,
            tip: toolbar::tip::Tip::default(),
            magnifier: super::magnifier::Magnifier::default(),
            ocr: None,
            hwnd: HWND::default(),
            ime_old: HIMC(std::ptr::null_mut()),
            ime_owned: false,
            main_hwnd: HWND::default(),
            cancelled: true,
            viewport: None,
            record_viewport: None,
            pick_record,
            agent_pick,
            mem_dc,
            dib_bmp,
            dib_bits,
            repaint_batch: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::settings::Config;

    #[test]
    fn beautify_enabled_persists_roundtrip_without_clobbering_other_fields() {
        let dir = std::env::temp_dir().join(format!("loupe-beautify-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("config.toml");
        let _ = std::fs::remove_file(&path);

        assert!(!Config::load_from_path(&path).unwrap().beautify_enabled);

        let base = Config {
            jpeg_quality: 87,
            ..Default::default()
        };
        base.save_to_path(&path).unwrap();

        let mut prefs = Config::load_from_path(&path).unwrap();
        prefs.beautify_enabled = true;
        prefs.save_to_path(&path).unwrap();
        assert!(Config::load_from_path(&path).unwrap().beautify_enabled);
        let reloaded = Config::load_from_path(&path).unwrap();
        assert!(reloaded.beautify_enabled);
        assert_eq!(reloaded.jpeg_quality, 87);

        let mut prefs = Config::load_from_path(&path).unwrap();
        prefs.beautify_enabled = false;
        prefs.save_to_path(&path).unwrap();
        assert!(!Config::load_from_path(&path).unwrap().beautify_enabled);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
