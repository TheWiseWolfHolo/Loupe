// SPDX-License-Identifier: GPL-3.0-only
//! 截图、贴图和录屏按键提示的细节偏好（`config.toml` 的 `[tuning.*]`）。
//! 这些值在很深的绘制代码里用到，启动和改设置后同步到一份全局副本，用的地方直接读。

use std::sync::Mutex;

use serde::{Deserialize, Serialize};

/// OCR 导出文本的标点规范化模式。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PunctuationMode {
    /// 保持识别原文标点不变。
    #[default]
    Keep,
    /// 统一转为半角标点（保护 URL、邮箱与 Windows 路径）。
    HalfWidth,
    /// 将紧邻中日韩字符的半角标点规范化为全角标点（保护 URL、邮箱、小数与代码）。
    FullWidth,
}

impl PunctuationMode {
    pub const fn cycle(self) -> Self {
        match self {
            Self::Keep => Self::HalfWidth,
            Self::HalfWidth => Self::FullWidth,
            Self::FullWidth => Self::Keep,
        }
    }

    pub const fn menu_label(self) -> &'static str {
        match self {
            Self::Keep => "标点：原样",
            Self::HalfWidth => "标点：半角",
            Self::FullWidth => "标点：全角",
        }
    }
}

/// OCR 浮动操作条的默认复制格式（`Ctrl+C` 与回退「复制」按钮均遵守此项）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OcrCopyMode {
    /// 智能排版：自动合并段落软换行。
    #[default]
    Smart,
    /// 保留原样换行。
    Raw,
    /// 结构化 Markdown（标题、列表、表格）。
    Markdown,
}

impl OcrCopyMode {
    pub const fn primary_action(self) -> OcrPrimaryAction {
        match self {
            Self::Smart => OcrPrimaryAction::CopySmart,
            Self::Raw => OcrPrimaryAction::CopyRaw,
            Self::Markdown => OcrPrimaryAction::CopyMarkdown,
        }
    }

    pub const fn cycle(self, step: i32) -> Self {
        let idx = match self {
            Self::Smart => 0i32,
            Self::Raw => 1,
            Self::Markdown => 2,
        };
        match (idx + step).rem_euclid(3) {
            0 => Self::Smart,
            1 => Self::Raw,
            _ => Self::Markdown,
        }
    }
}

/// OCR 浮动操作条左侧可切换并跨会话记忆的主按钮动作。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OcrPrimaryAction {
    #[default]
    CopySmart,
    CopyRaw,
    CopyMarkdown,
    CloudOcr,
    Translate,
    Formula,
    Document,
}

impl OcrPrimaryAction {
    pub const fn copy_mode(self) -> Option<OcrCopyMode> {
        match self {
            Self::CopySmart => Some(OcrCopyMode::Smart),
            Self::CopyRaw => Some(OcrCopyMode::Raw),
            Self::CopyMarkdown => Some(OcrCopyMode::Markdown),
            _ => None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::CopySmart => "复制 · 排版",
            Self::CopyRaw => "复制 · 原样",
            Self::CopyMarkdown => "复制 · MD",
            Self::CloudOcr => "云端 OCR",
            Self::Translate => "翻译",
            Self::Formula => "公式",
            Self::Document => "文档",
        }
    }
}

/// 截图界面。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShotTuning {
    /// 选区边框宽度（100% 缩放下的像素，1 到 4）。
    pub border: u8,
    /// 未选区域压暗的程度（黑色遮罩的不透明度，0 到 200）。
    pub dim: u8,
    /// 框选前显示穿过光标的十字辅助线。
    pub guides: bool,
    /// 截图默认带上鼠标指针。
    pub cursor: bool,
    /// 禁用鼠标滚轮切换标注工具（默认关闭）。
    pub disable_wheel_tool_switch: bool,
}

impl Default for ShotTuning {
    fn default() -> Self {
        Self {
            border: 2,
            dim: 120,
            guides: false,
            cursor: false,
            disable_wheel_tool_switch: false,
        }
    }
}

/// 贴图上单击中键做什么。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PinMiddleClick {
    /// 还原到原始大小。
    #[default]
    Reset,
    Close,
    Nothing,
}

/// 贴图。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PinTuning {
    /// 新贴图的不透明度（百分比，20 到 100）。
    pub opacity: u8,
    /// 滚轮每格缩放多少（百分比，1 到 50）。
    pub zoom_step: u8,
    pub middle_click: PinMiddleClick,
    /// 贴图四周的阴影。
    pub shadow: bool,
    /// 按两次 `Esc` 才关闭贴图窗口（默认关闭）。
    pub esc_confirm: bool,
}

impl Default for PinTuning {
    fn default() -> Self {
        Self {
            opacity: 100,
            zoom_step: 10,
            middle_click: PinMiddleClick::Reset,
            shadow: true,
            esc_confirm: false,
        }
    }
}

