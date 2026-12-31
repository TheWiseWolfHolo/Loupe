// SPDX-License-Identifier: GPL-3.0-only
//! 录屏悬浮控制条绘制与命中测试（Claude Editorial 风格）：
//! 覆盖就绪、3 秒倒计时、录制中、暂停、剪辑预览、编码中与已保存全部阶段，
//! 复用主题调色板、tiny-skia 圆角矩形、DirectWrite 排版与内置 SVG 图标。

mod ready;

use tiny_skia::{FillRule, PathBuilder, Pixmap, Transform};

use super::trim::{self, DragTarget, PlaybackSpeed, TrimState};
use super::{RecordFormat, RecordPrefs};
use crate::editor::Point;
use crate::overlay::barkit::{self, Kind};
use crate::overlay::geometry::SelRect;
use crate::overlay::shape::{paint_of, rounded_rect};
use crate::overlay::ui::Ui;
use crate::render::icon::{self, Icon};
use crate::render::text as dwrite;
use crate::theme::Palette;

/// 常规单行控制条基准宽高（100% DPI 物理像素）。
pub const BAR_W_BASE: f32 = 486.0;
pub const BAR_H_BASE: f32 = 42.0;
pub const BAR_READY_H_BASE: f32 = 72.0;

const PAD_BASE: f32 = 8.0;
const GAP_BASE: f32 = 6.0;
const MARGIN_BASE: f32 = 8.0;
const RADIUS_BASE: f32 = 11.0;
const PILL_H_BASE: f32 = 28.0;
const PILL_R_BASE: f32 = 7.0;
const SEG_H_BASE: f32 = 24.0;
const SEG_R_BASE: f32 = 5.5;
const BTN_ICON_BASE: f32 = 28.0;

/// 录屏会话所处阶段。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// 就绪态：选格式、开关鼠标高亮 / 按键回显 / 3s 倒计时、点开始录制。
    Ready,
    /// 录前 3 秒倒计时（`remaining` 依次为 3、2、1）。
    Countdown { remaining: u8 },
    /// 录制中。
    Recording,
    /// 暂停态（定时抓帧与键盘钩子关闭，0% CPU）。
    Paused,
    /// 录后剪辑与实时预览态（起止裁剪、倍速、切换格式、重录、保存或复制文件）。
    Trimming,
    /// 后台线程编码写盘中。
    Encoding,
    /// 已保存（可一键打开文件夹或复制文件到剪贴板）。
    Saved,
}

/// 控制条上的可点击按钮。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Format(RecordFormat),
    CursorToggle,
    KeystrokeToggle,
    CountdownToggle,
    FrameRate,
    Quality,
    SystemAudio,
    Microphone,
    Start,
    SkipCountdown,
    PauseResume,
    StopSave,
    Cancel,
    RevealSaved,
    TrimSaved,
    CopySavedFile,
    // 剪辑阶段交互按钮
    TrimPlayPause,
    Speed(PlaybackSpeed),
    TrimReRecord,
    TrimCopyFile,
    TrimSave,
}

/// 绘制所需的运行时状态快照。
pub struct BarState<'a> {
    pub phase: Phase,
    pub prefs: RecordPrefs,
    pub limit_reached: bool,
    pub elapsed_ms: u64,
    pub frame_count: usize,
    pub encode_progress: u8,
    pub pulse_tick: u32,
    pub copied_to_clipboard: bool,
    pub trim: Option<&'a TrimState>,
    pub hover: Option<Button>,
    pub hover_drag: Option<DragTarget>,
}

/// 按录屏阶段返回控制条的 100% DPI 逻辑基准尺寸 `(宽, 高)`。
pub fn bar_base_size(phase: Phase, limit_reached: bool, trim_active: bool) -> (f32, f32) {
    match phase {
        Phase::Ready => (BAR_W_BASE, BAR_READY_H_BASE),
        Phase::Trimming => (
            trim::TRIM_BAR_W_BASE,
            if limit_reached {
                trim::TRIM_BAR_H_BASE + 24.0
            } else {
                trim::TRIM_BAR_H_BASE
            },
        ),
        Phase::Encoding if trim_active => (
            trim::TRIM_BAR_W_BASE,
            if limit_reached {
                trim::TRIM_BAR_H_BASE + 24.0
            } else {
                trim::TRIM_BAR_H_BASE
            },
        ),
        Phase::Countdown { .. } | Phase::Recording | Phase::Paused | Phase::Encoding | Phase::Saved => {
            (BAR_W_BASE, BAR_H_BASE)
        }
    }
}

