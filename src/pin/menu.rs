// SPDX-License-Identifier: GPL-3.0-only
//! 贴图右键菜单（Claude Editorial 自绘主题菜单，替代 Win32 原生灰框）：
//! 含快捷键右对齐等宽提示、锁定/标注显隐/灰度/反色/置顶勾选指示、ROI 裁剪、识别复制与多贴图对齐。

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};

use crate::app::popmenu::{self, Anchor, Item, MenuIcon};
use crate::settings::PinPosition;

use super::dib::pin_from;
use super::transform::TransformKind;

const IDM_PIN_COPY: usize = 41001;
const IDM_PIN_SAVE: usize = 41002;
const IDM_PIN_CLOSE: usize = 41003;
const IDM_PIN_CLOSE_ALL: usize = 41004;
const IDM_PIN_EDIT: usize = 41005;
const IDM_PIN_PASSTHROUGH: usize = 41006;
const IDM_PIN_THUMB: usize = 41007;
const IDM_PIN_ROT_CW: usize = 41008;
const IDM_PIN_ROT_CCW: usize = 41009;
const IDM_PIN_FLIP_H: usize = 41010;
const IDM_PIN_FLIP_V: usize = 41011;
const IDM_PIN_OCR: usize = 41012;
const IDM_PIN_GRAYSCALE: usize = 41013;
const IDM_PIN_INVERT: usize = 41014;
const IDM_PIN_RESET: usize = 41017;
const IDM_PIN_TOPMOST: usize = 41018;
const IDM_PIN_LOCK: usize = 41019;
const IDM_PIN_DESTROY: usize = 41020;
const IDM_PIN_COMMIT_CROP: usize = 41021;
const IDM_PIN_CLEAR_ROI: usize = 41022;
const IDM_PIN_HIDE_ANN: usize = 41023;
const IDM_PIN_COPY_CLEAN: usize = 41024;
const IDM_PIN_TABLE_TSV: usize = 41025;
const IDM_PIN_DOC_MD: usize = 41026;
const IDM_PIN_QR_BARCODE: usize = 41027;
const IDM_PIN_COPY_FILE: usize = 41028;
const IDM_PIN_COPY_MD: usize = 41029;
const IDM_PIN_MAKE_QR: usize = 41030;
const IDM_PIN_ANIM_PAUSE: usize = 41031;
const IDM_PIN_ALIGN_H: usize = 41032;
const IDM_PIN_ALIGN_V: usize = 41033;
const IDM_PIN_SHOW_ALL: usize = 41034;
const IDM_PIN_COMPARE: usize = 41035;
const IDM_PIN_COPY_TEXT: usize = 41036;
const IDM_PIN_EXCLUDE_CAPTURE: usize = 41037;
const IDM_PIN_TIDY: usize = 41038;
const IDM_PIN_TIDY_RESTORE: usize = 41039;
const IDM_PIN_ALL_DESKTOPS: usize = 41040;
const IDM_PIN_OPEN_FILE: usize = 41041;
const IDM_PIN_LOCATE_FILE: usize = 41042;
const IDM_PIN_COPY_PATH: usize = 41043;
const IDM_PIN_COPY_REAL_FILE: usize = 41044;
const IDM_PIN_GROUP: usize = 41045;
const IDM_PIN_RETAKE: usize = 41046;
const IDM_PIN_REMOVE_ROWS: usize = 41047;
const IDM_PIN_REMOVE_COLUMNS: usize = 41048;

const IDM_GRP_NEW: usize = 42001;
const IDM_GRP_ONLY_THIS: usize = 42002;
const IDM_GRP_HIDE_THIS: usize = 42003;
const IDM_GRP_CLOSE_THIS: usize = 42004;
const IDM_GRP_ASSIGN_BASE: usize = 42100;

