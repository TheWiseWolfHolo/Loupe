// SPDX-License-Identifier: GPL-3.0-only
//! 弹出菜单上屏绘制（Claude Editorial 风格）：
//! 柔和悬浮阴影 → 暖纸/炭黑圆角卡片 → 1px 细边框 → 左侧 15px 极简细线图标 / 陶土对勾 →
//! 等宽右对齐快捷键 → premultiplied BGRA → UpdateLayeredWindow。

use tiny_skia::Pixmap;
use windows::Win32::Foundation::{COLORREF, POINT, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION, GetDC, ReleaseDC};
use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, ULW_ALPHA, UpdateLayeredWindow};

use super::super::super::overlay::geometry::SelRect;
use crate::editor::Point as FPoint;
use crate::overlay::shape::rounded_rect;
use crate::overlay::surface::convert_rgba_to_bgra;
use crate::render::glass::{LensStyle, render_glass_lens};
use crate::render::text as dwrite;

use super::icons;
use super::{CORNER, Ctx, Item, PAD_X, SEP_H};

/// 将弹出菜单渲染到独立 `Pixmap`（上屏与视觉验收单测共用）。
#[allow(clippy::too_many_arguments)]
pub(super) fn render_menu_pixmap(
    items: &[Item],
    ys: &[i32],
    w: i32,
    h: i32,
    shadow_pad: i32,
    card_w: i32,
    card_h: i32,
    item_h: i32,
    left_pad: i32,
    has_leading: bool,
    hover: Option<usize>,
    scale: f32,
    p: &crate::theme::Palette,
) -> Option<Pixmap> {
    let mut pix = Pixmap::new(w as u32, h as u32)?;
    let s = scale;
    let sp = shadow_pad;
    let pad_x = (PAD_X as f32 * s).round() as i32;
    let inset_x = (6.0 * s).round() as i32;
    let ui_spec = dwrite::FontSpec::ui(13.2 * s);
    let ui_med = dwrite::FontSpec::ui_medium(13.2 * s);
    let mono_spec = dwrite::FontSpec::mono(11.0 * s);
    let is_dark = p.bg[0] < 128;

    // 1) Claude Editorial 悬浮阴影 + 圆角暖底卡片 + 1px 细边框（复用 theme::chrome）
    crate::theme::chrome::draw_editorial_card(
        &mut pix,
        SelRect {
            x: sp,
            y: sp,
            w: card_w,
            h: card_h,
        },
        CORNER * s,
        p,
        s,
        crate::theme::chrome::ShadowStyle::Elevated,
    );

    let tr = tiny_skia::Transform::identity();
    let icon_sz = 14.5 * s;
    let icon_x = sp as f32 + (12.0 * s);
    let text_x = (sp + left_pad) as f32;
    let right_edge = (sp + card_w - pad_x) as f32;
    let danger_ink: [u8; 4] = p.error;

    for (i, it) in items.iter().enumerate() {
        let y = ys[i];
        let hovered = hover == Some(i);

        if it.separator_before {
            let line_y = y - (SEP_H as f32 * s).round() as i32 / 2;
            let rect = SelRect {
                x: sp + pad_x,
                y: line_y,
                w: card_w - pad_x * 2,
                h: 1,
            };
            rounded_rect(&mut pix, rect, 0.5, p.divider, None);
        }

        // 内缩圆角液态玻璃悬停透镜（危险项改暗绯红透光玻璃）
        if hovered {
            let rect = SelRect {
                x: sp + inset_x,
                y: y + 1,
                w: card_w - inset_x * 2,
                h: item_h - 2,
            };
            let style = if it.danger {
                LensStyle::TintedDanger
            } else {
                LensStyle::Hover
            };
            render_glass_lens(&mut pix, rect, 8.0 * s, is_dark, s, style);
        }

        // 左侧图标 / 勾选状态槽：纯净无色水晶活动透镜 + 高对比单色图标/对勾（彻底清除旧暖棕硬编码）
        if has_leading {
            let iy = y as f32 + (item_h as f32 - icon_sz) * 0.5;
            if it.checked {
                let pill_pad = 3.0 * s;
                let pill_rect = SelRect {
                    x: (icon_x - pill_pad).round() as i32,
                    y: (iy - pill_pad).round() as i32,
                    w: (icon_sz + pill_pad * 2.0).round() as i32,
                    h: (icon_sz + pill_pad * 2.0).round() as i32,
                };
                render_glass_lens(&mut pix, pill_rect, 6.0 * s, is_dark, s, LensStyle::Active);
                if let Some(ic) = it.icon {
                    icons::draw_icon(&mut pix, ic, icon_x, iy, icon_sz, p.accent_text);
                } else {
                    icons::draw_check(&mut pix, icon_x, iy, icon_sz, p.accent_text);
                }
            } else if let Some(ic) = it.icon {
                let ic_color = if it.danger {
                    if hovered {
                        [255, 255, 255, 245]
                    } else {
                        [danger_ink[0], danger_ink[1], danger_ink[2], 210]
                    }
                } else if hovered {
                    p.text
                } else {
                    p.text_dim
                };
                icons::draw_icon(&mut pix, ic, icon_x, iy, icon_sz, ic_color);
            }
        }

        let label_color = if it.danger && hovered {
            [255, 255, 255, 255]
        } else if it.checked {
            p.accent_text
        } else {
            p.text
        };
        let spec = if it.checked { &ui_med } else { &ui_spec };
        let (_, th) = dwrite::measure(&it.text, spec);
        let ty = y as f32 + (item_h as f32 - th) * 0.5;
        dwrite::draw(&mut pix, FPoint::new(text_x, ty), &it.text, spec, label_color, tr);

        if !it.shortcut.is_empty() {
            let (sw, sh) = dwrite::measure(&it.shortcut, &mono_spec);
            let sy = y as f32 + (item_h as f32 - sh) * 0.5;
            let sc_color = if it.danger && hovered {
                [255, 255, 255, 215]
            } else {
                p.text_dim
            };
            dwrite::draw(
                &mut pix,
                FPoint::new(right_edge - sw, sy),
                &it.shortcut,
                &mono_spec,
                sc_color,
                tr,
            );
        }
    }

    Some(pix)
}

