// SPDX-License-Identifier: GPL-3.0-only
//! 覆盖层启动参数：均为配置快照，
//! 打包传入覆盖层线程，避开 `new` / `run` 的长参数列表。
//! 从 `overlay::mod` 拆出，控制单文件规模；`mod.rs` 原样转出，外部引用不变。

use tiny_skia::Pixmap;

use crate::theme::Palette;

/// 覆盖层启动参数。
pub struct OverlayOpts {
    pub palette: &'static Palette,
    pub tool_keys: crate::settings::ToolKeys,
    /// 长截图键（默认 S，设置面板可改）。
    pub longshot_key: u32,
    /// 全屏键（默认 F）：光标所在显示器的整屏作为选区。
    pub fullscreen_key: u32,
    /// 上次区域键（默认 R）：复用上次框选区域。
    pub last_area_key: u32,
    /// 保存（另存为对话框）键（默认 Ctrl+S）。
    pub save_key: u32,
    /// 保存键修饰键位标志。
    pub save_modifiers: u32,
    /// 快速保存键（默认 Alt+S）。
    pub quick_save_key: u32,
    /// 快速保存键修饰键位标志。
    pub quick_save_modifiers: u32,
    /// 快速保存配置：模板 / 格式 / 同名策略 / 通知与剪贴板开关。
    pub quick_save: crate::settings::QuickSaveConfig,
    /// 工具栏可见性：逐元素显隐，纯视觉偏好（隐藏 ≠ 禁用）。
    pub visibility: crate::settings::ToolbarConfig,
    /// 有未保存标注时取消先确认（设置项）。
    pub confirm_cancel: bool,
    /// 贴图键（默认 F3，设置面板可改；：可为鼠标键）。
    pub pin_key: u32,
    pub pin_modifiers: u32,
    /// 再次截图键（默认 Shift+F1）：截图期间按下，当前画面作新底图重新框选。
    pub recapture_key: u32,
    /// 再次截图键修饰键位标志。
    pub recapture_modifiers: u32,
    /// 双击选区空白的动作：复制或贴图。截图会话内不变，改设置后再截图生效。
    pub double_click: crate::settings::DoubleClickAction,
    /// 识别文字并复制之后，是否再把文字贴到屏幕。
    pub ocr_after_copy: crate::settings::OcrAfterCopy,
    pub beautify_enabled: bool,
    /// 窗口吸附：悬停高亮光标下的窗口矩形，单击即选中。
    pub window_snap: bool,
    /// 控件级捕捉（二级）：在整窗吸附上再下钻到 UIA 子控件。
    pub control_snap: bool,
    /// 色块颜色：2 个纯色，来自配置，缺省为红 / 橙黄。
    pub colors: [[u8; 4]; crate::editor::SOLID_COUNT],
    /// 上次选中的色块下标（含渐变色块，0..SWATCH_COUNT）：下次截图沿用。
    pub color_index: usize,
    /// 当前线型：来自配置，缺省为实线。
    pub line_style: crate::editor::LineStyle,
    /// 当前箭头样式：来自配置，缺省为实心三角。
    pub arrow_style: crate::editor::ArrowStyle,
    /// 聚光灯背景暗化透明度百分比（15..=90，默认 70%）。
    pub glow_opacity: u8,
    /// 新建徽标的形态：来自配置，缺省为自动编号。
    pub badge_mark: crate::editor::BadgeMark,
    /// 保存偏好：文件名模板、上次格式与上次目录。
    pub save: crate::settings::SavePrefs,
    /// 界面缩放。
    pub ui_scale: crate::settings::UiScale,
    pub shot_history: crate::output::history::SessionHistory,
    /// 贴图编辑模式：以贴图显示像素为底图、选区锁定为内容矩形，完成写回贴图。
    pub pin_edit: Option<PinEdit>,
    /// 录屏选区模式：确认选区后直接切入录屏控制条。
    pub pick_record: bool,
    /// Agent 框选确认后交回烘焙像素。
    pub(crate) agent_pick: Option<crate::agent::PickSender>,
    /// 抓屏前检测到的外部防截屏保护窗口（虚拟屏幕物理坐标，默认空）。
    pub protected_windows: Vec<crate::capture::protected::ProtectedWindow>,
}

/// 贴图编辑模式的启动参数。
pub struct PinEdit {
    pub private: bool,
    /// 贴图或长图可见视口在覆盖层坐标中的矩形（= 屏幕矩形 − 抓屏原点）。
    /// 当 `pixels` 的宽或高大于 `rect.(2, 3)` 时，自动启用 1:1 可滚动标注视口。
    pub rect: (i32, i32, u32, u32),
    /// 完整 1:1 原始分辨率像素（straight RGBA）。
    pub pixels: Pixmap,
    /// 目标贴图窗口句柄（跨线程传原生值；0 表示长截图 / 独立图像标注）。
    pub target: usize,
    /// 初始滚动偏移（像素，如从超长贴图当前阅读位置无缝切入编辑）。
    pub initial_scroll: (i32, i32),
    /// 独立图像编辑输出模式：工具栏开放复制 / 保存 / 快速保存 / 贴图 / 关闭（隐藏长截图 / 录屏 / 识字）。
    pub standalone_outputs: bool,
}
