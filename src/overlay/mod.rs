// SPDX-License-Identifier: GPL-3.0-only
//! 覆盖层：覆盖整个虚拟屏幕的无边框置顶窗口，
//! 冻结画面 + 选区暗化（预生成暗图 + 选区回贴原图），支持框选、移动与八向缩放。
//! 选区确认后进入标注模式：工具栏切换工具与样式，在选区内拖拽即绘制标注。
//! ****：框选完成后默认是「移动选区」态（`Mode::Move`）——拖选区内空白平移选区、拖对象移动该对象，
//! 标注跟着一起走；显式选工具（工具栏 / 数字键）后才进入绘制态（`Mode::Draw`）。
//!
//! 文件分工：`wndproc` 消息分发、`setup` 窗口创建、`geometry` 矩形运算、`surface` 像素缓冲与上屏、
//! `cursor` 光标、`selection` 脏区重绘、`interaction` 鼠标交互、`pick` 对象选中与控制柄、
//! `objedit` 对象手柄与拖动缩放、`wheel` 滚轮调属性、`font` 字体设置与字体面板、`annotate` 标注与输出、
//! `delete` 选中对象的单独删除、`toolbar` 工具栏、`ui` 按显示器 DPI 的界面缩放、`opts` 启动参数、`recapture` 再次截图。
//! 按下优先级见 `pick::pick_target`：手柄 > 曲线控制柄 > 选区手柄
//! > 空格移动选区 > （移动态）对象 / 选区平移 > Ctrl + 对象 > 选中对象框边 > 对象内部（绘制）> 空白绘制。

mod agent_pick;
mod annotate;
mod badgemenu;
pub(crate) mod barkit;
mod blur_bar;
mod cancel_hint;
mod control;
mod cursor;
mod cursor_capture;
mod delete;
pub(crate) mod edit_scroll;
mod fade;
mod font;
pub(crate) mod geometry;
mod history;
mod ime;
mod init;
mod interaction;
pub(crate) mod irregular;
mod linemenu;
mod magnifier;
mod number_edit;
mod objedit;
mod ocr_view;
mod opts;
mod pick;
mod pin_edit;
mod popovers;
mod quick_export;
mod quicksave;
pub(crate) use quicksave::Completion;
mod quickselect;
mod recapture;
mod repeat;
mod run;
mod selection;
mod series;
mod setup;
pub(crate) mod shape;
mod snap;
pub(crate) mod surface;
mod text_edit_state;
mod textinput;
mod toast;
pub(crate) mod toolbar;
pub(crate) mod ui;
mod uia;
mod wheel;
mod wndproc;

pub(crate) use snap::{dwm_frame_rect, is_cloaked};

use tiny_skia::Pixmap;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::{HBITMAP, HDC};
use windows::Win32::UI::Input::Ime::HIMC;

use crate::capture::CapturedScreen;
use crate::editor::{Document, Mode, Object, Point};
use crate::theme::Palette;

use geometry::SelRect;
use interaction::{Drag, Phase};
use text_edit_state::TextEdit;

/// 覆盖层运行结果（长截图视口选取复用）。#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayResult {
    /// 截图完成（已复制/保存/贴图）。
    Done,
    /// 用户取消。
    Cancelled,
    /// 长截图视口选取完成：屏幕坐标 (x, y, w, h)。
    Viewport((i32, i32, u32, u32)),
    /// 录屏区域选取完成：屏幕坐标 (x, y, w, h)。
    Record((i32, i32, u32, u32)),
}

