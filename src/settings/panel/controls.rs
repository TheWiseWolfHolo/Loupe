// SPDX-License-Identifier: GPL-3.0-only
//! 设置面板控件模型与布局：左侧分类导航 + 右侧内容区。

use crate::overlay::geometry::SelRect;
use crate::settings::{ToolbarGroup, ToolbarSlot};

mod keyrows;
mod keys;
mod layout;
mod scale;
mod sections;
pub use keyrows::*;
pub use keys::*;
pub use layout::*;
pub use scale::*;

/// 窗口内容总宽（横向桌面窗口，宽高比约 1.4）。
pub const W: i32 = 760;
/// 窗口内容总高：固定值，避免切换分类时窗口上下跳动（保持横向 720×576）。
pub const H: i32 = 680;
/// 左侧导航栏宽。
pub const NAV_W: i32 = 124;
/// 左侧导航栏顶部呼吸留白（不贴紧标题栏）。
pub const NAV_TOP_PAD: i32 = 8;
/// 左右边距。
pub const PAD: i32 = 34;
/// 导航项高度。
pub const NAV_H: i32 = 44;
/// 右侧内容区顶部节标题高度。
pub const CONTENT_HEADER_H: i32 = 52;
/// 内容行高度。
pub const ROW_H: i32 = 34;
/// 工具栏页标签片所在行的行高。
pub const CHIP_ROW_H: i32 = 44;
/// 组小标题行高（含与上一组的间距）。
pub const HEAD_H: i32 = 38;
/// 行标签字号。
pub const LABEL_FONT: f32 = 13.5;
/// 两列排布时的列间距（快捷键页与「工具栏」页，见 `layout`）。
pub const GRID_GAP: i32 = 8;
/// 单元格内容的水平内边距（多列排布：单元格比整行窄，内边距略小）。
pub const CELLPAD: i32 = 16;
/// 悬停高亮矩形相对内容外扩的距离（让高亮四周留出余量，不再紧贴控件）。
pub const HOVER_PAD: i32 = 10;
/// 「工具栏」页的组头行高度（比标准行矮，五组标题不占太多竖向空间）。
/// 从 26 收到 24：工具组多了一个「移动」按钮（ 11 个 / 5 列 = 3 行），
/// 页脚提示与最后一排开关之间的呼吸空间只剩 2px，靠这 10px 补回。
pub const GROUP_H: i32 = 24;
/// 「工具栏」页单元格的水平内边距（多列布局，比整行小）。
pub const CELL_PAD: i32 = 6;
/// 开关胶囊宽度（绘制与命中共用，避免两处各写一份）。
pub const TOGGLE_W: i32 = 36;
/// 快捷键行右侧清除按钮边长（与键帽同高，视觉上齐平）。
pub const CLEAR_BTN: i32 = 24;
/// 键帽与清除按钮之间的间隔。
pub const CLEAR_GAP: i32 = 8;
/// 快捷键单元格高度（回归「标签左、键帽右」并排后与标准行同高）。
pub const KEY_ROW_H: i32 = 32;
/// 键帽框宽度：能装下 `Ctrl+Shift+S` 与「按下新键…」即可（右侧固定宽，标签区才稳定）。
pub const KEYCAP_W: i32 = 116;
/// 键帽框高度（与清除按钮同高，视觉上齐平）。
pub const KEYCAP_H: i32 = 24;
/// 路径模板输入框的高度：比行矮，留出上下呼吸空间。
pub const INPUT_H: i32 = 28;
/// 「模型」页子页签栏的高度。
pub const TAB_H: i32 = 32;
/// 子页签内选中胶囊相对外槽的内缩距离。
pub const TAB_INSET: i32 = 3;

/// 「模型」页的子页签。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum AiTab {
    #[default]
    Model,
    CloudOcr,
    Prompts,
}

impl AiTab {
    pub const ALL: [AiTab; 3] = [AiTab::Model, AiTab::CloudOcr, AiTab::Prompts];

    pub const fn title(self) -> &'static str {
        match self {
            AiTab::Model => "接口",
            AiTab::CloudOcr => "OCR",
            AiTab::Prompts => "提示词",
        }
    }
}

/// 「提示词」子页签当前选中的提示词槽位。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum PromptSlot {
    #[default]
    Translate,
    VisionTranslate,
    Ocr,
    Formula,
}

