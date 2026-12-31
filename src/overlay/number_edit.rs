// SPDX-License-Identifier: GPL-3.0-only
//! 序号徽标的内容二次编辑：双击分流——
//! **数字徽标**进编号编辑（复用文本输入状态机），**符号徽标**（✓ / ×）直接互相切换
//! （只有两种值，切换比开输入框少三步，且一次撤销可回退）。
//! 编号编辑框接受数字、`v` / `√`（对勾）、`x` / `×`（叉号），**不用输入法**就能在批注时随手改。

use crate::editor::{Badge, Kind, Object, Point};
use crate::overlay::geometry::expand_rect;
use crate::render;

use super::text_edit_state::TextEdit;

impl super::Overlay {
    /// 双击对象进入二次编辑（文本 /序号 /徽标）；不可编辑的对象返回 false。
    /// 符号徽标双击不走输入框，而是直接切换形态（见 `toggle_badge_mark`）。
    pub(super) fn begin_edit_object(&mut self, i: usize) -> bool {
        match self.doc.objects().get(i).map(|o| &o.kind) {
            Some(Kind::Text { .. }) => self.begin_edit_text(i),
            Some(Kind::Watermark { .. }) => {
                self.begin_edit_watermark();
                true
            }
            Some(Kind::Number {
                mark: Badge::Check | Badge::Cross,
                ..
            }) => self.toggle_badge_mark(i),
            Some(Kind::Number { .. }) => self.begin_edit_number(i),
            _ => false,
        }
    }

    /// 双击符号徽标 = 在 ✓ / × 之间切换：只有两种值，切换比开输入框快，
    /// 一次 `Ctrl+Z` 可回退。想把它改成编号：选中后点工具栏序号格子右下角的 ▾ 选「数字」。
    fn toggle_badge_mark(&mut self, i: usize) -> bool {
        let next = match self.doc.objects().get(i).map(|o| &o.kind) {
            Some(Kind::Number { mark, .. }) => mark.toggled(),
            _ => None,
        };
        let Some(next) = next else { return false };
        self.selected = Some(i);
        // 半径由内容宽度决定：对勾与叉号同宽，所以切换后几何不变，旧脏区就够
        let clip = self.selected_clip();
        self.doc.begin();
        if let Kind::Number { mark: slot, .. } = &mut self.doc.objects_mut()[i].kind {
            *slot = next;
        }
        self.doc.commit(true);
        if let Some(d) = clip {
            self.repaint(expand_rect(d, 10));
        }
        self.refresh_toolbar();
        self.repaint_toolbar_chrome();
        true
    }

    /// 双击徽标进入内容编辑：输入框直接摆在徽标圆心，原徽标隐藏（由输入框里的内容与光标代替）。
    pub(super) fn begin_edit_number(&mut self, i: usize) -> bool {
        let Some(obj) = self.doc.objects().get(i).cloned() else {
            return false;
        };
        let Kind::Number {
            center,
            font_size,
            mark,
            ..
        } = obj.kind
        else {
            return false;
        };
        if self.text_edit.is_some() {
            self.commit_text();
        }
        self.selected = Some(i);
        let mut spec = render::text::FontSpec::new(font_size);
        spec.bold = true;
        let label = mark.edit_text();
        let (tw, th) = render::text::measure(&label, &spec);
        let chars: Vec<char> = label.chars().collect();
        let pos = Point::new(center.x - tw * 0.5, center.y - th * 0.5 + font_size * 0.08);
        self.text_edit = Some(TextEdit {
            pos,
            obj_index: Some(i),
            caret: chars.len(),
            chars,
            comp: Vec::new(),
            pending_high: None,
            font_size,
            font_family: std::sync::Arc::from(render::text::DEFAULT_FAMILY),
            bold: true,
            italic: false,
            card_bg: false,
            outlined: false,
            number: true,
            watermark: false,
        });
        self.set_ime_enabled(true);
        self.repaint_text_edit();
        true
    }

    /// 提交徽标编辑：三路映射（数字 = 编号，`v` = 对勾，`x` = 叉号）；非法 / 未变化时不入撤销栈，
    /// 提交后重算徽标半径。
    pub(super) fn finish_number_edit(&mut self, edit: TextEdit) {
        let Some(i) = edit.obj_index else {
            self.repaint_whole_selection();
            return;
        };
        let new = Badge::parse_edit(&edit.chars);
        let changed = match (new, self.doc.objects().get(i)) {
            (
                Some(mark),
                Some(Object {
                    kind: Kind::Number { mark: old, .. },
                    ..
                }),
            ) => *old != mark,
            _ => false,
        };
        if changed && let Some(mark) = new {
            self.doc.begin();
            if let Kind::Number { mark: slot, .. } = &mut self.doc.objects_mut()[i].kind {
                *slot = mark;
            }
            render::text::remeasure(&mut self.doc.objects_mut()[i].kind);
            self.doc.commit(true);
        }
        self.repaint_whole_selection();
    }

