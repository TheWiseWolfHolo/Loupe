// SPDX-License-Identifier: GPL-3.0-only
//! Shared Claude Editorial floating chrome helpers and Windows animation policy:
//! - Multi-layer soft shadow + 1px hairline border rounded cards for overlay popovers,
//!   toolbars, popup menus, floating status bars, and notification pills;
//! - Crisp keyboard focus ring using `Palette::focus`;
//! - Cached Windows client-area animation preference (`SPI_GETCLIENTAREAANIMATION`).

use std::ffi::c_void;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tiny_skia::{LineJoin, Path, Pixmap, Stroke, Transform};
use windows::Win32::UI::WindowsAndMessaging::{
    SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
};
use windows::core::BOOL;

use crate::overlay::geometry::SelRect;
use crate::overlay::shape::{paint_of, rounded_path, rounded_rect};
use crate::theme::Palette;

/// Shadow elevation profile for floating Claude Editorial cards.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShadowStyle {
    /// Compact 3-layer soft drop shadow that stays inside a 5px dirty pad
    /// (for in-overlay toolbars, popovers, and tooltips).
    Compact,
    /// Layered-window floating card shadow with slightly wider ambient spread
    /// (for popup menus, notification pills, and standalone floating bars).
    Elevated,
}

/// TTL for caching the Windows client-area animation setting so UI transitions
/// stay lightweight while still respecting live accessibility toggles.
const ANIM_CACHE_TTL: Duration = Duration::from_secs(2);

static ANIM_CACHE: Mutex<Option<(Instant, bool)>> = Mutex::new(None);

/// Query Windows "Animation effects / Reduce motion" (`SPI_GETCLIENTAREAANIMATION`).
/// Result is cached briefly so hot paths avoid repeated syscalls; defaults to `true`
/// if the system query fails.
pub fn animations_enabled() -> bool {
    let now = Instant::now();
    if let Ok(guard) = ANIM_CACHE.lock()
        && let Some((ts, cached)) = *guard
        && now.saturating_duration_since(ts) < ANIM_CACHE_TTL
    {
        return cached;
    }
    let enabled = query_system_animations_enabled();
    if let Ok(mut guard) = ANIM_CACHE.lock() {
        *guard = Some((now, enabled));
    }
    enabled
}

/// Invalidate the cached animation preference (call on `WM_SETTINGCHANGE`).
pub fn invalidate_animations_cache() {
    if let Ok(mut guard) = ANIM_CACHE.lock() {
        *guard = None;
    }
}

/// Return `0` when Windows animations are turned off, otherwise `base_ms`.
pub fn effective_duration_ms(base_ms: u32) -> u32 {
    effective_duration_ms_with(base_ms, animations_enabled())
}

/// Pure helper for `effective_duration_ms`, separated for deterministic unit testing.
pub const fn effective_duration_ms_with(base_ms: u32, enabled: bool) -> u32 {
    if enabled { base_ms } else { 0 }
}

