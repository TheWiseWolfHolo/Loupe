// SPDX-License-Identifier: GPL-3.0-only
//! 尺寸 / 粗细液态玻璃滑条弹出胶囊：点击粗细胶囊、字号格或遮罩暗度时展开。
//! 优先出现在工具栏下方，底部空间不足时翻到上方，全程使用无色光学水晶玻璃与统一玻璃滑块。

use tiny_skia::{Pixmap, Transform};

use crate::editor::Point;
use crate::overlay::geometry::{SelRect, in_rect};
use crate::overlay::ui::Ui;
use crate::render::glass::{GlassStyle, render_glass_slider, render_glass_surface};
use crate::render::text::{self as dwrite, FontSpec};
use crate::theme::Palette;

use super::label::{left_text, slider_track_span};

const POP_W_BASE: f32 = 236.0;
const POP_H_BASE: f32 = 40.0;
const PAD_X_BASE: f32 = 12.0;
const LABEL_W_BASE: f32 = 54.0;
const VALUE_W_BASE: f32 = 38.0;
const INNER_GAP_BASE: f32 = 4.0;
const BAR_GAP_BASE: f32 = 8.0;
const SCREEN_MARGIN_BASE: f32 = 4.0;

/// 弹出滑条控制的参数类别。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SizeKind {
    LineWidth,
    HighlightWidth,
    FontSize,
    NumberSize,
    LoupeZoom,
    GlowOpacity,
}

impl SizeKind {
    /// 左侧标题文案。
    pub fn label(self) -> &'static str {
        match self {
            SizeKind::LineWidth => "线条粗细",
            SizeKind::HighlightWidth => "荧光笔",
            SizeKind::FontSize => "字号",
            SizeKind::NumberSize => "序号大小",
            SizeKind::LoupeZoom => "放大倍率",
            SizeKind::GlowOpacity => "遮罩暗度",
        }
    }

    /// 有效取值范围 `(min, max)`。
    pub fn range(self) -> (f32, f32) {
        match self {
            SizeKind::LineWidth => (1.0, 32.0),
            SizeKind::HighlightWidth => (8.0, 64.0),
            SizeKind::FontSize => (10.0, 96.0),
            SizeKind::NumberSize => (10.0, 96.0),
            SizeKind::LoupeZoom => (1.5, 4.0),
            SizeKind::GlowOpacity => (15.0, 90.0),
        }
    }

    /// 单步步进值（滚轮与吸附共用）。
    pub fn step(self) -> f32 {
        match self {
            SizeKind::LineWidth => 1.0,
            SizeKind::HighlightWidth => 2.0,
            SizeKind::FontSize => 1.0,
            SizeKind::NumberSize => 1.0,
            SizeKind::LoupeZoom => 0.25,
            SizeKind::GlowOpacity => 5.0,
        }
    }

    /// 钳制到合法范围并吸附到最近步进档位。
    pub fn snap(self, v: f32) -> f32 {
        let (lo, hi) = self.range();
        let step = self.step();
        let clamped = v.clamp(lo, hi);
        let steps = ((clamped - lo) / step).round();
        (lo + steps * step).clamp(lo, hi)
    }

    /// 右侧等宽数值读数格式化。
    pub fn format_value(self, v: f32) -> String {
        match self {
            SizeKind::LoupeZoom => {
                if (v * 4.0).round() as i32 % 2 == 0 {
                    format!("{v:.1}x")
                } else {
                    format!("{v:.2}x")
                }
            }
            SizeKind::GlowOpacity => format!("{}%", v.round() as i32),
            SizeKind::LineWidth | SizeKind::HighlightWidth | SizeKind::FontSize | SizeKind::NumberSize => {
                format!("{}", v.round() as i32)
            }
        }
    }
}

/// 展开中的尺寸滑条弹出条。
#[derive(Clone, Debug)]
pub struct SizePopover {
    pub rect: SelRect,
    pub kind: SizeKind,
    #[cfg_attr(not(test), allow(dead_code))]
    pub anchor_x: i32,
    #[cfg_attr(not(test), allow(dead_code))]
    pub below: bool,
    pub slider_rect: SelRect,
    ui: Ui,
}

