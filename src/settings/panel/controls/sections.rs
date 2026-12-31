// SPDX-License-Identifier: GPL-3.0-only
//! 分类内容行：每一页要放哪些行、按什么几何排。
//! 从 `layout` 拆出（的「保存」页与快捷键子页签把那边撑过 300 行）：
//! 几何原语（`mk_row` 等）留在 `layout`，这里只负责「哪一页有哪些行」。

use crate::overlay::geometry::SelRect;

use crate::settings::ToolbarGroup;

use super::{
    AiTab, CELLPAD, CHIP_ROW_H, GRID_GAP, GROUP_H, HEAD_H, Item, KEY_ROW_H, KEYCAP_W, KeyGroup, KeyRowSpec, LABEL_FONT,
    NAV_W, PAD, ROW_H, RowId, RowKind, Section, TAB_H, TAB_INSET, TOGGLE_W, Tab, W, mk_key_cell, mk_row, mk_row_tall,
    mk_row_wide, mk_toggle_cell, mk_tuning_cell, rows_of,
};

/// 步进控件宽度（与 `widgets::STEPPER_W` 一致）。
const STEPPER_W: i32 = 110;

/// 指定分类的内容行。
#[allow(clippy::too_many_arguments)]
pub(super) fn section_rows(
    section: Section,
    y0: i32,
    s: f32,
    ai_tab: AiTab,
    ocr_engine: crate::translate::CloudOcrEngine,
    printscreen_after: Option<RowId>,
    tab_bar: &mut Option<SelRect>,
    items: &mut Vec<Item>,
) {
    let mut y = y0;
    let row_h = (ROW_H as f32 * s) as i32;
    let push = |id: RowId, kind: RowKind, label: &'static str, y: &mut i32, items: &mut Vec<Item>| {
        items.push(Item::Row(mk_row(id, kind, label, *y, s)));
        *y += row_h;
    };
    let head = |n: u8, title: &'static str, y: &mut i32, items: &mut Vec<Item>| {
        push_head(RowId::Heading(n), title, y, s, items);
    };
    match section {
        Section::General => {
            head(0, "外观", &mut y, items);
            push(RowId::ThemeFollow, RowKind::Segmented, "主题", &mut y, items);
            push(RowId::UiScaleAuto, RowKind::Segmented, "界面缩放", &mut y, items);
            head(1, "启动与热键", &mut y, items);
            push(RowId::Autostart, RowKind::Toggle, "开机自启", &mut y, items);
            push(
                RowId::FullscreenPauseHotkeys,
                RowKind::Toggle,
                "全屏游戏时暂停热键",
                &mut y,
                items,
            );
            push(
                RowId::ConfirmCancel,
                RowKind::Toggle,
                "有标注时连按两次 Esc 才退出",
                &mut y,
                items,
            );
            head(2, "截图", &mut y, items);
            push(RowId::DoubleClick, RowKind::Segmented, "双击选区", &mut y, items);
            push(RowId::OcrAfterCopy, RowKind::Segmented, "识别文字后复制", &mut y, items);
            push(RowId::WindowSnap, RowKind::Toggle, "吸附窗口", &mut y, items);
            push(RowId::ControlSnap, RowKind::Toggle, "吸附窗口内的控件", &mut y, items);
            items.push(Item::Row(shot_history_row(y, s, row_h)));
            y += row_h;
            head(3, "贴图", &mut y, items);
            push(RowId::PinPosCenter, RowKind::Segmented, "新贴图的位置", &mut y, items);
            push(RowId::PinDoubleClick, RowKind::Segmented, "双击贴图", &mut y, items);
            push(
                RowId::RestorePinsOnStartup,
                RowKind::Toggle,
                "启动时恢复未关闭的贴图",
                &mut y,
                items,
            );
            push(
                RowId::ExplorerContextMenu,
                RowKind::Toggle,
                "图片右键菜单「使用 Loupe 贴图」",
                &mut y,
                items,
            );
        }
        Section::Toolbar => toolbar_rows(y, s, items),
        Section::Hotkeys => hotkey_rows(y0, s, printscreen_after, items),
        Section::Save => save_rows(y, s, items),
        Section::Tuning => {
            let px = |v: i32| (v as f32 * s) as i32;
            let content_l = px(NAV_W) + px(PAD);
            let content_r = px(W) - px(PAD);
            let col_gap = px(28);
            let col_w = (content_r - content_l - col_gap) / 2;
            let col2_x = content_r - col_w;
            let tw = px(TOGGLE_W);
            let sw = px(STEPPER_W);
            let push_pair = |left: (RowId, RowKind, &'static str, i32),
                             right: (RowId, RowKind, &'static str, i32),
                             y: &mut i32,
                             items: &mut Vec<Item>| {
                items.push(Item::Row(mk_tuning_cell(
                    left.0, left.1, left.2, content_l, *y, col_w, left.3, s,
                )));
                items.push(Item::Row(mk_tuning_cell(
                    right.0, right.1, right.2, col2_x, *y, col_w, right.3, s,
                )));
                *y += row_h;
            };
            head(10, "截图", &mut y, items);
            push(RowId::TuneBorder, RowKind::Segmented, "选区边框粗细", &mut y, items);
            push(RowId::TuneDim, RowKind::Segmented, "未选区域压暗", &mut y, items);
            push_pair(
                (RowId::TuneGuides, RowKind::Toggle, "框选前显示十字辅助线", tw),
                (RowId::TuneCursor, RowKind::Toggle, "截图带上鼠标指针", tw),
                &mut y,
                items,
            );
            push_pair(
                (RowId::TuneDisableWheel, RowKind::Toggle, "禁用滚轮切换标注", tw),
                (RowId::CopyLogicalScale, RowKind::Toggle, "高分屏复制按 100% 缩放", tw),
                &mut y,
                items,
            );
            push_pair(
                (RowId::LongshotTrimMargin, RowKind::Toggle, "长截图自动去纯色边", tw),
                (RowId::TuneKeepLayout, RowKind::Toggle, "识别文字后复制全文保留排版", tw),
                &mut y,
                items,
            );
            push(
                RowId::TuneGlobalMouse,
                RowKind::Toggle,
                "按住 Win 拖动直接截图（左键贴图 · 中键复制 · 右键复制文字）",
                &mut y,
                items,
            );
            head(11, "贴图", &mut y, items);
            push(
                RowId::TuneOpacity,
                RowKind::Segmented,
                "新贴图的不透明度",
                &mut y,
                items,
            );
            push(RowId::TuneZoom, RowKind::Segmented, "滚轮每格缩放", &mut y, items);
            push(RowId::TuneMiddle, RowKind::Segmented, "单击中键", &mut y, items);
            push_pair(
                (RowId::TuneShadow, RowKind::Toggle, "贴图阴影", tw),
                (RowId::TunePinEscConfirm, RowKind::Toggle, "贴图 Esc 二次确认", tw),
                &mut y,
                items,
            );
            push_pair(
                (RowId::PinAllDesktops, RowKind::Toggle, "贴图跨虚拟桌面显示", tw),
                (RowId::PinShakeHideOthers, RowKind::Toggle, "摇晃贴图隐藏其他贴图", tw),
                &mut y,
                items,
            );
            head(12, "录屏", &mut y, items);
            push_pair(
                (RowId::TuneSmoothCursor, RowKind::Toggle, "平滑鼠标轨迹", tw),
                (RowId::RecordExitAfterEncode, RowKind::Toggle, "编码后自动退出录屏", tw),
                &mut y,
                items,
            );
            push(RowId::TuneKeyTime, RowKind::Segmented, "按键提示显示", &mut y, items);
            push(RowId::TuneKeyMax, RowKind::Segmented, "按键提示最多", &mut y, items);
            push_pair(
                (RowId::RecordSysGain, RowKind::Stepper, "系统音量", sw),
                (RowId::RecordMicGain, RowKind::Stepper, "麦克风音量", sw),
                &mut y,
                items,
            );
        }
        Section::Translate => translate_rows(y, s, ai_tab, ocr_engine, tab_bar, items),
        Section::About => {
            y += (10.0 * s) as i32;
            let about_h = (56.0 * s) as i32;
            items.push(Item::Row(mk_row_tall(
                RowId::About,
                RowKind::About,
                crate::brand::ABOUT_NAME,
                y,
                s,
                about_h,
            )));
            y += about_h;
            head(4, "更新", &mut y, items);
            push(RowId::CheckUpdate, RowKind::Button, "版本更新", &mut y, items);
            push(
                RowId::AutoCheckUpdate,
                RowKind::Toggle,
                "启动时自动检查更新",
                &mut y,
                items,
            );
            head(5, "数据", &mut y, items);
            push(RowId::ExportConfig, RowKind::Button, "备份配置", &mut y, items);
            push(RowId::ImportConfig, RowKind::Button, "恢复配置", &mut y, items);
            push(RowId::OpenLogFolder, RowKind::Button, "长截图日志", &mut y, items);
            head(16, "开源与许可", &mut y, items);
            push(
                RowId::AboutRepo,
                RowKind::Button,
                "开源仓库（GPL-3.0-only）",
                &mut y,
                items,
            );
            push(
                RowId::AboutThirdParty,
                RowKind::Button,
                "第三方组件与许可声明",
                &mut y,
                items,
            );
            push(RowId::AboutIssue, RowKind::Button, "反馈问题与建议", &mut y, items);
        }
    }
}

/// 组小标题：它和下面的行是一组，组与组之间只隔留白。
fn push_head(id: RowId, title: &'static str, y: &mut i32, s: f32, items: &mut Vec<Item>) {
    let h = (HEAD_H as f32 * s) as i32;
    items.push(Item::Row(mk_row_tall(id, RowKind::Heading, title, *y, s, h)));
    *y += h;
}

fn shot_history_row(y: i32, s: f32, height: i32) -> super::Row {
    let mut row = mk_row_tall(RowId::ShotHistory, RowKind::Toggle, "截图历史", y, s, height);
    let button_w = (64.0 * s) as i32;
    let button_h = (26.0 * s) as i32;
    let right = row.control.x + row.control.w;
    row.clear = SelRect {
        x: right - ((TOGGLE_W + 12) as f32 * s) as i32 - button_w,
        y: y + (height - button_h) / 2,
        w: button_w,
        h: button_h,
    };
    row
}

/// 「工具栏」页：五组 + 组内元素多列紧凑排布。
/// 面板没有滚动条，五组 + 组内元素必须落在固定高内。
/// 高度：5 个组头（GROUP_H=24）+ 7 行元素（ROW_H=46）= 442，加节标题 40 → 482 < 520，
/// 页脚提示还能留 12px（有 `toolbar_page::tests::hint_sits_below_last_row` 守门）。
/// 工具组从 10 项到 11 项（新增「移动」）后是 3 行，组头行高从 26 收到 24 就是为此腾的。
fn toolbar_rows(mut y: i32, s: f32, items: &mut Vec<Item>) {
    let w = (W as f32 * s) as i32;
    let nav_w = (NAV_W as f32 * s) as i32;
    let pad = (PAD as f32 * s) as i32;
    let gap = (GRID_GAP as f32 * s) as i32;
    let row_h = (CHIP_ROW_H as f32 * s) as i32;
    let group_h = (GROUP_H as f32 * s) as i32;
    let (left, right) = (nav_w + pad, w - pad);
    for g in ToolbarGroup::ALL {
        let head = mk_row_tall(RowId::ToolbarGroup(g), RowKind::Group, g.title(), y, s, group_h);
        items.push(Item::Row(head));
        y += group_h;
        let cols = g.columns() as i32;
        let cell_w = (right - left - gap * (cols - 1)) / cols;
        for (i, slot) in g.slots().iter().enumerate() {
            let (col, line) = (i as i32 % cols, i as i32 / cols);
            let x = left + col * (cell_w + gap);
            let cell = mk_toggle_cell(RowId::Toolbar(*slot), slot.label(), x, y + line * row_h, cell_w, s);
            items.push(Item::Row(cell));
        }
        y += g.slots().len().div_ceil(cols as usize) as i32 * row_h;
    }
}

/// 快捷键页：四组键位一屏排完，组名是小标题。全局键和截图内的键各两列，
/// 标注工具键都是单键，排三列。若检测到系统截图工具接管 PrintScreen，紧跟对应热键行下方插入提示条。
fn hotkey_rows(y0: i32, s: f32, printscreen_after: Option<RowId>, items: &mut Vec<Item>) {
    let px = |v: i32| (v as f32 * s) as i32;
    let (nav_w, pad, cellpad, gap) = (px(NAV_W), px(PAD), px(CELLPAD), px(GRID_GAP));
    let row_h = px(KEY_ROW_H);
    let cell_x0 = nav_w + pad - cellpad;
    let span = px(W) - pad + cellpad - cell_x0;
    // 标题行右端的按钮：行矩形借用页标题那一条
    let mut reset = mk_row_tall(RowId::ResetKeys, RowKind::Button, "", 0, s, y0);
    reset.rect.x = px(W) - pad - px(140);
    reset.rect.w = px(140);
    reset.control = reset.rect;
    reset.hover = reset.rect;
    items.push(Item::Row(reset));
    let mut y = y0;
    for group in KeyGroup::ALL {
        push_head(RowId::KeyHeading(group), group.title(), &mut y, s, items);
        let (cols, cap_w) = if group == KeyGroup::Tools {
            (3, 52)
        } else {
            (2, KEYCAP_W)
        };
        let cell_w = (span - gap * (cols - 1)) / cols;
        let rows: Vec<&KeyRowSpec> = rows_of(group).collect();
        for chunk in rows.chunks(cols as usize) {
            let mut has_printscreen = false;
            for (col, spec) in chunk.iter().enumerate() {
                let x = cell_x0 + col as i32 * (cell_w + gap);
                items.push(Item::Row(mk_key_cell(spec.id, spec.label, x, y, cell_w, px(cap_w), s)));
                if printscreen_after == Some(spec.id) {
                    has_printscreen = true;
                }
            }
            y += row_h;
            if has_printscreen {
                let hint_h = px(26);
                let hint_y = y + px(2);
                let mut hint = mk_row_tall(RowId::PrintScreenHint, RowKind::Readonly, "", hint_y, s, hint_h);
                let banner = SelRect {
                    x: nav_w + pad,
                    y: hint_y,
                    w: px(W) - nav_w - pad * 2,
                    h: hint_h,
                };
                hint.rect = banner;
                hint.control = banner;
                hint.hover = banner;
                hint.label_pad = 0;
                items.push(Item::Row(hint));
                y = hint_y + hint_h + px(4);
            }
        }
    }
}

/// 「模型」页：三个安静的子页签（接口 / OCR / 提示词），
/// 保持固定高度、零溢出、每个页签只聚焦一件事。
fn translate_rows(
    mut y: i32,
    s: f32,
    ai_tab: AiTab,
    ocr_engine: crate::translate::CloudOcrEngine,
    tab_bar: &mut Option<SelRect>,
    items: &mut Vec<Item>,
) {
    let px = |v: i32| (v as f32 * s) as i32;
    let (nav_w, pad) = (px(NAV_W), px(PAD));
    let tab_h = px(TAB_H);
    let inset = px(TAB_INSET);
    let tab_font = crate::render::text::FontSpec::ui_medium(13.0 * s);
    let tab_w = AiTab::ALL
        .iter()
        .map(|t| crate::render::text::measure(t.title(), &tab_font).0 as i32 + px(32))
        .max()
        .unwrap_or(px(88))
        .max(px(88));
    let tab_x0 = nav_w + pad;
    let tab_y = y + px(2);
    let bar_w = tab_w * AiTab::ALL.len() as i32 + inset * 2;
    *tab_bar = Some(SelRect {
        x: tab_x0,
        y: tab_y,
        w: bar_w,
        h: tab_h,
    });
    for (i, tab) in AiTab::ALL.iter().enumerate() {
        items.push(Item::Tab(Tab {
            tab: *tab,
            rect: SelRect {
                x: tab_x0 + inset + i as i32 * tab_w,
                y: tab_y + inset,
                w: tab_w,
                h: tab_h - inset * 2,
            },
        }));
    }
    y = tab_y + tab_h + px(8);

    let push = |id: RowId, kind: RowKind, label: &'static str, y: &mut i32, items: &mut Vec<Item>| {
        items.push(Item::Row(mk_row(id, kind, label, *y, s)));
        *y += (ROW_H as f32 * s) as i32;
    };
    let spec = crate::render::text::FontSpec::ui(LABEL_FONT * s);
    let (lw, _) = crate::render::text::measure("接口地址", &spec);
    let wide = |id, label: &'static str, y: &mut i32, items: &mut Vec<Item>| {
        items.push(Item::Row(mk_row_wide(id, RowKind::TextInput, label, lw, *y, s)));
        *y += (ROW_H as f32 * s) as i32;
    };

    match ai_tab {
        AiTab::Model => {
            push_head(RowId::Heading(8), "接口", &mut y, s, items);
            push(RowId::TranslateFormat, RowKind::Segmented, "格式", &mut y, items);
            wide(RowId::TranslateBase, "接口地址", &mut y, items);
            wide(RowId::TranslateModel, "模型", &mut y, items);
            wide(RowId::TranslateKey, "密钥", &mut y, items);
            push_head(RowId::Heading(9), "行为", &mut y, s, items);
            wide(RowId::TranslateTarget, "译成", &mut y, items);
            wide(RowId::TranslateFallback, "回退语种", &mut y, items);
            push(RowId::TranslateVision, RowKind::Segmented, "翻译方式", &mut y, items);
            push(RowId::TranslateThinking, RowKind::Segmented, "思考", &mut y, items);
            push(RowId::TranslateDialect, RowKind::Select, "思考参数写法", &mut y, items);
        }
        AiTab::CloudOcr => {
            push_head(RowId::Heading(13), "识别引擎", &mut y, s, items);
            push(RowId::CloudOcrEngine, RowKind::Segmented, "默认引擎", &mut y, items);
            if ocr_engine != crate::translate::CloudOcrEngine::Local {
                push(
                    RowId::CloudOcrDirect,
                    RowKind::Toggle,
                    "识字时默认直通云端",
                    &mut y,
                    items,
                );
            }
            match ocr_engine {
                crate::translate::CloudOcrEngine::Local | crate::translate::CloudOcrEngine::VisionLlm => {
                    y += px(10);
                    let note_h = px(62);
                    let mut note = mk_row_tall(RowId::CloudOcrNote, RowKind::Readonly, "", y, s, note_h);
                    note.control = SelRect {
                        x: nav_w + pad,
                        y,
                        w: px(W) - nav_w - pad * 2,
                        h: note_h,
                    };
                    items.push(Item::Row(note));
                    y += note_h;
                }
                crate::translate::CloudOcrEngine::MistralOcr => {
                    push_head(RowId::Heading(14), "Mistral OCR 接口", &mut y, s, items);
                    wide(RowId::MistralBase, "接口地址", &mut y, items);
                    wide(RowId::MistralModel, "模型", &mut y, items);
                    wide(RowId::MistralKey, "密钥", &mut y, items);
                }
            }
            push_head(RowId::Heading(15), "智能擦除", &mut y, s, items);
            push(
                RowId::MiganModel,
                RowKind::Button,
                "离线 AI 擦除（MI-GAN · 26.8 MB）",
                &mut y,
                items,
            );
        }
        AiTab::Prompts => {
            let content_x = nav_w + pad;
            let content_w = px(W) - nav_w - pad * 2;
            y += px(10);

            // 顶部四段提示词槽位选择器
            let slot_h = px(32);
            let mut slot_row = mk_row_tall(RowId::PromptSlot, RowKind::Segmented, "", y, s, slot_h);
            slot_row.rect = SelRect {
                x: content_x,
                y,
                w: content_w,
                h: slot_h,
            };
            slot_row.control = slot_row.rect;
            slot_row.hover = slot_row.rect;
            items.push(Item::Row(slot_row));
            y += slot_h + px(12);

            // 宽敞的多行提示词编辑卡片
            let editor_h = px(244);
            let mut editor_row = mk_row_tall(RowId::PromptEditor, RowKind::MultiLineText, "", y, s, editor_h);
            editor_row.rect = SelRect {
                x: content_x,
                y,
                w: content_w,
                h: editor_h,
            };
            editor_row.control = editor_row.rect;
            editor_row.hover = editor_row.rect;
            items.push(Item::Row(editor_row));
            y += editor_h + px(12);

            // 底部状态行：左侧默认/自定义状态提示，右侧恢复默认按钮
            let footer_h = px(ROW_H);
            let mut footer = mk_row_tall(RowId::ResetPrompts, RowKind::Button, "", y, s, footer_h);
            footer.rect = SelRect {
                x: content_x,
                y,
                w: content_w,
                h: footer_h,
            };
            footer.label_pad = 0;
            footer.control = footer.rect;
            footer.hover = footer.rect;
            items.push(Item::Row(footer));
        }
    }
}