fn query_system_animations_enabled() -> bool {
    let mut enabled = BOOL(1);
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(&mut enabled as *mut BOOL as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    if ok.is_ok() { enabled.as_bool() } else { true }
}

/// Draw a multi-layer soft drop shadow beneath a floating rounded card.
pub fn draw_card_shadow(pixmap: &mut Pixmap, rect: SelRect, radius: f32, scale: f32, dark: bool, style: ShadowStyle) {
    let s = scale.max(0.5);
    match style {
        ShadowStyle::Compact => {
            // Contact shadow + two ambient layers, bounded within a 5px dirty pad.
            let passes: [(i32, i32, i32, f32, u8); 3] = if dark {
                [
                    (3, 2, 5, radius + 3.0, 9),
                    (2, 1, 3, radius + 2.0, 12),
                    (1, 1, 1, radius + 1.0, 18),
                ]
            } else {
                [
                    (3, 2, 5, radius + 3.0, 5),
                    (2, 1, 3, radius + 2.0, 7),
                    (1, 1, 1, radius + 1.0, 11),
                ]
            };
            for (dx, dy, dh, r, alpha) in passes {
                let srect = SelRect {
                    x: rect.x - dx,
                    y: rect.y + dy,
                    w: rect.w + dx * 2,
                    h: rect.h + dh,
                };
                rounded_rect(pixmap, srect, r, [0, 0, 0, alpha], None);
            }
        }
        ShadowStyle::Elevated => {
            let shift_y = (2.0 * s).round() as i32;
            let layers: [(f32, u8); 3] = if dark {
                [(5.0, 14), (2.5, 24), (1.0, 36)]
            } else {
                [(5.0, 7), (2.5, 13), (1.0, 20)]
            };
            for (expand, alpha) in layers {
                let ex = (expand * s).round() as i32;
                let srect = SelRect {
                    x: rect.x - ex,
                    y: rect.y - ex + shift_y,
                    w: rect.w + ex * 2,
                    h: rect.h + ex * 2,
                };
                rounded_rect(pixmap, srect, radius + expand * s, [0, 0, 0, alpha], None);
            }
        }
    }
}

/// Draw a floating Liquid Glass surface with zero muddy drop-shadow rectangles.
/// Optional semantic `border` (e.g. error/success ring) is drawn subtly on top when tinted.
#[allow(clippy::too_many_arguments)]
pub fn draw_floating_surface(
    pixmap: &mut Pixmap,
    rect: SelRect,
    radius: f32,
    fill: [u8; 4],
    border: Option<[u8; 4]>,
    scale: f32,
    style: ShadowStyle,
) {
    let dark = fill[0] < 128 && fill[1] < 128 && fill[2] < 128;
    let glass_style = match style {
        ShadowStyle::Compact => crate::render::glass::GlassStyle::FloatingBar,
        ShadowStyle::Elevated => crate::render::glass::GlassStyle::Popover,
    };
    crate::render::glass::render_glass_surface(pixmap, rect, radius, dark, scale, glass_style);
    if let Some(bc) = border {
        // 仅当外部传入带色语义描边（如错误红/成功绿）时叠加 1px 细环，中性边框交给液态玻璃自身折射光棱
        let chroma = (bc[0] as i32 - bc[1] as i32)
            .abs()
            .max((bc[1] as i32 - bc[2] as i32).abs());
        if chroma > 18
            && let Some(path) = rounded_path(rect, radius)
        {
            let stroke = Stroke {
                width: 1.0,
                ..Default::default()
            };
            pixmap.stroke_path(&path, &paint_of(bc), &stroke, Transform::identity(), None);
        }
    }
}

/// Draw a floating card using the active Liquid Glass optical renderer
/// (live desktop refraction + frosted blur when backdrop pixels exist; crystal translucent glass on layered windows).
pub fn draw_editorial_card(
    pixmap: &mut Pixmap,
    rect: SelRect,
    radius: f32,
    p: &Palette,
    scale: f32,
    style: ShadowStyle,
) {
    let dark = p.bg[0] < 128;
    let glass_style = match style {
        ShadowStyle::Compact => crate::render::glass::GlassStyle::FloatingBar,
        ShadowStyle::Elevated => crate::render::glass::GlassStyle::Popover,
    };
    crate::render::glass::render_glass_surface(pixmap, rect, radius, dark, scale, glass_style);
}

/// Draw a floating Liquid Glass surface whose silhouette includes an integrated caret:
/// renders the refractive squircle glass body + subtle optical glass caret connector.
pub fn draw_floating_path(
    pixmap: &mut Pixmap,
    rect: SelRect,
    _path: &Path,
    radius: f32,
    p: &Palette,
    scale: f32,
    style: ShadowStyle,
) {
    // 液态玻璃浮动胶囊自带独立光感漂浮深度，去掉传统尖角气泡刺突，改用通透悬浮液态玻璃体。
    draw_editorial_card(pixmap, rect, radius, p, scale, style);
}

/// Draw a crisp keyboard focus ring around `rect` using `Palette::focus` (warm terracotta).
pub fn draw_focus_ring(pixmap: &mut Pixmap, rect: SelRect, radius: f32, p: &Palette, scale: f32) {
    let s = scale.max(0.5);
    let outset = (1.5 * s).round() as i32;
    let ring_rect = SelRect {
        x: rect.x - outset,
        y: rect.y - outset,
        w: rect.w + outset * 2,
        h: rect.h + outset * 2,
    };
    let Some(path) = rounded_path(ring_rect, radius + outset as f32) else {
        return;
    };
    let mut paint = paint_of(p.focus);
    paint.anti_alias = true;
    let stroke = Stroke {
        width: (2.0 * s).clamp(1.5, 4.0),
        line_join: LineJoin::Round,
        ..Default::default()
    };
    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{DARK, LIGHT};

    #[test]
    fn effective_duration_respects_animation_flag() {
        assert_eq!(effective_duration_ms_with(120, true), 120);
        assert_eq!(effective_duration_ms_with(120, false), 0);
        assert_eq!(effective_duration_ms_with(0, true), 0);
        // Live system query never panics and returns either 0 or the requested duration.
        let live = effective_duration_ms(120);
        assert!(live == 0 || live == 120);
    }

    #[test]
    fn floating_surface_and_focus_ring_paint_cleanly_in_light_and_dark() {
        for pal in [&LIGHT, &DARK] {
            for style in [ShadowStyle::Compact, ShadowStyle::Elevated] {
                let mut pm = Pixmap::new(140, 90).unwrap();
                let card = SelRect {
                    x: 20,
                    y: 20,
                    w: 100,
                    h: 50,
                };
                draw_editorial_card(&mut pm, card, 14.0, pal, 1.0, style);
                // Center of card should render translucent Liquid Glass body.
                let center = pm.pixel(70, 45).unwrap();
                assert!(
                    center.alpha() >= 200,
                    "expected solid/translucent glass alpha, got {}",
                    center.alpha()
                );
                if style == ShadowStyle::Compact {
                    // 浮动条彻底零脏灰外溢阴影：距底缘 4px 处必须完全透明
                    let far = pm.pixel(70, 74).unwrap();
                    assert_eq!(far.alpha(), 0, "FloatingBar 玻璃外不应有脏灰阴影：got {}", far.alpha());
                } else {
                    // 弹层仅保留极轻紧支集分离光晕，12px 外彻底归零
                    let below = pm.pixel(70, 72).unwrap();
                    assert!(
                        below.alpha() > 0 && below.alpha() < 80,
                        "expected ultra-light bounded popover halo, got {}",
                        below.alpha()
                    );
                    let far = pm.pixel(70, 82).unwrap();
                    assert_eq!(far.alpha(), 0, "Popover 紧支集外必须完全归零：got {}", far.alpha());
                }
            }

            let mut ring_pm = Pixmap::new(120, 60).unwrap();
            let btn = SelRect {
                x: 20,
                y: 15,
                w: 80,
                h: 30,
            };
            draw_focus_ring(&mut ring_pm, btn, 7.0, pal, 1.0);
            let painted = ring_pm
                .data()
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|px| px[3] > 180)
                .count();
            assert!(
                painted > 100,
                "focus ring should paint crisp border pixels, got {painted}"
            );
        }
    }
}
