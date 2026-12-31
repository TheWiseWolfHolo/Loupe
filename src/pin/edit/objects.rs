// SPDX-License-Identifier: GPL-3.0-only
use super::*;

impl ObjectDto {
    pub(super) fn from_object(obj: &Object) -> Self {
        let style = StyleDto {
            color: obj.style.color,
            gradient: obj.style.gradient.map(|g| g.stops),
            width: finite_f32(obj.style.width),
            line: obj.style.line,
            arrow: obj.style.arrow,
            glow_opacity: obj.style.glow_opacity,
            opacity: finite_f32(obj.style.opacity),
        };
        let kind = match &obj.kind {
            Kind::Rect { a, b, radius, filled } => KindDto::Rect {
                a: finite_pt(*a),
                b: finite_pt(*b),
                radius: finite_f32(*radius),
                filled: *filled,
            },
            Kind::Arrow { from, c1, c2, to } => KindDto::Arrow {
                from: finite_pt(*from),
                c1: finite_pt(*c1),
                c2: finite_pt(*c2),
                to: finite_pt(*to),
            },
            Kind::Text {
                pos,
                text,
                font_size,
                font_family,
                bold,
                italic,
                card_bg,
                outlined,
                size,
            } => KindDto::Text {
                pos: finite_pt(*pos),
                text: text.to_string(),
                font_size: finite_f32(*font_size),
                font_family: font_family.to_string(),
                bold: *bold,
                italic: *italic,
                card_bg: *card_bg,
                outlined: *outlined,
                size: (finite_f32(size.0), finite_f32(size.1)),
            },
            Kind::Highlight { a, b, corner } => KindDto::Highlight {
                a: finite_pt(*a),
                b: finite_pt(*b),
                corner: finite_f32(*corner),
            },
            Kind::HighlightBrush { pts, width } => KindDto::HighlightBrush {
                pts: pts.iter().map(|p| finite_pt(*p)).collect(),
                width: finite_f32(*width),
            },
            Kind::Blur {
                a,
                b,
                radius,
                corner,
                mode,
            } => KindDto::Blur {
                a: finite_pt(*a),
                b: finite_pt(*b),
                radius: finite_f32(*radius),
                corner: finite_f32(*corner),
                mode: (*mode).into(),
            },
            Kind::Glow { a, b, corner } => KindDto::Glow {
                a: finite_pt(*a),
                b: finite_pt(*b),
                corner: finite_f32(*corner),
            },
            Kind::Number {
                center,
                tip,
                mark,
                font_size,
                radius,
                style,
                format,
            } => KindDto::Number {
                center: finite_pt(*center),
                tip: finite_pt(*tip),
                mark: (*mark).into(),
                font_size: finite_f32(*font_size),
                radius: finite_f32(*radius),
                style: (*style).into(),
                format: (*format).into(),
            },
            Kind::Line { from, to, wavy } => KindDto::Line {
                from: finite_pt(*from),
                to: finite_pt(*to),
                wavy: *wavy,
            },
            Kind::Polyline { pts, arrow } => KindDto::Polyline {
                pts: pts.iter().map(|p| finite_pt(*p)).collect(),
                arrow: *arrow,
            },
            Kind::Ellipse { a, b, filled } => KindDto::Ellipse {
                a: finite_pt(*a),
                b: finite_pt(*b),
                filled: *filled,
            },
            Kind::Freehand { pts } => KindDto::Freehand {
                pts: pts.iter().map(|p| finite_pt(*p)).collect(),
            },
            Kind::BlurBrush {
                pts,
                brush_size,
                radius,
                mode,
            } => KindDto::BlurBrush {
                pts: pts.iter().map(|p| finite_pt(*p)).collect(),
                brush_size: finite_f32(*brush_size),
                radius: finite_f32(*radius),
                mode: (*mode).into(),
            },
            Kind::Loupe { center, radius, zoom } => KindDto::Loupe {
                center: finite_pt(*center),
                radius: finite_f32(*radius),
                zoom: finite_f32(*zoom),
            },
            Kind::Watermark {
                text,
                tiled,
                anchor,
                opacity,
                font_size,
                outlined,
            } => KindDto::Watermark {
                text: text.to_string(),
                tiled: *tiled,
                anchor: (*anchor).into(),
                opacity: finite_f32(*opacity),
                font_size: finite_f32(*font_size),
                outlined: *outlined,
            },
        };
        Self { kind, style }
    }