impl PromptSlot {
    pub const ALL: [PromptSlot; 4] = [
        PromptSlot::Translate,
        PromptSlot::VisionTranslate,
        PromptSlot::Ocr,
        PromptSlot::Formula,
    ];

    pub const fn title(self) -> &'static str {
        match self {
            PromptSlot::Translate => "文本翻译",
            PromptSlot::VisionTranslate => "看图直译",
            PromptSlot::Ocr => "云端 OCR",
            PromptSlot::Formula => "公式识别",
        }
    }

    pub const fn default_text(self) -> &'static str {
        match self {
            PromptSlot::Translate => crate::translate::DEFAULT_TRANSLATE_PROMPT,
            PromptSlot::VisionTranslate => crate::translate::DEFAULT_VISION_TRANSLATE_PROMPT,
            PromptSlot::Ocr => crate::translate::DEFAULT_OCR_PROMPT,
            PromptSlot::Formula => crate::translate::DEFAULT_FORMULA_PROMPT,
        }
    }

    pub const fn supports_target(self) -> bool {
        matches!(self, PromptSlot::Translate | PromptSlot::VisionTranslate)
    }

    pub fn stored(self, t: &crate::translate::TranslateConfig) -> &str {
        match self {
            PromptSlot::Translate => &t.translate_prompt,
            PromptSlot::VisionTranslate => &t.vision_translate_prompt,
            PromptSlot::Ocr => &t.ocr_prompt,
            PromptSlot::Formula => &t.formula_prompt,
        }
    }

    pub fn stored_mut(self, t: &mut crate::translate::TranslateConfig) -> &mut String {
        match self {
            PromptSlot::Translate => &mut t.translate_prompt,
            PromptSlot::VisionTranslate => &mut t.vision_translate_prompt,
            PromptSlot::Ocr => &mut t.ocr_prompt,
            PromptSlot::Formula => &mut t.formula_prompt,
        }
    }

    /// 编辑器展示的实际文本：配置留空时直接呈现内置默认提示词全文。
    pub fn effective_text(self, t: &crate::translate::TranslateConfig) -> String {
        let s = self.stored(t);
        if s.trim().is_empty() {
            self.default_text().to_string()
        } else {
            s.to_string()
        }
    }

    /// 持久化规范化：留空或与内置默认一致时存空串，否则保留多行原文。
    pub fn normalize_for_save(self, raw: &str) -> String {
        let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
        let trimmed = normalized.trim();
        if trimmed.is_empty() || trimmed == self.default_text().trim() {
            String::new()
        } else {
            normalized
        }
    }
}

/// 分类页。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Section {
    General,
    /// 工具栏可见性：逐元素显隐 + 组头全显 / 全隐。
    Toolbar,
    Hotkeys,
    Save,
    /// 截图、贴图、录屏按键提示的细节偏好。
    Tuning,
    /// 模型（接口、OCR 与系统提示词）。
    Translate,
    About,
}

impl Section {
    pub const ALL: [Section; 7] = [
        Section::General,
        Section::Tuning,
        Section::Toolbar,
        Section::Hotkeys,
        Section::Save,
        Section::Translate,
        Section::About,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Section::General => "通用",
            Section::Toolbar => "工具栏",
            Section::Hotkeys => "快捷键",
            Section::Save => "保存",
            Section::Tuning => "细节",
            Section::Translate => "模型",
            Section::About => "关于",
        }
    }
}

