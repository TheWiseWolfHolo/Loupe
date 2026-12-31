// SPDX-License-Identifier: GPL-3.0-only
//! 覆盖层工具栏：类型、命中测试与绘制入口；布局见 `layout`，绘制见 `draw`。
//! 第一行采用 PixPin 紧凑分组（形状 / 画笔 / 箭头直线 / 文本 / 序号 / 模糊 + 橡皮擦、历史、输出、完成与更多），
//! 第二行以向上尖角 `▲` 指向激活工具，按上下文浮现描边、序号、聚光灯、文本或模糊参数。
//! 所有尺寸以 1080p / 100% DPI 为基准，经 `Ui` 缩放。

pub(crate) mod badgemenu;
pub(crate) mod colorpanel;
mod draw;
pub(crate) mod fontlist;
mod label;
mod layout;
mod line;
pub(crate) mod linemenu;
pub(crate) mod menu;
pub(crate) mod moremenu;
pub(crate) mod numpop;
pub(crate) mod ocrmenu;
pub(crate) mod sizepop;
pub(crate) mod tip;
pub(crate) mod toolmenu;

use std::sync::Arc;

use tiny_skia::Pixmap;

use crate::editor::{
    ArrowStyle, BadgeStyle, BlurMode, Gradient, LineShape, LineStyle, SOLID_COUNT, SerialFormat, Tool,
};
use crate::overlay::geometry::SelRect;
use crate::overlay::ui::Ui;
use crate::theme::Palette;

#[allow(unused_imports)]
pub(crate) use layout::group_for_tool;
pub use toolmenu::ToolGroup;

/// 第一行高度（工具 / 撤销重做 / 输出 / 文件与更多动作）。
const H_BASE: f32 = 38.0;
/// 第二行高度（上下文样式条：描边 / 序号 / 聚光灯 / 文本 / 模糊）。
const H2_BASE: f32 = 34.0;
/// 两行浮动胶囊之间的间距（容纳 5px 向上尖角与 2px 呼吸缝）。
const ROW_GAP_BASE: f32 = 7.0;
/// 字体族按钮宽度（超出时截断加省略号）。
pub(super) const FONT_BTN_W_BASE: f32 = 110.0;
/// 字号显示格宽度。
const SIZE_W_BASE: f32 = 34.0;
/// 连续粗细 / 大小 / 倍率胶囊宽度。
const SIZE_PILL_W_BASE: f32 = 54.0;
/// 序号第二行样式预览按钮宽度。
const NUM_STYLE_W_BASE: f32 = 30.0;
/// 序号第二行增减按钮宽度。
const NUM_STEP_W_BASE: f32 = 20.0;
/// 序号第二行格式下拉胶囊宽度（展示 `1.2.3 ▾`）。
const NUM_FMT_W_BASE: f32 = 62.0;
/// 模糊第二行可拖拽强度滑条宽度。
const BLUR_SLIDER_W_BASE: f32 = 88.0;
/// 模糊第二行滑条右侧等宽数值读数宽度。
const BLUR_SIZE_W_BASE: f32 = 24.0;
/// 方形按钮边长（工具、撤销、文件）。
const BTN_BASE: f32 = 28.0;
/// 第一行折叠分组右侧附着下三角的命中宽度（与 `BTN_BASE` 合为 `39px` 一体单元）。
const SPLIT_CHEVRON_W_BASE: f32 = 11.0;
/// 色点 / 色块命中边长。
const SW_BASE: f32 = 20.0;
/// 元素间距。
const GAP_BASE: f32 = 3.0;
/// 第一行独立液态玻璃岛之间的透明空气缝隙（参考 iOS 26 / Apple Photos 分组浮动胶囊）。
const CLUSTER_GAP_BASE: f32 = 8.0;
/// 组分隔区宽度。
const SEP_BASE: f32 = 9.0;
/// 内边距。
const PAD_BASE: f32 = 6.0;
/// 第一行左端拖动把手占的宽度（按住把手或工具栏空白处可把工具栏拖到别处）。
const GRIP_BASE: f32 = 10.0;
/// 右下角微三角边长（序号第二行样式预览按钮角标用）。
const BADGE_CORNER_BASE: f32 = 9.0;

/// 把 `Action::BlurSlider` 矩形内的鼠标水平坐标映射到模糊 / 马赛克强度（`4.0..=48.0`）。
/// 轨道内缩几何与 `draw` 完全一致，保证滑钮中心严格跟手。
pub fn slider_radius_from_x(r: SelRect, x: i32, ui: Ui) -> f32 {
    let (x0, x1) = label::slider_track_span(r, ui);
    let t = ((x as f32 - x0) / (x1 - x0)).clamp(0.0, 1.0);
    (label::BLUR_RADIUS_MIN + t * (label::BLUR_RADIUS_MAX - label::BLUR_RADIUS_MIN)).round()
}

/// 工具栏当前状态（决定高亮与可用性）。
#[derive(Clone, PartialEq)]
pub struct State {
    /// 当前待用工具；`None` = 移动态（工具全不高亮）。
    pub tool: Option<Tool>,
    /// 第一行各折叠分组最近使用的工具（决定分组按钮静息态图标）。
    pub last_shape: Tool,
    pub last_pen: Tool,
    pub last_arrow_line: Tool,
    pub color: usize,
    /// 色块颜色：**只有纯色块**（`SOLID_COUNT` 个）用得到。
    pub colors: [[u8; 4]; SOLID_COUNT],
    /// 下一笔将用的渐变：渐变色块的色带画它。
    pub gradient: Gradient,
    /// 渐变色块是否可用：文本 / 荧光笔 / 模糊 / 聚光不适用。
    pub gradient_enabled: bool,
    /// 第二行粗细胶囊是否可用（聚光灯等无描边上下文时置灰）。
    pub stroke_enabled: bool,
    /// 第二行颜色组是否可用（聚光灯激活或选中聚光灯对象时置灰）。
    pub color_enabled: bool,
    /// 第二行粗细胶囊当前展示与控制的参数类别（优先反映选中对象，其次当前工具）。
    pub size_kind: sizepop::SizeKind,
    /// 当前线宽（像素）。
    pub line_width: f32,
    /// 当前荧光笔笔触宽度（像素）。
    pub highlight_width: f32,
    /// 当前放大镜倍率（1.5..=4.0）。
    pub loupe_zoom: f32,
    /// 当前序号字号（像素）。
    pub number_font_size: f32,
    /// 下一枚待放置的序号值（序号第二行实时预览）。
    pub next_serial: u32,
    /// 矩形 / 椭圆是否填充。
    pub filled: bool,
    /// 填充开关是否可用：当前工具能画可填充形状，或选中对象是矩形 / 椭圆。
    pub fill_enabled: bool,
    /// 当前线型：工具栏格子画它的样本。
    pub line_style: LineStyle,
    /// 当前直线工具形态（直线 / 波浪线 / 折线）。
    pub line_shape: LineShape,
    /// 当前箭头外观样式（5 种 PixPin 样式）。
    pub arrow_style: ArrowStyle,
    /// 聚光灯遮罩暗化透明度百分比（15..=90）。
    pub glow_opacity: u8,
    /// 是否处于橡皮擦模式（第一行橡皮擦按钮高亮）。
    pub erasing: bool,
    /// 线型是否可用：当前工具 / 选中对象有可见描边。
    pub line_enabled: bool,
    /// 线型下拉是否展开。
    pub line_open: bool,
    pub can_undo: bool,
    pub can_redo: bool,
    /// 文本第二行：当前字体族、粗体/斜体、底框/描边/水印、字号与字体面板是否展开。
    pub font_family: Arc<str>,
    pub bold: bool,
    pub italic: bool,
    pub text_card_bg: bool,
    pub text_outlined: bool,
    pub watermark_on: bool,
    pub font_size: f32,
    pub font_open: bool,
    /// 悬停中的按钮：立即给底色，气泡延迟出现。
    pub hover: Option<Action>,
    /// 新建徽标的形态：数字编号 / 对勾 / 叉号，以及样式与序号格式。
    pub badge_mark: crate::editor::BadgeMark,
    pub badge_style: BadgeStyle,
    pub serial_format: SerialFormat,
    /// 徽标形态下拉是否展开。
    pub badge_open: bool,
    /// 各类新建弹出菜单 / 滑条的展开高亮态。
    pub open_tool_group: Option<ToolGroup>,
    pub more_open: bool,
    pub size_pop_open: bool,
    pub num_style_open: bool,
    pub num_format_open: bool,
    /// 当前识字引擎、是否直通云端与识字引擎下拉展开态。
    pub ocr_engine: crate::translate::CloudOcrEngine,
    pub ocr_direct_cloud: bool,
    pub ocr_menu_open: bool,
    /// 模糊第二行状态：7 种模式 + 矩形/画笔 + 强度 + 纯色自动取底色 + 智能打码状态。
    pub blur_mode: BlurMode,
    pub blur_brush: bool,
    pub blur_radius: f32,
    pub blur_solid_auto_bg: bool,
    pub auto_mosaic_active: Option<AutoMosaicMode>,
    pub auto_mosaic_busy: Option<AutoMosaicMode>,
    pub auto_mosaic_feedback: Option<(AutoMosaicMode, &'static str)>,
}

/// 本地离线智能打码模式（隐私检出 / 头像人脸 / 全文打码）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AutoMosaicMode {
    Privacy,
    Avatar,
    All,
}

