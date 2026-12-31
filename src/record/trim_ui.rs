// SPDX-License-Identifier: GPL-3.0-only
//! 录后剪辑双行悬浮控制条布局与绘制（Claude Editorial 风格）：
//! 行 1 为播放/暂停 + 可拖拽起止手柄时间轴 + 实时范围/时长读数；
//! 行 2 为格式后切换（GIF / WebP / MP4）+ 倍速档位（0.5× / 1× / 1.5× / 2×）+ 重录 / 复制文件 / 保存 / 取消。

use tiny_skia::{FillRule, PathBuilder, Pixmap, Transform};

use super::RecordFormat;
use super::bar::Button;
use super::trim::{DragTarget, PlaybackSpeed, TimelineGeom, TrimState};
use crate::editor::Point;
use crate::overlay::geometry::SelRect;
use crate::overlay::shape::{paint_of, rounded_rect};
use crate::overlay::ui::Ui;
use crate::render::icon::{self, Icon};
use crate::render::text as dwrite;
use crate::theme::Palette;

/// 剪辑阶段双行悬浮控制条基准尺寸（100% DPI 物理像素）。
pub const TRIM_BAR_W_BASE: f32 = 584.0;
pub const TRIM_BAR_H_BASE: f32 = 94.0;

const PAD_X_BASE: f32 = 10.0;
const ROW1_Y_BASE: f32 = 10.0;
const ROW1_H_BASE: f32 = 28.0;
const DIVIDER_Y_BASE: f32 = 46.0;
const ROW2_Y_BASE: f32 = 55.0;
const PILL_H_BASE: f32 = 28.0;
const PILL_R_BASE: f32 = 7.0;
const SEG_H_BASE: f32 = 24.0;
const SEG_R_BASE: f32 = 5.5;
const HANDLE_W_BASE: f32 = 11.0;
const GAP_BASE: f32 = 6.0;

/// 计算剪辑控制条上的时间轴轨道几何。
pub fn timeline_geom(bar_w: i32, ui: Ui) -> TimelineGeom {
    let pad = ui.px(PAD_X_BASE);
    let play_w = ui.px(30.0);
    let track_x = pad + play_w + ui.px(8.0);
    let time_w = ui.px(164.0);
    let track_w = (bar_w - pad - time_w - ui.px(10.0) - track_x).max(ui.px(120.0));
    TimelineGeom {
        track: SelRect {
            x: track_x,
            y: ui.px(ROW1_Y_BASE),
            w: track_w,
            h: ui.px(ROW1_H_BASE),
        },
        handle_w: ui.px(HANDLE_W_BASE),
    }
}

/// 计算剪辑阶段全部按钮命中矩形（行 1 播放按钮 + 行 2 格式、倍速与导出操作）。
pub fn trim_buttons(bar_w: i32, _bar_h: i32, ui: Ui, file_trim: bool) -> Vec<(SelRect, Button)> {
    let pad = ui.px(PAD_X_BASE);
    let gap = ui.px(GAP_BASE);
    let pill_h = ui.px(PILL_H_BASE);
    let seg_h = ui.px(SEG_H_BASE);
    let row1_y = ui.px(ROW1_Y_BASE);
    let row2_y = ui.px(ROW2_Y_BASE);
    let seg_y = row2_y + (pill_h - seg_h) / 2;
    let inset = ui.px(2.0);

    let play_rect = SelRect {
        x: pad,
        y: row1_y,
        w: ui.px(30.0),
        h: ui.px(ROW1_H_BASE),
    };

    let (w_gif, w_webp, w_mp4) = (ui.px(38.0), ui.px(46.0), ui.px(38.0));
    let x_gif = pad + inset;
    let x_webp = x_gif + w_gif + inset;
    let x_mp4 = x_webp + w_webp + inset;
    let fmt_right = x_mp4 + w_mp4 + inset;

    let speed_trough_x = fmt_right + ui.px(8.0);
    let sw = [ui.px(36.0), ui.px(28.0), ui.px(36.0), ui.px(28.0)];
    let mut sx = speed_trough_x + inset;
    let mut speed_btns = Vec::with_capacity(4);
    for (spd, w) in PlaybackSpeed::ALL.into_iter().zip(sw) {
        speed_btns.push((
            SelRect {
                x: sx,
                y: seg_y,
                w,
                h: seg_h,
            },
            Button::Speed(spd),
        ));
        sx += w + inset;
    }

    let cancel_w = ui.px(28.0);
    let cancel_x = bar_w - pad - cancel_w;
    let save_w = ui.px(54.0);
    let save_x = cancel_x - gap - save_w;
    let copy_w = ui.px(74.0);
    let copy_x = save_x - gap - copy_w;
    let rerecord_w = ui.px(48.0);
    let rerecord_x = copy_x - gap - rerecord_w;

    let mut out = vec![
        (play_rect, Button::TrimPlayPause),
        (
            SelRect {
                x: x_gif,
                y: seg_y,
                w: w_gif,
                h: seg_h,
            },
            Button::Format(RecordFormat::Gif),
        ),
        (
            SelRect {
                x: x_webp,
                y: seg_y,
                w: w_webp,
                h: seg_h,
            },
            Button::Format(RecordFormat::Webp),
        ),
        (
            SelRect {
                x: x_mp4,
                y: seg_y,
                w: w_mp4,
                h: seg_h,
            },
            Button::Format(RecordFormat::Mp4),
        ),
    ];
    out.extend(speed_btns);
    out.extend([
        (
            SelRect {
                x: rerecord_x,
                y: row2_y,
                w: rerecord_w,
                h: pill_h,
            },
            Button::TrimReRecord,
        ),
        (
            SelRect {
                x: copy_x,
                y: row2_y,
                w: copy_w,
                h: pill_h,
            },
            Button::TrimCopyFile,
        ),
        (
            SelRect {
                x: save_x,
                y: row2_y,
                w: save_w,
                h: pill_h,
            },
            Button::TrimSave,
        ),
        (
            SelRect {
                x: cancel_x,
                y: row2_y,
                w: cancel_w,
                h: pill_h,
            },
            Button::Cancel,
        ),
    ]);
    if file_trim {
        out.retain(|(_, button)| !matches!(button, Button::Format(_) | Button::Speed(_)));
    }
    out
}

