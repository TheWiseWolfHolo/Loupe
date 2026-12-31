// SPDX-License-Identifier: GPL-3.0-only
//! 长截图状态条绘制：Claude Editorial 克制四分区设计，tiny-skia 圆角矩形 + 主题调色板 +
//! DirectWrite 排版。分层窗口提交（见 `window`）。
//!
//! 布局：[● 1840 px] | [▶ 自动滚动] | [选区] [撤销] [⋯] | [标注] [保存] [识字] [贴图] [✓] [×]
//! 尺寸基准为 100% DPI，经 `Ui` 缩放；常规与横向静息读数保持紧凑基准宽（<= 446px），
//! 仅在显示较长瞬时提示时锁定右边界向左平滑拓宽，右侧控件屏幕坐标全程不抖动。

use std::borrow::Cow;

use tiny_skia::{FillRule, PathBuilder, Pixmap, Rect, Transform};

use crate::editor::Point;
use crate::overlay::geometry::SelRect;
use crate::overlay::shape::{paint_of, rounded_rect};
use crate::overlay::ui::Ui;
use crate::render::icon::{self, Icon};
use crate::render::text as dwrite;
use crate::theme::Palette;

/// 状态条高度基准值（物理像素）。
const BAR_H_BASE: f32 = 40.0;
/// 状态条最小宽度基准值（四分区紧凑态，含「标注」入口与横向静息读数不触发拓宽）。
pub(super) const BAR_MIN_W_BASE: f32 = 446.0;
/// 状态条最大宽度基准值（仅在显示较长瞬时提示或裁剪摘要时向左动态拓宽）。
const BAR_MAX_W_BASE: f32 = 680.0;
/// 动作图标按钮边长基准值。
const BTN_BASE: f32 = 24.0;
/// 唯一胶囊按钮（自动滚动 / 暂停）可视高度基准值（与图标按钮等高对齐，上下各留 8px 呼吸边距）。
const PILL_H_BASE: f32 = 24.0;
/// 「自动滚动 / 暂停」胶囊固定宽度基准值：切换文案时宽度不变，避免左右跳动。
const TOGGLE_W_BASE: f32 = 76.0;
/// 同组图标按钮间距基准值。
const GAP_BASE: f32 = 2.0;
/// 分区 1px 竖分隔线单侧留白基准值。
const DIV_PAD_BASE: f32 = 4.0;
/// 状态条左右外边距基准值。
const PAD_BASE: f32 = 9.0;
/// 左侧状态点半径基准值。
const DOT_R_BASE: f32 = 3.0;
/// 左侧状态点与文字间距基准值。
const DOT_TEXT_GAP_BASE: f32 = 6.0;
/// 状态条外框圆角半径基准值。
const RADIUS_BASE: f32 = 10.0;
/// 按钮与胶囊圆角基准值。
const BTN_RADIUS_BASE: f32 = 6.0;
/// 状态读数字号基准值。
const FONT_BASE: f32 = 12.0;
/// 自动滚动胶囊字号基准值。
const PILL_FONT_BASE: f32 = 12.0;
/// 「更多选项」非默认模式指示圆点直径基准值（4.5px）。
const MORE_DOT_D_BASE: f32 = 4.5;
/// 横向静息前缀（拆分渲染实现中文无衬线 + 等宽数字）。
const HORIZONTAL_PREFIX: &str = "横向 · ";

/// 状态条上的四分区控件（10 个交互单元）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    /// 开始或暂停自动滚动（整条状态栏唯一的胶囊按钮）。
    AutoScroll,
    /// 交互式调整选区（按住拖动平移 / 单击进入完整选区编辑模式）。
    AdjustRegion,
    /// 撤销最后一段。
    Undo,
    /// 更多选项菜单（自动裁剪 / 横向模式 / 顶部与底部裁剪 / 调整选区）。
    More,
    /// 标注编辑（结束长截图并直接进入 1:1 可滚动标注视图）。
    Edit,
    /// 另存为（弹出系统对话框，自选路径与格式）。
    SaveAs,
    /// 识别文字（结束长截图并直接打开显式 OCR 选字视图）。
    Ocr,
    /// 直接贴到桌面（创建贴图窗口）。
    Pin,
    /// 完成（主操作：复制并保存）。
    Done,
    /// 取消。
    Cancel,
}

impl Button {
    /// 全部按钮（气泡缓冲区按最长文案预留尺寸用）。
    pub(super) const ALL: [Button; 10] = [
        Button::AutoScroll,
        Button::AdjustRegion,
        Button::Undo,
        Button::More,
        Button::Edit,
        Button::SaveAs,
        Button::Ocr,
        Button::Pin,
        Button::Done,
        Button::Cancel,
    ];

    /// 是否为胶囊按钮（仅 `AutoScroll` 唯一一枚）。
    fn is_pill(self) -> bool {
        self == Button::AutoScroll
    }

    /// 悬浮提示文案「名称 · 快捷键」，与普通截图工具栏的气泡同格式。
    /// 快捷键是执行窗口注册的全局热键（见 `window` 与 `events`），
    /// 改键时两处要一起改，否则气泡会谎报。
    pub(super) fn tip_text(self) -> String {
        let (label, key) = match self {
            Button::AutoScroll => ("开始或暂停自动滚动", "G"),
            Button::AdjustRegion => ("调整选区（按住拖动平移 / 单击调大小）", "M"),
            Button::Undo => ("撤销", "Ctrl+Z"),
            Button::More => ("更多选项（方向 / 裁剪）", "A / H / K / J"),
            Button::Edit => ("标注编辑（1:1 滚动长图标注）", "E"),
            Button::SaveAs => ("另存为（Ctrl+Shift+S 快速保存）", "Ctrl+S"),
            Button::Ocr => ("识别文字", "Shift+C"),
            Button::Pin => ("贴到屏幕", "Ctrl+T"),
            Button::Done => ("完成（复制并保存）", "Enter"),
            Button::Cancel => ("取消", "Esc"),
        };
        format!("{label} · {key}")
    }
}

/// 按钮的可视方框（客户区坐标）：命中区高度取整条状态条（点偏上下也能命中），
/// 图标按钮按居中的正方形算，胶囊按钮按居中的胶囊高度算。
fn btn_box(r: SelRect, button: Button, ui: Ui) -> SelRect {
    if button.is_pill() {
        let ph = ui.px(PILL_H_BASE).min(r.h);
        return SelRect {
            x: r.x,
            y: r.y + (r.h - ph) / 2,
            w: r.w,
            h: ph,
        };
    }
    let side = r.w.min(r.h);
    SelRect {
        x: r.x + (r.w - side) / 2,
        y: r.y + (r.h - side) / 2,
        w: side,
        h: side,
    }
}

