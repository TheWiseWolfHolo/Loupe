// SPDX-License-Identifier: GPL-3.0-only
//! 极简 SVG 解析（UI 图标专用）：处理 `assets/icons/ui/` 下的受控双层光学矢量格式。
//! 支持 `<path d>`（`M L H V C S Q T A Z`，绝对与相对命令）、`fill-rule="evenodd"`、
//! `opacity` / `fill-opacity` / `stroke-opacity`、`data-layer="tone"`（双色玻璃内填层）
//! 以及精密描边（`stroke="currentColor"`、`stroke-width`、`stroke-linecap`、`stroke-linejoin`）。

mod arc;
mod lex;

use tiny_skia::{FillRule, LineCap, LineJoin, Path, PathBuilder};

use arc::arc_to;
use lex::Lexer;

/// 单条路径的绘制方式：填充或圆角精密描边。
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum DrawMode {
    Fill(FillRule),
    Stroke { width: f32, cap: LineCap, join: LineJoin },
}

/// 路径语义层级（SF Symbols Hierarchical / Duotone 原生双层结构）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LayerRole {
    /// 玻璃内填层（先绘，位于主轮廓下方，提供半透明光学厚度，随交互态动态提亮）。
    Tone,
    /// 主轮廓或实心前景点缀层（后绘，始终保持锐利边缘）。
    Primary,
}

/// 解析后的单条绘制节点。
#[derive(Clone, Debug)]
pub struct SvgPath {
    pub path: Path,
    pub mode: DrawMode,
    pub base_opacity: f32,
    pub role: LayerRole,
}

/// 一个图标：若干带层级的路径与合并后的包围盒（viewBox 单位，描边已外扩半线宽）。
pub struct SvgIcon {
    pub paths: Vec<SvgPath>,
    /// `[x0, y0, x1, y1]`
    #[cfg_attr(not(test), allow(dead_code))]
    pub bounds: [f32; 4],
}

/// 解析 SVG 文档，返回路径列表与包围盒。无有效 path 时返回单位包围盒。
pub fn parse(src: &str) -> SvgIcon {
    let mut paths: Vec<SvgPath> = Vec::new();
    let mut rest = src;
    while let Some(at) = rest.find("<path") {
        let tail = &rest[at..];
        let end = tail
            .find("/>")
            .map_or_else(|| tail.find('>').map_or(tail.len(), |i| i + 1), |i| i + 2);
        let tag = &tail[..end];
        rest = &tail[end..];
        let has_stroke = attr(tag, "stroke") == Some("currentColor");
        let has_fill = match attr(tag, "fill") {
            Some("none") => false,
            Some("currentColor") => true,
            None => !has_stroke,
            Some(_) => false,
        };
        if !has_fill && !has_stroke {
            continue;
        }
        let Some(d) = attr(tag, "d") else { continue };
        let Some(path) = build_path(d) else { continue };
        let base_op = parse_opacity(attr(tag, "opacity"), 1.0);
        let explicit_tone = attr(tag, "data-layer") == Some("tone");

        if has_fill {
            let fill_op = (base_op * parse_opacity(attr(tag, "fill-opacity"), 1.0)).clamp(0.0, 1.0);
            let rule = if tag.contains("fill-rule=\"evenodd\"") {
                FillRule::EvenOdd
            } else {
                FillRule::Winding
            };
            let role = if explicit_tone || fill_op < 0.99 {
                LayerRole::Tone
            } else {
                LayerRole::Primary
            };
            if has_stroke {
                paths.push(SvgPath {
                    path: path.clone(),
                    mode: DrawMode::Fill(rule),
                    base_opacity: fill_op,
                    role,
                });
            } else {
                paths.push(SvgPath {
                    path,
                    mode: DrawMode::Fill(rule),
                    base_opacity: fill_op,
                    role,
                });
                continue;
            }
        }
        if has_stroke {
            let stroke_op = (base_op * parse_opacity(attr(tag, "stroke-opacity"), 1.0)).clamp(0.0, 1.0);
            let width = attr(tag, "stroke-width")
                .and_then(|s| s.parse::<f32>().ok())
                .filter(|w| w.is_finite() && *w > 0.0)
                .unwrap_or(1.65);
            let cap = match attr(tag, "stroke-linecap") {
                Some("butt") => LineCap::Butt,
                Some("square") => LineCap::Square,
                _ => LineCap::Round,
            };
            let join = match attr(tag, "stroke-linejoin") {
                Some("miter") => LineJoin::Miter,
                Some("bevel") => LineJoin::Bevel,
                _ => LineJoin::Round,
            };
            let role = if explicit_tone && !has_fill {
                LayerRole::Tone
            } else {
                LayerRole::Primary
            };
            paths.push(SvgPath {
                path,
                mode: DrawMode::Stroke { width, cap, join },
                base_opacity: stroke_op,
                role,
            });
        }
    }

    let mut b = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
    for node in &paths {
        let r = node.path.bounds();
        let pad = match node.mode {
            DrawMode::Fill(_) => 0.0,
            DrawMode::Stroke { width, .. } => width * 0.5,
        };
        b[0] = b[0].min(r.left() - pad);
        b[1] = b[1].min(r.top() - pad);
        b[2] = b[2].max(r.right() + pad);
        b[3] = b[3].max(r.bottom() + pad);
    }
    if !b[0].is_finite() || !b[2].is_finite() {
        b = [0.0, 0.0, 1.0, 1.0];
    }
    SvgIcon { paths, bounds: b }
}

