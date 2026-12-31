// SPDX-License-Identifier: GPL-3.0-only
//! 工具栏布局计算：
//! 第一行采用 PixPin 紧凑 4 组与折叠分组按钮排布；第二行独立浮动胶囊以向上尖角 `▲` 指向当前激活工具。
//! 全部元素都被隐藏时返回 `None`（工具栏整体不绘制）。

use super::{
    Action, BLUR_SIZE_W_BASE, BLUR_SLIDER_W_BASE, BTN_BASE, CLUSTER_GAP_BASE, FONT_BTN_W_BASE, GAP_BASE, GRIP_BASE,
    H_BASE, H2_BASE, NUM_FMT_W_BASE, NUM_STEP_W_BASE, NUM_STYLE_W_BASE, PAD_BASE, ROW_GAP_BASE, SEP_BASE,
    SIZE_PILL_W_BASE, SIZE_W_BASE, SPLIT_CHEVRON_W_BASE, SW_BASE, SecondRow, ToolGroup, Toolbar,
};
use crate::editor::{ArrowStyle, BlurMode, GRADIENT_SWATCH, LineShape, Tool, palette::PRESET_COLORS};
use crate::overlay::geometry::{SelRect, info_offset, info_text_below, info_text_h};
use crate::overlay::ui::Ui;
use crate::settings::{ToolbarConfig, ToolbarGroup, ToolbarSlot};

/// 形状分组子工具集（可见 >= 2 项时合并为 `ToolGroup::Shapes` 折叠按钮）。
pub(crate) const SHAPE_TOOLS: [Tool; 3] = [Tool::Rect, Tool::Ellipse, Tool::Glow];
/// 画笔分组子工具集（手绘 / 荧光笔）。
pub(crate) const PEN_TOOLS: [Tool; 2] = [Tool::Freehand, Tool::Highlight];
/// 箭头与直线分组子工具集（箭头 / 直线 / 放大镜）。
pub(crate) const ARROW_LINE_TOOLS: [Tool; 3] = [Tool::Arrow, Tool::Line, Tool::Loupe];

/// 某个工具所属的第一行折叠分组（`Tool::Number` 为独立按钮，返回 `None`）。
pub fn group_for_tool(tool: Tool) -> Option<ToolGroup> {
    match tool {
        Tool::Rect | Tool::Ellipse | Tool::Glow => Some(ToolGroup::Shapes),
        Tool::Freehand | Tool::Highlight => Some(ToolGroup::Pen),
        Tool::Arrow | Tool::Line | Tool::Loupe => Some(ToolGroup::ArrowLine),
        Tool::Text => Some(ToolGroup::Text),
        Tool::Blur => Some(ToolGroup::Blur),
        Tool::Number => None,
    }
}

struct Row {
    x: i32,
    gap: i32,
    last_gap: i32,
    sep: i32,
    hits: Vec<(SelRect, Action)>,
    dividers: Vec<i32>,
}

impl Row {
    fn new(ui: Ui) -> Self {
        let gap = ui.px(GAP_BASE);
        Self {
            x: ui.px(PAD_BASE),
            gap,
            last_gap: gap,
            sep: ui.px(SEP_BASE),
            hits: Vec::new(),
            dividers: Vec::new(),
        }
    }

    fn push(&mut self, w: i32, h: i32, row_h: i32, action: Action) {
        self.push_with_gap(w, h, row_h, self.gap, action);
    }

    fn push_with_gap(&mut self, w: i32, h: i32, row_h: i32, gap: i32, action: Action) {
        let x = self.x;
        self.x += w + gap;
        self.last_gap = gap;
        self.hits.push((
            SelRect {
                x,
                y: (row_h - h) / 2,
                w,
                h,
            },
            action,
        ));
    }

    fn sep(&mut self) {
        if !self.hits.is_empty() {
            self.x += self.sep - self.last_gap;
            self.last_gap = self.gap;
            self.dividers.push(self.x);
        }
    }

