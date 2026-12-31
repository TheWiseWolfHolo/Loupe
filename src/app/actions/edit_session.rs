// SPDX-License-Identifier: GPL-3.0-only
use super::*;

pub(in crate::app) fn edit_layout(
    cfg: &Config,
    cw: u32,
    ch: u32,
    anchor_pos: Option<(i32, i32)>,
    standalone: bool,
) -> crate::overlay::edit_scroll::ScrollableEditLayout {
    let ui = crate::overlay::ui::Ui::resolve(cfg.ui_scale);

    let probe = crate::overlay::geometry::SelRect {
        x: 0,
        y: 0,
        w: cw as i32,
        h: ch as i32,
    };
    let probe_bar = |stroke_row, text_row| {
        crate::overlay::toolbar::layout_ex(
            probe,
            1 << 20,
            1 << 20,
            &crate::overlay::toolbar::Shown {
                vis: &cfg.toolbar,
                stroke_row,
                number_row: false,
                shape_row: stroke_row,
                arrow_row: false,
                glow_row: false,
                text_row,
                blur_row: false,
                blur_mode: crate::editor::BlurMode::Mosaic,
                show_output: false,
                show_move: false,
                standalone_edit: standalone,
                anchor_tool: if text_row {
                    Some(crate::editor::Tool::Text)
                } else if stroke_row {
                    Some(crate::editor::Tool::Rect)
                } else {
                    None
                },
            },
            ui,
        )
        .map(|b| (b.rect.w, b.rect.h))
        .unwrap_or((0, 0))
    };
    let (sw, sh) = probe_bar(true, false);
    let (tw, th) = probe_bar(false, true);
    let (bar_w, bar_h) = (sw.max(tw), sh.max(th));
    let (ref_x, ref_y) = anchor_pos.unwrap_or_else(|| {
        let mut pt = POINT::default();
        let _ = unsafe { GetCursorPos(&mut pt) };
        (pt.x, pt.y)
    });
    let work = crate::app::pin_edit::monitor_work_area_at(ref_x, ref_y);
    crate::overlay::edit_scroll::plan_scrollable_edit_layout(cw, ch, anchor_pos, work, bar_w, bar_h, ui)
}

/// 以锁定选区模式启动标注覆盖层编辑任意 `Pixmap`（`target = 0` 表示长截图 / 独立图像标注）。
/// 无论长图有多高或多宽，均自动切换为 1:1 可滚动标注视口（支持复制 / 保存 / 快速保存 / 贴图 / 关闭）。
pub(super) fn run_standalone_pixmap_edit(
    pixmap: Pixmap,
    mut objects: Vec<crate::editor::Object>,
    anchor_pos: Option<(i32, i32)>,
    cfg: &Config,
    hinstance: HINSTANCE,
    main_hwnd: HWND,
) {
    let layout = edit_layout(cfg, pixmap.width(), pixmap.height(), anchor_pos, true);
    let (win_x, win_y, win_w, win_h) = (layout.win_x, layout.win_y, layout.win_w, layout.win_h);
    let (content_off_x, content_off_y) = (layout.content_x, layout.content_y);
    let cap = crate::capture::capture_region(win_x, win_y, win_w, win_h).unwrap_or_else(|_| {
        let mut rgba = vec![0u8; win_w as usize * win_h as usize * 4];
        for px in rgba.as_chunks_mut::<4>().0 {
            px.copy_from_slice(&[24, 24, 24, 255]);
        }
        crate::capture::CapturedScreen {
            width: win_w,
            height: win_h,
            origin_x: win_x,
            origin_y: win_y,
            rgba,
        }
    });
    let edit_opts = build_overlay_opts(
        cfg,
        None,
        Some(crate::overlay::PinEdit {
            private: false,
            rect: (content_off_x, content_off_y, layout.view_w, layout.view_h),
            pixels: pixmap,
            target: 0,
            initial_scroll: (0, 0),
            standalone_outputs: true,
        }),
        false,
    );
    for obj in &mut objects {
        obj.kind.translate(content_off_x as f32, content_off_y as f32);
    }
    let _ = crate::overlay::run_pin_edit_with_doc(cap, edit_opts, objects, hinstance, main_hwnd);
}