/// 控件 ID。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RowId {
    /// 开机自启开关。
    Autostart,
    /// 连按两次退出开关：有未保存标注时，同一键连按两次才退出。
    ConfirmCancel,
    /// 截图热键。
    HotkeyShot,
    /// 贴图热键。
    HotkeyPin,
    HotkeyTogglePins,
    HotkeyRecord,
    HotkeyRestorePin,
    HotkeyCustomShot,
    HotkeyLivePin,
    HotkeyTopmost,
    HotkeySteps,
    HotkeyExplorerPin,
    /// 再次截图键（覆盖层内按下，默认 Ctrl+Shift+1）：当前画面作为新底图重新框选。
    HotkeyRecapture,
    /// 保存（另存为对话框）键（默认 Ctrl+S）：覆盖层内带修饰键的组合键。
    HotkeySave,
    /// 快速保存键（默认 Ctrl+Shift+S）：按模板路径直接落盘。
    HotkeyQuickSave,
    /// 贴图边框切换热键（默认 Y）。
    HotkeyBorder,
    /// 长截图键（覆盖层内按下，默认 L）。
    HotkeyLongshot,
    /// 全屏键（覆盖层内按下，默认 F）：光标所在显示器的整屏作为选区。
    HotkeyFullscreen,
    /// 上次区域键（覆盖层内按下，默认 R）：复用上次框选区域。
    HotkeyLastArea,
    /// 工具切换键：移动选区（框选完成后的缺省态；开 = 指针）。
    ToolMove,
    /// 工具切换键：矩形 / 箭头 / 文本 / 模糊 / 荧光笔 / 高亮。
    ToolRect,
    ToolArrow,
    ToolText,
    ToolBlur,
    ToolHighlight,
    ToolGlow,
    /// 工具切换键：序号标记。
    ToolNumber,
    /// 工具切换键：直线。
    ToolLine,
    /// 工具切换键：椭圆。
    ToolEllipse,
    /// 工具切换键：手绘自由笔画。
    ToolFreehand,
    /// 一键恢复默认快捷键（快捷键页底部）。
    ResetKeys,
    /// 贴图位置：屏幕中间。开 = 居中，关 = 原位置。
    PinPosCenter,
    /// 双击贴图动作：开 = 缩略图折叠，关 = 关闭贴图。
    PinDoubleClick,
    /// 双击选区空白的动作：开 = 贴到屏幕，关 = 复制截图。
    DoubleClick,
    /// 识别文字并复制之后：退出、贴出文字或留在选字态。
    OcrAfterCopy,
    /// 识别文字后复制分段选择点击项（只由点击/键盘分发，不占布局）。
    OcrAfterCopyPick(u8),
    /// 翻译页：接口格式、接口地址、模型、密钥、译文语言、回退语种、翻译方式、思考强度。
    TranslateFormat,
    TranslateBase,
    TranslateModel,
    TranslateKey,
    TranslateTarget,
    TranslateFallback,
    TranslateVision,
    TranslateThinking,
    /// 云端 OCR 页：默认引擎、直通开关、状态说明与 Mistral 接口字段。
    CloudOcrEngine,
    /// 云端 OCR 分段选择里选中的一项。只由点击分发，不占布局。
    CloudOcrPick(u8),
    /// 识字时默认直通云端开关（云端引擎选中时展示）。
    CloudOcrDirect,
    CloudOcrNote,
    MistralBase,
    MistralModel,
    MistralKey,
    /// 提示词页：槽位选择、多行提示词编辑卡片与恢复默认按钮。
    PromptSlot,
    /// 提示词槽位分段选择点击项（只由点击分发，不占布局）。
    PromptSlotPick(u8),
    PromptEditor,
    ResetPrompts,
    /// 细节页：选区边框、未选区域压暗、辅助线、带鼠标指针。
    TuneBorder,
    TuneDim,
    TuneGuides,
    TuneCursor,
    /// 细节页：贴图不透明度、缩放步长、中键动作、阴影。
    TuneOpacity,
    TuneZoom,
    TuneMiddle,
    TuneShadow,
    /// 细节页：按键提示的显示时长与个数、音频增益与扩展开关。
    TuneKeyTime,
    TuneKeyMax,
    TuneSmoothCursor,
    TuneKeepLayout,
    TuneGlobalMouse,
    /// 禁用鼠标滚轮切换标注工具。
    TuneDisableWheel,
    /// 贴图按两次 Esc 确认关闭。
    TunePinEscConfirm,
    /// 贴图跨虚拟桌面显示。
    PinAllDesktops,
    /// 摇晃贴图隐藏其他贴图。
    PinShakeHideOthers,
    /// 离线 AI 擦除（MI-GAN ONNX）模型状态与下载按钮。
    MiganModel,
    /// 高分屏复制按 100% 逻辑缩放。
    CopyLogicalScale,
    /// 长截图自动去除纯色边缘。
    LongshotTrimMargin,
    /// 录屏系统音量增益（0%..=200%）。
    RecordSysGain,
    /// 录屏麦克风音量增益（0%..=200%）。
    RecordMicGain,
    /// 录屏编码完成后自动退出录屏条。
    RecordExitAfterEncode,
    /// 快捷键页：Windows 截图工具接管 PrintScreen 的提示条。
    PrintScreenHint,
    /// 细节页分段行里选中的一项：（`tuning_page::SEG_ROWS` 的下标, 第几项）。只由点击分发，不占布局。
    TunePick(u8, u8),
    /// 思考参数的写法（下拉）。
    TranslateDialect,
    /// 翻译页分段选择里选中的一项：（是否思考那一行, 第几项）。只由点击分发，不占布局。
    TranslatePick(bool, u8),
    /// 窗口吸附：默认开，关闭后行为与未实现本项时一致。
    WindowSnap,
    /// 控件级捕捉（二级）：在整窗吸附上再下钻到 UIA 子控件。
    ControlSnap,
    /// 全屏游戏时暂停热键（默认关闭）。
    FullscreenPauseHotkeys,
    /// 启动时恢复未关闭贴图（默认开启）。
    RestorePinsOnStartup,
    ShotHistory,
    /// 资源管理器图片右键「使用 Loupe 贴图」（纯 HKCU，零 UAC）。
    ExplorerContextMenu,
    /// 导出本地配置（纯本地 TOML）。
    ExportConfig,
    /// 导入本地配置（纯本地 TOML）。
    ImportConfig,
    /// 打开日志文件夹：长截图日志常开，用户只需把文件取出来；
    /// 按钮行为复用 `output::quick::open_folder`。
    OpenLogFolder,
    /// 快捷键页的组小标题。
    KeyHeading(KeyGroup),
    /// 通用页的组小标题（序号只用于区分）。
    Heading(u8),
    /// 主题：跟随系统。
    ThemeFollow,
    /// 主题：浅色。
    ThemeLight,
    /// 主题：深色。
    ThemeDark,
    /// 界面缩放：自动（按显示器 DPI + 分辨率）。
    UiScaleAuto,
    /// 界面缩放：固定 100%。
    UiScale100,
    /// 界面缩放：固定 125%。
    UiScale125,
    /// 界面缩放：固定 150%。
    UiScale150,
    /// 界面缩放：固定 175%。
    UiScale175,
    /// 界面缩放：固定 200%。
    UiScale200,
    // 旧版只有一个「整条路径模板」输入框（`QuickTemplate`），改成目录 + 文件名。
    /// 关于（版本与构建信息）。
    About,
    /// 关于页：手动检查更新 / 下载安装按钮（检查 GitHub Releases 更新清单）。
    CheckUpdate,
    /// 关于页：启动时自动检查更新开关（默认关，零静默外连）。
    AutoCheckUpdate,
    /// 关于页：打开开源仓库主页（GPL-3.0-only）。
    AboutRepo,
    /// 关于页：打开第三方组件声明与许可页面。
    AboutThirdParty,
    /// 关于页：打开问题反馈页（GitHub Issues）。
    AboutIssue,
    /// 复制系统诊断信息按钮（作为「关于」行右侧按钮，不单独占行）。
    CopyInfo,
    /// 快速保存后显示通知（默认开）。
    SaveNotify,
    /// 快速保存同时复制到剪贴板（默认关）。
    SaveCopy,
    /// 保存目录：只读一行，点击 = 用资源管理器选目录。
    QuickDir,
    /// 文件名模板：自绘输入框（不含扩展名，可含变量）。
    QuickName,
    /// 保存格式下拉（PNG / JPEG / WebP）。
    QuickFormat,
    /// 同名策略下拉（自动加序号 / 覆盖）。
    QuickOnExist,
    /// 模板预览（只读）：渲染后的真实路径。**纯展示、不可点**（修订：
    /// 曾经点它会弹资源管理器，误点代价大且不是用户预期）。
    QuickPreview,
    /// 打开模板目录。
    SaveOpenFolder,
    /// 变量说明（展开浮层，列出所有可用变量）。
    VarHelp,
    /// 工具栏元素显隐开关：一个元素一行（多列排布）。
    Toolbar(ToolbarSlot),
    /// 工具栏组头：整组全显 / 全隐，部分可见时半选。
    ToolbarGroup(ToolbarGroup),
}