/// 控制条窗口几何与缩放信息。
pub struct BarLayout {
    /// 窗口屏幕坐标矩形。
    pub rect: SelRect,
    /// 当前显示器界面缩放。
    pub ui: Ui,
    pub file_trim: bool,
}

impl BarLayout {
    /// 切换显示器 DPI 缩放并按水平居中重算窗口矩形，返回新像素尺寸 `(w, h)`。
    pub fn rescale_to_ui(&mut self, new_ui: Ui, w_base: f32, h_base: f32, screen: (i32, i32, i32, i32)) -> (i32, i32) {
        self.ui = new_ui;
        let nw = new_ui.px(w_base);
        let nh = new_ui.px(h_base);
        self.resize_centered(nw, nh, screen);
        (nw, nh)
    }

    /// 按水平居中对齐切换控制条尺寸（单行控制条 <-> 双行剪辑条），并自动夹紧在虚拟屏内。
    pub fn resize_centered(&mut self, new_w: i32, new_h: i32, screen: (i32, i32, i32, i32)) {
        let (sx, sy, sw, sh) = screen;
        let margin = self.ui.px(MARGIN_BASE);
        let center_x = self.rect.x + self.rect.w / 2;
        let min_x = sx + margin;
        let max_x = (sx + sw - new_w - margin).max(min_x);
        let nx = (center_x - new_w / 2).clamp(min_x, max_x);

        let min_y = sy + margin;
        let max_y = (sy + sh - new_h - margin).max(min_y);
        let ny = self.rect.y.clamp(min_y, max_y);
        self.rect = SelRect {
            x: nx,
            y: ny,
            w: new_w,
            h: new_h,
        };
    }

    /// 计算当前阶段全部按钮的客户区命中矩形（绘制与命中共用同一份几何）。
    pub fn buttons(&self, phase: Phase, format: RecordFormat) -> Vec<(SelRect, Button)> {
        let ui = self.ui;
        let (w, h) = (self.rect.w, self.rect.h);
        if phase == Phase::Trimming {
            return trim::trim_buttons(w, h, ui, self.file_trim);
        }

        let pad = ui.px(PAD_BASE);
        let gap = ui.px(GAP_BASE);
        let pill_h = ui.px(PILL_H_BASE);
        let pill_y = (h - pill_h) / 2;
        let icon_w = ui.px(BTN_ICON_BASE);
        let cancel_x = w - pad - icon_w;
        let cancel_rect = SelRect {
            x: cancel_x,
            y: pill_y,
            w: icon_w,
            h: pill_h,
        };

        match phase {
            Phase::Ready => ready::buttons(w, ui, format),
            Phase::Countdown { .. } => {
                let skip_w = ui.px(76.0);
                let skip_x = cancel_x - gap - skip_w;
                vec![
                    (
                        SelRect {
                            x: skip_x,
                            y: pill_y,
                            w: skip_w,
                            h: pill_h,
                        },
                        Button::SkipCountdown,
                    ),
                    (cancel_rect, Button::Cancel),
                ]
            }
            Phase::Recording | Phase::Paused => {
                let cursor_w = ui.px(56.0);
                let cursor_x = ui.px(130.0);
                let key_w = ui.px(56.0);
                let key_x = cursor_x + cursor_w + gap;
                let save_w = ui.px(68.0);
                let save_x = cancel_x - gap - save_w;
                let pause_w = ui.px(54.0);
                let pause_x = save_x - gap - pause_w;
                vec![
                    (
                        SelRect {
                            x: cursor_x,
                            y: pill_y,
                            w: cursor_w,
                            h: pill_h,
                        },
                        Button::CursorToggle,
                    ),
                    (
                        SelRect {
                            x: key_x,
                            y: pill_y,
                            w: key_w,
                            h: pill_h,
                        },
                        Button::KeystrokeToggle,
                    ),
                    (
                        SelRect {
                            x: pause_x,
                            y: pill_y,
                            w: pause_w,
                            h: pill_h,
                        },
                        Button::PauseResume,
                    ),
                    (
                        SelRect {
                            x: save_x,
                            y: pill_y,
                            w: save_w,
                            h: pill_h,
                        },
                        Button::StopSave,
                    ),
                    (cancel_rect, Button::Cancel),
                ]
            }
            Phase::Trimming => unreachable!("已提前派发至 trim::trim_buttons"),
            Phase::Encoding => Vec::new(),
            Phase::Saved => {
                let copy_w = ui.px(80.0);
                let copy_x = cancel_x - gap - copy_w;
                let trim_w = ui.px(58.0);
                let trim_x = copy_x - gap - trim_w;
                let next_x = if format == RecordFormat::Mp4 { trim_x } else { copy_x };
                let reveal_w = next_x - gap - pad;
                let mut buttons = vec![
                    (
                        SelRect {
                            x: pad,
                            y: pill_y,
                            w: reveal_w,
                            h: pill_h,
                        },
                        Button::RevealSaved,
                    ),
                    (
                        SelRect {
                            x: copy_x,
                            y: pill_y,
                            w: copy_w,
                            h: pill_h,
                        },
                        Button::CopySavedFile,
                    ),
                    (cancel_rect, Button::Cancel),
                ];
                if format == RecordFormat::Mp4 {
                    buttons.push((
                        SelRect {
                            x: trim_x,
                            y: pill_y,
                            w: trim_w,
                            h: pill_h,
                        },
                        Button::TrimSaved,
                    ));
                }
                buttons
            }
        }
    }