    fn finish(self, ui: Ui) -> (Vec<(SelRect, Action)>, Vec<i32>, i32) {
        let w = if self.hits.is_empty() {
            0
        } else {
            self.x - self.last_gap + ui.px(PAD_BASE)
        };
        (self.hits, self.dividers, w)
    }
}

/// 布局条件：元素显隐来自设置，再与上下文第二行及贴图编辑模式叠加。
pub struct Shown<'a> {
    pub vis: &'a ToolbarConfig,
    pub stroke_row: bool,
    pub number_row: bool,
    pub shape_row: bool,
    pub arrow_row: bool,
    pub glow_row: bool,
    pub text_row: bool,
    pub blur_row: bool,
    pub blur_mode: BlurMode,
    pub show_output: bool,
    pub show_move: bool,
    /// 长截图独立标注模式：开放复制 / 保存 / 贴图 / 关闭与更多导出项，隐藏长截图 / 录屏 / 识字。
    pub standalone_edit: bool,
    pub anchor_tool: Option<Tool>,
}

impl Shown<'_> {
    fn draws(&self, slot: ToolbarSlot) -> bool {
        if slot == ToolbarSlot::Move {
            return self.show_move && self.vis.visible(slot);
        }
        if !self.vis.visible(slot) {
            return false;
        }
        if slot.group() != ToolbarGroup::Output {
            return true;
        }
        if self.show_output {
            return true;
        }
        self.standalone_edit
            && matches!(
                slot,
                ToolbarSlot::Pin | ToolbarSlot::Save | ToolbarSlot::Close | ToolbarSlot::Copy
            )
    }

    fn visible_in(&self, tools: &[Tool]) -> Vec<Tool> {
        tools
            .iter()
            .copied()
            .filter(|&t| self.draws(ToolbarSlot::Tool(t)))
            .collect()
    }
}

/// 第一行元素条目：单格按钮或附着下拉三角的 `39px` 组合按钮。
#[derive(Clone, Copy)]
enum FirstItem {
    Single(Action),
    Split(ToolGroup),
    SplitAction(Action, Action),
}

fn push_group_slot(out: &mut Vec<FirstItem>, shown: &Shown, group: ToolGroup, tools: &[Tool]) {
    let visible = shown.visible_in(tools);
    match visible.as_slice() {
        [] => {}
        [only] => out.push(FirstItem::Single(Action::Tool(*only))),
        _ => out.push(FirstItem::Split(group)),
    }
}

/// 第一行分岛布局结果。
struct FirstRowLayout {
    hits: Vec<(SelRect, Action)>,
    dividers: Vec<i32>,
    clusters: Vec<SelRect>,
    width: i32,
}

