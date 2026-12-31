// SPDX-License-Identifier: GPL-3.0-only
//! 多行提示词自绘编辑器：软折行、显式换行、上下视觉行导航、鼠标点选/拖选/滚轮、IME 光标锚定与裁剪绘制。
//! 状态主体复用 `textbox::Editing`，这里提供多行排版、交互与绘制能力。

use tiny_skia::{Pixmap, PixmapPaint, Rect, Stroke, Transform};

use crate::editor::Point;
use crate::overlay::geometry::{SelRect, in_rect};
use crate::overlay::shape::{paint_of, rounded_path, rounded_rect};
use crate::render::text::{self as dwrite, FontSpec};

use super::Panel;
use super::controls::{Item, Row, RowId, RowKind};
use super::textbox::Editing;

/// 卡片内边距（基准 1x）。
pub(super) const INNER_PAD: f32 = 12.0;
/// 卡片行高（基准 1x，13px 字体配 20px 舒展行距）。
pub(super) const LINE_H: f32 = 20.0;
/// 卡片圆角（基准 1x）。
const CARD_RADIUS: f32 = 10.0;
/// 右侧预留给滚动条的细槽宽（基准 1x），避免滚动条出现时文字重排抖动。
const SCROLL_GUTTER: f32 = 8.0;

/// 折行后的单条视觉行：对应 `chars[start..end]`（不含行尾 `\n`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct VisualLine {
    pub start: usize,
    pub end: usize,
    /// `true` 表示因超宽软折行（下一视觉行从 `end` 紧接开始）；`false` 表示段尾或显式 `\n`。
    pub soft_wrap: bool,
}

/// 提示词正文使用的 UI 字体规格。
pub(super) fn font(s: f32) -> FontSpec {
    FontSpec::ui(13.0 * s)
}

/// 测量片段宽度：空串返回 `0.0`，尾随空白用哨兵字符补测以保证光标位置准确。
pub(super) fn measure_text(s: &str, spec: &FontSpec) -> f32 {
    if s.is_empty() {
        return 0.0;
    }
    if s.ends_with(' ') || s.ends_with('\t') {
        let mut buf = String::with_capacity(s.len() + 1);
        buf.push_str(s);
        buf.push('|');
        let w_all = dwrite::measure(&buf, spec).0;
        let w_bar = dwrite::measure("|", spec).0;
        (w_all - w_bar).max(0.0)
    } else {
        dwrite::measure(s, spec).0
    }
}

/// 编辑器卡片内部可用于文字排版的宽度与视口高度。
pub(super) fn inner_metrics(rect: SelRect, s: f32) -> (f32, f32, f32, f32) {
    let pad = (INNER_PAD * s).round();
    let line_h = LINE_H * s;
    let text_w = (rect.w as f32 - pad * 2.0 - SCROLL_GUTTER * s).max(24.0 * s);
    let view_h = (rect.h as f32 - pad * 2.0).max(line_h);
    (pad, line_h, text_w, view_h)
}

/// 字符是否属于连续 ASCII 词元（用于英文单词不在词中折断）。
fn is_ascii_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '{' | '}' | '-')
}

/// 按显式 `\n` 分段，并在每段内按 `max_w` 自动软折行（ASCII 词尽量在空白或标点处回退折行）。
pub(super) fn wrap_lines(chars: &[char], max_w: f32, measure: &dyn Fn(&str) -> f32) -> Vec<VisualLine> {
    let mut out = Vec::new();
    let n = chars.len();
    let mut para_start = 0usize;

    loop {
        let mut para_end = para_start;
        while para_end < n && chars[para_end] != '\n' {
            para_end += 1;
        }
        if para_start == para_end {
            out.push(VisualLine {
                start: para_start,
                end: para_end,
                soft_wrap: false,
            });
        } else {
            let mut pos = para_start;
            while pos < para_end {
                let whole: String = chars[pos..para_end].iter().collect();
                if measure(&whole) <= max_w {
                    out.push(VisualLine {
                        start: pos,
                        end: para_end,
                        soft_wrap: false,
                    });
                    break;
                }
                // 二分查找当前行能放下的最大字符数（至少放 1 个字符避免死循环）
                let mut lo = pos + 1;
                let mut hi = para_end;
                while lo < hi {
                    let mid = lo + (hi - lo).div_ceil(2);
                    let slice: String = chars[pos..mid].iter().collect();
                    if measure(&slice) <= max_w {
                        lo = mid;
                    } else {
                        hi = mid - 1;
                    }
                }
                let mut cut = lo;
                // 若正好切断在 ASCII 单词中间，尽量回退到最近的可断点
                if cut < para_end
                    && is_ascii_word(chars[cut - 1])
                    && is_ascii_word(chars[cut])
                    && let Some(back) = (pos + 1..cut).rev().find(|&k| !is_ascii_word(chars[k - 1]))
                {
                    cut = back;
                }
                out.push(VisualLine {
                    start: pos,
                    end: cut,
                    soft_wrap: true,
                });
                pos = cut;
            }
        }

        if para_end < n && chars[para_end] == '\n' {
            para_start = para_end + 1;
        } else {
            break;
        }
    }

    if out.is_empty() {
        out.push(VisualLine {
            start: 0,
            end: 0,
            soft_wrap: false,
        });
    }
    out
}

