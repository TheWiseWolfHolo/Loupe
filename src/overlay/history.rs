// SPDX-License-Identifier: GPL-3.0-only
//! 截图内容历史回溯（`,` / `.`）：
//! 在覆盖层中翻阅历史底图，并适配当前画布尺寸。

use tiny_skia::{Color, Pixmap};

use super::geometry::SelRect;
use super::{Overlay, surface};
use crate::editor::{Kind, Object};

pub(super) struct LiveFrame {
    pub(super) pixels: Pixmap,
    cursor: Option<super::cursor_capture::CapturedCursor>,
    protected: Vec<crate::capture::protected::ProtectedWindow>,
}

pub(crate) fn is_cover(object: &Object) -> bool {
    matches!(object.kind, Kind::Blur { .. } | Kind::BlurBrush { .. })
}

/// 写入截图历史前，把马赛克、模糊、纯色遮盖和智能擦除烘进整屏底图。
/// 历史保留整屏是为了回溯后重新框选，被用户遮住的像素不随整屏落盘；其余标注不烘入。
pub(super) fn redact_frame(mut shot: Pixmap, objects: &[Object]) -> Pixmap {
    let covers: Vec<Object> = objects.iter().filter(|object| is_cover(object)).cloned().collect();
    if !covers.is_empty() {
        crate::render::bake_objects(&mut shot, &covers, (0, 0));
    }
    shot
}

/// 将任意尺寸的历史截图适配到当前画布尺寸（尺寸一致时零拷贝覆盖，不一致时居中贴入暖暗底）。
pub(super) fn apply_frame_to_canvas(src: &Pixmap, original: &mut Pixmap, dimmed: &mut Pixmap) {
    if src.width() == original.width() && src.height() == original.height() {
        original.data_mut().copy_from_slice(src.data());
    } else {
        original.fill(Color::from_rgba8(20, 20, 19, 255));
        let ox = ((original.width() as i32 - src.width() as i32) / 2).max(0);
        let oy = ((original.height() as i32 - src.height() as i32) / 2).max(0);
        surface::stamp(original, src, ox, oy);
    }
    dimmed.data_mut().copy_from_slice(original.data());
    surface::dim_pixmap(dimmed, surface::dim_k());
}

impl Overlay {
    pub(super) fn change_frame(&mut self) {
        self.frame_id = self.frame_id.wrapping_add(1);
        self.history.clear_staged_ocr();
        self.quick_ocr = None;
        self.auto_mosaic = None;
        self.smart_mask = None;
        self.smart_mask_cache = None;
        self.ocr = None;
        self.snap = super::snap::Snap::default();
        self.uia = super::uia::Uia::default();
        if self.history_idx.is_none() && self.control_snap && !self.locked_selection {
            self.spawn_uia_worker();
        }
        self.active_protected_hint = None;
        self.active_protected_rect = None;
    }

    /// 切换截图历史底图：`back = true`（`,`）向更旧回溯，`back = false`（`.`）向前回到最新/当前截图。
    pub(super) fn step_shot_history(&mut self, back: bool) {
        if self.locked_selection || self.private || self.dragging() || self.quick.pending.is_some() {
            return;
        }
        if back {
            let next_idx = match self.history_idx {
                None => 0,
                Some(i) => i + 1,
            };
            let Some((shot, total)) = self.load_history_shot(next_idx) else {
                return;
            };
            if self.history_live.is_none() {
                self.history_live = Some(LiveFrame {
                    pixels: self.original.clone(),
                    cursor: self.captured_cursor.take(),
                    protected: std::mem::take(&mut self.protected_windows),
                });
            }
            self.history_idx = Some(next_idx);
            self.change_frame();
            apply_frame_to_canvas(&shot, &mut self.original, &mut self.dimmed);
            self.first_paint = false;
            let (w, h) = (self.display.width() as i32, self.display.height() as i32);
            self.repaint(SelRect { x: 0, y: 0, w, h });
            self.show_notice_toast(&format!("历史截图 {}/{total}（, / . 切换）", next_idx + 1));
        } else {
            let Some(cur) = self.history_idx else {
                return;
            };
            if cur == 0 {
                if let Some(live) = self.history_live.take() {
                    apply_frame_to_canvas(&live.pixels, &mut self.original, &mut self.dimmed);
                    self.captured_cursor = live.cursor;
                    self.protected_windows = live.protected;
                }
                self.history_idx = None;
                self.change_frame();
                self.first_paint = false;
                let (w, h) = (self.display.width() as i32, self.display.height() as i32);
                self.repaint(SelRect { x: 0, y: 0, w, h });
                self.show_notice_toast("已回到当前截图");
            } else {
                let prev_idx = cur - 1;
                if let Some((shot, total)) = self.load_history_shot(prev_idx) {
                    self.history_idx = Some(prev_idx);
                    self.change_frame();
                    apply_frame_to_canvas(&shot, &mut self.original, &mut self.dimmed);
                    self.first_paint = false;
                    let (w, h) = (self.display.width() as i32, self.display.height() as i32);
                    self.repaint(SelRect { x: 0, y: 0, w, h });
                    self.show_notice_toast(&format!("历史截图 {}/{total}（, / . 切换）", prev_idx + 1));
                }
            }
        }
    }