    /// 客户区坐标命中测试；空白区域返回 `None`（交由窗口触发拖拽或时间轴交互）。
    pub fn hit(&self, phase: Phase, format: RecordFormat, x: i32, y: i32) -> Option<Button> {
        self.buttons(phase, format)
            .into_iter()
            .find(|(r, _)| x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h)
            .map(|(_, b)| b)
    }
}

/// 计算控制条初始屏幕位置：优先贴录屏区域下方居中，空间不足改上方，再不足则贴虚拟屏底部。
#[allow(clippy::too_many_arguments)]
pub fn layout(
    vp_x: i32,
    vp_y: i32,
    vp_w: u32,
    vp_h: u32,
    screen_x: i32,
    screen_y: i32,
    screen_w: i32,
    screen_h: i32,
    ui: Ui,
) -> BarLayout {
    let bar_w = ui.px(BAR_W_BASE);
    let bar_h = ui.px(BAR_READY_H_BASE);
    let margin = ui.px(MARGIN_BASE);

    let min_x = screen_x + margin;
    let max_x = (screen_x + screen_w - bar_w - margin).max(min_x);
    let x = (vp_x + (vp_w as i32 - bar_w) / 2).clamp(min_x, max_x);

    let below = vp_y + vp_h as i32 + margin;
    let above = vp_y - bar_h - margin;
    let y = if below + bar_h <= screen_y + screen_h {
        below
    } else if above >= screen_y {
        above
    } else {
        (screen_y + screen_h - bar_h - ui.px(16.0)).max(screen_y + margin)
    };

    BarLayout {
        rect: SelRect {
            x,
            y,
            w: bar_w,
            h: bar_h,
        },
        ui,
        file_trim: false,
    }
}

/// 格式化录制时长：`MM:SS`。
pub fn format_elapsed(ms: u64) -> String {
    let total_secs = ms / 1000;
    format!("{:02}:{:02}", total_secs / 60, total_secs % 60)
}

/// 将控制条渲染到 `pixmap`（尺寸等于 `bar.rect.w × bar.rect.h`）。
pub fn render(pixmap: &mut Pixmap, bar: &BarLayout, state: &BarState<'_>, p: &Palette) {
    let ui = bar.ui;
    let (w, h) = (pixmap.width() as i32, pixmap.height() as i32);
    let full = SelRect { x: 0, y: 0, w, h };
    barkit::bar_surface(pixmap, full, RADIUS_BASE, ui, p);

    if state.phase == Phase::Trimming {
        if let Some(t) = state.trim {
            trim::render_trim_bar(
                pixmap,
                w,
                h,
                ui,
                t,
                state.prefs.default_format,
                bar.file_trim,
                state.hover,
                state.hover_drag,
                p,
            );
        }
        if state.limit_reached {
            let note = SelRect {
                x: 0,
                y: ui.px(trim::TRIM_BAR_H_BASE - 2.0),
                w,
                h: ui.px(24.0),
            };
            let spec = dwrite::FontSpec::ui_medium(ui.f(12.0));
            draw_centered_text(pixmap, note, "磁盘空间不足，录制已自动停止", &spec, p.text_dim);
        }
        return;
    }

    if state.phase == Phase::Encoding
        && let Some(t) = state.trim
        && h >= ui.px(trim::TRIM_BAR_H_BASE - 4.0)
    {
        trim::render_trim_encoding_bar(
            pixmap,
            w,
            h,
            ui,
            t,
            state.prefs.default_format,
            state.encode_progress,
            state.frame_count,
            state.pulse_tick,
            p,
        );
        return;
    }

    let buttons = bar.buttons(state.phase, state.prefs.default_format);
    match state.phase {
        Phase::Ready => ready::render(pixmap, bar, &buttons, state, p),
        Phase::Countdown { remaining } => render_countdown(pixmap, bar, &buttons, state, remaining, p),
        Phase::Recording | Phase::Paused => render_active(pixmap, bar, &buttons, state, p),
        Phase::Trimming => {}
        Phase::Encoding => render_encoding(pixmap, bar, state, p),
        Phase::Saved => render_saved(pixmap, bar, &buttons, state, p),
    }
}