/// 显示主题感知自绘右键菜单并分发动作。
/// 严格按 `hwnd` 短期借用：在进入任何嵌套消息循环（弹出菜单 / 分组输入框 / 对比选择框）前释放 `&mut PinWindow`，
/// 返回后再通过 `pin_from(hwnd)` 重新核验存活与借用，彻底杜绝 Rust 可变别名 UB 与销毁后 UAF。
pub(super) fn on_context_menu(hwnd: HWND) {
    let (items, qr_candidate) = {
        let Some(win) = (unsafe { pin_from(hwnd) }) else {
            return;
        };
        let collapsed = win.is_collapsed();
        let ocr_on = win.ocr_active();
        let fx = win.color_fx();
        let topmost = win.is_topmost();
        let all_desktops = win.all_desktops;
        let locked = win.locked;
        let exclude_capture = win.exclude_capture;
        let has_roi = win.roi_crop.is_some();
        let has_annotations = !win.annotations.is_empty();
        let hide_ann = win.hide_annotations;
        let is_anim = win.is_animated();
        let anim_paused = win.is_anim_paused();
        let is_file_card = win.is_file_card();
        let is_dir_card = win.file_path.as_ref().is_some_and(|p| p.is_dir());
        let group_label = format!("贴图分组：{}…", win.group);
        let qr_candidate = if is_file_card { None } else { win.candidate_qr_text() };
        let multi_pins = super::count() >= 2;
        let has_tidy_undo = super::has_saved_tidy_layout();
        let any_hidden = super::any_hidden();

        let mut items = Vec::new();
        if is_file_card {
            items.extend([
                Item::new(IDM_PIN_OPEN_FILE, if is_dir_card { "打开文件夹" } else { "打开文件" })
                    .with_icon(MenuIcon::File)
                    .with_shortcut("双击"),
                Item::new(IDM_PIN_LOCATE_FILE, "在资源管理器中定位").with_icon(MenuIcon::LiveWindow),
                Item::new(IDM_PIN_COPY_PATH, "复制文件路径")
                    .with_icon(MenuIcon::Copy)
                    .with_shortcut("Ctrl+C")
                    .with_sep(),
                Item::new(
                    IDM_PIN_COPY_REAL_FILE,
                    if is_dir_card { "复制文件夹" } else { "复制文件" },
                )
                .with_icon(MenuIcon::File),
                Item::owned(IDM_PIN_GROUP, group_label)
                    .with_icon(MenuIcon::Table)
                    .with_sep(),
                Item::new(IDM_PIN_TOPMOST, "窗口置顶")
                    .with_icon(MenuIcon::Topmost)
                    .with_shortcut("T")
                    .with_checked(topmost),
                Item::new(IDM_PIN_ALL_DESKTOPS, "跨虚拟桌面显示")
                    .with_icon(MenuIcon::LiveWindow)
                    .with_checked(all_desktops),
                Item::new(IDM_PIN_LOCK, "锁定贴图")
                    .with_icon(MenuIcon::Lock)
                    .with_shortcut("L")
                    .with_checked(locked),
                Item::new(IDM_PIN_EXCLUDE_CAPTURE, "共享/截屏时隐藏")
                    .with_icon(MenuIcon::EyeOff)
                    .with_checked(exclude_capture),
                Item::new(IDM_PIN_PASSTHROUGH, "鼠标穿透")
                    .with_icon(MenuIcon::Mouse)
                    .with_shortcut("Ctrl+T"),
            ]);
            if multi_pins {
                items.push(Item::new(IDM_PIN_ALIGN_H, "并排对齐全部贴图").with_icon(MenuIcon::AlignH));
                items.push(Item::new(IDM_PIN_ALIGN_V, "垂直对齐全部贴图").with_icon(MenuIcon::AlignV));
                items.push(Item::new(IDM_PIN_TIDY, "散开整理贴图").with_icon(MenuIcon::Table));
            }
            if has_tidy_undo {
                items.push(Item::new(IDM_PIN_TIDY_RESTORE, "还原整理前位置").with_icon(MenuIcon::Restore));
            }
            if any_hidden {
                items.push(Item::new(IDM_PIN_SHOW_ALL, "显示全部贴图").with_icon(MenuIcon::Eye));
            }
        } else {
            items.extend([
                Item::new(IDM_PIN_EDIT, "编辑标注")
                    .with_icon(MenuIcon::Edit)
                    .with_shortcut("Space"),
                Item::new(IDM_PIN_OCR, if ocr_on { "退出文字识别" } else { "文字识别" })
                    .with_icon(MenuIcon::Ocr)
                    .with_shortcut("Shift+C")
                    .with_checked(ocr_on),
                Item::new(IDM_PIN_TABLE_TSV, "表格识别复制 (TSV)")
                    .with_icon(MenuIcon::Table)
                    .with_shortcut("Shift+Q"),
                Item::new(IDM_PIN_DOC_MD, "文档识别复制 (Markdown)")
                    .with_icon(MenuIcon::Doc)
                    .with_shortcut("Shift+E"),
                Item::new(IDM_PIN_QR_BARCODE, "识别二维码 / 条码")
                    .with_icon(MenuIcon::Barcode)
                    .with_shortcut("Shift+D"),
            ]);

            if qr_candidate.is_some() {
                items.push(Item::new(IDM_PIN_MAKE_QR, "生成二维码贴图").with_icon(MenuIcon::Qr));
            }
            if has_annotations {
                items.push(
                    Item::new(IDM_PIN_HIDE_ANN, "隐藏标注")
                        .with_icon(MenuIcon::EyeOff)
                        .with_shortcut("H")
                        .with_checked(hide_ann),
                );
            }

            if win.text.is_some() {
                items.push(
                    Item::new(IDM_PIN_COPY_TEXT, "复制全文")
                        .with_icon(MenuIcon::Copy)
                        .with_shortcut("Ctrl+C")
                        .with_sep(),
                );
                items.push(Item::new(IDM_PIN_COPY, "复制图像").with_icon(MenuIcon::Copy));
            } else {
                items.push(
                    Item::new(IDM_PIN_COPY, "复制图像")
                        .with_icon(MenuIcon::Copy)
                        .with_shortcut("Ctrl+C")
                        .with_sep(),
                );
            }
            if has_annotations {
                items.push(Item::new(IDM_PIN_COPY_CLEAN, "复制原图（不含标注）").with_icon(MenuIcon::Copy));
            }
            items.push(Item::new(IDM_PIN_COPY_FILE, "复制为图片文件").with_icon(MenuIcon::File));
            items.push(Item::new(IDM_PIN_COPY_MD, "复制为 Markdown").with_icon(MenuIcon::Code));
            items.push(
                Item::new(IDM_PIN_SAVE, "保存图像…")
                    .with_icon(MenuIcon::Save)
                    .with_shortcut("Ctrl+S"),
            );

            if has_roi {
                items.push(
                    Item::new(IDM_PIN_COMMIT_CROP, "裁剪为选中区域")
                        .with_icon(MenuIcon::Crop)
                        .with_sep(),
                );
                items.push(Item::new(IDM_PIN_REMOVE_ROWS, "去掉所选行并生成新贴图").with_icon(MenuIcon::Crop));
                items.push(Item::new(IDM_PIN_REMOVE_COLUMNS, "去掉所选列并生成新贴图").with_icon(MenuIcon::Crop));
                items.push(Item::new(IDM_PIN_CLEAR_ROI, "清除裁切框").with_icon(MenuIcon::Close));
            }

            items.push(
                Item::new(IDM_PIN_THUMB, if collapsed { "展开原图" } else { "缩略图模式" })
                    .with_icon(MenuIcon::Thumb)
                    .with_shortcut("R")
                    .with_sep(),
            );
            if is_anim {
                items.push(
                    Item::new(
                        IDM_PIN_ANIM_PAUSE,
                        if anim_paused {
                            "继续播放动图"
                        } else {
                            "暂停动图"
                        },
                    )
                    .with_icon(MenuIcon::PlayPause)
                    .with_shortcut("P"),
                );
            }
            items.extend([
                Item::new(IDM_PIN_ROT_CW, "向右旋转 90°")
                    .with_icon(MenuIcon::RotateCw)
                    .with_shortcut("1"),
                Item::new(IDM_PIN_ROT_CCW, "向左旋转 90°")
                    .with_icon(MenuIcon::RotateCcw)
                    .with_shortcut("2"),
                Item::new(IDM_PIN_FLIP_H, "水平翻转")
                    .with_icon(MenuIcon::FlipH)
                    .with_shortcut("3"),
                Item::new(IDM_PIN_FLIP_V, "垂直翻转")
                    .with_icon(MenuIcon::FlipV)
                    .with_shortcut("4"),
                Item::new(IDM_PIN_GRAYSCALE, "灰度化")
                    .with_icon(MenuIcon::Filter)
                    .with_shortcut("5")
                    .with_checked(fx.grayscale),
                Item::new(IDM_PIN_INVERT, "反色")
                    .with_icon(MenuIcon::Filter)
                    .with_shortcut("6")
                    .with_checked(fx.invert),
                Item::new(IDM_PIN_RESET, "重置处理")
                    .with_icon(MenuIcon::Reset)
                    .with_shortcut("0"),
                Item::owned(IDM_PIN_GROUP, group_label)
                    .with_icon(MenuIcon::Table)
                    .with_sep(),
                Item::new(IDM_PIN_TOPMOST, "窗口置顶")
                    .with_icon(MenuIcon::Topmost)
                    .with_shortcut("T")
                    .with_checked(topmost),
                Item::new(IDM_PIN_ALL_DESKTOPS, "跨虚拟桌面显示")
                    .with_icon(MenuIcon::LiveWindow)
                    .with_checked(all_desktops),
                Item::new(IDM_PIN_LOCK, "锁定贴图")
                    .with_icon(MenuIcon::Lock)
                    .with_shortcut("L")
                    .with_checked(locked),
                Item::new(IDM_PIN_EXCLUDE_CAPTURE, "共享/截屏时隐藏")
                    .with_icon(MenuIcon::EyeOff)
                    .with_checked(exclude_capture),
                Item::new(IDM_PIN_PASSTHROUGH, "鼠标穿透")
                    .with_icon(MenuIcon::Mouse)
                    .with_shortcut("Ctrl+T"),
            ]);

            if win.source.is_some() {
                items.push(
                    Item::new(IDM_PIN_RETAKE, "原位复拍并对比")
                        .with_icon(MenuIcon::Compare)
                        .with_shortcut("F5"),
                );
            }
            if multi_pins {
                items.push(Item::new(IDM_PIN_COMPARE, "与另一张贴图卷帘对比").with_icon(MenuIcon::Compare));
                items.push(Item::new(IDM_PIN_ALIGN_H, "并排对齐全部贴图").with_icon(MenuIcon::AlignH));
                items.push(Item::new(IDM_PIN_ALIGN_V, "垂直对齐全部贴图").with_icon(MenuIcon::AlignV));
                items.push(Item::new(IDM_PIN_TIDY, "散开整理贴图").with_icon(MenuIcon::Table));
            }
            if has_tidy_undo {
                items.push(Item::new(IDM_PIN_TIDY_RESTORE, "还原整理前位置").with_icon(MenuIcon::Restore));
            }
            if any_hidden {
                items.push(Item::new(IDM_PIN_SHOW_ALL, "显示全部贴图").with_icon(MenuIcon::Eye));
            }
        }

        items.extend([
            Item::new(IDM_PIN_CLOSE, "关闭")
                .with_icon(MenuIcon::Close)
                .with_shortcut("Esc")
                .with_sep(),
            Item::new(IDM_PIN_DESTROY, "永久销毁")
                .with_icon(MenuIcon::Trash)
                .with_shortcut("Ctrl+D")
                .with_danger(),
            Item::new(IDM_PIN_CLOSE_ALL, "关闭全部")
                .with_icon(MenuIcon::Trash)
                .with_danger(),
        ]);
        (items, qr_candidate)
    };

    let palette = super::theme_palette();
    let Some(selected) = popmenu::popup_at(hwnd, items, palette, Anchor::BelowRight) else {
        return;
    };
    if selected == IDM_PIN_GROUP {
        open_group_submenu(hwnd);
        return;
    }
    if selected == IDM_PIN_COMPARE {
        let Some(hinstance) = (unsafe { pin_from(hwnd) }).map(|w| w.hinstance) else {
            return;
        };
        if let Err(e) = super::compare_with_other(hwnd, hinstance)
            && let Some(win) = unsafe { pin_from(hwnd) }
        {
            win.show_toast(super::tools::truncate_chars(&e, 26));
        }
        return;
    }
    let Some(win) = (unsafe { pin_from(hwnd) }) else {
        return;
    };

    match selected {
        IDM_PIN_OPEN_FILE => win.open_file_card(),
        IDM_PIN_LOCATE_FILE => win.locate_file_card_in_explorer(),
        IDM_PIN_COPY_PATH => {
            win.copy_file_card_path();
        }
        IDM_PIN_COPY_REAL_FILE => win.copy_file_card_hdrop(),
        IDM_PIN_EDIT => super::request_edit(hwnd),
        IDM_PIN_OCR => win.toggle_ocr(),
        IDM_PIN_TABLE_TSV => win.copy_table_tsv_action(),
        IDM_PIN_DOC_MD => win.copy_doc_markdown_action(),
        IDM_PIN_QR_BARCODE => win.decode_qr_or_barcode_action(),
        IDM_PIN_MAKE_QR => {
            if let Some(txt) = qr_candidate {
                let show_border = win.pad > 0;
                if let Err(e) = super::create_qr_pin_with_privacy(
                    &txt,
                    win.hinstance,
                    PinPosition::Center,
                    show_border,
                    win.private,
                ) {
                    win.show_toast(super::tools::truncate_chars(&e, 26));
                }
            }
        }
        IDM_PIN_HIDE_ANN => win.toggle_annotations(),
        IDM_PIN_COPY_TEXT => {
            win.copy_full_text_if_card();
        }
        IDM_PIN_COPY => win.copy_image(),
        IDM_PIN_COPY_CLEAN => win.copy_clean_image(),
        IDM_PIN_COPY_FILE => win.copy_as_file(),
        IDM_PIN_COPY_MD => win.copy_as_markdown_uri(),
        IDM_PIN_SAVE => super::request_save(hwnd),
        IDM_PIN_RETAKE => {
            if let Err(e) = win.retake() {
                win.show_toast(e);
            }
        }
        IDM_PIN_REMOVE_ROWS => win.remove_band(true),
        IDM_PIN_REMOVE_COLUMNS => win.remove_band(false),
        IDM_PIN_COMMIT_CROP => win.commit_roi_crop(),
        IDM_PIN_CLEAR_ROI => win.clear_roi_crop(),
        IDM_PIN_THUMB => win.toggle_collapse(),
        IDM_PIN_ANIM_PAUSE => win.toggle_anim_pause(),
        IDM_PIN_ROT_CW => win.apply_transform(TransformKind::RotateCw),
        IDM_PIN_ROT_CCW => win.apply_transform(TransformKind::RotateCcw),
        IDM_PIN_FLIP_H => win.apply_transform(TransformKind::FlipH),
        IDM_PIN_FLIP_V => win.apply_transform(TransformKind::FlipV),
        IDM_PIN_GRAYSCALE => win.toggle_grayscale(),
        IDM_PIN_INVERT => win.toggle_invert(),
        IDM_PIN_RESET => win.reset_all(),
        IDM_PIN_TOPMOST => win.toggle_topmost(),
        IDM_PIN_ALL_DESKTOPS => win.toggle_all_desktops(),
        IDM_PIN_LOCK => win.toggle_lock(),
        IDM_PIN_EXCLUDE_CAPTURE => win.toggle_exclude_capture(),
        IDM_PIN_PASSTHROUGH => super::passthrough::set(hwnd, true),
        IDM_PIN_ALIGN_H => super::align_all_horizontal(),
        IDM_PIN_ALIGN_V => super::align_all_left(),
        IDM_PIN_TIDY => {
            if super::tidy_all_pins(hwnd) == 0 {
                win.show_toast("可整理贴图不足 2 张");
            }
        }
        IDM_PIN_TIDY_RESTORE => {
            let n = super::restore_tidy_layout();
            if n > 0 {
                win.show_toast(format!("已还原 {n} 张贴图位置"));
            }
        }
        IDM_PIN_SHOW_ALL => super::show_all_pins(),
        IDM_PIN_CLOSE => {
            let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        }
        IDM_PIN_DESTROY => {
            win.destroy_without_history = true;
            let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        }
        IDM_PIN_CLOSE_ALL => super::close_all(),
        _ => {}
    }
}