/// 状态条命中区信息。
pub struct Bar {
    /// 整条矩形（屏幕坐标）。
    pub rect: SelRect,
    /// 界面缩放（绘制时的圆角与字号按它缩放）。
    pub ui: Ui,
    /// 按钮命中区：(矩形, 按钮)。
    hits: Vec<(SelRect, Button)>,
    /// 分区 1（读数）与分区 2（自动滚动）之间的 1px 竖分隔线 X（客户区坐标）。
    status_divider_x: i32,
    /// 分区 2（自动滚动）与分区 3（选区 / 撤销 / 更多）之间的 1px 竖分隔线 X（客户区坐标）。
    scroll_divider_x: i32,
    /// 分区 3（编辑选项）与分区 4（输出与完成）之间的 1px 竖分隔线 X（客户区坐标）。
    action_divider_x: i32,
}

impl Bar {
    /// 命中测试。`x`/`y` 为客户区坐标（相对状态条左上角）：
    /// `WM_LBUTTONDOWN` 的 lparam 就是这个坐标系，不能再减 `rect` 原点。
    pub fn hit(&self, x: i32, y: i32) -> Option<Button> {
        self.hits
            .iter()
            .find(|(r, _)| x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h)
            .map(|(_, b)| *b)
    }

    /// 按钮的可视方框（屏幕坐标）：气泡定位用。
    pub(super) fn button_box(&self, button: Button) -> Option<SelRect> {
        self.hits.iter().find(|(_, b)| *b == button).map(|(r, _)| {
            let box_ = btn_box(*r, button, self.ui);
            SelRect {
                x: box_.x + self.rect.x,
                y: box_.y + self.rect.y,
                ..box_
            }
        })
    }
}

/// 状态条要显示的状态。
pub struct State<'a> {
    /// 是否可撤销。
    pub can_undo: bool,
    /// 反向滚动自动裁剪开关是否开启（关闭时在「更多」右上角显示提示圆点）。
    pub auto_crop: bool,
    /// 自动滚动是否运行中（开启时胶囊切为暖陶土「暂停」）。
    pub auto_scroll: bool,
    /// 是否在拼横向长图（开启时在「更多」右上角显示提示圆点）。
    pub horizontal: bool,
    /// 是否处于交互式调整选区模式（高亮「调整选区」按钮）。
    pub adjusting: bool,
    /// 「更多选项」弹出菜单是否已展开。
    pub more_open: bool,
    /// 手动顶部（横向为左侧）裁剪边距（>0 时在「更多」右上角显示提示圆点）。
    pub crop_top: u32,
    /// 手动底部（横向为右侧）裁剪边距（>0 时在「更多」右上角显示提示圆点）。
    pub crop_bottom: u32,
    /// 左侧读数或瞬时提示文字。
    pub hint: &'a str,
    /// 悬停中的按钮：立即给悬停视觉反馈，气泡延迟出现。
    pub hover: Option<Button>,
}

/// 当存在任意非默认模式（横向、关闭自动裁剪或设置了手动裁剪）时，在 `More` 右上角显示克制陶土圆点。
pub(super) fn more_has_badge(state: &State<'_>) -> bool {
    state.horizontal || !state.auto_crop || state.crop_top > 0 || state.crop_bottom > 0
}

/// 是否为纯数字 / 尺寸类等宽读数（如 `1840 px`、`640×480`、`1920×1080`）。
fn is_tabular_readout(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|c| c.is_ascii() || c == '×' || c == '·')
}

/// 按状态文案选用对应字体（纯数值读数走等宽防抖动，中文提示走界面无衬线）。
fn telemetry_font(text: &str, ui: Ui) -> dwrite::FontSpec {
    if is_tabular_readout(text) {
        dwrite::FontSpec::mono_medium(ui.f(FONT_BASE))
    } else {
        dwrite::FontSpec::ui(ui.f(FONT_BASE))
    }
}

/// 拆解带 ` px` 单位的数值读数（如 `1840 px` -> `("1840", "px")`），避免等宽空格拉出过宽空隙。
fn split_px_readout(text: &str) -> Option<&str> {
    let num = text.strip_suffix(" px")?;
    (!num.is_empty() && num.chars().all(|c| c.is_ascii_digit())).then_some(num)
}

/// 拆解静息读数结构：可选横向前缀 + 纯数字 `px` 读数。
fn parse_extent_readout(text: &str) -> Option<(bool, &str)> {
    if let Some(rest) = text.strip_prefix(HORIZONTAL_PREFIX) {
        return split_px_readout(rest).map(|num| (true, num));
    }
    split_px_readout(text).map(|num| (false, num))
}

/// 测量左侧读数宽度（`1840 px` 与 `横向 · 1840 px` 走光学字距拆分测量，与绘制严格同源）。
fn measure_telemetry(text: &str, ui: Ui) -> f32 {
    if let Some((horizontal, num)) = parse_extent_readout(text) {
        let ui_spec = dwrite::FontSpec::ui(ui.f(FONT_BASE));
        let unit_spec = dwrite::FontSpec::ui(ui.f(FONT_BASE - 0.5));
        let num_spec = dwrite::FontSpec::mono_medium(ui.f(FONT_BASE));
        let mut total = 0.0f32;
        if horizontal {
            let (hw, _) = dwrite::measure("横向", &ui_spec);
            let (dw, _) = dwrite::measure("·", &ui_spec);
            total += hw + ui.f(3.0) + dw + ui.f(3.0);
        }
        let (nw, _) = dwrite::measure(num, &num_spec);
        let (uw, _) = dwrite::measure("px", &unit_spec);
        total += nw + ui.f(2.5) + uw;
        return total;
    }
    let spec = telemetry_font(text, ui);
    dwrite::measure(text, &spec).0
}

/// 计算右侧三个功能分区（三条分隔线 + 自动滚动胶囊 + 3 个编辑选项键 + 6 个输出完成键 + 右外边距）的总宽度。
fn controls_width(ui: Ui) -> i32 {
    let pad = ui.px(PAD_BASE);
    let btn = ui.px(BTN_BASE);
    let gap = ui.px(GAP_BASE);
    let div_pad = ui.px(DIV_PAD_BASE);
    let toggle_w = ui.px(TOGGLE_W_BASE);
    let zone4_w = 6 * btn + 5 * gap;
    let zone3_w = 3 * btn + 2 * gap;
    let div_span = div_pad * 2 + 1;
    pad + zone4_w + div_span + zone3_w + div_span + toggle_w + div_span
}

/// 左侧状态点起点到状态文字起点的水平偏移（客户区坐标）。
fn text_origin_x(ui: Ui) -> f32 {
    ui.f(PAD_BASE) + ui.f(DOT_R_BASE) * 2.0 + ui.f(DOT_TEXT_GAP_BASE)
}

