// SPDX-License-Identifier: GPL-3.0-only

use super::*;

fn params() -> Params {
    Params {
        min_ratio: 0.6,
        min_fixed: 8,
    }
}

/// 带 GIF 头像的论坛帖子页（场景）：每个帖子左上角一块头像，
/// 头像区域每帧都在变（GIF 动画），帖子沿页面向下重复出现。
/// 返回（页面像素, 按帧号生成视口帧的闭包参数）。
fn forum_page(w: u32, total: u32) -> Vec<u8> {
    let mut data = vec![0u8; (w * total * 4) as usize];
    for y in 0..total {
        for x in 0..w {
            let o = ((y * w + x) * 4) as usize;
            // 正文：逐行可区分（文字行）
            data[o] = (y & 0xff) as u8;
            data[o + 1] = ((y >> 8) & 0xff) as u8;
            data[o + 2] = ((x * 3 + y * 7) & 0xff) as u8;
            data[o + 3] = 255;
        }
    }
    data
}

/// 取视口帧并把「头像块」按帧号改写（模拟 GIF 每一帧都不同）。
fn forum_frame(page: &[u8], w: u32, y0: u32, h: u32, frame_no: u32) -> Vec<u8> {
    let stride = w as usize * 4;
    let mut out = page[y0 as usize * stride..(y0 + h) as usize * stride].to_vec();
    // 每 50 行一个帖子，帖子顶部 16 行 x [4, 40) 是头像；头像按帧号翻色。
    for y in 0..h {
        let global = y0 + y;
        if global % 50 >= 16 {
            continue;
        }
        for x in 4..40 {
            let o = (y as usize * w as usize + x as usize) * 4;
            out[o] = ((x * 11 + frame_no * 37) & 0xff) as u8;
            out[o + 1] = ((y * 13 + frame_no * 53) & 0xff) as u8;
        }
    }
    out
}

/// 滚动穿过一堆动画头像：只要头像只占行内少数分段，就不该妨碍定位。
#[test]
fn canvas_scrolls_through_animated_avatars() {
    let w = 200u32;
    let view_h = 100u32;
    let step = 70u32; // 重叠 30 行（≥ 内容区 1/5）
    let page = forum_page(w, 700);
    let mut c = Canvas::new(w, params(), 30000);
    c.seed(&forum_frame(&page, w, 0, view_h, 0));
    for k in 1..=6u32 {
        let f = forum_frame(&page, w, k * step, view_h, k);
        assert_eq!(
            c.push(&f, view_h),
            Step::Appended {
                offset: step as i32,
                rows: step
            },
            "第 {k} 次滚动应拼入 {step} 行（头像动画不应妨碍定位）"
        );
    }
    assert_eq!(c.height(), view_h + 6 * step);
}

/// 造完整页面：固定页眉 hdr 行 + 内容 total 行 + 固定页脚 ftr 行。
/// 行内容按全局行号着色，页眉/页脚用特殊色便于断言。
fn make_page(w: u32, hdr: u32, content: u32, ftr: u32) -> Vec<u8> {
    let h = hdr + content + ftr;
    let mut data = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        let is_hdr = y < hdr;
        let is_ftr = y >= hdr + content;
        for x in 0..w {
            let o = ((y * w + x) * 4) as usize;
            if is_hdr {
                data[o] = 200;
                data[o + 1] = 201;
                data[o + 2] = (x * 5) as u8;
            } else if is_ftr {
                data[o] = 202;
                data[o + 1] = 203;
                data[o + 2] = (x * 7) as u8;
            } else {
                data[o] = (y & 0xff) as u8;
                data[o + 1] = ((y >> 8) & 0xff) as u8;
                data[o + 2] = (x * 3) as u8;
            }
            data[o + 3] = 255;
        }
    }
    data
}

/// 简化：把「视口内、页眉页脚固定的完整页面窗口」抽成页眉+内容窗口+页脚。
fn frame_simple(page: &[u8], w: u32, hdr: u32, ftr: u32, content_y0: u32, view_h: u32) -> Vec<u8> {
    let stride = w as usize * 4;
    let content_win = (view_h - hdr - ftr) as usize;
    let mut out = vec![0u8; (w * view_h) as usize * 4];
    // 页眉
    out[..hdr as usize * stride].copy_from_slice(&page[..hdr as usize * stride]);
    // 内容窗口
    let c_start = (hdr + content_y0) as usize * stride;
    let c_len = content_win * stride;
    out[hdr as usize * stride..(hdr as usize + content_win) * stride].copy_from_slice(&page[c_start..c_start + c_len]);
    // 页脚
    let f_start = (page.len() / stride - ftr as usize) * stride;
    out[(view_h - ftr) as usize * stride..].copy_from_slice(&page[f_start..]);
    out
}

#[test]
fn canvas_stitches_down_scroll_with_fixed_header_footer() {
    let w = 64u32;
    let hdr = 10u32;
    let ftr = 8u32;
    let content_total = 120u32;
    let view_h = hdr + 60 + ftr; // 内容视口 60 行
    let page = make_page(w, hdr, content_total, ftr);

    let mut c = Canvas::new(w, params(), 30000);
    // 首帧：内容窗口从 0 开始
    let f0 = frame_simple(&page, w, hdr, ftr, 0, view_h);
    c.seed(&f0);
    // 第二帧：内容下滚 10 行
    let f1 = frame_simple(&page, w, hdr, ftr, 10, view_h);
    let s1 = c.push(&f1, view_h);
    assert_eq!(s1, Step::Appended { offset: 10, rows: 10 });
    // 第三帧：再多滚 20 行
    let f2 = frame_simple(&page, w, hdr, ftr, 30, view_h);
    let s2 = c.push(&f2, view_h);
    assert_eq!(s2, Step::Appended { offset: 20, rows: 20 });

    // 最终高度 = 页眉 10 + 内容 90 + 页脚 8
    assert_eq!(c.height(), 10 + 60 + 30 + 8);
    let img = c.to_pixmap().expect("画布可转像素图");
    assert_eq!(img.height(), 10 + 60 + 30 + 8);
    // 分段比对：页眉 = 页面 0..10，内容 = 页面 10..100，页脚 = 页面末尾 130..138
    for y in 0..10 {
        let o = y as usize * w as usize * 4;
        assert_eq!(
            &img.data()[o..o + w as usize * 4],
            &page[o..o + w as usize * 4],
            "页眉第 {y} 行"
        );
    }
    for y in 10..100 {
        let o = y as usize * w as usize * 4;
        assert_eq!(
            &img.data()[o..o + w as usize * 4],
            &page[o..o + w as usize * 4],
            "内容第 {y} 行"
        );
    }
    for y in 0..8 {
        let o = (100 + y) as usize * w as usize * 4;
        let po = (130 + y) as usize * w as usize * 4;
        assert_eq!(
            &img.data()[o..o + w as usize * 4],
            &page[po..po + w as usize * 4],
            "页脚第 {y} 行"
        );
    }
}

#[test]
fn canvas_undo_removes_last_segment() {
    let w = 64u32;
    let hdr = 0u32;
    let ftr = 0u32;
    let content_total = 200u32;
    let view_h = 60u32;
    let page = make_page(w, hdr, content_total, ftr);

    let mut c = Canvas::new(w, params(), 30000);
    c.seed(&view(&page, w, 0, view_h));
    let s1 = c.push(&view(&page, w, 10, view_h), view_h);
    assert_eq!(s1, Step::Appended { offset: 10, rows: 10 });
    assert_eq!(c.height(), 70);
    assert!(c.undo_last());
    assert_eq!(c.height(), 60);
    // 无可撤销段时返回 false
    assert!(!c.undo_last());
}

#[test]
fn canvas_prepends_on_up_scroll() {
    let w = 64u32;
    let hdr = 0u32;
    let ftr = 0u32;
    let content_total = 200u32;
    let view_h = 60u32;
    let page = make_page(w, hdr, content_total, ftr);

    let mut c = Canvas::new(w, params(), 30000);
    // 起点在第 90 行；向上滚 10 行 → 内容窗口 [80,140)
    c.seed(&view(&page, w, 90, view_h));
    let s1 = c.push(&view(&page, w, 80, view_h), view_h);
    assert_eq!(s1, Step::Appended { offset: -10, rows: 10 });
    // 画布 = 上滚前移：起点 80，共 10 + 60 = 70 行
    assert_eq!(c.height(), 70);
    let img = c.to_pixmap().unwrap();
    for y in 0..img.height() {
        let o = y as usize * w as usize * 4;
        let po = (80 + y) as usize * w as usize * 4;
        assert_eq!(
            &img.data()[o..o + w as usize * 4],
            &page[po..po + w as usize * 4],
            "第 {y} 行"
        );
    }
}