/// 将字符偏移量映射到 `(视觉行下标, 行内相对字符下标)`；软折行边界由 `at_line_end` 区分。
pub(super) fn caret_visual_pos(lines: &[VisualLine], caret: usize, at_line_end: bool) -> (usize, usize) {
    for (idx, vl) in lines.iter().enumerate() {
        if vl.soft_wrap {
            if caret >= vl.start && caret < vl.end {
                return (idx, caret - vl.start);
            }
            if at_line_end && caret == vl.end {
                return (idx, vl.end - vl.start);
            }
        } else if caret >= vl.start && caret <= vl.end {
            return (idx, caret - vl.start);
        }
    }
    let last = lines.len().saturating_sub(1);
    let vl = lines[last];
    (last, vl.end.saturating_sub(vl.start))
}

/// 计算指定视觉行里与横向坐标 `target_x` 最接近的字符偏移量及行尾亲和标志。
pub(super) fn offset_in_line(
    chars: &[char],
    vl: VisualLine,
    target_x: f32,
    measure: &dyn Fn(&str) -> f32,
) -> (usize, bool) {
    if target_x <= 0.0 || vl.start == vl.end {
        return (vl.start, false);
    }
    let mut best = vl.start;
    let mut best_d = target_x.abs();
    let mut run = String::new();
    for (offset, &ch) in chars[vl.start..vl.end].iter().enumerate() {
        run.push(ch);
        let w = measure(&run);
        let d = (w - target_x).abs();
        if d <= best_d {
            best_d = d;
            best = vl.start + offset + 1;
        } else if w > target_x {
            break;
        }
    }
    let at_end = vl.soft_wrap && best == vl.end;
    (best, at_end)
}

/// 卡片内点 `(rel_x, rel_y)`（已含滚动偏移）对应的字符偏移量及行尾亲和标志。
pub(super) fn hit_test_point(
    chars: &[char],
    lines: &[VisualLine],
    rel_x: f32,
    rel_y: f32,
    line_h: f32,
    measure: &dyn Fn(&str) -> f32,
) -> (usize, bool) {
    let idx = if rel_y <= 0.0 {
        0
    } else {
        ((rel_y / line_h).floor() as usize).min(lines.len().saturating_sub(1))
    };
    offset_in_line(chars, lines[idx], rel_x, measure)
}

/// 沿视觉行上下移动光标（保持 `preferred_x`）。
pub(super) fn move_vertical_in(
    e: &mut Editing,
    lines: &[VisualLine],
    dir: i32,
    extend: bool,
    measure: &dyn Fn(&str) -> f32,
) {
    let (line_idx, col) = caret_visual_pos(lines, e.caret(), e.caret_at_line_end());
    let vl = lines[line_idx];
    let prefix: String = e.chars()[vl.start..vl.start + col].iter().collect();
    let cur_x = measure(&prefix);
    let target_x = e.preferred_x().unwrap_or(cur_x);

    e.before_move(extend);
    if dir < 0 {
        if line_idx == 0 {
            e.set_caret_with_affinity(0, false);
        } else {
            let (at, at_end) = offset_in_line(e.chars(), lines[line_idx - 1], target_x, measure);
            e.set_caret_with_affinity(at, at_end);
        }
    } else if line_idx + 1 >= lines.len() {
        e.set_caret_with_affinity(e.chars().len(), false);
    } else {
        let (at, at_end) = offset_in_line(e.chars(), lines[line_idx + 1], target_x, measure);
        e.set_caret_with_affinity(at, at_end);
    }
    e.set_preferred_x(Some(target_x));
}

