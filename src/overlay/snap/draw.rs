// SPDX-License-Identifier: GPL-3.0-only
//! 候选框绘制：只有一条强调色细边。
//! 手柄与工具栏留给「确认选中」之后——预览态画上手柄，用户会以为已经选好了。
//! 亮度三档也在本文件：桌面暗 / 窗口半亮 / 控件全亮。

use tiny_skia::{LineCap, LineJoin, Paint, PathBuilder, Rect, Stroke, Transform};

use super::super::geometry::{SelRect, intersect_rect};
use super::super::surface::{blit_region, dim_region};
use super::super::ui::Ui;
use super::Snap;

/// 候选的亮度：窗口半亮、控件全亮。
///
/// 「窗口半亮」而不是全亮：候选常常就是整屏（任务栏自动隐藏 + 窗口最大化、全屏窗口），
/// 全亮的话暗化一点不剩，用户看不出覆盖层已经生效，只会以为 F1 没反应。
/// 控件级下钻后候选比窗口小，**窗口其余部分（标题栏 / 状态栏）必须留在半亮档**——
/// 否则同一窗口一半亮一半暗，看起来像「顶部多了一条暗带」（实测反馈）。
/// 所以这里是三档：桌面保持暗图 < 窗口半亮 < 控件回贴原图。
///
/// `region` 是本次真正重绘的区域，内部按两个矩形的交集分段处理。
pub(in crate::overlay) fn shade_candidate(
    display: &mut tiny_skia::Pixmap,
    original: &tiny_skia::Pixmap,
    region: SelRect,
    snap: &Snap,
) {
    if let Some(win) = snap.window()
        && let Some(part) = intersect_rect(region, win)
    {
        blit_region(display, original, part);
        dim_region(display, part, super::cand_k());
    }
    // 整窗一档（`cand == win`，含滚轮爬回整窗）到上一步为止就是最终结果（半亮）；
    // 只有控件级才把控件矩形回贴原图。
    if snap.is_finer_than_window()
        && let Some(cand) = snap.candidate
        && let Some(part) = intersect_rect(region, cand)
    {
        blit_region(display, original, part);
    }
}

/// 画候选窗口光学水晶锁定框（柔和暗外衬 + 纯白锐边 + 四角取景微角标）。
pub(in crate::overlay) fn draw_candidate(pixmap: &mut tiny_skia::Pixmap, rect: SelRect, ui: Ui) {
    let line = ui.f(1.6).clamp(1.2, 2.4);
    let Some(r) = Rect::from_xywh(
        rect.x as f32 + 0.5,
        rect.y as f32 + 0.5,
        (rect.w as f32 - 1.0).max(1.0),
        (rect.h as f32 - 1.0).max(1.0),
    ) else {
        return;
    };
    let mut pb = PathBuilder::new();
    pb.push_rect(r);
    let Some(path) = pb.finish() else {
        return;
    };
    let mut halo = Paint::default();
    halo.set_color_rgba8(10, 10, 12, 108);
    let hs = Stroke {
        width: line + ui.f(1.6),
        ..Default::default()
    };
    pixmap.stroke_path(&path, &halo, &hs, Transform::identity(), None);

    let mut white = Paint::default();
    white.set_color_rgba8(255, 255, 255, 238);
    let stroke = Stroke {
        width: line,
        ..Default::default()
    };
    pixmap.stroke_path(&path, &white, &stroke, Transform::identity(), None);

    // 四角精密光学角标
    let arm = ui.f(10.0).min((rect.w.min(rect.h) as f32 * 0.25).max(3.0));
    let (x0, y0, x1, y1) = (r.left(), r.top(), r.right(), r.bottom());
    let mut cpb = PathBuilder::new();
    cpb.move_to(x0, y0 + arm);
    cpb.line_to(x0, y0);
    cpb.line_to(x0 + arm, y0);
    cpb.move_to(x1 - arm, y0);
    cpb.line_to(x1, y0);
    cpb.line_to(x1, y0 + arm);
    cpb.move_to(x0, y1 - arm);
    cpb.line_to(x0, y1);
    cpb.line_to(x0 + arm, y1);
    cpb.move_to(x1 - arm, y1);
    cpb.line_to(x1, y1);
    cpb.line_to(x1, y1 - arm);
    if let Some(corners) = cpb.finish() {
        let cs = Stroke {
            width: ui.f(2.4).clamp(2.0, 3.2),
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Default::default()
        };
        pixmap.stroke_path(&corners, &white, &cs, Transform::identity(), None);
    }
}

/// 多窗口预选态的悬停候选边框：未选窗口画常规陶土细边，已选窗口叠加虚线暖象牙边提示可点击取消。
pub(in crate::overlay) fn draw_candidate_multi_hover(
    pixmap: &mut tiny_skia::Pixmap,
    rect: SelRect,
    already_picked: bool,
    ui: Ui,
) {
    if !already_picked {
        draw_candidate(pixmap, rect, ui);
        return;
    }
    let Some(r) = Rect::from_xywh(
        rect.x as f32 + 1.0,
        rect.y as f32 + 1.0,
        (rect.w as f32 - 2.0).max(1.0),
        (rect.h as f32 - 2.0).max(1.0),
    ) else {
        return;
    };
    let mut pb = PathBuilder::new();
    pb.push_rect(r);
    let Some(path) = pb.finish() else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color_rgba8(250, 249, 245, 220);
    let stroke = Stroke {
        width: ui.f(1.6),
        dash: tiny_skia::StrokeDash::new(vec![ui.f(6.0), ui.f(4.0)], 0.0),
        ..Default::default()
    };
    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
}