/// 弹出贴图分组管理二级菜单（分配分组、新建分组、仅显示本组、隐藏本组、关闭本组）。
fn open_group_submenu(hwnd: HWND) {
    let palette = super::theme_palette();
    let summaries = super::group_summaries();
    let current = {
        let Some(win) = (unsafe { pin_from(hwnd) }) else {
            return;
        };
        win.group.clone()
    };

    let mut items = Vec::new();
    for (idx, gs) in summaries.iter().enumerate() {
        items.push(
            Item::owned(IDM_GRP_ASSIGN_BASE + idx, format!("{} ({})", gs.name, gs.total))
                .with_checked(gs.name == current),
        );
    }
    items.push(Item::new(IDM_GRP_NEW, "新建分组…").with_icon(MenuIcon::Edit));
    items.push(
        Item::new(IDM_GRP_ONLY_THIS, "仅显示本组")
            .with_icon(MenuIcon::Eye)
            .with_sep(),
    );
    items.push(Item::new(IDM_GRP_HIDE_THIS, "隐藏本组").with_icon(MenuIcon::EyeOff));
    items.push(
        Item::new(IDM_GRP_CLOSE_THIS, "关闭本组")
            .with_icon(MenuIcon::Trash)
            .with_danger(),
    );

    let Some(choice) = popmenu::popup_at(hwnd, items, palette, Anchor::BelowRight) else {
        return;
    };
    match choice {
        IDM_GRP_NEW => {
            if let Some(name) = super::group::prompt_new_group_name(hwnd, palette)
                && let Some(win) = unsafe { pin_from(hwnd) }
            {
                win.group = name.clone();
                win.show_toast(format!("已移至分组「{name}」"));
            }
        }
        IDM_GRP_ONLY_THIS => {
            super::show_group_only(&current);
            if let Some(win) = unsafe { pin_from(hwnd) } {
                win.show_toast(format!("仅显示分组「{current}」"));
            }
        }
        IDM_GRP_HIDE_THIS => {
            super::set_group_visible(&current, false);
        }
        IDM_GRP_CLOSE_THIS => {
            super::close_group(&current);
        }
        id if id >= IDM_GRP_ASSIGN_BASE => {
            let idx = id - IDM_GRP_ASSIGN_BASE;
            if let Some(gs) = summaries.get(idx)
                && let Some(win) = unsafe { pin_from(hwnd) }
            {
                win.group = gs.name.clone();
                win.show_toast(format!("已移至分组「{}」", gs.name));
            }
        }
        _ => {}
    }
}
