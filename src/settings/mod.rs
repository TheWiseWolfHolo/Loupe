// SPDX-License-Identifier: GPL-3.0-only
//! 配置：`%APPDATA%\loupe\config.toml`，缺失或损坏时回退默认值。

pub mod config_dlg;
mod config_file;
pub mod dpapi;
pub mod hotkey;
pub mod panel;
pub mod quick_save;
pub mod toolbar;
pub mod tuning;

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub use hotkey::{HotkeyConfig, ToolKeys, UNBOUND};
pub use quick_save::{ExistingFile, QuickSaveConfig, SaveFormat};
pub use toolbar::{GroupState, ToolbarConfig, ToolbarGroup, ToolbarSlot};

/// 双击选区空白的动作（设置面板「通用」页）。
/// 默认复制（= 加这个开关之前的行为）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum DoubleClickAction {
    /// 复制选区并关闭覆盖层（`DoubleClickAction::default()`）。
    #[default]
    #[serde(rename = "copy")]
    Copy,
    /// 把选区贴到屏幕（与贴图键 `Ctrl+2` 同一条路径）。
    #[serde(rename = "pin")]
    Pin,
}

/// 主题设置：跟随系统 / 浅色 / 深色。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ThemeSetting {
    #[default]
    #[serde(rename = "follow")]
    Follow,
    #[serde(rename = "light")]
    Light,
    #[serde(rename = "dark")]
    Dark,
}

/// 双击贴图窗口的动作：默认折叠/展开缩略图卡片，也可设为关闭贴图。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum PinDoubleClick {
    /// 切换 72×72 缩略图折叠与展开（默认）。
    #[default]
    #[serde(rename = "thumbnail")]
    Thumbnail,
    /// 直接关闭贴图窗口。
    #[serde(rename = "close")]
    Close,
}

/// 截图里识别文字并复制之后做什么。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum OcrAfterCopy {
    /// 文字进剪贴板后直接退出截图（默认）。
    #[default]
    #[serde(rename = "close")]
    Close,
    /// 退出截图，并把复制的文字贴到屏幕上，方便核对识别结果。
    #[serde(rename = "pin_text")]
    PinText,
    /// 复制文字后留在 OCR 选区视图，不关闭截图。
    #[serde(rename = "stay")]
    Stay,
}

/// 托盘左键单击动作（默认立即截图，可选截图并贴图）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum TrayLeftAction {
    /// 左键单击托盘直接开始截图（默认）。
    #[default]
    #[serde(rename = "capture")]
    Capture,
    /// 左键单击托盘进入截图，且默认双击直接贴图。
    #[serde(rename = "capture_and_pin")]
    CaptureAndPin,
}

/// 贴图初始位置：编辑器内贴选区时显示在截图原位置或屏幕中央；
/// 剪贴板贴图无「原位置」，始终居中。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum PinPosition {
    /// 在截图选区原位置显示（默认）。
    #[default]
    #[serde(rename = "original")]
    Original,
    /// 在虚拟屏中央显示。
    #[serde(rename = "center")]
    Center,
}

/// 保存文件名模板：保存对话框预填的文件名，可在设置面板选择。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum NameStyle {
    /// `loupe-20241231-235959`（日期 + 时间，默认）。
    #[default]
    #[serde(rename = "datetime")]
    DateTime,
    /// `1735689599123`（Unix 毫秒时间戳）。
    #[serde(rename = "timestamp")]
    Timestamp,
    /// `loupe-20241231`（仅日期）。
    #[serde(rename = "date")]
    Date,
}

impl NameStyle {
    pub fn title(self) -> &'static str {
        match self {
            NameStyle::DateTime => "日期 + 时间",
            NameStyle::Timestamp => "时间戳（Unix 毫秒）",
            NameStyle::Date => "仅日期",
        }
    }
}

/// 覆盖层界面缩放：自动 / 固定百分比。
/// 只影响截图工具栏、手柄、尺寸提示与光标，不影响标注内容（线宽、字号）与导出结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum UiScale {
    /// 按显示器 DPI 与物理分辨率自动（默认）。
    #[default]
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "100")]
    P100,
    #[serde(rename = "125")]
    P125,
    #[serde(rename = "150")]
    P150,
    #[serde(rename = "175")]
    P175,
    #[serde(rename = "200")]
    P200,
}

impl UiScale {
    pub const ALL: [UiScale; 6] = [
        UiScale::Auto,
        UiScale::P100,
        UiScale::P125,
        UiScale::P150,
        UiScale::P175,
        UiScale::P200,
    ];

    /// 设置面板行标签。
    pub fn title(self) -> &'static str {
        match self {
            UiScale::Auto => "界面缩放·自动",
            UiScale::P100 => "界面缩放·100%",
            UiScale::P125 => "界面缩放·125%",
            UiScale::P150 => "界面缩放·150%",
            UiScale::P175 => "界面缩放·175%",
            UiScale::P200 => "界面缩放·200%",
        }
    }

    /// 固定倍率；`Auto` 返回 None（由 `Ui::resolve` 按显示器算）。
    pub fn factor(self) -> Option<f32> {
        match self {
            UiScale::Auto => None,
            UiScale::P100 => Some(1.0),
            UiScale::P125 => Some(1.25),
            UiScale::P150 => Some(1.5),
            UiScale::P175 => Some(1.75),
            UiScale::P200 => Some(2.0),
        }
    }
}

/// 保存相关运行时偏好：文件名模板 + 上次格式 + 上次目录。
/// 截图开始时从配置快照后传入覆盖层线程（`HWND` 不可跨线程，值可以）。
#[derive(Debug, Clone, Default)]
pub struct SavePrefs {
    /// 保存文件名模板。
    pub name_style: NameStyle,
    /// 快速保存的文件名模板：另存为对话框的文件名预填也从它取。
    pub name_template: Option<String>,
    /// 上次保存的格式扩展名（下次对话框默认选中该格式）。
    pub last_ext: Option<String>,
    /// 上次保存的目录（下次对话框初始位置；目录已不存在时回退默认目录）。
    pub last_dir: Option<String>,
}

/// 默认纯色块（红 / 橙黄）。
fn default_swatches() -> [[u8; 4]; crate::editor::SOLID_COUNT] {
    crate::editor::DEFAULT_COLORS
}

fn default_glow_opacity() -> u8 {
    crate::editor::DEFAULT_GLOW_OPACITY
}

/// 录屏音轨默认增益（1.0 = 原始音量，有效范围 0.0..=2.0）。
pub const DEFAULT_RECORD_GAIN: f32 = 1.0;
/// 录屏音轨增益最小值（0.0 = 静音）。
pub const MIN_RECORD_GAIN: f32 = 0.0;
/// 录屏音轨增益最大值（2.0 = 200%）。
pub const MAX_RECORD_GAIN: f32 = 2.0;

fn default_record_gain() -> f32 {
    DEFAULT_RECORD_GAIN
}

fn default_true() -> bool {
    true
}

/// 将录屏音轨增益钳制到 `0.0..=2.0`（非有限值回退 `1.0`）。
pub fn clamp_record_gain(gain: f32) -> f32 {
    if gain.is_finite() {
        gain.clamp(MIN_RECORD_GAIN, MAX_RECORD_GAIN)
    } else {
        DEFAULT_RECORD_GAIN
    }
}