/// 全量重绘：阴影 + 内容 → premultiplied BGRA → UpdateLayeredWindow 上屏。
pub(super) fn present(ctx: &Ctx) {
    let Some(pix) = render_menu_pixmap(
        &ctx.items,
        &ctx.ys,
        ctx.w,
        ctx.h,
        ctx.shadow_pad,
        ctx.card_w,
        ctx.card_h,
        ctx.item_h,
        ctx.left_pad,
        ctx.has_leading,
        ctx.hover,
        ctx.scale,
        ctx.palette,
    ) else {
        return;
    };

    // premultiplied RGBA → BGRA 上屏
    convert_rgba_to_bgra(pix.data(), ctx.dib_bits as usize, ctx.w, 0, 0, ctx.w, ctx.h, 1);
    unsafe {
        let hdc_screen = GetDC(None);
        if hdc_screen.0.is_null() {
            return;
        }
        let mut wr = RECT::default();
        let _ = GetWindowRect(ctx.hwnd, &mut wr);
        let pt = POINT { x: wr.left, y: wr.top };
        let size = SIZE { cx: ctx.w, cy: ctx.h };
        let pt_src = POINT::default();
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let _ = UpdateLayeredWindow(
            ctx.hwnd,
            Some(hdc_screen),
            Some(&pt as *const POINT),
            Some(&size as *const SIZE),
            Some(ctx.mem_dc),
            Some(&pt_src as *const POINT),
            COLORREF(0),
            Some(&blend as *const BLENDFUNCTION),
            ULW_ALPHA,
        );
        let _ = ReleaseDC(None, hdc_screen);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::popmenu::{ICON_PAD_X, ITEM_H, MenuIcon, PAD_Y, SHADOW_PAD};

    #[test]
    fn renders_menu_with_icons_check_and_danger_without_panicking() {
        let items = vec![
            Item::new(1, "截图")
                .with_icon(MenuIcon::Capture)
                .with_shortcut("Ctrl+1"),
            Item::new(2, "窗口置顶")
                .with_icon(MenuIcon::Topmost)
                .with_shortcut("T")
                .with_checked(true)
                .with_sep(),
            Item::new(3, "退出").with_icon(MenuIcon::Power).with_danger().with_sep(),
            Item::owned(4, format!("贴图分组：{} ({})", "设计稿", 3))
                .with_icon(MenuIcon::Table)
                .with_checked(true),
        ];
        let mut ys = Vec::new();
        let mut y = SHADOW_PAD + PAD_Y;
        for it in &items {
            if it.separator_before {
                y += SEP_H;
            }
            ys.push(y);
            y += ITEM_H;
        }
        let card_h = (y - SHADOW_PAD) + PAD_Y;
        let card_w = 240;
        let pm = render_menu_pixmap(
            &items,
            &ys,
            card_w + SHADOW_PAD * 2,
            card_h + SHADOW_PAD * 2,
            SHADOW_PAD,
            card_w,
            card_h,
            ITEM_H,
            ICON_PAD_X,
            true,
            Some(0),
            1.0,
            &crate::theme::LIGHT,
        )
        .expect("菜单渲染");
        assert!(pm.width() > 200 && pm.height() > 100);
    }

    #[test]
    #[ignore = "视觉 QA 输出 PNG 到临时目录"]
    fn popmenu_visual_dump() {
        let items = vec![
            Item::new(1, "截图")
                .with_icon(MenuIcon::Capture)
                .with_shortcut("Ctrl+1"),
            Item::new(2, "自定义截图…")
                .with_icon(MenuIcon::CustomArea)
                .with_shortcut("Alt+1"),
            Item::new(3, "录制屏幕（GIF / WebP / MP4）")
                .with_icon(MenuIcon::Record)
                .with_shortcut("Ctrl+Alt+R"),
            Item::new(4, "延时截图（3 秒）").with_icon(MenuIcon::Timer),
            Item::new(5, "从剪贴板贴图")
                .with_icon(MenuIcon::Pin)
                .with_shortcut("Ctrl+2")
                .with_sep(),
            Item::new(6, "窗口实时贴图")
                .with_icon(MenuIcon::LiveWindow)
                .with_shortcut("Alt+W"),
            Item::new(7, "从剪贴板生成二维码贴图").with_icon(MenuIcon::Qr),
            Item::new(8, "隐藏全部贴图")
                .with_icon(MenuIcon::EyeOff)
                .with_shortcut("Ctrl+Shift+2")
                .with_checked(true)
                .with_sep(),
            Item::new(9, "恢复最近关闭的贴图")
                .with_icon(MenuIcon::Restore)
                .with_shortcut("Ctrl+3"),
            Item::new(10, "设置…").with_icon(MenuIcon::Settings).with_sep(),
            Item::new(11, "退出").with_icon(MenuIcon::Power).with_danger(),
        ];
        let dir = std::env::temp_dir().join("loupe-visual-qa");
        let _ = std::fs::create_dir_all(&dir);
        for (name, pal, hover) in [
            ("light", &crate::theme::LIGHT, Some(2)),
            ("dark", &crate::theme::DARK, Some(10)),
        ] {
            let mut ys = Vec::new();
            let mut y = SHADOW_PAD + PAD_Y;
            for it in &items {
                if it.separator_before {
                    y += SEP_H;
                }
                ys.push(y);
                y += ITEM_H;
            }
            let card_h = (y - SHADOW_PAD) + PAD_Y;
            let card_w = 320;
            let pm = render_menu_pixmap(
                &items,
                &ys,
                card_w + SHADOW_PAD * 2,
                card_h + SHADOW_PAD * 2,
                SHADOW_PAD,
                card_w,
                card_h,
                ITEM_H,
                ICON_PAD_X,
                true,
                hover,
                1.0,
                pal,
            )
            .expect("菜单渲染");
            let mut bg = Pixmap::new(pm.width() + 40, pm.height() + 40).unwrap();
            let c = if name == "dark" {
                tiny_skia::Color::from_rgba8(24, 24, 22, 255)
            } else {
                tiny_skia::Color::from_rgba8(236, 233, 225, 255)
            };
            bg.fill(c);
            bg.draw_pixmap(
                20,
                20,
                pm.as_ref(),
                &tiny_skia::PixmapPaint::default(),
                tiny_skia::Transform::identity(),
                None,
            );
            let out = dir.join(format!("loupe-popmenu-{name}.png"));
            std::fs::write(&out, bg.encode_png().unwrap()).unwrap();
            eprintln!("已输出 {out:?}");
        }
    }
}
