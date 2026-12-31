// SPDX-License-Identifier: GPL-3.0-only
//! 徽标形态下拉：工具栏「序号徽标」格子弹开的自绘浮层。
//! 三行各画一个徽标缩略图（数字 / 对勾 / 叉号），当前项用强调底色标出，悬停项给底色。
//! 布局与命中走 `menu`（与线型下拉共用）。

use tiny_skia::Pixmap;

use crate::editor::{BadgeMark, BadgeStyle, Point, SerialFormat};
use crate::overlay::geometry::SelRect;
use crate::overlay::shape::rounded_rect;
use crate::overlay::ui::Ui;
use crate::render;
use crate::render::glass::{GlassStyle, LensStyle, render_glass_lens, render_glass_surface};
use crate::render::text::{self as dwrite, FontSpec};
use crate::theme::Palette;

use super::menu::Menu;

/// 面板宽度基准值（容纳 3 形态 + 5 外观样式 + 5 序号格式与中文标签）。
const W_BASE: f32 = 120.0;

/// 徽标下拉可选条目（形态 / 外观样式 / 序号格式）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BadgeMenuItem {
    Mark(BadgeMark),
    Style(BadgeStyle),
    Format(SerialFormat),
}

/// 展开中的徽标形态 / 样式 / 序号格式下拉。
#[derive(Clone, Debug)]
pub struct BadgeMenu {
    menu: Menu,
}

impl BadgeMenu {
    /// 从徽标格子与工具栏位置展开：优先显示在工具栏上方，空间不足时翻到下方。
    pub fn open(btn: SelRect, bar: SelRect, vw: i32, vh: i32, ui: Ui) -> Self {
        let rows = BadgeMark::ALL.len() + BadgeStyle::ALL.len() + SerialFormat::ALL.len();
        Self {
            menu: Menu::open(btn, bar, rows, W_BASE, vw, vh, ui),
        }
    }

    /// 界面缩放（绘制用）。
    pub(in crate::overlay) fn ui(&self) -> Ui {
        self.menu.ui()
    }

    /// 面板矩形（脏区用）。
    pub(in crate::overlay) fn rect(&self) -> SelRect {
        self.menu.rect
    }

    /// 某一项的行矩形（绘制用）。
    fn row_rect(&self, index: usize) -> SelRect {
        self.menu.row_rect(index)
    }

    /// 该项是否悬停中（绘制高亮用）。
    fn hovered(&self, index: usize) -> bool {
        self.menu.hover() == Some(index)
    }

    /// 命中形态项（兼容既有单测：行 0..3 对应 `BadgeMark::ALL`）。
    #[allow(dead_code)]
    pub fn hit(&self, x: i32, y: i32) -> Option<BadgeMark> {
        self.menu.hit_row(x, y).and_then(|i| BadgeMark::ALL.get(i).copied())
    }

    /// 命中任意项（形态 / 外观样式 / 序号格式）。
    pub fn hit_item(&self, x: i32, y: i32) -> Option<BadgeMenuItem> {
        let row = self.menu.hit_row(x, y)?;
        let n_marks = BadgeMark::ALL.len();
        let n_styles = BadgeStyle::ALL.len();
        if row < n_marks {
            Some(BadgeMenuItem::Mark(BadgeMark::ALL[row]))
        } else if row < n_marks + n_styles {
            Some(BadgeMenuItem::Style(BadgeStyle::ALL[row - n_marks]))
        } else {
            SerialFormat::ALL
                .get(row - n_marks - n_styles)
                .copied()
                .map(BadgeMenuItem::Format)
        }
    }

    /// 更新悬停项；返回是否变化（供局部重绘）。
    pub fn hover_at(&mut self, x: i32, y: i32) -> bool {
        self.menu.hover_at(x, y)
    }

    /// 鼠标是否在面板内（光标形状与点击分流用）。
    pub fn contains(&self, x: i32, y: i32) -> bool {
        self.menu.contains(x, y)
    }
}