/// 兼容旧配置：旧格式是 5 个纯色，新格式是 2 个。
fn de_swatches<'de, D>(d: D) -> Result<[[u8; 4]; crate::editor::SOLID_COUNT], D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw: Vec<[u8; 4]> = Vec::deserialize(d)?;
    Ok(migrate_swatches(raw))
}

/// 纯色块迁移：旧 5 项（白 / 红 / 橙 / 绿 / 蓝）取第 2、3 项（红 / 橙黄），
/// 新格式原样取两项；样本不足时用默认值。
fn migrate_swatches(raw: Vec<[u8; 4]>) -> [[u8; 4]; crate::editor::SOLID_COUNT] {
    match raw.len() {
        2 => [raw[0], raw[1]],
        n if n >= 3 => [raw[1], raw[2]],
        _ => crate::editor::DEFAULT_COLORS,
    }
}

/// 根配置。所有字段带默认值，旧配置文件缺字段时自动补齐。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// 开机自启开关。实际生效状态以注册表 Run 键 + StartupApproved 为准。
    pub auto_start: bool,
    /// 界面语言（一期仅 zh-CN，预留 i18n）。
    pub language: String,
    pub theme: ThemeSetting,
    pub hotkey: HotkeyConfig,
    /// 覆盖层工具切换键。
    pub tool_keys: ToolKeys,
    /// 是否已提示过无修饰键热键风险（避免每次启动弹窗）。
    pub hotkey_warned: bool,
    /// 上次已经提示过的热键冲突；冲突没变就不再弹窗。
    pub hotkey_conflicts_seen: Vec<String>,
    /// 贴图初始位置。
    pub pin_position: PinPosition,
    /// 双击贴图窗口动作：默认缩略图折叠，可切回关闭。
    pub pin_double_click: PinDoubleClick,
    /// 双击选区空白的动作（默认复制）。
    pub double_click_action: DoubleClickAction,
    /// 截图里识别文字并复制之后：退出，或再把文字贴到屏幕。
    pub ocr_after_copy: OcrAfterCopy,
    /// 窗口吸附（默认开）：悬停高亮光标下的窗口矩形，单击即选中。
    /// 关掉后行为与未实现本项时完全一致。
    pub window_snap: bool,
    /// 控件级捕捉（二级，默认开）：在整窗吸附上再下钻到 UIA 子控件，滚轮上下爬层级。
    /// UIA 不可用 / 目标无响应的窗口会自动降级到整窗，不报错也不卡。
    pub control_snap: bool,
    /// 贴图 1px 蓝色边框（默认开）。
    pub pin_border: bool,
    /// 覆盖层界面缩放（默认自动）：4K@100% 这类高密度屏需要手动放大。
    pub ui_scale: UiScale,
    /// 工具栏 2 个纯色块的颜色：双击色块取色改写，缺省为红 / 橙黄。
    /// 第 3 格是渐变色块，不存颜色（`Gradient` 不写配置）。
    /// 旧配置存的是 5 个纯色：`migrate_swatches` 取第 2、3 项迁移。
    #[serde(default = "default_swatches", deserialize_with = "de_swatches")]
    pub swatch_colors: [[u8; 4]; crate::editor::SOLID_COUNT],
    /// 上次选中的色块下标（0..`SWATCH_COUNT`，含渐变色块）：下次截图沿用。
    pub color_index: usize,
    /// 当前线型：跨截图记忆，缺省为实线。
    pub line_style: crate::editor::LineStyle,
    /// 当前箭头样式（PixPin 风格多样式箭头）：跨截图记忆，缺省为实心三角。
    #[serde(default)]
    pub arrow_style: crate::editor::ArrowStyle,
    /// 聚光灯背景暗化透明度百分比（15..=90，默认 70%）。
    #[serde(default = "default_glow_opacity")]
    pub glow_opacity: u8,
    /// 新建徽标的形态：跨截图记忆，缺省为自动编号。
    #[serde(default)]
    pub badge_mark: crate::editor::BadgeMark,
    /// 有未保存标注时取消截图先弹确认框（默认关，与 PixPin 一致）；开启后连按两次退出。
    pub confirm_cancel: bool,
    /// 工具栏可见性：纯视觉偏好，只存隐藏集合、默认全可见。
    pub toolbar: ToolbarConfig,
    /// 保存文件名模板。**0.13 起只为老配置迁移服务**（`quick_save.template` 的
    /// 缺省来源）；另存为对话框的文件名预填也仍按它的等价模板取值。
    pub name_style: NameStyle,
    /// 快速保存：路径模板、格式、同名策略与通知 / 剪贴板开关。
    pub quick_save: QuickSaveConfig,
    /// 上次保存用的格式扩展名（运行时记忆）：保存对话框下次默认选中该格式。
    pub last_save_ext: Option<String>,
    /// 上次保存的目录（运行时记忆）：保存对话框下次的初始位置。
    pub last_save_dir: Option<String>,
    /// 长截图拼接高度上限（像素，默认 30000）。
    pub longshot_max_height: u32,
    /// 启动后自动检查更新（默认关）。关闭后只能从关于页手动检查。
    pub auto_check_update: bool,
    /// 用户选择「跳过此版本」的版本号。
    pub skipped_version: Option<String>,
    /// 全屏游戏时暂停全局热键（必须默认关闭，由用户按需显式开启）。
    pub fullscreen_pause_hotkeys: bool,
    /// 忽略全局热键的前景进程名列表（如 `["cs2.exe"]`，默认为空）。
    pub ignored_processes: Vec<String>,
    /// 启动时自动恢复上次未关闭的贴图（默认开启）。
    pub restore_pins_on_startup: bool,
    /// 截图历史保留上限。为 0 时暂停保存和浏览历史。
    pub shot_history_max: usize,
    /// JPEG 导出画质（1..=100，默认 92）。
    pub jpeg_quality: u8,
    /// 录屏偏好由录屏状态条维护。
    pub record: crate::record::RecordPrefs,
    /// 截图、贴图、录屏按键提示的细节偏好。
    pub tuning: tuning::Tuning,
    /// 翻译接口。默认不启用。
    pub translate: crate::translate::TranslateConfig,
    /// 云端 OCR 设置。默认走本地离线引擎，不联网。
    pub cloud_ocr: crate::translate::CloudOcrConfig,
    /// 托盘左键单击动作（默认截图）。
    pub tray_left_action: TrayLeftAction,
    /// HiDPI 截图或贴图复制位图时按逻辑像素 100% 缩放（默认关闭）。
    #[serde(default)]
    pub copy_logical_scale: bool,
    /// 覆盖层美化模式开关（跨会话记忆，默认关闭）。
    #[serde(default)]
    pub beautify_enabled: bool,
    /// 长截图自动裁剪开关（跨会话记忆，默认关闭）。
    #[serde(default)]
    pub longshot_auto_crop: bool,
    /// 长截图可选纯色边距自动裁剪开关（默认关闭）。
    #[serde(default)]
    pub longshot_trim_margin: bool,
    /// 录屏系统声音增益（0.0..=2.0，默认 1.0）。
    #[serde(default = "default_record_gain")]
    pub record_sys_gain: f32,
    /// 录屏麦克风声音增益（0.0..=2.0，默认 1.0）。
    #[serde(default = "default_record_gain")]
    pub record_mic_gain: f32,
    /// 录屏编码完成后自动退出录屏条（默认关闭，报错或取消时保留窗口）。
    #[serde(default)]
    pub record_exit_after_encode: bool,
    /// 贴图跨虚拟桌面显示（默认开启：保留 WS_EX_TOOLWINDOW，在所有 Windows 虚拟桌面可见）。
    #[serde(default = "default_true")]
    pub pin_all_desktops: bool,
    /// 拖拽贴图时快速左右摇晃隐藏或恢复其他贴图（默认开启）。
    #[serde(default = "default_true")]
    pub pin_shake_hide_others: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            auto_start: false,
            language: "zh-CN".to_string(),
            theme: ThemeSetting::Follow,
            hotkey: HotkeyConfig::default(),
            tool_keys: ToolKeys::default(),
            hotkey_warned: false,
            hotkey_conflicts_seen: Vec::new(),
            pin_position: PinPosition::Original,
            pin_double_click: PinDoubleClick::Thumbnail,
            ocr_after_copy: OcrAfterCopy::Close,
            double_click_action: DoubleClickAction::Copy,
            window_snap: true,
            control_snap: true,
            pin_border: true,
            ui_scale: UiScale::Auto,
            swatch_colors: crate::editor::DEFAULT_COLORS,
            color_index: 0,
            line_style: crate::editor::LineStyle::Solid,
            arrow_style: crate::editor::ArrowStyle::Solid,
            glow_opacity: crate::editor::DEFAULT_GLOW_OPACITY,
            badge_mark: crate::editor::BadgeMark::Num,
            confirm_cancel: false,
            toolbar: ToolbarConfig::default(),
            name_style: NameStyle::DateTime,
            quick_save: QuickSaveConfig::default(),
            last_save_ext: None,
            last_save_dir: None,
            longshot_max_height: 30000,
            auto_check_update: false,
            skipped_version: None,
            fullscreen_pause_hotkeys: false,
            ignored_processes: Vec::new(),
            restore_pins_on_startup: true,
            shot_history_max: crate::output::history::DEFAULT_MAX_SHOTS,
            jpeg_quality: 92,
            record: crate::record::RecordPrefs::default(),
            tuning: tuning::Tuning::default(),
            translate: crate::translate::TranslateConfig::default(),
            cloud_ocr: crate::translate::CloudOcrConfig::default(),
            tray_left_action: TrayLeftAction::Capture,
            copy_logical_scale: false,
            beautify_enabled: false,
            longshot_auto_crop: false,
            longshot_trim_margin: false,
            record_sys_gain: DEFAULT_RECORD_GAIN,
            record_mic_gain: DEFAULT_RECORD_GAIN,
            record_exit_after_encode: false,
            pin_all_desktops: true,
            pin_shake_hide_others: true,
        }
    }
}