fn parse_opacity(raw: Option<&str>, default: f32) -> f32 {
    raw.and_then(|s| s.parse::<f32>().ok())
        .filter(|v| v.is_finite())
        .map(|v| v.clamp(0.0, 1.0))
        .unwrap_or(default)
}

/// 取标签内某个属性的原始值（要求属性名前为空白或标签起始，避免 `id=` 误匹配 `d=`）。
fn attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let pat = format!("{name}=\"");
    let mut off = 0;
    while let Some(pos) = tag[off..].find(&pat) {
        let abs = off + pos;
        if abs == 0 || tag.as_bytes()[abs - 1].is_ascii_whitespace() {
            let start = abs + pat.len();
            let end = tag[start..].find('"')? + start;
            return Some(&tag[start..end]);
        }
        off = abs + 1;
    }
    None
}

/// 把 `d` 属性解析成路径；格式异常时返回 None。
fn build_path(d: &str) -> Option<Path> {
    let mut pb = PathBuilder::new();
    let mut lx = Lexer::new(d);
    let (mut x, mut y) = (0.0f32, 0.0f32);
    let (mut sx, mut sy) = (0.0f32, 0.0f32);
    let mut last_cubic: Option<(f32, f32)> = None;
    let mut last_quad: Option<(f32, f32)> = None;
    let mut cmd = 0u8;

    loop {
        if lx.peek_cmd() {
            cmd = lx.take_cmd()?;
        } else if cmd == 0 {
            break;
        }
        let rel = cmd.is_ascii_lowercase();
        let (ox, oy) = if rel { (x, y) } else { (0.0, 0.0) };

        match cmd.to_ascii_uppercase() {
            b'M' => {
                x = lx.num()? + ox;
                y = lx.num()? + oy;
                sx = x;
                sy = y;
                pb.move_to(x, y);
                cmd = if rel { b'l' } else { b'L' };
                last_cubic = None;
                last_quad = None;
            }
            b'L' => {
                x = lx.num()? + ox;
                y = lx.num()? + oy;
                pb.line_to(x, y);
                last_cubic = None;
                last_quad = None;
            }
            b'H' => {
                x = lx.num()? + if rel { x } else { 0.0 };
                pb.line_to(x, y);
                last_cubic = None;
                last_quad = None;
            }
            b'V' => {
                y = lx.num()? + if rel { y } else { 0.0 };
                pb.line_to(x, y);
                last_cubic = None;
                last_quad = None;
            }
            b'C' => {
                let c1 = (lx.num()? + ox, lx.num()? + oy);
                let c2 = (lx.num()? + ox, lx.num()? + oy);
                x = lx.num()? + ox;
                y = lx.num()? + oy;
                pb.cubic_to(c1.0, c1.1, c2.0, c2.1, x, y);
                last_cubic = Some(c2);
                last_quad = None;
            }
            b'S' => {
                let c1 = last_cubic.map_or((x, y), |c| (2.0 * x - c.0, 2.0 * y - c.1));
                let c2 = (lx.num()? + ox, lx.num()? + oy);
                x = lx.num()? + ox;
                y = lx.num()? + oy;
                pb.cubic_to(c1.0, c1.1, c2.0, c2.1, x, y);
                last_cubic = Some(c2);
                last_quad = None;
            }
            b'Q' => {
                let q = (lx.num()? + ox, lx.num()? + oy);
                x = lx.num()? + ox;
                y = lx.num()? + oy;
                pb.quad_to(q.0, q.1, x, y);
                last_quad = Some(q);
                last_cubic = None;
            }
            b'T' => {
                let q = last_quad.map_or((x, y), |c| (2.0 * x - c.0, 2.0 * y - c.1));
                x = lx.num()? + ox;
                y = lx.num()? + oy;
                pb.quad_to(q.0, q.1, x, y);
                last_quad = Some(q);
                last_cubic = None;
            }
            b'A' => {
                let radii = (lx.num()?, lx.num()?);
                let rot = lx.num()?;
                let large = lx.num()? != 0.0;
                let sweep = lx.num()? != 0.0;
                let nx = lx.num()? + ox;
                let ny = lx.num()? + oy;
                arc_to(&mut pb, (x, y), radii, rot, large, sweep, (nx, ny));
                x = nx;
                y = ny;
                last_cubic = None;
                last_quad = None;
            }
            b'Z' => {
                pb.close();
                x = sx;
                y = sy;
                last_cubic = None;
                last_quad = None;
            }
            _ => break,
        }
        if lx.at_end() {
            break;
        }
    }
    pb.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bounds_of(d: &str) -> [f32; 4] {
        parse(&format!("<svg><path fill=\"currentColor\" d=\"{d}\"/></svg>")).bounds
    }

    #[test]
    fn absolute_and_relative_match() {
        let a = bounds_of("M10 20L110 20L110 70Z");
        let b = bounds_of("m10 20l100 0l0 50z");
        for i in 0..4 {
            assert!((a[i] - b[i]).abs() < 0.01, "第 {i} 项不一致：{a:?} / {b:?}");
        }
    }

    #[test]
    fn arc_reaches_endpoint() {
        let b = bounds_of("M0 100A100 100 0 0 1 200 100");
        assert!((b[0] - 0.0).abs() < 0.5, "左边界 {b:?}");
        assert!((b[2] - 200.0).abs() < 0.5, "右边界 {b:?}");
        assert!(b[1] < 5.0, "应向上拱起：{b:?}");
    }

    #[test]
    fn evenodd_and_duotone_opacity_are_detected() {
        let src =
            "<svg><path fill=\"currentColor\" fill-opacity=\"0.2\" fill-rule=\"evenodd\" d=\"M0 0H10V10H0Z\"/></svg>";
        let icon = parse(src);
        assert_eq!(icon.paths.len(), 1);
        assert_eq!(icon.paths[0].mode, DrawMode::Fill(FillRule::EvenOdd));
        assert_eq!(icon.paths[0].role, LayerRole::Tone);
        assert!((icon.paths[0].base_opacity - 0.2).abs() < 1e-4);
    }

    #[test]
    fn fill_none_is_skipped() {
        let src = "<svg><path fill=\"none\" d=\"M0 0H10\"/><path fill=\"currentColor\" d=\"M0 0H5V5Z\"/></svg>";
        assert_eq!(parse(src).paths.len(), 1);
    }

    #[test]
    fn stroke_current_color_parses_and_expands_bounds() {
        let src = "<svg><path fill=\"none\" stroke=\"currentColor\" stroke-width=\"1.65\" stroke-linecap=\"round\" stroke-linejoin=\"round\" d=\"M4 4H20V20H4Z\"/></svg>";
        let icon = parse(src);
        assert_eq!(icon.paths.len(), 1);
        assert_eq!(
            icon.paths[0].mode,
            DrawMode::Stroke {
                width: 1.65,
                cap: LineCap::Round,
                join: LineJoin::Round,
            }
        );
        assert!((icon.bounds[0] - 3.175).abs() < 0.01);
        assert!((icon.bounds[2] - 20.825).abs() < 0.01);
    }

    #[test]
    fn exotic_numbers_parse() {
        let b = bounds_of("M.5 .5L1e2 .5L1e2 1E2Z");
        assert!((b[2] - 100.0).abs() < 0.01, "右边界 {b:?}");
        assert!((b[3] - 100.0).abs() < 0.01, "下边界 {b:?}");
    }
}