impl SizePopover {
    /// 从锚点按钮与工具栏包围矩形展开：优先在工具栏下方展开，空间不足时翻到上方，始终钳在屏内。
    pub fn open(kind: SizeKind, anchor: SelRect, bar: SelRect, vw: i32, vh: i32, ui: Ui) -> Self {
        let w = ui.px(POP_W_BASE);
        let h = ui.px(POP_H_BASE);
        let margin = ui.px(SCREEN_MARGIN_BASE);
        let gap = ui.px(BAR_GAP_BASE);
        let anchor_x = anchor.x + anchor.w / 2;

        let x = (anchor_x - w / 2).clamp(margin, (vw - w - margin).max(margin));
        let below_y = bar.y + bar.h + gap;
        let above_y = bar.y - h - gap;
        let (y, below) = if below_y + h <= vh - margin {
            (below_y, true)
        } else if above_y >= margin {
            (above_y, false)
        } else {
            (below_y.clamp(margin, (vh - h - margin).max(margin)), true)
        };

        let rect = SelRect { x, y, w, h };
        let pad_x = ui.px(PAD_X_BASE);
        let label_w = ui.px(LABEL_W_BASE);
        let val_w = ui.px(VALUE_W_BASE);
        let inner_gap = ui.px(INNER_GAP_BASE);
        let slider_x = rect.x + pad_x + label_w + inner_gap;
        let slider_right = rect.x + rect.w - pad_x - val_w - inner_gap;
        let slider_rect = SelRect {
            x: slider_x,
            y: rect.y + ui.px(2.0),
            w: (slider_right - slider_x).max(ui.px(24.0)),
            h: (rect.h - ui.px(4.0)).max(ui.px(24.0)),
        };

        Self {
            rect,
            kind,
            anchor_x,
            below,
            slider_rect,
            ui,
        }
    }

    /// 鼠标是否在弹出条内。
    pub fn contains(&self, x: i32, y: i32) -> bool {
        in_rect(self.rect, x, y)
    }

    /// 鼠标是否在滑条可拖拽命中区内。
    pub fn hit_slider(&self, x: i32, y: i32) -> bool {
        in_rect(self.slider_rect, x, y)
    }

    /// 将屏幕水平坐标映射并吸附为当前参数值。
    pub fn value_from_x(&self, x: i32) -> f32 {
        let (x0, x1) = slider_track_span(self.slider_rect, self.ui);
        let t = ((x as f32 - x0) / (x1 - x0)).clamp(0.0, 1.0);
        let (lo, hi) = self.kind.range();
        self.kind.snap(lo + t * (hi - lo))
    }
}

