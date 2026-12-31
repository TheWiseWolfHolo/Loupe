// SPDX-License-Identifier: GPL-3.0-only
//! OCR 选字即时矢量标注几何构造与几何逆变换：
//! - 将选中的 `OcrDocument` 字符区间转换为 Loupe 原生矢量 `editor::Object`（荧光笔 / 波浪线 / 下划线 / 删除线）；
//! - 生成的对象 100% 非破坏性，可经 `pin/edit.rs` v2 载荷无损序列化、按 `H` 键切换显隐、按 `Space` 进入编辑复改；
//! - 提供 `inverse_transform_objects` 与 `scale_document`，确保旋转/翻转贴图与缩放文本卡上的标注严丝合缝落回 `clean_raw`。

use crate::editor::{Kind, Object, Point, Style};

use super::OcrDocument;
use super::layout::CharPos;

/// OCR 选字即时标注样式。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TextMarkupKind {
    Highlight,
    WavyUnderline,
    Underline,
    Strikethrough,
}

impl TextMarkupKind {
    /// 全部四种文字标注样式（按工具条展示顺序）。
    pub const ALL: [Self; 4] = [
        Self::Highlight,
        Self::WavyUnderline,
        Self::Underline,
        Self::Strikethrough,
    ];

    /// 中文短标签。
    pub const fn label(self) -> &'static str {
        match self {
            Self::Highlight => "荧光笔",
            Self::WavyUnderline => "波浪线",
            Self::Underline => "下划线",
            Self::Strikethrough => "删除线",
        }
    }

    /// 施加标注后的轻提示文案。
    pub const fn flash_message(self) -> &'static str {
        match self {
            Self::Highlight => "已添加荧光笔标注",
            Self::WavyUnderline => "已添加波浪线",
            Self::Underline => "已添加下划线",
            Self::Strikethrough => "已添加删除线",
        }
    }
}

/// 贴图累计几何变换操作（与 `pin::transform::TransformKind` 一一对应，保持 `ocr` 模块独立可测）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GeoOp {
    RotateCw,
    RotateCcw,
    FlipH,
    FlipV,
}

/// 暖调编辑风荧光笔黄（配合 Multiply 正片叠底混合，不遮挡深色文字）。
const HIGHLIGHT_COLOR: [u8; 4] = [255, 224, 92, 255];
const HIGHLIGHT_OPACITY: f32 = 0.92;
const HIGHLIGHT_CORNER: f32 = 3.0;
const HIGHLIGHT_PAD_X: f32 = 1.5;
const HIGHLIGHT_PAD_Y: f32 = 1.0;

/// Loupe 暖陶土强调色（波浪线与直线下划线）。
const UNDERLINE_COLOR: [u8; 4] = [217, 119, 87, 255];
/// 暖绯红色（删除线）。
const STRIKETHROUGH_COLOR: [u8; 4] = [214, 76, 66, 255];