/// 绘制剪辑阶段双行控制条内容（外框背景由 `bar::render` 铺好）。
#[allow(clippy::too_many_arguments)]
pub fn render_trim_bar(
    pixmap: &mut Pixmap,
    bar_w: i32,
    bar_h: i32,
    ui: Ui,
    trim: &TrimState,
    format: RecordFormat,
    file_trim: bool,
    hover: Option<Button>,
    hover_drag: Option<DragTarget>,
    p: &Palette,
) {
    let pad = ui.px(PAD_X_BASE);
    let row2_y = ui.px(ROW2_Y_BASE);
    let pill_h = ui.px(PILL_H_BASE);
    let inset = ui.px(2.0);

    let div = SelRect {
        x: pad,
        y: ui.px(DIVIDER_Y_BASE),
        w: (bar_w - pad * 2).max(1),
        h: 1,
    };
    rounded_rect(pixmap, div, 0.0, p.divider, None);

    let geom = timeline_geom(bar_w, ui);
    draw_timeline(pixmap, geom, trim, hover_drag, ui, p);

    let range_text = trim.format_time_range();
    let time_spec = dwrite::FontSpec::mono_medium(ui.f(11.5));
    let (tw, th) = dwrite::measure(&range_text, &time_spec);
    let tx = (bar_w - pad) as f32 - tw;
    let ty = geom.track.y as f32 + (geom.track.h as f32 - th) / 2.0;
    dwrite::draw(
        pixmap,
        Point::new(tx, ty),
        &range_text,
        &time_spec,
        p.text,
        Transform::identity(),
    );

    if !file_trim {
        let fmt_w = ui.px(38.0) + ui.px(46.0) + ui.px(38.0) + inset * 4;
        rounded_rect(
            pixmap,
            SelRect {
                x: pad,
                y: row2_y,
                w: fmt_w,
                h: pill_h,
            },
            ui.f(PILL_R_BASE),
            p.surface,
            Some(p.border),
        );
        let speed_x = pad + fmt_w + ui.px(8.0);
        let speed_w = ui.px(36.0) + ui.px(28.0) + ui.px(36.0) + ui.px(28.0) + inset * 5;
        rounded_rect(
            pixmap,
            SelRect {
                x: speed_x,
                y: row2_y,
                w: speed_w,
                h: pill_h,
            },
            ui.f(PILL_R_BASE),
            p.surface,
            Some(p.border),
        );
    }

    let spec_seg = dwrite::FontSpec::ui_medium(ui.f(11.5));
    let spec_btn = dwrite::FontSpec::ui_medium(ui.f(12.0));
    for (r, btn) in trim_buttons(bar_w, bar_h, ui, file_trim) {
        let hovered = hover == Some(btn);
        match btn {
            Button::TrimPlayPause => draw_play_pause_btn(pixmap, r, trim.playing, hovered, ui, p),
            Button::Format(fmt) => draw_segment_pill(pixmap, r, fmt.label(), fmt == format, hovered, &spec_seg, ui, p),
            Button::Speed(spd) => {
                draw_segment_pill(pixmap, r, spd.label(), spd == trim.speed, hovered, &spec_seg, ui, p)
            }
            Button::TrimReRecord => {
                rounded_rect(pixmap, r, ui.f(PILL_R_BASE), p.surface, Some(p.border));
                if hovered {
                    rounded_rect(pixmap, r, ui.f(PILL_R_BASE), p.row_hover, None);
                }
                draw_centered(pixmap, r, "重录", &spec_btn, p.text);
            }
            Button::TrimCopyFile => {
                rounded_rect(pixmap, r, ui.f(PILL_R_BASE), p.accent_soft, Some(p.accent));
                if hovered {
                    rounded_rect(pixmap, r, ui.f(PILL_R_BASE), p.row_hover, None);
                }
                draw_centered(pixmap, r, "复制文件", &spec_btn, p.accent_text);
            }
            Button::TrimSave => {
                let fill = if hovered { lift_rgb(p.accent) } else { p.accent };
                rounded_rect(pixmap, r, ui.f(PILL_R_BASE), fill, None);
                draw_centered(pixmap, r, "保存", &spec_btn, p.on_accent);
            }
            Button::Cancel => {
                if hovered {
                    rounded_rect(pixmap, r, ui.f(6.0), p.row_hover, None);
                }
                let cx = r.x as f32 + r.w as f32 / 2.0;
                let cy = r.y as f32 + r.h as f32 / 2.0;
                icon::draw(pixmap, Icon::Cross, cx, cy, r.w.min(r.h) as f32, p.icon);
            }
            _ => {}
        }
    }
}

