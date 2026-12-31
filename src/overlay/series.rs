// SPDX-License-Identifier: GPL-3.0-only
//! 同一冻结画面的多次取图。只有主动加入拼图的像素会额外留在内存。
use super::{Overlay, geometry::SelRect, quicksave::Destination};
use tiny_skia::Pixmap;

#[derive(Default)]
pub(super) struct Series {
    pub(super) pieces: Vec<(SelRect, Pixmap)>,
    pub(super) size_input: Option<String>,
    pub(super) masked: bool,
}

impl Overlay {
    pub(super) fn enable_private(&mut self) {
        if self.agent_pick.is_some() || self.locked_selection {
            return;
        }
        self.private = true;
        self.history.clear_staged_ocr();
        self.quick_ocr = None;
        self.show_notice_toast("本次不写历史，不使用云服务，贴图不随会话保存");
    }

    pub(super) fn start_size_input(&mut self) {
        if self.selection.is_none() || self.locked_selection || self.dragging() {
            return;
        }
        self.series.size_input = Some(String::new());
        self.show_notice_toast("输入宽 × 高，按 X 或 Tab 分隔，回车确定，Esc 取消");
    }

    pub(super) fn handle_size_input(&mut self, vk: u32) -> bool {
        let Some(mut value) = self.series.size_input.take() else {
            return false;
        };
        if vk == 0x1b || self.selection.is_none() {
            self.on_notice_toast_timer();
            return true;
        }
        let mut msg = None;
        match vk {
            0x30..=0x39 | 0x60..=0x69 if value.len() < 11 => value.push((b'0' + (vk & 15) as u8) as char),
            0x09 | 0x58 | 0x6a if !value.contains('×') => value.push('×'),
            8 => {
                value.pop();
            }
            13 => {
                let (vw, vh) = (self.original.width() as i32, self.original.height() as i32);
                if let Some((a, b)) = value.split_once('×')
                    && let (Ok(w), Ok(h)) = (a.parse::<i32>(), b.parse::<i32>())
                    && (1..=vw).contains(&w)
                    && (1..=vh).contains(&h)
                    && let Some(old) = self.selection
                {
                    let next = SelRect {
                        x: old.x.min(vw - w),
                        y: old.y.min(vh - h),
                        w,
                        h,
                    };
                    if let Some(mask) = self.irregular_mask.as_mut() {
                        mask.remap(old, next);
                    }
                    self.set_selection(Some(next));
                    self.on_notice_toast_timer();
                    return true;
                }
                msg = Some(format!("请输入有效尺寸，最大 {vw} × {vh}"));
            }
            _ => {}
        }
        let message = msg.unwrap_or_else(|| format!("尺寸  {value}  px    Tab 分隔    Enter 确定"));
        self.series.size_input = Some(value);
        self.show_notice_toast(&message);
        true
    }

    pub(super) fn collect_selection(&mut self, stack: bool) {
        if self.agent_pick.is_some() || self.locked_selection || self.dragging() || self.history_idx.is_some() {
            return;
        }
        let Some(sel) = self.selection else { return };
        let Some(pm) = self.baked_selection(sel) else { return };
        if !stack {
            self.publish_selection(sel, pm, Destination::Copy, true);
            return;
        }
        if layout(self.series.pieces.iter().map(|p| &p.1).chain([&pm])).is_none() {
            self.show_notice_toast("拼图过大，请先输出已有的片段");
            return;
        }
        self.series.pieces.push((sel, pm));
        self.next_selection();
    }

    pub(super) fn next_selection(&mut self) {
        let covers: Vec<_> = self
            .doc
            .objects()
            .iter()
            .filter(|o| super::history::is_cover(o))
            .cloned()
            .collect();
        if !covers.is_empty() {
            crate::render::bake_objects(&mut self.original, &covers, (0, 0));
            self.dimmed.data_mut().copy_from_slice(self.original.data());
            super::surface::dim_pixmap(&mut self.dimmed, super::surface::dim_k());
            self.series.masked = true;
        }
        let protected = std::mem::take(&mut self.protected_windows);
        self.reset_interaction();
        self.protected_windows = protected;
        self.change_frame();
        self.first_paint = false;
        self.prime_mode_pill_at_cursor();
        self.repaint(SelRect {
            x: 0,
            y: 0,
            w: self.display.width() as i32,
            h: self.display.height() as i32,
        });
        self.apply_cursor_now(self.hwnd);
        self.piece_notice("已复制，可继续框选");
    }

    fn piece_notice(&mut self, empty: &str) {
        let n = self.series.pieces.len();
        if n == 0 {
            self.show_notice_toast(empty);
        } else {
            self.show_notice_toast(&format!("已加入 {n} 段，Enter 复制拼图，Backspace 撤回上一段"));
        }
    }

    pub(super) fn undo_piece(&mut self) {
        self.series.pieces.pop();
        self.piece_notice("拼图片段已清空");
    }

    pub(super) fn output_anchor(&self) -> Option<SelRect> {
        self.selection.or_else(|| self.series.pieces.first().map(|p| p.0))
    }

    pub(super) fn combined_selection(&mut self) -> Option<Pixmap> {
        let last = match self.selection {
            Some(sel) => Some(self.baked_selection(sel)?),
            None => None,
        };
        if self.series.pieces.is_empty() {
            return last;
        }
        let items = self.series.pieces.iter().map(|p| &p.1).chain(last.iter());
        let Some((w, h)) = layout(items.clone()) else {
            self.show_notice_toast("合成尺寸超限，请减小当前选区");
            return None;
        };
        let mut result = Pixmap::new(w, h)?;
        let mut offset = 0;
        for item in items {
            for row in item.data().chunks_exact(item.width() as usize * 4) {
                result.data_mut()[offset..offset + row.len()].copy_from_slice(row);
                offset += w as usize * 4;
            }
        }
        Some(result)
    }

    pub(super) fn finish_series(&mut self) {
        if let Some(sel) = self.output_anchor()
            && let Some(pm) = self.combined_selection()
        {
            self.publish_selection(sel, pm, Destination::Copy, false);
        }
    }
}

fn layout<'a>(items: impl Iterator<Item = &'a Pixmap>) -> Option<(u32, u32)> {
    let (mut w, mut h) = (0, 0u32);
    for p in items {
        w = w.max(p.width());
        h = h.checked_add(p.height())?;
    }
    // 宽窄相差悬殊的片段也按成品像素预算，拒绝时保留已有选择。
    (w as u64 * h as u64 <= 32 * 1024 * 1024).then_some((w, h))
}