/// 工具栏第二行当前承载的上下文样式类型。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SecondRow {
    None,
    /// 描边与颜色样式行（矩形 / 椭圆 / 直线 / 箭头 / 放大镜 / 手绘 / 荧光笔）。
    Stroke,
    /// 序号标记样式行（徽标样式预览 / 减增序号 / 格式下拉 / 大小胶囊 / 颜色）。
    Number,
    /// 聚光灯样式行（形状子切换器 + 背景遮罩透明度 − / % / +）。
    Glow,
    /// 文本样式行（字体 / B / I / 字号 / 图标开关 / 快捷色）。
    Text,
    /// 模糊与纹理马赛克样式行。
    Blur,
}

/// 工具栏动作。
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Action {
    /// 第一行折叠分组主图标按钮（点击激活或退出该组当前/记忆工具）。
    ToolGroup(ToolGroup),
    /// 第一行折叠分组右侧 `11px` 下三角（点击展开 `ToolMenu`）。
    ToolGroupMenu(ToolGroup),
    Tool(Tool),
    /// 橡皮擦模式：点击或拖动擦除已有标注对象（单笔合为一步撤销）。
    Eraser,
    /// 回到移动态（指针），拖选区平移、拖对象移动。
    Move,
    /// 第二行 5 种 PixPin 箭头样式切换。
    ArrowStyle(ArrowStyle),
    /// 第二行直线形态切换（直线 / 波浪线 / 折线）。
    LineShape(LineShape),
    /// 聚光灯遮罩透明度调节（− 10% / 可点击读数胶囊 / + 10%）。
    GlowDimLess,
    GlowOpacity,
    GlowDimMore,
    /// 第二行连续粗细 / 大小 / 倍率胶囊（点击展开 `SizePopover`，滚轮即调）。
    SizePill,
    /// 序号第二行：展开样式与勾叉弹出条。
    NumberStyleMenu,
    /// 序号第二行：减小 / 增大下一序号。
    NumberDec,
    NumberInc,
    /// 序号第二行：展开序号格式下拉（`1.2.3` / `A.B.C` 等）。
    NumberFormatMenu,
    /// 第二行 6 个 Editorial 快捷色圆点。
    PresetColor(usize),
    /// 自定义纯色圆点（0，双击弹取色器）与渐变圆点（GRADIENT_SWATCH，双击换套）。
    Color(usize),
    ToggleFill,
    /// 展开 / 收起线型下拉（实线 / 虚线 / 点划线）。
    LineMenu,
    /// 下拉里选定的线型（由下拉点击分发，不直接命中工具栏）。
    LineStyle(LineStyle),
    /// 展开 / 收起徽标形态下拉（数字编号 / 对勾 / 叉号）。
    BadgeMenu,
    /// 下拉里选定的形态 / 样式 / 序号格式（由下拉点击分发，不直接命中工具栏）。
    BadgeMark(crate::editor::BadgeMark),
    BadgeStyle(BadgeStyle),
    SerialFormat(SerialFormat),
    Undo,
    Redo,
    /// 识字主按钮（本地离线 / 云端直通，Shift+C 同效）。
    Ocr,
    /// 识字按钮右侧 `11px` 下三角（点击展开 `OcrMenu` 切换本地 / 云端引擎）。
    OcrMenu,
    /// 把选区（含标注）贴为置顶窗口。
    Pin,
    /// 把当前选区作为滚动视口，进入长截图拼接。
    Longshot,
    /// 本地原生录屏（GIF / WebP / MP4 + 鼠标标注）。
    Record,
    /// 完成并复制选区到剪贴板（Enter / Ctrl+C 同效）。
    Copy,
    /// 按配置的目录与格式保存（Ctrl+S 同效）。
    Save,
    /// 关闭 / 取消截图（Esc 同效）。
    Close,
    /// 第一行末尾 `...` 更多动作溢出菜单。
    MoreMenu,
    /// 展开/收起字体列表面板。
    FontPick,
    /// 粗体 / 斜体 / 底框 / 描边 / 置顶水印开关。
    ToggleBold,
    ToggleItalic,
    ToggleTextCard,
    ToggleTextOutline,
    ToggleWatermark,
    /// 字号减小 / 增大（每步 2px）。
    FontSmaller,
    FontLarger,
    /// 字号数值胶囊（点击展开 `SizePopover(FontSize)`，滚轮即调）。
    FontSize,
    /// 扩展：模糊第二行（7 种模式、矩形 / 画笔、强度滑条或纯色自动底色、3 种智能打码）。
    BlurMosaic,
    BlurDiamond,
    BlurHexagon,
    BlurFrosted,
    BlurGaussian,
    BlurSolid,
    BlurInpaint,
    BlurRect,
    BlurBrush,
    BlurSlider,
    BlurSolidAutoBg,
    BlurSize,
    AutoMosaicPrivacy,
    AutoMosaicAvatar,
    AutoMosaicAll,
}

/// 工具栏布局：整体包围矩形（两行并集）+ 独立第一/二行胶囊矩形 + 各元素命中区。
#[derive(Clone, Debug)]
pub struct Toolbar {
    /// 整个工具栏（两行的包围并集，供脏区刷新、屏幕钳制与信息文字避让共用）。
    pub rect: SelRect,
    /// 第一行主胶囊整体包围矩形（供拖拽、避让与脏区共用）。
    pub first: SelRect,
    /// 第一行独立悬浮液态玻璃岛列表（创作工具 / 采集识别 / 交付动作，岛间留 8px 透景空隙）。
    pub(crate) first_clusters: Vec<SelRect>,
    /// 第二行独立浮动胶囊矩形（上下文样式激活时存在）。
    pub second: Option<SelRect>,
    /// 第二行内容类型（用于判定工具栏是否需要重建布局）。
    pub second_kind: SecondRow,
    /// 第二行左侧是否附带形状子切换器（`[□ | ○ | ☀]`）。
    pub shape_row: bool,
    /// 第二行左侧是否附带 5 档箭头样式切换器。
    pub arrow_row: bool,
    /// 第二行左侧是否附带直线形态切换器（直线 / 波浪线 / 折线）。
    pub line_row: bool,
    /// 模糊第二行布局对应的模糊子模式（用于判定 `Solid` 与非 `Solid` 切换时重建布局）。
    pub blur_mode: BlurMode,
    /// 第一行当前激活工具按钮的水平中心 x（供第二行向上尖角 `▲` 指向对齐）。
    pub active_anchor_x: Option<i32>,
    /// 本次布局对应的锚点工具（用于判断是否需要重建尖角位置）。
    pub anchor_tool: Option<Tool>,
    /// 界面缩放：绘制时的圆角、内缩、分隔线与字号按它缩放。
    pub ui: Ui,
    /// 元素间距（分隔线定位用）。
    pub(crate) gap: i32,
    /// 命中区（draw 子模块读取所有元素）。
    pub(crate) hits: Vec<(SelRect, Action)>,
    /// 第一行组分隔线的 x（屏幕坐标）。
    pub(crate) dividers: Vec<i32>,
    /// 第二行组分隔线的 x（屏幕坐标）。
    pub(crate) dividers2: Vec<i32>,
    /// 第一行左端的拖动把手（第一行为空时没有）。
    pub(crate) grip: Option<SelRect>,
}

impl Toolbar {
    /// 整体平移：绘制与命中共用的所有几何一起动。
    fn translate(&mut self, dx: i32, dy: i32) {
        let mv = |r: &mut SelRect| {
            r.x += dx;
            r.y += dy;
        };
        mv(&mut self.rect);
        mv(&mut self.first);
        self.first_clusters.iter_mut().for_each(mv);
        self.second.iter_mut().for_each(mv);
        self.grip.iter_mut().for_each(mv);
        self.hits.iter_mut().for_each(|(r, _)| mv(r));
        self.dividers.iter_mut().for_each(|x| *x += dx);
        self.dividers2.iter_mut().for_each(|x| *x += dx);
        self.active_anchor_x.iter_mut().for_each(|x| *x += dx);
    }

    /// 在自动位置上叠加用户拖出来的偏移，并钳在屏幕内。返回实际生效的偏移。
    pub(crate) fn nudge(&mut self, offset: (i32, i32), screen_w: i32, screen_h: i32) -> (i32, i32) {
        let margin = self.ui.px(2.0);
        let clamp = |pos: i32, len: i32, screen: i32| {
            let hi = (screen - len - margin).max(margin);
            pos.clamp(margin, hi)
        };
        let dx = clamp(self.rect.x + offset.0, self.rect.w, screen_w) - self.rect.x;
        let dy = clamp(self.rect.y + offset.1, self.rect.h, screen_h) - self.rect.y;
        if offset != (0, 0) {
            self.translate(dx, dy);
            (dx, dy)
        } else {
            (0, 0)
        }
    }

