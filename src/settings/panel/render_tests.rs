// SPDX-License-Identifier: GPL-3.0-only
//! 设置面板的**离屏渲染**测试：真把一页画到像素图上再断言，
//! 抓「控件画了但被后画的东西盖住」这类只有肉眼才能发现的错位。
//!
//! 背景：页签文字被分段控件的容器底盖掉过一次（绘制顺序写反），
//! 只查几何的测试全绿、界面却是空的。这里用颜色种类数 / 墨水量兜住这类回归。
//! 设 `LOUPE_PANEL_DUMP=1` 会把每页 PNG 落到临时目录，便于人眼核对。

use super::draw::render;
use super::{Panel, Section};
use crate::settings::panel::controls::{Item, Layout, RowKind, W as PANEL_W};

/// 构造一个不依赖窗口的 `Panel`（仅用于离屏渲染）。
fn panel_for_test(section: Section, theme: crate::theme::Theme) -> Panel {
    Panel::for_test(section, theme)
}

/// 真渲染一页；`LOUPE_PANEL_DUMP` 时落盘 PNG。
fn paint(panel: &Panel) -> (tiny_skia::Pixmap, Layout) {
    let layout = panel.layout();
    let mut pm = tiny_skia::Pixmap::new(PANEL_W as u32, layout.height as u32).expect("画布");
    render(&mut pm, panel, &layout);
    if std::env::var_os("LOUPE_PANEL_DUMP").is_some() {
        let path = std::env::temp_dir().join(format!("loupe-panel-{:?}.png", panel.section));
        std::fs::write(&path, pm.encode_png().expect("png")).ok();
        eprintln!("已输出 {path:?}");
    }
    (pm, layout)
}

/// 与面板底色的「距离」（用来判墨水）。
fn ink_of(pm: &tiny_skia::Pixmap, rect: crate::overlay::geometry::SelRect, bg: [u8; 4]) -> usize {
    let mut count = 0;
    for y in rect.y.max(0)..(rect.y + rect.h).max(0) {
        for x in rect.x.max(0)..(rect.x + rect.w).max(0) {
            let (Ok(xu), Ok(yu)) = (u32::try_from(x), u32::try_from(y)) else {
                continue;
            };
            if xu >= pm.width() || yu >= pm.height() {
                continue;
            }
            let px = pm.pixel(xu, yu).expect("像素");
            let d = (px.red() as i32 - bg[0] as i32).abs()
                + (px.green() as i32 - bg[1] as i32).abs()
                + (px.blue() as i32 - bg[2] as i32).abs();
            if d > 30 {
                count += 1;
            }
        }
    }
    count
}

/// 回归：快捷键行「标签左、键帽右」两边都必须有墨迹（标签没画 / 键帽文字没画都要红）。
#[test]
fn keycap_cells_paint_label_and_caps() {
    let panel = panel_for_test(Section::Hotkeys, crate::theme::Theme::Dark);
    let (pm, layout) = paint(&panel);
    let bg = panel.palette.bg;
    let mut n = 0;
    for item in &layout.items {
        let Item::Row(r) = item else { continue };
        if r.kind != RowKind::KeyCap {
            continue;
        }
        n += 1;
        let label_rect = crate::overlay::geometry::SelRect {
            x: r.rect.x + r.label_pad,
            y: r.rect.y + r.label_pad / 2,
            w: r.control.x - (r.rect.x + r.label_pad),
            h: r.rect.h - r.label_pad,
        };
        assert!(
            ink_of(&pm, label_rect, bg) > 10,
            "{:?} 的标签没画出来（{label_rect:?}）",
            r.id
        );
        assert!(
            ink_of(&pm, r.control, bg) > 10,
            "{:?} 的键帽文字没画出来（{:?}）",
            r.id,
            r.control
        );
    }
    assert!(n > 0, "输出组应有键帽行");
}

/// 下拉列表展开后覆盖下方设置行。
#[test]
fn save_page_paints_open_dropdown() {
    use crate::settings::panel::controls::RowId;
    for theme in [crate::theme::Theme::Light, crate::theme::Theme::Dark] {
        let mut panel = panel_for_test(Section::Save, theme);
        panel.open_select = Some(RowId::QuickFormat);
        let (pm, layout) = paint(&panel);
        let list =
            crate::settings::panel::savepage::list_rect(&panel, &layout, RowId::QuickFormat).expect("应有列表矩形");
        // 列表里应有文字与选中项底色（不只是一种颜色）
        let bg = panel.palette.bg;
        assert!(ink_of(&pm, list, bg) > 100, "{theme:?} 下拉列表看不出内容：{list:?}");
        let mut colors = std::collections::BTreeSet::new();
        for y in list.y..(list.y + list.h) {
            for x in list.x..(list.x + list.w) {
                let (Ok(xu), Ok(yu)) = (u32::try_from(x), u32::try_from(y)) else {
                    continue;
                };
                let px = pm.pixel(xu, yu).expect("像素");
                colors.insert((px.red(), px.green(), px.blue()));
            }
        }
        assert!(
            colors.len() >= 4,
            "{theme:?} 列表应含底色/边框/文字/选中底：{} 种",
            colors.len()
        );
    }
}