/// 「保存」页：快速保存设置。
/// 路径拆成两段——**目录靠资源管理器选**（只读一行，点击即弹文件夹选择器），
/// **文件名才可手改**（可含变量）。
fn save_rows(mut y: i32, s: f32, items: &mut Vec<Item>) {
    let push = |id: RowId, kind: RowKind, label: &'static str, y: &mut i32, items: &mut Vec<Item>| {
        items.push(Item::Row(mk_row(id, kind, label, *y, s)));
        *y += (ROW_H as f32 * s) as i32;
    };
    // 保存位置、文件名和预览的控件区撑到右缘：路径要看得全
    let wide = |id, kind, label: &'static str, y: &mut i32, items: &mut Vec<Item>| {
        let spec = crate::render::text::FontSpec::ui(LABEL_FONT * s);
        let (lw, _) = crate::render::text::measure(label, &spec);
        items.push(Item::Row(mk_row_wide(id, kind, label, lw, *y, s)));
        *y += (ROW_H as f32 * s) as i32;
    };
    push_head(RowId::Heading(6), "文件", &mut y, s, items);
    wide(RowId::QuickDir, RowKind::Readonly, "保存位置", &mut y, items);
    wide(RowId::QuickName, RowKind::TextInput, "文件名", &mut y, items);
    push(RowId::VarHelp, RowKind::Button, "文件名变量", &mut y, items);
    push(RowId::QuickFormat, RowKind::Select, "格式", &mut y, items);
    push(RowId::QuickOnExist, RowKind::Select, "重名时", &mut y, items);
    wide(RowId::QuickPreview, RowKind::Readonly, "预览", &mut y, items);
    push(RowId::SaveOpenFolder, RowKind::Button, "保存目录", &mut y, items);
    push_head(RowId::Heading(7), "保存之后", &mut y, s, items);
    push(RowId::SaveNotify, RowKind::Toggle, "显示通知", &mut y, items);
    push(RowId::SaveCopy, RowKind::Toggle, "同时复制到剪贴板", &mut y, items);
}