#[test]
fn canvas_keeps_reference_frame_on_failure() {
    // 定位失败时 prev 不能换成失败帧，否则失败帧之前的内容永久丢掉。
    let w = 64u32;
    let view_h = 60u32;
    let page = make_page(w, 0, 200, 0);
    let mut c = Canvas::new(w, params(), 30000);
    c.seed(&view(&page, w, 0, view_h));
    // 第二帧与首帧相同：静止
    assert_eq!(c.push(&view(&page, w, 0, view_h), view_h), Step::Still);
    // 一帧彻底对不上的画面（模拟动画 / 模糊帧）
    let noise: Vec<u8> = (0..(w * view_h * 4) as usize).map(|i| (i * 37 % 251) as u8).collect();
    assert_eq!(c.push(&noise, view_h), Step::Failed);
    assert_eq!(c.height(), 60, "失败不应改变画布");
    // 下一帧真滚了 10 行：还能接在首帧后面
    assert_eq!(
        c.push(&view(&page, w, 10, view_h), view_h),
        Step::Appended { offset: 10, rows: 10 }
    );
    assert_eq!(c.height(), 70);
}

#[test]
fn canvas_detects_fixed_regions_on_first_real_scroll() {
    // 第二帧往往还没滚动（两帧相同），页眉/页脚必须留到首次真实滚动时检测。
    let w = 64u32;
    let hdr = 10u32;
    let ftr = 8u32;
    let content_total = 120u32;
    let view_h = hdr + 60 + ftr;
    let page = make_page(w, hdr, content_total, ftr);
    let mut c = Canvas::new(w, params(), 30000);
    let f0 = frame_simple(&page, w, hdr, ftr, 0, view_h);
    c.seed(&f0);
    assert_eq!(c.push(&f0, view_h), Step::Still, "未滚动时应静止");
    assert_eq!(
        c.push(&frame_simple(&page, w, hdr, ftr, 10, view_h), view_h),
        Step::Appended { offset: 10, rows: 10 }
    );
    // 页眉/页脚已拆出画布：10 + 60 + 10 + 8
    assert_eq!(c.height(), 10 + 60 + 10 + 8);
    let img = c.to_pixmap().expect("画布可转像素图");
    let stride = w as usize * 4;
    for y in 0..10 {
        let o = y * stride;
        assert_eq!(&img.data()[o..o + stride], &page[o..o + stride], "页眉第 {y} 行");
    }
}

/// 左侧粘滞侧栏（论坛话题页、聊天窗左右栏）：只应出现在结果顶部一次，
/// 后面拼入的段落里要填平，不能每拼一段就重复一遍侧栏。
#[test]
fn canvas_blanks_sticky_sidebar_in_later_segments() {
    let w = 200u32;
    let rail = 40u32;
    let view_h = 100u32;
    let step = 70u32;
    let page = make_page(w, 0, 500, 0);
    let frame = |off: u32| -> Vec<u8> {
        let mut f = view(&page, w, off, view_h);
        // 侧栏：背景 [90,91,92]，每 8 行有一块「文字」
        for y in 0..view_h {
            for x in 0..rail {
                let o = ((y * w + x) * 4) as usize;
                let text = y % 8 == 0 && (10..25).contains(&x);
                let v = if text { 20 } else { 90 };
                f[o] = v;
                f[o + 1] = v + 1;
                f[o + 2] = v + 2;
                f[o + 3] = 255;
            }
        }
        f
    };
    let mut c = Canvas::new(w, params(), 30000);
    c.seed(&frame(0));
    for k in 1..=3u32 {
        assert_eq!(
            c.push(&frame(k * step), view_h),
            Step::Appended {
                offset: step as i32,
                rows: step
            },
            "第 {k} 次滚动"
        );
    }
    let img = c.to_pixmap().expect("画布可转像素图");
    let stride = w as usize * 4;
    // 顶部一屏保留侧栏（含文字：x=15 处是文字色）
    assert_eq!(&img.data()[15 * 4..15 * 4 + 3], &[20, 21, 22], "顶部应保留侧栏文字");
    // 拼入的行：侧栏列被填成侧栏自己的背景色，不再出现文字
    for y in view_h..(view_h + 3 * step) {
        let row = &img.data()[y as usize * stride..(y as usize + 1) * stride];
        for x in 0..rail as usize {
            assert_eq!(
                &row[x * 4..x * 4 + 3],
                &[90, 91, 92],
                "第 {y} 行第 {x} 列应是侧栏背景色"
            );
        }
    }
}

/// 页面的主内容区拼完后（左侧无粘滞侧栏）不受遮罩影响。
#[test]
fn canvas_keeps_full_width_when_nothing_is_sticky() {
    let w = 200u32;
    let view_h = 100u32;
    let page = make_page(w, 0, 300, 0);
    let mut c = Canvas::new(w, params(), 30000);
    c.seed(&view(&page, w, 0, view_h));
    assert_eq!(
        c.push(&view(&page, w, 70, view_h), view_h),
        Step::Appended { offset: 70, rows: 70 }
    );
    let img = c.to_pixmap().unwrap();
    let stride = w as usize * 4;
    // 拼入的第一行（画布 y=view_h）应对应页面第 100 行，逐像素一致
    let o = view_h as usize * stride;
    let p = 100usize * stride;
    assert_eq!(&img.data()[o..o + stride], &page[p..p + stride]);
}

#[test]
fn canvas_respects_height_limit() {
    let w = 64u32;
    let hdr = 0u32;
    let ftr = 0u32;
    let content_total = 200u32;
    let view_h = 60u32;
    let page = make_page(w, hdr, content_total, ftr);
    let mut c = Canvas::new(w, params(), 85); // 上限 85
    c.seed(&view(&page, w, 0, view_h));
    assert_eq!(
        c.push(&view(&page, w, 10, view_h), view_h),
        Step::Appended { offset: 10, rows: 10 }
    ); // 70
    assert_eq!(
        c.push(&view(&page, w, 20, view_h), view_h),
        Step::Appended { offset: 10, rows: 10 }
    ); // 80
    assert_eq!(c.push(&view(&page, w, 30, view_h), view_h), Step::Limit); // 90 > 85
    assert_eq!(c.height(), 80);
}

fn view(page: &[u8], w: u32, y0: u32, h: u32) -> Vec<u8> {
    let stride = w as usize * 4;
    page[y0 as usize * stride..(y0 + h) as usize * stride].to_vec()
}

/// 预览缩略图：尺寸不超上限、保持长宽比、内容可区分。
#[test]
fn thumbnail_scales_within_bounds() {
    let w = 64u32;
    let view_h = 60u32;
    let page = make_page(w, 0, 200, 0);
    let mut c = Canvas::new(w, params(), 30000);
    c.seed(&view(&page, w, 0, view_h));
    // 每次滚 20 行（不超过内容区一半，locate 才能定位）
    c.push(&view(&page, w, 20, view_h), view_h);
    c.push(&view(&page, w, 40, view_h), view_h);
    assert_eq!(c.height(), 100);

    // 高度上限 90 → 按高度等比缩（64×100 → 57×90）
    let t = c.thumbnail(1000, 90).expect("可生成缩略图");
    assert!(t.width() <= 1000 && t.height() <= 90, "不得超出上限");
    assert_eq!(t.height(), 90, "应缩到高度上限");
    assert!(
        (t.width() as i32 - 57).abs() <= 1,
        "宽度应保持长宽比，实际 {}",
        t.width()
    );

    // 宽度受限时按宽度缩（64×100 → 16×25）
    let t2 = c.thumbnail(16, 1000).expect("可生成缩略图");
    assert_eq!((t2.width(), t2.height()), (16, 25), "应等比缩放到宽度上限");

    // 内容不透明（页面每行 alpha=255）
    assert_eq!(t.data()[3], 255, "缩略图像素应不透明");
}