    /// 快捷键 `Z` (+1) / `X` (-1) 增减当前选中序号或下一新建序号（PixPin 3.6.0.9）。
    pub(super) fn adjust_serial_number(&mut self, delta: i32) -> bool {
        if let Some(i) = self.selected
            && let Some(Object {
                kind:
                    Kind::Number {
                        mark: Badge::Num(n),
                        format,
                        ..
                    },
                ..
            }) = self.doc.objects().get(i)
        {
            let fmt = *format;
            let next = (*n as i32 + delta).clamp(1, 9999) as u32;
            if next != *n {
                let before = self.selected_clip();
                self.doc.begin();
                if let Kind::Number { mark: slot, .. } = &mut self.doc.objects_mut()[i].kind {
                    *slot = Badge::Num(next);
                }
                render::text::remeasure(&mut self.doc.objects_mut()[i].kind);
                self.doc.commit(true);
                if let Some(d) = super::geometry::union_rect(before, self.selected_clip()) {
                    self.repaint(expand_rect(d, 10));
                }
                self.repaint_toolbar_chrome();
                self.show_notice_toast(&format!("序号：{}", fmt.format(next)));
            }
            return true;
        }
        if self.mode.tool() == Some(crate::editor::Tool::Number) {
            let base = self
                .next_number_override
                .unwrap_or_else(|| crate::editor::next_number(self.doc.objects()));
            let next = (base as i32 + delta).clamp(1, 9999) as u32;
            self.next_number_override = Some(next);
            self.repaint_toolbar_chrome();
            self.show_notice_toast(&format!("下一序号：{}", self.serial_format.format(next)));
            return true;
        }
        false
    }

    /// 一键按创建顺序将文档中所有数字序号重排为 `1..=N`（单步可撤销），并把下一序号同步为 `N + 1`。
    pub(super) fn renumber_serials(&mut self) {
        let (count, changed) = renumber_document_numbers(&mut self.doc);
        self.next_number_override = Some(count + 1);
        if changed {
            if let Some(sel) = self.selection {
                self.repaint(expand_rect(sel, 12));
            }
            self.repaint_toolbar_chrome();
            self.show_notice_toast(&format!("已重排序号 1..{count}"));
        } else if count > 0 {
            self.repaint_toolbar_chrome();
            self.show_notice_toast(&format!("序号已是连续 1..{count}"));
        } else {
            self.repaint_toolbar_chrome();
            self.show_notice_toast("暂无可重排的数字序号");
        }
    }
}

/// 纯函数逻辑：按创建顺序重排 `doc` 内所有数字型 `Kind::Number`（保留对勾 / 叉号徽标不变），
/// 整次操作包裹在单步撤销内。返回 `(数字序号总数 N, 是否有任意序号发生变更)`。
pub(super) fn renumber_document_numbers(doc: &mut crate::editor::Document) -> (u32, bool) {
    let mut seq = 0u32;
    let mut needs_change = false;
    for obj in doc.objects() {
        if let Kind::Number {
            mark: Badge::Num(n), ..
        } = obj.kind
        {
            seq += 1;
            if n != seq {
                needs_change = true;
            }
        }
    }
    if !needs_change {
        return (seq, false);
    }
    doc.begin();
    let mut next = 0u32;
    for obj in doc.objects_mut() {
        if let Kind::Number {
            mark: Badge::Num(n), ..
        } = &mut obj.kind
        {
            next += 1;
            if *n != next {
                *n = next;
                render::text::remeasure(&mut obj.kind);
            }
        }
    }
    doc.commit(true);
    (next, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::{BadgeStyle, Document, SerialFormat, Style};

    fn make_badge(mark: Badge, x: f32) -> Object {
        let center = Point::new(x, 40.0);
        Object {
            kind: Kind::Number {
                center,
                mark,
                font_size: 20.0,
                radius: 14.0,
                style: BadgeStyle::FilledCircle,
                format: SerialFormat::Arabic,
                tip: center,
            },
            style: Style::new([217, 119, 87, 255], 2.0),
        }
    }

    #[test]
    fn renumber_serials_updates_in_single_undo_and_preserves_symbols() {
        let mut doc = Document::new();
        doc.push(make_badge(Badge::Num(5), 10.0));
        doc.push(make_badge(Badge::Check, 30.0));
        doc.push(make_badge(Badge::Num(2), 50.0));
        doc.push(make_badge(Badge::Num(12), 70.0));
        doc.push(make_badge(Badge::Cross, 90.0));

        let (count, changed) = renumber_document_numbers(&mut doc);
        assert_eq!((count, changed), (3, true));
        let marks: Vec<Badge> = doc
            .objects()
            .iter()
            .filter_map(|o| match o.kind {
                Kind::Number { mark, .. } => Some(mark),
                _ => None,
            })
            .collect();
        assert_eq!(
            marks,
            vec![Badge::Num(1), Badge::Check, Badge::Num(2), Badge::Num(3), Badge::Cross]
        );
        assert_eq!(crate::editor::next_number(doc.objects()), 4);

        // 已经连续时再次重排不产生冗余撤销步
        let (count2, changed2) = renumber_document_numbers(&mut doc);
        assert_eq!((count2, changed2), (3, false));

        // 单步撤销恢复到重排前的原始序号
        assert!(doc.undo());
        let restored: Vec<Badge> = doc
            .objects()
            .iter()
            .filter_map(|o| match o.kind {
                Kind::Number { mark, .. } => Some(mark),
                _ => None,
            })
            .collect();
        assert_eq!(
            restored,
            vec![Badge::Num(5), Badge::Check, Badge::Num(2), Badge::Num(12), Badge::Cross]
        );
    }
}