/// 兼容默认渲染入口（供既有测试直接调用）。
#[allow(dead_code)]
pub(in crate::overlay) fn render(pixmap: &mut Pixmap, menu: &BadgeMenu, current: BadgeMark, p: &Palette) {
    render_ex(pixmap, menu, current, BadgeStyle::FilledCircle, SerialFormat::Arabic, p);
}

/// 绘制完整徽标下拉：形态（3 项）+ 外观样式（5 项）+ 序号格式（5 项）。
pub(in crate::overlay) fn render_ex(
    pixmap: &mut Pixmap,
    menu: &BadgeMenu,
    current_mark: BadgeMark,
    current_style: BadgeStyle,
    current_format: SerialFormat,
    p: &Palette,
) {
    let ui = menu.ui();
    let dark = p.bg[0] < 128;
    render_glass_surface(
        pixmap,
        menu.menu.rect,
        ui.f(14.0),
        dark,
        ui.scale(),
        GlassStyle::Popover,
    );
    let n_marks = BadgeMark::ALL.len();
    let n_styles = BadgeStyle::ALL.len();
    let spec = FontSpec::ui(ui.f(11.5));

    // 1) 徽标形态（保持居中绘制，兼容缩略图中心命中单测）
    for (i, mark) in BadgeMark::ALL.iter().enumerate() {
        let r = menu.row_rect(i);
        let active = *mark == current_mark;
        if active {
            render_glass_lens(pixmap, r, ui.f(7.0), dark, ui.scale(), LensStyle::Active);
        } else if menu.hovered(i) {
            render_glass_lens(pixmap, r, ui.f(7.0), dark, ui.scale(), LensStyle::Hover);
        }
        let radius = r.h as f32 * 0.36;
        let center = Point::new(r.x as f32 + r.w as f32 * 0.5, r.y as f32 + r.h as f32 * 0.5);
        let body = if active { p.accent } else { p.icon };
        render::badge_preview(pixmap, center, radius, mark.sample(), body, render::contrast_ink(body));
    }

    // 2) 5 种徽标外观样式
    draw_row_sep(pixmap, menu.row_rect(n_marks), p, ui);
    for (k, style) in BadgeStyle::ALL.iter().enumerate() {
        let idx = n_marks + k;
        let r = menu.row_rect(idx);
        let active = *style == current_style;
        if active {
            render_glass_lens(pixmap, r, ui.f(7.0), dark, ui.scale(), LensStyle::Active);
        } else if menu.hovered(idx) {
            render_glass_lens(pixmap, r, ui.f(7.0), dark, ui.scale(), LensStyle::Hover);
        }
        let radius = r.h as f32 * 0.32;
        let center = Point::new(r.x as f32 + ui.f(18.0), r.y as f32 + r.h as f32 * 0.5);
        let body = if active { p.accent } else { p.icon };
        render::badge_style_preview(pixmap, center, radius, *style, body, render::contrast_ink(body));
        let (_, th) = dwrite::measure(style.label(), &spec);
        let tx = r.x as f32 + ui.f(34.0);
        let ty = r.y as f32 + (r.h as f32 - th) * 0.5;
        dwrite::draw(
            pixmap,
            Point::new(tx, ty),
            style.label(),
            &spec,
            if active { p.accent_text } else { p.text },
            tiny_skia::Transform::identity(),
        );
    }

    // 3) 5 种序号序列格式（1,2,3 / A,B,C / a,b,c / I,II,III / 一,二,三）
    draw_row_sep(pixmap, menu.row_rect(n_marks + n_styles), p, ui);
    for (k, fmt) in SerialFormat::ALL.iter().enumerate() {
        let idx = n_marks + n_styles + k;
        let r = menu.row_rect(idx);
        let active = *fmt == current_format;
        if active {
            render_glass_lens(pixmap, r, ui.f(7.0), dark, ui.scale(), LensStyle::Active);
        } else if menu.hovered(idx) {
            render_glass_lens(pixmap, r, ui.f(7.0), dark, ui.scale(), LensStyle::Hover);
        }
        let sample = format!("{} · {}", fmt.format(1), fmt.label());
        let (_, th) = dwrite::measure(&sample, &spec);
        let tx = r.x as f32 + ui.f(12.0);
        let ty = r.y as f32 + (r.h as f32 - th) * 0.5;
        dwrite::draw(
            pixmap,
            Point::new(tx, ty),
            &sample,
            &spec,
            if active { p.accent_text } else { p.text },
            tiny_skia::Transform::identity(),
        );
    }
}