/// 反向滚动自动裁剪（开启）：下滚 5 步后向回滚 2 步，画布高度与像素逐行等于裁剪后的页面，
/// 且后续继续向下滚仍能无缝衔接。
#[test]
fn canvas_auto_crops_on_reverse_scroll() {
    let (w, view_h, step) = (64u32, 60u32, 20u32);
    let page = make_page(w, 0, 300, 0);
    let mut c = Canvas::new(w, params(), 30000);
    assert!(c.auto_crop(), "自动裁剪应默认开启");
    c.seed(&view(&page, w, 0, view_h));

    // 向下滚 5 步：画布覆盖 [0, 160)
    for k in 1..=5u32 {
        assert_eq!(
            c.push(&view(&page, w, k * step, view_h), view_h),
            Step::Appended {
                offset: step as i32,
                rows: step
            }
        );
    }
    assert_eq!(c.height(), view_h + 5 * step);

    // 逐拍向回滚 2 步：每次裁去 20 行，回到 [0, 120)
    assert_eq!(
        c.push(&view(&page, w, 4 * step, view_h), view_h),
        Step::Cropped { rows: step }
    );
    assert_eq!(c.height(), view_h + 4 * step);
    assert_eq!(
        c.push(&view(&page, w, 3 * step, view_h), view_h),
        Step::Cropped { rows: step }
    );
    assert_eq!(c.height(), view_h + 3 * step);

    // 逐像素校验结果与 page[0..120) 完全一致
    let img = c.to_pixmap().expect("画布可导出");
    assert_eq!(img.height(), view_h + 3 * step);
    let stride = w as usize * 4;
    assert_eq!(img.data(), &page[..img.height() as usize * stride]);

    // 回滚后撤销栈同步缩减，继续撤销可再回退 1 步，再继续向下滚也能接上
    assert!(c.can_undo());
    assert_eq!(
        c.push(&view(&page, w, 4 * step, view_h), view_h),
        Step::Appended {
            offset: step as i32,
            rows: step
        }
    );
    assert_eq!(c.height(), view_h + 4 * step);
}

/// 反向大跨度回跳（超出前向 locate 的 max_shift）：历史检索仍应精确回滚裁剪。
#[test]
fn canvas_auto_crops_on_large_reverse_jump() {
    let (w, view_h, step) = (64u32, 60u32, 30u32);
    let page = make_page(w, 0, 400, 0);
    let mut c = Canvas::new(w, params(), 30000);
    c.seed(&view(&page, w, 0, view_h));
    for k in 1..=5u32 {
        assert_eq!(
            c.push(&view(&page, w, k * step, view_h), view_h),
            Step::Appended {
                offset: step as i32,
                rows: step
            }
        );
    }
    // 当前在 y=150（画布 [0, 210)），一步跳回 y=60（回滚 90 行 > view_h）
    assert_eq!(c.push(&view(&page, w, 60, view_h), view_h), Step::Cropped { rows: 90 });
    assert_eq!(c.height(), 120);
    let img = c.to_pixmap().expect("画布可导出");
    let stride = w as usize * 4;
    assert_eq!(img.data(), &page[..120 * stride]);
}

/// 存在固定页眉/页脚时反向滚动自动裁剪，页眉与页脚保持完整、内容精准截断。
#[test]
fn canvas_auto_crops_with_fixed_header_footer() {
    let (w, hdr, ftr, content_total) = (64u32, 10u32, 8u32, 240u32);
    let view_h = hdr + 60 + ftr;
    let page = make_page(w, hdr, content_total, ftr);
    let mut c = Canvas::new(w, params(), 30000);
    c.seed(&frame_simple(&page, w, hdr, ftr, 0, view_h));
    for k in 1..=4u32 {
        assert_eq!(
            c.push(&frame_simple(&page, w, hdr, ftr, k * 20, view_h), view_h),
            Step::Appended { offset: 20, rows: 20 }
        );
    }
    assert_eq!(c.height(), hdr + 60 + 80 + ftr);
    assert_eq!(
        c.push(&frame_simple(&page, w, hdr, ftr, 40, view_h), view_h),
        Step::Cropped { rows: 40 }
    );
    assert_eq!(c.height(), hdr + 60 + 40 + ftr);
    let img = c.to_pixmap().expect("画布可导出");
    let stride = w as usize * 4;
    // 页眉与前 100 行内容逐行一致
    assert_eq!(
        &img.data()[..(hdr + 100) as usize * stride],
        &page[..(hdr + 100) as usize * stride]
    );
    // 页脚与页面尾部一致
    let f_dst = (hdr + 100) as usize * stride;
    let f_src = (hdr + content_total) as usize * stride;
    assert_eq!(&img.data()[f_dst..], &page[f_src..]);
}

#[test]
fn canvas_uses_footer_from_the_committed_bottom_viewport() {
    let (w, hdr, ftr, content) = (64, 10, 8, 240);
    let view_h = hdr + 60 + ftr;
    let page = make_page(w, hdr, content, ftr);
    let stride = w as usize * 4;
    let frame = |y, marker| {
        let mut frame = frame_simple(&page, w, hdr, ftr, y, view_h);
        // 页眉和页脚仅一列变色，固定区域的其余部分仍一致。
        for line in (0..hdr).chain(view_h - ftr..view_h) {
            frame[line as usize * stride] = marker;
        }
        frame
    };
    let check_edges = |canvas: &Canvas, height, footer| {
        let image = canvas.to_pixmap().expect("画布可导出");
        assert_eq!(image.height(), height);
        assert_eq!(image.data()[0], 1);
        assert_eq!(image.data()[image.data().len() - stride], footer);
    };

    let mut canvas = Canvas::new(w, params(), 100);
    canvas.seed(&frame(0, 1));
    assert_eq!(
        canvas.push(&frame(20, 2), view_h),
        Step::Appended { offset: 20, rows: 20 }
    );
    check_edges(&canvas, view_h + 20, 2);
    assert_eq!(
        canvas.push(&frame(40, 3), view_h),
        Step::Appended { offset: 20, rows: 20 }
    );
    check_edges(&canvas, view_h + 40, 3);
    assert_eq!(canvas.push(&frame(30, 4), view_h), Step::Cropped { rows: 10 });
    check_edges(&canvas, view_h + 30, 4);
    assert_eq!(canvas.push(&frame(70, 5), view_h), Step::Limit);
    check_edges(&canvas, view_h + 30, 4);
    assert!(canvas.undo_last());
    check_edges(&canvas, view_h + 20, 2);

    let mut prepend = Canvas::new(w, params(), 100);
    prepend.set_auto_crop(false);
    prepend.seed(&frame(20, 1));
    assert_eq!(
        prepend.push(&frame(0, 2), view_h),
        Step::Appended { offset: -20, rows: 20 }
    );
    check_edges(&prepend, view_h + 20, 1);
}

/// 关闭自动裁剪后，向回滚动不会触发 `Step::Cropped` 或截断画布底部。
#[test]
fn canvas_disabled_auto_crop_never_truncates() {
    let (w, view_h, step) = (64u32, 60u32, 20u32);
    let page = make_page(w, 0, 300, 0);
    let mut c = Canvas::new(w, params(), 30000);
    c.set_auto_crop(false);
    assert!(!c.auto_crop());
    c.seed(&view(&page, w, 0, view_h));
    for k in 1..=5u32 {
        assert_eq!(
            c.push(&view(&page, w, k * step, view_h), view_h),
            Step::Appended {
                offset: step as i32,
                rows: step
            }
        );
    }
    let peak = c.height();
    let back = c.push(&view(&page, w, 4 * step, view_h), view_h);
    assert!(!matches!(back, Step::Cropped { .. }), "关闭自动裁剪后不应触发回滚裁剪");
    assert!(c.height() >= peak, "关闭自动裁剪后高度不应缩短");
}

/// 手动上下裁剪：导出精确切片、钳位始终保留至少 32px、恢复与重置正常。
#[test]
fn canvas_manual_top_bottom_crop_clamps_and_slices_pixels() {
    let (w, view_h) = (64u32, 60u32);
    let page = make_page(w, 0, 200, 0);
    let mut c = Canvas::new(w, params(), 30000);
    c.seed(&view(&page, w, 0, view_h));
    c.push(&view(&page, w, 30, view_h), view_h);
    c.push(&view(&page, w, 60, view_h), view_h);
    // 画布高度 = 120
    assert_eq!(c.height(), 120);

    assert!(c.adjust_crop_top(40));
    assert!(c.adjust_crop_bottom(40));
    assert_eq!((c.crop_top(), c.crop_bottom(), c.cropped_height()), (40, 40, 40));

    // 再尝试裁底 40px：剩余最多只能再裁 8px 以保底 32px
    assert!(c.adjust_crop_bottom(40));
    assert_eq!(c.crop_bottom(), 48);
    assert_eq!(c.cropped_height(), MIN_CROPPED_HEIGHT);
    // 已到下限时继续加裁返回 false
    assert!(!c.adjust_crop_top(40));
    assert!(!c.adjust_crop_bottom(40));

    // 逐像素校验导出切片对应 page[40..72)
    let img = c.to_pixmap().expect("可导出裁剪图");
    assert_eq!(img.height(), 32);
    let stride = w as usize * 4;
    assert_eq!(img.data(), &page[40 * stride..72 * stride]);

    // 撤销一段让总高度跌到 90：裁剪边距自动收敛，仍保留至少 32px
    assert!(c.undo_last());
    assert_eq!(c.height(), 90);
    assert_eq!(c.cropped_height(), MIN_CROPPED_HEIGHT);

    // 恢复与重置
    assert!(c.adjust_crop_top(-40));
    assert_eq!(c.crop_top(), 0);
    assert!(c.reset_crop());
    assert_eq!((c.crop_top(), c.crop_bottom()), (0, 0));
    assert_eq!(c.cropped_height(), 90);
}