/// 迁移：旧版共享 `modifiers`（同时作用于截图与贴图两键）→ 拆分到各键独立字段。
/// 旧 TOML 缺省两键修饰字段，反序列化时会落到 `HotkeyConfig::default()` 的值（或 0）。
fn migrate_legacy_modifiers(h: &mut HotkeyConfig) {
    let d = HotkeyConfig::default();
    if h.legacy_modifiers != 0
        && (h.screenshot_modifiers == 0 || h.screenshot_modifiers == d.screenshot_modifiers)
        && (h.pin_modifiers == 0 || h.pin_modifiers == d.pin_modifiers)
    {
        h.screenshot_modifiers = h.legacy_modifiers;
        h.pin_modifiers = h.legacy_modifiers;
    }
}

/// 便携模式标记文件名：与可执行文件同目录存在该文件时，配置与运行数据落盘到 `<exe_dir>\data`。
pub const PORTABLE_FLAG_NAME: &str = "portable.flag";

/// 按便携标记与 `APPDATA` 解析配置目录（纯路径逻辑，便于单测）。
/// - 当 `exe_dir` 存在且 `<exe_dir>/portable.flag` 为文件时，返回 `<exe_dir>/data`；
/// - 否则保持标准模式，返回 `<appdata>/<CONFIG_DIR_NAME>`（缺失时回退 `./<CONFIG_DIR_NAME>`）。
pub(crate) fn resolve_config_dir(exe_dir: Option<&Path>, appdata: Option<&Path>) -> PathBuf {
    if let Some(dir) = exe_dir
        && dir.join(PORTABLE_FLAG_NAME).is_file()
    {
        return dir.join("data");
    }
    let base = appdata
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join(crate::brand::CONFIG_DIR_NAME)
}

