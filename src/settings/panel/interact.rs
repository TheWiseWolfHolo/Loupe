// SPDX-License-Identifier: GPL-3.0-only
//! 设置面板鼠标交互：悬停/点击、窗口自适应。
//! 键盘捕获见 `keys`，窗口过程与绘制见 `wnd` 与 `draw`，消息循环见 `super::run`。

mod keys;

use windows::Win32::UI::WindowsAndMessaging::{MB_ICONWARNING, MB_OK};

use crate::app::message_box;
use crate::overlay::geometry::in_rect;
use crate::settings::{GroupState, ThemeSetting};
use crate::theme::{self};

use super::Panel;
use super::controls::{Item, NAV_H, NAV_TOP_PAD, RowId, RowKind, Section};
use super::keycap::Zone;

impl Panel {
    /// 命中：导航区 → (分类, None)；内容区 → (None, 行下标)。
    pub(super) fn hover_at(&self, x: i32, y: i32) -> (Option<Section>, Option<usize>) {
        // 通知覆盖区域不报行悬停：否则通知下面的行会跟着亮
        if super::copyinfo::is_over(self, x, y) {
            return (None, None);
        }
        if x < self.nav_w() {
            let top = (NAV_TOP_PAD as f32 * self.scale) as i32;
            if y < top {
                return (None, None);
            }
            let nh = (NAV_H as f32 * self.scale) as i32;
            return (Section::ALL.get(((y - top) / nh.max(1)) as usize).copied(), None);
        }
        (None, self.hit_line(x, y).map(|(i, _, _)| i))
    }

    /// 命中的顶部子页签（「模型」页）。
    pub(super) fn hit_tab(&self, x: i32, y: i32) -> Option<super::controls::AiTab> {
        self.layout().items.iter().find_map(|it| match it {
            Item::Tab(t) if in_rect(t.rect, x, y) => Some(t.tab),
            _ => None,
        })
    }

    /// 命中当前节的内容行：返回 (行下标, 控件 ID, 行内区域)。
    fn hit_line(&self, x: i32, y: i32) -> Option<(usize, RowId, Zone)> {
        let layout = self.layout();
        let mut idx = 0usize;
        for item in &layout.items {
            if let Item::Row(r) = item {
                if in_rect(r.rect, x, y) {
                    // 纯说明卡片与提示条不响应悬停或点击
                    if matches!(r.id, RowId::CloudOcrNote | RowId::PrintScreenHint) {
                        return None;
                    }
                    // 按钮行只有按钮本身可点：点在「恢复默认 / 版本更新」按钮外的同一行算点空白
                    // （绘制上该行也不高亮），否则按钮外一大片区域都会触发它。
                    if r.kind == RowKind::Button {
                        if r.id == RowId::CheckUpdate
                            && !crate::update::state::is_actionable(&crate::update::state::phase())
                        {
                            return None;
                        }
                        if r.id == RowId::MiganModel && !super::link::migan_is_actionable() {
                            return None;
                        }
                        if !in_rect(super::link::button_rect(self, r), x, y) {
                            return None;
                        }
                    }
                    // 「关于」行同理：整行只有「我要反馈」按钮可点；命中它时按
                    // `RowId::CopyInfo` 返回，让点击逻辑落到反馈动作上（行的 ID 仍是 About）
                    let id = if r.kind == RowKind::About {
                        if !in_rect(super::link::about_button_rect(self, r), x, y) {
                            return None;
                        }
                        RowId::CopyInfo
                    } else {
                        r.id
                    };
                    // 清除按钮在控件区内部，必须先判，否则会被当成键帽进捕获
                    let zone = if in_rect(r.clear, x, y) {
                        Zone::Clear
                    } else if in_rect(r.control, x, y) {
                        Zone::Control
                    } else {
                        Zone::Label
                    };
                    return Some((idx, id, zone));
                }
                idx += 1;
            }
        }
        None
    }