/// 回归：先向下滚过一段，再一路向上滚越过初始起点时，
/// 不得卡死在 `Step::Failed`，应先裁去底部已下滚段再前置越过起点的新内容。
#[test]
fn canvas_reverse_scroll_past_start_trims_down_and_prepends_cleanly() {
    let (w, view_h) = (64u32, 80u32);
    let page = make_page(w, 0, 300, 0);
    let mut c = Canvas::new(w, params(), 30000);
    // 起点 y=80，覆盖 [80, 160)
    c.seed(&view(&page, w, 80, view_h));
    // 向下滚 2 步共 40 行，覆盖 [80, 200)
    assert_eq!(
        c.push(&view(&page, w, 100, view_h), view_h),
        Step::Appended { offset: 20, rows: 20 }
    );
    assert_eq!(
        c.push(&view(&page, w, 120, view_h), view_h),
        Step::Appended { offset: 20, rows: 20 }
    );
    assert_eq!(c.height(), 120);

    // 向上回滚 55 行到 y=65（越过起点 80 共 15 行）
    assert_eq!(
        c.push(&view(&page, w, 65, view_h), view_h),
        Step::Appended { offset: -15, rows: 15 }
    );
    // 画布应精确覆盖 [65, 160)，总高 95 行，无重复无丢失
    assert_eq!(c.height(), 95);
    let img = c.to_pixmap().expect("画布可导出");
    let stride = w as usize * 4;
    assert_eq!(img.data(), &page[65 * stride..160 * stride]);
}

/// 回归：回滚时页面弹出悬浮「回到底部」按钮，导致历史全屏比对分略低于严格裁剪阈值，
/// 只要前向定位已可信确认回滚位移且在已下滚范围内，仍应直接裁去底部而不是报失败。
#[test]
fn canvas_reverse_scroll_with_floating_button_still_crops_cleanly() {
    let (w, view_h) = (160u32, 100u32);
    let page = make_page(w, 0, 320, 0);
    let mut c = Canvas::new(w, params(), 30000);
    c.seed(&view(&page, w, 0, view_h));
    for k in 1..=3u32 {
        assert_eq!(
            c.push(&view(&page, w, k * 25, view_h), view_h),
            Step::Appended { offset: 25, rows: 25 }
        );
    }
    assert_eq!(c.height(), 175);

    // 回滚 25 行到 y=50，并在底部 32 行叠加一块宽遮挡（拉低反向历史分到 0.68 左右，但前向 locate 仍可信）
    let mut back = view(&page, w, 50, view_h);
    for y in (view_h - 32)..view_h {
        for x in 0..w {
            let o = ((y * w + x) * 4) as usize;
            back[o] = 30;
            back[o + 1] = 30;
            back[o + 2] = 30;
            back[o + 3] = 255;
        }
    }
    assert_eq!(c.push(&back, view_h), Step::Cropped { rows: 25 });
    assert_eq!(c.height(), 150);
}

/// 回归：撤销最后一段后，参考帧签名同步回画布末尾，继续滚动可无缝衔接。
#[test]
fn canvas_undo_keeps_reference_in_sync_for_continued_scrolling() {
    let (w, view_h) = (64u32, 60u32);
    let page = make_page(w, 0, 220, 0);
    let mut c = Canvas::new(w, params(), 30000);
    c.seed(&view(&page, w, 0, view_h));
    assert_eq!(
        c.push(&view(&page, w, 20, view_h), view_h),
        Step::Appended { offset: 20, rows: 20 }
    );
    assert_eq!(
        c.push(&view(&page, w, 40, view_h), view_h),
        Step::Appended { offset: 20, rows: 20 }
    );
    assert_eq!(c.height(), 100);
    assert!(c.undo_last());
    assert_eq!(c.height(), 80);

    // 从撤销后的位置 y=20 继续下滚 15 行到 y=35
    assert_eq!(
        c.push(&view(&page, w, 35, view_h), view_h),
        Step::Appended { offset: 15, rows: 15 }
    );
    assert_eq!(c.height(), 95);
    let img = c.to_pixmap().expect("画布可导出");
    let stride = w as usize * 4;
    assert_eq!(img.data(), &page[..95 * stride]);
}

/// 过滚恢复：单次大跨度滚动超出重叠区触发 `Step::Failed` 且标记为 `FailKind::Overshoot`，
/// 不推进参考帧；用户往回微滚进入重叠区后应无缝恢复拼接且最终像素完整无缺。
#[test]
fn canvas_overshoot_fails_with_overshoot_kind_and_recovers_on_scroll_back() {
    let (w, view_h) = (64u32, 80u32);
    let page = make_page(w, 0, 360, 0);
    let mut c = Canvas::new(w, params(), 30000);
    c.seed(&view(&page, w, 0, view_h));
    assert_eq!(
        c.push(&view(&page, w, 30, view_h), view_h),
        Step::Appended { offset: 30, rows: 30 }
    );
    assert_eq!(
        c.push(&view(&page, w, 60, view_h), view_h),
        Step::Appended { offset: 30, rows: 30 }
    );
    assert_eq!(c.height(), 140);
    assert_eq!(c.last_fail(), None);

    // 过滚到 y=200（与 prev [60, 140) 完全无重叠）
    assert_eq!(c.push(&view(&page, w, 200, view_h), view_h), Step::Failed);
    assert_eq!(c.last_fail(), Some(FailKind::Overshoot));
    // 在过滚处停留一拍仍应维持 Failed + Overshoot，不误判 Still 或丢掉 prev
    assert_eq!(c.push(&view(&page, w, 200, view_h), view_h), Step::Failed);
    assert_eq!(c.last_fail(), Some(FailKind::Overshoot));
    assert_eq!(c.height(), 140);

    // 往回微滚到 y=110（与 prev [60, 140) 重叠 30 行），应立刻恢复拼接并清空失败态
    assert_eq!(
        c.push(&view(&page, w, 110, view_h), view_h),
        Step::Appended { offset: 50, rows: 50 }
    );
    assert_eq!(c.last_fail(), None);
    assert_eq!(c.height(), 190);

    // 继续向下滚到 y=160 -> y=200，整图逐像素与 page[0..280) 一致
    assert_eq!(
        c.push(&view(&page, w, 160, view_h), view_h),
        Step::Appended { offset: 50, rows: 50 }
    );
    assert_eq!(
        c.push(&view(&page, w, 200, view_h), view_h),
        Step::Appended { offset: 40, rows: 40 }
    );
    assert_eq!(c.height(), 280);
    let img = c.to_pixmap().expect("画布可导出");
    let stride = w as usize * 4;
    assert_eq!(img.data(), &page[..280 * stride]);
}

/// 同宽选区重同步后：保留已拼画布和页眉，刷新参考帧为新视口内容，后续滚动正常衔接。
#[test]
fn canvas_resync_reference_preserves_canvas_and_continues_stitching() {
    let (w, view_h) = (64u32, 80u32);
    let page = make_page(w, 0, 320, 0);
    let mut c = Canvas::new(w, params(), 30000);
    c.seed(&view(&page, w, 0, view_h));
    assert_eq!(
        c.push(&view(&page, w, 30, view_h), view_h),
        Step::Appended { offset: 30, rows: 30 }
    );
    assert_eq!(c.height(), 110);

    // 模拟用户把视口高度缩成 60px 并挪动位置避开悬浮栏，宽度不变
    let new_h = 60u32;
    c.resync_reference(&view(&page, w, 50, new_h), new_h)
        .expect("重叠选区重同步应成功");
    assert_eq!(c.height(), 110, "重同步参考帧不得清空已拼画布");

    // 之后在新视口下继续滚 25px，应无缝续接 25 行
    assert_eq!(
        c.push(&view(&page, w, 75, new_h), new_h),
        Step::Appended { offset: 25, rows: 25 }
    );
    assert_eq!(c.height(), 135);
    let img = c.to_pixmap().expect("画布可导出");
    let stride = w as usize * 4;
    assert_eq!(img.data(), &page[..135 * stride]);
}