/// 排布第一行三大悬浮液态玻璃岛（1: 创作工具 + 历史；2: 长截图 / 录屏 / 识字；3: 贴图 / 保存 / 取消 / 主复制 / 更多）。
/// 岛间留出 `8px` 透景空气缝隙，彻底告别冗长拥挤的一整条旧式工具栏。
fn layout_first_row(shown: &Shown, ui: Ui) -> FirstRowLayout {
    let (row_h, btn, chev_w) = (ui.px(H_BASE), ui.px(BTN_BASE), ui.px(SPLIT_CHEVRON_W_BASE));
    let (pad, cluster_gap) = (ui.px(PAD_BASE), ui.px(CLUSTER_GAP_BASE));
    let mut r = Row::new(ui);
    r.x += ui.px(GRIP_BASE);

    // 组 1: 标注工具（最多 7 个紧凑槽位）
    let mut c1 = Vec::with_capacity(7);
    push_group_slot(&mut c1, shown, ToolGroup::Shapes, &SHAPE_TOOLS);
    push_group_slot(&mut c1, shown, ToolGroup::Pen, &PEN_TOOLS);
    push_group_slot(&mut c1, shown, ToolGroup::ArrowLine, &ARROW_LINE_TOOLS);
    if shown.draws(ToolbarSlot::Tool(Tool::Text)) {
        c1.push(FirstItem::Split(ToolGroup::Text));
    }
    if shown.draws(ToolbarSlot::Tool(Tool::Number)) {
        c1.push(FirstItem::Single(Action::Tool(Tool::Number)));
    }
    if shown.draws(ToolbarSlot::Tool(Tool::Blur)) {
        c1.push(FirstItem::Split(ToolGroup::Blur));
    }
    if shown.vis.visible_count(ToolbarGroup::Tools) > 0 {
        c1.push(FirstItem::Single(Action::Eraser));
    }

    // 组 2: 历史（与标注工具共处第 1 岛，内部用 1px 细发丝线轻隔）
    let mut c2 = Vec::with_capacity(2);
    if shown.draws(ToolbarSlot::Undo) {
        c2.push(FirstItem::Single(Action::Undo));
    }
    if shown.draws(ToolbarSlot::Redo) {
        c2.push(FirstItem::Single(Action::Redo));
    }

    // 组 3: 采集 / 识别输出（第 2 独立玻璃岛）
    let mut c3 = Vec::with_capacity(3);
    if shown.draws(ToolbarSlot::Longshot) {
        c3.push(FirstItem::Single(Action::Longshot));
    }
    if shown.draws(ToolbarSlot::Record) {
        c3.push(FirstItem::Single(Action::Record));
    }
    if shown.draws(ToolbarSlot::Ocr) {
        c3.push(FirstItem::SplitAction(Action::Ocr, Action::OcrMenu));
    }

    // 组 4: 完成与更多溢出菜单（第 3 独立玻璃岛）
    let mut c4 = Vec::with_capacity(5);
    for (slot, act) in [
        (ToolbarSlot::Pin, Action::Pin),
        (ToolbarSlot::Save, Action::Save),
        (ToolbarSlot::Close, Action::Close),
        (ToolbarSlot::Copy, Action::Copy),
    ] {
        if shown.draws(slot) {
            c4.push(FirstItem::Single(act));
        }
    }
    let show_more = (shown.show_output || shown.standalone_edit)
        && (shown.vis.visible_count(ToolbarGroup::Output) > 0 || shown.vis.visible(ToolbarSlot::QuickSave));
    if show_more {
        c4.push(FirstItem::Single(Action::MoreMenu));
    }

    let push_item = |r: &mut Row, item: FirstItem| match item {
        FirstItem::Single(action) => r.push(btn, btn, row_h, action),
        FirstItem::Split(group) => {
            r.push_with_gap(btn, btn, row_h, 0, Action::ToolGroup(group));
            r.push(chev_w, btn, row_h, Action::ToolGroupMenu(group));
        }
        FirstItem::SplitAction(main, menu) => {
            r.push_with_gap(btn, btn, row_h, 0, main);
            r.push(chev_w, btn, row_h, menu);
        }
    };

    let mut clusters: Vec<SelRect> = Vec::with_capacity(3);
    let islands: [Vec<Vec<FirstItem>>; 3] = [vec![c1, c2], vec![c3], vec![c4]];
    for sub_groups in islands {
        let non_empty: Vec<Vec<FirstItem>> = sub_groups.into_iter().filter(|g| !g.is_empty()).collect();
        if non_empty.is_empty() {
            continue;
        }
        let island_start = if clusters.is_empty() {
            0
        } else {
            let prev_end = r.x - r.last_gap + pad;
            let next_start = prev_end + cluster_gap;
            r.x = next_start + pad;
            r.last_gap = r.gap;
            next_start
        };
        for (idx, grp) in non_empty.into_iter().enumerate() {
            if idx > 0 {
                r.sep();
            }
            for item in grp {
                push_item(&mut r, item);
            }
        }
        let island_end = r.x - r.last_gap + pad;
        clusters.push(SelRect {
            x: island_start,
            y: 0,
            w: (island_end - island_start).max(1),
            h: row_h,
        });
    }

    let (hits, dividers, width) = r.finish(ui);
    FirstRowLayout {
        hits,
        dividers,
        clusters,
        width,
    }
}