/// 视觉行首 / 行尾跳转（供 Home / End 键调用）。
pub(super) fn move_line_edge_in(e: &mut Editing, lines: &[VisualLine], to_end: bool, extend: bool) {
    let (line_idx, _) = caret_visual_pos(lines, e.caret(), e.caret_at_line_end());
    let vl = lines[line_idx];
    e.before_move(extend);
    if to_end {
        e.set_caret_with_affinity(vl.end, vl.soft_wrap);
    } else {
        e.set_caret_with_affinity(vl.start, false);
    }
    e.set_preferred_x(None);
}

/// 当前布局中的多行提示词编辑行。
pub(super) fn editor_row(panel: &Panel) -> Option<Row> {
    panel.layout().items.into_iter().find_map(|it| match it {
        Item::Row(r) if r.kind == RowKind::MultiLineText => Some(r),
        _ => None,
    })
}

/// 面板侧辅助：确保当前编辑光标落在可见视口内。
pub(super) fn ensure_caret_visible(panel: &mut Panel) {
    let Some(row) = editor_row(panel) else {
        return;
    };
    let Some(e) = panel.editing.as_ref().filter(|e| e.field() == row.id) else {
        return;
    };
    let s = panel.scale;
    let spec = font(s);
    let (_, line_h, text_w, view_h) = inner_metrics(row.control, s);
    let measure = |t: &str| measure_text(t, &spec);
    let lines = wrap_lines(e.chars(), text_w, &measure);
    let (line_idx, _) = caret_visual_pos(&lines, e.caret(), e.caret_at_line_end());
    let total_h = lines.len() as f32 * line_h;
    let max_scroll = (total_h - view_h).max(0.0);
    let caret_top = line_idx as f32 * line_h;
    let caret_bottom = caret_top + line_h;
    let mut scroll = panel.prompt_scroll.clamp(0.0, max_scroll);
    if caret_top < scroll {
        scroll = caret_top;
    } else if caret_bottom > scroll + view_h {
        scroll = caret_bottom - view_h;
    }
    panel.prompt_scroll = scroll.clamp(0.0, max_scroll);
}

/// 面板侧：上下方向键移动视觉行。
pub(super) fn move_vertical(panel: &mut Panel, dir: i32, extend: bool) {
    let Some(row) = editor_row(panel) else {
        return;
    };
    let s = panel.scale;
    let spec = font(s);
    let (_, _, text_w, _) = inner_metrics(row.control, s);
    let measure = |t: &str| measure_text(t, &spec);
    if let Some(e) = panel.editing.as_mut().filter(|e| e.field() == row.id) {
        let lines = wrap_lines(e.chars(), text_w, &measure);
        move_vertical_in(e, &lines, dir, extend, &measure);
    }
    ensure_caret_visible(panel);
}

/// 面板侧：Home / End 跳到当前视觉行首或行尾。
pub(super) fn move_line_edge(panel: &mut Panel, to_end: bool, extend: bool) {
    let Some(row) = editor_row(panel) else {
        return;
    };
    let s = panel.scale;
    let spec = font(s);
    let (_, _, text_w, _) = inner_metrics(row.control, s);
    let measure = |t: &str| measure_text(t, &spec);
    if let Some(e) = panel.editing.as_mut().filter(|e| e.field() == row.id) {
        let lines = wrap_lines(e.chars(), text_w, &measure);
        move_line_edge_in(e, &lines, to_end, extend);
    }
    ensure_caret_visible(panel);
}