/// 行控件类型。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RowKind {
    /// 开关（整行可点）。
    Toggle,
    /// 组头：组名 + 紧跟组名的三态勾选框（整组全显 / 全隐）。
    Group,
    /// 热键捕获按钮（点右侧区域进入捕获）。
    KeyCap,
    /// 分段选择：互斥选项并排在一行里（`segmented`）。
    Segmented,
    /// 组小标题：只有文字和一条细线，不可点。
    Heading,
    /// 只读：左侧标签 + 右侧说明文本。
    Readonly,
    /// 关于块：左侧产品名、右侧版本与诊断按钮。
    About,
    /// 操作按钮行：右侧按钮，点击执行动作。
    Button,
    /// 文本输入框（「保存」页路径模板与「模型」页单行配置）。
    TextInput,
    /// 多行文本编辑卡片（「模型 → 提示词」）。
    MultiLineText,
    /// 下拉选择：点开一层真列表（`Panel::open_select`），点选项生效。
    Select,
    /// 步进数值调节（例如录屏音量百分比 `0%..=200%`）。
    Stepper,
}

/// 布局项：导航项、「模型」页子页签、或内容行。
#[derive(Debug)]
pub enum Item {
    Nav(Section),
    Tab(Tab),
    Row(Row),
}

/// 顶部子页签几何与标识（绘制与命中共用）。
#[derive(Debug)]
pub struct Tab {
    pub tab: AiTab,
    pub rect: SelRect,
}