/// 按当前状态文字计算状态条宽度：紧凑与横向静息读数保持 `BAR_MIN_W_BASE`，
/// 仅在较长瞬时提示或裁剪摘要激活时向左平滑拓宽至 `BAR_MAX_W_BASE`。
pub fn width_for_text(text: &str, ui: Ui) -> i32 {
    let min_w = ui.px(BAR_MIN_W_BASE);
    let max_w = ui.px(BAR_MAX_W_BASE);
    if text.is_empty() {
        return min_w;
    }
    let tw = measure_telemetry(text, ui);
    let needed = (text_origin_x(ui) + tw).ceil() as i32 + controls_width(ui);
    needed.clamp(min_w, max_w)
}

/// 计算状态条几何（默认按紧凑基准宽度居中置于视口下方，空间不足则上方）。
#[cfg(test)]
fn layout(vp_x: i32, vp_w: u32, vp_y: i32, vp_h: u32, screen_h: i32, ui: Ui) -> Bar {
    layout_for_text(vp_x, vp_w, vp_y, vp_h, screen_h, "", ui)
}

/// 按指定状态文案计算状态条几何：
/// - 静息尺寸读数（如 `1840 px`、`横向 · 1840 px`）或选区尺寸（如 `640×480`）保持紧凑基准宽并相对视口居中；
/// - 较长瞬时提示激活时向左侧拓宽至刚好容纳文案，右侧全部按钮屏幕横坐标保持不动。
pub fn layout_for_text(vp_x: i32, vp_w: u32, vp_y: i32, vp_h: u32, screen_h: i32, text: &str, ui: Ui) -> Bar {
    let bar_h = ui.px(BAR_H_BASE);
    let btn = ui.px(BTN_BASE);
    let (pad, gap, margin) = (ui.px(PAD_BASE), ui.px(GAP_BASE), ui.px(6.0));
    let div_pad = ui.px(DIV_PAD_BASE);
    let base_w = ui.px(BAR_MIN_W_BASE);
    let bar_w = width_for_text(text, ui);
    let base_x = vp_x + ((vp_w as i32) - base_w) / 2;
    let x = base_x - (bar_w - base_w);
    let below = vp_y + vp_h as i32 + margin;
    let y = if below + bar_h <= screen_h {
        below
    } else {
        vp_y - bar_h - margin
    };

    let mut hits = Vec::with_capacity(Button::ALL.len());
    let mut right_edge = bar_w - pad;

    // 分区 4（输出与完成），从右往左排：取消、完成（主操作）、贴图、识字、另存为、标注编辑
    let mut zone4_left = right_edge;
    for b in [
        Button::Cancel,
        Button::Done,
        Button::Pin,
        Button::Ocr,
        Button::SaveAs,
        Button::Edit,
    ] {
        let bx = right_edge - btn;
        hits.push((
            SelRect {
                x: bx,
                y: 0,
                w: btn,
                h: bar_h,
            },
            b,
        ));
        zone4_left = bx;
        right_edge = bx - gap;
    }

    // 分隔线 3：分区 3 | 分区 4
    let action_divider_x = zone4_left - div_pad - 1;
    right_edge = action_divider_x - div_pad;

    // 分区 3（编辑与选项），从右往左排：更多选项、撤销、调整选区
    let mut zone3_left = right_edge;
    for b in [Button::More, Button::Undo, Button::AdjustRegion] {
        let bx = right_edge - btn;
        hits.push((
            SelRect {
                x: bx,
                y: 0,
                w: btn,
                h: bar_h,
            },
            b,
        ));
        zone3_left = bx;
        right_edge = bx - gap;
    }

    // 分隔线 2：分区 2 | 分区 3
    let scroll_divider_x = zone3_left - div_pad - 1;
    right_edge = scroll_divider_x - div_pad;

    // 分区 2（自动滚动 / 暂停唯一胶囊）
    let toggle_w = ui.px(TOGGLE_W_BASE);
    let zone2_left = right_edge - toggle_w;
    hits.push((
        SelRect {
            x: zone2_left,
            y: 0,
            w: toggle_w,
            h: bar_h,
        },
        Button::AutoScroll,
    ));

    // 分隔线 1：分区 1（读数） | 分区 2
    let status_divider_x = zone2_left - div_pad - 1;

    Bar {
        rect: SelRect {
            x,
            y,
            w: bar_w,
            h: bar_h,
        },
        ui,
        hits,
        status_divider_x,
        scroll_divider_x,
        action_divider_x,
    }
}

/// 按可用宽度截断超长提示文本（带省略号），避免极窄屏幕下文字溢入控件区。
fn fit_text<'a>(text: &'a str, spec: &dwrite::FontSpec, max_w: f32) -> Cow<'a, str> {
    if max_w <= 0.0 {
        return Cow::Borrowed("");
    }
    let (tw, _) = dwrite::measure(text, spec);
    if tw <= max_w {
        return Cow::Borrowed(text);
    }
    let chars: Vec<char> = text.chars().collect();
    let mut len = chars.len();
    while len > 1 {
        len -= 1;
        let mut cand: String = chars[..len].iter().collect();
        cand.push('…');
        let (cw, _) = dwrite::measure(&cand, spec);
        if cw <= max_w {
            return Cow::Owned(cand);
        }
    }
    Cow::Borrowed("")
}

/// 绘制实心圆点（用于左侧状态点与「更多」右上角提示圆点）。
fn fill_circle(pixmap: &mut Pixmap, cx: f32, cy: f32, radius: f32, color: [u8; 4]) {
    let mut pb = PathBuilder::new();
    pb.push_circle(cx, cy, radius);
    if let Some(path) = pb.finish() {
        let mut paint = paint_of(color);
        paint.anti_alias = true;
        pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
    }
}

/// 在自动滚动胶囊内绘制精致播放三角（空闲）或双竖杠暂停（运行中）微图标。
fn draw_scroll_micro_glyph(pixmap: &mut Pixmap, x: f32, cy: f32, running: bool, color: [u8; 4], ui: Ui) {
    let mut paint = paint_of(color);
    paint.anti_alias = true;
    if running {
        let bar_w = ui.f(2.0);
        let bar_h = ui.f(8.0);
        let bar_gap = ui.f(2.4);
        let top = cy - bar_h * 0.5;
        for bx in [x, x + bar_w + bar_gap] {
            if let Some(rect) = Rect::from_xywh(bx, top, bar_w, bar_h) {
                pixmap.fill_rect(rect, &paint, Transform::identity(), None);
            }
        }
    } else {
        let w = ui.f(6.2);
        let half_h = ui.f(4.0);
        let mut pb = PathBuilder::new();
        pb.move_to(x, cy - half_h);
        pb.line_to(x + w, cy);
        pb.line_to(x, cy + half_h);
        pb.close();
        if let Some(path) = pb.finish() {
            pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
        }
    }
}