/// 排布第二行颜色区（6 枚统一圆形快捷色点 + 细分隔线 + 1 枚自定义圆形取色点 + 可选 1 枚圆形渐变点）。
fn push_colors(r: &mut Row, vis: &ToolbarConfig, include_gradient: bool, h2: i32, sw: i32) {
    if vis.visible_count(ToolbarGroup::Colors) == 0 {
        return;
    }
    r.sep();
    for i in 0..PRESET_COLORS.len() {
        r.push(sw, sw, h2, Action::PresetColor(i));
    }
    let show_custom = vis.visible(ToolbarSlot::Color(0));
    let show_grad = include_gradient && vis.visible(ToolbarSlot::Color(GRADIENT_SWATCH));
    if show_custom || show_grad {
        r.sep();
        if show_custom {
            r.push(sw, sw, h2, Action::Color(0));
        }
        if show_grad {
            r.push(sw, sw, h2, Action::Color(GRADIENT_SWATCH));
        }
    }
}

/// 构建上下文第二行元素与分隔线（相对坐标），返回 `(hits, dividers, width)`。
fn layout_second_row(
    kind: SecondRow,
    shape_switcher: bool,
    arrow_switcher: bool,
    line_switcher: bool,
    blur_mode: BlurMode,
    vis: &ToolbarConfig,
    ui: Ui,
) -> (Vec<(SelRect, Action)>, Vec<i32>, i32) {
    if kind == SecondRow::None {
        return (Vec::new(), Vec::new(), 0);
    }
    let (h2, btn, sw) = (ui.px(H2_BASE), ui.px(BTN_BASE), ui.px(SW_BASE));
    let mut r = Row::new(ui);
    match kind {
        SecondRow::Stroke => {
            if shape_switcher {
                for t in SHAPE_TOOLS {
                    if vis.visible(ToolbarSlot::Tool(t)) {
                        r.push(btn, btn, h2, Action::Tool(t));
                    }
                }
                r.sep();
            } else if arrow_switcher {
                for style in ArrowStyle::ALL {
                    r.push(btn, btn, h2, Action::ArrowStyle(style));
                }
                r.sep();
            } else if line_switcher {
                for shape in LineShape::ALL {
                    r.push(btn, btn, h2, Action::LineShape(shape));
                }
                r.sep();
            }
            r.push(ui.px(SIZE_PILL_W_BASE), btn, h2, Action::SizePill);
            let show_fill = !arrow_switcher && !line_switcher && vis.visible(ToolbarSlot::Fill);
            let show_line = vis.visible(ToolbarSlot::Line);
            if show_fill || show_line {
                r.sep();
                if show_fill {
                    r.push(btn, btn, h2, Action::ToggleFill);
                }
                if show_line {
                    r.push(btn * 2, btn, h2, Action::LineMenu);
                }
            }
            push_colors(&mut r, vis, true, h2, sw);
        }
        SecondRow::Number => {
            r.push(ui.px(NUM_STYLE_W_BASE), btn, h2, Action::NumberStyleMenu);
            r.push(ui.px(NUM_STEP_W_BASE), btn, h2, Action::NumberDec);
            r.push(ui.px(NUM_STEP_W_BASE), btn, h2, Action::NumberInc);
            r.sep();
            r.push(ui.px(NUM_FMT_W_BASE), btn, h2, Action::NumberFormatMenu);
            r.sep();
            r.push(ui.px(SIZE_PILL_W_BASE), btn, h2, Action::SizePill);
            push_colors(&mut r, vis, true, h2, sw);
        }
        SecondRow::Glow => {
            if shape_switcher {
                for t in SHAPE_TOOLS {
                    if vis.visible(ToolbarSlot::Tool(t)) {
                        r.push(btn, btn, h2, Action::Tool(t));
                    }
                }
                r.sep();
            }
            r.push(btn, btn, h2, Action::GlowDimLess);
            r.push(ui.px(44.0), btn, h2, Action::GlowOpacity);
            r.push(btn, btn, h2, Action::GlowDimMore);
        }
        SecondRow::Text => {
            r.push(ui.px(FONT_BTN_W_BASE), btn, h2, Action::FontPick);
            r.sep();
            r.push(btn, btn, h2, Action::ToggleBold);
            r.push(btn, btn, h2, Action::ToggleItalic);
            r.sep();
            r.push(btn, btn, h2, Action::FontSmaller);
            r.push(ui.px(SIZE_W_BASE), btn, h2, Action::FontSize);
            r.push(btn, btn, h2, Action::FontLarger);
            r.sep();
            r.push(btn, btn, h2, Action::ToggleTextCard);
            r.push(btn, btn, h2, Action::ToggleTextOutline);
            r.push(btn, btn, h2, Action::ToggleWatermark);
            push_colors(&mut r, vis, false, h2, sw);
        }
        SecondRow::Blur => {
            r.push(btn, btn, h2, Action::BlurMosaic);
            r.push(btn, btn, h2, Action::BlurDiamond);
            r.push(btn, btn, h2, Action::BlurHexagon);
            r.push(btn, btn, h2, Action::BlurFrosted);
            r.push(btn, btn, h2, Action::BlurGaussian);
            r.push(btn, btn, h2, Action::BlurSolid);
            r.push(btn, btn, h2, Action::BlurInpaint);
            r.sep();
            r.push(btn, btn, h2, Action::BlurRect);
            r.push(btn, btn, h2, Action::BlurBrush);
            r.sep();
            if blur_mode == BlurMode::Solid {
                r.push(btn, btn, h2, Action::BlurSolidAutoBg);
                let dot_gap = ui.px(1.0);
                for i in 0..PRESET_COLORS.len() {
                    r.push_with_gap(sw, sw, h2, dot_gap, Action::PresetColor(i));
                }
            } else {
                r.push(ui.px(BLUR_SLIDER_W_BASE), btn, h2, Action::BlurSlider);
                r.push(ui.px(BLUR_SIZE_W_BASE), btn, h2, Action::BlurSize);
            }
            r.sep();
            r.push(btn, btn, h2, Action::AutoMosaicPrivacy);
            r.push(btn, btn, h2, Action::AutoMosaicAvatar);
            r.push(btn, btn, h2, Action::AutoMosaicAll);
        }
        SecondRow::None => {}
    }
    r.finish(ui)
}