/// 按选中的 OCR 字符区间构造一组原生矢量标注对象（每条非退化文本行产出 1 个 `Object`）。
pub fn build_markup_objects(doc: &OcrDocument, span: (CharPos, CharPos), kind: TextMarkupKind) -> Vec<Object> {
    let (start, end) = if span.0 <= span.1 { span } else { (span.1, span.0) };
    if start == end || doc.lines.is_empty() {
        return Vec::new();
    }

    let last_line = end.line.min(doc.lines.len().saturating_sub(1));
    if start.line > last_line {
        return Vec::new();
    }

    let mut out = Vec::new();
    for (li, line) in doc
        .lines
        .iter()
        .enumerate()
        .take(last_line.saturating_add(1))
        .skip(start.line)
    {
        let n = line.chars.len();
        let c0 = if li == start.line { start.ch.min(n) } else { 0 };
        let c1 = if li == end.line { end.ch.min(n) } else { n };
        if c0 >= c1 {
            continue;
        }

        let mut x0 = f32::INFINITY;
        let mut y0 = f32::INFINITY;
        let mut x1 = f32::NEG_INFINITY;
        let mut y1 = f32::NEG_INFINITY;
        for ch in &line.chars[c0..c1] {
            let [rx0, ry0, rx1, ry1] = ch.rect;
            if !rx0.is_finite() || !ry0.is_finite() || !rx1.is_finite() || !ry1.is_finite() {
                continue;
            }
            if (rx1 - rx0) <= 0.0 || (ry1 - ry0) < 1.0 {
                continue;
            }
            x0 = x0.min(rx0);
            y0 = y0.min(ry0);
            x1 = x1.max(rx1);
            y1 = y1.max(ry1);
        }

        if !x0.is_finite() || !y0.is_finite() || !x1.is_finite() || !y1.is_finite() {
            continue;
        }
        let line_w = x1 - x0;
        let line_h = y1 - y0;
        if line_w < 1.0 || line_h < 1.0 {
            continue;
        }

        let stroke_w = (line_h * 0.11).clamp(1.8, 3.4);
        let obj = match kind {
            TextMarkupKind::Highlight => Object {
                kind: Kind::Highlight {
                    a: Point::new(x0 - HIGHLIGHT_PAD_X, y0 - HIGHLIGHT_PAD_Y),
                    b: Point::new(x1 + HIGHLIGHT_PAD_X, y1 + HIGHLIGHT_PAD_Y),
                    corner: HIGHLIGHT_CORNER,
                },
                style: Style::new(HIGHLIGHT_COLOR, 2.0).with_opacity(HIGHLIGHT_OPACITY),
            },
            TextMarkupKind::WavyUnderline => Object {
                kind: Kind::Line {
                    from: Point::new(x0, y1 - 0.5),
                    to: Point::new(x1, y1 - 0.5),
                    wavy: true,
                },
                style: Style::new(UNDERLINE_COLOR, stroke_w),
            },
            TextMarkupKind::Underline => Object {
                kind: Kind::Line {
                    from: Point::new(x0, y1 - 0.5),
                    to: Point::new(x1, y1 - 0.5),
                    wavy: false,
                },
                style: Style::new(UNDERLINE_COLOR, stroke_w),
            },
            TextMarkupKind::Strikethrough => {
                let mid_y = y0 + line_h * 0.52;
                Object {
                    kind: Kind::Line {
                        from: Point::new(x0, mid_y),
                        to: Point::new(x1, mid_y),
                        wavy: false,
                    },
                    style: Style::new(STRIKETHROUGH_COLOR, stroke_w),
                }
            }
        };
        out.push(obj);
    }

    out
}

/// 将处于变换后 `raw` 坐标系的标注对象逐级逆变换回 `clean_raw` (`clean_w x clean_h`) 坐标系。
/// 即使贴图在 OCR 之前经过多次 90° 旋转或水平/垂直翻转，逆变换后烘焙再施加 `geo_ops` 仍能像素级精准对齐所选文字。
pub fn inverse_transform_objects(objs: &mut [Object], clean_w: u32, clean_h: u32, geo_ops: &[GeoOp]) {
    if geo_ops.is_empty() || objs.is_empty() || clean_w == 0 || clean_h == 0 {
        return;
    }

    // 前向推导每步操作后的输出画布尺寸 `(dw, dh)`，供逆向还原使用
    let mut step_out_dims: Vec<(f32, f32)> = Vec::with_capacity(geo_ops.len());
    let (mut cur_w, mut cur_h) = (clean_w as f32, clean_h as f32);
    for &op in geo_ops {
        if matches!(op, GeoOp::RotateCw | GeoOp::RotateCcw) {
            std::mem::swap(&mut cur_w, &mut cur_h);
        }
        step_out_dims.push((cur_w, cur_h));
    }

    let inv_point = |mut p: Point| -> Point {
        for (&op, &(dw, dh)) in geo_ops.iter().rev().zip(step_out_dims.iter().rev()) {
            p = inverse_point_step(p, dw, dh, op);
        }
        p
    };

    for obj in objs.iter_mut() {
        match &mut obj.kind {
            Kind::Highlight { a, b, .. } => {
                let pa = inv_point(*a);
                let pb = inv_point(*b);
                *a = Point::new(pa.x.min(pb.x), pa.y.min(pb.y));
                *b = Point::new(pa.x.max(pb.x), pa.y.max(pb.y));
            }
            Kind::Line { from, to, .. } => {
                *from = inv_point(*from);
                *to = inv_point(*to);
            }
            Kind::Rect { a, b, .. }
            | Kind::Blur { a, b, .. }
            | Kind::Glow { a, b, .. }
            | Kind::Ellipse { a, b, .. } => {
                let pa = inv_point(*a);
                let pb = inv_point(*b);
                *a = Point::new(pa.x.min(pb.x), pa.y.min(pb.y));
                *b = Point::new(pa.x.max(pb.x), pa.y.max(pb.y));
            }
            _ => {}
        }
    }
}