/// 录屏里的按键提示。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeysTuning {
    /// 每个按键显示多久（毫秒）。
    pub show_ms: u32,
    /// 同时最多显示几个。
    pub max: u8,
}

impl Default for KeysTuning {
    fn default() -> Self {
        Self { show_ms: 1400, max: 3 }
    }
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tuning {
    /// 录屏里的鼠标指针平滑跟随。
    pub smooth_cursor: bool,
    /// 识别文字后「复制全文」保留排版（Markdown），而不是纯文本。
    pub ocr_keep_layout: bool,
    /// OCR 浮动操作条记住的主按钮（未设置时兼容旧版 `ocr_keep_layout`）。
    pub ocr_primary_action: Option<OcrPrimaryAction>,
    /// OCR 记住的复制格式（`Ctrl+C` 与回退「复制」按钮均遵守此项）。
    pub ocr_copy_mode: Option<OcrCopyMode>,
    /// OCR 导出文本的标点转换模式（默认保持原样）。
    pub ocr_punctuation: PunctuationMode,
    /// OCR 导出文本时去除多余水平空格（默认关闭）。
    pub ocr_strip_spaces: bool,
    /// 选择云端 OCR 引擎时，触发显式识字直接走云端（一步直达）。
    #[serde(default = "default_true")]
    pub cloud_ocr_direct: bool,
    /// 按住 Win 键拖动鼠标直接截图：左键贴图，中键复制，右键复制文字。
    pub global_mouse: bool,
    pub shot: ShotTuning,
    pub pin: PinTuning,
    pub keys: KeysTuning,
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            smooth_cursor: true,
            ocr_keep_layout: false,
            ocr_primary_action: None,
            ocr_copy_mode: None,
            ocr_punctuation: PunctuationMode::Keep,
            ocr_strip_spaces: false,
            cloud_ocr_direct: true,
            global_mouse: true,
            shot: ShotTuning::default(),
            pin: PinTuning::default(),
            keys: KeysTuning::default(),
        }
    }
}

impl Tuning {
    /// 当前生效的复制格式（未显式设置时兼容 `ocr_keep_layout`）。
    pub fn effective_ocr_copy_mode(&self) -> OcrCopyMode {
        self.ocr_copy_mode.unwrap_or(if self.ocr_keep_layout {
            OcrCopyMode::Markdown
        } else {
            OcrCopyMode::Smart
        })
    }

    /// 当前生效的浮动条主按钮（未显式设置时兼容 `ocr_keep_layout`）。
    pub fn effective_ocr_primary_action(&self) -> OcrPrimaryAction {
        self.ocr_primary_action.unwrap_or(if self.ocr_keep_layout {
            OcrPrimaryAction::CopyMarkdown
        } else {
            OcrPrimaryAction::CopySmart
        })
    }

    /// 把手改配置里越界的值收回合法范围。
    pub fn clamped(mut self) -> Self {
        self.shot.border = self.shot.border.clamp(1, 4);
        self.shot.dim = self.shot.dim.min(200);
        self.pin.opacity = self.pin.opacity.clamp(20, 100);
        self.pin.zoom_step = self.pin.zoom_step.clamp(1, 50);
        self.keys.show_ms = self.keys.show_ms.clamp(500, 10_000);
        self.keys.max = self.keys.max.clamp(1, 10);
        self
    }
}

static ACTIVE: Mutex<Option<Tuning>> = Mutex::new(None);

/// 启动和改设置后调用。
pub fn set(tuning: Tuning) {
    if let Ok(mut active) = ACTIVE.lock() {
        *active = Some(tuning.clamped());
    }
}

/// 当前生效的偏好；还没同步过（单元测试里）就是默认值。
pub fn get() -> Tuning {
    ACTIVE.lock().ok().and_then(|active| *active).unwrap_or_default()
}

/// 运行时切换 OCR 主按钮或复制格式并同步写回配置文件（测试环境仅更新内存副本）。
pub fn update_ocr_prefs(primary: OcrPrimaryAction, copy_mode: OcrCopyMode) {
    let mut updated = get();
    updated.ocr_primary_action = Some(primary);
    updated.ocr_copy_mode = Some(copy_mode);
    updated.ocr_keep_layout = copy_mode == OcrCopyMode::Markdown;
    set(updated);
    #[cfg(not(test))]
    {
        if let Ok(mut cfg) = super::Config::load() {
            cfg.tuning.ocr_primary_action = Some(primary);
            cfg.tuning.ocr_copy_mode = Some(copy_mode);
            cfg.tuning.ocr_keep_layout = copy_mode == OcrCopyMode::Markdown;
            cfg.save();
        }
    }
}