/// 面板侧：点击多行编辑器（必要时进入编辑态并定位光标）。
pub(super) fn click(panel: &mut Panel, row: &Row, x: i32, y: i32) {
    let s = panel.scale;
    let spec = font(s);
    let (pad, line_h, text_w, view_h) = inner_metrics(row.control, s);
    let measure = |t: &str| measure_text(t, &spec);
    if panel.editing.as_ref().is_none_or(|e| e.field() != row.id) {
        super::textbox::begin_field(panel, row.id);
    }
    let rel_x = x as f32 - (row.control.x as f32 + pad);
    let rel_y = y as f32 - (row.control.y as f32 + pad);
    if let Some(e) = panel.editing.as_mut() {
        let lines = wrap_lines(e.chars(), text_w, &measure);
        let max_scroll = (lines.len() as f32 * line_h - view_h).max(0.0);
        let scroll = panel.prompt_scroll.clamp(0.0, max_scroll);
        panel.prompt_scroll = scroll;
        let (at, at_end) = hit_test_point(e.chars(), &lines, rel_x, rel_y + scroll, line_h, &measure);
        e.press_multiline(at, at_end);
    }
    ensure_caret_visible(panel);
    super::textbox::sync_ime_pos(panel);
}

/// 面板侧：在多行编辑器内拖拽选区。
pub(super) fn drag(panel: &mut Panel, row: &Row, x: i32, y: i32) -> bool {
    let s = panel.scale;
    let spec = font(s);
    let (pad, line_h, text_w, view_h) = inner_metrics(row.control, s);
    let measure = |t: &str| measure_text(t, &spec);
    let rel_x = x as f32 - (row.control.x as f32 + pad);
    let rel_y = y as f32 - (row.control.y as f32 + pad);
    let mut moved = false;
    if let Some(e) = panel.editing.as_mut() {
        let lines = wrap_lines(e.chars(), text_w, &measure);
        let max_scroll = (lines.len() as f32 * line_h - view_h).max(0.0);
        let mut scroll = panel.prompt_scroll.clamp(0.0, max_scroll);
        if rel_y < 0.0 {
            scroll = (scroll - line_h * 0.5).max(0.0);
        } else if rel_y > view_h {
            scroll = (scroll + line_h * 0.5).min(max_scroll);
        }
        panel.prompt_scroll = scroll;
        let (at, at_end) = hit_test_point(e.chars(), &lines, rel_x, rel_y + scroll, line_h, &measure);
        moved = at != e.caret() || at_end != e.caret_at_line_end();
        e.set_caret_with_affinity(at, at_end);
        e.set_preferred_x(None);
    }
    if moved {
        ensure_caret_visible(panel);
    }
    moved
}

/// 面板侧：鼠标滚轮在多行编辑器上滚动（正 `delta` 向上滚，负 `delta` 向下滚）。
pub(super) fn on_wheel(panel: &mut Panel, x: i32, y: i32, delta_notches: f32) -> bool {
    let Some(row) = editor_row(panel) else {
        return false;
    };
    if !in_rect(row.control, x, y) {
        return false;
    }
    let s = panel.scale;
    let spec = font(s);
    let (_, line_h, text_w, view_h) = inner_metrics(row.control, s);
    let measure = |t: &str| measure_text(t, &spec);
    let chars: Vec<char> = match panel.editing.as_ref().filter(|e| e.field() == row.id) {
        Some(e) => e.chars().to_vec(),
        None => panel
            .prompt_slot
            .effective_text(&panel.config.translate)
            .chars()
            .collect(),
    };
    let lines = wrap_lines(&chars, text_w, &measure);
    let max_scroll = (lines.len() as f32 * line_h - view_h).max(0.0);
    if max_scroll <= 0.0 {
        panel.prompt_scroll = 0.0;
        return true;
    }
    let next = (panel.prompt_scroll - delta_notches * line_h * 2.5).clamp(0.0, max_scroll);
    panel.prompt_scroll = next;
    super::textbox::sync_ime_pos(panel);
    true
}

/// 计算当前多行光标在窗口客户区中的 IME 锚点坐标 `(x, y)`。
pub(super) fn ime_anchor(panel: &Panel, row: &Row, e: &Editing) -> (i32, i32) {
    let s = panel.scale;
    let spec = font(s);
    let (pad, line_h, text_w, view_h) = inner_metrics(row.control, s);
    let measure = |t: &str| measure_text(t, &spec);
    let lines = wrap_lines(e.chars(), text_w, &measure);
    let (line_idx, col) = caret_visual_pos(&lines, e.caret(), e.caret_at_line_end());
    let vl = lines[line_idx];
    let prefix: String = e.chars()[vl.start..vl.start + col].iter().collect();
    let caret_x = measure(&prefix);
    let max_scroll = (lines.len() as f32 * line_h - view_h).max(0.0);
    let scroll = panel.prompt_scroll.clamp(0.0, max_scroll);
    let x = (row.control.x as f32 + pad + caret_x).round() as i32;
    let y = (row.control.y as f32 + pad + (line_idx + 1) as f32 * line_h - scroll)
        .clamp(row.control.y as f32, (row.control.y + row.control.h) as f32)
        .round() as i32;
    (x, y)
}