fn render_countdown(
    pixmap: &mut Pixmap,
    bar: &BarLayout,
    buttons: &[(SelRect, Button)],
    state: &BarState<'_>,
    remaining: u8,
    p: &Palette,
) {
    let ui = bar.ui;
    let h = bar.rect.h;

    draw_circle(pixmap, ui.f(16.0), h as f32 / 2.0, ui.f(4.0), p.warning);

    let title_spec = dwrite::FontSpec::ui_medium(ui.f(12.5));
    let title = "即将录制";
    let (_, th) = dwrite::measure(title, &title_spec);
    dwrite::draw(
        pixmap,
        Point::new(ui.f(28.0), (h as f32 - th) / 2.0),
        title,
        &title_spec,
        p.text,
        Transform::identity(),
    );

    // 阶梯倒计时读数 `3 · 2 · 1`：当前秒高亮暖陶土胶囊，其余静默弱化
    let step_spec = dwrite::FontSpec::mono_medium(ui.f(13.0));
    let pill_w = ui.px(26.0);
    let pill_h = ui.px(24.0);
    let pill_y = (h - pill_h) / 2;
    let mut sx = ui.px(94.0);
    for (idx, step) in [3u8, 2u8, 1u8].into_iter().enumerate() {
        let r = SelRect {
            x: sx,
            y: pill_y,
            w: pill_w,
            h: pill_h,
        };
        if step == remaining {
            rounded_rect(pixmap, r, ui.f(6.0), p.accent, None);
            draw_centered_text(pixmap, r, &step.to_string(), &step_spec, p.on_accent);
        } else {
            rounded_rect(pixmap, r, ui.f(6.0), p.surface, Some(p.border));
            let fg = if step > remaining { p.icon_dim } else { p.text_dim };
            draw_centered_text(pixmap, r, &step.to_string(), &step_spec, fg);
        }
        sx += pill_w;
        if idx < 2 {
            let dot_rect = SelRect {
                x: sx,
                y: pill_y,
                w: ui.px(14.0),
                h: pill_h,
            };
            draw_centered_text(pixmap, dot_rect, "·", &step_spec, p.text_dim);
            sx += ui.px(14.0);
        }
    }

    // 格式只读徽标
    let badge_h = ui.px(22.0);
    let badge = SelRect {
        x: sx + ui.px(12.0),
        y: (h - badge_h) / 2,
        w: ui.px(44.0),
        h: badge_h,
    };
    rounded_rect(pixmap, badge, ui.f(5.5), p.surface, Some(p.border));
    let badge_spec = dwrite::FontSpec::mono_medium(ui.f(11.0));
    draw_centered_text(
        pixmap,
        badge,
        state.prefs.default_format.label(),
        &badge_spec,
        p.text_dim,
    );

    let btn_spec = dwrite::FontSpec::ui_medium(ui.f(12.0));
    for &(r, btn) in buttons {
        let hovered = state.hover == Some(btn);
        match btn {
            Button::SkipCountdown => {
                rounded_rect(pixmap, r, ui.f(PILL_R_BASE), p.surface, Some(p.border));
                if hovered {
                    rounded_rect(pixmap, r, ui.f(PILL_R_BASE), p.row_hover, None);
                }
                draw_centered_text(pixmap, r, "立即开始", &btn_spec, p.text);
            }
            Button::Cancel => draw_cancel_btn(pixmap, r, hovered, ui, p),
            _ => {}
        }
    }
}