/// 单行控件几何与标识。
#[derive(Clone, Copy, Debug)]
pub struct Row {
    pub id: RowId,
    pub kind: RowKind,
    pub label: &'static str,
    /// 标签左内边距（含 DPI 缩放）：整行为 `PAD`，两列单元格较小。
    pub label_pad: i32,
    /// 悬停高亮矩形：内容区四周外扩 `HOVER_PAD`（含圆角绘制），保证高亮有内边距。
    pub hover: SelRect,
    /// 整行矩形（命中区）。
    pub rect: SelRect,
    /// 右侧控件区（开关/按键框/说明文本）。
    pub control: SelRect,
    /// 快捷键或截图历史的清空按钮。其他行使用空矩形。
    /// 与 `control` 分开命中：点键帽进捕获态，点这里是直接清空。
    pub clear: SelRect,
}

/// 面板内容布局：导航项 + 当前分类的行 + 总高度。
#[derive(Debug)]
pub struct Layout {
    pub items: Vec<Item>,
    pub height: i32,
    /// 子页签外槽矩形（`None` 表示当前页无子页签）。绘制时先画外槽，再画各胶囊。
    pub tab_bar: Option<SelRect>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_has_nav_and_rows() {
        let l = layout(Section::General, 1.0);
        let nav: Vec<_> = l
            .items
            .iter()
            .filter_map(|i| match i {
                Item::Nav(s) => Some(*s),
                _ => None,
            })
            .collect();
        assert_eq!(nav, Section::ALL);
        let rows: Vec<_> = l
            .items
            .iter()
            .filter_map(|i| match i {
                Item::Row(r) => Some(r.id),
                _ => None,
            })
            .collect();
        assert!(rows.contains(&RowId::Autostart));
        assert!(rows.contains(&RowId::WindowSnap));
        assert!(l.height > 0);
    }

    /// 桌面窗口比例：任何分类页的内容都不得把窗口撑高（宽必须大于高），
    /// 行数最多的快捷键页（三列排布后 6 行 + 2 行）也必须落在固定高内。
    #[test]
    fn panel_stays_landscape_for_every_section() {
        for s in [1.0f32, 1.5, 2.0] {
            for sec in Section::ALL {
                let l = layout(sec, s);
                assert!(
                    l.height <= (H as f32 * s) as i32,
                    "{sec:?} @{s}x 内容 {} 超过固定高",
                    l.height
                );
                assert!(
                    l.height < (W as f32 * s) as i32,
                    "{sec:?} @{s}x 变成高 ≥ 宽：{} vs {}",
                    l.height,
                    (W as f32 * s) as i32
                );
            }
            assert_eq!(
                layout(Section::Hotkeys, s).height,
                (H as f32 * s) as i32,
                "@{s}x 快捷键页应落在固定高内"
            );
        }
    }