/// 绘制分区 2 唯一的「自动滚动 / 暂停」胶囊按钮。
fn draw_auto_scroll_pill(pixmap: &mut Pixmap, box_: SelRect, running: bool, hovered: bool, ui: Ui, p: &Palette) {
    let rad = ui.f(BTN_RADIUS_BASE);
    if running {
        let border = if hovered { p.accent_text } else { p.accent };
        rounded_rect(pixmap, box_, rad, p.accent_soft, Some(border));
        if hovered {
            rounded_rect(pixmap, box_, rad, p.row_hover, None);
        }
    } else {
        let border = if hovered { p.text_dim } else { p.border };
        rounded_rect(pixmap, box_, rad, p.surface, Some(border));
        if hovered {
            rounded_rect(pixmap, box_, rad, p.row_hover, None);
        }
    }

    let label = if running { "暂停" } else { "自动滚动" };
    let glyph_color = if running {
        p.accent_text
    } else if hovered {
        p.accent
    } else {
        p.icon
    };
    let text_color = if running { p.accent_text } else { p.text };

    let spec = dwrite::FontSpec::ui_medium(ui.f(PILL_FONT_BASE));
    let (tw, th) = dwrite::measure(label, &spec);
    let glyph_w = ui.f(6.4);
    let glyph_gap = ui.f(4.5);
    let total_w = glyph_w + glyph_gap + tw;
    let start_x = box_.x as f32 + (box_.w as f32 - total_w) * 0.5;
    let cy = box_.y as f32 + box_.h as f32 * 0.5;

    draw_scroll_micro_glyph(pixmap, start_x, cy, running, glyph_color, ui);
    let ty = box_.y as f32 + (box_.h as f32 - th) * 0.5;
    dwrite::draw(
        pixmap,
        Point::new(start_x + glyph_w + glyph_gap, ty),
        label,
        &spec,
        text_color,
        Transform::identity(),
    );
}

/// 绘制分区 1 左侧读数或瞬时提示文字。
fn draw_telemetry(pixmap: &mut Pixmap, text: &str, tx: f32, avail: f32, bar_h: i32, ui: Ui, p: &Palette) {
    if text.is_empty() || avail <= 0.0 {
        return;
    }
    if let Some((horizontal, num)) = parse_extent_readout(text)
        && measure_telemetry(text, ui) <= avail
    {
        let ui_spec = dwrite::FontSpec::ui(ui.f(FONT_BASE));
        let unit_spec = dwrite::FontSpec::ui(ui.f(FONT_BASE - 0.5));
        let num_spec = dwrite::FontSpec::mono_medium(ui.f(FONT_BASE));
        let mut x = tx;
        if horizontal {
            let (hw, hh) = dwrite::measure("横向", &ui_spec);
            let hy = (bar_h as f32 - hh) * 0.5;
            dwrite::draw(
                pixmap,
                Point::new(x, hy),
                "横向",
                &ui_spec,
                p.text_dim,
                Transform::identity(),
            );
            x += hw + ui.f(3.0);
            let (dw, dh) = dwrite::measure("·", &ui_spec);
            let dy = (bar_h as f32 - dh) * 0.5;
            dwrite::draw(
                pixmap,
                Point::new(x, dy),
                "·",
                &ui_spec,
                p.text_dim,
                Transform::identity(),
            );
            x += dw + ui.f(3.0);
        }
        let (nw, nh) = dwrite::measure(num, &num_spec);
        let ny = (bar_h as f32 - nh) * 0.5;
        dwrite::draw(pixmap, Point::new(x, ny), num, &num_spec, p.text, Transform::identity());
        x += nw + ui.f(2.5);
        let (_, uh) = dwrite::measure("px", &unit_spec);
        let uy = (bar_h as f32 - uh) * 0.5 + ui.f(0.4);
        dwrite::draw(
            pixmap,
            Point::new(x, uy),
            "px",
            &unit_spec,
            p.text_dim,
            Transform::identity(),
        );
        return;
    }
    let spec = telemetry_font(text, ui);
    let shown = fit_text(text, &spec, avail);
    if !shown.is_empty() {
        let (_, th) = dwrite::measure(&shown, &spec);
        let ty = (bar_h as f32 - th) * 0.5;
        dwrite::draw(pixmap, Point::new(tx, ty), &shown, &spec, p.text, Transform::identity());
    }
}