/// 运行时切换 OCR 标点转换模式并写回配置文件（测试环境仅更新内存副本）。
pub fn update_ocr_punctuation(mode: PunctuationMode) {
    let mut updated = get();
    updated.ocr_punctuation = mode;
    set(updated);
    #[cfg(not(test))]
    {
        if let Ok(mut cfg) = super::Config::load() {
            cfg.tuning.ocr_punctuation = mode;
            cfg.save();
        }
    }
}

/// 运行时切换 OCR 去除多余空格开关并写回配置文件（测试环境仅更新内存副本）。
pub fn update_ocr_strip_spaces(strip: bool) {
    let mut updated = get();
    updated.ocr_strip_spaces = strip;
    set(updated);
    #[cfg(not(test))]
    {
        if let Ok(mut cfg) = super::Config::load() {
            cfg.tuning.ocr_strip_spaces = strip;
            cfg.save();
        }
    }
}

/// 切换识字引擎时同步更新 `Tuning`:
/// - 切到 `Local` 且此前主按钮钉在 `CloudOcr` 时, 恢复为记住的复制格式主动作, 让直通云端立即关闭;
/// - 切到 `MistralOcr` 或 `VisionLlm` 时开启 `cloud_ocr_direct = true`, 点击识字直接走云端。
pub fn sync_tuning_for_ocr_engine(tuning: &mut Tuning, chosen: crate::translate::CloudOcrEngine) {
    match chosen {
        crate::translate::CloudOcrEngine::Local => {
            if tuning.effective_ocr_primary_action() == OcrPrimaryAction::CloudOcr {
                let copy_mode = tuning.effective_ocr_copy_mode();
                tuning.ocr_primary_action = Some(copy_mode.primary_action());
                tuning.ocr_copy_mode = Some(copy_mode);
                tuning.ocr_keep_layout = copy_mode == OcrCopyMode::Markdown;
            }
        }
        crate::translate::CloudOcrEngine::MistralOcr | crate::translate::CloudOcrEngine::VisionLlm => {
            tuning.cloud_ocr_direct = true;
        }
    }
}