/// 覆盖层运行时状态（完整实现分散在各子模块的 `impl Overlay` 中）。
pub struct Overlay {
    pub capture: CapturedScreen,
    pub original: Pixmap,
    pub dimmed: Pixmap,
    pub display: Pixmap,
    /// 首帧标记：首帧 `display` 已是暗图，跳过回贴（性能）。
    pub first_paint: bool,
    /// 当前主题调色板（截图开始时由设置解析）。
    pub palette: &'static Palette,
    /// 界面缩放配置（`Auto` 时在混合 DPI 多屏间动态重算 `self.ui`）。
    ui_scale: crate::settings::UiScale,
    /// 当前 `self.ui` 对应的显示器虚拟屏范围缓存 `(left, top, right, bottom)`。
    ui_monitor_rect: Option<(i32, i32, i32, i32)>,
    /// 界面缩放（按光标 / 选区所在显示器 DPI）：工具栏、手柄、尺寸提示与光标随之缩放。
    pub ui: ui::Ui,
    pub selection: Option<SelRect>,
    /// 当前选区采集模式（矩形 / 自由套索 / 多边形 / 多窗口组合）。
    capture_mode: irregular::CaptureMode,
    /// 已确认选区的不规则或组合窗口透明掩码（矩形选区为 `None`）。
    irregular_mask: Option<irregular::IrregularMask>,
    /// 拖拽选区边框 / 平移期间保存的原始掩码快照（防止逐帧重映射累积舍入漂移）。
    drag_orig_mask: Option<irregular::IrregularMask>,
    /// 自由套索采集中的画布点轨迹。
    lasso_pts: Vec<(f32, f32)>,
    /// 是否正在按住左键绘制自由套索。
    lasso_dragging: bool,
    /// 多边形采集中的已确认顶点列表。
    poly_pts: Vec<(f32, f32)>,
    /// 多边形采集中的当前光标悬停点（用于实时橡皮筋预览与起点闭合吸附）。
    poly_hover: Option<(f32, f32)>,
    /// 多窗口组合预选列表 `(HWND, 画布矩形)`，按选中顺序编号 1..N。
    multi_windows: Vec<(isize, SelRect)>,
    /// 顶部居中选区模式胶囊的当前布局缓存。
    mode_pill: Option<irregular::ModePillLayout>,
    /// 顶部模式胶囊当前悬停段。
    mode_pill_hover: Option<irregular::ModePillHit>,
    phase: Phase,
    drag: Option<Drag>,
    /// 标注文档（对象列表 + 撤销/重做）。
    doc: Document,
    /// 当前交互模式：`Move` = 平移选区 / 移动对象，`Draw(t)` = 用 t 画新标注。
    /// 开局为 `Move`（贴图编辑模式例外，选区锁定，直接进绘制态），
    /// 不再记忆上次工具（没有“上次工具”这件事）。
    mode: Mode,
    /// 形状组（矩形 / 椭圆 / 聚光灯）最近使用的具体形状，点击第一行形状入口时沿用。
    last_shape: crate::editor::Tool,
    /// 画笔组（画笔 / 荧光笔）最近使用的具体工具。
    last_pen: crate::editor::Tool,
    /// 箭头直线组（箭头 / 直线 / 放大镜）最近使用的具体工具。
    last_arrow_line: crate::editor::Tool,
    /// 双击选区空白的动作（设置面板「通用」页）：复制或贴图。
    double_click: crate::settings::DoubleClickAction,
    ocr_after_copy: crate::settings::OcrAfterCopy,
    /// 窗口吸附：悬停高亮光标下的窗口矩形，单击即选中。
    window_snap: bool,
    /// 吸附运行态：候选矩形 / 候选窗口句柄 / 按下待定。
    snap: snap::Snap,
    /// 控件级捕捉（二级）：在整窗吸附上再下钻到 UIA 子控件。
    control_snap: bool,
    /// 控件级捕捉的运行态（worker 线程 / 请求代次 / 熔断）。
    uia: uia::Uia,
    /// 淡入进度（帧数，`fade::STEPS` 即完成）：一次性定时器链的状态（`fade`）。
    fade_step: u32,
    /// 工具切换键配置（数字键 1-5 切换标注工具）。
    tool_keys: crate::settings::ToolKeys,
    /// 长截图键（覆盖层内按下，默认 S；设置面板可改）。
    longshot_key: u32,
    /// 全屏键（默认 F）：光标所在显示器的整屏作为选区，仅无选区时生效。
    fullscreen_key: u32,
    /// 上次区域键（默认 R）：复用本次运行的上次框选区域，仅无选区时生效。
    last_area_key: u32,
    /// 保存 / 快速保存的运行时状态：键位、配置、在途与轻提示。
    quick: quicksave::QuickSave,
    /// 工具栏可见性：逐元素显隐；隐藏的工具 / 按钮不绘制，但快捷键与输出行为照旧。
    visibility: crate::settings::ToolbarConfig,
    /// 有未保存标注时取消先确认（设置项）。
    confirm_cancel: bool,
    /// 二次确认「待命」状态：上次触发退出的键与时刻。
    cancel_arm: Option<(u32, std::time::Instant)>,
    /// 已弹出的二次确认提示。
    cancel_hint: Option<cancel_hint::CancelHint>,
    /// 贴图键（覆盖层内按下贴选区，默认 F3；设置面板可改）。
    pin_key: u32,
    pin_modifiers: u32,
    /// 保存偏好：文件名模板、上次格式与上次目录。
    save: crate::settings::SavePrefs,
    /// 当前色块下标（0..SWATCH_COUNT）：`SOLID_COUNT` 及以上是渐变色块。
    color_index: usize,
    /// 纯色块颜色：初值来自配置，双击色块取色改写。
    colors: [[u8; 4]; crate::editor::SOLID_COUNT],
    /// 下一笔将用的渐变：每落笔 / 换工具推一套，只存运行时（不写配置）。
    gradient: crate::editor::Gradient,
    /// 渐变的基准色（首次进入渐变模式时的纯色块）与已推进的套数。
    /// 用「基准 + 计数」生成而不是拿上一套终点当起点：后者经 u8 往返会逐套漂，步长越走越小。
    gradient_base: [u8; 4],
    gradient_count: u32,
    /// 新建对象的默认线宽（滚轮 / 二级工具栏可连续调整）。
    line_width: f32,
    /// 新建自由画笔荧光笔的默认宽度（8.0..=64.0，默认 24.0）。
    highlight_width: f32,
    /// 当前标注不透明度（0.15..=1.0，默认 1.0，Ctrl+滚轮可调）。
    opacity: f32,
    /// 当前线型：新建对象用它，切换时同时作用于选中对象。
    line_style: crate::editor::LineStyle,
    /// 直线工具形态子模式：直线 / 波浪线 / 折线。
    line_shape: crate::editor::LineShape,
    /// 折线多顶点连续绘制中标记。
    polyline_drawing: bool,
    /// 荧光笔自由画笔涂抹子模式（或按住 Shift 临时触发）。
    highlight_brush: bool,
    /// 当前箭头外观样式：新建箭头用它，切换时同时作用于选中箭头。
    arrow_style: crate::editor::ArrowStyle,
    /// 聚光灯背景暗化透明度百分比（15..=90，默认 70%）。
    glow_opacity: u8,
    /// 橡皮擦按住拖动中及本笔是否擦除过对象（用于单步撤销提交）。
    erasing: bool,
    erased_any: bool,
    /// 新建模糊对象的默认半径 / 马赛克块尺寸。
    blur_radius: f32,
    /// 新建模糊对象的子模式：像素 / 菱形 / 六边形 / 毛玻璃 / 高斯 / 纯色 / 智能擦除。
    blur_mode: crate::editor::BlurMode,
    /// 纯色遮盖是否自动采样周边底色（一键抹平）。
    blur_solid_auto_bg: bool,
    /// 模糊工具是否使用自由画笔涂抹子模式（false = 矩形框选［默认］，true = 自由画笔）。
    blur_brush: bool,
    /// 用户把工具栏从自动位置拖开的偏移；选区移动或缩放时工具栏带着它跟随。
    bar_offset: (i32, i32),
    /// 正在拖动工具栏：(按下点, 按下时的偏移)。
    bar_drag: Option<((i32, i32), (i32, i32))>,
    /// 正在拖动模糊第二行强度滑条：(滑条矩形, 初始强度, 是否已开启撤销快照)。
    blur_slider_drag: Option<(geometry::SelRect, f32, bool)>,
    /// 后台本地离线智能打码任务及反馈状态。
    auto_mosaic: Option<blur_bar::AutoMosaicPending>,
    /// 当前选区的离线识别缓存（隐私 / 头像人脸 / 全文），同选区切模式零重跑 OCR。
    smart_mask_cache: Option<blur_bar::SmartMaskCache>,
    /// 当前激活的交互式智能打码会话（支持细框高亮、逐块点选开关与样式/强度/颜色实时秒切）。
    smart_mask: Option<blur_bar::SmartMaskSession>,
    /// 候选框按下待定（未拖出阈值松手即切换开关，拖出阈值转为手动绘制打码）。
    pending_cand_toggle: Option<(i32, i32, usize)>,
    /// 最近手绘提交的模糊/马赛克对象索引（无选中时切模式/滑条也能即时联动）。
    last_blur_obj: Option<usize>,
    /// 新建标注放大镜对象的默认放大倍率（1.5..=4.0，默认 2.0）。
    loupe_zoom: f32,
    /// 新建文本对象的默认字号（滚轮 / 第二行可调）。
    font_size: f32,
    /// 新建序号标记的默认字号（滚轮可调；徽标圆随字号缩放）。
    number_font_size: f32,
    /// 新建徽标的形态：数字编号 / 对勾 / 叉号，跨截图记忆。
    badge_mark: crate::editor::BadgeMark,
    /// 新建序号徽标外观样式（5 种）。
    badge_style: crate::editor::BadgeStyle,
    /// 新建序号格式（1/A/a/I/一）。
    serial_format: crate::editor::SerialFormat,
    /// Z / X 键手动调整的下一序号值（新建一次后自动顺延递增）。
    next_number_override: Option<u32>,
    /// 正在拖动尺寸弹出条滑条：(参数类别, 初始值, 是否已开启撤销快照)。
    size_slider_drag: Option<(toolbar::sizepop::SizeKind, f32, bool)>,
    /// 当前唯一展开中的覆盖层浮层（10 种工具栏下拉 / 滑条 / 取色 / 字体面板统一互斥）。
    popover: Option<popovers::ActivePopover>,
    /// 新建文本对象的默认字体族、粗体、斜体、底框与描边（第二行工具栏可改）。
    font_family: std::sync::Arc<str>,
    bold: bool,
    italic: bool,
    text_card_bg: bool,
    text_outlined: bool,
    /// 截图导出美化配置（圆角 0..=100 + 柔和阴影 + 暖底留白，B 键切换）。
    beautify: crate::render::beautify::BeautifyConfig,
    /// 三分法构图参考线开关（G 键切换，仅屏幕显示不烘焙）。
    show_grid: bool,
    /// 相对选区左上角坐标开关（P 键切换）。
    relative_coords: bool,
    /// 打开覆盖层前捕获的实时鼠标指针精灵。
    captured_cursor: Option<cursor_capture::CapturedCursor>,
    /// 是否将捕获的鼠标指针合成到画面与导出图（反引号键切换）。
    show_cursor: bool,
    /// 仅在覆盖层存活期间持有截图历史的解码缓存。
    history: crate::output::history::SessionHistory,
    /// 历史截图切换前保留的本次实时截屏原图。
    history_live: Option<history::LiveFrame>,
    frame_id: u64,
    private: bool,
    series: series::Series,
    // 预览可以叠在桌面上，导出必须使用未合成的像素。
    edit_source: Option<Pixmap>,
    /// 当前回溯到的历史截图下标（None = 当前截图，Some(0) = 最近一条历史）。
    history_idx: Option<usize>,
    /// 多选区历史环形缓冲当前游标（R / Shift+R 切换）。
    region_hist_idx: Option<usize>,
    /// 非阻塞轻提示（导出成功 / 吸色 / 开关反馈，不影响交互）。
    notice_toast: Option<toast::Toast>,
    /// 抓屏前采集的外部防截屏保护窗口（已转换到覆盖层画布坐标）。
    protected_windows: Vec<crate::capture::protected::ProtectedWindow>,
    /// 当前激活的防截屏保护提示文案（`None` 表示无需提示）。
    active_protected_hint: Option<String>,
    /// 当前防截屏保护提示胶囊在画布中的外框（用于精准脏区擦除与零残影重绘）。
    active_protected_rect: Option<SelRect>,
    /// 最近一次光标在画布内的位置（选区变动时用于定位光标所在显示器）。
    protected_cursor: Option<(i32, i32)>,
    /// 光标所在显示器的虚拟屏幕矩形缓存 `(left, top, right, bottom)`，同屏移动免系统调用。
    protected_monitor_rect: Option<(i32, i32, i32, i32)>,
    /// 在途快捷 OCR 导出（Shift+Q 表格 TSV / Shift+E 文档 Markdown）。
    quick_ocr: Option<quick_export::QuickOcrPending>,
    /// 取色拖动中是否已为选中对象开启撤销快照（按下时 `doc.begin`，松手归档）。
    color_edit: bool,
    /// 取色拖动开始时选中对象的颜色（判断松手时是否真的变化）。
    color_edit_before: Option<[u8; 4]>,
    filled: bool,
    /// 正在拖拽、尚未提交的标注对象。
    draft: Option<Object>,
    reversed_draft: bool,
    /// 按下但还没决定是「画」还是「选中」的点击：对象内部与选区内空白都先记一笔。
    pending_click: Option<interaction::PendingClick>,
    /// 上次左键按下是否启动了选区内空白绘制（双击完成截图判据）。
    /// 不用 `draft.is_some()`：双击第一击的草稿会在弹起时被提交/丢弃。
    pub down_started_draw: bool,
    /// 当前选中的对象索引；控制柄仅在选中时显示。
    selected: Option<usize>,
    /// 正在拖动的曲线控制柄：(控制点索引, 按下时的坐标)。
    ctrl_drag: Option<(usize, Point)>,
    /// 正在拖动的选中对象（移动/缩放）。
    obj_drag: Option<objedit::ObjDrag>,
    /// 选区是否锁定（贴图编辑模式）：禁止移动 / 缩放选区。
    locked_selection: bool,
    /// 独立图像标注模式（长截图「标注」入口）：工具栏与快捷键开放复制 / 保存 / 快速保存 / 贴图 / 关闭。
    standalone_edit: bool,
    /// 贴图编辑目标句柄：完成时随结果回带给主线程写回贴图。
    pin_edit_target: Option<usize>,
    /// 超长/超宽图 1:1 可滚动视口运行态（原图完整落入屏内时为 `None`）。
    edit_scroll: Option<edit_scroll::EditScroll>,
    /// 最近一次鼠标事件在覆盖层客户区中的坐标（用于滚轮边滚边画与边缘自动滚动同步拖拽终点）。
    last_cursor: (i32, i32),
    wheel_remainder: (bool, bool, i32),
    /// 文本输入中状态。
    text_edit: Option<TextEdit>,
    /// 当前工具栏布局（选区存在时才有）。
    bar: Option<toolbar::Toolbar>,
    /// 悬浮提示状态：悬停目标、延迟定时器与已弹气泡。
    tip: toolbar::tip::Tip,
    /// 像素放大镜与取色器（选区前 / 拖拽调边期间跟随光标）。
    magnifier: magnifier::Magnifier,
    /// 原位离线 OCR 选字模式状态。
    ocr: Option<ocr_view::OverlayOcr>,
    pub hwnd: HWND,
    /// 禁用输入法前的 IME 上下文（截图期间禁用，文本输入时恢复）。
    ime_old: HIMC,
    /// `ime_old` 是否由本覆盖层通过 `ImmCreateContext` 自建（销毁时负责 `ImmDestroyContext`）。
    ime_owned: bool,
    /// 主消息窗口句柄（贴图载荷/exel 完成后通知用）。
    pub main_hwnd: HWND,
    pub cancelled: bool,
    /// 长截图触发：工具栏按钮 / 长截图键设置屏幕坐标选区，随后覆盖层关闭。
    pub viewport: Option<(i32, i32, u32, u32)>,
    /// 录屏区域触发：选中区域后直接进入原生录屏（GIF / WebP / MP4）。
    pub record_viewport: Option<(i32, i32, u32, u32)>,
    /// 是否以「框选即录屏」模式打开。
    pick_record: bool,
    agent_pick: Option<crate::agent::PickSender>,
    /// 上屏用内存 DC（持有 DIB section，BGRA 像素直接写入 dib_bits）。
    mem_dc: HDC,
    /// DIB section 位图句柄。
    dib_bmp: HBITMAP,
    /// DIB section 像素指针（BGRA，top-down）。
    dib_bits: *mut u8,
    /// `WM_MOUSEMOVE` 期间暂存的脏矩形合批缓冲（避免同帧吸附与放大镜各自整套重绘并上屏）。
    repaint_batch: Option<Vec<SelRect>>,
}

/// 覆盖层启动参数：见 `opts`。
pub use opts::{OverlayOpts, PinEdit};
/// 主循环（`run` 与无损贴图重编辑 `run_pin_edit_with_doc`）拆到 `run` 子模块，保持单文件规模。
pub use run::{run, run_pin_edit_with_doc};