fn render_active(
    pixmap: &mut Pixmap,
    bar: &BarLayout,
    buttons: &[(SelRect, Button)],
    state: &BarState<'_>,
    p: &Palette,
) {
    let ui = bar.ui;
    let h = bar.rect.h;

    let dot_r = ui.f(4.0);
    let dot_x = ui.f(16.0);
    let dot_y = h as f32 / 2.0;
    let dot_color = if state.phase == Phase::Paused {
        p.warning
    } else {
        let a = if state.pulse_tick.is_multiple_of(2) { 245 } else { 120 };
        [224, 78, 57, a]
    };
    draw_circle(pixmap, dot_x, dot_y, dot_r, dot_color);

    let timer_str = format_elapsed(state.elapsed_ms);
    let timer_spec = dwrite::FontSpec::mono_medium(ui.f(13.5));
    let (_, th) = dwrite::measure(&timer_str, &timer_spec);
    dwrite::draw(
        pixmap,
        Point::new(ui.f(26.0), (h as f32 - th) / 2.0),
        &timer_str,
        &timer_spec,
        p.text,
        Transform::identity(),
    );

    let badge_h = ui.px(22.0);
    let badge = SelRect {
        x: ui.px(78.0),
        y: (h - badge_h) / 2,
        w: ui.px(44.0),
        h: badge_h,
    };
    rounded_rect(pixmap, badge, ui.f(5.5), p.surface, Some(p.border));
    let badge_spec = dwrite::FontSpec::mono_medium(ui.f(11.0));
    draw_centered_text(
        pixmap,
        badge,
        state.prefs.default_format.label(),
        &badge_spec,
        p.text_dim,
    );

    for &(r, btn) in buttons {
        let hovered = state.hover == Some(btn);
        match btn {
            Button::CursorToggle => barkit::toggle(pixmap, r, "鼠标", state.prefs.cursor_highlight, hovered, ui, p),
            Button::KeystrokeToggle => barkit::toggle(
                pixmap,
                r,
                crate::record::keystroke::key_label(),
                state.prefs.keystroke_echo,
                hovered,
                ui,
                p,
            ),
            Button::PauseResume => {
                let label = if state.phase == Phase::Paused {
                    "继续"
                } else {
                    "暂停"
                };
                barkit::button(pixmap, r, label, Kind::Quiet, hovered, ui, p);
            }
            Button::StopSave => barkit::button(pixmap, r, "完成", Kind::Primary, hovered, ui, p),
            Button::Cancel => draw_cancel_btn(pixmap, r, hovered, ui, p),
            _ => {}
        }
    }
}

fn render_encoding(pixmap: &mut Pixmap, bar: &BarLayout, state: &BarState<'_>, p: &Palette) {
    let ui = bar.ui;
    let (w, h) = (bar.rect.w, bar.rect.h);
    let pct = state.encode_progress.min(100);

    // 柔和暖陶土进度填充与底部细进度轨（留 1px 保护卡片外描边）
    let inner_x = 1;
    let inner_y = 1;
    let inner_w = (w - 2).max(1);
    let inner_h = (h - 2).max(1);
    let inner_r = (ui.f(RADIUS_BASE) - 1.0).max(2.0);
    if pct > 0 {
        let fill_w = ((inner_w as f32) * (pct as f32 / 100.0)).round() as i32;
        if fill_w > 0 {
            let fill_w = fill_w.clamp(1, inner_w);
            let wash = [p.accent[0], p.accent[1], p.accent[2], 32];
            rounded_rect(
                pixmap,
                SelRect {
                    x: inner_x,
                    y: inner_y,
                    w: fill_w,
                    h: inner_h,
                },
                inner_r,
                wash,
                None,
            );
            let bar_h = ui.px(2.5);
            let strip_pad = ui.px(10.0);
            let track_w = (w - strip_pad * 2).max(1);
            let strip_w = ((track_w as f32) * (pct as f32 / 100.0)).round() as i32;
            rounded_rect(
                pixmap,
                SelRect {
                    x: strip_pad,
                    y: h - bar_h - ui.px(2.0),
                    w: track_w,
                    h: bar_h,
                },
                ui.f(1.2),
                p.divider,
                None,
            );
            if strip_w > 0 {
                rounded_rect(
                    pixmap,
                    SelRect {
                        x: strip_pad,
                        y: h - bar_h - ui.px(2.0),
                        w: strip_w.clamp(1, track_w),
                        h: bar_h,
                    },
                    ui.f(1.2),
                    p.accent,
                    None,
                );
            }
        }
    }

    let a = if state.pulse_tick.is_multiple_of(2) { 245 } else { 110 };
    draw_circle(
        pixmap,
        ui.f(18.0),
        h as f32 / 2.0,
        ui.f(4.0),
        [p.accent[0], p.accent[1], p.accent[2], a],
    );

    let msg = format!("编码中 {pct}%");
    let spec = dwrite::FontSpec::ui_medium(ui.f(13.0));
    let (_, th) = dwrite::measure(&msg, &spec);
    dwrite::draw(
        pixmap,
        Point::new(ui.f(30.0), (h as f32 - th) / 2.0),
        &msg,
        &spec,
        p.text,
        Transform::identity(),
    );

    let meta = format!("{} · {} 帧", state.prefs.default_format.label(), state.frame_count);
    let meta_spec = dwrite::FontSpec::mono(ui.f(12.0));
    let (mw, mh) = dwrite::measure(&meta, &meta_spec);
    dwrite::draw(
        pixmap,
        Point::new(w as f32 - ui.f(14.0) - mw, (h as f32 - mh) / 2.0),
        &meta,
        &meta_spec,
        p.text_dim,
        Transform::identity(),
    );
}