/// 单步连续像素坐标逆变换：将输出空间 `[0, dw] x [0, dh]` 的点精确映射回输入空间。
/// 像素 `(ix, iy)` 占据 `[ix, ix+1] x [iy, iy+1]`，中心 `(ix+0.5, iy+0.5)` 与 `pin::transform` 整数像素重排严格一致。
fn inverse_point_step(p: Point, dw: f32, dh: f32, op: GeoOp) -> Point {
    match op {
        // 前向 RotateCw: (x, y) -> (h - y, x) 其中 dw = h, dh = w
        GeoOp::RotateCw => Point::new(p.y, dw - p.x),
        // 前向 RotateCcw: (x, y) -> (y, w - x) 其中 dw = h, dh = w
        GeoOp::RotateCcw => Point::new(dh - p.y, p.x),
        // 前向 FlipH: (x, y) -> (w - x, y)
        GeoOp::FlipH => Point::new(dw - p.x, p.y),
        // 前向 FlipV: (x, y) -> (x, h - y)
        GeoOp::FlipV => Point::new(p.x, dh - p.y),
    }
}

/// 按比例将 `OcrDocument` 坐标缩放至目标像素尺寸 `(target_w, target_h)`（用于文本贴图转为普通标注贴图时对齐 `raw`）。
pub fn rescale_document(doc: &mut OcrDocument, target_w: u32, target_h: u32) {
    if doc.img_w == 0 || doc.img_h == 0 || target_w == 0 || target_h == 0 {
        return;
    }
    if doc.img_w == target_w && doc.img_h == target_h {
        return;
    }
    let sx = target_w as f32 / doc.img_w as f32;
    let sy = target_h as f32 / doc.img_h as f32;
    for line in &mut doc.lines {
        line.bbox = [
            line.bbox[0] * sx,
            line.bbox[1] * sy,
            line.bbox[2] * sx,
            line.bbox[3] * sy,
        ];
        for pt in &mut line.quad {
            pt[0] *= sx;
            pt[1] *= sy;
        }
        for ch in &mut line.chars {
            ch.rect = [ch.rect[0] * sx, ch.rect[1] * sy, ch.rect[2] * sx, ch.rect[3] * sy];
        }
    }
    for para in &mut doc.paragraphs {
        para.bbox = [
            para.bbox[0] * sx,
            para.bbox[1] * sy,
            para.bbox[2] * sx,
            para.bbox[3] * sy,
        ];
    }
    doc.img_w = target_w;
    doc.img_h = target_h;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ocr::layout::reconstruct;
    use crate::ocr::rapid::build_char_boxes_weighted;
    use crate::ocr::select::{BarButton, OcrView};
    use crate::ocr::{CharBox, OcrLine, OcrOutcome, select_draw};
    use crate::overlay::geometry::SelRect;
    use crate::overlay::shape::rounded_rect;
    use crate::overlay::ui::Ui;
    use crate::render::text::{self as dwrite, FontSpec};
    use tiny_skia::{Color, Pixmap, Transform};

    fn make_line(text: &str, bbox: [f32; 4]) -> OcrLine {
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

    fn forward_point(p: Point, w: f32, h: f32, op: GeoOp) -> (Point, f32, f32) {
        match op {
            GeoOp::RotateCw => (Point::new(h - p.y, p.x), h, w),
            GeoOp::RotateCcw => (Point::new(p.y, w - p.x), h, w),
            GeoOp::FlipH => (Point::new(w - p.x, p.y), w, h),
            GeoOp::FlipV => (Point::new(p.x, h - p.y), w, h),
        }
    }

    fn apply_geo_ops_pixmap(src: &Pixmap, ops: &[GeoOp]) -> Pixmap {
        let mut cur = src.clone();
        for &op in ops {
            let (w, h) = (cur.width() as usize, cur.height() as usize);
            let s = cur.data();
            let (nw, nh, out) = match op {
                GeoOp::RotateCw => {
                    let mut out = vec![0u8; w * h * 4];
                    for y in 0..h {
                        for x in 0..w {
                            let so = (y * w + x) * 4;
                            let doff = (x * h + (h - 1 - y)) * 4;
                            out[doff..doff + 4].copy_from_slice(&s[so..so + 4]);
                        }
                    }
                    (h as u32, w as u32, out)
                }
                GeoOp::RotateCcw => {
                    let mut out = vec![0u8; w * h * 4];
                    for y in 0..h {
                        for x in 0..w {
                            let so = (y * w + x) * 4;
                            let doff = ((w - 1 - x) * h + y) * 4;
                            out[doff..doff + 4].copy_from_slice(&s[so..so + 4]);
                        }
                    }
                    (h as u32, w as u32, out)
                }
                GeoOp::FlipH => {
                    let mut out = vec![0u8; w * h * 4];
                    for y in 0..h {
                        for x in 0..w {
                            let so = (y * w + x) * 4;
                            let doff = (y * w + (w - 1 - x)) * 4;
                            out[doff..doff + 4].copy_from_slice(&s[so..so + 4]);
                        }
                    }
                    (w as u32, h as u32, out)
                }
                GeoOp::FlipV => {
                    let mut out = vec![0u8; w * h * 4];
                    for y in 0..h {
                        let so = y * w * 4;
                        let doff = (h - 1 - y) * w * 4;
                        out[doff..doff + w * 4].copy_from_slice(&s[so..so + w * 4]);
                    }
                    (w as u32, h as u32, out)
                }
            };
            cur = Pixmap::from_vec(out, tiny_skia::IntSize::from_wh(nw, nh).unwrap()).unwrap();
        }
        cur
    }

    #[test]
    fn single_and_multi_line_all_four_markup_kinds() {
        let doc = reconstruct(
            vec![
                make_line("第一行测试文字", [20.0, 20.0, 200.0, 44.0]),
                make_line("第二行Loupe标注", [20.0, 56.0, 230.0, 80.0]),
            ],
            vec![],
            "PP-OCRv5".into(),
            12,
            300,
            120,
        );

        // 单行局部选区（第 0 行 ch 1..4）
        let span_single = (CharPos { line: 0, ch: 1 }, CharPos { line: 0, ch: 4 });
        let exp_x0 = doc.lines[0].chars[1].rect[0];
        let exp_x1 = doc.lines[0].chars[3].rect[2];

        let hl = build_markup_objects(&doc, span_single, TextMarkupKind::Highlight);
        assert_eq!(hl.len(), 1);
        assert_eq!(hl[0].style.color, [255, 224, 92, 255]);
        assert!((hl[0].style.opacity - 0.92).abs() < 1e-5);
        match hl[0].kind {
            Kind::Highlight { a, b, corner } => {
                assert!((a.x - (exp_x0 - 1.5)).abs() < 1e-4);
                assert!((a.y - 19.0).abs() < 1e-4);
                assert!((b.x - (exp_x1 + 1.5)).abs() < 1e-4);
                assert!((b.y - 45.0).abs() < 1e-4);
                assert!((corner - 3.0).abs() < 1e-4);
            }
            ref other => panic!("期望 Highlight，实际 {other:?}"),
        }

        let wavy = build_markup_objects(&doc, span_single, TextMarkupKind::WavyUnderline);
        assert_eq!(wavy.len(), 1);
        assert_eq!(wavy[0].style.color, [217, 119, 87, 255]);
        let exp_w = (24.0f32 * 0.11).clamp(1.8, 3.4);
        assert!((wavy[0].style.width - exp_w).abs() < 1e-4);
        match wavy[0].kind {
            Kind::Line { from, to, wavy: w } => {
                assert!(w);
                assert!((from.x - exp_x0).abs() < 1e-4);
                assert!((to.x - exp_x1).abs() < 1e-4);
                assert!((from.y - 43.5).abs() < 1e-4);
                assert!((to.y - 43.5).abs() < 1e-4);
            }
            ref other => panic!("期望 Wavy Line，实际 {other:?}"),
        }

        let under = build_markup_objects(&doc, span_single, TextMarkupKind::Underline);
        assert_eq!(under.len(), 1);
        assert_eq!(under[0].style.color, [217, 119, 87, 255]);
        assert!(matches!(under[0].kind, Kind::Line { wavy: false, .. }));

        let strike = build_markup_objects(&doc, span_single, TextMarkupKind::Strikethrough);
        assert_eq!(strike.len(), 1);
        assert_eq!(strike[0].style.color, [214, 76, 66, 255]);
        match strike[0].kind {
            Kind::Line { from, to, wavy: w } => {
                assert!(!w);
                let expected_y = 20.0 + (44.0 - 20.0) * 0.52;
                assert!((from.y - expected_y).abs() < 1e-4);
                assert!((to.y - expected_y).abs() < 1e-4);
            }
            ref other => panic!("期望 Strikethrough Line，实际 {other:?}"),
        }

        // 高纵坐标行（超长贴图底部 y=1200..1224）：删除线必须严格落在行内 52% 字腹位置，不随 y 偏移
        let tall_doc = reconstruct(
            vec![make_line("超长图删除线居中", [20.0, 1200.0, 220.0, 1224.0])],
            vec![],
            "PP-OCRv5".into(),
            8,
            300,
            1600,
        );
        let tall_strike = build_markup_objects(
            &tall_doc,
            (CharPos { line: 0, ch: 0 }, CharPos { line: 0, ch: 8 }),
            TextMarkupKind::Strikethrough,
        );
        assert_eq!(tall_strike.len(), 1);
        match tall_strike[0].kind {
            Kind::Line { from, to, .. } => {
                let expected_y = 1200.0 + 24.0 * 0.52;
                assert!((from.y - expected_y).abs() < 1e-4, "高 Y 删除线偏离：{from:?}");
                assert!((to.y - expected_y).abs() < 1e-4, "高 Y 删除线偏离：{to:?}");
            }
            ref other => panic!("期望 Line，实际 {other:?}"),
        }

        // 多行跨行选区（含反序传入也能自动归一化）：应产出 2 个独立对象
        let span_multi = (CharPos { line: 1, ch: 5 }, CharPos { line: 0, ch: 2 });
        for kind in TextMarkupKind::ALL {
            let objs = build_markup_objects(&doc, span_multi, kind);
            assert_eq!(objs.len(), 2, "{kind:?} 跨 2 行应生成 2 个对象");
        }

        // 中文标签完整性校验
        assert_eq!(TextMarkupKind::Highlight.label(), "荧光笔");
        assert_eq!(TextMarkupKind::WavyUnderline.label(), "波浪线");
        assert_eq!(TextMarkupKind::Underline.label(), "下划线");
        assert_eq!(TextMarkupKind::Strikethrough.label(), "删除线");
    }

    #[test]
    fn degenerate_and_empty_spans_return_empty_safely() {
        let mut line = make_line("ab", [10.0, 10.0, 10.4, 24.0]);
        line.chars = vec![
            CharBox {
                byte_start: 0,
                byte_end: 1,
                rect: [10.0, 10.0, 10.2, 24.0],
            },
            CharBox {
                byte_start: 1,
                byte_end: 2,
                rect: [10.2, 10.0, 10.4, 24.0],
            },
        ];
        let zero_line = OcrLine {
            text: "溢出".into(),
            quad: [[0.0, 50.0]; 4],
            bbox: [0.0, 50.0, 0.0, 50.0],
            chars: vec![CharBox {
                byte_start: 0,
                byte_end: 6,
                rect: [0.0, 50.0, 0.0, 50.0],
            }],
            score: 1.0,
            same_row_as_prev: false,
            row_gap_px: 0.0,
            paragraph: 1,
        };
        let doc = reconstruct(vec![line, zero_line], vec![], "test".into(), 1, 100, 100);

        // 空选区（start == end）
        let p = CharPos { line: 0, ch: 1 };
        assert!(build_markup_objects(&doc, (p, p), TextMarkupKind::Highlight).is_empty());

        // 退化小于 1px 的矩形与零面积溢出盒均应被安全跳过
        assert!(
            build_markup_objects(
                &doc,
                (CharPos { line: 0, ch: 0 }, CharPos { line: 1, ch: 1 }),
                TextMarkupKind::Highlight
            )
            .is_empty()
        );

        // 越界行号不 panic
        assert!(
            build_markup_objects(
                &doc,
                (CharPos { line: 9, ch: 0 }, CharPos { line: 10, ch: 3 }),
                TextMarkupKind::Underline
            )
            .is_empty()
        );
    }

    #[test]
    fn inverse_transform_roundtrip_is_pixel_exact_for_all_rotations_and_flips() {
        let (clean_w, clean_h) = (200u32, 120u32);
        let sequences: &[&[GeoOp]] = &[
            &[GeoOp::RotateCw],
            &[GeoOp::RotateCcw],
            &[GeoOp::FlipH],
            &[GeoOp::FlipV],
            &[GeoOp::RotateCw, GeoOp::FlipH],
            &[GeoOp::RotateCcw, GeoOp::FlipV, GeoOp::RotateCw],
            &[GeoOp::FlipH, GeoOp::RotateCw, GeoOp::RotateCw, GeoOp::FlipV],
        ];

        for ops in sequences {
            // 先求经过 ops 后画布尺寸，构造该空间里的 OCR 选区并转为标注对象
            let (mut rw, mut rh) = (clean_w as f32, clean_h as f32);
            for &op in *ops {
                if matches!(op, GeoOp::RotateCw | GeoOp::RotateCcw) {
                    std::mem::swap(&mut rw, &mut rh);
                }
            }
            let target_box = [20.0f32, 24.0, (rw - 24.0).max(50.0), 44.0];
            let doc = reconstruct(
                vec![make_line("旋转标注测试", target_box)],
                vec![],
                "test".into(),
                5,
                rw as u32,
                rh as u32,
            );
            let span = (CharPos { line: 0, ch: 0 }, CharPos { line: 0, ch: 6 });

            // 1) 几何精确逆变换再正变换验证
            let mut line_objs = build_markup_objects(&doc, span, TextMarkupKind::Underline);
            let orig_line = line_objs[0].clone();
            inverse_transform_objects(&mut line_objs, clean_w, clean_h, ops);

            let Kind::Line { from, to, .. } = line_objs[0].kind else {
                panic!("应为 Line");
            };
            let (mut f_fwd, mut fw, mut fh) = (from, clean_w as f32, clean_h as f32);
            let mut t_fwd = to;
            for &op in *ops {
                let (nf, nw, nh) = forward_point(f_fwd, fw, fh, op);
                let (nt, _, _) = forward_point(t_fwd, fw, fh, op);
                f_fwd = nf;
                t_fwd = nt;
                fw = nw;
                fh = nh;
            }
            let Kind::Line {
                from: exp_f, to: exp_t, ..
            } = orig_line.kind
            else {
                unreachable!()
            };
            assert!(
                (f_fwd.x - exp_f.x).abs() < 1e-3 && (f_fwd.y - exp_f.y).abs() < 1e-3,
                "{ops:?} from 往返偏差：{f_fwd:?} vs {exp_f:?}"
            );
            assert!(
                (t_fwd.x - exp_t.x).abs() < 1e-3 && (t_fwd.y - exp_t.y).abs() < 1e-3,
                "{ops:?} to 往返偏差：{t_fwd:?} vs {exp_t:?}"
            );

            // 2) 像素级端到端验证：在 clean_raw 上烘焙逆变换后的 Highlight，再按 ops 重排像素，
            //    目标文字中心像素必须被染黄，目标外远离处必须保持纯白。
            let mut hl_objs = build_markup_objects(&doc, span, TextMarkupKind::Highlight);
            inverse_transform_objects(&mut hl_objs, clean_w, clean_h, ops);
            let mut clean = Pixmap::new(clean_w, clean_h).unwrap();
            clean.fill(Color::from_rgba8(255, 255, 255, 255));
            crate::render::bake_objects(&mut clean, &hl_objs, (0, 0));
            let final_pm = apply_geo_ops_pixmap(&clean, ops);

            let cx = ((target_box[0] + target_box[2]) * 0.5).floor() as u32;
            let cy = ((target_box[1] + target_box[3]) * 0.5).floor() as u32;
            let mid = final_pm.pixel(cx, cy).unwrap();
            assert!(
                mid.blue() < 190 && mid.red() > 240,
                "{ops:?} 变换后中心 ({cx},{cy}) 应落满荧光笔黄：got={mid:?}"
            );
            let outside = final_pm.pixel(4, final_pm.height() - 4).unwrap();
            assert_eq!(
                (outside.red(), outside.green(), outside.blue()),
                (255, 255, 255),
                "{ops:?} 选区外应保持纯白"
            );
        }
    }

    #[test]
    fn rescale_document_maps_text_card_coords_back_to_raw() {
        let mut doc = reconstruct(
            vec![make_line("缩放文本", [40.0, 20.0, 240.0, 68.0])],
            vec![],
            "text".into(),
            0,
            400,
            200,
        );
        rescale_document(&mut doc, 200, 100);
        assert_eq!((doc.img_w, doc.img_h), (200, 100));
        assert!((doc.lines[0].bbox[0] - 20.0).abs() < 1e-4);
        assert!((doc.lines[0].bbox[1] - 10.0).abs() < 1e-4);
        assert!((doc.lines[0].bbox[2] - 120.0).abs() < 1e-4);
        assert!((doc.lines[0].bbox[3] - 34.0).abs() < 1e-4);
    }

    /// 视觉验收：`cargo test ocr_text_markup_visual_dump -- --ignored --nocapture`
    /// 输出 `%TEMP%\loupe-visual-qa\ocr_markup_light.png` 与 `ocr_markup_dark.png`，
    /// 完整呈现 4 种即时矢量文字标注（荧光笔 / 波浪线 / 下划线 / 删除线）以及显式与静默双模式 OCR 浮动条图标按钮。
    #[test]
    #[ignore]
    fn ocr_text_markup_visual_dump() {
        let _g = crate::ocr::select::OCR_GLOBAL_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::settings::tuning::set(crate::settings::tuning::Tuning::default());
        crate::translate::set_config(&crate::translate::TranslateConfig {
            model: "gpt-4o-mini".into(),
            ..Default::default()
        });
        crate::translate::set_cloud_ocr_config(&crate::translate::CloudOcrConfig::default());

        let dir = std::env::temp_dir().join("loupe-visual-qa");
        std::fs::create_dir_all(&dir).expect("创建视觉验收目录");

        let ui = Ui::from_dpi(96);
        let sheet_w = 760u32;
        let sheet_h = 470u32;

        for (tname, theme) in [
            ("light", crate::theme::Theme::Light),
            ("dark", crate::theme::Theme::Dark),
        ] {
            let p = crate::theme::palette(theme);
            let mut sheet = Pixmap::new(sheet_w, sheet_h).expect("画布");
            let mat = match theme {
                crate::theme::Theme::Light => Color::from_rgba8(232, 228, 220, 255),
                crate::theme::Theme::Dark => Color::from_rgba8(20, 20, 19, 255),
            };
            sheet.fill(mat);

            let card_rect = SelRect {
                x: 32,
                y: 26,
                w: 696,
                h: 312,
            };
            let mut card = Pixmap::new(card_rect.w as u32, card_rect.h as u32).expect("卡片画布");
            card.fill(Color::from_rgba8(p.bg[0], p.bg[1], p.bg[2], 255));

            let h_spec = FontSpec::display(20.0);
            let b_spec = FontSpec::ui(16.0);
            let line_texts = [
                ("Loupe v0.20.0 OCR 选字即时标注", &h_spec, 26.0f32),
                ("荧光笔高亮：暖黄正片叠底，保留文字锐利清晰对比度。", &b_spec, 76.0),
                ("波浪线标注：暖陶土正弦波纹，精准贴合选中文本基线。", &b_spec, 120.0),
                ("直线下划线：适合术语摘录与重点标记，支持 H 键隐藏。", &b_spec, 164.0),
                ("删除线标注：绯红中线贯通字腹，Space 编辑无损调整。", &b_spec, 208.0),
                ("拖选当前文字：一键使用下方 4 枚图标按钮施加矢量标注。", &b_spec, 254.0),
            ];

            let mut ocr_lines = Vec::new();
            for (text, spec, y) in line_texts {
                let (tw, th) = dwrite::measure(text, spec);
                dwrite::draw(
                    &mut card,
                    Point::new(28.0, y),
                    text,
                    spec,
                    p.text,
                    Transform::identity(),
                );
                let bbox = [28.0, y, 28.0 + tw, y + th];
                ocr_lines.push(make_line(text, bbox));
            }

            let doc = reconstruct(
                ocr_lines,
                vec![],
                "PP-OCRv5".into(),
                14,
                card_rect.w as u32,
                card_rect.h as u32,
            );

            // 对第 1..4 行分别施加 4 种原生矢量文字标注并烘焙到卡片
            let mut markups = Vec::new();
            for (li, kind) in [
                (1usize, TextMarkupKind::Highlight),
                (2usize, TextMarkupKind::WavyUnderline),
                (3usize, TextMarkupKind::Underline),
                (4usize, TextMarkupKind::Strikethrough),
            ] {
                let end_ch = doc.lines[li].chars.len();
                let span = (CharPos { line: li, ch: 6 }, CharPos { line: li, ch: end_ch });
                markups.extend(build_markup_objects(&doc, span, kind));
            }
            crate::render::bake_objects(&mut card, &markups, (0, 0));

            // 将卡片绘入总画布并画 1px 外框
            sheet.draw_pixmap(
                card_rect.x,
                card_rect.y,
                card.as_ref(),
                &tiny_skia::PixmapPaint::default(),
                Transform::identity(),
                None,
            );
            rounded_rect(
                &mut sheet,
                SelRect {
                    x: card_rect.x - 1,
                    y: card_rect.y - 1,
                    w: card_rect.w + 2,
                    h: card_rect.h + 2,
                },
                2.0,
                [0, 0, 0, 0],
                Some(p.border),
            );

            // 显式 OCR 态：拖选第 5 行文字，弹出含 4 枚标注图标的浮动操作条（悬停波浪线示意）
            let mut view = OcrView::loading();
            view.apply_outcome(OcrOutcome::Ready(doc.clone()));
            view.anchor = Some(CharPos { line: 5, ch: 7 });
            view.cursor = Some(CharPos {
                line: 5,
                ch: doc.lines[5].chars.len(),
            });
            view.hover_btn = Some(BarButton::MarkupWavy);
            view.layout_bar(card_rect, sheet_w as i32, sheet_h as i32, ui);
            select_draw::render(
                &mut sheet,
                &view,
                card_rect,
                (card_rect.x as f32, card_rect.y as f32),
                1.0,
                p,
                ui,
            );

            // 底部附加静默直选态浮动条预览（拖选文本后浮现：[复制] | [4 枚标注图标] | [×]）
            let mut quiet_view = OcrView::loading_quiet();
            quiet_view.apply_outcome(OcrOutcome::Ready(doc));
            quiet_view.anchor = Some(CharPos { line: 5, ch: 0 });
            quiet_view.cursor = Some(CharPos { line: 5, ch: 6 });
            quiet_view.hover_btn = Some(BarButton::MarkupHighlight);
            let quiet_host = SelRect {
                x: 32,
                y: 386,
                w: 696,
                h: 24,
            };
            let quiet_vp = SelRect {
                x: 0,
                y: 380,
                w: sheet_w as i32,
                h: 86,
            };
            quiet_view.layout_bar_in_viewport(quiet_host, quiet_vp, ui);
            if let Some(qbar) = quiet_view.bar_rect {
                let lbl_spec = FontSpec::mono(11.0);
                dwrite::draw(
                    &mut sheet,
                    Point::new(36.0, qbar.y as f32 + 9.0),
                    "静默直选态浮动条:",
                    &lbl_spec,
                    p.text_dim,
                    Transform::identity(),
                );
                select_draw::render(
                    &mut sheet,
                    &quiet_view,
                    SelRect { x: 0, y: 0, w: 0, h: 0 },
                    (0.0, 0.0),
                    1.0,
                    p,
                    ui,
                );
            }

            let path = dir.join(format!("ocr_markup_{tname}.png"));
            std::fs::write(&path, sheet.encode_png().expect("png")).expect("写入标注视觉图");
            eprintln!("已输出 {path:?}");
        }

        crate::settings::tuning::set(crate::settings::tuning::Tuning::default());
        crate::translate::set_config(&crate::translate::TranslateConfig::default());
        crate::translate::set_cloud_ocr_config(&crate::translate::CloudOcrConfig::default());
    }
}