    /// `KEY_ROWS` 中的每一行都必须恰好归入一个分组。
    /// 漏归组的新行会在面板上直接消失（改表忘填 group 的静默错）。
    #[test]
    fn every_key_row_belongs_to_exactly_one_group() {
        assert_eq!(KEY_ROWS.len(), 28);
        assert_eq!(rows_of(KeyGroup::Global).count(), 8);
        let mut seen: Vec<RowId> = Vec::new();
        for g in KeyGroup::ALL {
            for spec in rows_of(g) {
                assert!(!seen.contains(&spec.id), "{:?} 同时出现在多个组里", spec.id);
                seen.push(spec.id);
            }
        }
        assert_eq!(seen.len(), KEY_ROWS.len(), "有行没归组（或归了不存在的组）");
        for spec in &KEY_ROWS {
            assert!(seen.contains(&spec.id), "{:?} 没有被任何子页签收录", spec.id);
        }
    }

    /// 快捷键单元格：标签左、键帽右，两者同一行；键帽框垂直居中且不高出单元格。
    #[test]
    fn keycap_label_and_caps_side_by_side() {
        for scale in [1.0f32, 1.25, 1.5, 2.0] {
            let l = layout(Section::Hotkeys, scale);
            for item in &l.items {
                let Item::Row(r) = item else { continue };
                if r.kind != RowKind::KeyCap {
                    continue;
                }
                let top_gap = r.control.y - r.rect.y;
                let bottom_gap = r.rect.y + r.rect.h - (r.control.y + r.control.h);
                assert!((top_gap - bottom_gap).abs() <= 2, "{:?} @{scale}x 键帽应垂直居中", r.id);
                assert!(r.control.h <= r.rect.h, "{:?} @{scale}x 键帽不应高出单元格", r.id);
                assert!(r.control.x > r.rect.x, "{:?} @{scale}x 键帽应在标签右侧", r.id);
            }
        }
    }

    #[test]
    fn each_section_has_its_rows() {
        for sec in Section::ALL {
            let l = layout(sec, 1.0);
            let rows: Vec<_> = l
                .items
                .iter()
                .filter_map(|i| match i {
                    Item::Row(r) => Some(r.id),
                    _ => None,
                })
                .collect();
            let expected = match sec {
                Section::General => vec![
                    RowId::Heading(0),
                    RowId::ThemeFollow,
                    RowId::UiScaleAuto,
                    RowId::Heading(1),
                    RowId::Autostart,
                    RowId::FullscreenPauseHotkeys,
                    RowId::ConfirmCancel,
                    RowId::Heading(2),
                    RowId::DoubleClick,
                    RowId::OcrAfterCopy,
                    RowId::WindowSnap,
                    RowId::ControlSnap,
                    RowId::ShotHistory,
                    RowId::Heading(3),
                    RowId::PinPosCenter,
                    RowId::PinDoubleClick,
                    RowId::RestorePinsOnStartup,
                    RowId::ExplorerContextMenu,
                ],
                Section::Hotkeys => {
                    // 标题行的恢复默认按钮 + 四组（组标题后跟该组键位）
                    let mut want = vec![RowId::ResetKeys];
                    for g in KeyGroup::ALL {
                        want.push(RowId::KeyHeading(g));
                        want.extend(rows_of(g).map(|s| s.id));
                    }
                    want
                }
                Section::Save => vec![
                    RowId::Heading(6),
                    RowId::QuickDir,
                    RowId::QuickName,
                    RowId::VarHelp,
                    RowId::QuickFormat,
                    RowId::QuickOnExist,
                    RowId::QuickPreview,
                    RowId::SaveOpenFolder,
                    RowId::Heading(7),
                    RowId::SaveNotify,
                    RowId::SaveCopy,
                ],
                Section::Tuning => vec![
                    RowId::Heading(10),
                    RowId::TuneBorder,
                    RowId::TuneDim,
                    RowId::TuneGuides,
                    RowId::TuneCursor,
                    RowId::TuneDisableWheel,
                    RowId::CopyLogicalScale,
                    RowId::LongshotTrimMargin,
                    RowId::TuneKeepLayout,
                    RowId::TuneGlobalMouse,
                    RowId::Heading(11),
                    RowId::TuneOpacity,
                    RowId::TuneZoom,
                    RowId::TuneMiddle,
                    RowId::TuneShadow,
                    RowId::TunePinEscConfirm,
                    RowId::PinAllDesktops,
                    RowId::PinShakeHideOthers,
                    RowId::Heading(12),
                    RowId::TuneSmoothCursor,
                    RowId::RecordExitAfterEncode,
                    RowId::TuneKeyTime,
                    RowId::TuneKeyMax,
                    RowId::RecordSysGain,
                    RowId::RecordMicGain,
                ],
                Section::Translate => vec![
                    RowId::Heading(8),
                    RowId::TranslateFormat,
                    RowId::TranslateBase,
                    RowId::TranslateModel,
                    RowId::TranslateKey,
                    RowId::Heading(9),
                    RowId::TranslateTarget,
                    RowId::TranslateFallback,
                    RowId::TranslateVision,
                    RowId::TranslateThinking,
                    RowId::TranslateDialect,
                ],
                Section::About => vec![
                    RowId::About,
                    RowId::Heading(4),
                    RowId::CheckUpdate,
                    RowId::AutoCheckUpdate,
                    RowId::Heading(5),
                    RowId::ExportConfig,
                    RowId::ImportConfig,
                    RowId::OpenLogFolder,
                    RowId::Heading(16),
                    RowId::AboutRepo,
                    RowId::AboutThirdParty,
                    RowId::AboutIssue,
                ],
                Section::Toolbar => {
                    // 组头 + 组内每个元素各一行（顺序即界面顺序）
                    let mut rows = Vec::new();
                    for g in ToolbarGroup::ALL {
                        rows.push(RowId::ToolbarGroup(g));
                        rows.extend(g.slots().iter().map(|s| RowId::Toolbar(*s)));
                    }
                    rows
                }
            };
            assert_eq!(rows, expected, "节 {sec:?} 行集合错误");
        }
    }