/// 把状态条绘制到像素图（尺寸 = 条宽 × 条高）。
pub fn render(pixmap: &mut Pixmap, bar: &Bar, state: &State<'_>, p: &Palette) {
    let ui = bar.ui;
    let radius = ui.f(RADIUS_BASE);
    let btn_rad = ui.f(BTN_RADIUS_BASE);
    let (w, h) = (pixmap.width() as i32, pixmap.height() as i32);
    let full = SelRect { x: 0, y: 0, w, h };
    rounded_rect(pixmap, full, radius, p.bg, Some(p.border));

    // 左侧克制 6px 陶土录制状态点（自动滚动运行时带柔和外晕）
    let dot_r = ui.f(DOT_R_BASE);
    let dot_cx = ui.f(PAD_BASE) + dot_r;
    let dot_cy = h as f32 * 0.5;
    if state.auto_scroll {
        fill_circle(
            pixmap,
            dot_cx,
            dot_cy,
            dot_r + ui.f(2.2),
            [p.accent[0], p.accent[1], p.accent[2], 54],
        );
    }
    fill_circle(pixmap, dot_cx, dot_cy, dot_r, p.accent);

    // 三条克制 1px 竖分隔线：读数 | 自动滚动 | [选区 撤销 更多] | [保存 识字 贴图 完成 取消]
    let div_pad_y = ui.f(10.0);
    let div_h = (h as f32 - div_pad_y * 2.0).max(1.0);
    for div_x in [bar.status_divider_x, bar.scroll_divider_x, bar.action_divider_x] {
        if let Some(div_rect) = Rect::from_xywh(div_x as f32, div_pad_y, 1.0, div_h) {
            pixmap.fill_rect(div_rect, &paint_of(p.divider), Transform::identity(), None);
        }
    }

    // 绘制四个分区的按钮与胶囊控件
    for (r, button) in &bar.hits {
        let hovered = state.hover == Some(*button);
        let box_ = btn_box(*r, *button, ui);
        let cx = box_.x as f32 + box_.w as f32 * 0.5;
        let cy = box_.y as f32 + box_.h as f32 * 0.5;
        let side = box_.w.min(box_.h) as f32;

        match *button {
            Button::AutoScroll => {
                draw_auto_scroll_pill(pixmap, box_, state.auto_scroll, hovered, ui, p);
            }
            Button::AdjustRegion => {
                if state.adjusting {
                    rounded_rect(pixmap, box_, btn_rad, p.accent_soft, Some(p.accent));
                    if hovered {
                        rounded_rect(pixmap, box_, btn_rad, p.row_hover, None);
                    }
                } else if hovered {
                    rounded_rect(pixmap, box_, btn_rad, p.row_hover, None);
                }
                let color = if state.adjusting { p.accent_text } else { p.icon };
                icon::draw(pixmap, Icon::CustomArea, cx, cy, side, color);
            }
            Button::Undo => {
                if hovered && state.can_undo {
                    rounded_rect(pixmap, box_, btn_rad, p.row_hover, None);
                }
                let color = if state.can_undo { p.icon } else { p.icon_dim };
                icon::draw(pixmap, Icon::Undo, cx, cy, side, color);
            }
            Button::More => {
                if state.more_open {
                    rounded_rect(pixmap, box_, btn_rad, p.accent_soft, Some(p.accent));
                } else if hovered {
                    rounded_rect(pixmap, box_, btn_rad, p.row_hover, None);
                }
                let color = if state.more_open { p.accent_text } else { p.icon };
                icon::draw(pixmap, Icon::More, cx, cy, side, color);
                if more_has_badge(state) {
                    let dot_rad = ui.f(MORE_DOT_D_BASE * 0.5);
                    let dx = (box_.x + box_.w) as f32 - ui.f(4.2);
                    let dy = box_.y as f32 + ui.f(4.2);
                    let halo = if state.more_open { p.accent_soft } else { p.bg };
                    fill_circle(pixmap, dx, dy, dot_rad + ui.f(0.9), halo);
                    fill_circle(pixmap, dx, dy, dot_rad, p.accent);
                }
            }
            Button::Edit => {
                if hovered {
                    rounded_rect(pixmap, box_, btn_rad, p.row_hover, None);
                }
                icon::draw(pixmap, Icon::Edit, cx, cy, side, p.icon);
            }
            Button::SaveAs => {
                if hovered {
                    rounded_rect(pixmap, box_, btn_rad, p.row_hover, None);
                }
                icon::draw(pixmap, Icon::Save, cx, cy, side, p.icon);
            }
            Button::Ocr => {
                if hovered {
                    rounded_rect(pixmap, box_, btn_rad, p.row_hover, None);
                }
                icon::draw(pixmap, Icon::Ocr, cx, cy, side, p.icon);
            }
            Button::Pin => {
                if hovered {
                    rounded_rect(pixmap, box_, btn_rad, p.row_hover, None);
                }
                icon::draw(pixmap, Icon::Pin, cx, cy, side, p.icon);
            }
            Button::Done => {
                // 主操作 CTA：整条状态栏唯一的实心暖陶土按钮 + 纯白对勾
                let fill = if hovered { p.accent_text } else { p.accent };
                rounded_rect(pixmap, box_, btn_rad, fill, None);
                icon::draw(pixmap, Icon::Check, cx, cy, side, [255, 255, 255, 255]);
            }
            Button::Cancel => {
                // 克制幽灵关闭键：静息低存在感，悬停轻柔暖红提示
                if hovered {
                    rounded_rect(pixmap, box_, btn_rad, p.error_soft, None);
                }
                let color = if hovered { p.error } else { p.text_dim };
                icon::draw(pixmap, Icon::Cross, cx, cy, side, color);
            }
        }
    }

    // 左侧紧凑尺寸读数或瞬时提示文字
    let tx = text_origin_x(ui);
    let avail = ((bar.status_divider_x - ui.px(DIV_PAD_BASE)) as f32 - tx).max(0.0);
    draw_telemetry(pixmap, state.hint, tx, avail, h, ui, p);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Ui {
        Ui::from_dpi(96)
    }

    fn state_default() -> State<'static> {
        State {
            can_undo: true,
            auto_crop: true,
            auto_scroll: false,
            horizontal: false,
            adjusting: false,
            more_open: false,
            crop_top: 0,
            crop_bottom: 0,
            hint: "",
            hover: None,
        }
    }

    #[test]
    fn layout_hits_all_four_zones_and_misses_all_three_dividers() {
        let ui = base();
        let bar = layout(100, 840, 100, 600, 1080, ui);
        let cy = ui.px(BAR_H_BASE) / 2;

        // 全部 10 个控件中心都能精准命中，且从左到右按四分区严格递增
        let ordered = [
            Button::AutoScroll,
            Button::AdjustRegion,
            Button::Undo,
            Button::More,
            Button::Edit,
            Button::SaveAs,
            Button::Ocr,
            Button::Pin,
            Button::Done,
            Button::Cancel,
        ];
        let mut prev_right = bar.status_divider_x + 1;
        for b in ordered {
            let sb = bar.button_box(b).expect("应有按钮方框");
            let lx = sb.x - bar.rect.x;
            let ly = sb.y - bar.rect.y;
            assert!(
                lx >= prev_right,
                "{b:?} 左边界 {lx} 应不小于前一控件右边界 {prev_right}"
            );
            assert_eq!(bar.hit(lx + sb.w / 2, ly + sb.h / 2), Some(b), "应命中 {b:?}");
            prev_right = lx + sb.w;
        }
        // 三条分隔线处均无命中
        assert_eq!(bar.hit(bar.status_divider_x, cy), None);
        assert_eq!(bar.hit(bar.scroll_divider_x, cy), None);
        assert_eq!(bar.hit(bar.action_divider_x, cy), None);
        // 三条分隔线严格从左到右递增
        assert!(bar.status_divider_x < bar.scroll_divider_x);
        assert!(bar.scroll_divider_x < bar.action_divider_x);
        // 左侧状态读数区无命中
        assert_eq!(bar.hit(ui.px(PAD_BASE) + 6, cy), None);
    }

    /// 100% / 150% / 200% DPI 下全部控件不重叠、不越界、文字不截断，
    /// 静息与横向读数保持 `BAR_MIN_W_BASE <= 448.0`，长警告锁定右边界向左拓宽。
    #[test]
    fn layout_bounds_clean_across_dpi_scales() {
        const {
            assert!(BAR_MIN_W_BASE <= 448.0, "瘦身后最小基准宽必须 <= 448px");
            assert!(BAR_H_BASE == 40.0, "状态条高度基准值必须为 40px");
        }
        for dpi in [96u32, 144, 192] {
            let ui = Ui::from_dpi(dpi);
            let bar = layout(100, 400, 100, 600, 2160, ui);
            assert_eq!(bar.rect.w, ui.px(BAR_MIN_W_BASE));
            let mut boxes: Vec<(SelRect, Button)> = bar.hits.iter().map(|(r, b)| (btn_box(*r, *b, ui), *b)).collect();
            boxes.sort_by_key(|(r, _)| r.x);
            for (r, b) in &boxes {
                assert!(
                    r.x >= 0 && r.x + r.w <= bar.rect.w,
                    "DPI {dpi} 下 {b:?} 水平越界: {r:?}"
                );
                assert!(
                    r.y >= 0 && r.y + r.h <= bar.rect.h,
                    "DPI {dpi} 下 {b:?} 垂直越界: {r:?}"
                );
            }
            for pair in boxes.windows(2) {
                let (a, ba) = pair[0];
                let (b, bb) = pair[1];
                assert!(a.x + a.w <= b.x, "DPI {dpi} 下 {ba:?}({a:?}) 与 {bb:?}({b:?}) 重叠");
            }
            // 自动滚动 / 暂停唯一胶囊在两种文案下均有充足余量且宽度一致
            let pill_box = bar.button_box(Button::AutoScroll).expect("应有自动滚动胶囊");
            let pill_spec = dwrite::FontSpec::ui_medium(ui.f(PILL_FONT_BASE));
            for label in ["自动滚动", "暂停"] {
                let (tw, _) = dwrite::measure(label, &pill_spec);
                let content_w = ui.f(6.4) + ui.f(4.5) + tw;
                assert!(
                    content_w + ui.f(8.0) <= pill_box.w as f32,
                    "DPI {dpi} 下胶囊「{label}」内容宽 {content_w} 相对胶囊宽 {} 过挤",
                    pill_box.w
                );
            }
            // 紧凑静息（含横向与选区编辑）读数在基准宽下完整放下且不触发拓宽
            let avail = (bar.status_divider_x - ui.px(DIV_PAD_BASE)) as f32 - text_origin_x(ui);
            for compact in [
                "820 px",
                "1840 px",
                "30000 px",
                "横向 · 1840 px",
                "横向 · 2460 px",
                "640×480",
                "1920×1080",
                "调整选区",
            ] {
                let tw = measure_telemetry(compact, ui);
                assert!(
                    tw <= avail,
                    "DPI {dpi} 下静息读数「{compact}」宽 {tw} 应小于等于可用宽度 {avail}"
                );
                assert_eq!(
                    width_for_text(compact, ui),
                    ui.px(BAR_MIN_W_BASE),
                    "DPI {dpi} 下静息读数「{compact}」不应拓宽状态条"
                );
            }
            // 较长瞬时警告平滑向左拓宽：右侧全部按钮屏幕坐标不动，文字不截断
            let base_right = bar.rect.x + bar.rect.w;
            let base_done = bar.button_box(Button::Done).expect("应有完成键");
            for (alert, must_widen) in [
                ("未找到重叠，回滚至上一帧", true),
                ("纹理不足，回滚对齐上一帧", true),
                ("定位失败，请回滚至上一帧", true),
                ("裁剪 上24 下24 · 净高 102 px", true),
                ("自动滚动已暂停", false),
            ] {
                let wide = layout_for_text(100, 400, 100, 600, 2160, alert, ui);
                let width_ok = if must_widen {
                    wide.rect.w > bar.rect.w && wide.rect.w <= ui.px(BAR_MAX_W_BASE)
                } else {
                    wide.rect.w >= bar.rect.w && wide.rect.w <= ui.px(BAR_MAX_W_BASE)
                };
                assert!(
                    width_ok,
                    "DPI {dpi} 下提示「{alert}」宽度异常：base={}, wide={}",
                    bar.rect.w, wide.rect.w
                );
                assert_eq!(
                    wide.rect.x + wide.rect.w,
                    base_right,
                    "DPI {dpi} 下动态拓宽应锁定右边界避免按钮抖动"
                );
                let wide_done = wide.button_box(Button::Done).expect("拓宽后应有完成键");
                assert_eq!(wide_done.x, base_done.x, "DPI {dpi} 下拓宽后完成键屏幕 X 应完全锁定");
                let wide_avail = (wide.status_divider_x - ui.px(DIV_PAD_BASE)) as f32 - text_origin_x(ui);
                let tw = measure_telemetry(alert, ui);
                assert!(
                    tw <= wide_avail,
                    "DPI {dpi} 下拓宽后「{alert}」宽 {tw} 仍应小于等于可用宽 {wide_avail}"
                );
            }
        }
    }

    /// 进入选区编辑态时，「调整选区」按钮渲染应有高亮差异。
    #[test]
    fn render_adjust_region_active_changes_appearance() {
        let bar = layout(0, 840, 0, 400, 1080, base());
        let mut idle = Pixmap::new(bar.rect.w as u32, bar.rect.h as u32).unwrap();
        let mut active = Pixmap::new(bar.rect.w as u32, bar.rect.h as u32).unwrap();
        render(&mut idle, &bar, &state_default(), &crate::theme::LIGHT);
        render(
            &mut active,
            &bar,
            &State {
                adjusting: true,
                ..state_default()
            },
            &crate::theme::LIGHT,
        );
        assert_ne!(idle.data(), active.data(), "选区调整激活态应改变按钮外观");
    }

    /// 自动滚动切换为运行态（暖陶土「暂停」）时，外观显著改变且胶囊尺寸不跳动。
    #[test]
    fn render_auto_scroll_running_changes_appearance_without_width_jump() {
        let bar = layout_for_text(0, 840, 0, 400, 1080, "1840 px", base());
        let mut idle = Pixmap::new(bar.rect.w as u32, bar.rect.h as u32).unwrap();
        let mut running = Pixmap::new(bar.rect.w as u32, bar.rect.h as u32).unwrap();
        render(
            &mut idle,
            &bar,
            &State {
                hint: "1840 px",
                ..state_default()
            },
            &crate::theme::LIGHT,
        );
        render(
            &mut running,
            &bar,
            &State {
                auto_scroll: true,
                hint: "1840 px",
                ..state_default()
            },
            &crate::theme::LIGHT,
        );
        assert_ne!(idle.data(), running.data(), "自动滚动运行态应显著改变胶囊与状态点外观");
    }

    /// `More` 右上角 4.5px 陶土指示圆点在四种非默认模式下均正确点亮，默认态不点亮。
    #[test]
    fn render_more_indicator_dot_reflects_non_default_modes() {
        let base_state = state_default();
        assert!(!more_has_badge(&base_state), "默认模式不应点亮更多圆点");

        let bar = layout(0, 840, 0, 400, 1080, base());
        let mut clean = Pixmap::new(bar.rect.w as u32, bar.rect.h as u32).unwrap();
        render(&mut clean, &bar, &base_state, &crate::theme::LIGHT);

        let more_screen = bar.button_box(Button::More).expect("应有更多键");
        let more_local = SelRect {
            x: more_screen.x - bar.rect.x,
            y: more_screen.y - bar.rect.y,
            ..more_screen
        };

        let cases = [
            (
                "horizontal",
                State {
                    horizontal: true,
                    ..state_default()
                },
            ),
            (
                "auto_crop_off",
                State {
                    auto_crop: false,
                    ..state_default()
                },
            ),
            (
                "crop_top",
                State {
                    crop_top: 24,
                    ..state_default()
                },
            ),
            (
                "crop_bottom",
                State {
                    crop_bottom: 24,
                    ..state_default()
                },
            ),
        ];

        for (name, st) in cases {
            assert!(more_has_badge(&st), "{name} 应触发更多指示圆点");
            let mut marked = Pixmap::new(bar.rect.w as u32, bar.rect.h as u32).unwrap();
            render(&mut marked, &bar, &st, &crate::theme::LIGHT);
            let mut diff_in_top_right = 0usize;
            let mid_x = more_local.x + more_local.w / 2;
            let mid_y = more_local.y + more_local.h / 2;
            for y in more_local.y..mid_y {
                for x in mid_x..(more_local.x + more_local.w) {
                    let i = (y as usize * bar.rect.w as usize + x as usize) * 4;
                    if clean.data()[i..i + 4] != marked.data()[i..i + 4] {
                        diff_in_top_right += 1;
                    }
                }
            }
            assert!(
                diff_in_top_right >= 8,
                "{name} 应在 More 右上角绘出清晰陶土圆点，实际变化像素={diff_in_top_right}"
            );
        }
    }

    /// `Done` 主操作 CTA 必须渲染实心暖陶土底色与纯白对勾图标。
    #[test]
    fn render_done_is_solid_terracotta_primary_cta_with_white_check() {
        let bar = layout(0, 840, 0, 400, 1080, base());
        for palette in [&crate::theme::LIGHT, &crate::theme::DARK] {
            let mut px = Pixmap::new(bar.rect.w as u32, bar.rect.h as u32).unwrap();
            render(&mut px, &bar, &state_default(), palette);
            let sb = bar.button_box(Button::Done).expect("应有完成键");
            let bx = sb.x - bar.rect.x;
            let by = sb.y - bar.rect.y;
            let mut accent_pixels = 0usize;
            let mut pure_white = 0usize;
            let mut check_stroke_pixels = 0usize;
            for y in by..(by + sb.h) {
                for x in bx..(bx + sb.w) {
                    let p = px.pixel(x as u32, y as u32).unwrap();
                    if p.red() == palette.accent[0]
                        && p.green() == palette.accent[1]
                        && p.blue() == palette.accent[2]
                        && p.alpha() == 255
                    {
                        accent_pixels += 1;
                    }
                    if p.red() >= 245 && p.green() >= 245 && p.blue() >= 245 && p.alpha() == 255 {
                        pure_white += 1;
                    }
                    // 陶土底色蓝色通道仅 87，白色抗锯齿笔画像素蓝色通道显著抬升
                    if p.blue() >= 150 && p.alpha() == 255 {
                        check_stroke_pixels += 1;
                    }
                }
            }
            assert!(
                accent_pixels >= 200,
                "Done 按钮应有实心暖陶土底色，实际={accent_pixels}"
            );
            assert!(
                pure_white >= 8 && check_stroke_pixels >= 18,
                "Done 按钮应绘出高对比纯白对勾，实际 pure={pure_white} stroke={check_stroke_pixels}"
            );
        }
    }

    /// 窄视口与宽视口在静息读数下均保持紧凑基准宽度，不被视口撑成超宽长条。
    #[test]
    fn resting_bar_stays_compact_regardless_of_viewport_width() {
        let ui = base();
        let narrow = layout_for_text(100, 320, 100, 600, 1080, "820 px", ui);
        let wide = layout_for_text(100, 1600, 100, 600, 1080, "横向 · 1840 px", ui);
        assert_eq!(narrow.rect.w, ui.px(BAR_MIN_W_BASE));
        assert_eq!(wide.rect.w, ui.px(BAR_MIN_W_BASE));
    }

    #[test]
    fn bar_falls_back_above_when_no_room_below() {
        let bar = layout(100, 800, 900, 160, 1080, base());
        assert!(bar.rect.y + bar.rect.h <= 900, "视口下方无空间时应放上方");
    }

    #[test]
    fn render_produces_opaque_panel() {
        let bar = layout(0, 640, 0, 400, 1080, base());
        let mut px = Pixmap::new(bar.rect.w as u32, bar.rect.h as u32).unwrap();
        render(&mut px, &bar, &state_default(), &crate::theme::LIGHT);
        let idx = ((bar.rect.h / 2) as u32 * px.width() + (px.width() / 2)) as usize * 4;
        assert!(px.data()[idx + 3] > 0, "状态条中心应有不透明像素");
    }

    /// 悬停隔离校验：每个按钮悬停时只改变自身可视方框内的像素。
    #[test]
    fn render_hover_highlights_only_target_button() {
        let bar = layout(0, 640, 0, 400, 1080, base());
        let draw_with = |hover: Option<Button>| {
            let mut px = Pixmap::new(bar.rect.w as u32, bar.rect.h as u32).unwrap();
            let state = State {
                hover,
                ..state_default()
            };
            render(&mut px, &bar, &state, &crate::theme::LIGHT);
            px
        };
        for target in Button::ALL {
            let plain = draw_with(None);
            let hovered = draw_with(Some(target));
            let (w, h) = (plain.width() as i32, plain.height() as i32);
            let (mut x0, mut y0, mut x1, mut y1) = (w, h, -1, -1);
            for y in 0..h {
                for x in 0..w {
                    let i = (y as usize * w as usize + x as usize) * 4;
                    if plain.data()[i..i + 4] != hovered.data()[i..i + 4] {
                        x0 = x0.min(x);
                        y0 = y0.min(y);
                        x1 = x1.max(x + 1);
                        y1 = y1.max(y + 1);
                    }
                }
            }
            assert!(x1 > 0, "{target:?} 悬停应改变像素");
            let screen_box = bar.button_box(target).expect("应有目标按钮");
            let box_ = SelRect {
                x: screen_box.x - bar.rect.x,
                y: screen_box.y - bar.rect.y,
                ..screen_box
            };
            assert!(
                x0 >= box_.x && y0 >= box_.y && x1 <= box_.x + box_.w && y1 <= box_.y + box_.h,
                "{target:?} 悬停变化应限定在方框 {box_:?} 内，实际 ({x0},{y0})-({x1},{y1})"
            );
        }
    }

    /// 气泡文案：全部 10 个按钮都有「名称 · 快捷键」（与普通截图工具栏同格式）。
    #[test]
    fn every_button_has_tip_text() {
        assert_eq!(Button::ALL.len(), 10);
        for b in Button::ALL {
            let t = b.tip_text();
            assert!(t.contains(" · "), "{b:?} 的提示应带快捷键：{t}");
            assert!(!t.contains('\u{2014}'), "{b:?} 的提示禁用破折号：{t}");
        }
        assert_eq!(Button::AutoScroll.tip_text(), "开始或暂停自动滚动 · G");
        assert_eq!(
            Button::AdjustRegion.tip_text(),
            "调整选区（按住拖动平移 / 单击调大小） · M"
        );
        assert_eq!(Button::Undo.tip_text(), "撤销 · Ctrl+Z");
        assert_eq!(Button::More.tip_text(), "更多选项（方向 / 裁剪） · A / H / K / J");
        assert_eq!(Button::Edit.tip_text(), "标注编辑（1:1 滚动长图标注） · E");
        assert_eq!(Button::SaveAs.tip_text(), "另存为（Ctrl+Shift+S 快速保存） · Ctrl+S");
        assert_eq!(Button::Ocr.tip_text(), "识别文字 · Shift+C");
        assert_eq!(Button::Pin.tip_text(), "贴到屏幕 · Ctrl+T");
        assert_eq!(Button::Done.tip_text(), "完成（复制并保存） · Enter");
        assert_eq!(Button::Cancel.tip_text(), "取消 · Esc");
    }

    /// 高 DPI 下状态条整体放大，按钮命中区同步。
    #[test]
    fn bar_scales_with_dpi() {
        let base_bar = layout(100, 1600, 100, 600, 1080, base());
        let hidpi = layout(200, 3200, 200, 1200, 2160, Ui::from_dpi(192));
        assert_eq!(hidpi.rect.h, base_bar.rect.h * 2, "状态条高度应翻倍");
        assert_eq!(hidpi.rect.w, base_bar.rect.w * 2, "状态条宽度应翻倍");
        // 最右侧按钮中心仍可命中
        let x = hidpi.rect.w - hidpi.ui.px(PAD_BASE) - hidpi.ui.px(BTN_BASE) / 2;
        assert_eq!(hidpi.hit(x, hidpi.rect.h / 2), Some(Button::Cancel));
    }

    /// 人工视觉 QA 展示图：`cargo test bar_visual_dump -- --ignored --nocapture`
    /// 输出浅色与深色四态合集图至 `%TEMP%\loupe-visual-qa\longshot_bar_{light,dark}.png`。
    #[test]
    #[ignore]
    fn bar_visual_dump() {
        let out_dir = std::env::var_os("LOUPE_BAR_DUMP_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("loupe-visual-qa"));
        std::fs::create_dir_all(&out_dir).expect("创建视觉 QA 输出目录");

        let ui = base();
        let rows: [(&str, State<'static>); 4] = [
            (
                "1. 静息纵向（悬停完成主操作 CTA）",
                State {
                    hint: "1840 px",
                    hover: Some(Button::Done),
                    ..state_default()
                },
            ),
            (
                "2. 自动滚动运行中 + 横向模式（暂停胶囊激活 · 更多圆点点亮）",
                State {
                    auto_scroll: true,
                    horizontal: true,
                    hint: "横向 · 2460 px",
                    ..state_default()
                },
            ),
            (
                "3. 选区调整模式（调整选区高亮）",
                State {
                    adjusting: true,
                    hint: "640×480",
                    ..state_default()
                },
            ),
            (
                "4. 瞬时警告向左展开（右侧按钮坐标完全锁定）",
                State {
                    hint: "未找到重叠，回滚至上一帧",
                    ..state_default()
                },
            ),
        ];

        let bars: Vec<Bar> = rows
            .iter()
            .map(|(_, st)| layout_for_text(0, 840, 0, 400, 1080, st.hint, ui))
            .collect();
        let max_bar_w = bars.iter().map(|b| b.rect.w).max().unwrap_or(420);
        let sheet_pad_x = 28i32;
        let sheet_pad_top = 24i32;
        let header_h = 28i32;
        let row_label_h = 22i32;
        let row_gap = 24i32;
        let bar_h = ui.px(BAR_H_BASE);
        let sheet_w = (max_bar_w + sheet_pad_x * 2).max(580);
        let sheet_h = sheet_pad_top + header_h + 4 * (row_label_h + bar_h) + 3 * row_gap + 28;
        let right_anchor = sheet_w - sheet_pad_x;

        let title_spec = dwrite::FontSpec::ui_medium(14.0);
        let label_spec = dwrite::FontSpec::ui(11.5);
        let dim_spec = dwrite::FontSpec::mono(11.0);

        for (theme_name, palette, backdrop) in [
            (
                "light",
                &crate::theme::LIGHT,
                tiny_skia::Color::from_rgba8(236, 233, 225, 255),
            ),
            (
                "dark",
                &crate::theme::DARK,
                tiny_skia::Color::from_rgba8(22, 22, 20, 255),
            ),
        ] {
            let mut sheet = Pixmap::new(sheet_w as u32, sheet_h as u32).expect("创建画布");
            sheet.fill(backdrop);

            let title = format!("Loupe v0.20.3 Longshot Floating Toolbar ({theme_name})");
            dwrite::draw(
                &mut sheet,
                Point::new(sheet_pad_x as f32, sheet_pad_top as f32 - 2.0),
                &title,
                &title_spec,
                palette.text,
                Transform::identity(),
            );

            let dark = theme_name == "dark";
            let mut y = sheet_pad_top + header_h;
            for ((caption, st), bar) in rows.iter().zip(bars.iter()) {
                let bx = right_anchor - bar.rect.w;
                let size_tag = format!("{}×{}px", bar.rect.w, bar.rect.h);
                let (sw, _) = dwrite::measure(&size_tag, &dim_spec);
                dwrite::draw(
                    &mut sheet,
                    Point::new(sheet_pad_x as f32, y as f32),
                    caption,
                    &label_spec,
                    palette.text_dim,
                    Transform::identity(),
                );
                dwrite::draw(
                    &mut sheet,
                    Point::new(right_anchor as f32 - sw, y as f32 + 0.5),
                    &size_tag,
                    &dim_spec,
                    palette.text_dim,
                    Transform::identity(),
                );

                let by = y + row_label_h;
                crate::theme::chrome::draw_card_shadow(
                    &mut sheet,
                    SelRect {
                        x: bx,
                        y: by,
                        w: bar.rect.w,
                        h: bar.rect.h,
                    },
                    ui.f(RADIUS_BASE),
                    ui.scale(),
                    dark,
                    crate::theme::chrome::ShadowStyle::Elevated,
                );

                let mut bar_px = Pixmap::new(bar.rect.w as u32, bar.rect.h as u32).expect("创建条画布");
                render(&mut bar_px, bar, st, palette);
                sheet.draw_pixmap(
                    bx,
                    by,
                    bar_px.as_ref(),
                    &tiny_skia::PixmapPaint::default(),
                    Transform::identity(),
                    None,
                );

                y = by + bar_h + row_gap;
            }

            let path = out_dir.join(format!("longshot_bar_{theme_name}.png"));
            std::fs::write(&path, sheet.encode_png().expect("png")).expect("写入视觉 QA 展示图");
            eprintln!("已输出 {path:?} ({sheet_w}x{sheet_h})");
        }
    }
}