fn render_saved(
    pixmap: &mut Pixmap,
    bar: &BarLayout,
    buttons: &[(SelRect, Button)],
    state: &BarState<'_>,
    p: &Palette,
) {
    let ui = bar.ui;
    let spec = dwrite::FontSpec::ui_medium(ui.f(12.5));
    for &(r, btn) in buttons {
        let hovered = state.hover == Some(btn);
        match btn {
            Button::RevealSaved => {
                rounded_rect(pixmap, r, ui.f(PILL_R_BASE), p.success_soft, Some(p.success_border));
                if hovered {
                    rounded_rect(pixmap, r, ui.f(PILL_R_BASE), p.row_hover, None);
                }
                let icon_cx = r.x as f32 + ui.f(18.0);
                let icon_cy = r.y as f32 + r.h as f32 / 2.0;
                icon::draw(pixmap, Icon::Check, icon_cx, icon_cy, ui.f(18.0), p.success);
                let label = if state.copied_to_clipboard {
                    "已保存并复制文件 · 点击打开"
                } else {
                    "已保存 · 点击打开"
                };
                let (_, th) = dwrite::measure(label, &spec);
                dwrite::draw(
                    pixmap,
                    Point::new(r.x as f32 + ui.f(32.0), r.y as f32 + (r.h as f32 - th) / 2.0),
                    label,
                    &spec,
                    p.success,
                    Transform::identity(),
                );
            }
            Button::CopySavedFile => {
                if state.copied_to_clipboard {
                    rounded_rect(pixmap, r, ui.f(PILL_R_BASE), p.success_soft, Some(p.success_border));
                    barkit::label_in(pixmap, r, "已复制", ui, p.success);
                } else {
                    barkit::button(pixmap, r, "复制文件", Kind::Quiet, hovered, ui, p);
                }
            }
            Button::TrimSaved => barkit::button(pixmap, r, "剪辑", Kind::Quiet, hovered, ui, p),
            Button::Cancel => draw_cancel_btn(pixmap, r, hovered, ui, p),
            _ => {}
        }
    }
}

fn draw_cancel_btn(pixmap: &mut Pixmap, r: SelRect, hovered: bool, ui: Ui, p: &Palette) {
    if hovered {
        rounded_rect(pixmap, r, ui.f(6.0), p.row_hover, None);
    }
    let cx = r.x as f32 + r.w as f32 / 2.0;
    let cy = r.y as f32 + r.h as f32 / 2.0;
    icon::draw(pixmap, Icon::Cross, cx, cy, r.w.min(r.h) as f32, p.icon);
}

fn draw_centered_text(pixmap: &mut Pixmap, r: SelRect, text: &str, spec: &dwrite::FontSpec, color: [u8; 4]) {
    let (tw, th) = dwrite::measure(text, spec);
    let tx = r.x as f32 + (r.w as f32 - tw) / 2.0;
    let ty = r.y as f32 + (r.h as f32 - th) / 2.0;
    dwrite::draw(pixmap, Point::new(tx, ty), text, spec, color, Transform::identity());
}