    /// 快捷键行（标签左、键帽右）：键帽框固定宽、清除按钮在框外侧不压键帽；
    /// 标签在框左且不与键帽重叠。
    #[test]
    fn keycap_rows_have_clear_button() {
        for scale in [1.0f32, 1.5, 2.0] {
            {
                let l = layout(Section::Hotkeys, scale);
                for item in &l.items {
                    let Item::Row(r) = item else { continue };
                    if r.kind == RowKind::KeyCap {
                        assert!(r.clear.w > 0 && r.clear.h > 0, "{:?} 应有清除按钮", r.id);
                        assert!(
                            r.control.x + r.control.w <= r.clear.x,
                            "@{scale}x {:?} 键帽框不应与清除按钮重叠",
                            r.id
                        );
                        assert!(r.clear.x + r.clear.w <= r.rect.x + r.rect.w, "清除按钮越出单元格");
                        // 标签区：从单元格左内缘到键帽框左缘，必须放得下真实字宽
                        let spec = crate::render::text::FontSpec::ui(14.5 * scale);
                        let (lw, _) = crate::render::text::measure(r.label, &spec);
                        let avail = (r.control.x - (r.rect.x + r.label_pad)) as f32;
                        assert!(lw <= avail, "@{scale}x「{}」宽 {lw}px，超过标签区 {avail}px", r.label);
                    } else {
                        assert_eq!(r.clear.w, 0, "{:?} 非键帽行不应有清除按钮", r.id);
                    }
                }
            }
        }
    }

    #[test]
    fn rows_do_not_overlap_nav() {
        let l = layout(Section::Hotkeys, 1.0);
        for item in &l.items {
            if let Item::Row(r) = item {
                assert!(r.rect.x >= NAV_W, "内容行不得进入导航区：{r:?}");
            }
        }
    }

    /// 通用页的标签必须横得下（含新增的「长截图日志（不含密码，可删）」）：
    /// 标准行的标签区 = 从 `rect.x + label_pad` 到控件区左缘，超了会和右侧控件叠在一起。
    #[test]
    fn general_labels_fit_before_controls() {
        for scale in [1.0f32, 1.25, 1.5, 2.0] {
            let spec = crate::render::text::FontSpec::ui(14.5 * scale);
            let l = layout(Section::General, scale);
            let mut avail = 0i32;
            for item in &l.items {
                let Item::Row(r) = item else { continue };
                let (lw, _) = crate::render::text::measure(r.label, &spec);
                let w = r.control.x - (r.rect.x + r.label_pad);
                assert!(lw <= w as f32, "@{scale}x「{}」宽 {lw}px，超过标签区 {w}px", r.label);
                avail = w;
            }
            // 开关行文案随状态变：动态写法同样要放得下
            for text in ["贴图位置·屏幕中间", "双击选区空白·贴到屏幕"] {
                let (lw, _) = crate::render::text::measure(text, &spec);
                assert!(lw <= avail as f32, "@{scale}x 动态文案「{text}」超过标签区 {avail}px");
            }
        }
    }