    pub(super) fn into_object(self) -> Object {
        let style = Style {
            color: self.style.color,
            gradient: self.style.gradient.map(|stops| Gradient { stops }),
            width: self.style.width,
            line: self.style.line,
            arrow: self.style.arrow,
            glow_opacity: self.style.glow_opacity,
            opacity: self.style.opacity,
        };
        let kind = match self.kind {
            KindDto::Rect { a, b, radius, filled } => Kind::Rect {
                a: to_pt(a),
                b: to_pt(b),
                radius,
                filled,
            },
            KindDto::Arrow { from, c1, c2, to } => Kind::Arrow {
                from: to_pt(from),
                c1: to_pt(c1),
                c2: to_pt(c2),
                to: to_pt(to),
            },
            KindDto::Text {
                pos,
                text,
                font_size,
                font_family,
                bold,
                italic,
                card_bg,
                outlined,
                size,
            } => Kind::Text {
                pos: to_pt(pos),
                text: Arc::from(text),
                font_size,
                font_family: Arc::from(font_family),
                bold,
                italic,
                card_bg,
                outlined,
                size,
            },
            KindDto::Highlight { a, b, corner } => Kind::Highlight {
                a: to_pt(a),
                b: to_pt(b),
                corner,
            },
            KindDto::HighlightBrush { pts, width } => Kind::HighlightBrush {
                pts: Arc::new(pts.into_iter().map(to_pt).collect()),
                width,
            },
            KindDto::Blur {
                a,
                b,
                radius,
                corner,
                mode,
            } => Kind::Blur {
                a: to_pt(a),
                b: to_pt(b),
                radius,
                corner,
                mode: mode.into(),
            },
            KindDto::Glow { a, b, corner } => Kind::Glow {
                a: to_pt(a),
                b: to_pt(b),
                corner,
            },
            KindDto::Number {
                center,
                tip,
                mark,
                font_size,
                radius,
                style,
                format,
            } => Kind::Number {
                center: to_pt(center),
                tip: to_pt(tip),
                mark: mark.into(),
                font_size,
                radius,
                style: style.into(),
                format: format.into(),
            },
            KindDto::Line { from, to, wavy } => Kind::Line {
                from: to_pt(from),
                to: to_pt(to),
                wavy,
            },
            KindDto::Polyline { pts, arrow } => Kind::Polyline {
                pts: Arc::new(pts.into_iter().map(to_pt).collect()),
                arrow,
            },
            KindDto::Ellipse { a, b, filled } => Kind::Ellipse {
                a: to_pt(a),
                b: to_pt(b),
                filled,
            },
            KindDto::Freehand { pts } => Kind::Freehand {
                pts: Arc::new(pts.into_iter().map(to_pt).collect()),
            },
            KindDto::BlurBrush {
                pts,
                brush_size,
                radius,
                mode,
            } => Kind::BlurBrush {
                pts: Arc::new(pts.into_iter().map(to_pt).collect()),
                brush_size,
                radius,
                mode: mode.into(),
            },
            KindDto::Loupe { center, radius, zoom } => Kind::Loupe {
                center: to_pt(center),
                radius,
                zoom,
            },
            KindDto::Watermark {
                text,
                tiled,
                anchor,
                opacity,
                font_size,
                outlined,
            } => Kind::Watermark {
                text: Arc::from(text),
                tiled,
                anchor: anchor.into(),
                opacity,
                font_size,
                outlined,
            },
        };
        Object { kind, style }
    }
}
