// SPDX-License-Identifier: GPL-3.0-only
//! 图标资源表：编译期嵌入 `assets/icons/ui/` 下的 SVG。
//! 文件名即变体名的小写形式，新增图标时同时改这里与资源目录（见该目录 README）。

macro_rules! icon_table {
    ($($name:ident => $path:literal),* $(,)?) => {
        /// 界面图标。绘制入口见 `crate::render::icon::draw`。
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        pub enum Icon {
            $($name),*
        }

        impl Icon {
            /// 全部图标，顺序与资源表一致（测试用）。
            pub const ALL: &'static [Icon] = &[$(Icon::$name),*];

            /// 嵌入的 SVG 源文本。
            pub fn source(self) -> &'static str {
                match self {
                    $(Icon::$name => include_str!(concat!("../../../assets/icons/ui/", $path)),)*
                }
            }
        }
    };
}

icon_table! {
    // 覆盖层工具栏第一行
    Move => "toolbar/move.svg",
    Shapes => "toolbar/shapes.svg",
    Rect => "toolbar/rect.svg",
    Arrow => "toolbar/arrow.svg",
    Text => "toolbar/text.svg",
    Highlight => "toolbar/highlight.svg",
    Blur => "toolbar/blur.svg",
    Glow => "toolbar/glow.svg",
    Loupe => "toolbar/loupe.svg",
    Number => "toolbar/number.svg",
    Line => "toolbar/line.svg",
    Ellipse => "toolbar/ellipse.svg",
    Freehand => "toolbar/freehand.svg",
    Eraser => "toolbar/eraser.svg",
    Fill => "toolbar/fill.svg",
    Undo => "toolbar/undo.svg",
    Redo => "toolbar/redo.svg",
    Ocr => "toolbar/ocr.svg",
    Pin => "toolbar/pin.svg",
    Longshot => "toolbar/longshot.svg",
    Record => "toolbar/record.svg",
    Copy => "toolbar/copy.svg",
    Save => "toolbar/save.svg",
    QuickSave => "toolbar/quick_save.svg",
    Bold => "toolbar/bold.svg",
    Italic => "toolbar/italic.svg",
    Minus => "toolbar/minus.svg",
    Plus => "toolbar/plus.svg",
    // 模糊 / 马赛克第二行图标（7 种模式 + 2 种形状 + 3 种智能打码 + 纯色自动取底色）
    BlurMosaic => "toolbar/blur_mosaic.svg",
    BlurDiamond => "toolbar/blur_diamond.svg",
    BlurHexagon => "toolbar/blur_hexagon.svg",
    BlurFrosted => "toolbar/blur_frosted.svg",
    BlurGaussian => "toolbar/blur_gaussian.svg",
    BlurSolid => "toolbar/blur_solid.svg",
    BlurInpaint => "toolbar/blur_inpaint.svg",
    BlurRect => "toolbar/blur_rect.svg",
    BlurBrush => "toolbar/blur_brush.svg",
    AutoPrivacy => "toolbar/auto_privacy.svg",
    AutoAvatar => "toolbar/auto_avatar.svg",
    AutoAllText => "toolbar/auto_all_text.svg",
    AutoBg => "toolbar/auto_bg.svg",
    // 文本第二行开关图标（底框 / 描边 / 置顶水印）
    TextCard => "toolbar/text_card.svg",
    TextOutline => "toolbar/text_outline.svg",
    Watermark => "toolbar/watermark.svg",
    // 工具栏折叠菜单、粗细弹出条与快捷视觉动作图标
    More => "toolbar/more.svg",
    StrokeWeight => "toolbar/stroke_weight.svg",
    Translate => "toolbar/translate.svg",
    TableOcr => "toolbar/table_ocr.svg",
    Latex => "toolbar/latex.svg",
    DocMd => "toolbar/doc_md.svg",
    Beautify => "toolbar/beautify.svg",
    // 状态与主栏完成/取消图标：对勾（完成并复制）与叉号（关闭/取消）
    Check => "status/check.svg",
    Cross => "status/cross.svg",
    // 设置面板：行内按钮与侧栏分类
    Delete => "panel/delete.svg",
    NavGeneral => "panel/general.svg",
    NavToolbar => "panel/toolbar.svg",
    NavHotkeys => "panel/hotkeys.svg",
    NavSave => "panel/save.svg",
    NavTranslate => "panel/translate.svg",
    NavAppearance => "panel/appearance.svg",
    NavAbout => "panel/about.svg",
    // 托盘与贴图右键菜单
    Capture => "menu/capture.svg",
    CustomArea => "menu/custom_area.svg",
    Timer => "menu/timer.svg",
    LiveWindow => "menu/live_window.svg",
    Qr => "menu/qr.svg",
    Eye => "menu/eye.svg",
    EyeOff => "menu/eye_off.svg",
    Restore => "menu/restore.svg",
    Mouse => "menu/mouse.svg",
    Settings => "menu/settings.svg",
    Power => "menu/power.svg",
    Edit => "menu/edit.svg",
    Table => "menu/table.svg",
    Doc => "menu/doc.svg",
    Barcode => "menu/barcode.svg",
    File => "menu/file.svg",
    Code => "menu/code.svg",
    Crop => "menu/crop.svg",
    Thumb => "menu/thumb.svg",
    Play => "menu/play.svg",
    RotateCw => "menu/rotate_cw.svg",
    RotateCcw => "menu/rotate_ccw.svg",
    FlipH => "menu/flip_h.svg",
    FlipV => "menu/flip_v.svg",
    Filter => "menu/filter.svg",
    Reset => "menu/reset.svg",
    Topmost => "menu/topmost.svg",
    Lock => "menu/lock.svg",
    AlignH => "menu/align_h.svg",
    AlignV => "menu/align_v.svg",
    Compare => "menu/compare.svg",
    Steps => "menu/steps.svg",
}