/// 滚过首屏后中途出现的 `position: sticky` 吸顶栏与底部浮栏：
/// 每拍动态剥离静止顶/底带，不重复盖章到拼接图，同时保留首屏已锁定的页眉/页脚。
#[test]
fn canvas_strips_mid_scroll_dynamic_sticky_bars_while_preserving_initial_header_footer() {
    let (w, hdr, ftr) = (128u32, 10u32, 8u32);
    let content_total = 400u32;
    let view_h = hdr + 100 + ftr; // 总高 118，单边 cap = 39
    let mut page = make_page(w, hdr, content_total, ftr);
    // 让相邻正文行具备真实纹理差异（类似文字行），避免纯 1-LSB 缓渐变在首帧遮挡边缘产生 ±1px 歧义
    for y in hdr..(hdr + content_total) {
        for x in 0..w {
            let o = ((y * w + x) * 4) as usize;
            page[o] = ((y * 19 + x * 3) & 0xff) as u8;
            page[o + 1] = ((y * 37 + x * 5) & 0xff) as u8;
            page[o + 2] = ((y * 11 + x * 7) & 0xff) as u8;
        }
    }
    let stride = w as usize * 4;

    let sticky_top_color = |x: u32| [15u8, 222u8, (x * 11) as u8, 255];
    let float_bot_color = |x: u32| [235u8, 19u8, (x * 13) as u8, 255];
    let dyn_top_h = 14u32;
    let dyn_bot_h = 12u32;

    let frame = |content_y: u32, with_dynamic: bool| -> Vec<u8> {
        let mut f = frame_simple(&page, w, hdr, ftr, content_y, view_h);
        if with_dynamic {
            for y in hdr..(hdr + dyn_top_h) {
                for x in 0..w {
                    let o = (y as usize * w as usize + x as usize) * 4;
                    f[o..o + 4].copy_from_slice(&sticky_top_color(x));
                }
            }
            for y in (view_h - ftr - dyn_bot_h)..(view_h - ftr) {
                for x in 0..w {
                    let o = (y as usize * w as usize + x as usize) * 4;
                    f[o..o + 4].copy_from_slice(&float_bot_color(x));
                }
            }
        }
        f
    };

    let mut c = Canvas::new(w, params(), 30000);
    // 首屏与第 1 次滚动都没有动态粘滞栏：锁定首屏页眉(10)与页脚(8)
    c.seed(&frame(0, false));
    assert_eq!(
        c.push(&frame(20, false), view_h),
        Step::Appended { offset: 20, rows: 20 }
    );
    assert_eq!(c.header_h, hdr);
    assert_eq!(c.footer_h, ftr);

    // 第 2 拍起出现动态吸顶栏与底部浮栏，后续连滚 4 拍：
    // 第 2 拍浮栏初现无法预先判别，第 3 拍确认动态底栏时剔除第 2 拍落入末尾的 12 行底栏再续接 20 行正文。
    for k in 2..=6u32 {
        assert_eq!(
            c.push(&frame(k * 20, true), view_h),
            Step::Appended { offset: 20, rows: 20 },
            "第 {k} 次滚动应稳定定位 20 行"
        );
        let expected_h = if k == 2 {
            hdr + 100 + k * 20 + ftr
        } else {
            hdr + (100 - dyn_bot_h) + k * 20 + ftr
        };
        assert_eq!(c.height(), expected_h, "第 {k} 次滚动后高度应准确反映正文行数");
    }

    // 首屏锁定的页眉/页脚高度保持原样，不被动态粘滞栏改写
    assert_eq!(c.header_h, hdr);
    assert_eq!(c.footer_h, ftr);

    let img = c.to_pixmap().expect("画布可导出");
    // 顶部仍保留首屏页眉，底部仍保留首屏页脚
    assert_eq!(&img.data()[..hdr as usize * stride], &page[..hdr as usize * stride]);
    let page_ftr = (hdr + content_total) as usize * stride;
    assert_eq!(
        &img.data()[img.data().len() - ftr as usize * stride..],
        &page[page_ftr..page_ftr + ftr as usize * stride]
    );

    // 统计底部浮栏与顶部吸顶栏特征行在整张输出图中的出现次数：
    // 动态吸顶栏与中途出现的动态底栏在结果正文中均应为 0 行残留。
    let mut top_bar_rows = 0u32;
    let mut bot_bar_rows = 0u32;
    let want_top: Vec<u8> = (0..w).flat_map(sticky_top_color).collect();
    let want_bot: Vec<u8> = (0..w).flat_map(float_bot_color).collect();
    for y in 0..img.height() {
        let row = &img.data()[y as usize * stride..(y as usize + 1) * stride];
        if row == want_top.as_slice() {
            top_bar_rows += 1;
        }
        if row == want_bot.as_slice() {
            bot_bar_rows += 1;
        }
    }
    assert_eq!(top_bar_rows, 0, "中途吸顶栏不应被盖章进内容区");
    assert_eq!(bot_bar_rows, 0, "动态底部浮栏被识别后不应在内容区残留任何像素");

    // 关闭自动裁剪后在已拼画布内回看（120 -> 100）：不得把中段重复前置到画布顶部，应保持 Still 且高度不变
    c.set_auto_crop(false);
    let h_before_up = c.height();
    assert_eq!(c.push(&frame(5 * 20, true), view_h), Step::Still);
    assert_eq!(c.height(), h_before_up);

    // 真正越过画布顶部的向上前置（从 offset=60 起拼，向上滚到 40 -> 20）：同样不得把中途吸顶栏前置进画布
    let mut c_up = Canvas::new(w, params(), 30000);
    c_up.set_auto_crop(false);
    c_up.seed(&frame(60, false));
    assert_eq!(
        c_up.push(&frame(40, true), view_h),
        Step::Appended { offset: -20, rows: 20 }
    );
    assert_eq!(
        c_up.push(&frame(20, true), view_h),
        Step::Appended { offset: -20, rows: 20 }
    );
    let img_up = c_up.to_pixmap().expect("上滚后可导出");
    let up_top_hits = (0..img_up.height())
        .filter(|&y| &img_up.data()[y as usize * stride..(y as usize + 1) * stride] == want_top.as_slice())
        .count();
    assert_eq!(up_top_hits, 0, "向上滚动前置时也不应混入动态吸顶栏");
}

/// 迟到粘滞侧栏：前 4 拍无侧栏（超出旧 3 次上限），第 5 拍起出现带轻微抖动的侧栏，
/// 周期复检应识别并遮除后续段里的重复侧栏。
#[test]
fn canvas_detects_late_appearing_sticky_sidebar_after_tick_3() {
    let (w, rail, view_h, step) = (200u32, 36u32, 100u32, 43u32);
    let page = make_page(w, 0, 800, 0);
    let frame = |off: u32, with_rail: bool, jitter: i16| -> Vec<u8> {
        let mut f = view(&page, w, off, view_h);
        if with_rail {
            for y in 0..view_h {
                for x in 0..rail {
                    let o = ((y * w + x) * 4) as usize;
                    let text = y % 8 == 0 && (8..24).contains(&x);
                    let base = if text { 20i16 } else { 90i16 };
                    let j = if text { jitter } else { 0 };
                    f[o] = (base + j).clamp(0, 255) as u8;
                    f[o + 1] = (base + 1 + j).clamp(0, 255) as u8;
                    f[o + 2] = (base + 2 + j).clamp(0, 255) as u8;
                    f[o + 3] = 255;
                }
            }
        }
        f
    };

    let mut c = Canvas::new(w, params(), 30000);
    c.seed(&frame(0, false, 0));
    // 前 4 次大步长滚动均无侧栏（旧实现 mask_tries==3 后就永久放弃）
    for k in 1..=4u32 {
        assert_eq!(
            c.push(&frame(k * step, false, 0), view_h),
            Step::Appended {
                offset: step as i32,
                rows: step
            }
        );
    }
    assert!(c.masks.is_empty());

    // 第 5~7 拍出现带 ±2 LSB 抖动的粘滞侧栏：第 6 拍触发周期复检并锁定掩码
    for k in 5..=7u32 {
        let j = if k % 2 == 0 { 2 } else { -2 };
        assert_eq!(
            c.push(&frame(k * step, true, j), view_h),
            Step::Appended {
                offset: step as i32,
                rows: step
            }
        );
    }
    assert!(!c.masks.is_empty(), "第 3 拍之后出现的粘滞侧栏应被周期复检捕获");
    let img = c.to_pixmap().expect("画布可导出");
    let stride = w as usize * 4;
    // 最后一段（第 7 拍追加的 43 行）的侧栏文字区应已被侧栏背景色抹平
    let tail_start = img.height() - step;
    for y in tail_start..img.height() {
        let row = &img.data()[y as usize * stride..(y as usize + 1) * stride];
        for x in 8..24usize {
            assert_eq!(
                &row[x * 4..x * 4 + 3],
                &[90, 91, 92],
                "第 {y} 行第 {x} 列应已抹平迟到侧栏"
            );
        }
    }
}