fn draw_row_sep(pixmap: &mut Pixmap, row: SelRect, p: &Palette, ui: Ui) {
    let sep = SelRect {
        x: row.x + ui.px(8.0),
        y: row.y,
        w: (row.w - ui.px(16.0)).max(1),
        h: 1,
    };
    rounded_rect(pixmap, sep, 0.0, p.border, None);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Ui {
        Ui::from_dpi(96)
    }

    fn btn(x: i32, y: i32) -> SelRect {
        SelRect { x, y, w: 26, h: 26 }
    }

    fn bar(x: i32, y: i32) -> SelRect {
        SelRect { x, y, w: 560, h: 34 }
    }

    /// 三行各命中自己，面板外不命中（几何细节见 `menu` 的测试）。
    #[test]
    fn hit_maps_rows_to_marks() {
        let m = BadgeMenu::open(btn(200, 400 + 34), bar(200, 400), 1366, 768, base());
        for (i, mark) in BadgeMark::ALL.iter().enumerate() {
            let r = m.row_rect(i);
            assert_eq!(m.hit(r.x + 4, r.y + 4), Some(*mark), "第 {i} 行应命中 {mark:?}");
            assert_eq!(
                m.hit_item(r.x + 4, r.y + 4),
                Some(BadgeMenuItem::Mark(*mark)),
                "hit_item 应命中形态"
            );
        }
        for (k, style) in BadgeStyle::ALL.iter().enumerate() {
            let r = m.row_rect(BadgeMark::ALL.len() + k);
            assert_eq!(
                m.hit_item(r.x + 4, r.y + 4),
                Some(BadgeMenuItem::Style(*style)),
                "样式行应命中 {style:?}"
            );
        }
        for (k, fmt) in SerialFormat::ALL.iter().enumerate() {
            let r = m.row_rect(BadgeMark::ALL.len() + BadgeStyle::ALL.len() + k);
            assert_eq!(
                m.hit_item(r.x + 4, r.y + 4),
                Some(BadgeMenuItem::Format(*fmt)),
                "序号格式行应命中 {fmt:?}"
            );
        }
        assert_eq!(m.hit(m.rect().x - 10, m.rect().y + 4), None, "面板外不命中");
    }

    /// 三行都画出了墨水（不是空面板）：徽标缩略图可见。
    #[test]
    fn render_paints_marks() {
        let m = BadgeMenu::open(btn(200, 434), bar(200, 400), 1366, 768, base());
        // 面板按**屏幕坐标**绘制（与真实绘制一致），所以画布要包住它的原点
        let mut px = Pixmap::new((m.rect().x + m.rect().w) as u32, (m.rect().y + m.rect().h) as u32).unwrap();
        render(&mut px, &m, BadgeMark::Check, &crate::theme::LIGHT);
        for (i, _) in BadgeMark::ALL.iter().enumerate() {
            let r = m.row_rect(i);
            let cx = (r.x + r.w / 2) as u32;
            let cy = (r.y + r.h / 2) as u32;
            let px_ = px.pixel(cx, cy).expect("行中心应有像素");
            assert!(px_.alpha() > 0, "第 {i} 行中心应画出徽标");
        }
    }
}