/// 绘制液态玻璃尺寸滑条胶囊（简洁单行，去多余提示文案）。
pub fn render(pixmap: &mut Pixmap, pop: &SizePopover, value: f32, p: &Palette) {
    let ui = pop.ui;
    let dark = p.bg[0] < 128;
    let rad = (pop.rect.h as f32 * 0.48).min(ui.f(18.0));
    render_glass_surface(pixmap, pop.rect, rad, dark, ui.scale(), GlassStyle::Popover);

    let pad_x = ui.px(PAD_X_BASE);
    let inner_gap = ui.px(INNER_GAP_BASE);

    let label_rect = SelRect {
        x: pop.rect.x,
        y: pop.rect.y,
        w: (pop.slider_rect.x - pop.rect.x).max(1),
        h: pop.rect.h,
    };
    let label_spec = FontSpec::ui(ui.f(12.0));
    left_text(pixmap, label_rect, pad_x, pop.kind.label(), &label_spec, p.text);

    let (lo, hi) = pop.kind.range();
    let t = if (hi - lo).abs() > f32::EPSILON {
        ((value - lo) / (hi - lo)).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let (x0, x1) = slider_track_span(pop.slider_rect, ui);
    let cy = pop.rect.y as f32 + pop.rect.h as f32 * 0.5;
    render_glass_slider(pixmap, x0, x1, cy, t, true, dark, ui.scale());

    let val_x = pop.slider_rect.x + pop.slider_rect.w + inner_gap;
    let val_right = pop.rect.x + pop.rect.w - pad_x;
    let val_text = pop.kind.format_value(value);
    let val_spec = FontSpec::mono_medium(ui.f(12.0));
    let (tw, th) = dwrite::measure(&val_text, &val_spec);
    let tx = (val_right as f32 - tw).max(val_x as f32);
    let ty = pop.rect.y as f32 + (pop.rect.h as f32 - th) * 0.5;
    dwrite::draw(
        pixmap,
        Point::new(tx, ty),
        &val_text,
        &val_spec,
        p.text,
        Transform::identity(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Ui {
        Ui::from_dpi(96)
    }

    fn anchor(x: i32, y: i32) -> SelRect {
        SelRect { x, y, w: 54, h: 28 }
    }

    fn bar(x: i32, y: i32) -> SelRect {
        SelRect { x, y, w: 480, h: 38 }
    }

    #[test]
    fn size_kind_snap_and_format() {
        assert_eq!(SizeKind::LineWidth.label(), "线条粗细");
        assert_eq!(SizeKind::HighlightWidth.label(), "荧光笔");
        assert_eq!(SizeKind::FontSize.label(), "字号");
        assert_eq!(SizeKind::NumberSize.label(), "序号大小");
        assert_eq!(SizeKind::LoupeZoom.label(), "放大倍率");
        assert_eq!(SizeKind::GlowOpacity.label(), "遮罩暗度");

        assert_eq!(SizeKind::LineWidth.snap(0.0), 1.0);
        assert_eq!(SizeKind::LineWidth.snap(4.4), 4.0);
        assert_eq!(SizeKind::LineWidth.snap(99.0), 32.0);
        assert_eq!(SizeKind::HighlightWidth.snap(9.1), 10.0);
        assert_eq!(SizeKind::HighlightWidth.snap(70.0), 64.0);
        assert_eq!(SizeKind::FontSize.snap(5.0), 10.0);
        assert_eq!(SizeKind::NumberSize.snap(120.0), 96.0);
        assert_eq!(SizeKind::LoupeZoom.snap(1.63), 1.75);
        assert_eq!(SizeKind::LoupeZoom.format_value(1.5), "1.5x");
        assert_eq!(SizeKind::LoupeZoom.format_value(1.75), "1.75x");
        assert_eq!(SizeKind::LoupeZoom.format_value(2.0), "2.0x");
        assert_eq!(SizeKind::LoupeZoom.format_value(2.25), "2.25x");
        assert_eq!(SizeKind::GlowOpacity.snap(17.0), 15.0);
        assert_eq!(SizeKind::GlowOpacity.snap(18.0), 20.0);
        assert_eq!(SizeKind::GlowOpacity.format_value(45.0), "45%");
        assert_eq!(SizeKind::LineWidth.format_value(4.0), "4");
    }

    #[test]
    fn popover_prefers_below_and_flips_above_at_bottom() {
        let ui = base();
        let (vw, vh) = (1366, 768);
        let below = SizePopover::open(SizeKind::LineWidth, anchor(300, 200), bar(200, 200), vw, vh, ui);
        assert!(below.below, "空间充足时应优先在工具栏下方展开");
        assert!(below.rect.y >= 200 + 38);
        assert_eq!(below.anchor_x, 327);

        let flipped = SizePopover::open(SizeKind::FontSize, anchor(300, 720), bar(200, 720), vw, vh, ui);
        assert!(!flipped.below, "靠近屏幕底部时应翻到上方");
        assert!(flipped.rect.y + flipped.rect.h <= 720);

        let right_edge = SizePopover::open(
            SizeKind::GlowOpacity,
            anchor(vw - 40, 200),
            bar(vw - 480, 200),
            vw,
            vh,
            ui,
        );
        assert!(right_edge.rect.x + right_edge.rect.w <= vw, "右边缘应钳回屏内");

        let hidpi = SizePopover::open(
            SizeKind::LineWidth,
            anchor(600, 400),
            bar(400, 400),
            2732,
            1536,
            Ui::from_dpi(192),
        );
        assert_eq!(hidpi.rect.w, below.rect.w * 2);
        assert_eq!(hidpi.rect.h, below.rect.h * 2);
    }

    #[test]
    fn slider_hit_and_value_mapping() {
        let pop = SizePopover::open(SizeKind::LoupeZoom, anchor(300, 200), bar(200, 200), 1366, 768, base());
        assert!(pop.contains(pop.rect.x + 10, pop.rect.y + 10));
        assert!(!pop.contains(pop.rect.x - 1, pop.rect.y + 10));
        assert!(pop.hit_slider(pop.slider_rect.x + 4, pop.slider_rect.y + 4));
        assert!(!pop.hit_slider(pop.rect.x + 4, pop.slider_rect.y + 4));

        assert_eq!(pop.value_from_x(pop.slider_rect.x), 1.5);
        assert_eq!(pop.value_from_x(pop.slider_rect.x + pop.slider_rect.w), 4.0);
        let mid = pop.value_from_x(pop.slider_rect.x + pop.slider_rect.w / 2);
        assert!((mid - 2.75).abs() < 1e-4, "中点应映射到 2.75x, 实际 {mid}");
    }

    #[test]
    fn render_paints_both_orientations() {
        for (y, palette) in [(200, &crate::theme::LIGHT), (720, &crate::theme::DARK)] {
            let pop = SizePopover::open(SizeKind::LineWidth, anchor(300, y), bar(200, y), 1366, 768, base());
            let mut pm = Pixmap::new(
                (pop.rect.x + pop.rect.w + 16) as u32,
                (pop.rect.y + pop.rect.h + 16) as u32,
            )
            .unwrap();
            render(&mut pm, &pop, 8.0, palette);
            let cx = (pop.slider_rect.x + pop.slider_rect.w / 2) as u32;
            let cy = (pop.slider_rect.y + pop.slider_rect.h / 2) as u32;
            assert!(pm.pixel(cx, cy).is_some_and(|px| px.alpha() > 0));
        }
    }
}