/// 从截图工具栏下拉切换识字引擎: 同步更新内存中的 `cloud_ocr` 与 `tuning`,
/// 并在非测试环境按 `Config::load()` -> 仅改对应字段 -> `cfg.save()` 写回 `config.toml` (不覆盖其它字段)。
pub fn switch_ocr_engine(chosen: crate::translate::CloudOcrEngine) {
    let mut cloud = crate::translate::cloud_ocr_config();
    cloud.engine = chosen;
    crate::translate::set_cloud_ocr_config(&cloud);

    let mut updated = get();
    sync_tuning_for_ocr_engine(&mut updated, chosen);
    set(updated);

    #[cfg(not(test))]
    {
        if let Ok(mut cfg) = super::Config::load() {
            cfg.cloud_ocr.engine = chosen;
            sync_tuning_for_ocr_engine(&mut cfg.tuning, chosen);
            cfg.save();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_the_previous_hard_coded_behavior_and_partial_configs_load() {
        let t = Tuning::default();
        assert_eq!(
            (
                t.shot.border,
                t.shot.dim,
                t.shot.guides,
                t.shot.cursor,
                t.shot.disable_wheel_tool_switch
            ),
            (2, 120, false, false, false)
        );
        assert_eq!(
            (t.pin.opacity, t.pin.zoom_step, t.pin.shadow, t.pin.esc_confirm),
            (100, 10, true, false)
        );
        assert_eq!(t.pin.middle_click, PinMiddleClick::Reset);
        assert_eq!((t.keys.show_ms, t.keys.max), (1400, 3));
        assert!(t.cloud_ocr_direct);
        assert_eq!(t.effective_ocr_primary_action(), OcrPrimaryAction::CopySmart);
        assert_eq!(t.effective_ocr_copy_mode(), OcrCopyMode::Smart);

        // 旧配置仅设置了 ocr_keep_layout = true 时，主按钮与复制格式平滑兼容为 Markdown
        let legacy: Tuning = toml::from_str("ocr_keep_layout = true").unwrap();
        assert_eq!(legacy.effective_ocr_primary_action(), OcrPrimaryAction::CopyMarkdown);
        assert_eq!(legacy.effective_ocr_copy_mode(), OcrCopyMode::Markdown);
        assert_eq!(legacy.ocr_punctuation, PunctuationMode::Keep);
        assert!(!legacy.ocr_strip_spaces);
        assert!(legacy.cloud_ocr_direct);

        let loaded: Tuning =
            toml::from_str("[pin]\nopacity = 5\nmiddle_click = \"close\"\n[shot]\nborder = 9").unwrap();
        assert_eq!(loaded.pin.middle_click, PinMiddleClick::Close);
        assert_eq!(loaded.pin.zoom_step, 10, "没写的项用默认值");
        assert!(!loaded.pin.esc_confirm, "旧配置缺 esc_confirm 应回退 false");
        assert!(
            !loaded.shot.disable_wheel_tool_switch,
            "旧配置缺 disable_wheel_tool_switch 应回退 false"
        );
        let c = loaded.clamped();
        assert_eq!((c.pin.opacity, c.shot.border), (20, 4), "越界的值收回范围内");

        // 新微调字段能通过 Tuning::set / get 同步并往返
        let _guard = crate::ocr::select::OCR_GLOBAL_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut with_v016 = Tuning::default();
        with_v016.pin.esc_confirm = true;
        with_v016.shot.disable_wheel_tool_switch = true;
        let roundtrip: Tuning = toml::from_str(&toml::to_string_pretty(&with_v016).unwrap()).unwrap();
        assert!(roundtrip.pin.esc_confirm);
        assert!(roundtrip.shot.disable_wheel_tool_switch);
        set(roundtrip);
        let synced = get();
        assert!(synced.pin.esc_confirm);
        assert!(synced.shot.disable_wheel_tool_switch);
        set(Tuning::default());
    }

    #[test]
    fn ocr_prefs_roundtrip_and_cycle() {
        let cfg = Tuning {
            ocr_primary_action: Some(OcrPrimaryAction::CloudOcr),
            ocr_copy_mode: Some(OcrCopyMode::Raw),
            ocr_punctuation: PunctuationMode::HalfWidth,
            ocr_strip_spaces: true,
            cloud_ocr_direct: false,
            ..Default::default()
        };
        let text = toml::to_string_pretty(&cfg).unwrap();
        let back: Tuning = toml::from_str(&text).unwrap();
        assert_eq!(back.effective_ocr_primary_action(), OcrPrimaryAction::CloudOcr);
        assert_eq!(back.effective_ocr_copy_mode(), OcrCopyMode::Raw);
        assert_eq!(back.ocr_punctuation, PunctuationMode::HalfWidth);
        assert!(back.ocr_strip_spaces);
        assert!(!back.cloud_ocr_direct);
        assert_eq!(PunctuationMode::Keep.cycle(), PunctuationMode::HalfWidth);
        assert_eq!(PunctuationMode::HalfWidth.cycle(), PunctuationMode::FullWidth);
        assert_eq!(PunctuationMode::FullWidth.cycle(), PunctuationMode::Keep);
        assert_eq!(OcrCopyMode::Smart.cycle(1), OcrCopyMode::Raw);
        assert_eq!(OcrCopyMode::Raw.cycle(1), OcrCopyMode::Markdown);
        assert_eq!(OcrCopyMode::Markdown.cycle(1), OcrCopyMode::Smart);
        assert_eq!(OcrCopyMode::Smart.cycle(-1), OcrCopyMode::Markdown);
    }

    #[test]
    fn sync_tuning_for_ocr_engine_toggles_direct_cloud_and_resets_pinned_cloud() {
        use crate::translate::CloudOcrEngine;

        // 选云端引擎时打开 cloud_ocr_direct
        let mut t = Tuning {
            cloud_ocr_direct: false,
            ocr_copy_mode: Some(OcrCopyMode::Raw),
            ocr_primary_action: Some(OcrPrimaryAction::CloudOcr),
            ..Default::default()
        };
        sync_tuning_for_ocr_engine(&mut t, CloudOcrEngine::MistralOcr);
        assert!(t.cloud_ocr_direct);
        assert_eq!(t.effective_ocr_primary_action(), OcrPrimaryAction::CloudOcr);

        // 切回 Local 时若主按钮钉在 CloudOcr, 应恢复为记住的复制格式主动作
        sync_tuning_for_ocr_engine(&mut t, CloudOcrEngine::Local);
        assert_eq!(t.effective_ocr_primary_action(), OcrPrimaryAction::CopyRaw);
        assert_eq!(t.effective_ocr_copy_mode(), OcrCopyMode::Raw);
        assert!(!t.ocr_keep_layout);

        // 切回 Local 时若主按钮本来是 Markdown 复制, 不应被改动
        let mut md = Tuning {
            ocr_copy_mode: Some(OcrCopyMode::Markdown),
            ocr_primary_action: Some(OcrPrimaryAction::CloudOcr),
            ..Default::default()
        };
        sync_tuning_for_ocr_engine(&mut md, CloudOcrEngine::Local);
        assert_eq!(md.effective_ocr_primary_action(), OcrPrimaryAction::CopyMarkdown);
        assert!(md.ocr_keep_layout);

        // 切到 VisionLlm 同样确保 cloud_ocr_direct = true
        md.cloud_ocr_direct = false;
        sync_tuning_for_ocr_engine(&mut md, CloudOcrEngine::VisionLlm);
        assert!(md.cloud_ocr_direct);
    }
}