/// 当前活跃提示词槽位是否已偏离内置默认（编辑态实时读取草稿，非编辑态读取配置）。
pub(super) fn active_is_custom(panel: &Panel) -> bool {
    let slot = panel.prompt_slot;
    match panel.editing.as_ref() {
        Some(e) if e.field() == RowId::PromptEditor => !slot.normalize_for_save(&e.value()).is_empty(),
        _ => !slot.stored(&panel.config.translate).trim().is_empty(),
    }
}

/// 底部状态条文案与自定义标记。
pub(super) fn status_indicator(panel: &Panel) -> (bool, &'static str) {
    let custom = active_is_custom(panel);
    let mistral_ocr = panel.prompt_slot == super::controls::PromptSlot::Ocr
        && panel.config.cloud_ocr.engine == crate::translate::CloudOcrEngine::MistralOcr;
    let text = match (custom, panel.prompt_slot.supports_target(), mistral_ocr) {
        (false, true, _) => "使用内置默认 · 支持 {target}",
        (true, true, _) => "已自定义 · 支持 {target}",
        (false, false, true) => "使用内置默认 · 仅视觉模型生效，Mistral OCR 走原生 Markdown 协议",
        (true, false, true) => "已自定义 · 仅视觉模型生效，Mistral OCR 走原生 Markdown 协议",
        (false, false, false) => "使用内置默认",
        (true, false, false) => "已自定义",
    };
    (custom, text)
}