    /// 「工具栏」页单元格必须容得下「标签 + 开关」（5 列很窄，标签太长会压到开关上）。
    /// 用真实字体量宽，改标签或改列数时能当场报错；每档缩放都查（单元格宽是整除，
    /// 余数随缩放变化，1.0 下放得下不等于 1.5 下也放得下）。
    #[test]
    fn toolbar_cells_fit_label_and_toggle() {
        let total = crate::settings::ToolbarSlot::all().count();
        for scale in [1.0f32, 1.25, 1.5, 2.0] {
            let l = layout(Section::Toolbar, scale);
            let mut cells = 0;
            for item in &l.items {
                let Item::Row(r) = item else { continue };
                let RowId::Toolbar(slot) = r.id else { continue };
                cells += 1;
                let spec = crate::render::text::FontSpec::ui(14.5 * scale);
                let (label_w, _) = crate::render::text::measure(slot.label(), &spec);
                let avail = (r.control.x - (r.rect.x + r.label_pad)) as f32;
                assert!(
                    label_w <= avail,
                    "@{scale}x 「{}」宽 {label_w}px，超过单元格可用宽度 {avail}px",
                    slot.label()
                );
                assert!(
                    r.control.x + r.control.w <= r.rect.x + r.rect.w,
                    "@{scale}x 「{}」的开关超出单元格",
                    slot.label()
                );
            }
            assert_eq!(cells, total, "@{scale}x 每个元素都应有开关单元格");
        }
    }

    #[test]
    fn window_is_wider_than_tall() {
        for sec in Section::ALL {
            let l = layout(sec, 1.0);
            assert!(W > l.height, "{sec:?} 窗口应横向（宽 {W} vs 高 {}）", l.height);
        }
    }

    #[test]
    fn rows_fit_inside_window_at_any_scale() {
        for scale in [1.0f32, 1.25, 1.5, 2.0] {
            let w = (W as f32 * scale) as i32;
            for sec in Section::ALL {
                let l = layout(sec, scale);
                for item in &l.items {
                    if let Item::Row(r) = item {
                        assert!(r.rect.x + r.rect.w <= w, "{sec:?} 行超出右边界");
                        assert!(r.rect.y + r.rect.h <= l.height, "{sec:?} 行超出下边界");
                        assert!(r.control.x >= r.rect.x, "{:?} @{scale}x 控件区应在行内", r.id);
                    }
                }
            }
        }
    }

    #[test]
    fn tuning_labels_fit_before_controls_at_any_scale() {
        for scale in [1.0f32, 1.25, 1.5, 2.0] {
            let mut panel = super::super::Panel::for_test(Section::Tuning, crate::theme::Theme::Light);
            panel.scale = scale;
            let spec = crate::render::text::FontSpec::ui(LABEL_FONT * scale);
            let l = panel.layout();
            for item in &l.items {
                let Item::Row(r) = item else { continue };
                if r.kind == RowKind::Heading {
                    continue;
                }
                let control_left = match r.kind {
                    RowKind::Toggle => super::super::widgets::toggle_track_rect(&panel, r).x,
                    RowKind::Segmented => super::super::segmented::rects(&panel, r).0.x,
                    RowKind::Stepper => super::super::widgets::stepper_rects(&panel, r).0.x,
                    _ => r.control.x,
                };
                let (lw, _) = crate::render::text::measure(r.label, &spec);
                let avail = (control_left - (r.rect.x + r.label_pad)) as f32;
                assert!(
                    lw + 6.0 * scale <= avail,
                    "@{scale}x 细节页「{}」宽 {lw:.1}px 超过可用宽度 {avail:.1}px",
                    r.label
                );
            }
        }
    }
}