fn draw_circle(pixmap: &mut Pixmap, cx: f32, cy: f32, r: f32, color: [u8; 4]) {
    let mut pb = PathBuilder::new();
    pb.push_circle(cx, cy, r);
    if let Some(path) = pb.finish() {
        pixmap.fill_path(&path, &paint_of(color), FillRule::Winding, Transform::identity(), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ui100() -> Ui {
        Ui::from_dpi(96)
    }

    fn assert_non_overlapping_and_hittable(bar: &BarLayout, phase: Phase, expected_count: usize) {
        let btns = bar.buttons(phase, RecordFormat::Mp4);
        assert_eq!(btns.len(), expected_count, "{phase:?} 按钮数量不符");
        for (i, (a, ba)) in btns.iter().enumerate() {
            assert!(
                a.x >= 0 && a.x + a.w <= bar.rect.w && a.y >= 0 && a.y + a.h <= bar.rect.h,
                "{phase:?} 按钮越界：{a:?} (bar={:?})",
                bar.rect
            );
            assert_eq!(
                bar.hit(phase, RecordFormat::Mp4, a.x + a.w / 2, a.y + a.h / 2),
                Some(*ba)
            );
            for (b, _) in &btns[i + 1..] {
                let overlap = a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h;
                assert!(!overlap, "{phase:?} 按钮重叠：{a:?} vs {b:?}");
            }
        }
    }

    #[test]
    fn ready_countdown_recording_saved_buttons_do_not_overlap() {
        let bar = layout(100, 100, 600, 400, 0, 0, 1920, 1080, ui100());
        assert_non_overlapping_and_hittable(&bar, Phase::Ready, 12);
        assert_non_overlapping_and_hittable(&bar, Phase::Countdown { remaining: 3 }, 2);
        assert_non_overlapping_and_hittable(&bar, Phase::Recording, 5);
        assert_non_overlapping_and_hittable(&bar, Phase::Paused, 5);
        assert_non_overlapping_and_hittable(&bar, Phase::Saved, 4);

        let mut trim_bar = layout(100, 100, 600, 400, 0, 0, 1920, 1080, ui100());
        trim_bar.resize_centered(
            ui100().px(trim::TRIM_BAR_W_BASE),
            ui100().px(trim::TRIM_BAR_H_BASE),
            (0, 0, 1920, 1080),
        );
        assert_non_overlapping_and_hittable(&trim_bar, Phase::Trimming, 12);
    }

    #[test]
    fn renders_every_phase_including_countdown_and_trimming_without_panicking() {
        let trim_state = TrimState::from_delays(&[80; 24]);
        let ui = ui100();
        for palette in [&crate::theme::LIGHT, &crate::theme::DARK] {
            for phase in [
                Phase::Ready,
                Phase::Countdown { remaining: 3 },
                Phase::Countdown { remaining: 1 },
                Phase::Recording,
                Phase::Paused,
                Phase::Trimming,
                Phase::Encoding,
                Phase::Saved,
            ] {
                let mut bar = layout(0, 0, 800, 600, 0, 0, 1920, 1080, ui);
                // 与真实窗口一致：剪辑态换成双行剪辑条，其余非就绪阶段收成单行
                if phase == Phase::Trimming {
                    bar.resize_centered(
                        ui.px(trim::TRIM_BAR_W_BASE),
                        ui.px(trim::TRIM_BAR_H_BASE),
                        (0, 0, 1920, 1080),
                    );
                } else if phase != Phase::Ready {
                    bar.resize_centered(ui.px(BAR_W_BASE), ui.px(BAR_H_BASE), (0, 0, 1920, 1080));
                }
                let mut px = Pixmap::new(bar.rect.w as u32, bar.rect.h as u32).unwrap();
                let state = BarState {
                    phase,
                    prefs: RecordPrefs {
                        // 就绪态用 MP4：第二行七个选项全部出现，是最挤的情形
                        default_format: if phase == Phase::Ready {
                            RecordFormat::Mp4
                        } else {
                            RecordFormat::Webp
                        },
                        countdown_3s: true,
                        ..RecordPrefs::default()
                    },
                    limit_reached: false,
                    elapsed_ms: 12_300,
                    frame_count: 88,
                    encode_progress: 42,
                    pulse_tick: 1,
                    copied_to_clipboard: phase == Phase::Saved,
                    trim: Some(&trim_state),
                    hover: None,
                    hover_drag: None,
                };
                render(&mut px, &bar, &state, palette);
                // 人工核对：设 `LOUPE_BAR_DUMP` 时把每个阶段落成 PNG
                if std::env::var_os("LOUPE_BAR_DUMP").is_some() {
                    let dir = std::env::temp_dir().join("loupe-visual-qa");
                    std::fs::create_dir_all(&dir).unwrap();
                    let theme = if palette.bg[0] < 128 { "dark" } else { "light" };
                    let name = format!("record-bar-{phase:?}-{theme}.png").replace([' ', '{', '}', ':'], "");
                    std::fs::write(dir.join(name), px.encode_png().unwrap()).unwrap();
                }
                let center = ((bar.rect.h / 2) as usize * bar.rect.w as usize + (bar.rect.w / 2) as usize) * 4;
                assert!(px.data()[center + 3] > 0, "{phase:?} 中心应有不透明面板像素");
            }
        }
    }

    #[test]
    fn format_elapsed_formats_mm_ss() {
        assert_eq!(format_elapsed(0), "00:00");
        assert_eq!(format_elapsed(12_999), "00:12");
        assert_eq!(format_elapsed(65_000), "01:05");
    }

    #[test]
    fn mixed_dpi_rescale_keeps_buttons_in_bounds_and_non_overlapping() {
        let mut bar = layout(200, 200, 800, 600, 0, 0, 3840, 2160, Ui::from_dpi(96));
        for dpi in [120u32, 144, 192, 96] {
            let ui = Ui::from_dpi(dpi);
            let (rw, rh) = bar_base_size(Phase::Ready, false, false);
            bar.rescale_to_ui(ui, rw, rh, (0, 0, 3840, 2160));
            assert_eq!((bar.rect.w, bar.rect.h), (ui.px(BAR_W_BASE), ui.px(BAR_READY_H_BASE)));
            assert_non_overlapping_and_hittable(&bar, Phase::Ready, 12);

            let (aw, ah) = bar_base_size(Phase::Recording, false, false);
            bar.rescale_to_ui(ui, aw, ah, (0, 0, 3840, 2160));
            assert_non_overlapping_and_hittable(&bar, Phase::Recording, 5);
            assert_non_overlapping_and_hittable(&bar, Phase::Saved, 4);

            let (tw, th) = bar_base_size(Phase::Trimming, false, true);
            bar.rescale_to_ui(ui, tw, th, (0, 0, 3840, 2160));
            assert_non_overlapping_and_hittable(&bar, Phase::Trimming, 12);
        }
    }

    #[test]
    fn encoding_progress_paints_terracotta_fill_on_status_and_trim_bars() {
        let ui = ui100();
        let trim_state = TrimState::from_delays(&[80; 12]);

        // 单行控制条编码进度
        let mut status_bar = layout(0, 0, 800, 600, 0, 0, 1920, 1080, ui);
        status_bar.resize_centered(ui.px(BAR_W_BASE), ui.px(BAR_H_BASE), (0, 0, 1920, 1080));
        let mut px0 = Pixmap::new(status_bar.rect.w as u32, status_bar.rect.h as u32).unwrap();
        let mut px42 = Pixmap::new(status_bar.rect.w as u32, status_bar.rect.h as u32).unwrap();
        fn make_state<'a>(pct: u8, trim: Option<&'a TrimState>) -> BarState<'a> {
            BarState {
                phase: Phase::Encoding,
                prefs: RecordPrefs::default(),
                limit_reached: false,
                elapsed_ms: 0,
                frame_count: 12,
                encode_progress: pct,
                pulse_tick: 0,
                copied_to_clipboard: false,
                trim,
                hover: None,
                hover_drag: None,
            }
        }
        render(&mut px0, &status_bar, &make_state(0, None), &crate::theme::LIGHT);
        render(&mut px42, &status_bar, &make_state(42, None), &crate::theme::LIGHT);
        assert_ne!(px0.data(), px42.data(), "42% 编码进度应绘出陶土填充与百分比文字");

        // 双行剪辑条编码进度
        let mut trim_bar = layout(0, 0, 800, 600, 0, 0, 1920, 1080, ui);
        trim_bar.resize_centered(
            ui.px(trim::TRIM_BAR_W_BASE),
            ui.px(trim::TRIM_BAR_H_BASE),
            (0, 0, 1920, 1080),
        );
        let mut tpx0 = Pixmap::new(trim_bar.rect.w as u32, trim_bar.rect.h as u32).unwrap();
        let mut tpx75 = Pixmap::new(trim_bar.rect.w as u32, trim_bar.rect.h as u32).unwrap();
        render(
            &mut tpx0,
            &trim_bar,
            &make_state(0, Some(&trim_state)),
            &crate::theme::DARK,
        );
        render(
            &mut tpx75,
            &trim_bar,
            &make_state(75, Some(&trim_state)),
            &crate::theme::DARK,
        );
        assert_ne!(
            tpx0.data(),
            tpx75.data(),
            "剪辑条 75% 编码进度应绘出陶土填充与百分比文字"
        );
    }
}
