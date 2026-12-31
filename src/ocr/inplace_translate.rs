// SPDX-License-Identifier: GPL-3.0-only
//! OCR 原位翻译叠加层渲染（纯 Rust，零外部依赖）：
//! 1) 对每个翻译段落包围盒的四边 1-2px 环形像素取逐通道中位数底色；
//! 2) 按 WCAG 2.1 相对亮度自动挑选高对比文字前景色（深炭墨 `#1B1A18` 或暖象牙白 `#F5F3EE`）；
//! 3) 二分搜索最大可容纳的 DirectWrite 字号，按 CJK / 拉丁规则自动换行并裁切绘制到原位，避免溢出邻段。

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tiny_skia::{Color, FillRule, Pixmap, PixmapPaint, Transform};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::editor::Point;
use crate::overlay::geometry::SelRect;
use crate::overlay::shape::{paint_of, rounded_path};
use crate::render::text::{self as dwrite, FontSpec};
use crate::translate::TranslateConfig;

use super::OcrDocument;

/// 后台原位翻译任务句柄：销毁时自动置位取消标志，避免旧任务覆盖界面或剪贴板。
pub struct InplaceJob {
    pub seq: u64,
    cancel: Arc<AtomicBool>,
}

impl Drop for InplaceJob {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

/// 后台原位翻译回包结果。
pub enum InplaceOutcome {
    Ready(Pixmap),
    Failed(String),
}

static NEXT_INPLACE_SEQ: AtomicU64 = AtomicU64::new(1);
static INPLACE_REPLIES: Mutex<Vec<(usize, u32, u64, InplaceOutcome)>> = Mutex::new(Vec::new());

/// 在后台线程执行「批量段落翻译 + 原位叠加层渲染」，完成后通过 `reply_msg(wparam = seq)` 通知目标窗口。
pub fn spawn_for_hwnd(
    base: Pixmap,
    doc: OcrDocument,
    cfg: TranslateConfig,
    theme_dark: bool,
    hwnd: HWND,
    reply_msg: u32,
    seq_mask: u64,
) -> InplaceJob {
    let raw_seq = NEXT_INPLACE_SEQ.fetch_add(1, Ordering::Relaxed);
    let seq = raw_seq | seq_mask;
    let cancel = Arc::new(AtomicBool::new(false));
    let worker_cancel = Arc::clone(&cancel);
    let target = hwnd.0 as usize;

    std::thread::spawn(move || {
        let paragraphs: Vec<(usize, String)> = doc
            .paragraphs
            .iter()
            .enumerate()
            .filter_map(|(i, p)| {
                let t = p.text.trim();
                (!t.is_empty()).then(|| (i, t.to_string()))
            })
            .collect();

        let outcome = if paragraphs.is_empty() {
            InplaceOutcome::Failed("当前区域没有可翻译段落".into())
        } else {
            match crate::translate::translate_paragraphs(&paragraphs, &cfg, &worker_cancel) {
                Ok(pairs) => {
                    if worker_cancel.load(Ordering::Acquire) {
                        return;
                    }
                    let rendered = render_inplace_overlay(&base, &doc, &pairs, theme_dark);
                    InplaceOutcome::Ready(rendered)
                }
                Err(err) => {
                    if worker_cancel.load(Ordering::Acquire) {
                        return;
                    }
                    InplaceOutcome::Failed(err)
                }
            }
        };

        let posted = if let Ok(mut guard) = INPLACE_REPLIES.lock() {
            if worker_cancel.load(Ordering::Acquire) {
                false
            } else {
                guard.retain(|(h, m, _, _)| !(*h == target && *m == reply_msg));
                guard.push((target, reply_msg, seq, outcome));
                true
            }
        } else {
            false
        };
        if posted {
            let sent =
                unsafe { PostMessageW(Some(HWND(target as *mut _)), reply_msg, WPARAM(seq as usize), LPARAM(0)) };
            if sent.is_err()
                && let Ok(mut guard) = INPLACE_REPLIES.lock()
            {
                guard.retain(|(h, _, s, _)| !(*h == target && *s == seq));
            }
        }
    });

    InplaceJob { seq, cancel }
}

/// 主线程按 `(hwnd, seq)` 取回原位翻译渲染结果。
pub fn take_reply(hwnd: HWND, seq: u64) -> Option<InplaceOutcome> {
    let target = hwnd.0 as usize;
    let mut guard = INPLACE_REPLIES.lock().ok()?;
    let idx = guard.iter().position(|(h, _, s, _)| *h == target && *s == seq)?;
    Some(guard.swap_remove(idx).3)
}

/// 丢弃指定窗口未消费的原位翻译回包。
pub fn discard_replies(hwnd: HWND) {
    let target = hwnd.0 as usize;
    if let Ok(mut guard) = INPLACE_REPLIES.lock() {
        guard.retain(|(h, _, _, _)| *h != target);
    }
}

#[cfg(test)]
pub(crate) fn push_test_reply(hwnd: HWND, seq: u64, outcome: InplaceOutcome) {
    let target = hwnd.0 as usize;
    if let Ok(mut guard) = INPLACE_REPLIES.lock() {
        guard.retain(|(h, _, _, _)| *h != target);
        guard.push((target, 0, seq, outcome));
    }
}

/// 浅底高对比深炭墨文字色（`#1B1A18`）。
pub const DARK_INK_RGBA: [u8; 4] = [0x1B, 0x1A, 0x18, 255];
/// 深底高对比暖象牙白文字色（`#F5F3EE`）。
pub const LIGHT_INK_RGBA: [u8; 4] = [0xF5, 0xF3, 0xEE, 255];

/// 二分字号排版结果。
#[derive(Clone, Debug, PartialEq)]
pub struct FittedText {
    pub font_size: f32,
    pub lines: Vec<String>,
    pub width: f32,
    pub height: f32,
}

/// 采样 `bbox` 四周 1-2px 边框环形像素，按 RGB 各通道中位数估算背景色（抗笔画噪点与细边框干扰）。
pub fn sample_edge_median_bg(base: &Pixmap, bbox: [f32; 4], theme_dark: bool) -> [u8; 4] {
    let w = base.width() as i32;
    let h = base.height() as i32;
    if w <= 0 || h <= 0 {
        return fallback_bg(theme_dark);
    }

    let x0 = (bbox[0].floor() as i32).clamp(0, w - 1);
    let y0 = (bbox[1].floor() as i32).clamp(0, h - 1);
    let x1 = (bbox[2].ceil() as i32).clamp(x0 + 1, w);
    let y1 = (bbox[3].ceil() as i32).clamp(y0 + 1, h);

    let rx0 = (x0 - 2).clamp(0, w - 1);
    let ry0 = (y0 - 2).clamp(0, h - 1);
    let rx1 = (x1 + 2).clamp(1, w);
    let ry1 = (y1 + 2).clamp(1, h);

    let data = base.data();
    let stride = w as usize * 4;
    let mut rs = Vec::new();
    let mut gs = Vec::new();
    let mut bs = Vec::new();

    let mut push_px = |px: i32, py: i32| {
        if px < 0 || py < 0 || px >= w || py >= h {
            return;
        }
        let off = py as usize * stride + px as usize * 4;
        let a = data[off + 3];
        if a < 16 {
            return;
        }
        // `base` 为 straight RGBA，直接读取原色通道（绝不可再除以 alpha 导致半透明像素过曝漂白）
        rs.push(data[off]);
        gs.push(data[off + 1]);
        bs.push(data[off + 2]);
    };

    // 上边环（若贴顶边则回退采首行）
    if y0 > ry0 {
        for py in ry0..y0 {
            for px in rx0..rx1 {
                push_px(px, py);
            }
        }
    } else {
        for px in rx0..rx1 {
            push_px(px, 0);
        }
    }
    // 下边环（若贴底边则回退采末行）
    if ry1 > y1 {
        for py in y1..ry1 {
            for px in rx0..rx1 {
                push_px(px, py);
            }
        }
    } else {
        for px in rx0..rx1 {
            push_px(px, h - 1);
        }
    }
    // 左边环
    if x0 > rx0 {
        for py in y0..y1 {
            for px in rx0..x0 {
                push_px(px, py);
            }
        }
    } else {
        for py in y0..y1 {
            push_px(0, py);
        }
    }
    // 右边环
    if rx1 > x1 {
        for py in y0..y1 {
            for px in x1..rx1 {
                push_px(px, py);
            }
        }
    } else {
        for py in y0..y1 {
            push_px(w - 1, py);
        }
    }

    if rs.is_empty() {
        return fallback_bg(theme_dark);
    }

    rs.sort_unstable();
    gs.sort_unstable();
    bs.sort_unstable();
    let mid = rs.len() / 2;
    [rs[mid], gs[mid], bs[mid], 255]
}

fn fallback_bg(theme_dark: bool) -> [u8; 4] {
    if theme_dark {
        [38, 38, 36, 255]
    } else {
        [250, 249, 245, 255]
    }
}

/// 按 WCAG 2.1 相对亮度计算对比度，在深炭墨 `#1B1A18` 与暖白 `#F5F3EE` 间选择更高对比度前景色。
pub fn choose_contrast_text_color(bg: [u8; 4]) -> [u8; 4] {
    let l_bg = relative_luminance(bg);
    let l_dark = relative_luminance(DARK_INK_RGBA);
    let l_light = relative_luminance(LIGHT_INK_RGBA);
    let c_dark = contrast_ratio(l_bg, l_dark);
    let c_light = contrast_ratio(l_bg, l_light);
    if c_dark >= c_light {
        DARK_INK_RGBA
    } else {
        LIGHT_INK_RGBA
    }
}

/// 计算 sRGB 颜色的 WCAG 2.1 相对亮度（`0.0..=1.0`）。
pub fn relative_luminance(rgba: [u8; 4]) -> f32 {
    let lin = |v: u8| {
        let c = f32::from(v) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(rgba[0]) + 0.7152 * lin(rgba[1]) + 0.0722 * lin(rgba[2])
}

/// 计算两个相对亮度之间的 WCAG 对比度（`1.0..=21.0`）。
pub fn contrast_ratio(l1: f32, l2: f32) -> f32 {
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

/// 二分搜索能完整排入 `(max_w, max_h)` 的最大 DirectWrite 字号（常规下限 8.0，极端小框回退至 6.5）。
pub fn fit_text_in_box(text: &str, max_w: f32, max_h: f32, max_font_size: f32) -> FittedText {
    let clean = text.trim();
    let max_w = max_w.max(12.0);
    let max_h = max_h.max(10.0);
    let hi_bound = max_font_size.clamp(8.0, max_h.clamp(8.0, 56.0));

    if clean.is_empty() {
        return FittedText {
            font_size: 8.0,
            lines: Vec::new(),
            width: 0.0,
            height: 0.0,
        };
    }

    // 先试上限字号：如果直接能放进，无需多次测量
    let top_try = measure_wrapped(clean, hi_bound, max_w);
    if top_try.width <= max_w + 0.5 && top_try.height <= max_h + 0.5 {
        return top_try;
    }

    // 先检查 8.0 是否能放下
    let mut lo = 8.0_f32;
    let mut hi = hi_bound;
    let min_try = measure_wrapped(clean, lo, max_w);
    if min_try.width <= max_w + 0.5 && min_try.height <= max_h + 0.5 {
        let mut best = min_try;
        for _ in 0..10 {
            let mid = (lo + hi) * 0.5;
            let cand = measure_wrapped(clean, mid, max_w);
            if cand.width <= max_w + 0.5 && cand.height <= max_h + 0.5 {
                lo = mid;
                best = cand;
            } else {
                hi = mid;
            }
        }
        return best;
    }

    // 译文偏长且段落框极紧时，退一步到 6.5 尝试尽量多展示内容（即便仍略高也应保留更小的 6.5px 而非回弹到 8.0px）
    measure_wrapped(clean, 6.5, max_w)
}

fn measure_wrapped(text: &str, font_size: f32, max_w: f32) -> FittedText {
    let spec = FontSpec::ui(font_size);
    let lines = wrap_lines(text, &spec, max_w);
    let joined = lines.join("\n");
    let (w, h) = if joined.is_empty() {
        (0.0, 0.0)
    } else {
        dwrite::measure(&joined, &spec)
    };
    FittedText {
        font_size,
        lines,
        width: w,
        height: h,
    }
}

/// 按 CJK 单字 / 拉丁单词边界进行 DirectWrite 精确自动换行（单超长词按字符硬切，绝不越界）。
fn wrap_lines(text: &str, spec: &FontSpec, max_w: f32) -> Vec<String> {
    let mut out = Vec::new();
    for raw_para in text.split('\n') {
        let para = raw_para.trim();
        if para.is_empty() {
            continue;
        }
        // 快路径：整段本身放得进单行
        if dwrite::measure(para, spec).0 <= max_w {
            out.push(para.to_string());
            continue;
        }

        let tokens = tokenize_for_wrap(para);
        let mut cur = String::new();
        for tok in tokens {
            let piece = if cur.is_empty() {
                tok.trim_start().to_string()
            } else {
                tok.clone()
            };
            if piece.is_empty() {
                continue;
            }
            let cand = format!("{cur}{piece}");
            if dwrite::measure(&cand, spec).0 <= max_w {
                cur = cand;
            } else {
                if !cur.is_empty() {
                    out.push(cur.trim_end().to_string());
                    cur.clear();
                }
                let trimmed = tok.trim_start();
                if trimmed.is_empty() {
                    continue;
                }
                if dwrite::measure(trimmed, spec).0 <= max_w {
                    cur.push_str(trimmed);
                } else {
                    // 单个超长词（如 URL 或长英文标识符）按字符切分
                    for ch in trimmed.chars() {
                        let mut next = cur.clone();
                        next.push(ch);
                        if !cur.is_empty() && dwrite::measure(&next, spec).0 > max_w {
                            out.push(std::mem::take(&mut cur));
                        }
                        cur.push(ch);
                    }
                }
            }
        }
        if !cur.is_empty() {
            out.push(cur.trim_end().to_string());
        }
    }
    if out.is_empty() && !text.trim().is_empty() {
        out.push(text.trim().to_string());
    }
    out
}

fn tokenize_for_wrap(s: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if is_cjk_breakable(c) {
            let mut unit = if cur == " " {
                std::mem::take(&mut cur)
            } else {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
                String::new()
            };
            unit.push(c);
            // 避免把紧跟在汉字后的闭合标点孤立折到下一行开头
            while i + 1 < chars.len() && is_closing_punct(chars[i + 1]) {
                i += 1;
                unit.push(chars[i]);
            }
            tokens.push(unit);
            i += 1;
        } else if c.is_whitespace() {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
            while i < chars.len() && chars[i].is_whitespace() {
                i += 1;
            }
            // 保留原文中显式存在的词间空格（包括中英文混排空格，如 "Loupe 会"、"原文 / 译文"）
            if i < chars.len() {
                cur.push(' ');
            }
        } else {
            cur.push(c);
            i += 1;
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

fn is_cjk_breakable(c: char) -> bool {
    matches!(
        c as u32,
        0x3040..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0xAC00..=0xD7AF
    )
}

fn is_closing_punct(c: char) -> bool {
    matches!(
        c,
        '，' | '。'
            | '、'
            | '；'
            | '：'
            | '！'
            | '？'
            | '）'
            | '】'
            | '》'
            | '」'
            | '』'
            | '”'
            | '’'
            | ','
            | '.'
            | ';'
            | ':'
            | '!'
            | '?'
            | ')'
            | ']'
    )
}

/// 将各段落译文原位覆盖绘制到 `base` 像素图副本上，返回完整的原位译文 `Pixmap`。
pub fn render_inplace_overlay(
    base: &Pixmap,
    doc: &OcrDocument,
    translations: &[(usize, String)],
    theme_dark: bool,
) -> Pixmap {
    let mut out = base.clone();
    // `base` 为 straight RGBA，而 tiny-skia 绘制与后续 `draw_pixmap` 叠加需要预乘 RGBA
    crate::overlay::irregular::premultiply_in_place(&mut out);
    let img_w = out.width() as i32;
    let img_h = out.height() as i32;
    if img_w <= 0 || img_h <= 0 {
        return out;
    }

    for (para_idx, translated) in translations {
        let Some(para) = doc.paragraphs.get(*para_idx) else {
            continue;
        };
        let text = translated.trim();
        if text.is_empty() {
            continue;
        }

        let bg = sample_edge_median_bg(base, para.bbox, theme_dark);
        let fg = choose_contrast_text_color(bg);

        // 1) 微扩 2px 圆角矩形覆盖原文字区域
        let pad_out = 2.0_f32;
        let px0 = (para.bbox[0] - pad_out).floor().clamp(0.0, (img_w - 1) as f32) as i32;
        let py0 = (para.bbox[1] - pad_out).floor().clamp(0.0, (img_h - 1) as f32) as i32;
        let px1 = (para.bbox[2] + pad_out).ceil().clamp((px0 + 1) as f32, img_w as f32) as i32;
        let py1 = (para.bbox[3] + pad_out).ceil().clamp((py0 + 1) as f32, img_h as f32) as i32;
        let patch_rect = SelRect {
            x: px0,
            y: py0,
            w: (px1 - px0).max(2),
            h: (py1 - py0).max(2),
        };
        let radius = 4.0_f32.min(patch_rect.h as f32 * 0.25);
        if let Some(path) = rounded_path(patch_rect, radius) {
            out.fill_path(&path, &paint_of(bg), FillRule::Winding, Transform::identity(), None);
        }

        // 2) 计算内边距与估算合理字号上限（贴合原文行高，避免短译文在多行框内异常巨大）
        let inner_pad = if patch_rect.w >= 40 && patch_rect.h >= 24 { 3 } else { 2 };
        let ix = (patch_rect.x + inner_pad).clamp(0, img_w - 1);
        let iy = (patch_rect.y + inner_pad).clamp(0, img_h - 1);
        let iw = (patch_rect.w - inner_pad * 2).max(4).min(img_w - ix);
        let ih = (patch_rect.h - inner_pad * 2).max(4).min(img_h - iy);

        let ih_f = ih as f32;
        if iw < 6 || ih < 6 {
            continue;
        }
        let min_line = 6.5_f32.min(ih_f);
        let avg_line_h = if !para.lines.is_empty() {
            let sum: f32 = para
                .lines
                .iter()
                .filter_map(|&li| doc.lines.get(li))
                .map(|l| (l.bbox[3] - l.bbox[1]).max(min_line))
                .sum();
            (sum / para.lines.len() as f32).clamp(min_line, ih_f)
        } else {
            ih_f.clamp(min_line, 40.0_f32.max(min_line))
        };
        let max_font = (avg_line_h * 1.12).clamp(min_line, ih_f.max(min_line));

        let fitted = fit_text_in_box(text, iw as f32, ih as f32, max_font);
        let joined = fitted.lines.join("\n");
        if joined.is_empty() {
            continue;
        }

        // 3) 在与底色同色的裁切子画布中栅格化文本：零黑边抗锯齿且严格不溢出段落框
        if let Some(mut cell) = Pixmap::new(iw as u32, ih as u32) {
            cell.fill(Color::from_rgba8(bg[0], bg[1], bg[2], 255));
            let spec = FontSpec::ui(fitted.font_size);
            let ty = ((ih as f32 - fitted.height) * 0.5).max(0.0);
            dwrite::draw(
                &mut cell,
                Point::new(0.0, ty),
                &joined,
                &spec,
                fg,
                Transform::identity(),
            );
            out.draw_pixmap(
                ix,
                iy,
                cell.as_ref(),
                &PixmapPaint::default(),
                Transform::identity(),
                None,
            );
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ocr::OcrLine;
    use crate::ocr::layout::reconstruct;
    use crate::ocr::rapid::build_char_boxes_weighted;

    fn mk_line(text: &str, bbox: [f32; 4]) -> OcrLine {
        OcrLine {
            text: text.into(),
            quad: [
                [bbox[0], bbox[1]],
                [bbox[2], bbox[1]],
                [bbox[2], bbox[3]],
                [bbox[0], bbox[3]],
            ],
            bbox,
            chars: build_char_boxes_weighted(text, bbox),
            score: 0.99,
            same_row_as_prev: false,
            row_gap_px: 0.0,
            paragraph: 0,
        }
    }

    #[test]
    fn sample_edge_median_bg_matches_surface_and_rejects_outliers() {
        let mut pm = Pixmap::new(200, 100).unwrap();
        pm.fill(Color::from_rgba8(245, 240, 230, 255));
        // 在 bbox 边框上刻意注入少量深色噪点，中位数应完全忽略这些离群像素
        let data = pm.data_mut();
        for x in 20..25 {
            let off = (18 * 200 + x) * 4;
            data[off] = 10;
            data[off + 1] = 10;
            data[off + 2] = 10;
            data[off + 3] = 255;
        }
        let bg = sample_edge_median_bg(&pm, [20.0, 20.0, 160.0, 60.0], false);
        assert_eq!(bg, [245, 240, 230, 255]);

        // 深色底面测试
        let mut dark = Pixmap::new(120, 80).unwrap();
        dark.fill(Color::from_rgba8(32, 34, 38, 255));
        assert_eq!(
            sample_edge_median_bg(&dark, [10.0, 10.0, 100.0, 50.0], true),
            [32, 34, 38, 255]
        );
    }

    #[test]
    fn contrast_text_color_picks_high_wcag_ink() {
        assert_eq!(choose_contrast_text_color([250, 249, 245, 255]), DARK_INK_RGBA);
        assert_eq!(choose_contrast_text_color([255, 235, 130, 255]), DARK_INK_RGBA);
        assert_eq!(choose_contrast_text_color([26, 26, 24, 255]), LIGHT_INK_RGBA);
        assert_eq!(choose_contrast_text_color([32, 48, 86, 255]), LIGHT_INK_RGBA);

        // 对所有典型底色，选中前景色的 WCAG 对比度均应明显高于 4.5
        for bg in [
            [250, 249, 245, 255],
            [240, 238, 230, 255],
            [38, 38, 36, 255],
            [24, 36, 64, 255],
        ] {
            let fg = choose_contrast_text_color(bg);
            let ratio = contrast_ratio(relative_luminance(bg), relative_luminance(fg));
            assert!(ratio >= 7.0, "bg={bg:?} fg={fg:?} contrast={ratio:.2}");
        }
    }

    #[test]
    fn binary_search_font_fit_wraps_and_fits_inside_box() {
        let short = fit_text_in_box("原位翻译测试", 240.0, 40.0, 28.0);
        assert!(short.font_size >= 16.0 && short.font_size <= 28.0, "{short:?}");
        assert!(short.width <= 241.0 && short.height <= 41.0, "{short:?}");

        let long_text =
            "这是一个比较长的中文翻译段落，用于验证二分字号算法能够自动缩小字号并折行以完整放进目标段落包围盒内部。";
        let long = fit_text_in_box(long_text, 220.0, 68.0, 24.0);
        assert!(long.lines.len() >= 2, "长文应自动折行：{long:?}");
        assert!(long.width <= 221.0 && long.height <= 69.0, "应完整放入框内：{long:?}");
        assert!(long.font_size < short.font_size, "更长的文本字号应自动缩小");
    }

    #[test]
    fn render_inplace_overlay_overwrites_paragraph_without_bleed() {
        let mut base = Pixmap::new(320, 120).unwrap();
        base.fill(Color::from_rgba8(248, 246, 240, 255));
        dwrite::draw(
            &mut base,
            Point::new(24.0, 24.0),
            "Hello World",
            &FontSpec::ui(18.0),
            [20, 20, 20, 255],
            Transform::identity(),
        );
        let doc = reconstruct(
            vec![mk_line("Hello World", [22.0, 22.0, 200.0, 48.0])],
            vec![],
            "test".into(),
            5,
            320,
            120,
        );
        let out = render_inplace_overlay(&base, &doc, &[(0, "你好世界".into())], false);
        assert_eq!((out.width(), out.height()), (320, 120));
        // 段落内应有深色译文字形像素
        let mut dark_inside = 0usize;
        for y in 22..48 {
            for x in 22..200 {
                let off = (y * 320 + x) * 4;
                if out.data()[off] < 120 {
                    dark_inside += 1;
                }
            }
        }
        assert!(dark_inside > 15, "段落区域内应渲染出清晰的深色译文字形：{dark_inside}");
        // 段落外远处应完全保持原底色不变
        let corner_off = (100 * 320 + 300) * 4;
        assert_eq!(&out.data()[corner_off..corner_off + 4], &[248, 246, 240, 255]);
    }

    /// 视觉验收：`cargo test inplace_translate_visual_dump -- --ignored --nocapture`
    /// 输出浅色与深色两张左右对照图（左侧原文截图、右侧原位译文层）至 `%TEMP%\loupe-visual-qa\`。
    #[test]
    #[ignore]
    fn inplace_translate_visual_dump() {
        let dir = std::env::temp_dir().join("loupe-visual-qa");
        std::fs::create_dir_all(&dir).expect("创建视觉验收目录");

        let panel_w = 460u32;
        let panel_h = 340u32;
        let gap = 24u32;
        let header_h = 36u32;
        let sheet_w = panel_w * 2 + gap * 3;
        let sheet_h = panel_h + header_h + gap * 2;

        let configs = [
            (
                "light",
                false,
                [250u8, 249, 245, 255],
                [235u8, 232, 224, 255],
                [24u8, 24, 22, 255],
                [240u8, 236, 226, 255],
            ),
            (
                "dark",
                true,
                [34u8, 34, 32, 255],
                [22u8, 22, 20, 255],
                [242u8, 240, 235, 255],
                [46u8, 46, 43, 255],
            ),
        ];

        for (name, is_dark, card_bg, mat_bg, ink, badge_bg) in configs {
            let mut src = Pixmap::new(panel_w, panel_h).unwrap();
            src.fill(Color::from_rgba8(card_bg[0], card_bg[1], card_bg[2], 255));

            // 底部提示卡片底色区，用来验证不同局部底色块的中位数采样与自适应文字对比度
            let callout_rect = SelRect {
                x: 24,
                y: 224,
                w: 412,
                h: 88,
            };
            if let Some(path) = rounded_path(callout_rect, 8.0) {
                src.fill_path(
                    &path,
                    &paint_of(badge_bg),
                    FillRule::Winding,
                    Transform::identity(),
                    None,
                );
            }

            let h_spec = FontSpec::display(22.0);
            let b_spec = FontSpec::ui(15.0);
            let s_spec = FontSpec::ui(14.0);

            dwrite::draw(
                &mut src,
                Point::new(28.0, 26.0),
                "Native In-Place Translation",
                &h_spec,
                ink,
                Transform::identity(),
            );
            dwrite::draw(
                &mut src,
                Point::new(28.0, 74.0),
                "Loupe samples the surrounding background color",
                &b_spec,
                ink,
                Transform::identity(),
            );
            dwrite::draw(
                &mut src,
                Point::new(28.0, 98.0),
                "for each paragraph and picks a WCAG-safe ink.",
                &b_spec,
                ink,
                Transform::identity(),
            );
            dwrite::draw(
                &mut src,
                Point::new(28.0, 144.0),
                "Binary-search font sizing keeps translated text",
                &b_spec,
                ink,
                Transform::identity(),
            );
            dwrite::draw(
                &mut src,
                Point::new(28.0, 168.0),
                "crisp, legible, and neatly inside every box.",
                &b_spec,
                ink,
                Transform::identity(),
            );
            dwrite::draw(
                &mut src,
                Point::new(38.0, 240.0),
                "Tip: Toggle Original / Translated instantly",
                &s_spec,
                ink,
                Transform::identity(),
            );
            dwrite::draw(
                &mut src,
                Point::new(38.0, 266.0),
                "with a single click and zero extra API calls.",
                &s_spec,
                ink,
                Transform::identity(),
            );

            let lines = vec![
                mk_line("Native In-Place Translation", [26.0, 24.0, 380.0, 56.0]),
                mk_line(
                    "Loupe samples the surrounding background color",
                    [26.0, 72.0, 424.0, 94.0],
                ),
                mk_line(
                    "for each paragraph and picks a WCAG-safe ink.",
                    [26.0, 96.0, 424.0, 120.0],
                ),
                mk_line(
                    "Binary-search font sizing keeps translated text",
                    [26.0, 142.0, 424.0, 164.0],
                ),
                mk_line(
                    "crisp, legible, and neatly inside every box.",
                    [26.0, 166.0, 424.0, 190.0],
                ),
                mk_line(
                    "Tip: Toggle Original / Translated instantly",
                    [36.0, 238.0, 418.0, 260.0],
                ),
                mk_line(
                    "with a single click and zero extra API calls.",
                    [36.0, 264.0, 418.0, 290.0],
                ),
            ];
            let doc = reconstruct(lines, vec![], "PP-OCRv5".into(), 14, panel_w, panel_h);
            assert_eq!(doc.paragraphs.len(), 4, "应重建出 4 个独立段落：{:?}", doc.paragraphs);

            let translations = vec![
                (0usize, "原生原位翻译覆盖层".to_string()),
                (
                    1,
                    "Loupe 会自动采样每个段落边缘的真实底色，并按 WCAG 对比度挑选清晰易读的文字颜色。".to_string(),
                ),
                (
                    2,
                    "二分字号排版让译文自然贴合原有段落区域，清晰锐利且绝不越界重叠。".to_string(),
                ),
                (
                    3,
                    "提示：点击「原文 / 译文」胶囊即可零开销秒切对照，无需重复请求接口。".to_string(),
                ),
            ];

            let translated = render_inplace_overlay(&src, &doc, &translations, is_dark);

            let mut sheet = Pixmap::new(sheet_w, sheet_h).unwrap();
            sheet.fill(Color::from_rgba8(mat_bg[0], mat_bg[1], mat_bg[2], 255));
            let label_spec = FontSpec::ui_medium(14.0);
            dwrite::draw(
                &mut sheet,
                Point::new(gap as f32, 16.0),
                "Original (Source OCR)",
                &label_spec,
                ink,
                Transform::identity(),
            );
            dwrite::draw(
                &mut sheet,
                Point::new((panel_w + gap * 2) as f32, 16.0),
                "In-Place Translated Overlay",
                &label_spec,
                ink,
                Transform::identity(),
            );
            sheet.draw_pixmap(
                gap as i32,
                (header_h + gap / 2) as i32,
                src.as_ref(),
                &PixmapPaint::default(),
                Transform::identity(),
                None,
            );
            sheet.draw_pixmap(
                (panel_w + gap * 2) as i32,
                (header_h + gap / 2) as i32,
                translated.as_ref(),
                &PixmapPaint::default(),
                Transform::identity(),
                None,
            );

            let out_path = dir.join(format!("inplace_translate_{name}.png"));
            std::fs::write(&out_path, sheet.encode_png().expect("png")).expect("写入原位翻译验收图");
            eprintln!("已输出 {out_path:?}");
        }
    }
}