    /// 命中工具栏胶囊本体（第一行或第二行，不含两行之间的透明缝隙与外接空白角）。
    pub fn contains_chrome(&self, x: i32, y: i32) -> bool {
        let inside = |r: SelRect| x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h;
        inside(self.first) || self.second.is_some_and(inside)
    }

    /// 命中测试：返回落在哪个元素上。
    pub fn hit(&self, x: i32, y: i32) -> Option<Action> {
        self.hits
            .iter()
            .find(|(r, _)| x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h)
            .map(|(_, action)| *action)
    }

    /// 查询某个动作对应的按钮矩形（供弹出菜单定位与脏区刷新用）。
    pub fn action_rect(&self, action: Action) -> Option<SelRect> {
        self.hits.iter().find(|(_, a)| *a == action).map(|(r, _)| *r)
    }

    /// 查询第一行折叠分组的完整组合按钮矩形（合并主图标 `28px` + 右侧下三角 `11px`）。
    pub fn group_rect(&self, group: ToolGroup) -> Option<SelRect> {
        let main = self.action_rect(Action::ToolGroup(group))?;
        let right = self
            .action_rect(Action::ToolGroupMenu(group))
            .map_or(main.x + main.w, |c| c.x + c.w);
        Some(SelRect {
            x: main.x,
            y: main.y,
            w: (right - main.x).max(main.w),
            h: main.h,
        })
    }

    /// 查询第一行识字分裂按钮的完整组合矩形（合并主图标 `28px` + 右侧下三角 `11px`）。
    pub fn ocr_group_rect(&self) -> Option<SelRect> {
        let main = self.action_rect(Action::Ocr)?;
        let right = self.action_rect(Action::OcrMenu).map_or(main.x + main.w, |c| c.x + c.w);
        Some(SelRect {
            x: main.x,
            y: main.y,
            w: (right - main.x).max(main.w),
            h: main.h,
        })
    }
}

/// 按钮右下角的下拉微三角区域（用于序号第二行样式预览按钮）。
pub(crate) fn badge_corner(r: SelRect, ui: Ui) -> SelRect {
    let side = ui.px(BADGE_CORNER_BASE);
    SelRect {
        x: r.x + r.w - side,
        y: r.y + r.h - side,
        w: side,
        h: side,
    }
}

pub(crate) use layout::{Shown, layout_ex};