/// 长截图日志那一行渲染过一遍：标签与按钮都得有墨。
/// 「新加一行但忘了画」是 `RowKind` 分支漏掉的典型症状（整行空白）。
#[test]
fn general_page_paints_log_folder_row() {
    use crate::overlay::geometry::SelRect;
    use crate::settings::panel::controls::RowId;
    for theme in [crate::theme::Theme::Light, crate::theme::Theme::Dark] {
        let panel = panel_for_test(Section::About, theme);
        let (pm, layout) = paint(&panel);
        let bg = panel.palette.bg;
        let row = layout
            .items
            .iter()
            .find_map(|it| match it {
                Item::Row(r) if r.id == RowId::OpenLogFolder => Some(r),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{theme:?} 关于页应有「长截图日志」行"));
        let label_rect = SelRect {
            x: row.rect.x + row.label_pad,
            y: row.rect.y,
            w: row.control.x - (row.rect.x + row.label_pad),
            h: row.rect.h,
        };
        assert!(
            ink_of(&pm, label_rect, bg) > 10,
            "{theme:?} 日志行标签没画出来：{label_rect:?}"
        );
        let btn = crate::settings::panel::link::button_rect(&panel, row);
        assert!(
            ink_of(&pm, btn, bg) > 10,
            "{theme:?}「打开日志文件夹」按钮没画出来：{btn:?}"
        );
    }
}

/// 保存页渲染过一遍：**文件名输入框**里有模板文本、
/// **保存位置**行有目录文本、**预览**行有完整路径——三者都必须真有墨迹。
#[test]
fn save_page_paints_dir_name_and_preview() {
    use crate::settings::panel::controls::RowId;
    for theme in [crate::theme::Theme::Light, crate::theme::Theme::Dark] {
        let panel = panel_for_test(Section::Save, theme);
        let (pm, layout) = paint(&panel);
        let bg = panel.palette.bg;
        let control_of = |want: RowId| {
            layout
                .items
                .iter()
                .find_map(|it| match it {
                    Item::Row(r) if r.id == want => Some(r.control),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("{want:?} 行不存在"))
        };
        let name_box = control_of(RowId::QuickName);
        assert!(
            ink_of(&pm, name_box, bg) > 50,
            "{theme:?} 文件名框里看不到模板文本：{name_box:?}"
        );
        let dir_box = control_of(RowId::QuickDir);
        assert!(
            ink_of(&pm, dir_box, bg) > 20,
            "{theme:?} 保存位置行看不到目录：{dir_box:?}"
        );
        let preview_box = control_of(RowId::QuickPreview);
        assert!(
            ink_of(&pm, preview_box, bg) > 20,
            "{theme:?} 预览行看不到路径：{preview_box:?}"
        );
    }
}

/// 人工核对用：`cargo test panel_visual_dump -- --ignored --nocapture` 输出全部 7 页浅/深色 PNG。
#[test]
#[ignore]
fn panel_visual_dump() {
    let dir = std::env::temp_dir().join("loupe-visual-qa");
    let _ = std::fs::create_dir_all(&dir);
    for (tname, theme) in [
        ("light", crate::theme::Theme::Light),
        ("dark", crate::theme::Theme::Dark),
    ] {
        for sec in Section::ALL {
            let panel = panel_for_test(sec, theme);
            let layout = panel.layout();
            let mut pm = tiny_skia::Pixmap::new(PANEL_W as u32, layout.height as u32).expect("画布");
            render(&mut pm, &panel, &layout);
            let path = dir.join(format!("panel-{sec:?}-{tname}.png"));
            std::fs::write(&path, pm.encode_png().expect("png")).expect("写入 dump");
            eprintln!("已输出 {path:?}");
        }
    }
}

/// 「模型」页三个子页签在 100% / 150% / 200% 缩放下均不越界、不裁切，
/// 侧边栏「模型」标签、提示词四段槽位、多行卡片与底部状态栏均完整容得下。
#[test]
fn ai_settings_all_tabs_fit_without_clipping() {
    use crate::render::text::{FontSpec, measure};
    use crate::settings::panel::controls::{AiTab, H as PANEL_H, NAV_W, PromptSlot, RowId, layout_with};
    use crate::translate::CloudOcrEngine;

    assert_eq!(Section::Translate.title(), "模型");
    assert_eq!(AiTab::Model.title(), "接口");
    assert_eq!(AiTab::CloudOcr.title(), "OCR");
    assert_eq!(AiTab::Prompts.title(), "提示词");

    for s in [1.0f32, 1.5, 2.0] {
        let panel_w = (PANEL_W as f32 * s) as i32;
        let panel_h = (PANEL_H as f32 * s) as i32;

        // 侧边栏导航标签宽度（含「模型」）必须落在胶囊内且留有右侧余量
        let nav_spec = FontSpec::ui_medium(13.5 * s);
        let pill_right = (NAV_W as f32 - 8.0) * s;
        let label_x = (8.0 + 12.0 + 14.0 + 8.0) * s;
        let nav_avail = pill_right - label_x - 4.0 * s;
        for sec in Section::ALL {
            let (lw, _) = measure(sec.title(), &nav_spec);
            assert!(
                lw <= nav_avail,
                "@{s}x 侧边栏「{}」宽 {lw:.1}px 超过可用宽度 {nav_avail:.1}px",
                sec.title()
            );
        }

        for tab in AiTab::ALL {
            let engines: &[CloudOcrEngine] = if tab == AiTab::CloudOcr {
                &CloudOcrEngine::ALL
            } else {
                &[CloudOcrEngine::Local]
            };
            for &engine in engines {
                let layout = layout_with(Section::Translate, s, tab, engine);
                assert!(
                    layout.height <= panel_h,
                    "@{s}x {tab:?}/{engine:?} 高度 {} 超过固定高 {panel_h}",
                    layout.height
                );
                let bar = layout.tab_bar.expect("「模型」页应有子页签外槽");
                assert!(bar.x >= (NAV_W as f32 * s) as i32 && bar.x + bar.w <= panel_w);
                assert!(bar.y >= 0 && bar.y + bar.h <= panel_h);
                let mut tab_count = 0usize;
                for item in &layout.items {
                    match item {
                        Item::Tab(t) => {
                            tab_count += 1;
                            assert!(t.rect.x >= bar.x && t.rect.x + t.rect.w <= bar.x + bar.w);
                            assert!(t.rect.y >= bar.y && t.rect.y + t.rect.h <= bar.y + bar.h);
                            let (tw, _) = measure(t.tab.title(), &FontSpec::ui_medium(13.0 * s));
                            assert!(
                                tw <= t.rect.w as f32 - 8.0 * s,
                                "@{s}x 页签「{}」文字过宽：{tw:.1} vs {}",
                                t.tab.title(),
                                t.rect.w
                            );
                        }
                        Item::Row(r) => {
                            assert!(
                                r.rect.x + r.rect.w <= panel_w,
                                "@{s}x {tab:?}/{engine:?} 行 {:?} 越出右边界",
                                r.id
                            );
                            assert!(
                                r.rect.y + r.rect.h <= panel_h,
                                "@{s}x {tab:?}/{engine:?} 行 {:?} 越出下边界：{} > {panel_h}",
                                r.id,
                                r.rect.y + r.rect.h
                            );
                            if r.id == RowId::CloudOcrNote {
                                let (l1, l2) = super::widgets::cloud_ocr_note_lines(engine);
                                let note_spec = FontSpec::ui(12.5 * s);
                                let avail = r.control.w as f32 - 28.0 * s;
                                assert!(measure(l1, &note_spec).0 <= avail, "@{s}x {engine:?} 说明首行超宽");
                                assert!(measure(l2, &note_spec).0 <= avail, "@{s}x {engine:?} 说明次行超宽");
                            }
                            if r.id == RowId::PromptSlot {
                                let mut p = panel_for_test(Section::Translate, crate::theme::Theme::Light);
                                p.scale = s;
                                p.ai_tab = AiTab::Prompts;
                                let (_, segs) = super::segmented::rects(&p, r);
                                assert_eq!(segs.len(), 4);
                                for (seg, slot) in segs.iter().zip(PromptSlot::ALL) {
                                    let (sw, _) = measure(slot.title(), &FontSpec::ui_medium(13.0 * s));
                                    assert!(
                                        sw <= seg.w as f32 - 8.0 * s,
                                        "@{s}x 提示词槽位「{}」超宽：{sw:.1} vs {}",
                                        slot.title(),
                                        seg.w
                                    );
                                }
                            }
                            if r.id == RowId::PromptEditor {
                                assert!(r.control.h >= (220.0 * s) as i32, "@{s}x 多行编辑器高度偏小");
                            }
                            if r.id == RowId::ResetPrompts {
                                let mut p = panel_for_test(Section::Translate, crate::theme::Theme::Light);
                                p.scale = s;
                                p.ai_tab = AiTab::Prompts;
                                let btn = super::link::button_rect(&p, r);
                                for status_sample in [
                                    "使用内置默认 · 支持 {target}",
                                    "使用内置默认 · 仅视觉模型生效，Mistral OCR 走原生 Markdown 协议",
                                ] {
                                    let status_w = measure(status_sample, &FontSpec::ui(12.5 * s)).0;
                                    let status_right = r.rect.x as f32 + 13.0 * s + status_w;
                                    assert!(
                                        status_right + 12.0 * s <= btn.x as f32,
                                        "@{s}x 状态提示「{status_sample}」与恢复默认按钮间距不足"
                                    );
                                }
                            }
                        }
                        Item::Nav(_) => {}
                    }
                }
                assert_eq!(tab_count, 3, "@{s}x 应渲染 3 个子页签");
            }
        }
    }
}

/// 离屏渲染与交互回归：三个子页签在浅/深色下均有墨迹，恢复默认只重置当前槽位并立即显示内置默认全文。
#[test]
fn ai_settings_renders_and_resets_prompts() {
    let _g = crate::ocr::select::OCR_GLOBAL_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    use crate::settings::panel::controls::{AiTab, PromptSlot, RowId};
    use crate::translate::CloudOcrEngine;

    for theme in [crate::theme::Theme::Light, crate::theme::Theme::Dark] {
        let mut panel = panel_for_test(Section::Translate, theme);
        for tab in AiTab::ALL {
            panel.ai_tab = tab;
            if tab == AiTab::CloudOcr {
                for engine in CloudOcrEngine::ALL {
                    panel.config.cloud_ocr.engine = engine;
                    let (pm, layout) = paint(&panel);
                    let bar = layout.tab_bar.expect("应有子页签槽");
                    assert!(ink_of(&pm, bar, panel.palette.bg) > 50, "{theme:?} {tab:?} 页签栏无墨");
                    for item in &layout.items {
                        let Item::Row(r) = item else { continue };
                        if r.kind == RowKind::Heading {
                            continue;
                        }
                        assert!(
                            ink_of(&pm, r.control, panel.palette.bg) > 10,
                            "{theme:?} {tab:?}/{engine:?} 控件 {:?} 无墨",
                            r.id
                        );
                    }
                }
            } else {
                let (pm, layout) = paint(&panel);
                let bar = layout.tab_bar.expect("应有子页签槽");
                assert!(ink_of(&pm, bar, panel.palette.bg) > 50, "{theme:?} {tab:?} 页签栏无墨");
                for item in &layout.items {
                    let Item::Row(r) = item else { continue };
                    if r.kind == RowKind::Heading {
                        continue;
                    }
                    assert!(
                        ink_of(&pm, r.control, panel.palette.bg) > 10,
                        "{theme:?} {tab:?} 控件 {:?} 无墨",
                        r.id
                    );
                }
            }
        }
    }

    // 恢复默认只重置当前激活的槽位，保留其它槽位的自定义提示词
    let mut panel = panel_for_test(Section::Translate, crate::theme::Theme::Light);
    panel.ai_tab = AiTab::Prompts;
    panel.prompt_slot = PromptSlot::Translate;
    panel.config.translate.model = "gpt-4o-mini".into();
    panel.config.translate.translate_prompt = "自定义翻译 {target}".into();
    panel.config.translate.vision_translate_prompt = "自定义看图 {target}".into();
    panel.config.translate.ocr_prompt = "自定义 OCR".into();
    panel.config.translate.formula_prompt = "自定义公式".into();
    panel.sync_ai_config();

    let layout = panel.layout();
    let reset_row = layout
        .items
        .iter()
        .find_map(|it| match it {
            Item::Row(r) if r.id == RowId::ResetPrompts => Some(r),
            _ => None,
        })
        .expect("提示词页应有恢复默认按钮");
    let btn = super::link::button_rect(&panel, reset_row);
    panel.on_click(btn.x + btn.w / 2, btn.y + btn.h / 2);
    assert!(panel.config.translate.translate_prompt.is_empty());
    assert_eq!(
        panel.prompt_slot.effective_text(&panel.config.translate),
        crate::translate::DEFAULT_TRANSLATE_PROMPT
    );
    assert_eq!(panel.config.translate.vision_translate_prompt, "自定义看图 {target}");
    assert_eq!(panel.config.translate.ocr_prompt, "自定义 OCR");
    assert_eq!(panel.config.translate.formula_prompt, "自定义公式");
    assert!(panel.config_dirty);
    assert_eq!(panel.toast.as_deref(), Some("已恢复默认提示词"));

    // 清理全局运行时配置，避免污染同进程其它测试
    crate::translate::set_config(&crate::translate::TranslateConfig::default());
    crate::translate::set_cloud_ocr_config(&crate::translate::CloudOcrConfig::default());
}

/// 多行提示词编辑器：展示内置默认全文、Enter 插入换行不失焦、Esc 失焦保存、默认/自定义持久化闭环。
#[test]
fn multiline_prompt_editor_default_enter_and_persistence_roundtrip() {
    let _g = crate::ocr::select::OCR_GLOBAL_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    use crate::settings::panel::controls::{AiTab, PromptSlot, RowId};

    let mut panel = panel_for_test(Section::Translate, crate::theme::Theme::Light);
    panel.ai_tab = AiTab::Prompts;
    panel.prompt_slot = PromptSlot::Translate;

    // 1. 配置为空时直接展示完整的内置默认提示词，且状态为「使用内置默认」
    assert_eq!(
        panel.prompt_slot.effective_text(&panel.config.translate),
        crate::translate::DEFAULT_TRANSLATE_PROMPT
    );
    assert_eq!(
        super::multiline::status_indicator(&panel),
        (false, "使用内置默认 · 支持 {target}")
    );

    // 2. 点击编辑卡片进入编辑态，加载的是内置默认全文
    let editor = super::multiline::editor_row(&panel).expect("应有多行编辑卡片");
    panel.on_click(editor.control.x + 20, editor.control.y + 18);
    let editing = panel.editing.as_ref().expect("点击后应进入编辑态");
    assert_eq!(editing.field(), RowId::PromptEditor);
    assert!(editing.is_multiline());
    assert_eq!(editing.value(), crate::translate::DEFAULT_TRANSLATE_PROMPT);

    // 3. 未修改直接按 Esc：提交并失焦，配置仍保持空串（干净默认值）
    assert!(super::editkeys::on_key_with_mods(&mut panel, 0x1B, false, false));
    assert!(panel.editing.is_none());
    assert!(panel.config.translate.translate_prompt.is_empty());

    // 4. 重新进入编辑，全选后输入第一行，按 Enter 插入换行（不得失焦），再输入第二行
    panel.on_click(editor.control.x + 20, editor.control.y + 18);
    assert!(super::editkeys::on_key_with_mods(&mut panel, 0x41, true, false)); // Ctrl+A
    for ch in "请译成{target}".chars() {
        assert!(super::editkeys::on_char(&mut panel, ch));
    }
    assert!(super::editkeys::on_key_with_mods(&mut panel, 0x0D, false, false)); // Enter
    assert!(panel.editing.is_some(), "多行编辑器按 Enter 不得失焦");
    for ch in "保留代码块".chars() {
        assert!(super::editkeys::on_char(&mut panel, ch));
    }
    assert_eq!(
        super::multiline::status_indicator(&panel),
        (true, "已自定义 · 支持 {target}")
    );

    // 5. 按 Esc 提交并失焦：持久化保留 `\n` 换行
    assert!(super::editkeys::on_key_with_mods(&mut panel, 0x1B, false, false));
    assert!(panel.editing.is_none());
    assert_eq!(panel.config.translate.translate_prompt, "请译成{target}\n保留代码块");

    // 6. 把自定义改回与内置默认完全一致（或清空）：持久化自动归为空串
    assert_eq!(
        PromptSlot::Translate.normalize_for_save(crate::translate::DEFAULT_TRANSLATE_PROMPT),
        ""
    );
    assert_eq!(PromptSlot::Translate.normalize_for_save("  \r\n  "), "");
    assert_eq!(PromptSlot::Ocr.normalize_for_save("第一行\r\n第二行"), "第一行\n第二行");

    crate::translate::set_config(&crate::translate::TranslateConfig::default());
    crate::translate::set_cloud_ocr_config(&crate::translate::CloudOcrConfig::default());
}

/// 切换提示词槽位与切换子页签前自动提交草稿，不丢改动；滚轮可平滑滚动长提示词。
#[test]
fn multiline_prompt_slot_switch_and_wheel_scroll() {
    let _g = crate::ocr::select::OCR_GLOBAL_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    use crate::settings::panel::controls::{AiTab, PromptSlot, RowId};

    let mut panel = panel_for_test(Section::Translate, crate::theme::Theme::Dark);
    panel.ai_tab = AiTab::Prompts;
    panel.prompt_slot = PromptSlot::Ocr;

    // 1. OCR 槽位状态不含 {target}；切到 Mistral OCR 引擎时附带原生协议提示
    assert_eq!(super::multiline::status_indicator(&panel), (false, "使用内置默认"));
    panel.config.cloud_ocr.engine = crate::translate::CloudOcrEngine::MistralOcr;
    assert_eq!(
        super::multiline::status_indicator(&panel),
        (false, "使用内置默认 · 仅视觉模型生效，Mistral OCR 走原生 Markdown 协议")
    );
    panel.config.cloud_ocr.engine = crate::translate::CloudOcrEngine::Local;

    // 2. 编辑 OCR 槽位，不按 Esc 直接点击「公式识别」槽位
    let editor = super::multiline::editor_row(&panel).expect("应有多行编辑卡片");
    panel.on_click(editor.control.x + 20, editor.control.y + 18);
    assert!(super::editkeys::on_key_with_mods(&mut panel, 0x41, true, false));
    panel.editing.as_mut().unwrap().insert_str("提取文字\r\n保留段落");

    let layout = panel.layout();
    let slot_row = layout
        .items
        .iter()
        .find_map(|it| match it {
            Item::Row(r) if r.id == RowId::PromptSlot => Some(r),
            _ => None,
        })
        .expect("应有槽位分段条");
    let (_, segs) = super::segmented::rects(&panel, slot_row);
    let formula_seg = segs[3];
    panel.on_click(formula_seg.x + formula_seg.w / 2, formula_seg.y + formula_seg.h / 2);

    assert_eq!(panel.prompt_slot, PromptSlot::Formula);
    assert_eq!(panel.config.translate.ocr_prompt, "提取文字\n保留段落");
    assert_eq!(
        panel.prompt_slot.effective_text(&panel.config.translate),
        crate::translate::DEFAULT_FORMULA_PROMPT
    );

    // 3. 长多行提示词支持滚轮向下/向上滚动并正确夹紧范围
    panel.config.translate.formula_prompt = (1..=30)
        .map(|i| format!("规则第 {i} 行"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(super::multiline::on_wheel(
        &mut panel,
        editor.control.x + 24,
        editor.control.y + 24,
        -2.0
    ));
    assert!(panel.prompt_scroll > 0.0, "向下滚动后偏移应大于 0");
    let scrolled = panel.prompt_scroll;
    assert!(super::multiline::on_wheel(
        &mut panel,
        editor.control.x + 24,
        editor.control.y + 24,
        10.0
    ));
    assert!(panel.prompt_scroll < scrolled && panel.prompt_scroll == 0.0);

    // 4. 编辑公式槽位后直接切到「接口」子页签，改动同样自动提交
    panel.on_click(editor.control.x + 20, editor.control.y + 18);
    assert!(super::editkeys::on_key_with_mods(&mut panel, 0x41, true, false));
    panel.editing.as_mut().unwrap().insert_str("仅输出 LaTeX\n每条一行");
    let model_tab = layout
        .items
        .iter()
        .find_map(|it| match it {
            Item::Tab(t) if t.tab == AiTab::Model => Some(t.rect),
            _ => None,
        })
        .expect("应有接口子页签");
    panel.on_click(model_tab.x + model_tab.w / 2, model_tab.y + model_tab.h / 2);
    assert_eq!(panel.ai_tab, AiTab::Model);
    assert_eq!(panel.config.translate.formula_prompt, "仅输出 LaTeX\n每条一行");

    crate::translate::set_config(&crate::translate::TranslateConfig::default());
    crate::translate::set_cloud_ocr_config(&crate::translate::CloudOcrConfig::default());
}

/// 视觉验收：`cargo test ai_settings_visual_dump -- --ignored --nocapture`
/// 输出浅色与深色两张 3 合 1 拼图（接口 / OCR Mistral 模式 / 提示词默认全文多行卡片）至 `%TEMP%\loupe-visual-qa\`。
#[test]
#[ignore]
fn ai_settings_visual_dump() {
    use crate::settings::panel::controls::{AiTab, PromptSlot};
    use crate::translate::CloudOcrEngine;

    let dir = std::env::temp_dir().join("loupe-visual-qa");
    std::fs::create_dir_all(&dir).expect("创建视觉验收目录");

    let pad = 20u32;
    let pw = PANEL_W as u32;

    for (tname, theme) in [
        ("light", crate::theme::Theme::Light),
        ("dark", crate::theme::Theme::Dark),
    ] {
        let mut frames = Vec::with_capacity(3);
        for tab in AiTab::ALL {
            let mut panel = panel_for_test(Section::Translate, theme);
            panel.ai_tab = tab;
            if tab == AiTab::CloudOcr {
                panel.config.cloud_ocr.engine = CloudOcrEngine::MistralOcr;
            } else if tab == AiTab::Prompts {
                panel.prompt_slot = PromptSlot::Translate;
            }
            let layout = panel.layout();
            let mut pm = tiny_skia::Pixmap::new(pw, layout.height as u32).expect("单页画布");
            render(&mut pm, &panel, &layout);
            frames.push(pm);
        }

        let ph = frames[0].height();
        let total_w = pw * 3 + pad * 4;
        let total_h = ph + pad * 2;
        let mut sheet = tiny_skia::Pixmap::new(total_w, total_h).expect("拼图画布");
        let mat = match theme {
            crate::theme::Theme::Light => tiny_skia::Color::from_rgba8(228, 224, 214, 255),
            crate::theme::Theme::Dark => tiny_skia::Color::from_rgba8(24, 24, 22, 255),
        };
        sheet.fill(mat);
        let paint = tiny_skia::PixmapPaint::default();
        for (i, frame) in frames.iter().enumerate() {
            let ox = (pad + i as u32 * (pw + pad)) as i32;
            let oy = pad as i32;
            sheet.draw_pixmap(ox, oy, frame.as_ref(), &paint, tiny_skia::Transform::identity(), None);
        }

        let path = dir.join(format!("loupe-ai-settings-{tname}.png"));
        std::fs::write(&path, sheet.encode_png().expect("png")).expect("写入视觉验收图");
        eprintln!("已输出 {path:?}");
    }
}

/// 键盘导航闭环：Tab / Shift+Tab 循环聚焦（跳过标题与纯说明）、Up/Down 切换、
/// Left/Right 调节分段与步进音量、Space/Enter 激活开关/下拉/热键捕获/输入框。
#[test]
fn keyboard_focus_cycling_adjustment_and_activation() {
    use crate::settings::panel::controls::{AiTab, RowId};
    use crate::settings::{OcrAfterCopy, SaveFormat};

    // 1. General 页：Tab / Shift+Tab 首尾回绕，跳过 Heading
    let mut p = panel_for_test(Section::General, crate::theme::Theme::Light);
    let focusable = p.focusable_rows();
    assert!(!focusable.is_empty());
    assert!(!focusable.contains(&RowId::Heading(0)));
    assert_eq!(p.focused, None);

    assert!(p.on_nav_key(0x09, false)); // Tab -> 第一项
    assert_eq!(p.focused, Some(focusable[0]));
    assert!(p.on_nav_key(0x09, true)); // Shift+Tab -> 回绕到最后一项
    assert_eq!(p.focused, Some(*focusable.last().unwrap()));
    assert!(p.on_nav_key(0x09, false)); // Tab -> 回到第一项
    assert_eq!(p.focused, Some(focusable[0]));

    // 2. OcrAfterCopy 三态分段：Left/Right 切换 Close -> PinText -> Stay，Space 循环回 Close
    p.focused = Some(RowId::OcrAfterCopy);
    assert_eq!(p.config.ocr_after_copy, OcrAfterCopy::Close);
    assert!(p.on_nav_key(0x27, false)); // Right
    assert_eq!(p.config.ocr_after_copy, OcrAfterCopy::PinText);
    assert!(p.on_nav_key(0x27, false)); // Right
    assert_eq!(p.config.ocr_after_copy, OcrAfterCopy::Stay);
    assert!(p.on_nav_key(0x27, false)); // Right 在末尾钳住不越界
    assert_eq!(p.config.ocr_after_copy, OcrAfterCopy::Stay);
    assert!(p.on_nav_key(0x20, false)); // Space 循环回到 Close
    assert_eq!(p.config.ocr_after_copy, OcrAfterCopy::Close);
    assert!(p.on_nav_key(0x27, false)); // PinText
    assert!(p.on_nav_key(0x25, false)); // Left -> Close
    assert_eq!(p.config.ocr_after_copy, OcrAfterCopy::Close);

    // 3. Space / Enter 切换普通开关
    p.focused = Some(RowId::ConfirmCancel);
    let before = p.config.confirm_cancel;
    assert!(p.on_nav_key(0x20, false));
    assert_eq!(p.config.confirm_cancel, !before);
    assert!(p.on_nav_key(0x0D, false));
    assert_eq!(p.config.confirm_cancel, before);

    // 4. Tuning 页：Up/Down 移动，Space 切换新增开关，Left/Right 调节系统音量步进，Space 静音/还原
    let mut t = panel_for_test(Section::Tuning, crate::theme::Theme::Dark);
    let tuning_focusable = t.focusable_rows();
    assert!(tuning_focusable.contains(&RowId::PinAllDesktops));
    assert!(tuning_focusable.contains(&RowId::PinShakeHideOthers));
    assert!(tuning_focusable.contains(&RowId::RecordExitAfterEncode));

    t.focused = Some(RowId::PinAllDesktops);
    assert!(t.config.pin_all_desktops);
    assert!(t.on_nav_key(0x20, false)); // Space -> false
    assert!(!t.config.pin_all_desktops);
    assert!(t.on_nav_key(0x0D, false)); // Enter -> true
    assert!(t.config.pin_all_desktops);

    t.focused = Some(RowId::PinShakeHideOthers);
    assert!(t.config.pin_shake_hide_others);
    assert!(t.on_nav_key(0x20, false)); // Space -> false
    assert!(!t.config.pin_shake_hide_others);
    assert!(t.on_nav_key(0x0D, false)); // Enter -> true
    assert!(t.config.pin_shake_hide_others);

    t.focused = Some(RowId::RecordExitAfterEncode);
    assert!(!t.config.record_exit_after_encode);
    assert!(t.on_nav_key(0x20, false)); // Space -> true
    assert!(t.config.record_exit_after_encode);
    assert!(t.on_nav_key(0x0D, false)); // Enter -> false
    assert!(!t.config.record_exit_after_encode);

    t.focused = Some(RowId::RecordSysGain);
    assert_eq!(super::tuning_page::gain_percent(t.config.record_sys_gain), 100);
    assert!(t.on_nav_key(0x27, false)); // Right -> 110%
    assert_eq!(super::tuning_page::gain_percent(t.config.record_sys_gain), 110);
    assert!(t.on_nav_key(0x25, false)); // Left -> 100%
    assert_eq!(super::tuning_page::gain_percent(t.config.record_sys_gain), 100);
    assert!(t.on_nav_key(0x20, false)); // Space -> 0%
    assert_eq!(super::tuning_page::gain_percent(t.config.record_sys_gain), 0);
    assert!(t.on_nav_key(0x0D, false)); // Enter -> 100%
    assert_eq!(super::tuning_page::gain_percent(t.config.record_sys_gain), 100);
    assert!(t.on_nav_key(0x28, false)); // Down -> RecordMicGain
    assert_eq!(t.focused, Some(RowId::RecordMicGain));
    assert!(t.on_nav_key(0x26, false)); // Up -> RecordSysGain
    assert_eq!(t.focused, Some(RowId::RecordSysGain));

    // 5. Save 页下拉：Enter 展开 -> Down 选下一项 -> Enter 确认并收起
    let mut s = panel_for_test(Section::Save, crate::theme::Theme::Light);
    s.focused = Some(RowId::QuickFormat);
    assert_eq!(s.config.quick_save.format, SaveFormat::Png);
    assert!(s.on_nav_key(0x0D, false)); // 展开下拉
    assert_eq!(s.open_select, Some(RowId::QuickFormat));
    assert!(s.on_nav_key(0x28, false)); // Down -> Jpeg
    assert!(s.on_nav_key(0x0D, false)); // 确认
    assert_eq!(s.open_select, None);
    assert_eq!(s.config.quick_save.format, SaveFormat::Jpeg);

    // 6. Hotkeys 页：Enter 进入热键捕获态，Esc 退出捕获态
    let mut hk = panel_for_test(Section::Hotkeys, crate::theme::Theme::Light);
    hk.focused = Some(RowId::HotkeyShot);
    assert!(hk.on_nav_key(0x0D, false));
    assert_eq!(hk.capturing, Some(RowId::HotkeyShot));
    hk.on_key(0x1B);
    assert_eq!(hk.capturing, None);

    // 7. Translate 页：Enter 进入「回退语种」编辑，输入后 Tab 提交并切到下一控件
    let mut tr = panel_for_test(Section::Translate, crate::theme::Theme::Light);
    tr.ai_tab = AiTab::Model;
    tr.focused = Some(RowId::TranslateFallback);
    assert!(tr.on_nav_key(0x0D, false));
    assert_eq!(tr.editing.as_ref().map(|e| e.field()), Some(RowId::TranslateFallback));
    for ch in "English".chars() {
        assert!(super::editkeys::on_char(&mut tr, ch));
    }
    assert!(super::editkeys::on_key_with_mods(&mut tr, 0x09, false, false)); // Tab 提交并前进
    assert!(tr.editing.is_none());
    assert_eq!(tr.config.translate.fallback_target_lang, "English");
    assert_eq!(tr.focused, Some(RowId::TranslateVision));

    // 8. 模型 -> OCR 子页签：MI-GAN 模型行应参与键盘 Tab 焦点遍历
    let mut ocr_tab = panel_for_test(Section::Translate, crate::theme::Theme::Light);
    ocr_tab.ai_tab = AiTab::CloudOcr;
    let ocr_focusable = ocr_tab.focusable_rows();
    assert!(
        ocr_focusable.contains(&RowId::MiganModel),
        "MI-GAN 模型行应支持 Tab 聚焦"
    );
}

/// OcrAfterCopy 三态点击选择、PrintScreen 接管警告条与暖陶土焦点环离屏渲染验收。
#[test]
fn ocr_stay_printscreen_banner_and_focus_ring_render_cleanly() {
    use crate::settings::OcrAfterCopy;
    use crate::settings::panel::controls::{H as PANEL_H, RowId};

    // 1. OcrAfterCopy 点击第 3 项「留在选字态」正确写回 Stay
    let mut gen_panel = panel_for_test(Section::General, crate::theme::Theme::Light);
    let ocr_row = gen_panel.find_row(RowId::OcrAfterCopy).expect("应有识别文字后复制行");
    let (_, segs) = super::segmented::rects(&gen_panel, &ocr_row);
    assert_eq!(segs.len(), 3, "OcrAfterCopy 应展示三态分段");
    let stay_seg = segs[2];
    gen_panel.on_click(stay_seg.x + stay_seg.w / 2, stay_seg.y + stay_seg.h / 2);
    assert_eq!(gen_panel.config.ocr_after_copy, OcrAfterCopy::Stay);

    // 2. 聚焦控件必须绘出暖陶土 `Palette.focus` 像素
    for theme in [crate::theme::Theme::Light, crate::theme::Theme::Dark] {
        let mut p = panel_for_test(Section::General, theme);
        p.config.ocr_after_copy = OcrAfterCopy::Stay;
        p.focused = Some(RowId::OcrAfterCopy);
        let (pm, _) = paint(&p);
        let focus = p.palette.focus;
        let focus_px = pm
            .data()
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| {
                (px[0] as i32 - focus[0] as i32).abs()
                    + (px[1] as i32 - focus[1] as i32).abs()
                    + (px[2] as i32 - focus[2] as i32).abs()
                    < 45
            })
            .count();
        assert!(focus_px > 120, "{theme:?} 聚焦环应绘出清晰陶土像素，实际 {focus_px}");
    }

    // 3. PrintScreen 接管警告条：紧跟绑定行下方渲染，不溢出固定高度且绘出琥珀告警墨迹
    for theme in [crate::theme::Theme::Light, crate::theme::Theme::Dark] {
        let mut hk = panel_for_test(Section::Hotkeys, theme);
        hk.config.hotkey.screenshot_key = super::keycap::VK_PRINTSCREEN;
        hk.printscreen_snipping = true;
        let (pm, layout) = paint(&hk);
        assert!(layout.height <= PANEL_H, "提示条不应撑破固定高度");
        let shot = layout
            .items
            .iter()
            .find_map(|it| match it {
                Item::Row(r) if r.id == RowId::HotkeyShot => Some(*r),
                _ => None,
            })
            .expect("截图热键行");
        let hint = layout
            .items
            .iter()
            .find_map(|it| match it {
                Item::Row(r) if r.id == RowId::PrintScreenHint => Some(*r),
                _ => None,
            })
            .expect("应插入 PrintScreen 提示条");
        assert!(hint.rect.y >= shot.rect.y + shot.rect.h, "提示条应位于热键行下方");
        assert!(hint.rect.y + hint.rect.h <= layout.height, "提示条不得越出底边界");
        assert!(ink_of(&pm, hint.control, hk.palette.bg) > 80, "{theme:?} 提示条无墨");
    }
}

/// v0.16.0 视觉验收：`cargo test settings_v16_visual_dump -- --ignored --nocapture`
/// 输出浅色与深色 2x2 拼图（通用三态 OCR + 细节新开关与音量步进 + 快捷键 PrintScreen 提示 + 模型回退语种，
/// 均带暖陶土键盘焦点环）至 `%TEMP%\loupe-visual-qa\settings_v16_{light,dark}.png`。
#[test]
#[ignore]
fn settings_v16_visual_dump() {
    use crate::settings::OcrAfterCopy;
    use crate::settings::panel::controls::{AiTab, RowId};

    let dir = std::env::temp_dir().join("loupe-visual-qa");
    std::fs::create_dir_all(&dir).expect("创建视觉验收目录");

    let pad = 20u32;
    let pw = PANEL_W as u32;

    for (tname, theme) in [
        ("light", crate::theme::Theme::Light),
        ("dark", crate::theme::Theme::Dark),
    ] {
        // 1. General：OcrAfterCopy::Stay + 聚焦环
        let mut p_gen = panel_for_test(Section::General, theme);
        p_gen.config.ocr_after_copy = OcrAfterCopy::Stay;
        p_gen.focused = Some(RowId::OcrAfterCopy);

        // 2. Tuning：展示所有新开关与音量步进 + 聚焦环在系统音量
        let mut p_tune = panel_for_test(Section::Tuning, theme);
        p_tune.config.copy_logical_scale = true;
        p_tune.config.longshot_trim_margin = true;
        p_tune.config.tuning.shot.disable_wheel_tool_switch = true;
        p_tune.config.tuning.pin.esc_confirm = true;
        p_tune.config.record_exit_after_encode = true;
        p_tune.config.record_sys_gain = 1.2;
        p_tune.config.record_mic_gain = 0.8;
        p_tune.focused = Some(RowId::RecordExitAfterEncode);

        // 3. Hotkeys：PrintScreen 绑定 + 接管提示条 + 聚焦环在截图热键
        let mut p_hk = panel_for_test(Section::Hotkeys, theme);
        p_hk.config.hotkey.screenshot_key = super::keycap::VK_PRINTSCREEN;
        p_hk.config.hotkey.screenshot_modifiers = 0;
        p_hk.printscreen_snipping = true;
        p_hk.focused = Some(RowId::HotkeyShot);

        // 4. Translate：模型接口页含「回退语种」+ 聚焦环
        let mut p_tr = panel_for_test(Section::Translate, theme);
        p_tr.ai_tab = AiTab::Model;
        p_tr.focused = Some(RowId::TranslateFallback);

        let frames: Vec<tiny_skia::Pixmap> = [p_gen, p_tune, p_hk, p_tr].into_iter().map(|p| paint(&p).0).collect();

        let ph = frames[0].height();
        let total_w = pw * 2 + pad * 3;
        let total_h = ph * 2 + pad * 3;
        let mut sheet = tiny_skia::Pixmap::new(total_w, total_h).expect("拼图画布");
        let mat = match theme {
            crate::theme::Theme::Light => tiny_skia::Color::from_rgba8(228, 224, 214, 255),
            crate::theme::Theme::Dark => tiny_skia::Color::from_rgba8(24, 24, 22, 255),
        };
        sheet.fill(mat);
        let p_paint = tiny_skia::PixmapPaint::default();
        for (i, frame) in frames.iter().enumerate() {
            let col = (i % 2) as u32;
            let row = (i / 2) as u32;
            let ox = (pad + col * (pw + pad)) as i32;
            let oy = (pad + row * (ph + pad)) as i32;
            sheet.draw_pixmap(ox, oy, frame.as_ref(), &p_paint, tiny_skia::Transform::identity(), None);
        }

        let path = dir.join(format!("settings_v16_{tname}.png"));
        std::fs::write(&path, sheet.encode_png().expect("png")).expect("写入 v0.16 视觉验收图");
        eprintln!("已输出 {path:?}");
    }
}

/// v0.19.0 视觉验收：`cargo test settings_v19_visual_dump -- --ignored --nocapture`
/// 输出浅色与深色双拼图（左：`细节 -> 贴图` 新增两项双列开关；右：`模型 -> OCR` 新增 MI-GAN 离线 AI 擦除行，
/// 均展示暖陶土键盘焦点环与侧边栏 `Loupe v0.19.0` 尾标）至 `%TEMP%\loupe-visual-qa\settings_v19_{light,dark}.png`。
#[test]
#[ignore]
fn settings_v19_visual_dump() {
    use crate::settings::panel::controls::{AiTab, RowId};

    let dir = std::env::temp_dir().join("loupe-visual-qa");
    std::fs::create_dir_all(&dir).expect("创建视觉验收目录");

    let pad = 20u32;
    let pw = PANEL_W as u32;

    for (tname, theme) in [
        ("light", crate::theme::Theme::Light),
        ("dark", crate::theme::Theme::Dark),
    ] {
        // 1. 细节 -> 贴图：聚焦「贴图跨虚拟桌面显示」
        let mut p_tune = panel_for_test(Section::Tuning, theme);
        p_tune.config.pin_all_desktops = true;
        p_tune.config.pin_shake_hide_others = true;
        p_tune.focused = Some(RowId::PinAllDesktops);

        // 2. 模型 -> OCR：展示「离线 AI 擦除（MI-GAN · 26.8 MB）」行 + 聚焦环
        let mut p_ocr = panel_for_test(Section::Translate, theme);
        p_ocr.ai_tab = AiTab::CloudOcr;
        p_ocr.focused = Some(RowId::MiganModel);

        let frames: Vec<tiny_skia::Pixmap> = [p_tune, p_ocr].into_iter().map(|p| paint(&p).0).collect();

        let ph = frames[0].height();
        let total_w = pw * 2 + pad * 3;
        let total_h = ph + pad * 2;
        let mut sheet = tiny_skia::Pixmap::new(total_w, total_h).expect("拼图画布");
        let mat = match theme {
            crate::theme::Theme::Light => tiny_skia::Color::from_rgba8(228, 224, 214, 255),
            crate::theme::Theme::Dark => tiny_skia::Color::from_rgba8(24, 24, 22, 255),
        };
        sheet.fill(mat);
        let p_paint = tiny_skia::PixmapPaint::default();
        for (i, frame) in frames.iter().enumerate() {
            let ox = (pad + i as u32 * (pw + pad)) as i32;
            let oy = pad as i32;
            sheet.draw_pixmap(ox, oy, frame.as_ref(), &p_paint, tiny_skia::Transform::identity(), None);
        }

        let path = dir.join(format!("settings_v19_{tname}.png"));
        std::fs::write(&path, sheet.encode_png().expect("png")).expect("写入 v0.19 视觉验收图");
        eprintln!("已输出 {path:?}");
    }
}