    pub(super) fn on_click(&mut self, x: i32, y: i32) {
        // 「我要反馈」通知先命中：点其中按钮打开反馈页，点其它位置只吞掉
        if super::copyinfo::on_click(self, x, y) {
            return;
        }
        // 下拉列表展开时：点击**只**用于选项或关闭，不穿透到其它控件
        if self.open_select.is_some() {
            super::savepage::on_list_click(self, x, y);
            return;
        }
        // 变量说明浮层展开时：任意点击先收起它，并吞掉这次点击（防止误触后面的控件）
        if self.var_help {
            self.var_help = false;
            return;
        }
        // 点在文件名输入框里：把光标放到点击处，不结束编辑
        if super::textbox::click(self, x, y) {
            return;
        }
        // 文本编辑中：任何点击先提交（输入框外点击 = 结束编辑）
        super::textbox::commit(self);
        // 鼠标点在非文本区时清掉键盘焦点环，保持鼠标操作界面干净
        self.focused = None;
        // 左侧导航：切换分类
        if x < self.nav_w() {
            let top = (NAV_TOP_PAD as f32 * self.scale) as i32;
            let nh = (NAV_H as f32 * self.scale) as i32;
            if y >= top
                && let Some(sec) = Section::ALL.get(((y - top) / nh.max(1)) as usize).copied()
            {
                self.end_capture();
                self.section = sec;
                self.focused = None;
                self.hover = None;
                self.tab_hover = None;
                self.open_select = None;
                self.select_hover = None;
            }
            return;
        }
        // 「模型」页顶部子页签切换
        if let Some(tab) = self.hit_tab(x, y) {
            if self.ai_tab != tab {
                self.end_capture();
                self.ai_tab = tab;
                self.focused = None;
                self.hover = None;
                self.open_select = None;
                self.select_hover = None;
                self.tab_hover = Some(tab);
            }
            return;
        }
        let Some((_, id, zone)) = self.hit_line(x, y) else {
            // 点空白处退出捕获态并恢复全局热键
            self.end_capture();
            return;
        };
        // 步进数值行：点减号 / 加号调节，点行内其它位置只退出捕获态
        if let Some(row) = self.find_row(id).filter(|r| r.kind == RowKind::Stepper) {
            self.end_capture();
            if let Some(delta) = super::widgets::hit_stepper(self, &row, x, y) {
                super::tuning_page::step_gain(self, row.id, delta);
            }
            return;
        }
        // 分段选择行：点到哪个选项就执行哪个选项的动作
        let id = match super::segmented::hit(self, x, y) {
            Some(Some(target)) => target,
            Some(None) => {
                self.end_capture();
                return;
            }
            None => id,
        };
        self.dispatch_row(id, zone);
    }

    /// 查找当前布局中指定 `RowId` 对应的行几何。
    pub(super) fn find_row(&self, id: RowId) -> Option<super::controls::Row> {
        self.layout().items.into_iter().find_map(|it| match it {
            Item::Row(r) if r.id == id => Some(r),
            _ => None,
        })
    }