/// 绘制剪辑导出编码中的双行控制条：行 1 保留锁定时间轴范围，行 2 展示真实百分比与陶土进度填充。
#[allow(clippy::too_many_arguments)]
pub fn render_trim_encoding_bar(
    pixmap: &mut Pixmap,
    bar_w: i32,
    _bar_h: i32,
    ui: Ui,
    trim: &TrimState,
    format: RecordFormat,
    encode_progress: u8,
    frame_count: usize,
    pulse_tick: u32,
    p: &Palette,
) {
    let pad = ui.px(PAD_X_BASE);
    let row2_y = ui.px(ROW2_Y_BASE);
    let pill_h = ui.px(PILL_H_BASE);
    let pct = encode_progress.min(100);

    let div = SelRect {
        x: pad,
        y: ui.px(DIVIDER_Y_BASE),
        w: (bar_w - pad * 2).max(1),
        h: 1,
    };
    rounded_rect(pixmap, div, 0.0, p.divider, None);

    // 行 1：冻结播放按钮占位 + 时间轴范围与时长读数
    let play_rect = SelRect {
        x: pad,
        y: ui.px(ROW1_Y_BASE),
        w: ui.px(30.0),
        h: ui.px(ROW1_H_BASE),
    };
    draw_play_pause_btn(pixmap, play_rect, false, false, ui, p);

    let geom = timeline_geom(bar_w, ui);
    draw_timeline(pixmap, geom, trim, None, ui, p);

    let range_text = trim.format_time_range();
    let time_spec = dwrite::FontSpec::mono_medium(ui.f(11.5));
    let (tw, th) = dwrite::measure(&range_text, &time_spec);
    let tx = (bar_w - pad) as f32 - tw;
    let ty = geom.track.y as f32 + (geom.track.h as f32 - th) / 2.0;
    dwrite::draw(
        pixmap,
        Point::new(tx, ty),
        &range_text,
        &time_spec,
        p.text_dim,
        Transform::identity(),
    );

    // 行 2：整行进度底槽 + 柔和陶土色填充 + 真实百分比与帧数
    let track = SelRect {
        x: pad,
        y: row2_y,
        w: (bar_w - pad * 2).max(1),
        h: pill_h,
    };
    rounded_rect(pixmap, track, ui.f(PILL_R_BASE), p.surface, Some(p.border));
    if pct > 0 {
        let fill_w = ((track.w as f32) * (pct as f32 / 100.0)).round() as i32;
        if fill_w > 0 {
            let fill_rect = SelRect {
                x: track.x,
                y: track.y,
                w: fill_w.clamp(1, track.w),
                h: track.h,
            };
            let wash = [p.accent[0], p.accent[1], p.accent[2], 38];
            rounded_rect(pixmap, fill_rect, ui.f(PILL_R_BASE), wash, None);
            let bar_h = ui.px(2.5);
            let strip = SelRect {
                x: track.x,
                y: track.y + track.h - bar_h,
                w: fill_rect.w,
                h: bar_h,
            };
            rounded_rect(pixmap, strip, ui.f(1.2), p.accent, None);
        }
    }

    let dot_a = if pulse_tick.is_multiple_of(2) { 245 } else { 115 };
    let mut pb = PathBuilder::new();
    pb.push_circle(
        track.x as f32 + ui.f(14.0),
        track.y as f32 + track.h as f32 / 2.0,
        ui.f(3.8),
    );
    if let Some(path) = pb.finish() {
        pixmap.fill_path(
            &path,
            &paint_of([p.accent[0], p.accent[1], p.accent[2], dot_a]),
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }

    let msg = format!("编码中 {pct}%");
    let msg_spec = dwrite::FontSpec::ui_medium(ui.f(12.5));
    let (_, mh) = dwrite::measure(&msg, &msg_spec);
    dwrite::draw(
        pixmap,
        Point::new(
            track.x as f32 + ui.f(26.0),
            track.y as f32 + (track.h as f32 - mh) / 2.0,
        ),
        &msg,
        &msg_spec,
        p.text,
        Transform::identity(),
    );

    let meta = format!("{} · {} 帧", format.label(), frame_count);
    let meta_spec = dwrite::FontSpec::mono(ui.f(11.5));
    let (mw, meh) = dwrite::measure(&meta, &meta_spec);
    dwrite::draw(
        pixmap,
        Point::new(
            (track.x + track.w) as f32 - ui.f(10.0) - mw,
            track.y as f32 + (track.h as f32 - meh) / 2.0,
        ),
        &meta,
        &meta_spec,
        p.text_dim,
        Transform::identity(),
    );
}

fn draw_timeline(
    pixmap: &mut Pixmap,
    geom: TimelineGeom,
    trim: &TrimState,
    hover_drag: Option<DragTarget>,
    ui: Ui,
    p: &Palette,
) {
    let t = geom.track;
    rounded_rect(pixmap, t, ui.f(6.0), p.surface, Some(p.border));

    let ticks = 16;
    for i in 1..ticks {
        let tx = t.x + (t.w * i) / ticks;
        let tick = SelRect {
            x: tx,
            y: t.y + ui.px(7.0),
            w: 1,
            h: (t.h - ui.px(14.0)).max(2),
        };
        rounded_rect(pixmap, tick, 0.0, p.divider, None);
    }

    let sh = geom.start_handle_rect(trim);
    let eh = geom.end_handle_rect(trim);
    let sel_x = sh.x + sh.w;
    let sel_w = (eh.x - sel_x).max(0);
    if sel_w > 0 {
        let sel = SelRect {
            x: sel_x,
            y: t.y,
            w: sel_w,
            h: t.h,
        };
        rounded_rect(pixmap, sel, 0.0, [p.accent[0], p.accent[1], p.accent[2], 46], None);
        let edge_h = ui.px(2.0);
        rounded_rect(
            pixmap,
            SelRect {
                x: sel_x,
                y: t.y,
                w: sel_w,
                h: edge_h,
            },
            0.0,
            p.accent,
            None,
        );
        rounded_rect(
            pixmap,
            SelRect {
                x: sel_x,
                y: t.y + t.h - edge_h,
                w: sel_w,
                h: edge_h,
            },
            0.0,
            p.accent,
            None,
        );
    }

    let left_dim_w = (sh.x - t.x).max(0);
    if left_dim_w > 0 {
        rounded_rect(
            pixmap,
            SelRect {
                x: t.x,
                y: t.y,
                w: left_dim_w,
                h: t.h,
            },
            ui.f(5.0),
            [20, 20, 19, 36],
            None,
        );
    }
    let right_dim_x = eh.x + eh.w;
    let right_dim_w = (t.x + t.w - right_dim_x).max(0);
    if right_dim_w > 0 {
        rounded_rect(
            pixmap,
            SelRect {
                x: right_dim_x,
                y: t.y,
                w: right_dim_w,
                h: t.h,
            },
            ui.f(5.0),
            [20, 20, 19, 36],
            None,
        );
    }

    let start_active = hover_drag == Some(DragTarget::StartHandle) || trim.dragging == Some(DragTarget::StartHandle);
    let end_active = hover_drag == Some(DragTarget::EndHandle) || trim.dragging == Some(DragTarget::EndHandle);
    draw_trim_handle(pixmap, sh, start_active, ui, p);
    draw_trim_handle(pixmap, eh, end_active, ui, p);

    let px = geom.playhead_x(trim);
    let needle_w = ui.px(2.0);
    let needle = SelRect {
        x: px - needle_w / 2,
        y: t.y + 1,
        w: needle_w,
        h: (t.h - 2).max(2),
    };
    rounded_rect(pixmap, needle, 1.0, p.text, None);
    let mut pb = PathBuilder::new();
    pb.push_circle(px as f32, t.y as f32 + ui.f(3.0), ui.f(3.2));
    if let Some(path) = pb.finish() {
        pixmap.fill_path(&path, &paint_of(p.text), FillRule::Winding, Transform::identity(), None);
    }
}

fn draw_trim_handle(pixmap: &mut Pixmap, r: SelRect, active: bool, ui: Ui, p: &Palette) {
    let fill = if active { lift_rgb(p.accent) } else { p.accent };
    rounded_rect(pixmap, r, ui.f(4.0), fill, None);
    let grip_w = ui.px(2.0);
    let grip_h = (r.h - ui.px(12.0)).max(4);
    let grip = SelRect {
        x: r.x + (r.w - grip_w) / 2,
        y: r.y + (r.h - grip_h) / 2,
        w: grip_w,
        h: grip_h,
    };
    rounded_rect(pixmap, grip, 1.0, p.on_accent, None);
}

fn draw_play_pause_btn(pixmap: &mut Pixmap, r: SelRect, playing: bool, hovered: bool, ui: Ui, p: &Palette) {
    let (bg, border, fg) = if playing {
        (p.accent_soft, p.accent, p.accent_text)
    } else {
        (p.surface, p.border, p.text)
    };
    rounded_rect(pixmap, r, ui.f(PILL_R_BASE), bg, Some(border));
    if hovered {
        rounded_rect(pixmap, r, ui.f(PILL_R_BASE), p.row_hover, None);
    }
    let cx = r.x as f32 + r.w as f32 / 2.0;
    let cy = r.y as f32 + r.h as f32 / 2.0;
    if playing {
        let bw = ui.px(3.0);
        let bh = ui.px(11.0);
        let gap = ui.px(3.0);
        let x0 = r.x + (r.w - (bw * 2 + gap)) / 2;
        let y0 = r.y + (r.h - bh) / 2;
        rounded_rect(
            pixmap,
            SelRect {
                x: x0,
                y: y0,
                w: bw,
                h: bh,
            },
            1.0,
            fg,
            None,
        );
        rounded_rect(
            pixmap,
            SelRect {
                x: x0 + bw + gap,
                y: y0,
                w: bw,
                h: bh,
            },
            1.0,
            fg,
            None,
        );
    } else {
        let mut pb = PathBuilder::new();
        let half_h = ui.f(5.5);
        pb.move_to(cx - ui.f(3.5), cy - half_h);
        pb.line_to(cx + ui.f(5.0), cy);
        pb.line_to(cx - ui.f(3.5), cy + half_h);
        pb.close();
        if let Some(path) = pb.finish() {
            pixmap.fill_path(&path, &paint_of(fg), FillRule::Winding, Transform::identity(), None);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_segment_pill(
    pixmap: &mut Pixmap,
    r: SelRect,
    label: &str,
    active: bool,
    hovered: bool,
    spec: &dwrite::FontSpec,
    ui: Ui,
    p: &Palette,
) {
    if active {
        rounded_rect(pixmap, r, ui.f(SEG_R_BASE), p.accent_soft, Some(p.accent));
    } else if hovered {
        rounded_rect(pixmap, r, ui.f(SEG_R_BASE), p.row_hover, None);
    }
    let fg = if active {
        p.accent_text
    } else if hovered {
        p.text
    } else {
        p.text_dim
    };
    draw_centered(pixmap, r, label, spec, fg);
}

fn draw_centered(pixmap: &mut Pixmap, r: SelRect, text: &str, spec: &dwrite::FontSpec, color: [u8; 4]) {
    let (tw, th) = dwrite::measure(text, spec);
    let tx = r.x as f32 + (r.w as f32 - tw) / 2.0;
    let ty = r.y as f32 + (r.h as f32 - th) / 2.0;
    dwrite::draw(pixmap, Point::new(tx, ty), text, spec, color, Transform::identity());
}

fn lift_rgb(c: [u8; 4]) -> [u8; 4] {
    [
        c[0].saturating_add(14),
        c[1].saturating_add(14),
        c[2].saturating_add(14),
        c[3],
    ]
}
