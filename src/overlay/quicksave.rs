// SPDX-License-Identifier: GPL-3.0-only
//! 截图交付。文件和剪贴板均完成后提交历史，失败就恢复同一个编辑会话。
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};
use tiny_skia::Pixmap;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    PostMessageW, SW_HIDE, SW_SHOW, SetForegroundWindow, ShowWindow, WM_APP,
};

use super::Overlay;
use super::geometry::SelRect;
use crate::output::{self, clipboard::CopyTicket};
use crate::settings::hotkey::{MOD_ALT_BIT, MOD_CTRL_BIT, MOD_SHIFT_BIT, MOD_WIN_BIT};

pub(super) const WM_QUICK_SAVED: u32 = WM_APP + 0x30;

pub(crate) struct Completion {
    tx: std::sync::mpsc::Sender<Result<Option<PathBuf>, String>>,
    hwnd: usize,
}

impl Completion {
    pub(crate) fn finish(self, result: Result<Option<PathBuf>, String>) {
        if self.tx.send(result).is_ok() {
            unsafe {
                let _ = PostMessageW(Some(HWND(self.hwnd as *mut _)), WM_QUICK_SAVED, WPARAM(0), LPARAM(0));
            }
        }
    }
}

pub(super) enum Destination {
    Copy,
    Quick,
    Save(PathBuf),
}

pub(super) struct QuickSave {
    pub(super) save_key: u32,
    pub(super) save_modifiers: u32,
    pub(super) key: u32,
    pub(super) modifiers: u32,
    pub(super) config: crate::settings::QuickSaveConfig,
    pub(super) pending: Option<Receiver<Result<Option<PathBuf>, String>>>,
    pub(super) keep_open: bool,
    pub(super) repeat: Option<super::repeat::Last>,
}

/// 组合键是否匹配：键相同、且**当前按住的修饰键集合与配置完全一致**
/// （纯函数，便于单测）。`Ctrl+S` 不会误命中 `Alt+S`，`Shift+S` 也不会误命中裸 `S`。
pub(super) fn combo_match(key: u32, mods: u32, vk: u32, ctrl: bool, shift: bool, alt: bool, win: bool) -> bool {
    if key == crate::settings::UNBOUND || vk != key {
        return false;
    }
    let want_ctrl = mods & MOD_CTRL_BIT != 0;
    let want_shift = mods & MOD_SHIFT_BIT != 0;
    let want_alt = mods & MOD_ALT_BIT != 0;
    let want_win = mods & MOD_WIN_BIT != 0;
    want_ctrl == ctrl && want_shift == shift && want_alt == alt && want_win == win
}

impl Overlay {
    pub(super) fn begin_output(&mut self, keep: bool, action: Option<super::repeat::Action>) -> Completion {
        self.auto_mosaic = None;
        self.quick_ocr = None;
        let (tx, rx) = channel();
        self.quick.pending = Some(rx);
        self.quick.keep_open = keep;
        self.quick.repeat = self.snapshot_output(action);
        if !keep {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
        Completion {
            tx,
            hwnd: self.hwnd.0 as usize,
        }
    }
    pub(super) fn on_quick_save(&mut self) {
        if self.agent_pick.is_some() || !self.can_export_outputs() || self.quick.pending.is_some() {
            return;
        }
        if let Some(sel) = self.output_anchor()
            && let Some(pm) = self.combined_selection()
        {
            self.publish_selection(sel, pm, Destination::Quick, false);
        }
    }

    pub(in crate::overlay) fn publish_selection(&mut self, sel: SelRect, pm: Pixmap, target: Destination, keep: bool) {
        if self.quick.pending.is_some() {
            return;
        }
        let cfg = self.quick.config.clone();
        let copy = matches!(target, Destination::Copy) || cfg.also_copy;
        let ticket = copy.then(|| CopyTicket::begin(self.private));
        let quality = output::default_jpeg_quality();
        let (x, y) = super::annotate::to_screen(sel, self.capture.origin_x, self.capture.origin_y);
        let pad = if self.beautify.enabled {
            self.beautify.padding as i32
        } else {
            0
        };
        let logical =
            copy && (keep || self.series.pieces.is_empty()) && output::clipboard::copy_logical_scale_enabled();
        let scale = output::clipboard::scale_for_rect(x, y, sel.w as u32, sel.h as u32, logical);
        let origin = (keep || self.series.pieces.is_empty()).then_some((x - pad, y - pad));
        let notify = matches!(target, Destination::Quick) && cfg.notify;
        let context = matches!(target, Destination::Quick).then(|| self.export_context(pm.width(), pm.height()));
        let ready = self.begin_output(
            keep,
            match target {
                Destination::Copy => Some(super::repeat::Action::Copy),
                Destination::Quick => Some(super::repeat::Action::Quick),
                Destination::Save(_) => None,
            },
        );
        std::thread::spawn(move || {
            let started = crate::perf::enabled().then(std::time::Instant::now);
            let result = (|| {
                let (saved, png) = match target {
                    Destination::Quick => {
                        let (path, bytes) = output::quick::save_encoded(
                            &pm,
                            &cfg,
                            &output::quick::TimeParts::now(),
                            context.as_ref(),
                            quality,
                        )?;
                        (Some(path), bytes)
                    }
                    Destination::Save(path) => {
                        let png = if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("png")) {
                            let bytes = output::encode_png(&pm)?;
                            output::write_atomic(&path, &bytes)?;
                            Some(bytes)
                        } else {
                            output::save_file_with_quality(&pm, &path, quality)?;
                            None
                        };
                        (Some(path), png)
                    }
                    Destination::Copy => (None, None),
                };
                if let Some(ticket) = ticket {
                    let scaled = output::clipboard::maybe_downsample_logical_scale(&pm, scale, logical);
                    let copied = match (&scaled, png.as_deref()) {
                        (std::borrow::Cow::Borrowed(_), Some(bytes)) => ticket.image_with_png(&scaled, bytes, origin),
                        _ => ticket.image(&scaled, origin),
                    };
                    copied.map_err(|e| match &saved {
                        Some(path) => format!("已保存到 {}，复制失败。{e}", path.display()),
                        None => format!("复制失败。{e}"),
                    })?;
                }
                Ok(if notify { saved } else { None })
            })();
            if let Some(started) = started {
                eprintln!("[loupe] 后台输出 {:?}，成功 {}", started.elapsed(), result.is_ok());
            }
            ready.finish(result);
        });
    }