/// 把工具栏绘制到覆盖层像素图（委托给 draw 子模块）。
pub fn draw(pixmap: &mut Pixmap, bar: &Toolbar, state: &State, palette: &Palette) {
    draw::render(pixmap, bar, state, palette);
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::overlay::geometry::{intersect_rect, text_rect};
    use crate::settings::{ToolbarConfig, ToolbarGroup, ToolbarSlot};

    fn base() -> Ui {
        Ui::from_dpi(96)
    }

    fn sel(x: i32, y: i32, w: i32, h: i32) -> SelRect {
        SelRect { x, y, w, h }
    }

    fn shown_with_blur<'a>(vis: &'a ToolbarConfig, kind: SecondRow, blur_mode: BlurMode) -> Shown<'a> {
        let anchor_tool = match kind {
            SecondRow::Stroke => Some(Tool::Rect),
            SecondRow::Number => Some(Tool::Number),
            SecondRow::Glow => Some(Tool::Glow),
            SecondRow::Text => Some(Tool::Text),
            SecondRow::Blur => Some(Tool::Blur),
            SecondRow::None => None,
        };
        Shown {
            vis,
            stroke_row: kind == SecondRow::Stroke,
            number_row: kind == SecondRow::Number,
            shape_row: matches!(kind, SecondRow::Stroke | SecondRow::Glow),
            arrow_row: false,
            glow_row: kind == SecondRow::Glow,
            text_row: kind == SecondRow::Text,
            blur_row: kind == SecondRow::Blur,
            blur_mode,
            show_output: true,
            show_move: true,
            standalone_edit: false,
            anchor_tool,
        }
    }

    fn shown<'a>(vis: &'a ToolbarConfig, kind: SecondRow) -> Shown<'a> {
        shown_with_blur(vis, kind, BlurMode::Mosaic)
    }

    fn layout(s: SelRect, vw: i32, vh: i32, vis: &ToolbarConfig, kind: SecondRow, ui: Ui) -> Toolbar {
        layout_ex(s, vw, vh, &shown(vis, kind), ui).expect("元素未全隐藏时应有工具栏")
    }

    fn all() -> ToolbarConfig {
        ToolbarConfig::default()
    }

    #[test]
    fn slider_radius_maps_edges_and_midpoint() {
        let ui = base();
        let r = SelRect {
            x: 100,
            y: 40,
            w: ui.px(BLUR_SLIDER_W_BASE),
            h: ui.px(BTN_BASE),
        };
        assert_eq!(slider_radius_from_x(r, r.x, ui), 4.0);
        assert_eq!(slider_radius_from_x(r, r.x + r.w, ui), 48.0);
        assert_eq!(slider_radius_from_x(r, r.x + r.w / 2, ui), 26.0);
    }

    /// 第一行序号按钮为干净 `28px` 单格（样式与格式收纳进 `SecondRow::Number`），
    /// 折叠分组按钮由 `28px` 主图标 + `11px` 下三角拼成连续 `39px` 一体单元。
    #[test]
    fn split_groups_and_clean_number_button() {
        let ui = base();
        let bar = layout(sel(100, 100, 400, 300), 1366, 768, &all(), SecondRow::None, ui);
        let num_r = bar.action_rect(Action::Tool(Tool::Number)).expect("应有序号按钮");
        assert_eq!(num_r.w, ui.px(BTN_BASE), "序号按钮保持单格宽");
        assert_eq!(
            bar.hit(num_r.x + num_r.w - 2, num_r.y + num_r.h - 2),
            Some(Action::Tool(Tool::Number)),
            "序号按钮整格均命中序号工具"
        );

        for g in [
            ToolGroup::Shapes,
            ToolGroup::Pen,
            ToolGroup::ArrowLine,
            ToolGroup::Text,
            ToolGroup::Blur,
        ] {
            let main = bar.action_rect(Action::ToolGroup(g)).expect("应有分组主按钮");
            let chev = bar.action_rect(Action::ToolGroupMenu(g)).expect("应有分组下三角");
            let unit = bar.group_rect(g).expect("应有组合矩形");
            assert_eq!(main.w, ui.px(BTN_BASE));
            assert_eq!(chev.w, ui.px(SPLIT_CHEVRON_W_BASE));
            assert_eq!(chev.x, main.x + main.w, "下三角紧贴主按钮右侧无缝连接");
            assert_eq!(unit.w, ui.px(BTN_BASE) + ui.px(SPLIT_CHEVRON_W_BASE));
            assert_eq!(
                bar.hit(main.x + main.w / 2, main.y + main.h / 2),
                Some(Action::ToolGroup(g))
            );
            assert_eq!(
                bar.hit(chev.x + chev.w / 2, chev.y + chev.h / 2),
                Some(Action::ToolGroupMenu(g))
            );
        }

        // 识字分裂按钮同样是 28px 主图标 + 11px 下三角组成的 39px 一体单元
        let ocr_main = bar.action_rect(Action::Ocr).expect("应有识字主按钮");
        let ocr_chev = bar.action_rect(Action::OcrMenu).expect("应有识字下三角");
        let ocr_unit = bar.ocr_group_rect().expect("应有识字组合矩形");
        assert_eq!(ocr_main.w, ui.px(BTN_BASE));
        assert_eq!(ocr_chev.w, ui.px(SPLIT_CHEVRON_W_BASE));
        assert_eq!(ocr_chev.x, ocr_main.x + ocr_main.w);
        assert_eq!(ocr_unit.w, ui.px(BTN_BASE) + ui.px(SPLIT_CHEVRON_W_BASE));
        assert_eq!(
            bar.hit(ocr_main.x + ocr_main.w / 2, ocr_main.y + ocr_main.h / 2),
            Some(Action::Ocr)
        );
        assert_eq!(
            bar.hit(ocr_chev.x + ocr_chev.w / 2, ocr_chev.y + ocr_chev.h / 2),
            Some(Action::OcrMenu)
        );
    }

    /// 窄屏 / 高缩放下的越界回归：各类第二行（含序号与纯色模糊）与最小工具栏均不得越出屏幕。
    #[test]
    fn bar_stays_on_screen_on_narrow_displays() {
        let mut minimal = ToolbarConfig::default();
        minimal.set_group_visible(ToolbarGroup::Tools, false);
        minimal.set_group_visible(ToolbarGroup::Colors, false);
        minimal.set_group_visible(ToolbarGroup::Edit, false);
        for (vw, vh, dpi) in [(1024, 768, 96), (1280, 800, 120), (1920, 1080, 192), (2560, 1440, 192)] {
            let ui = Ui::from_dpi(dpi);
            for vis in [all(), minimal.clone()] {
                for (kind, mode) in [
                    (SecondRow::None, BlurMode::Mosaic),
                    (SecondRow::Stroke, BlurMode::Mosaic),
                    (SecondRow::Number, BlurMode::Mosaic),
                    (SecondRow::Text, BlurMode::Mosaic),
                    (SecondRow::Blur, BlurMode::Mosaic),
                    (SecondRow::Blur, BlurMode::Solid),
                ] {
                    for s in [sel(60, 60, 40, 40), sel(vw - 120, vh - 120, 60, 60)] {
                        let bar = layout_ex(s, vw, vh, &shown_with_blur(&vis, kind, mode), ui).unwrap();
                        assert!(bar.rect.x >= 0, "{vw}x{vh}@{dpi} 左越界：{bar:?}");
                        assert!(
                            bar.rect.x + bar.rect.w <= vw,
                            "{vw}x{vh}@{dpi} 右越界（选区 {s:?}）：{bar:?}"
                        );
                        assert!(bar.rect.y >= 0, "{vw}x{vh}@{dpi} 上越界：{bar:?}");
                        assert!(
                            bar.rect.y + bar.rect.h <= vh,
                            "{vw}x{vh}@{dpi} 下越界（选区 {s:?}）：{bar:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn toolbar_defaults_below_selection() {
        let (vw, vh) = (2560, 1440);
        for kind in [
            SecondRow::None,
            SecondRow::Stroke,
            SecondRow::Number,
            SecondRow::Text,
            SecondRow::Blur,
        ] {
            for s in [sel(600, 500, 800, 400), sel(600, 60, 800, 400)] {
                let bar = layout(s, vw, vh, &all(), kind, base());
                assert!(
                    bar.rect.y >= s.y + s.h,
                    "工具栏应在选区下方（kind={kind:?}, 选区 {s:?}）：{bar:?}"
                );
            }
        }
    }

    #[test]
    fn toolbar_never_overlaps_info_text() {
        let (vw, vh) = (2560, 1440);
        let cases = [
            sel(100, 100, 400, 300),
            sel(100, 4, 400, 300),
            sel(100, 100, 900, 1300),
            sel(100, 4, 900, 1420),
            sel(2400, 100, 150, 1200),
        ];
        for ui in [base(), Ui::from_dpi(192)] {
            for s in cases {
                let bar = layout(s, vw, vh, &all(), SecondRow::None, ui).rect;
                let text = text_rect(s, vw, vh, bar.h, ui);
                assert!(
                    intersect_rect(bar, text).is_none(),
                    "工具栏 {bar:?} 与信息文字 {text:?} 重叠（选区 {s:?}）"
                );
                assert!(bar.y >= 0 && bar.y + bar.h <= vh);
                assert!(bar.x >= 0 && bar.x + bar.w <= vw);
            }
        }
    }

    /// 第二行（描边 / 序号 / 文本 / 模糊滑条 / 模糊纯色）不与信息文字重叠，且所有第二行元素严格落在独立胶囊内。
    #[test]
    fn second_rows_stay_inside_screen() {
        for (vw, vh, ui) in [(1366, 768, base()), (1920, 1080, Ui::from_dpi(192))] {
            let cases = [
                sel(100, 100, 400, 300),
                sel(100, 4, 400, 300),
                sel(100, 100, 900, 600),
                sel(100, 4, 900, 700),
                sel(1000, 300, 300, 400),
            ];
            for (kind, mode) in [
                (SecondRow::Stroke, BlurMode::Mosaic),
                (SecondRow::Number, BlurMode::Mosaic),
                (SecondRow::Text, BlurMode::Mosaic),
                (SecondRow::Blur, BlurMode::Mosaic),
                (SecondRow::Blur, BlurMode::Solid),
            ] {
                for s in cases {
                    let bar = layout_ex(s, vw, vh, &shown_with_blur(&all(), kind, mode), ui).unwrap();
                    let text = text_rect(s, vw, vh, bar.rect.h, ui);
                    assert!(
                        intersect_rect(bar.rect, text).is_none(),
                        "工具栏 {bar:?} 与信息文字 {text:?} 重叠"
                    );
                    let second = bar.second.expect("应有第二行");
                    assert_eq!(second.y, bar.first.y + bar.first.h + ui.px(ROW_GAP_BASE));
                    assert!(bar.rect.y >= 0 && bar.rect.y + bar.rect.h <= vh);
                    assert!(bar.rect.x >= 0 && bar.rect.x + bar.rect.w <= vw);
                    for (r, _) in bar.hits.iter().filter(|(r, _)| r.y >= second.y) {
                        assert!(
                            r.x >= second.x && r.x + r.w <= second.x + second.w,
                            "第二行元素 {r:?} 超出第二行 {second:?}"
                        );
                    }
                }
            }
        }
    }

    /// 1120×720@200%：第一行全可见仍略宽于屏幕，须左对齐在左边距，不得产生负坐标。
    #[test]
    fn bar_wider_than_screen_is_left_aligned() {
        let (vw, vh) = (1120, 720);
        let ui = Ui::from_dpi(192);
        let bar = layout(sel(100, 100, 400, 300), vw, vh, &all(), SecondRow::Stroke, ui);
        assert!(bar.rect.w > vw, "该组合下工具栏确实比屏幕宽：{}", bar.rect.w);
        assert_eq!(bar.rect.x, ui.px(4.0), "不得从负坐标开始画");
        assert!(bar.rect.y >= 0 && bar.rect.y + bar.rect.h <= vh);
    }

    /// 隐藏输出组后在 1120×720@200% 下即可完整放入屏幕；纯色模糊第二行亦低于 560px 逻辑宽度。
    #[test]
    fn hiding_groups_fits_narrow_hidpi_screen() {
        let (vw, vh) = (1120, 720);
        let ui = Ui::from_dpi(192);
        let s = sel(100, 100, 400, 300);
        let mut vis = all();
        vis.set_group_visible(ToolbarGroup::Output, false);
        let thin = layout(s, vw, vh, &vis, SecondRow::Stroke, ui);
        assert!(thin.rect.w <= vw, "隐藏输出组后应能放下：{}", thin.rect.w);
        assert!(thin.rect.x >= ui.px(4.0) && thin.rect.x + thin.rect.w <= vw);
        assert!(thin.hits.iter().any(|(_, a)| *a == Action::Save));
        assert!(!thin.hits.iter().any(|(_, a)| *a == Action::Pin));

        let blur_solid = layout_ex(
            s,
            vw,
            vh,
            &shown_with_blur(&vis, SecondRow::Blur, BlurMode::Solid),
            base(),
        )
        .expect("纯色模糊应有工具栏");
        assert!(
            blur_solid.second.unwrap().w <= 560,
            "纯色模糊第二行应小于 560px 逻辑宽：{}",
            blur_solid.second.unwrap().w
        );
    }

    #[test]
    fn toolbar_hit_maps_each_element() {
        let bar = layout(sel(100, 100, 400, 300), 2560, 1440, &all(), SecondRow::Stroke, base());
        for (r, action) in &bar.hits {
            let (cx, cy) = (r.x + r.w / 2, r.y + r.h / 2);
            assert_eq!(bar.hit(cx, cy), Some(*action), "元素 {action:?} 中心未命中自己");
        }
        let second_y = bar.second.expect("应有第二行").y;
        for w in bar.hits.windows(2) {
            let same_row = (w[0].0.y >= second_y) == (w[1].0.y >= second_y);
            if same_row {
                assert!(w[0].0.x + w[0].0.w <= w[1].0.x, "元素重叠：{:?} / {:?}", w[0].0, w[1].0);
            }
        }
        let actions: Vec<Action> = bar.hits.iter().map(|(_, a)| *a).collect();
        // 第一行：23 个命中项（5 组折叠按钮共 10 命中 + 序号 + 橡皮擦 + 撤销/重做 + 长截图/录屏/识字分裂 + 贴图/保存/关闭/复制/更多）
        let expected_row1 = [
            Action::ToolGroup(ToolGroup::Shapes),
            Action::ToolGroupMenu(ToolGroup::Shapes),
            Action::ToolGroup(ToolGroup::Pen),
            Action::ToolGroupMenu(ToolGroup::Pen),
            Action::ToolGroup(ToolGroup::ArrowLine),
            Action::ToolGroupMenu(ToolGroup::ArrowLine),
            Action::ToolGroup(ToolGroup::Text),
            Action::ToolGroupMenu(ToolGroup::Text),
            Action::Tool(Tool::Number),
            Action::ToolGroup(ToolGroup::Blur),
            Action::ToolGroupMenu(ToolGroup::Blur),
            Action::Eraser,
            Action::Undo,
            Action::Redo,
            Action::Longshot,
            Action::Record,
            Action::Ocr,
            Action::OcrMenu,
            Action::Pin,
            Action::Save,
            Action::Close,
            Action::Copy,
            Action::MoreMenu,
        ];
        let r1 = expected_row1.len();
        assert_eq!(&actions[..r1], &expected_row1);
        // 尖角锚点对齐第一行形状组合按钮整体中心
        let shapes_unit = bar.group_rect(ToolGroup::Shapes).unwrap();
        assert_eq!(bar.active_anchor_x, Some(shapes_unit.x + shapes_unit.w / 2));

        // 第二行（形状激活）：[□ ○ ☀] + SizePill + 填充 + 线型 + 6 快捷色 + 1 自定义色 + 1 渐变色 = 14 项
        let expected_row2 = [
            Action::Tool(Tool::Rect),
            Action::Tool(Tool::Ellipse),
            Action::Tool(Tool::Glow),
            Action::SizePill,
            Action::ToggleFill,
            Action::LineMenu,
            Action::PresetColor(0),
            Action::PresetColor(1),
            Action::PresetColor(2),
            Action::PresetColor(3),
            Action::PresetColor(4),
            Action::PresetColor(5),
            Action::Color(0),
            Action::Color(2),
        ];
        assert_eq!(&actions[r1..], &expected_row2);
        let line = bar.action_rect(Action::LineMenu).unwrap();
        assert_eq!(line.w, base().px(BTN_BASE) * 2, "线型格子应占两格宽");
        assert_eq!(line.h, base().px(BTN_BASE));

        // 箭头工具激活：第二行包含 5 种箭头样式切换，尖角指向第一行箭头/直线组合按钮中心
        let arrow_bar = layout_ex(
            sel(100, 100, 400, 300),
            2560,
            1440,
            &Shown {
                vis: &all(),
                stroke_row: true,
                number_row: false,
                shape_row: false,
                arrow_row: true,
                glow_row: false,
                text_row: false,
                blur_row: false,
                blur_mode: BlurMode::Mosaic,
                show_output: true,
                show_move: true,
                standalone_edit: false,
                anchor_tool: Some(Tool::Arrow),
            },
            base(),
        )
        .unwrap();
        let arrow_unit = arrow_bar.group_rect(ToolGroup::ArrowLine).unwrap();
        assert_eq!(arrow_bar.active_anchor_x, Some(arrow_unit.x + arrow_unit.w / 2));
        assert_eq!(arrow_bar.hits[r1].1, Action::ArrowStyle(ArrowStyle::Solid));
        assert_eq!(arrow_bar.hits[r1 + 4].1, Action::ArrowStyle(ArrowStyle::Double));
        assert_eq!(arrow_bar.hits[r1 + 5].1, Action::SizePill);

        // 序号工具激活：专用 SecondRow::Number，尖角指向序号按钮中心
        let num_bar = layout(sel(100, 100, 400, 300), 2560, 1440, &all(), SecondRow::Number, base());
        let num_btn = num_bar.action_rect(Action::Tool(Tool::Number)).unwrap();
        assert_eq!(num_bar.active_anchor_x, Some(num_btn.x + num_btn.w / 2));
        let num_row2: Vec<Action> = num_bar.hits[r1..].iter().map(|(_, a)| *a).collect();
        assert_eq!(
            num_row2,
            [
                Action::NumberStyleMenu,
                Action::NumberDec,
                Action::NumberInc,
                Action::NumberFormatMenu,
                Action::SizePill,
                Action::PresetColor(0),
                Action::PresetColor(1),
                Action::PresetColor(2),
                Action::PresetColor(3),
                Action::PresetColor(4),
                Action::PresetColor(5),
                Action::Color(0),
                Action::Color(2),
            ]
        );

        // 聚光灯激活：第二行包含 [□ ○ ☀] 与遮罩透明度 − / % / +
        let glow_bar = layout(sel(100, 100, 400, 300), 2560, 1440, &all(), SecondRow::Glow, base());
        let glow_row2: Vec<Action> = glow_bar.hits[r1..].iter().map(|(_, a)| *a).collect();
        assert_eq!(
            glow_row2,
            [
                Action::Tool(Tool::Rect),
                Action::Tool(Tool::Ellipse),
                Action::Tool(Tool::Glow),
                Action::GlowDimLess,
                Action::GlowOpacity,
                Action::GlowDimMore,
            ]
        );

        // 模糊激活（非纯色）：7 图标模式 | 矩形/画笔 | 滑条 + 读数 | 隐私/头像/全文智能打码
        let blur_bar = layout(sel(100, 100, 400, 300), 2560, 1440, &all(), SecondRow::Blur, base());
        let blur_row2: Vec<Action> = blur_bar.hits[r1..].iter().map(|(_, a)| *a).collect();
        assert_eq!(
            blur_row2,
            [
                Action::BlurMosaic,
                Action::BlurDiamond,
                Action::BlurHexagon,
                Action::BlurFrosted,
                Action::BlurGaussian,
                Action::BlurSolid,
                Action::BlurInpaint,
                Action::BlurRect,
                Action::BlurBrush,
                Action::BlurSlider,
                Action::BlurSize,
                Action::AutoMosaicPrivacy,
                Action::AutoMosaicAvatar,
                Action::AutoMosaicAll,
            ]
        );

        // 模糊激活（纯色遮盖）：中间段切换为 [自动底色 + 6 快捷色圆点]
        let solid_bar = layout_ex(
            sel(100, 100, 400, 300),
            2560,
            1440,
            &shown_with_blur(&all(), SecondRow::Blur, BlurMode::Solid),
            base(),
        )
        .unwrap();
        let solid_row2: Vec<Action> = solid_bar.hits[r1..].iter().map(|(_, a)| *a).collect();
        assert_eq!(
            solid_row2,
            [
                Action::BlurMosaic,
                Action::BlurDiamond,
                Action::BlurHexagon,
                Action::BlurFrosted,
                Action::BlurGaussian,
                Action::BlurSolid,
                Action::BlurInpaint,
                Action::BlurRect,
                Action::BlurBrush,
                Action::BlurSolidAutoBg,
                Action::PresetColor(0),
                Action::PresetColor(1),
                Action::PresetColor(2),
                Action::PresetColor(3),
                Action::PresetColor(4),
                Action::PresetColor(5),
                Action::AutoMosaicPrivacy,
                Action::AutoMosaicAvatar,
                Action::AutoMosaicAll,
            ]
        );

        // 文本第二行：字体 + B/I + 字号 + 底框/描边/水印图标 + 6 快捷色 + 1 自定义纯色
        let text_bar = layout(sel(100, 100, 400, 300), 2560, 1440, &all(), SecondRow::Text, base());
        let text_row2: Vec<Action> = text_bar.hits[r1..].iter().map(|(_, a)| *a).collect();
        assert_eq!(
            text_row2,
            [
                Action::FontPick,
                Action::ToggleBold,
                Action::ToggleItalic,
                Action::FontSmaller,
                Action::FontSize,
                Action::FontLarger,
                Action::ToggleTextCard,
                Action::ToggleTextOutline,
                Action::ToggleWatermark,
                Action::PresetColor(0),
                Action::PresetColor(1),
                Action::PresetColor(2),
                Action::PresetColor(3),
                Action::PresetColor(4),
                Action::PresetColor(5),
                Action::Color(0),
            ]
        );
        for act in [
            Action::ToggleTextCard,
            Action::ToggleTextOutline,
            Action::ToggleWatermark,
        ] {
            let r = text_bar.action_rect(act).unwrap();
            assert_eq!(r.w, base().px(BTN_BASE));
            assert_eq!(r.h, base().px(BTN_BASE));
        }
    }

    /// 移动态（无上下文工具）时仅渲染干净的单行第一行。
    #[test]
    fn second_row_only_when_requested() {
        let bar = layout(sel(100, 100, 400, 300), 2560, 1440, &all(), SecondRow::None, base());
        assert!(bar.second.is_none());
        assert_eq!(bar.rect.h, base().px(H_BASE));
        assert_eq!(bar.hits.len(), 23);
    }

    /// 隐藏元素后命中区剔除且宽度同步收缩；组内仅剩 1 个可见工具时自动退化为普通 `28px` 单按钮。
    #[test]
    fn hidden_elements_drop_hits_and_shrink_width() {
        let s = sel(100, 100, 400, 300);
        let full = layout(s, 2560, 1440, &all(), SecondRow::Stroke, base());
        let mut vis = all();
        vis.set_visible(ToolbarSlot::Tool(Tool::Ellipse), false);
        vis.set_visible(ToolbarSlot::Color(0), false);
        vis.set_visible(ToolbarSlot::Save, false);
        let thin = layout(s, 2560, 1440, &vis, SecondRow::Stroke, base());
        for hidden in [Action::Tool(Tool::Ellipse), Action::Color(0), Action::Save] {
            assert!(!thin.hits.iter().any(|(_, a)| *a == hidden));
            assert!(full.hits.iter().any(|(_, a)| *a == hidden));
        }
        let btn = base().px(BTN_BASE);
        let sw = base().px(SW_BASE);
        let gap = base().px(GAP_BASE);
        assert_eq!(thin.first.w, full.first.w - (btn + gap));
        assert_eq!(thin.second.unwrap().w, full.second.unwrap().w - (btn + gap + sw + gap));
        assert_eq!(thin.hits.len(), full.hits.len() - 3);

        // 隐藏矩形和椭圆后，形状组只剩聚光灯 1 项 -> 第一行自动退化为普通单按钮 Tool(Glow)
        let mut only_glow = all();
        only_glow.set_visible(ToolbarSlot::Tool(Tool::Rect), false);
        only_glow.set_visible(ToolbarSlot::Tool(Tool::Ellipse), false);
        let fb = layout(s, 2560, 1440, &only_glow, SecondRow::None, base());
        assert!(!fb.hits.iter().any(|(_, a)| *a == Action::ToolGroup(ToolGroup::Shapes)));
        assert!(
            !fb.hits
                .iter()
                .any(|(_, a)| *a == Action::ToolGroupMenu(ToolGroup::Shapes))
        );
        assert!(fb.hits.iter().any(|(_, a)| *a == Action::Tool(Tool::Glow)));
    }

    #[test]
    fn all_hidden_means_no_toolbar() {
        let s = sel(100, 100, 400, 300);
        let mut vis = all();
        for g in ToolbarGroup::ALL {
            vis.set_group_visible(g, false);
        }
        for kind in [
            SecondRow::None,
            SecondRow::Stroke,
            SecondRow::Number,
            SecondRow::Text,
            SecondRow::Blur,
        ] {
            assert!(layout_ex(s, 2560, 1440, &shown(&vis, kind), base()).is_none());
        }

        vis.set_visible(ToolbarSlot::Save, true);
        let bar = layout(s, 2560, 1440, &vis, SecondRow::Text, base());
        assert_eq!(bar.hits.len(), 1);
        assert_eq!(bar.rect.h, base().px(H_BASE));
        assert_eq!(
            bar.rect.w,
            base().px(BTN_BASE) + base().px(PAD_BASE) * 2 + base().px(GRIP_BASE)
        );
    }

    #[test]
    fn dragged_toolbar_moves_as_one_and_stays_on_screen() {
        let s = sel(100, 100, 400, 300);
        let auto = layout(s, 2560, 1440, &all(), SecondRow::Stroke, base());
        let grip = auto.grip.expect("第一行有按钮时应有把手");
        assert!(
            auto.hits
                .iter()
                .all(|(r, _)| r.y < auto.first.y + auto.first.h || r.x >= auto.rect.x)
        );
        assert!(
            auto.hits.iter().all(|(r, _)| intersect_rect(*r, grip).is_none()),
            "把手不压任何按钮"
        );

        let mut moved = layout(s, 2560, 1440, &all(), SecondRow::Stroke, base());
        assert_eq!(moved.nudge((37, -52), 2560, 1440), (37, -52));
        assert_eq!((moved.rect.x, moved.rect.y), (auto.rect.x + 37, auto.rect.y - 52));
        assert_eq!(moved.hits.len(), auto.hits.len());
        for ((a, _), (m, _)) in auto.hits.iter().zip(&moved.hits) {
            assert_eq!((m.x, m.y, m.w, m.h), (a.x + 37, a.y - 52, a.w, a.h));
        }
        assert_eq!(moved.grip.unwrap().x, grip.x + 37);
        assert_eq!(moved.second.unwrap().y, auto.second.unwrap().y - 52);
        assert_eq!(moved.dividers[0], auto.dividers[0] + 37);
        assert_eq!(moved.active_anchor_x, auto.active_anchor_x.map(|x| x + 37));

        // 拖出屏幕：钳在屏幕内，返回的是实际生效的偏移
        let mut far = layout(s, 2560, 1440, &all(), SecondRow::Stroke, base());
        let applied = far.nudge((9000, 9000), 2560, 1440);
        assert!(far.rect.x + far.rect.w <= 2560 && far.rect.y + far.rect.h <= 1440);
        assert_eq!(
            (far.rect.x, far.rect.y),
            (auto.rect.x + applied.0, auto.rect.y + applied.1)
        );
        let mut back = layout(s, 2560, 1440, &all(), SecondRow::Stroke, base());
        back.nudge((-9000, -9000), 2560, 1440);
        assert!(back.rect.x >= 0 && back.rect.y >= 0);
    }

    #[test]
    fn text_row_switch_hides_whole_row() {
        let s = sel(100, 100, 400, 300);
        let mut vis = all();
        vis.set_visible(ToolbarSlot::TextRow, false);
        let bar = layout(s, 2560, 1440, &vis, SecondRow::Text, base());
        assert!(bar.second.is_none(), "第二行开关隐藏后不应出现第二行");
        assert_eq!(bar.rect.h, base().px(H_BASE));
        assert!(!bar.hits.iter().any(|(_, a)| *a == Action::FontLarger));
    }

    /// 第一行 3 座独立悬浮液态玻璃岛（创作工具+历史 / 采集识别 / 交付动作），岛内 1 条分隔线；隐藏 Output 组时岛数同步减少。
    #[test]
    fn dividers_follow_drawn_groups() {
        let s = sel(100, 100, 400, 300);
        let full = layout(s, 2560, 1440, &all(), SecondRow::None, base());
        assert_eq!(full.first_clusters.len(), 3, "第一行应拆为 3 座独立液态玻璃岛");
        assert!(full.first_clusters.windows(2).all(|w| w[0].x + w[0].w < w[1].x));
        assert_eq!(full.dividers.len(), 1, "第 1 岛内工具与撤销之间保留 1 条分隔线");
        assert!(full.dividers.iter().all(|x| *x > full.rect.x));

        let mut vis = all();
        vis.set_group_visible(ToolbarGroup::Output, false);
        let no_out = layout(s, 2560, 1440, &vis, SecondRow::None, base());
        assert_eq!(no_out.first_clusters.len(), 2, "隐藏 Output 组后玻璃岛同步缩减为 2 座");
    }

    #[test]
    fn output_group_hidden_when_editing() {
        let s = sel(100, 100, 400, 300);
        let vis = all();
        let full = layout_ex(s, 2560, 1440, &shown(&vis, SecondRow::None), base()).expect("应有工具栏");
        let editing = Shown {
            vis: &vis,
            stroke_row: false,
            number_row: false,
            shape_row: false,
            arrow_row: false,
            glow_row: false,
            text_row: false,
            blur_row: false,
            blur_mode: BlurMode::Mosaic,
            show_output: false,
            show_move: false,
            standalone_edit: false,
            anchor_tool: None,
        };
        let edit = layout_ex(s, 2560, 1440, &editing, base()).expect("应有工具栏");
        let is_output = |a: &Action| {
            matches!(
                a,
                Action::Ocr | Action::OcrMenu | Action::Pin | Action::Longshot | Action::Record | Action::MoreMenu
            )
        };
        assert!(full.hits.iter().any(|(_, a)| *a == Action::Pin));
        assert!(full.hits.iter().any(|(_, a)| *a == Action::MoreMenu));
        assert!(
            !edit.hits.iter().any(|(_, a)| is_output(a)),
            "编辑模式不应有输出组与更多菜单"
        );
        assert!(edit.hits.iter().any(|(_, a)| *a == Action::Copy));
        assert!(edit.hits.iter().any(|(_, a)| *a == Action::Save));
        assert!(edit.hits.iter().any(|(_, a)| *a == Action::Close));
        assert!(edit.rect.w < full.rect.w);
    }

    #[test]
    fn toolbar_scales_with_dpi() {
        let s = sel(600, 500, 800, 400);
        for (kind, mode) in [
            (SecondRow::Stroke, BlurMode::Mosaic),
            (SecondRow::Number, BlurMode::Mosaic),
            (SecondRow::Text, BlurMode::Mosaic),
            (SecondRow::Blur, BlurMode::Mosaic),
            (SecondRow::Blur, BlurMode::Solid),
        ] {
            let base_bar = layout_ex(s, 2560, 1440, &shown_with_blur(&all(), kind, mode), base()).unwrap();
            let hidpi = layout_ex(s, 3840, 2160, &shown_with_blur(&all(), kind, mode), Ui::from_dpi(192)).unwrap();
            assert_eq!(hidpi.first.h, base_bar.first.h * 2);
            assert_eq!(hidpi.rect.h, base_bar.rect.h * 2);
            assert_eq!(hidpi.rect.w, base_bar.rect.w * 2);
            for (a, b) in base_bar.hits.iter().zip(hidpi.hits.iter()) {
                assert_eq!(a.1, b.1);
                assert_eq!(a.0.w * 2, b.0.w);
                assert_eq!(a.0.h * 2, b.0.h);
            }
        }
    }

    fn shift_toolbar(mut bar: Toolbar, dx: i32, dy: i32) -> Toolbar {
        bar.translate(dx, dy);
        bar
    }

    /// 人工视觉 QA：`cargo test toolbar_visual_dump -- --ignored --nocapture`
    /// 输出深/浅双主题两张六联对比总览图（`loupe-toolbar-dark.png` 与 `loupe-toolbar-light.png`）
    /// 到 `%TEMP%\loupe-visual-qa\`，一次检阅全部新控件：
    /// 1) Rect/Shape + 展开 SizePopover(LineWidth)
    /// 2) Arrow + 展开 ToolMenu(ArrowLine)
    /// 3) SecondRow::Number + 展开 NumberStylePopover
    /// 4) SecondRow::Text
    /// 5) SecondRow::Blur (Mosaic + Slider)
    /// 6) SecondRow::Blur (Solid + AutoBg + Colors) + 展开 MoreMenu
    #[test]
    #[ignore]
    fn toolbar_visual_dump() {
        use crate::render::icon::Icon;
        use moremenu::{MoreAction, MoreMenu, MoreMenuEntry};
        use numpop::NumberStylePopover;
        use sizepop::{SizeKind, SizePopover};
        use toolmenu::{ToolMenu, ToolMenuAction, ToolMenuEntry};

        let ui = base();
        let vis = all();
        let base_state = State {
            tool: Some(Tool::Rect),
            last_shape: Tool::Rect,
            last_pen: Tool::Freehand,
            last_arrow_line: Tool::Arrow,
            color: 0,
            colors: crate::editor::DEFAULT_COLORS,
            gradient: crate::editor::Gradient::seed(crate::editor::DEFAULT_COLORS[0]),
            gradient_enabled: true,
            stroke_enabled: true,
            color_enabled: true,
            size_kind: SizeKind::LineWidth,
            line_width: 4.0,
            highlight_width: 24.0,
            loupe_zoom: 2.0,
            number_font_size: 18.0,
            next_serial: 3,
            filled: false,
            fill_enabled: true,
            line_style: crate::editor::LineStyle::Solid,
            line_shape: crate::editor::LineShape::Straight,
            arrow_style: crate::editor::ArrowStyle::Tapered,
            glow_opacity: crate::editor::DEFAULT_GLOW_OPACITY,
            erasing: false,
            line_enabled: true,
            line_open: false,
            can_undo: true,
            can_redo: false,
            font_family: std::sync::Arc::from("Microsoft YaHei UI"),
            bold: false,
            italic: false,
            text_card_bg: false,
            text_outlined: true,
            watermark_on: false,
            font_size: 24.0,
            font_open: false,
            hover: None,
            badge_mark: crate::editor::BadgeMark::Num,
            badge_style: crate::editor::BadgeStyle::FilledCircle,
            serial_format: crate::editor::SerialFormat::Arabic,
            badge_open: false,
            open_tool_group: None,
            more_open: false,
            size_pop_open: false,
            num_style_open: false,
            num_format_open: false,
            ocr_engine: crate::translate::CloudOcrEngine::Local,
            ocr_direct_cloud: false,
            ocr_menu_open: false,
            blur_mode: BlurMode::Mosaic,
            blur_brush: false,
            blur_radius: 18.0,
            blur_solid_auto_bg: false,
            auto_mosaic_active: None,
            auto_mosaic_busy: None,
            auto_mosaic_feedback: None,
        };

        // 1) Rect/Shape + open SizePopover
        let rect_bar = layout(sel(24, 10, 620, 10), 720, 200, &vis, SecondRow::Stroke, ui);
        let mut rect_state = base_state.clone();
        rect_state.size_pop_open = true;

        // 2) Arrow + open ToolMenu(ArrowLine)
        let arrow_bar = layout_ex(
            sel(24, 10, 620, 10),
            720,
            200,
            &Shown {
                vis: &vis,
                stroke_row: true,
                number_row: false,
                shape_row: false,
                arrow_row: true,
                glow_row: false,
                text_row: false,
                blur_row: false,
                blur_mode: BlurMode::Mosaic,
                show_output: true,
                show_move: true,
                standalone_edit: false,
                anchor_tool: Some(Tool::Arrow),
            },
            ui,
        )
        .unwrap();
        let mut arrow_state = base_state.clone();
        arrow_state.tool = Some(Tool::Arrow);
        arrow_state.open_tool_group = Some(ToolGroup::ArrowLine);

        // 3) SecondRow::Number + open NumberStylePopover
        let num_bar = layout(sel(24, 10, 620, 10), 720, 200, &vis, SecondRow::Number, ui);
        let mut num_state = base_state.clone();
        num_state.tool = Some(Tool::Number);
        num_state.size_kind = SizeKind::NumberSize;
        num_state.num_style_open = true;

        // 4) SecondRow::Text
        let text_bar = layout(sel(24, 10, 620, 10), 720, 200, &vis, SecondRow::Text, ui);
        let mut text_state = base_state.clone();
        text_state.tool = Some(Tool::Text);
        text_state.size_kind = SizeKind::FontSize;

        // 5) SecondRow::Blur (Mosaic + Slider)
        let blur_slider_bar = layout_ex(
            sel(24, 10, 620, 10),
            720,
            200,
            &shown_with_blur(&vis, SecondRow::Blur, BlurMode::Mosaic),
            ui,
        )
        .unwrap();
        let mut blur_slider_state = base_state.clone();
        blur_slider_state.tool = Some(Tool::Blur);
        blur_slider_state.blur_mode = BlurMode::Mosaic;
        blur_slider_state.blur_radius = 20.0;
        blur_slider_state.auto_mosaic_active = Some(AutoMosaicMode::Privacy);

        // 6) SecondRow::Blur (Solid + AutoBg + Colors) + open MoreMenu
        let blur_solid_bar = layout_ex(
            sel(24, 10, 620, 10),
            720,
            200,
            &shown_with_blur(&vis, SecondRow::Blur, BlurMode::Solid),
            ui,
        )
        .unwrap();
        let mut blur_solid_state = base_state.clone();
        blur_solid_state.tool = Some(Tool::Blur);
        blur_solid_state.blur_mode = BlurMode::Solid;
        blur_solid_state.blur_solid_auto_bg = true;
        blur_solid_state.auto_mosaic_busy = Some(AutoMosaicMode::Avatar);
        blur_solid_state.more_open = true;

        let dir = std::env::temp_dir().join("loupe-visual-qa");
        std::fs::create_dir_all(&dir).expect("创建 QA 目录");
        let sheet_w = 700u32;
        // 每个频带的 (toolbar_y, total_height) 留足弹出层空间，零裁切零重叠
        let y_positions = [20, 286, 404, 558, 666, 998];
        let sheet_h = 1104u32;
        let vw = sheet_w as i32;
        let vh = sheet_h as i32;

        for (name, bg, theme) in [
            ("loupe-toolbar-dark.png", [20, 20, 19, 255], crate::theme::Theme::Dark),
            (
                "loupe-toolbar-light.png",
                [232, 229, 222, 255],
                crate::theme::Theme::Light,
            ),
        ] {
            let mut pm = Pixmap::new(sheet_w, sheet_h).unwrap();
            pm.fill(tiny_skia::Color::from_rgba8(bg[0], bg[1], bg[2], bg[3]));
            let palette = crate::theme::palette(theme);
            let target_x = 24;

            // Band 1: Rect + open SizePopover
            let b1 = shift_toolbar(
                rect_bar.clone(),
                target_x - rect_bar.rect.x,
                y_positions[0] - rect_bar.rect.y,
            );
            draw(&mut pm, &b1, &rect_state, palette);
            let size_anchor = b1.action_rect(Action::SizePill).unwrap();
            let size_pop = SizePopover::open(SizeKind::LineWidth, size_anchor, b1.rect, vw, vh, ui);
            sizepop::render(&mut pm, &size_pop, rect_state.line_width, palette);

            // Band 2: Arrow + open ToolMenu(ArrowLine) above Row 1
            let b2 = shift_toolbar(
                arrow_bar.clone(),
                target_x - arrow_bar.rect.x,
                y_positions[1] - arrow_bar.rect.y,
            );
            draw(&mut pm, &b2, &arrow_state, palette);
            let arrow_anchor = b2.group_rect(ToolGroup::ArrowLine).unwrap();
            let tool_menu = ToolMenu::open(
                ToolGroup::ArrowLine,
                vec![
                    ToolMenuEntry {
                        icon: Icon::Arrow,
                        label: "箭头",
                        shortcut: "4".into(),
                        action: ToolMenuAction::Tool(Tool::Arrow),
                        active: true,
                    },
                    ToolMenuEntry {
                        icon: Icon::Line,
                        label: "直线 / 折线",
                        shortcut: "3".into(),
                        action: ToolMenuAction::Tool(Tool::Line),
                        active: false,
                    },
                    ToolMenuEntry {
                        icon: Icon::Loupe,
                        label: "放大镜",
                        shortcut: String::new(),
                        action: ToolMenuAction::Tool(Tool::Loupe),
                        active: false,
                    },
                ],
                arrow_anchor,
                b2.rect,
                vw,
                vh,
                ui,
            );
            toolmenu::render(&mut pm, &tool_menu, palette);

            // Band 3: SecondRow::Number + open NumberStylePopover below Row 2
            let b3 = shift_toolbar(
                num_bar.clone(),
                target_x - num_bar.rect.x,
                y_positions[2] - num_bar.rect.y,
            );
            draw(&mut pm, &b3, &num_state, palette);
            let num_anchor = b3.action_rect(Action::NumberStyleMenu).unwrap();
            let num_pop = NumberStylePopover::open(num_anchor, b3.rect, vw, vh, ui);
            numpop::render_style_popover(&mut pm, &num_pop, num_state.badge_mark, num_state.badge_style, palette);

            // Band 4: SecondRow::Text
            let b4 = shift_toolbar(
                text_bar.clone(),
                target_x - text_bar.rect.x,
                y_positions[3] - text_bar.rect.y,
            );
            draw(&mut pm, &b4, &text_state, palette);

            // Band 5: SecondRow::Blur (Mosaic + Slider)
            let b5 = shift_toolbar(
                blur_slider_bar.clone(),
                target_x - blur_slider_bar.rect.x,
                y_positions[4] - blur_slider_bar.rect.y,
            );
            draw(&mut pm, &b5, &blur_slider_state, palette);

            // Band 6: SecondRow::Blur (Solid) + open MoreMenu above Row 1
            let b6 = shift_toolbar(
                blur_solid_bar.clone(),
                target_x - blur_solid_bar.rect.x,
                y_positions[5] - blur_solid_bar.rect.y,
            );
            draw(&mut pm, &b6, &blur_solid_state, palette);
            let more_anchor = b6.action_rect(Action::MoreMenu).unwrap();
            let more_menu = MoreMenu::open(
                vec![
                    MoreMenuEntry {
                        icon: Icon::Translate,
                        label: "翻译选区文字",
                        shortcut: String::new(),
                        action: MoreAction::Translate,
                        active: false,
                    },
                    MoreMenuEntry {
                        icon: Icon::TableOcr,
                        label: "表格识别 TSV",
                        shortcut: "Shift+Q".into(),
                        action: MoreAction::TableOcr,
                        active: false,
                    },
                    MoreMenuEntry {
                        icon: Icon::Latex,
                        label: "LaTeX 公式识别",
                        shortcut: String::new(),
                        action: MoreAction::LatexFormula,
                        active: false,
                    },
                    MoreMenuEntry {
                        icon: Icon::DocMd,
                        label: "文档识别 Markdown",
                        shortcut: "Shift+E".into(),
                        action: MoreAction::DocMarkdown,
                        active: false,
                    },
                    MoreMenuEntry {
                        icon: Icon::QuickSave,
                        label: "快速保存",
                        shortcut: "Ctrl+Shift+S".into(),
                        action: MoreAction::QuickSave,
                        active: false,
                    },
                    MoreMenuEntry {
                        icon: Icon::Copy,
                        label: "复制 Markdown 图片",
                        shortcut: "Ctrl+Shift+C".into(),
                        action: MoreAction::CopyMdImage,
                        active: false,
                    },
                    MoreMenuEntry {
                        icon: Icon::Beautify,
                        label: "导出美化圆角",
                        shortcut: "B".into(),
                        action: MoreAction::ToggleBeautify,
                        active: true,
                    },
                ],
                more_anchor,
                b6.rect,
                vw,
                vh,
                ui,
            );
            moremenu::render(&mut pm, &more_menu, palette);

            let path = dir.join(name);
            std::fs::write(&path, pm.encode_png().expect("png")).expect("写入 dump");
            eprintln!("已输出 {path:?}");
        }
    }

    /// 人工视觉 QA：`cargo test toolbar_ocr_menu_visual_dump -- --ignored --nocapture`
    /// 输出深/浅双主题识字分裂按钮与 `OcrMenu` 下拉对比图（`loupe-toolbar-ocr-dark.png` 与 `loupe-toolbar-ocr-light.png`）。
    /// 支持用环境变量 `LOUPE_QA_DIR` 指定输出目录，默认写到 `%TEMP%\loupe-visual-qa\`。
    #[test]
    #[ignore]
    fn toolbar_ocr_menu_visual_dump() {
        use crate::translate::CloudOcrEngine;
        use ocrmenu::OcrMenu;
        use sizepop::SizeKind;

        let ui = base();
        let vis = all();
        let base_state = State {
            tool: None,
            last_shape: Tool::Rect,
            last_pen: Tool::Freehand,
            last_arrow_line: Tool::Arrow,
            color: 0,
            colors: crate::editor::DEFAULT_COLORS,
            gradient: crate::editor::Gradient::seed(crate::editor::DEFAULT_COLORS[0]),
            gradient_enabled: true,
            stroke_enabled: true,
            color_enabled: true,
            size_kind: SizeKind::LineWidth,
            line_width: 4.0,
            highlight_width: 24.0,
            loupe_zoom: 2.0,
            number_font_size: 18.0,
            next_serial: 1,
            filled: false,
            fill_enabled: true,
            line_style: crate::editor::LineStyle::Solid,
            line_shape: crate::editor::LineShape::Straight,
            arrow_style: crate::editor::ArrowStyle::Tapered,
            glow_opacity: crate::editor::DEFAULT_GLOW_OPACITY,
            erasing: false,
            line_enabled: true,
            line_open: false,
            can_undo: true,
            can_redo: false,
            font_family: std::sync::Arc::from("Microsoft YaHei UI"),
            bold: false,
            italic: false,
            text_card_bg: false,
            text_outlined: true,
            watermark_on: false,
            font_size: 24.0,
            font_open: false,
            hover: None,
            badge_mark: crate::editor::BadgeMark::Num,
            badge_style: crate::editor::BadgeStyle::FilledCircle,
            serial_format: crate::editor::SerialFormat::Arabic,
            badge_open: false,
            open_tool_group: None,
            more_open: false,
            size_pop_open: false,
            num_style_open: false,
            num_format_open: false,
            ocr_engine: CloudOcrEngine::Local,
            ocr_direct_cloud: false,
            ocr_menu_open: false,
            blur_mode: BlurMode::Mosaic,
            blur_brush: false,
            blur_radius: 18.0,
            blur_solid_auto_bg: false,
            auto_mosaic_active: None,
            auto_mosaic_busy: None,
            auto_mosaic_feedback: None,
        };

        let bar = layout(sel(24, 10, 620, 10), 760, 260, &vis, SecondRow::None, ui);
        let sheet_w = (bar.first.w + 48).max(740) as u32;
        let sheet_h = 264u32;
        let vw = sheet_w as i32;
        let vh = sheet_h as i32;
        let target_x = (vw - bar.first.w) / 2;

        let dir = std::env::var_os("LOUPE_QA_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("loupe-visual-qa"));
        std::fs::create_dir_all(&dir).expect("创建 QA 目录");

        for (name, bg, theme) in [
            (
                "loupe-toolbar-ocr-dark.png",
                [20, 20, 19, 255],
                crate::theme::Theme::Dark,
            ),
            (
                "loupe-toolbar-ocr-light.png",
                [232, 229, 222, 255],
                crate::theme::Theme::Light,
            ),
        ] {
            let mut pm = Pixmap::new(sheet_w, sheet_h).unwrap();
            pm.fill(tiny_skia::Color::from_rgba8(bg[0], bg[1], bg[2], bg[3]));
            let palette = crate::theme::palette(theme);

            // 上栏: 云端直通激活态 (暖陶土 5px 指示点 + 无菜单静息态, 悬停分裂下三角)
            let b_top = shift_toolbar(bar.clone(), target_x - bar.rect.x, 22 - bar.rect.y);
            let mut state_top = base_state.clone();
            state_top.ocr_engine = CloudOcrEngine::MistralOcr;
            state_top.ocr_direct_cloud = true;
            state_top.hover = Some(Action::OcrMenu);
            draw(&mut pm, &b_top, &state_top, palette);

            // 下栏: 云端直通激活态 + 展开 OcrMenu (Mistral 激活、本地悬停、视觉模型未配置置灰)
            let b_bot = shift_toolbar(bar.clone(), target_x - bar.rect.x, 204 - bar.rect.y);
            let mut state_bot = base_state.clone();
            state_bot.ocr_engine = CloudOcrEngine::MistralOcr;
            state_bot.ocr_direct_cloud = true;
            state_bot.ocr_menu_open = true;
            draw(&mut pm, &b_bot, &state_bot, palette);

            let ocr_anchor = b_bot.ocr_group_rect().unwrap();
            let entries = OcrMenu::build_entries(CloudOcrEngine::MistralOcr, true, true, false);
            let mut menu = OcrMenu::open(entries, ocr_anchor, b_bot.rect, vw, vh, ui);
            let r0 = menu.row_rect(0);
            menu.hover_at(r0.x + 12, r0.y + r0.h / 2);
            ocrmenu::render(&mut pm, &menu, palette);

            let path = dir.join(name);
            std::fs::write(&path, pm.encode_png().expect("png")).expect("写入 dump");
            eprintln!("已输出 {path:?}");
        }
    }
}