    /// 统一的行动作分发（鼠标点击与键盘激活共用）。
    pub(super) fn dispatch_row(&mut self, id: RowId, zone: Zone) {
        // 快捷键行：点键帽进捕获、点右侧清除按钮直接清空
        if super::keycap::is_key_row(id) {
            match zone {
                Zone::Clear => self.clear_key(id),
                Zone::Control => {
                    self.end_capture();
                    self.begin_capture(id);
                }
                Zone::Label => self.end_capture(),
            }
            return;
        }
        // 一键恢复默认（快捷键页底部）
        if id == RowId::ResetKeys {
            self.reset_keys();
            return;
        }
        // 「保存」页的新控件：开关 / 下拉 / 预览 / 按钮 / 变量说明
        if super::savepage::on_click(self, id) {
            return;
        }
        match id {
            // 连按两次退出：下次截图生效
            RowId::ConfirmCancel => {
                self.end_capture();
                self.config.confirm_cancel = !self.config.confirm_cancel;
                self.config_dirty = true;
            }
            RowId::Autostart => {
                self.end_capture();
                let next = !self.autostart_on;
                if crate::app::autostart::set_autostart(next) {
                    self.autostart_on = next;
                    // 同步配置并标记立即应用（config.auto_start 与任务计划一致）
                    self.config.auto_start = next;
                    self.config_dirty = true;
                } else {
                    message_box(
                        None,
                        "开机自启设置失败：无法写入或清除当前用户启动项。",
                        MB_OK | MB_ICONWARNING,
                    );
                }
            }
            RowId::ThemeFollow => {
                self.end_capture();
                self.set_theme(ThemeSetting::Follow);
            }
            RowId::ThemeLight => {
                self.end_capture();
                self.set_theme(ThemeSetting::Light);
            }
            RowId::ThemeDark => {
                self.end_capture();
                self.set_theme(ThemeSetting::Dark);
            }
            // 界面缩放：改工作副本 + 立即按新倍率重排面板，
            // 选完当场就能看到效果（调用方随后 fit_window + 重绘）
            id if super::controls::ui_scale_of(id).is_some() => {
                self.end_capture();
                if let Some(m) = super::controls::ui_scale_of(id)
                    && self.config.ui_scale != m
                {
                    self.config.ui_scale = m;
                    self.scale = crate::overlay::ui::Ui::resolve(m).scale();
                    // 重排后行位置全变：旧悬停行失效（鼠标不动时不会收到新的 WM_MOUSEMOVE）
                    self.hover = None;
                    self.nav_hover = None;
                    self.config_dirty = true;
                }
            }
            // 贴图位置：一行开关，开 = 居中、关 = 原位置。
            // 两者都立即写回（不等关面板），这样面板开着时按 Ctrl+1 截图就是新行为。
            RowId::PinPosCenter => {
                self.end_capture();
                self.config.pin_position = match self.config.pin_position {
                    crate::settings::PinPosition::Center => crate::settings::PinPosition::Original,
                    crate::settings::PinPosition::Original => crate::settings::PinPosition::Center,
                };
                self.config_dirty = true;
            }
            RowId::PinDoubleClick => {
                self.end_capture();
                self.config.pin_double_click = match self.config.pin_double_click {
                    crate::settings::PinDoubleClick::Thumbnail => crate::settings::PinDoubleClick::Close,
                    crate::settings::PinDoubleClick::Close => crate::settings::PinDoubleClick::Thumbnail,
                };
                self.config_dirty = true;
            }
            // 双击选区空白的动作：开 = 贴图，关 = 复制；同样立即写回
            RowId::TunePick(row, i) => {
                self.end_capture();
                let id = super::tuning_page::SEG_ROWS[row as usize % super::tuning_page::SEG_ROWS.len()];
                super::tuning_page::apply(self, id, Some(i as usize));
            }
            RowId::TuneGuides
            | RowId::TuneCursor
            | RowId::TuneDisableWheel
            | RowId::CopyLogicalScale
            | RowId::LongshotTrimMargin
            | RowId::TuneShadow
            | RowId::TunePinEscConfirm
            | RowId::PinAllDesktops
            | RowId::PinShakeHideOthers
            | RowId::TuneSmoothCursor
            | RowId::RecordExitAfterEncode
            | RowId::TuneKeepLayout
            | RowId::TuneGlobalMouse => {
                self.end_capture();
                super::tuning_page::apply(self, id, None);
            }
            RowId::MiganModel => {
                self.end_capture();
                if super::link::migan_is_actionable()
                    && crate::ocr::inpaint_onnx::start_download_async(
                        self.hwnd.0 as isize,
                        super::window::WM_MIGAN_DOWNLOAD_PROGRESS,
                    )
                {
                    self.show_toast("开始下载 MI-GAN 离线擦除模型…", true);
                }
            }
            RowId::TranslatePick(thinking, i) => {
                self.end_capture();
                let t = &mut self.config.translate;
                if thinking {
                    t.thinking = crate::translate::Thinking::ALL[i as usize % 6];
                } else {
                    t.format = crate::translate::ApiFormat::ALL[i as usize % 4];
                }
                self.config_dirty = true;
                self.sync_ai_config();
            }
            RowId::TranslateVision => {
                self.end_capture();
                self.config.translate.vision_translate = !self.config.translate.vision_translate;
                self.config_dirty = true;
                self.sync_ai_config();
            }
            RowId::CloudOcrPick(i) => {
                self.end_capture();
                let all = crate::translate::CloudOcrEngine::ALL;
                self.config.cloud_ocr.engine = all[i as usize % all.len()];
                self.hover = None;
                self.config_dirty = true;
                self.sync_ai_config();
            }
            RowId::CloudOcrDirect => {
                self.end_capture();
                self.config.tuning.cloud_ocr_direct = !self.config.tuning.cloud_ocr_direct;
                self.config_dirty = true;
                crate::settings::tuning::set(self.config.tuning);
            }
            RowId::PromptSlotPick(i) => {
                self.end_capture();
                let all = super::controls::PromptSlot::ALL;
                let next = all[i as usize % all.len()];
                if self.prompt_slot != next {
                    self.prompt_slot = next;
                    self.prompt_scroll = 0.0;
                    self.hover = None;
                }
            }
            RowId::ResetPrompts => {
                self.end_capture();
                let slot = self.prompt_slot;
                if self.editing.as_ref().is_some_and(|e| e.field() == RowId::PromptEditor) {
                    self.editing = None;
                }
                let stored = slot.stored_mut(&mut self.config.translate);
                let changed = !stored.is_empty();
                stored.clear();
                self.prompt_scroll = 0.0;
                if changed {
                    self.config_dirty = true;
                    self.sync_ai_config();
                    self.show_toast("已恢复默认提示词", true);
                }
            }
            RowId::OcrAfterCopyPick(i) => {
                self.end_capture();
                self.config.ocr_after_copy = match i % 3 {
                    0 => crate::settings::OcrAfterCopy::Close,
                    1 => crate::settings::OcrAfterCopy::PinText,
                    _ => crate::settings::OcrAfterCopy::Stay,
                };
                self.config_dirty = true;
            }
            RowId::OcrAfterCopy => {
                self.end_capture();
                self.config.ocr_after_copy = match self.config.ocr_after_copy {
                    crate::settings::OcrAfterCopy::Close => crate::settings::OcrAfterCopy::PinText,
                    crate::settings::OcrAfterCopy::PinText => crate::settings::OcrAfterCopy::Stay,
                    crate::settings::OcrAfterCopy::Stay => crate::settings::OcrAfterCopy::Close,
                };
                self.config_dirty = true;
            }
            RowId::DoubleClick => {
                self.end_capture();
                self.config.double_click_action = match self.config.double_click_action {
                    crate::settings::DoubleClickAction::Copy => crate::settings::DoubleClickAction::Pin,
                    crate::settings::DoubleClickAction::Pin => crate::settings::DoubleClickAction::Copy,
                };
                self.config_dirty = true;
            }
            // 窗口吸附：下次截图生效（与双击动作、贴图位置同一写回路径）
            RowId::WindowSnap => {
                self.end_capture();
                self.config.window_snap = !self.config.window_snap;
                self.config_dirty = true;
            }
            // 控件级捕捉：同样立即写回
            RowId::ControlSnap => {
                self.end_capture();
                self.config.control_snap = !self.config.control_snap;
                self.config_dirty = true;
            }
            // 全屏游戏时暂停热键（默认关闭）
            RowId::FullscreenPauseHotkeys => {
                self.end_capture();
                self.config.fullscreen_pause_hotkeys = !self.config.fullscreen_pause_hotkeys;
                self.config_dirty = true;
            }
            // 启动时恢复未关闭贴图（默认开启）
            RowId::RestorePinsOnStartup => {
                self.end_capture();
                self.config.restore_pins_on_startup = !self.config.restore_pins_on_startup;
                self.config_dirty = true;
            }
            RowId::ShotHistory => {
                self.end_capture();
                if matches!(zone, Zone::Clear) {
                    match crate::output::history::clear() {
                        Ok(()) => {
                            crate::app::history_search::notify_history_cleared();
                            self.show_toast("已清空截图历史", true);
                        }
                        Err(e) => self.show_toast(e, false),
                    }
                } else {
                    self.config.shot_history_max = if self.config.shot_history_max == 0 {
                        crate::output::history::DEFAULT_MAX_SHOTS
                    } else {
                        0
                    };
                    self.config_dirty = true;
                }
            }
            // 资源管理器右键「使用 Loupe 贴图」（纯 HKCU，零 UAC）
            RowId::ExplorerContextMenu => {
                self.end_capture();
                match crate::app::shell_menu::toggle() {
                    Ok(installed) => {
                        self.shell_menu_on = installed;
                        let msg = if installed {
                            "已添加资源管理器右键「使用 Loupe 贴图」"
                        } else {
                            "已移除资源管理器右键「使用 Loupe 贴图」"
                        };
                        self.show_toast(msg, true);
                    }
                    Err(e) => self.show_toast(format!("右键菜单设置失败：{e}"), false),
                }
            }
            // 导出本地配置（纯本地 TOML）
            RowId::ExportConfig => {
                self.end_capture();
                if let Some(path) = crate::settings::config_dlg::pick_export_path(self.hwnd) {
                    match self.config.export_to_path(&path) {
                        Ok(()) => self.show_toast("已导出本地配置文件", true),
                        Err(e) => self.show_toast(e, false),
                    }
                }
            }
            // 导入本地配置（纯本地 TOML，同服务地址下自动保留现有接口密钥）
            RowId::ImportConfig => {
                self.end_capture();
                if let Some(path) = crate::settings::config_dlg::pick_import_path(self.hwnd) {
                    match self.config.import_preserving_keys(&path) {
                        Ok(imported) => {
                            self.config = imported;
                            let resolved = theme::resolve(self.config.theme);
                            self.palette = theme::palette(resolved);
                            self.scale = crate::overlay::ui::Ui::resolve(self.config.ui_scale).scale();
                            self.hover = None;
                            self.nav_hover = None;
                            super::window::apply_dark_titlebar(self.hwnd, resolved == theme::Theme::Dark);
                            self.config_dirty = true;
                            self.config_imported = true;
                            self.sync_ai_config();
                            crate::pin::sync_desktop_scope(self.config.pin_all_desktops);
                            crate::pin::set_shake_hide_others(self.config.pin_shake_hide_others);
                            self.show_toast("已导入本地配置并立即生效", true);
                        }
                        Err(e) => self.show_toast(e, false),
                    }
                }
            }
            // 打开日志文件夹：日志常开，这里只负责
            // 把文件取出来。`log_dir` 保证目录存在，不必像「保存」页那样先判存在再提示。
            RowId::OpenLogFolder => {
                self.end_capture();
                crate::output::quick::open_folder(&crate::longshot::debug::log_dir());
            }
            // 复制诊断信息：纯本地写入剪贴板并弹轻通知
            RowId::CopyInfo => {
                self.end_capture();
                self.start_feedback();
            }
            // 手动检查更新 / 下载安装（GitHub Releases 更新清单）
            RowId::CheckUpdate => {
                self.end_capture();
                self.start_update();
            }
            // 启动时自动检查更新开关（默认关闭）
            RowId::AutoCheckUpdate => {
                self.end_capture();
                self.config.auto_check_update = !self.config.auto_check_update;
                self.config_dirty = true;
            }
            // 关于页开源与许可外链（仅在用户主动点击后由系统浏览器打开）
            RowId::AboutRepo => {
                self.end_capture();
                crate::app::open::url(crate::app::open::REPO_URL);
            }
            RowId::AboutThirdParty => {
                self.end_capture();
                crate::app::open::url(crate::app::open::THIRD_PARTY_URL);
            }
            RowId::AboutIssue => {
                self.end_capture();
                crate::app::open::url(crate::app::open::NEW_ISSUE_URL);
            }
            // 工具栏元素显隐：纯视觉偏好，只影响绘制，不动快捷键与输出
            RowId::Toolbar(slot) => {
                self.end_capture();
                let on = !self.config.toolbar.visible(slot);
                self.config.toolbar.set_visible(slot, on);
                self.config_dirty = true;
            }
            // 组头：部分可见或全隐 → 全显；已全显 → 全隐
            RowId::ToolbarGroup(group) => {
                self.end_capture();
                let on = self.config.toolbar.group_state(group) != GroupState::All;
                self.config.toolbar.set_group_visible(group, on);
                self.config_dirty = true;
            }
            _ => self.end_capture(),
        }
    }

    /// 修改主题并即时刷新面板配色（含系统标题栏）。
    fn set_theme(&mut self, t: ThemeSetting) {
        if self.config.theme == t {
            return;
        }
        self.config.theme = t;
        self.config_dirty = true;
        let resolved = theme::resolve(t);
        self.palette = theme::palette(resolved);
        super::window::apply_dark_titlebar(self.hwnd, resolved == theme::Theme::Dark);
    }
}