    pub(super) fn on_quick_saved(&mut self) {
        let Some(rx) = self.quick.pending.as_ref() else { return };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(_) => Err("输出任务中断".to_string()),
        };
        self.quick.pending = None;
        let keep = std::mem::take(&mut self.quick.keep_open);
        match result {
            Ok(path) => {
                self.remember_output();
                if let Some(path) = path
                    && let Err(e) =
                        crate::app::delivery::post(self.main_hwnd, crate::app::delivery::Delivery::Saved(path))
                {
                    eprintln!("[loupe] {e}");
                }
                if keep {
                    self.next_selection();
                } else {
                    self.cancelled = false;
                    self.stage_history_commit();
                    self.close();
                }
            }
            Err(e) => {
                if !keep {
                    unsafe {
                        let _ = ShowWindow(self.hwnd, SW_SHOW);
                        let _ = SetForegroundWindow(self.hwnd);
                    }
                }
                self.show_notice_toast(&e);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 默认键位：Ctrl+S 只命中保存，Ctrl+Shift+S 只命中快速保存，裸 S / Alt+S 两者都不命中。
    #[test]
    fn combo_match_requires_exact_modifiers() {
        let cfg = crate::settings::Config::default();
        let (save_k, save_m) = (cfg.hotkey.save_key, cfg.hotkey.save_modifiers);
        let (quick_k, quick_m) = (cfg.hotkey.quick_save_key, cfg.hotkey.quick_save_modifiers);

        // 保存：Ctrl+S
        assert!(combo_match(save_k, save_m, 0x53, true, false, false, false));
        // 快速保存：Ctrl+Shift+S
        assert!(combo_match(quick_k, quick_m, 0x53, true, true, false, false));

        // 交叉不命中
        assert!(!combo_match(save_k, save_m, 0x53, true, true, false, false));
        assert!(!combo_match(quick_k, quick_m, 0x53, true, false, false, false));
        assert!(!combo_match(quick_k, quick_m, 0x53, false, false, true, false));
        // 裸 S 不命中任何保存组合
        assert!(!combo_match(save_k, save_m, 0x53, false, false, false, false));
        assert!(!combo_match(quick_k, quick_m, 0x53, false, false, false, false));
        // 多按一个修饰键也不命中（Ctrl+Alt+S 不等于 Ctrl+S）
        assert!(!combo_match(save_k, save_m, 0x53, true, false, true, false));
        // 别的键不命中
        assert!(!combo_match(save_k, save_m, 0x43, true, false, false, false));
        // 未绑定的键不命中
        assert!(!combo_match(
            crate::settings::UNBOUND,
            0,
            crate::settings::UNBOUND,
            false,
            false,
            false,
            false
        ));
    }

    /// 无修饰键的绑定只在完全没按修饰键时命中（避免 `Shift+Q` 抢走裸 `Q`）。
    #[test]
    fn plain_binding_needs_no_modifiers() {
        assert!(combo_match(0x51, 0, 0x51, false, false, false, false));
        assert!(!combo_match(0x51, 0, 0x51, false, true, false, false));
        assert!(!combo_match(0x51, 0, 0x51, true, false, false, false));
    }

    /// 四个修饰位单独生效（Ctrl / Shift / Alt / Win 都能表达）。
    #[test]
    fn every_modifier_bit_is_honored() {
        for (bit, ctrl, shift, alt, win) in [
            (MOD_CTRL_BIT, true, false, false, false),
            (MOD_SHIFT_BIT, false, true, false, false),
            (MOD_ALT_BIT, false, false, true, false),
            (MOD_WIN_BIT, false, false, false, true),
        ] {
            assert!(combo_match(0x51, bit, 0x51, ctrl, shift, alt, win), "{bit:#x} 应命中");
            assert!(
                !combo_match(0x51, bit, 0x51, false, false, false, false),
                "{bit:#x} 不应裸命中"
            );
        }
    }
}