/// 绘制多行提示词编辑卡片：暖色表面 + 精细描边（聚焦 1.5px 陶土）+ 严格裁剪的折行正文、选区、光标与细滚动条。
pub(super) fn draw(pixmap: &mut Pixmap, panel: &Panel, row: &Row) {
    let p = panel.palette;
    let s = panel.scale;
    let rect = row.control;
    let active = panel.editing.as_ref().filter(|e| e.field() == row.id);
    let focused = active.is_some();

    // 卡片底色与描边
    if let Some(path) = rounded_path(rect, CARD_RADIUS * s) {
        pixmap.fill_path(
            &path,
            &paint_of(p.surface),
            tiny_skia::FillRule::Winding,
            Transform::identity(),
            None,
        );
        let border_color = if focused { p.accent } else { p.border };
        let stroke = Stroke {
            width: if focused { 1.5 * s } else { 1.0 * s },
            ..Default::default()
        };
        pixmap.stroke_path(&path, &paint_of(border_color), &stroke, Transform::identity(), None);
    }

    let spec = font(s);
    let (pad, line_h, text_w, view_h) = inner_metrics(rect, s);
    let measure = |t: &str| measure_text(t, &spec);
    let owned_chars: Vec<char>;
    let chars: &[char] = match active {
        Some(e) => e.chars(),
        None => {
            owned_chars = panel
                .prompt_slot
                .effective_text(&panel.config.translate)
                .chars()
                .collect();
            &owned_chars
        }
    };

    let lines = wrap_lines(chars, text_w, &measure);
    let total_h = lines.len() as f32 * line_h;
    let max_scroll = (total_h - view_h).max(0.0);
    let scroll = panel.prompt_scroll.clamp(0.0, max_scroll);

    let clip_w = (rect.w as f32 - pad * 2.0).floor().max(1.0) as u32;
    let clip_h = view_h.floor().max(1.0) as u32;
    let Some(mut inner) = Pixmap::new(clip_w, clip_h) else {
        return;
    };
    // 必须用不透明卡片底色填充临时画布：DirectWrite 覆盖度混合假设底图不透明，
    // 否则浅色主题在透明像素上混合会产生发黑发粗的抗锯齿边缘。
    inner.fill(tiny_skia::Color::from_rgba8(
        p.surface[0],
        p.surface[1],
        p.surface[2],
        255,
    ));

    let (_, glyph_h) = dwrite::measure("测Ag", &spec);
    let selection = active.and_then(|e| e.selection());

    for (idx, vl) in lines.iter().enumerate() {
        let line_top = idx as f32 * line_h - scroll;
        if line_top + line_h <= 0.0 {
            continue;
        }
        if line_top >= view_h {
            break;
        }

        // 选区高亮带
        if let Some((sa, sb)) = selection {
            let line_end_with_nl = if !vl.soft_wrap && vl.end < chars.len() && chars[vl.end] == '\n' {
                vl.end + 1
            } else {
                vl.end
            };
            if sa < line_end_with_nl && sb > vl.start {
                let a = sa.clamp(vl.start, vl.end);
                let b = sb.clamp(vl.start, vl.end);
                let lead: String = chars[vl.start..a].iter().collect();
                let picked: String = chars[a..b].iter().collect();
                let x0 = measure(&lead);
                let mut w = measure(&picked);
                if sb > vl.end && line_end_with_nl > vl.end {
                    w += 5.0 * s;
                }
                if w > 0.5
                    && let Some(band) = Rect::from_xywh(x0, line_top + 1.0 * s, w, (line_h - 2.0 * s).max(1.0))
                {
                    inner.fill_rect(band, &paint_of(p.accent_soft), Transform::identity(), None);
                }
            }
        }

        // 视觉行正文
        if vl.start < vl.end {
            let line_str: String = chars[vl.start..vl.end].iter().collect();
            let text_y = line_top + (line_h - glyph_h) * 0.5;
            dwrite::draw(
                &mut inner,
                Point::new(0.0, text_y),
                &line_str,
                &spec,
                p.text,
                Transform::identity(),
            );
        }
    }

    // 聚焦光标
    if let Some(e) = active {
        let (line_idx, col) = caret_visual_pos(&lines, e.caret(), e.caret_at_line_end());
        let vl = lines[line_idx];
        let prefix: String = chars[vl.start..vl.start + col].iter().collect();
        let caret_x = measure(&prefix).min((clip_w as f32 - 2.0 * s).max(0.0));
        let caret_y = line_idx as f32 * line_h - scroll + 2.0 * s;
        if let Some(bar) = Rect::from_xywh(caret_x, caret_y, (1.5 * s).max(1.0), (line_h - 4.0 * s).max(4.0)) {
            inner.fill_rect(bar, &paint_of(p.text), Transform::identity(), None);
        }
    }

    pixmap.draw_pixmap(
        rect.x + pad as i32,
        rect.y + pad as i32,
        inner.as_ref(),
        &PixmapPaint::default(),
        Transform::identity(),
        None,
    );

    // 内容纵向溢出时绘制右侧克制细滚动条拇指
    if max_scroll > 0.5 {
        let thumb_w = (4.0 * s).round().max(3.0) as i32;
        let right_inset = (4.0 * s).round().max(3.0) as i32;
        let thumb_h = (view_h * (view_h / total_h)).clamp(24.0 * s, view_h);
        let travel = (view_h - thumb_h).max(0.0);
        let thumb_y = rect.y as f32 + pad + travel * (scroll / max_scroll);
        let thumb = SelRect {
            x: rect.x + rect.w - right_inset - thumb_w,
            y: thumb_y.round() as i32,
            w: thumb_w,
            h: thumb_h.round().max(4.0) as i32,
        };
        let thumb_color = [p.icon_dim[0], p.icon_dim[1], p.icon_dim[2], 165];
        rounded_rect(pixmap, thumb, thumb_w as f32 * 0.5, thumb_color, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mono_measure(s: &str) -> f32 {
        s.chars().count() as f32 * 10.0
    }

    #[test]
    fn wrap_lines_handles_soft_wrap_words_and_explicit_newlines() {
        let chars: Vec<char> = "hello world\n\nabcdefghij".chars().collect();
        // 宽度 70px = 最多 7 个等宽字符
        let lines = wrap_lines(&chars, 70.0, &mono_measure);
        assert_eq!(
            lines,
            vec![
                VisualLine {
                    start: 0,
                    end: 6,
                    soft_wrap: true
                }, // "hello "
                VisualLine {
                    start: 6,
                    end: 11,
                    soft_wrap: false
                }, // "world"
                VisualLine {
                    start: 12,
                    end: 12,
                    soft_wrap: false
                }, // ""
                VisualLine {
                    start: 13,
                    end: 20,
                    soft_wrap: true
                }, // "abcdefg"
                VisualLine {
                    start: 20,
                    end: 23,
                    soft_wrap: false
                }, // "hij"
            ]
        );
    }

    #[test]
    fn wrap_lines_empty_and_trailing_newline() {
        let empty: Vec<char> = Vec::new();
        assert_eq!(
            wrap_lines(&empty, 100.0, &mono_measure),
            vec![VisualLine {
                start: 0,
                end: 0,
                soft_wrap: false
            }]
        );
        let nl: Vec<char> = "ab\n".chars().collect();
        assert_eq!(
            wrap_lines(&nl, 100.0, &mono_measure),
            vec![
                VisualLine {
                    start: 0,
                    end: 2,
                    soft_wrap: false
                },
                VisualLine {
                    start: 3,
                    end: 3,
                    soft_wrap: false
                },
            ]
        );
    }

    #[test]
    fn vertical_navigation_keeps_preferred_x_across_short_line() {
        let mut e = Editing::new_multiline("123456\nab\n123456");
        let lines = wrap_lines(e.chars(), 200.0, &mono_measure);
        // 光标放在第一行第 5 列（"12345" 后）
        e.set_caret_with_affinity(5, false);
        move_vertical_in(&mut e, &lines, 1, false, &mono_measure);
        // 第二行只有 "ab"（7..9），夹到行尾 9
        assert_eq!(e.caret(), 9);
        assert_eq!(e.preferred_x(), Some(50.0));
        // 再向下到第三行，恢复到第 5 列（10 + 5 = 15）
        move_vertical_in(&mut e, &lines, 1, false, &mono_measure);
        assert_eq!(e.caret(), 15);
        // 向上返回第二行再返回第一行
        move_vertical_in(&mut e, &lines, -1, false, &mono_measure);
        assert_eq!(e.caret(), 9);
        move_vertical_in(&mut e, &lines, -1, false, &mono_measure);
        assert_eq!(e.caret(), 5);
    }

    #[test]
    fn click_hit_test_maps_across_lines_accurately() {
        let chars: Vec<char> = "第一行文本\n第二行\n第三行内容".chars().collect();
        let lines = wrap_lines(&chars, 200.0, &mono_measure);
        // 点击第 0 行 x=21 -> offset 2
        assert_eq!(
            hit_test_point(&chars, &lines, 21.0, 5.0, 20.0, &mono_measure),
            (2, false)
        );
        // 点击第 1 行 x=18 -> offset 6 + 2 = 8
        assert_eq!(
            hit_test_point(&chars, &lines, 18.0, 28.0, 20.0, &mono_measure),
            (8, false)
        );
        // 点击第 2 行极右侧 -> offset 15（全文末尾）
        assert_eq!(
            hit_test_point(&chars, &lines, 500.0, 45.0, 20.0, &mono_measure),
            (chars.len(), false)
        );
    }

    #[test]
    fn home_and_end_move_to_visual_line_edges() {
        let mut e = Editing::new_multiline("abcdef\n123456");
        let lines = wrap_lines(e.chars(), 40.0, &mono_measure);
        // 第 0 行 "abcd" (0..4, soft_wrap), 第 1 行 "ef" (4..6), 第 2 行 "1234" (7..11, soft_wrap), 第 3 行 "56" (11..13)
        e.set_caret_with_affinity(2, false);
        move_line_edge_in(&mut e, &lines, true, false);
        assert_eq!(e.caret(), 4);
        assert!(e.caret_at_line_end());
        assert_eq!(caret_visual_pos(&lines, e.caret(), e.caret_at_line_end()), (0, 4));
        move_line_edge_in(&mut e, &lines, false, false);
        assert_eq!(e.caret(), 0);
        assert!(!e.caret_at_line_end());
        // Shift+End 选中当前视觉行
        move_line_edge_in(&mut e, &lines, true, true);
        assert_eq!(e.selected_text().as_deref(), Some("abcd"));
    }
}