/// 生成每行带唯一可解码行号的高纹理合成页：首像素编码精确行号，其余像素用非周期哈希生成强行间区分度。
fn numbered_page(w: u32, total: u32) -> Vec<u8> {
    let mut data = vec![0u8; (w * total * 4) as usize];
    for y in 0..total {
        let h_row = y.wrapping_mul(2_654_435_761) ^ (y.wrapping_mul(224_682_251) >> 7);
        for x in 0..w {
            let o = ((y * w + x) * 4) as usize;
            if x == 0 {
                data[o] = (y & 0xff) as u8;
                data[o + 1] = ((y >> 8) & 0xff) as u8;
                data[o + 2] = 0xA5;
            } else {
                let h = h_row ^ x.wrapping_mul(326_648_991);
                data[o] = ((h >> 8) & 0xff) as u8;
                data[o + 1] = ((h >> 16) & 0xff) as u8;
                data[o + 2] = ((h >> 24) & 0xff) as u8;
            }
            data[o + 3] = 255;
        }
    }
    data
}

/// 从 `numbered_page` 导出的像素图逐行解码原始行号（遇到非正文行返回 `None`）。
fn decode_row_numbers(img: &tiny_skia::Pixmap) -> Vec<Option<u32>> {
    let stride = img.width() as usize * 4;
    (0..img.height() as usize)
        .map(|y| {
            let row = &img.data()[y * stride..(y + 1) * stride];
            if row[2] == 0xA5 {
                Some(u32::from(row[0]) | (u32::from(row[1]) << 8))
            } else {
                None
            }
        })
        .collect()
}

/// 回归 Repro 1a：同宽视口从 `[30, 110)` 下移到 `[50, 130)` 后再向下滚 25 行，
/// 导出行号必须精确连续 `0..155`，不得出现 `109 -> 130` 漏掉 20 行。
#[test]
fn repro_1a_vertical_shift_down_keeps_rows_continuous_0_to_155() {
    let (w, view_h) = (96u32, 80u32);
    let page = numbered_page(w, 300);
    let mut c = Canvas::new(w, params(), 30000);
    c.seed(&view(&page, w, 0, view_h));
    assert_eq!(
        c.push(&view(&page, w, 30, view_h), view_h),
        Step::Appended { offset: 30, rows: 30 }
    );
    assert_eq!(c.height(), 110);

    // 视口下移到 [50, 130)：与已提交画布 [0, 110) 重叠 60 行，自动补齐已露出的 [110, 130)
    c.resync_reference(&view(&page, w, 50, view_h), view_h)
        .expect("下移重叠选区重同步应成功");
    assert_eq!(c.height(), 130);

    // 继续向下滚 25 行到 [75, 155)
    assert_eq!(
        c.push(&view(&page, w, 75, view_h), view_h),
        Step::Appended { offset: 25, rows: 25 }
    );
    assert_eq!(c.height(), 155);

    let img = c.to_pixmap().expect("画布可导出");
    let rows = decode_row_numbers(&img);
    let expected: Vec<Option<u32>> = (0..155).map(Some).collect();
    assert_eq!(rows, expected, "下移选区后再滚动必须保持 0..155 逐行连续");
    let stride = w as usize * 4;
    assert_eq!(img.data(), &page[..155 * stride]);
}

/// 回归 Repro 1b：同宽视口从 `[30, 110)` 上移到 `[10, 90)` 后再向下滚 25 行到 `[35, 115)`，
/// 不得把 `90..110` 重复接在 `109` 后面，导出行号必须精确连续 `0..115`。
#[test]
fn repro_1b_vertical_shift_up_avoids_duplicating_rows() {
    let (w, view_h) = (96u32, 80u32);
    let page = numbered_page(w, 300);
    let mut c = Canvas::new(w, params(), 30000);
    c.seed(&view(&page, w, 0, view_h));
    assert_eq!(
        c.push(&view(&page, w, 30, view_h), view_h),
        Step::Appended { offset: 30, rows: 30 }
    );
    assert_eq!(c.height(), 110);

    // 视口上移到 [10, 90)：画布仍保留 0..110，同步记录末尾已领先 20 行
    c.resync_reference(&view(&page, w, 10, view_h), view_h)
        .expect("上移重叠选区重同步应成功");
    assert_eq!(c.height(), 110);

    // 向下滚 25 行到 [35, 115)：仅追加真正新增的 5 行 [110, 115)
    assert_eq!(
        c.push(&view(&page, w, 35, view_h), view_h),
        Step::Appended { offset: 25, rows: 5 }
    );
    assert_eq!(c.height(), 115);

    let img = c.to_pixmap().expect("画布可导出");
    let rows = decode_row_numbers(&img);
    let expected: Vec<Option<u32>> = (0..115).map(Some).collect();
    assert_eq!(rows, expected, "上移选区后再滚动必须保持 0..115 无重复");
    let stride = w as usize * 4;
    assert_eq!(img.data(), &page[..115 * stride]);
}

/// 回归 Repro 1 无重叠与重复歧义保护：偏移过大或周期重复无法唯一定位时必须拒绝盲接并保持原画布完好。
#[test]
fn repro_1_refuses_no_overlap_and_ambiguous_shift_keeping_canvas_intact() {
    let (w, view_h) = (96u32, 80u32);
    let page = numbered_page(w, 400);
    let mut c = Canvas::new(w, params(), 30000);
    c.seed(&view(&page, w, 0, view_h));
    assert_eq!(
        c.push(&view(&page, w, 30, view_h), view_h),
        Step::Appended { offset: 30, rows: 30 }
    );
    assert_eq!(c.height(), 110);

    // 偏移到 [220, 300)，与 [0, 110) 毫无重叠：拒绝并保持原参考帧可用
    let err = c
        .resync_reference(&view(&page, w, 220, view_h), view_h)
        .expect_err("无重叠平移必须报错拒绝");
    assert!(err.contains("未找到重叠"), "错误提示应说明未找到重叠：{err}");
    assert_eq!(c.height(), 110);
    // 原参考帧 [30, 110) 完好无损，继续滚到 [55, 135) 仍能正常续接
    assert_eq!(
        c.push(&view(&page, w, 55, view_h), view_h),
        Step::Appended { offset: 25, rows: 25 }
    );
    assert_eq!(c.height(), 135);
    let img = c.to_pixmap().expect("画布可导出");
    assert_eq!(decode_row_numbers(&img), (0..135).map(Some).collect::<Vec<_>>());

    // 周期重复内容：同一 40 行纹理在画布中出现两次，重同步到一个 40 行窗口时应判为不唯一并拒绝
    let period = 40u32;
    let unit = numbered_page(w, period);
    let mut periodic = Vec::with_capacity(unit.len() * 4);
    for _ in 0..4 {
        periodic.extend_from_slice(&unit);
    }
    let mut cp = Canvas::new(w, params(), 30000);
    cp.seed(&view(&periodic, w, 0, 80));
    // 先铺成 100 行，使 40 行模板在 [0..40) 与 [40..80) 精确重复
    assert_eq!(
        cp.push(&view(&periodic, w, 20, 80), 80),
        Step::Appended { offset: 20, rows: 20 }
    );
    let ambig = cp
        .resync_reference(&view(&periodic, w, 0, 40), 40)
        .expect_err("周期重复窗口应因重叠不唯一被拒绝");
    assert!(ambig.contains("不唯一"), "错误提示应说明不唯一：{ambig}");
}