    fn load_history_shot(&mut self, index: usize) -> Option<(Pixmap, usize)> {
        match self.history.load(index) {
            Ok(Some(shot)) => Some(shot),
            Ok(None) => {
                self.show_notice_toast("已到最早的历史截图");
                None
            }
            Err(error) => {
                self.show_notice_toast(&error);
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::{BlurMode, Point, Style};

    #[test]
    fn redact_frame_bakes_covers_only_and_keeps_other_pixels() {
        let mut shot = Pixmap::new(60, 40).unwrap();
        shot.fill(Color::from_rgba8(200, 60, 20, 255));
        let cover = Object {
            kind: Kind::Blur {
                a: Point::new(10.0, 10.0),
                b: Point::new(30.0, 20.0),
                radius: 8.0,
                corner: 0.0,
                mode: BlurMode::Solid,
            },
            style: Style::new([0, 0, 0, 255], 2.0),
        };
        let plain = Object {
            kind: Kind::Rect {
                a: Point::new(40.0, 25.0),
                b: Point::new(55.0, 35.0),
                radius: 0.0,
                filled: true,
            },
            style: Style::new([255, 255, 255, 255], 2.0),
        };
        let pixel = |pm: &Pixmap, x: usize, y: usize| {
            let off = (y * 60 + x) * 4;
            [pm.data()[off], pm.data()[off + 1], pm.data()[off + 2]]
        };

        let out = redact_frame(shot.clone(), &[cover, plain.clone()]);
        assert_eq!(pixel(&out, 20, 15), [0, 0, 0], "遮盖范围内不得留下原像素");
        assert_eq!(pixel(&out, 2, 2), [200, 60, 20], "遮盖范围外保持原样");
        assert_eq!(pixel(&out, 47, 30), [200, 60, 20], "普通标注不烘进历史底图");

        let untouched = redact_frame(shot.clone(), &[plain]);
        assert_eq!(untouched.data(), shot.data(), "没有遮盖对象时底图逐字节不变");
    }

    #[test]
    fn apply_frame_adapts_same_and_mismatched_dimensions() {
        let mut orig = Pixmap::new(20, 20).unwrap();
        let mut dim = Pixmap::new(20, 20).unwrap();

        let mut same = Pixmap::new(20, 20).unwrap();
        same.fill(Color::from_rgba8(120, 80, 40, 255));
        apply_frame_to_canvas(&same, &mut orig, &mut dim);
        assert_eq!(&orig.data()[0..4], &[120, 80, 40, 255]);
        assert!(dim.data()[0] < 120, "dimmed 应已压暗");

        let mut smaller = Pixmap::new(10, 10).unwrap();
        smaller.fill(Color::from_rgba8(200, 100, 50, 255));
        apply_frame_to_canvas(&smaller, &mut orig, &mut dim);
        // 中心像素应为 smaller 的颜色，左上角应为衬底暗色
        let center_off = (10 * 20 + 10) * 4;
        assert_eq!(&orig.data()[center_off..center_off + 4], &[200, 100, 50, 255]);
        assert_eq!(&orig.data()[0..4], &[20, 20, 19, 255]);
    }
}