/// 在第一行命中列表中定位工具对应的锚点中心 x（折叠分组取整个 `39px` 组合按钮中心）。
fn first_row_anchor_x(hits1: &[(SelRect, Action)], tool: Tool) -> Option<i32> {
    if let Some(group) = group_for_tool(tool)
        && let Some((main_r, _)) = hits1.iter().find(|(_, a)| *a == Action::ToolGroup(group))
    {
        let right = hits1
            .iter()
            .find(|(_, a)| *a == Action::ToolGroupMenu(group))
            .map_or(main_r.x + main_r.w, |(c, _)| c.x + c.w);
        return Some((main_r.x + right) / 2);
    }
    hits1
        .iter()
        .find(|(_, a)| *a == Action::Tool(tool))
        .map(|(r, _)| r.x + r.w / 2)
}

/// 计算工具栏布局：优先放在选区下方，空间不足则放上方。全部隐藏时返回 `None`（R4）。
pub fn layout_ex(sel: SelRect, screen_w: i32, screen_h: i32, shown: &Shown, ui: Ui) -> Option<Toolbar> {
    if ToolbarGroup::ALL.iter().all(|g| shown.vis.visible_count(*g) == 0) {
        return None;
    }
    let (row_h, h2) = (ui.px(H_BASE), ui.px(H2_BASE));
    let (gap, row_gap, margin) = (ui.px(GAP_BASE), ui.px(ROW_GAP_BASE), ui.px(4.0));
    let grouped_shapes = shown.visible_in(&SHAPE_TOOLS).len() >= 2;
    let FirstRowLayout {
        hits: hits1,
        dividers: dividers1,
        clusters: clusters1,
        width: w1,
    } = layout_first_row(shown, ui);
    let row1_empty = hits1.is_empty();

    let second_kind = if shown.text_row && shown.draws(ToolbarSlot::TextRow) {
        SecondRow::Text
    } else if shown.blur_row {
        SecondRow::Blur
    } else if shown.glow_row {
        SecondRow::Glow
    } else if shown.number_row {
        SecondRow::Number
    } else if shown.stroke_row {
        SecondRow::Stroke
    } else {
        SecondRow::None
    };
    let shape_switcher =
        matches!(second_kind, SecondRow::Stroke | SecondRow::Glow) && shown.shape_row && grouped_shapes;
    let arrow_switcher = second_kind == SecondRow::Stroke && shown.arrow_row;
    let line_switcher =
        second_kind == SecondRow::Stroke && !shape_switcher && !arrow_switcher && shown.anchor_tool == Some(Tool::Line);
    let (hits2, dividers2, w2) = layout_second_row(
        second_kind,
        shape_switcher,
        arrow_switcher,
        line_switcher,
        shown.blur_mode,
        shown.vis,
        ui,
    );
    let has_second = !hits2.is_empty();

    let total_h = match (row1_empty, has_second) {
        (true, false) => return None,
        (false, false) => row_h,
        (true, true) => h2,
        (false, true) => row_h + row_gap + h2,
    };
    let dy2 = total_h - h2;
    let w = w1.max(w2);
    let x = sel.x.clamp(margin, (screen_w - w - margin).max(margin));
    let offset = info_offset(ui);
    let text_below = shown.show_output && info_text_below(sel, screen_h, total_h, ui);
    let below = sel.y + sel.h + offset + if text_below { info_text_h(ui) } else { 0 };
    let y = if below + total_h + margin <= screen_h {
        below
    } else if shown.show_output && !text_below {
        (sel.y - info_text_h(ui) - offset * 2 - total_h).max(ui.px(2.0))
    } else {
        (sel.y - offset - total_h).max(ui.px(2.0))
    };

    let anchor_rel_x = shown.anchor_tool.and_then(|t| first_row_anchor_x(&hits1, t));
    let dx2 = match anchor_rel_x {
        Some(ax) if has_second && w2 < w1 && ax + ui.px(18.0) > w2 => (ax - w2 / 2).clamp(0, (w1 - w2).max(0)),
        _ => 0,
    };

    let shift = |r: SelRect, dx: i32, dy: i32| SelRect {
        x: r.x + x + dx,
        y: r.y + y + dy,
        w: r.w,
        h: r.h,
    };
    Some(Toolbar {
        rect: SelRect { x, y, w, h: total_h },
        first: SelRect {
            x,
            y,
            w: w1,
            h: if row1_empty { 0 } else { row_h },
        },
        first_clusters: clusters1.into_iter().map(|c| shift(c, 0, 0)).collect(),
        second: has_second.then(|| SelRect {
            x: x + dx2,
            y: y + dy2,
            w: w2,
            h: h2,
        }),
        second_kind: if has_second { second_kind } else { SecondRow::None },
        shape_row: shape_switcher,
        arrow_row: arrow_switcher,
        line_row: line_switcher,
        blur_mode: shown.blur_mode,
        active_anchor_x: has_second.then_some(anchor_rel_x).flatten().map(|ax| ax + x),
        anchor_tool: if has_second { shown.anchor_tool } else { None },
        ui,
        gap,
        hits: hits1
            .into_iter()
            .map(|(r, a)| (shift(r, 0, 0), a))
            .chain(hits2.into_iter().map(|(r, a)| (shift(r, dx2, dy2), a)))
            .collect(),
        dividers: dividers1.into_iter().map(|dx| dx + x).collect(),
        dividers2: dividers2.into_iter().map(|dx| dx + x + dx2).collect(),
        grip: (!row1_empty).then(|| SelRect {
            x,
            y,
            w: ui.px(PAD_BASE) + ui.px(GRIP_BASE),
            h: row_h,
        }),
    })
}