/// 回归 Repro 1c：横向模式下同高选区右移 `[30, 110)` -> `[50, 130)` 再右滚 25 列，
/// 以及左移 `[30, 110)` -> `[10, 90)` 再右滚 25 列，导出列号必须逐列连续无缺无重。
#[test]
fn repro_1c_horizontal_shift_right_and_left_keep_columns_continuous() {
    use super::super::session::{RegionChangeOutcome, Session, Source};

    struct NumberedWideSource {
        total_w: u32,
        h: u32,
        view_w: u32,
        offsets: Vec<u32>,
        idx: usize,
    }

    impl NumberedWideSource {
        fn pixel(x: u32, y: u32) -> [u8; 4] {
            if y == 0 {
                [(x & 0xff) as u8, ((x >> 8) & 0xff) as u8, 0x5A, 255]
            } else {
                [
                    ((x * 29 + y * 7) & 0xff) as u8,
                    ((x * 53 + y * 11) & 0xff) as u8,
                    ((x * 17 + y * 3) & 0xff) as u8,
                    255,
                ]
            }
        }
    }

    impl Source for NumberedWideSource {
        fn capture(&mut self) -> Result<Vec<u8>, String> {
            let off = self.offsets[self.idx.min(self.offsets.len() - 1)];
            if self.idx + 1 < self.offsets.len() {
                self.idx += 1;
            }
            assert!(off + self.view_w <= self.total_w);
            let mut out = Vec::with_capacity((self.view_w * self.h * 4) as usize);
            for y in 0..self.h {
                for x in 0..self.view_w {
                    out.extend_from_slice(&Self::pixel(off + x, y));
                }
            }
            Ok(out)
        }
    }

    let decode_cols = |img: &tiny_skia::Pixmap| -> Vec<Option<u32>> {
        (0..img.width())
            .map(|x| {
                let px = img.pixel(x, 0).unwrap();
                if px.blue() == 0x5A {
                    Some(u32::from(px.red()) | (u32::from(px.green()) << 8))
                } else {
                    None
                }
            })
            .collect()
    };

    // 横向右移：[0, 80) -> [30, 110) -> 调整选区右移到 [50, 130) -> 右滚 25 到 [75, 155)
    let (view_w, h) = (80u32, 96u32);
    let src_init = NumberedWideSource {
        total_w: 300,
        h,
        view_w,
        offsets: vec![0, 30],
        idx: 0,
    };
    let mut s_right = Session::with_source(Box::new(src_init), view_w, h, 30000).unwrap();
    assert!(s_right.toggle_horizontal());
    s_right.tick();
    s_right.tick();
    assert_eq!(s_right.height(), 110);

    let src_shifted_right = NumberedWideSource {
        total_w: 300,
        h,
        view_w,
        offsets: vec![50, 75],
        idx: 0,
    };
    assert_eq!(
        s_right
            .apply_region_change_with_source(Box::new(src_shifted_right), view_w, h)
            .expect("横向右移重同步应成功"),
        RegionChangeOutcome::PreservedCanvas
    );
    s_right.tick();
    let img_r = s_right.result().expect("导出横向结果");
    assert_eq!((img_r.width(), img_r.height()), (155, h));
    assert_eq!(decode_cols(&img_r), (0..155).map(Some).collect::<Vec<_>>());

    // 横向左移：[0, 80) -> [30, 110) -> 调整选区左移到 [10, 90) -> 右滚 25 到 [35, 115)
    let src_init2 = NumberedWideSource {
        total_w: 300,
        h,
        view_w,
        offsets: vec![0, 30],
        idx: 0,
    };
    let mut s_left = Session::with_source(Box::new(src_init2), view_w, h, 30000).unwrap();
    assert!(s_left.toggle_horizontal());
    s_left.tick();
    s_left.tick();
    assert_eq!(s_left.height(), 110);

    let src_shifted_left = NumberedWideSource {
        total_w: 300,
        h,
        view_w,
        offsets: vec![10, 35],
        idx: 0,
    };
    assert_eq!(
        s_left
            .apply_region_change_with_source(Box::new(src_shifted_left), view_w, h)
            .expect("横向左移重同步应成功"),
        RegionChangeOutcome::PreservedCanvas
    );
    s_left.tick();
    let img_l = s_left.result().expect("导出横向结果");
    assert_eq!((img_l.width(), img_l.height()), (115, h));
    assert_eq!(decode_cols(&img_l), (0..115).map(Some).collect::<Vec<_>>());
}

/// 回归 Repro 2：100 行视口每次滚 20 行，12px 临时底栏出现 -> 保持 -> 消失，
/// 导出结果必须 0 行底栏像素残留，且正文行号 0..200 完全连续（杜绝 `147 -> 160` 跳号）。
#[test]
fn repro_2_transient_dynamic_footer_leaves_zero_bar_pixels_and_zero_missing_rows() {
    let (w, view_h, step, bar_h) = (128u32, 100u32, 20u32, 12u32);
    let page = numbered_page(w, 320);
    let bar_pixel = |x: u32| [240u8, 35u8, ((x * 13) & 0xff) as u8, 255u8];
    let want_bar_row: Vec<u8> = (0..w).flat_map(bar_pixel).collect();

    let make_frame = |y0: u32, with_bar: bool| -> Vec<u8> {
        let mut f = view(&page, w, y0, view_h);
        if with_bar {
            for y in (view_h - bar_h)..view_h {
                for x in 0..w {
                    let o = (y as usize * w as usize + x as usize) * 4;
                    f[o..o + 4].copy_from_slice(&bar_pixel(x));
                }
            }
        }
        f
    };

    let mut c = Canvas::new(w, params(), 30000);
    // y=0（无栏）-> y=20（无栏）-> y=40（底栏出现）-> y=60（底栏保持）-> y=80（底栏消失）-> y=100（无栏）
    c.seed(&make_frame(0, false));
    assert_eq!(
        c.push(&make_frame(step, false), view_h),
        Step::Appended { offset: 20, rows: 20 }
    );
    assert_eq!(
        c.push(&make_frame(2 * step, true), view_h),
        Step::Appended { offset: 20, rows: 20 }
    );
    assert_eq!(
        c.push(&make_frame(3 * step, true), view_h),
        Step::Appended { offset: 20, rows: 20 }
    );
    assert_eq!(
        c.push(&make_frame(4 * step, false), view_h),
        Step::Appended { offset: 20, rows: 32 }
    );
    assert_eq!(
        c.push(&make_frame(5 * step, false), view_h),
        Step::Appended { offset: 20, rows: 20 }
    );

    assert_eq!(c.height(), 200);
    let img = c.to_pixmap().expect("画布可导出");
    let stride = w as usize * 4;
    let bar_hits = (0..img.height())
        .filter(|&y| &img.data()[y as usize * stride..(y as usize + 1) * stride] == want_bar_row.as_slice())
        .count();
    assert_eq!(bar_hits, 0, "临时底栏消失后画布不得残留任何底栏像素");

    let rows = decode_row_numbers(&img);
    let expected: Vec<Option<u32>> = (0..200).map(Some).collect();
    assert_eq!(rows, expected, "正文行号必须 0..200 逐行连续，不能从 147 跳到 160");
    assert_eq!(img.data(), &page[..200 * stride]);
}

/// 回归 Repro 3：调整选区期间若新帧源抓帧失败（无论同宽或跨轴改宽），
/// 旧画布、旧帧源与状态必须 100% 保持原样，且后续继续滚动仍能无缝拼接。
#[test]
fn repro_3_failed_capture_during_adjust_region_keeps_prior_canvas_and_source_intact() {
    use super::super::session::{Session, Source};

    struct ScriptedSource {
        page: Vec<u8>,
        w: u32,
        h: u32,
        offsets: Vec<u32>,
        idx: usize,
    }

    impl Source for ScriptedSource {
        fn capture(&mut self) -> Result<Vec<u8>, String> {
            let off = self.offsets[self.idx.min(self.offsets.len() - 1)];
            if self.idx + 1 < self.offsets.len() {
                self.idx += 1;
            }
            Ok(view(&self.page, self.w, off, self.h))
        }
    }

    struct FailingSource;
    impl Source for FailingSource {
        fn capture(&mut self) -> Result<Vec<u8>, String> {
            Err("模拟抓帧失败".into())
        }
    }

    let (w, h) = (96u32, 80u32);
    let page = numbered_page(w, 300);
    let src = ScriptedSource {
        page: page.clone(),
        w,
        h,
        offsets: vec![0, 30, 60, 90],
        idx: 0,
    };
    let mut s = Session::with_source(Box::new(src), w, h, 30000).expect("创建会话");
    s.tick(); // seed @ 0
    s.tick(); // push @ 30 -> [0, 110)
    assert_eq!(s.height(), 110);
    let snap_before = s.result().expect("导出旧画布").data().to_vec();

    // 同宽选区调整但新帧源抓帧失败：旧画布与旧帧源必须完好无损
    assert!(
        s.apply_region_change_with_source(Box::new(FailingSource), w, 64)
            .is_err()
    );
    assert_eq!(s.height(), 110);
    assert_eq!(s.result().expect("旧画布仍可导出").data(), snap_before.as_slice());

    // 跨轴改宽选区调整但新帧源抓帧失败：旧画布同样绝不能被提前清空
    assert!(
        s.apply_region_change_with_source(Box::new(FailingSource), w + 32, h)
            .is_err()
    );
    assert_eq!(s.height(), 110);
    assert!(s.can_undo());
    assert_eq!(s.result().expect("旧画布仍可导出").data(), snap_before.as_slice());

    // 失败后原帧源与参考帧仍完好，继续滚动 @ 60 和 @ 90 应无缝续接到 [0, 170)
    s.tick();
    s.tick();
    assert_eq!(s.height(), 170);
    let img = s.result().expect("续接后导出");
    assert_eq!(decode_row_numbers(&img), (0..170).map(Some).collect::<Vec<_>>());
    let stride = w as usize * 4;
    assert_eq!(img.data(), &page[..170 * stride]);

    // 选区平移过远无重叠：Session 也必须拒绝提交、展示清晰提示并保持画布完好
    let far_src = ScriptedSource {
        page: numbered_page(w, 400),
        w,
        h,
        offsets: vec![260],
        idx: 0,
    };
    let err = s
        .apply_region_change_with_source(Box::new(far_src), w, h)
        .expect_err("无重叠平移必须拒绝");
    assert!(err.contains("未找到重叠"), "错误文本应提示未找到重叠：{err}");
    assert!(s.hint().contains("未找到重叠"), "状态条提示应可见：{}", s.hint());
    assert_eq!(s.height(), 170);
}