impl Config {
    /// 配置目录：可执行文件旁存在 `portable.flag` 时为 `<exe_dir>\data`（必要时自动创建），
    /// 否则保持标准路径 `%APPDATA%\loupe`。
    pub fn config_dir() -> PathBuf {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf));
        let appdata = std::env::var_os("APPDATA").map(PathBuf::from);
        let dir = resolve_config_dir(exe_dir.as_deref(), appdata.as_deref());
        if exe_dir
            .as_deref()
            .is_some_and(|ed| ed.join(PORTABLE_FLAG_NAME).is_file())
        {
            let _ = std::fs::create_dir_all(&dir);
        }
        dir
    }

    /// 配置文件路径。
    pub fn config_path() -> PathBuf {
        Self::config_dir().join("config.toml")
    }

    /// 导出配置为纯本地 TOML 文件（零云端账号依赖，导出副本自动剥离接口密钥防明文泄漏）。
    pub fn export_to_path(&self, path: &Path) -> Result<(), String> {
        let mut sanitized = self.clone();
        sanitized.translate.api_key.clear();
        sanitized.cloud_ocr.mistral_api_key.clear();
        let text = toml::to_string_pretty(&sanitized).map_err(|e| format!("序列化配置失败：{e}"))?;
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| format!("创建目标目录失败：{e}"))?;
        }
        std::fs::write(path, text).map_err(|e| format!("写入配置文件失败：{e}"))
    }

    /// 从本地 TOML 文件导入并校验配置（解析失败返回明确错误，不静默回退覆盖）。
    pub fn import_from_path(path: &Path) -> Result<Config, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("读取配置文件失败：{e}"))?;
        let mut cfg: Config = toml::from_str(&text).map_err(|e| format!("配置文件格式无效：{e}"))?;
        cfg.normalize();
        cfg.unprotect_secrets();
        Ok(cfg)
    }

    /// 从本地 TOML 文件导入并校验配置；若导出文件剥离了密钥且服务身份未变，则保留当前配置中的对应密钥。
    /// 当接口格式或服务地址发生变化时不会沿用旧密钥，避免凭据发送到新端点。
    pub fn import_preserving_keys(&self, path: &Path) -> Result<Config, String> {
        let mut imported = Self::import_from_path(path)?;
        let same_translate_endpoint = imported.translate.format == self.translate.format
            && imported.translate.base_url.trim().trim_end_matches('/')
                == self.translate.base_url.trim().trim_end_matches('/');
        if imported.translate.api_key.trim().is_empty() && same_translate_endpoint {
            imported.translate.api_key = self.translate.api_key.clone();
        }
        let same_mistral_endpoint = imported.cloud_ocr.mistral_base_url.trim().trim_end_matches('/')
            == self.cloud_ocr.mistral_base_url.trim().trim_end_matches('/');
        if imported.cloud_ocr.mistral_api_key.trim().is_empty() && same_mistral_endpoint {
            imported.cloud_ocr.mistral_api_key = self.cloud_ocr.mistral_api_key.clone();
        }
        Ok(imported)
    }

    /// 将配置中的接口密钥使用 Windows DPAPI 加密（用于落盘副本，不改动内存明文）。
    pub(super) fn protect_secrets(&mut self) -> Result<(), String> {
        if !self.translate.api_key.is_empty() {
            self.translate.api_key =
                dpapi::protect_secret(&self.translate.api_key).map_err(|e| format!("加密翻译接口密钥失败：{e}"))?;
        }
        if !self.cloud_ocr.mistral_api_key.is_empty() {
            self.cloud_ocr.mistral_api_key = dpapi::protect_secret(&self.cloud_ocr.mistral_api_key)
                .map_err(|e| format!("加密 Mistral 接口密钥失败：{e}"))?;
        }
        Ok(())
    }

    /// 透明解密配置中的接口密钥；旧明文原样透传，DPAPI 解密失败时告警并清空该密钥。
    pub(super) fn unprotect_secrets(&mut self) {
        if !self.translate.api_key.is_empty() {
            match dpapi::unprotect_secret(&self.translate.api_key) {
                Ok(plain) => self.translate.api_key = plain,
                Err(err) => {
                    eprintln!("[loupe] 解密翻译接口密钥失败，已清空该密钥：{err}");
                    self.translate.api_key.clear();
                }
            }
        }
        if !self.cloud_ocr.mistral_api_key.is_empty() {
            match dpapi::unprotect_secret(&self.cloud_ocr.mistral_api_key) {
                Ok(plain) => self.cloud_ocr.mistral_api_key = plain,
                Err(err) => {
                    eprintln!("[loupe] 解密 Mistral 接口密钥失败，已清空该密钥：{err}");
                    self.cloud_ocr.mistral_api_key.clear();
                }
            }
        }
    }

    /// 执行旧配置迁移与字段范围归一化。
    fn normalize(&mut self) {
        // 迁移：旧版共享 modifiers（同时作用于两键）-> 拆分到各键
        migrate_legacy_modifiers(&mut self.hotkey);
        // 迁移：0.13 开发期的整条路径模板 -> 目录 + 文件名
        self.quick_save.migrate();
        // 迁移：颜色组缩到 2 纯色 + 1 渐变，清掉指向旧色块的隐藏键
        self.toolbar.migrate_swatch_keys();
        self.jpeg_quality = self.jpeg_quality.clamp(1, 100);
        self.record_sys_gain = clamp_record_gain(self.record_sys_gain);
        self.record_mic_gain = clamp_record_gain(self.record_mic_gain);
        if !crate::record::FPS_CHOICES.contains(&self.record.fps) {
            self.record.fps = crate::record::RecordPrefs::default().fps;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 旧配置（共享 modifiers）能正确迁移到各键独立修饰键。
    #[test]
    fn legacy_shared_modifiers_migrate() {
        let old = "[hotkey]\nscreenshot_key = 0x70\npin_key = 0x72\nmodifiers = 1\n";
        let cfg: Config = toml::from_str(old).unwrap();
        let mut h = cfg.hotkey.clone();
        assert_eq!(h.legacy_modifiers, 1, "旧 modifiers 应读入遗留字段");
        migrate_legacy_modifiers(&mut h);
        assert_eq!(h.screenshot_modifiers, 1);
        assert_eq!(h.pin_modifiers, 1);
    }

    /// 新格式各键独立修饰键，互不干扰。
    #[test]
    fn per_key_modifiers_roundtrip() {
        let cfg = Config {
            hotkey: HotkeyConfig {
                screenshot_key: 0x41,
                screenshot_modifiers: 1, // Alt
                pin_key: 0x72,
                pin_modifiers: 4, // Shift
                ..Default::default()
            },
            ..Default::default()
        };
        let text = toml::to_string_pretty(&cfg).unwrap();
        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(back.hotkey.screenshot_modifiers, 1);
        assert_eq!(back.hotkey.pin_modifiers, 4);
        assert!(!text.contains("legacy_modifiers"), "遗留字段不应写入配置：{text}");
    }

    /// 再次截图键：默认 Ctrl+Shift+1；旧配置缺字段时回退默认值，新值能往返。
    #[test]
    fn recapture_key_defaults_and_roundtrip() {
        use hotkey::{MOD_CTRL_BIT, MOD_SHIFT_BIT};
        let d = HotkeyConfig::default();
        assert_eq!(d.recapture_key, 0x31, "默认再次截图键应为 1");
        assert_eq!(
            d.recapture_modifiers,
            MOD_CTRL_BIT | MOD_SHIFT_BIT,
            "默认应带 Ctrl+Shift（= Ctrl+Shift+1）"
        );
        assert_ne!(
            (d.screenshot_key, d.screenshot_modifiers),
            (d.recapture_key, d.recapture_modifiers),
            "默认值不应与截图热键撞成同一个组合"
        );

        let old: Config = toml::from_str("[hotkey]\nscreenshot_key = 0x70\n").unwrap();
        assert_eq!(
            old.hotkey.recapture_modifiers,
            MOD_CTRL_BIT | MOD_SHIFT_BIT,
            "旧配置应回退默认修饰键"
        );

        let cfg = Config {
            hotkey: HotkeyConfig {
                recapture_key: 0x71, // F2
                recapture_modifiers: 0,
                ..Default::default()
            },
            ..Default::default()
        };
        let back: Config = toml::from_str(&toml::to_string_pretty(&cfg).unwrap()).unwrap();
        assert_eq!((back.hotkey.recapture_key, back.hotkey.recapture_modifiers), (0x71, 0));
    }

    /// 命名模板：旧配置缺字段时回退默认值，新值能往返。
    #[test]
    fn name_style_roundtrip_and_defaults() {
        let old: Config = toml::from_str("[hotkey]\nscreenshot_key = 0x70\n").unwrap();
        assert_eq!(old.name_style, NameStyle::DateTime, "旧配置应回退默认命名模板");
        assert_eq!(old.last_save_ext, None, "旧配置无上次格式记录");

        let cfg = Config {
            name_style: NameStyle::Date,
            ..Default::default()
        };
        let back: Config = toml::from_str(&toml::to_string_pretty(&cfg).unwrap()).unwrap();
        assert_eq!(back.name_style, NameStyle::Date);
        assert_eq!(back.name_style.title(), "仅日期");
    }

    /// 长截图键：默认 L；旧配置缺字段时回退默认值，新值能往返。
    #[test]
    fn longshot_key_defaults_and_roundtrip() {
        assert_eq!(HotkeyConfig::default().longshot_key, 0x4C, "默认长截图键应为 L");
        let old: Config = toml::from_str("[hotkey]\nscreenshot_key = 0x70\n").unwrap();
        assert_eq!(old.hotkey.longshot_key, 0x4C, "旧配置应回退默认长截图键");

        let cfg = Config {
            hotkey: HotkeyConfig {
                longshot_key: 0x53, // S
                ..Default::default()
            },
            ..Default::default()
        };
        let back: Config = toml::from_str(&toml::to_string_pretty(&cfg).unwrap()).unwrap();
        assert_eq!(back.hotkey.longshot_key, 0x53);
    }

    /// 快速选区键：旧配置缺字段时回退 F / R，新值能往返。
    #[test]
    fn quick_select_keys_defaults_and_roundtrip() {
        let old: Config = toml::from_str("[hotkey]\nscreenshot_key = 0x70\n").unwrap();
        assert_eq!(old.hotkey.fullscreen_key, 0x46, "旧配置应回退全屏键 F");
        assert_eq!(old.hotkey.last_area_key, 0x52, "旧配置应回退上次区域键 R");

        let cfg = Config {
            hotkey: HotkeyConfig {
                fullscreen_key: 0x47, // G
                last_area_key: crate::settings::UNBOUND,
                ..Default::default()
            },
            ..Default::default()
        };
        let back: Config = toml::from_str(&toml::to_string_pretty(&cfg).unwrap()).unwrap();
        assert_eq!(back.hotkey.fullscreen_key, 0x47);
        assert_eq!(
            back.hotkey.last_area_key,
            crate::settings::UNBOUND,
            "清空后应保持未绑定"
        );
    }

    /// 上次保存目录：旧配置缺字段回退 None，新值能往返。
    #[test]
    fn last_save_dir_roundtrip() {
        let old: Config = toml::from_str("[hotkey]\nscreenshot_key = 0x70\n").unwrap();
        assert_eq!(old.last_save_dir, None, "旧配置应无上次保存目录");

        let cfg = Config {
            last_save_dir: Some(r"D:\shots".to_string()),
            ..Default::default()
        };
        let back: Config = toml::from_str(&toml::to_string_pretty(&cfg).unwrap()).unwrap();
        assert_eq!(back.last_save_dir.as_deref(), Some(r"D:\shots"));
    }

    /// 界面缩放：旧配置回退自动，固定倍率能往返。
    #[test]
    fn ui_scale_defaults_and_roundtrip() {
        let old: Config = toml::from_str("[hotkey]\nscreenshot_key = 0x70\n").unwrap();
        assert_eq!(old.ui_scale, UiScale::Auto, "旧配置应回退自动缩放");
        assert_eq!(UiScale::Auto.factor(), None, "自动模式不固定倍率");
        assert_eq!(UiScale::P150.factor(), Some(1.5));

        let cfg = Config {
            ui_scale: UiScale::P175,
            ..Default::default()
        };
        let back: Config = toml::from_str(&toml::to_string_pretty(&cfg).unwrap()).unwrap();
        assert_eq!(back.ui_scale, UiScale::P175);
        // 每个选项都有标签与（Auto 之外的）倍率
        for m in UiScale::ALL {
            assert!(!m.title().is_empty());
            if m != UiScale::Auto {
                assert!(m.factor().is_some(), "{m:?} 应有固定倍率");
            }
        }
    }

    /// 连按两次退出：默认关（对齐 PixPin，Esc 直接退出）；旧配置缺字段回退默认，开启能往返。
    #[test]
    fn confirm_cancel_defaults_and_roundtrip() {
        let old: Config = toml::from_str("[hotkey]\nscreenshot_key = 0x70\n").unwrap();
        assert!(!old.confirm_cancel, "默认应关闭取消确认");

        let cfg = Config {
            confirm_cancel: true,
            ..Default::default()
        };
        let back: Config = toml::from_str(&toml::to_string_pretty(&cfg).unwrap()).unwrap();
        assert!(back.confirm_cancel);
    }

    /// 双击选区空白的动作：旧配置回退为复制；新值用稳定短值写入并可往返。
    #[test]
    fn double_click_action_defaults_and_roundtrip() {
        let old: Config = toml::from_str("[hotkey]\nscreenshot_key = 0x70\n").unwrap();
        assert_eq!(
            old.double_click_action,
            DoubleClickAction::Copy,
            "旧配置应回退为双击复制"
        );

        let cfg = Config {
            double_click_action: DoubleClickAction::Pin,
            ..Default::default()
        };
        let text = toml::to_string_pretty(&cfg).unwrap();
        assert!(
            text.contains("double_click_action = \"pin\""),
            "配置里应写稳定短值：{text}"
        );
        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(back.double_click_action, DoubleClickAction::Pin);
    }

    /// 窗口吸附：旧配置回退开启，关闭能往返。
    #[test]
    fn window_snap_defaults_and_roundtrip() {
        let old: Config = toml::from_str("[hotkey]\nscreenshot_key = 0x70\n").unwrap();
        assert!(old.window_snap, "旧配置应默认开启窗口吸附");

        let cfg = Config {
            window_snap: false,
            ..Default::default()
        };
        let back: Config = toml::from_str(&toml::to_string_pretty(&cfg).unwrap()).unwrap();
        assert!(!back.window_snap);
    }

    /// 控件级捕捉（二级）：旧配置回退开启，关闭能往返。
    #[test]
    fn control_snap_defaults_and_roundtrip() {
        let old: Config = toml::from_str("[hotkey]\nscreenshot_key = 0x70\n").unwrap();
        assert!(old.control_snap, "旧配置应默认开启控件级捕捉");

        let cfg = Config {
            control_snap: false,
            ..Default::default()
        };
        let back: Config = toml::from_str(&toml::to_string_pretty(&cfg).unwrap()).unwrap();
        assert!(!back.control_snap);
    }

    /// 色块颜色：默认红 / 橙黄；旧 5 项迁移到 2 项，新值能往返。
    #[test]
    fn swatch_colors_defaults_and_roundtrip() {
        let old: Config = toml::from_str("[hotkey]\nscreenshot_key = 0x70\n").unwrap();
        assert_eq!(old.swatch_colors, crate::editor::DEFAULT_COLORS, "旧配置应回退预设色");

        // 旧格式（5 个纯色：白 / 红 / 橙 / 绿 / 蓝）→ 取红、橙黄
        let legacy: Config = toml::from_str(
            "swatch_colors = [[255,255,255,255],[229,57,53,255],[251,140,0,255],[67,160,71,255],[30,136,229,255]]\n",
        )
        .unwrap();
        assert_eq!(legacy.swatch_colors[0], [229, 57, 53, 255], "迁移应保留红");
        assert_eq!(legacy.swatch_colors[1], [251, 140, 0, 255], "迁移应保留橙黄");

        let mut colors = crate::editor::DEFAULT_COLORS;
        colors[1] = [142, 36, 170, 255];
        let cfg = Config {
            swatch_colors: colors,
            ..Default::default()
        };
        let text = toml::to_string_pretty(&cfg).unwrap();
        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(back.swatch_colors, colors);
    }

    /// 上次选中的色块：默认 0（红）；旧配置缺字段回退 0；新值能往返。
    #[test]
    fn color_index_defaults_and_roundtrip() {
        assert_eq!(Config::default().color_index, 0);
        let old: Config = toml::from_str("[hotkey]\nscreenshot_key = 0x70\n").unwrap();
        assert_eq!(old.color_index, 0, "旧配置应回退第一个色块");

        let cfg = Config {
            color_index: crate::editor::GRADIENT_SWATCH,
            ..Default::default()
        };
        let back: Config = toml::from_str(&toml::to_string_pretty(&cfg).unwrap()).unwrap();
        assert_eq!(back.color_index, crate::editor::GRADIENT_SWATCH);
    }

    /// 线型：默认实线；旧配置（缺字段）回退实线；新值能往返。
    #[test]
    fn line_style_defaults_and_roundtrip() {
        assert_eq!(Config::default().line_style, crate::editor::LineStyle::Solid);

        let old: Config = toml::from_str("[hotkey]\nscreenshot_key = 0x70\n").unwrap();
        assert_eq!(old.line_style, crate::editor::LineStyle::Solid, "旧配置应回退实线");

        let cfg = Config {
            line_style: crate::editor::LineStyle::DashDot,
            ..Default::default()
        };
        let text = toml::to_string_pretty(&cfg).unwrap();
        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(back.line_style, crate::editor::LineStyle::DashDot);
        // 配置值是稳定的小写串（改名等于改配置格式）
        assert!(text.contains("line_style = \"dash_dot\""), "{text}");
    }

    /// 徽标形态：默认自动编号；旧配置（缺字段）回退编号；新值能往返。
    #[test]
    fn badge_mark_defaults_and_roundtrip() {
        assert_eq!(Config::default().badge_mark, crate::editor::BadgeMark::Num);

        let old: Config = toml::from_str("[hotkey]\nscreenshot_key = 0x70\n").unwrap();
        assert_eq!(old.badge_mark, crate::editor::BadgeMark::Num, "旧配置应回退自动编号");

        let cfg = Config {
            badge_mark: crate::editor::BadgeMark::Cross,
            ..Default::default()
        };
        let text = toml::to_string_pretty(&cfg).unwrap();
        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(back.badge_mark, crate::editor::BadgeMark::Cross);
        assert!(text.contains("badge_mark = \"cross\""), "{text}");
    }

    /// 箭头样式与聚光灯透明度：旧配置缺字段回退默认值，新值能往返。
    #[test]
    fn arrow_style_and_glow_opacity_roundtrip() {
        let old: Config = toml::from_str("[hotkey]\nscreenshot_key = 0x70\n").unwrap();
        assert_eq!(old.arrow_style, crate::editor::ArrowStyle::Solid);
        assert_eq!(old.glow_opacity, crate::editor::DEFAULT_GLOW_OPACITY);

        let cfg = Config {
            arrow_style: crate::editor::ArrowStyle::Tapered,
            glow_opacity: 45,
            ..Default::default()
        };
        let text = toml::to_string_pretty(&cfg).unwrap();
        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(back.arrow_style, crate::editor::ArrowStyle::Tapered);
        assert_eq!(back.glow_opacity, 45);
        assert!(text.contains("arrow_style = \"tapered\""), "{text}");
    }

    /// 新增字段默认值与旧配置向后兼容（尤其确保全屏游戏屏蔽热键默认关闭）。
    #[test]
    fn wave2_settings_defaults_compat_and_export_import() {
        let d = Config::default();
        assert!(!d.fullscreen_pause_hotkeys, "全屏游戏暂停热键必须默认关闭");
        assert!(d.ignored_processes.is_empty());
        assert!(d.restore_pins_on_startup);
        assert_eq!(d.jpeg_quality, 92);
        assert_eq!(d.tray_left_action, TrayLeftAction::Capture);

        // 旧配置文件缺全部新增字段时应完整回退安全默认值
        let old: Config = toml::from_str("[hotkey]\nscreenshot_key = 0x70\n").unwrap();
        assert!(!old.fullscreen_pause_hotkeys);
        assert!(old.ignored_processes.is_empty());
        assert!(old.restore_pins_on_startup);
        assert_eq!(old.jpeg_quality, 92);
        assert_eq!(old.tray_left_action, TrayLeftAction::Capture);

        // 本地导出/导入往返 + jpeg_quality 钳制
        let path = std::env::temp_dir().join(format!("loupe-cfg-roundtrip-{}.toml", std::process::id()));
        let custom = Config {
            fullscreen_pause_hotkeys: true,
            ignored_processes: vec!["cs2.exe".into(), "dota2.exe".into()],
            restore_pins_on_startup: false,
            jpeg_quality: 200,
            tray_left_action: TrayLeftAction::CaptureAndPin,
            ..Default::default()
        };
        custom.export_to_path(&path).expect("导出配置应成功");
        let imported = Config::import_from_path(&path).expect("导入配置应成功");
        let _ = std::fs::remove_file(&path);
        assert!(imported.fullscreen_pause_hotkeys);
        assert_eq!(imported.ignored_processes, vec!["cs2.exe", "dota2.exe"]);
        assert!(!imported.restore_pins_on_startup);
        assert_eq!(imported.jpeg_quality, 100, "超过 100 的画质应在导入时钳制到 100");
        assert_eq!(imported.tray_left_action, TrayLeftAction::CaptureAndPin);

        // 损坏的 TOML 导入应明确返回错误
        let bad_path = std::env::temp_dir().join(format!("loupe-cfg-bad-{}.toml", std::process::id()));
        std::fs::write(&bad_path, "not valid = [toml").unwrap();
        assert!(Config::import_from_path(&bad_path).is_err());
        let _ = std::fs::remove_file(&bad_path);
    }

    /// 云端 OCR 与扩展翻译设置：旧配置向后兼容，新字段完整往返。
    #[test]
    fn cloud_ocr_and_translate_compat_and_roundtrip() {
        use crate::translate::{CloudOcrConfig, CloudOcrEngine, TranslateConfig};

        let d = Config::default();
        assert_eq!(d.cloud_ocr.engine, CloudOcrEngine::Local);
        assert!(!d.translate.vision_translate);
        assert!(d.translate.translate_prompt.is_empty());
        assert!(d.translate.vision_translate_prompt.is_empty());
        assert!(d.translate.ocr_prompt.is_empty());
        assert!(d.translate.formula_prompt.is_empty());

        // 旧配置文件无 [cloud_ocr] 且 [translate] 只有旧字段时应平滑回退安全默认值
        let legacy = "[translate]\nformat = \"openai_chat\"\nmodel = \"gpt-4o-mini\"\ntarget = \"English\"\n";
        let loaded: Config = toml::from_str(legacy).unwrap();
        assert_eq!(loaded.cloud_ocr.engine, CloudOcrEngine::Local);
        assert!(loaded.cloud_ocr.mistral_base_url.is_empty());
        assert!(loaded.cloud_ocr.mistral_model.is_empty());
        assert!(loaded.cloud_ocr.mistral_api_key.is_empty());
        assert!(!loaded.translate.vision_translate);
        assert!(loaded.translate.translate_prompt.is_empty());
        assert!(loaded.translate.vision_translate_prompt.is_empty());
        assert!(loaded.translate.ocr_prompt.is_empty());
        assert!(loaded.translate.formula_prompt.is_empty());
        assert_eq!(loaded.translate.model, "gpt-4o-mini");

        let custom = Config {
            translate: TranslateConfig {
                model: "gemini-2.5-flash".into(),
                vision_translate: true,
                translate_prompt: "译成{target}".into(),
                vision_translate_prompt: "看图译成{target}".into(),
                ocr_prompt: "逐字识别".into(),
                formula_prompt: "输出 LaTeX".into(),
                ..Default::default()
            },
            cloud_ocr: CloudOcrConfig {
                engine: CloudOcrEngine::MistralOcr,
                mistral_base_url: "https://proxy.example.com/v1".into(),
                mistral_model: "mistral-ocr-2505".into(),
                mistral_api_key: "mk-test".into(),
            },
            ..Default::default()
        };
        let text = toml::to_string_pretty(&custom).unwrap();
        assert!(text.contains("[cloud_ocr]"), "{text}");
        assert!(text.contains("engine = \"mistral_ocr\""), "{text}");
        assert!(text.contains("vision_translate = true"), "{text}");

        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(back.cloud_ocr, custom.cloud_ocr);
        assert_eq!(back.translate, custom.translate);

        assert_eq!(
            CloudOcrEngine::ALL.map(CloudOcrEngine::label),
            ["本地离线", "视觉模型", "Mistral OCR"]
        );
    }

    /// 导出配置时必须自动剥离翻译与云端 OCR 接口密钥，防止分享或备份泄漏明文凭据。
    #[test]
    fn export_to_path_redacts_api_keys() {
        use crate::translate::{CloudOcrConfig, CloudOcrEngine, TranslateConfig};

        let translate_secret = "sk-live-secret-translate-99999";
        let mistral_secret = "mk-live-secret-mistral-88888";
        let cfg = Config {
            translate: TranslateConfig {
                base_url: "https://api.example.com/v1".into(),
                model: "gpt-4o-mini".into(),
                api_key: translate_secret.into(),
                ..Default::default()
            },
            cloud_ocr: CloudOcrConfig {
                engine: CloudOcrEngine::MistralOcr,
                mistral_base_url: "https://mistral.example.com/v1".into(),
                mistral_model: "mistral-ocr-latest".into(),
                mistral_api_key: mistral_secret.into(),
            },
            ..Default::default()
        };

        let path = std::env::temp_dir().join(format!("loupe-cfg-redact-{}.toml", std::process::id()));
        cfg.export_to_path(&path).expect("导出配置应成功");
        let raw = std::fs::read_to_string(&path).expect("读取导出文件应成功");
        let imported = Config::import_from_path(&path).expect("导入导出文件应成功");
        let _ = std::fs::remove_file(&path);

        assert!(!raw.contains(translate_secret), "导出文件绝不能包含翻译接口密钥");
        assert!(!raw.contains(mistral_secret), "导出文件绝不能包含 Mistral 接口密钥");
        assert!(imported.translate.api_key.is_empty(), "导入后的翻译密钥应为空");
        assert!(
            imported.cloud_ocr.mistral_api_key.is_empty(),
            "导入后的 Mistral 密钥应为空"
        );
        assert_eq!(imported.translate.model, "gpt-4o-mini", "非密钥字段应完整保留");
        assert_eq!(imported.cloud_ocr.mistral_model, "mistral-ocr-latest");
        assert_eq!(cfg.translate.api_key, translate_secret, "导出不应清空内存中的原配置");
        assert_eq!(cfg.cloud_ocr.mistral_api_key, mistral_secret);
    }

    /// v0.16.0 新增配置与微调字段：v0.15.0 旧配置缺字段时回退精确默认值，新值完整往返并做范围钳制。
    #[test]
    fn v016_schema_backward_compat_roundtrip_and_gain_clamp() {
        // 模拟 v0.15.0 旧版 config.toml（不含任何 v0.16.0 新增字段）
        let legacy_v015 = r#"
auto_start = false
language = "zh-CN"
ocr_after_copy = "close"

[translate]
format = "openai_chat"
model = "gpt-4o-mini"
target = "简体中文"

[tuning.shot]
border = 2
dim = 120
guides = false
cursor = false

[tuning.pin]
opacity = 100
zoom_step = 10
middle_click = "reset"
shadow = true
"#;
        let old: Config = toml::from_str(legacy_v015).expect("v0.15.0 配置应平滑反序列化");
        assert_eq!(old.ocr_after_copy, OcrAfterCopy::Close);
        assert!(old.translate.fallback_target_lang.is_empty());
        assert!(!old.copy_logical_scale);
        assert!(!old.beautify_enabled);
        assert!(!old.longshot_auto_crop);
        assert!(!old.longshot_trim_margin);
        assert_eq!(old.record_sys_gain, 1.0);
        assert_eq!(old.record_mic_gain, 1.0);
        assert!(!old.tuning.pin.esc_confirm);
        assert!(!old.tuning.shot.disable_wheel_tool_switch);

        // 所有 v0.16.0 新字段与枚举变体往返
        let mut custom = Config {
            ocr_after_copy: OcrAfterCopy::Stay,
            copy_logical_scale: true,
            beautify_enabled: true,
            longshot_auto_crop: true,
            longshot_trim_margin: true,
            record_sys_gain: 1.5,
            record_mic_gain: 0.75,
            translate: crate::translate::TranslateConfig {
                fallback_target_lang: "en".into(),
                ..Default::default()
            },
            tuning: tuning::Tuning {
                shot: tuning::ShotTuning {
                    disable_wheel_tool_switch: true,
                    ..Default::default()
                },
                pin: tuning::PinTuning {
                    esc_confirm: true,
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        };
        let text = toml::to_string_pretty(&custom).unwrap();
        assert!(text.contains("ocr_after_copy = \"stay\""), "{text}");
        assert!(text.contains("fallback_target_lang = \"en\""), "{text}");
        assert!(text.contains("copy_logical_scale = true"), "{text}");
        assert!(text.contains("beautify_enabled = true"), "{text}");
        assert!(text.contains("longshot_auto_crop = true"), "{text}");
        assert!(text.contains("longshot_trim_margin = true"), "{text}");
        assert!(text.contains("esc_confirm = true"), "{text}");
        assert!(text.contains("disable_wheel_tool_switch = true"), "{text}");

        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(back.ocr_after_copy, OcrAfterCopy::Stay);
        assert_eq!(back.translate.fallback_target_lang, "en");
        assert!(back.copy_logical_scale);
        assert!(back.beautify_enabled);
        assert!(back.longshot_auto_crop);
        assert!(back.longshot_trim_margin);
        assert_eq!(back.record_sys_gain, 1.5);
        assert_eq!(back.record_mic_gain, 0.75);
        assert!(back.tuning.pin.esc_confirm);
        assert!(back.tuning.shot.disable_wheel_tool_switch);

        // 增益钳制边界验证
        assert_eq!(clamp_record_gain(-0.5), 0.0);
        assert_eq!(clamp_record_gain(0.0), 0.0);
        assert_eq!(clamp_record_gain(1.25), 1.25);
        assert_eq!(clamp_record_gain(2.0), 2.0);
        assert_eq!(clamp_record_gain(3.5), 2.0);
        assert_eq!(clamp_record_gain(f32::NAN), 1.0);
        assert_eq!(clamp_record_gain(f32::INFINITY), 1.0);

        custom.record_sys_gain = 9.0;
        custom.record_mic_gain = -1.0;
        custom.normalize();
        assert_eq!(custom.record_sys_gain, 2.0);
        assert_eq!(custom.record_mic_gain, 0.0);
    }

    /// 便携模式与标准模式配置目录解析：存在 `portable.flag` 走 `<exe_dir>/data`，否则保持 `%APPDATA%/loupe`。
    #[test]
    fn resolve_config_dir_handles_portable_flag_and_standard_mode() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("loupe-portable-test-{}-{stamp}", std::process::id()));
        let exe_dir = root.join("app");
        let fake_appdata = root.join("Roaming");
        std::fs::create_dir_all(&exe_dir).unwrap();
        std::fs::create_dir_all(&fake_appdata).unwrap();

        // 标准模式（无 portable.flag）：严格返回 <APPDATA>/loupe
        let std_dir = resolve_config_dir(Some(&exe_dir), Some(&fake_appdata));
        assert_eq!(std_dir, fake_appdata.join(crate::brand::CONFIG_DIR_NAME));

        // 缺少 APPDATA 且无便携标记时，回退 ./loupe
        assert_eq!(
            resolve_config_dir(Some(&exe_dir), None),
            PathBuf::from(".").join(crate::brand::CONFIG_DIR_NAME)
        );
        assert_eq!(
            resolve_config_dir(None, Some(&fake_appdata)),
            fake_appdata.join(crate::brand::CONFIG_DIR_NAME)
        );

        // 放置 portable.flag 后切换至 <exe_dir>/data，并可正常保存和读取配置
        std::fs::write(exe_dir.join(PORTABLE_FLAG_NAME), b"").unwrap();
        let portable_dir = resolve_config_dir(Some(&exe_dir), Some(&fake_appdata));
        assert_eq!(portable_dir, exe_dir.join("data"));

        let portable_cfg_path = portable_dir.join("config.toml");
        let cfg = Config {
            jpeg_quality: 88,
            ..Default::default()
        };
        cfg.save_to_path(&portable_cfg_path).expect("便携目录保存配置应成功");
        let reloaded = Config::load_from_path(&portable_cfg_path).expect("便携目录读取配置应成功");
        assert_eq!(reloaded.jpeg_quality, 88);

        let _ = std::fs::remove_dir_all(&root);
    }

    /// 录屏编码后自动退出：旧配置缺字段时回退关闭，开启状态完整往返。
    #[test]
    fn record_exit_after_encode_backward_compat_and_roundtrip() {
        assert!(!Config::default().record_exit_after_encode, "默认应关闭自动退出");
        let legacy: Config = toml::from_str("[hotkey]\nscreenshot_key = 0x70\n").unwrap();
        assert!(!legacy.record_exit_after_encode, "旧配置缺字段应回退 false");

        let cfg = Config {
            record_exit_after_encode: true,
            ..Default::default()
        };
        let text = toml::to_string_pretty(&cfg).unwrap();
        assert!(text.contains("record_exit_after_encode = true"), "{text}");
        let back: Config = toml::from_str(&text).unwrap();
        assert!(back.record_exit_after_encode);
    }

    /// v0.19.0 贴图虚拟桌面范围与摇晃隐藏其他贴图：旧配置缺字段时默认均为 true，关闭态完整往返。
    #[test]
    fn v019_pin_desktop_and_shake_backward_compat_and_roundtrip() {
        let d = Config::default();
        assert!(d.pin_all_desktops, "默认应开启贴图跨虚拟桌面显示");
        assert!(d.pin_shake_hide_others, "默认应开启摇晃贴图隐藏其他贴图");

        let legacy: Config = toml::from_str("[hotkey]\nscreenshot_key = 0x70\n").unwrap();
        assert!(legacy.pin_all_desktops, "旧配置缺字段应默认回退 true");
        assert!(legacy.pin_shake_hide_others, "旧配置缺字段应默认回退 true");

        let cfg = Config {
            pin_all_desktops: false,
            pin_shake_hide_others: false,
            ..Default::default()
        };
        let text = toml::to_string_pretty(&cfg).unwrap();
        assert!(text.contains("pin_all_desktops = false"), "{text}");
        assert!(text.contains("pin_shake_hide_others = false"), "{text}");
        let back: Config = toml::from_str(&text).unwrap();
        assert!(!back.pin_all_desktops);
        assert!(!back.pin_shake_hide_others);
    }

    /// 导出脱敏配置后在同端点重新导入应保留现有密钥；更换端点或格式必须清空旧密钥；导入文件显式给出新密钥时新密钥生效。
    #[test]
    fn import_preserving_keys_handles_redacted_export_endpoint_change_and_explicit_override() {
        use crate::translate::{ApiFormat, CloudOcrConfig, CloudOcrEngine, TranslateConfig};

        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("loupe-cfg-preserve-keys-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        let current = Config {
            jpeg_quality: 80,
            translate: TranslateConfig {
                format: ApiFormat::OpenaiChat,
                base_url: "https://api.example.com/v1".into(),
                model: "gpt-4o-mini".into(),
                api_key: "sk-existing-translate".into(),
                ..Default::default()
            },
            cloud_ocr: CloudOcrConfig {
                engine: CloudOcrEngine::MistralOcr,
                mistral_base_url: "https://mistral.example.com/v1".into(),
                mistral_model: "mistral-ocr-latest".into(),
                mistral_api_key: "mk-existing-mistral".into(),
            },
            ..Default::default()
        };

        // 1. 导入自己刚导出的脱敏副本（即使带末尾斜杠与偏好修改），两个接口密钥均保留
        let redacted_path = dir.join("redacted.toml");
        let mut exported_src = current.clone();
        exported_src.jpeg_quality = 95;
        exported_src.translate.base_url = "https://api.example.com/v1/".into();
        exported_src.cloud_ocr.mistral_base_url = "https://mistral.example.com/v1/".into();
        exported_src.export_to_path(&redacted_path).unwrap();

        let kept = current.import_preserving_keys(&redacted_path).unwrap();
        assert_eq!(kept.jpeg_quality, 95);
        assert_eq!(kept.translate.api_key, "sk-existing-translate");
        assert_eq!(kept.cloud_ocr.mistral_api_key, "mk-existing-mistral");

        // 2. 更改 base_url 后对应密钥必须保持为空，避免凭据发往新服务器
        let changed_url_path = dir.join("changed-url.toml");
        let mut changed_url = current.clone();
        changed_url.translate.base_url = "https://other-gateway.example.com/v1".into();
        changed_url.cloud_ocr.mistral_base_url = "https://other-mistral.example.com/v1".into();
        changed_url.export_to_path(&changed_url_path).unwrap();

        let cleared = current.import_preserving_keys(&changed_url_path).unwrap();
        assert!(cleared.translate.api_key.is_empty(), "更换翻译地址不应沿用旧密钥");
        assert!(
            cleared.cloud_ocr.mistral_api_key.is_empty(),
            "更换 Mistral 地址不应沿用旧密钥"
        );

        // 3. 更改翻译接口格式（同地址不同格式）同样不得沿用旧翻译密钥，Mistral 同地址仍保留
        let changed_fmt_path = dir.join("changed-fmt.toml");
        let mut changed_fmt = current.clone();
        changed_fmt.translate.format = ApiFormat::Claude;
        changed_fmt.export_to_path(&changed_fmt_path).unwrap();

        let fmt_cleared = current.import_preserving_keys(&changed_fmt_path).unwrap();
        assert!(fmt_cleared.translate.api_key.is_empty(), "更换接口格式不应沿用旧密钥");
        assert_eq!(fmt_cleared.cloud_ocr.mistral_api_key, "mk-existing-mistral");

        // 4. 导入文件显式提供新密钥时，新密钥优先覆盖旧密钥
        let override_path = dir.join("override.toml");
        let mut with_new_keys = current.clone();
        with_new_keys.translate.api_key = "sk-brand-new".into();
        with_new_keys.cloud_ocr.mistral_api_key = "mk-brand-new".into();
        let raw_new = toml::to_string_pretty(&with_new_keys).unwrap();
        std::fs::write(&override_path, raw_new).unwrap();

        let overridden = current.import_preserving_keys(&override_path).unwrap();
        assert_eq!(overridden.translate.api_key, "sk-brand-new");
        assert_eq!(overridden.cloud_ocr.mistral_api_key, "mk-brand-new");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