/// 宽静态侧栏（占左半 50% 宽度）+ 右半 50% 滚动正文（微信/T3 Code/Discord/文档分栏典型布局）：
/// 移动通道自动发现必须解锁定位，不再被静止侧栏拉入 `Failed` 或误判 `Still`。
#[test]
fn canvas_locks_split_pane_with_wide_static_sidebar() {
    let (w, view_h, step) = (320u32, 160u32, 32u32);
    let page = numbered_page(w, 500);
    let rail = 160u32; // 左半 50% 全部静止！
    let make_frame = |off: u32| -> Vec<u8> {
        let mut f = view(&page, w, off, view_h);
        for y in 0..view_h {
            for x in 0..rail {
                let o = ((y * w + x) * 4) as usize;
                // 静止侧栏带丰富文本与分隔线纹理（确保每行左侧活动段全满）
                let txt = (y % 12 < 6) && (x % 9 < 5);
                let v = if txt { 45u8 } else { 238u8 };
                f[o..o + 4].copy_from_slice(&[v, v.wrapping_add(2), v.wrapping_add(4), 255]);
            }
        }
        f
    };

    let mut c = Canvas::new(w, params(), 30000);
    c.seed(&make_frame(0));
    for k in 1..=5u32 {
        assert_eq!(
            c.push(&make_frame(k * step), view_h),
            Step::Appended {
                offset: step as i32,
                rows: step
            },
            "第 {k} 拍 50% 宽静止侧栏下必须稳定锁定 {step}px 位移"
        );
    }
    assert_eq!(c.height(), view_h + 5 * step);
}

/// 固定垂直渐变背景（模拟 Windows 11 Mica/Acrylic 或固定壁纸）：
/// 内容向上滚动时每行绝对 RGB 随屏幕 Y 漂移 ±18（击穿绝对容差），高通去均值回退必须精准锁定。
#[test]
fn canvas_locks_scrolling_over_fixed_vertical_gradient_backdrop() {
    let (w, view_h, step) = (256u32, 160u32, 30u32);
    let total_h = 400u32;
    // 构造清晰水平文字块行（行内对比度显著、行间可区分）
    let mut content = vec![0i16; (w * total_h) as usize];
    for y in 0..total_h {
        let seed = y.wrapping_mul(2_654_435_761);
        for x in 0..w {
            let block = ((seed >> ((x / 16) % 24)) & 1) == 1;
            content[(y * w + x) as usize] = if block { -70 } else { 0 };
        }
    }
    let make_frame = |off: u32| -> Vec<u8> {
        let mut f = vec![0u8; (w * view_h * 4) as usize];
        for y in 0..view_h {
            // 固定在屏幕坐标上的垂直渐变（从顶到底亮度平滑变化 64 级：移 30px 即漂移 12 级 > TOL_G=2）
            let bg = 180i16 + ((y as i16 * 64) / view_h as i16);
            for x in 0..w {
                let d = content[((off + y) * w + x) as usize];
                let v = (bg + d).clamp(0, 255) as u8;
                let o = ((y * w + x) * 4) as usize;
                f[o..o + 4].copy_from_slice(&[v, v, v, 255]);
            }
        }
        f
    };

    let mut c = Canvas::new(w, params(), 30000);
    c.seed(&make_frame(0));
    for k in 1..=4u32 {
        assert_eq!(
            c.push(&make_frame(k * step), view_h),
            Step::Appended {
                offset: step as i32,
                rows: step
            },
            "第 {k} 拍固定渐变背景上滚动必须精准锁定"
        );
    }
    assert_eq!(c.height(), view_h + 4 * step);
}

/// 非贴边二维悬浮元素（右下角「回到顶部」按钮，离底边与右边各留 16px 边距）：
/// 滚动经过它的所有正文行必须被无遮挡洁净帧像素级修复，拼接正文区域内 0 处悬浮按钮重复鬼影。
#[test]
fn canvas_heals_floating_non_edge_widget_without_repeating() {
    let (w, view_h, step) = (256u32, 200u32, 24u32);
    let page = numbered_page(w, 600);
    // 右下角悬浮按钮：x in [192, 240), y in [136, 184)（距底边 16px、距右边 16px）
    let (fx0, fy0, fw, fh) = (192u32, 136u32, 48u32, 48u32);
    let fab_color = [217u8, 119u8, 87u8, 255u8];

    let make_frame = |off: u32| -> Vec<u8> {
        let mut f = view(&page, w, off, view_h);
        for y in fy0..(fy0 + fh) {
            for x in fx0..(fx0 + fw) {
                let o = ((y * w + x) * 4) as usize;
                let border = x == fx0 || x + 1 == fx0 + fw || y == fy0 || y + 1 == fy0 + fh;
                let c = if border { [30, 30, 30, 255] } else { fab_color };
                f[o..o + 4].copy_from_slice(&c);
            }
        }
        f
    };

    let mut c = Canvas::new(w, params(), 30000);
    c.seed(&make_frame(0));
    for k in 1..=10u32 {
        assert_eq!(
            c.push(&make_frame(k * step), view_h),
            Step::Appended {
                offset: step as i32,
                rows: step
            },
            "第 {k} 拍带悬浮按钮应正常拼接"
        );
    }

    let img = c.to_pixmap().expect("画布可导出");
    assert_eq!(img.height(), view_h + 10 * step);
    let stride = w as usize * 4;
    // 在最后一次停止滚动的视口之上（所有已经滚过悬浮按钮区域的正文行 [0 .. 10*step + fy0)），
    // 悬浮按钮像素应被完全修复成真实正文（0 处重复盖章）。
    let healed_end = 10 * step + fy0;
    let mut ghost_pixels = 0u32;
    for y in 0..healed_end {
        let row = &img.data()[y as usize * stride..(y as usize + 1) * stride];
        let orig = &page[y as usize * stride..(y as usize + 1) * stride];
        for x in fx0..(fx0 + fw) {
            let o = x as usize * 4;
            if row[o..o + 4] == fab_color && orig[o..o + 4] != fab_color {
                ghost_pixels += 1;
            }
        }
    }
    assert_eq!(
        ghost_pixels, 0,
        "已滚出悬浮按钮上方的正文区 [0..{healed_end}) 不应残留任何悬浮按钮鬼影，实际残留 {ghost_pixels} 像素"
    );
}

/// 回归（Session 2/3 & Session 59 真实故障）：
/// 1. 首拍极小位移（4px）时，顶部平缓渐变正文不得被误锁成永久固定页眉；
/// 2. 缓停尾拍（offset=2, 1）不得误触发动态底栏裁掉正常正文。
#[test]
fn small_scroll_steps_never_lock_false_header_or_shrink_canvas() {
    let (w, view_h) = (160u32, 240u32);
    let total_h = 500u32;
    let mut page = numbered_page(w, total_h);
    // 顶部 90 行是纵向平缓内容（低垂直梯度，但有横向纹理）：小步长移动 4px 时原位也几乎一致
    for y in 0..90u32 {
        for x in 1..w {
            let o = ((y * w + x) * 4) as usize;
            let stripe = if (x / 12) % 2 == 0 { 220u8 } else { 140u8 };
            page[o..o + 4].copy_from_slice(&[stripe, stripe, stripe, 255]);
        }
    }

    let mut c = Canvas::new(w, params(), 30000);
    c.seed(&view(&page, w, 0, view_h));
    // 首拍仅滚 4px：经位移差分反验后，不得把顶部 90 行平缓正文误锁为固定页眉
    assert_eq!(
        c.push(&view(&page, w, 4, view_h), view_h),
        Step::Appended { offset: 4, rows: 4 }
    );
    assert_eq!(c.header_h, 0, "首拍小位移不得误锁顶部平缓正文为固定页眉");

    // 紧接着正常滚动 + 缓停尾拍 2px、1px：高度必须单调递增，不得倒退吃正文
    let mut prev_h = c.height();
    for off in [44u32, 84, 86, 87, 130] {
        let step = c.push(&view(&page, w, off, view_h), view_h);
        assert!(matches!(step, Step::Appended { .. }), "off={off} 应正常拼接：{step:?}");
        assert!(
            c.height() >= prev_h,
            "off={off} 高度不得因误检动态底栏而倒退：{prev_h} -> {}",
            c.height()
        );
        prev_h = c.height();
    }
    assert_eq!(c.height(), view_h + 130);
}
