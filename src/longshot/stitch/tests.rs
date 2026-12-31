// SPDX-License-Identifier: GPL-3.0-only

use super::*;

/// 逐帧字节接口（测试用）：内部先把两帧算成签名。
fn locate(prev: &[u8], new: &[u8], w: u32, h: u32, fixed_top: u32, fixed_bottom: u32, params: &Params) -> Match {
    let (p, n) = (Signs::new(prev, w, h), Signs::new(new, w, h));
    super::locate(&p, &n, h, fixed_top, fixed_bottom, params)
}

fn fixed_regions(prev: &[u8], new: &[u8], w: u32, h: u32, params: &Params) -> (u32, u32) {
    let (p, n) = (Signs::new(prev, w, h), Signs::new(new, w, h));
    super::fixed_regions(&p, &n, h, params)
}

/// 造一页：每行按行号着色（R=低8位、G=高8位、B=横向渐变保证行内变化），行间可区分。
fn make_page(w: u32, page_h: u32) -> Vec<u8> {
    let mut data = vec![0u8; (w * page_h * 4) as usize];
    for y in 0..page_h {
        for x in 0..w {
            let o = ((y * w + x) * 4) as usize;
            data[o] = (y & 0xff) as u8;
            data[o + 1] = ((y >> 8) & 0xff) as u8;
            data[o + 2] = ((y * 7 + x * 13) & 0xff) as u8;
            data[o + 3] = 255;
        }
    }
    data
}

/// 截取页面的视口窗口 [y0, y0+h)。
fn viewport(page: &[u8], w: u32, y0: u32, h: u32) -> Vec<u8> {
    let stride = w as usize * 4;
    page[y0 as usize * stride..(y0 + h) as usize * stride].to_vec()
}

fn params() -> Params {
    Params {
        min_ratio: 0.6,
        min_fixed: 8,
    }
}

#[test]
fn locate_down_scroll_finds_offset() {
    let w = 64;
    let h = 60u32;
    let page = make_page(w, 400);
    let prev = viewport(&page, w, 0, h);
    let new = viewport(&page, w, 10, h);
    let m = locate(&prev, &new, w, h, 0, 0, &params());
    assert!(m.confident);
    assert_eq!(m.offset, 10);
    // 新增内容为 new 底部 [50,60) = page[60..70)
    assert_eq!(m.start, 50);
    assert_eq!(m.end, 60);
}

#[test]
fn locate_up_scroll_finds_offset() {
    let w = 64;
    let h = 60u32;
    let page = make_page(w, 400);
    let prev = viewport(&page, w, 60, h);
    let new = viewport(&page, w, 50, h);
    let m = locate(&prev, &new, w, h, 0, 0, &params());
    assert!(m.confident);
    assert_eq!(m.offset, -10);
    // 新增内容为 new 顶部 [0,10) = page[50..60)
    assert_eq!(m.start, 0);
    assert_eq!(m.end, 10);
}

#[test]
fn locate_prefers_shorter_reverse_offset_when_repeated_content_also_matches_forward() {
    let (w, h) = (64, 284);
    // 向上滚了 69 行，周期 227 行的内容也能以向下 158 行对齐。
    // 两个对齐都精确，较短位移应胜出。
    let page = make_page(w, 227).repeat(3);
    let prev = viewport(&page, w, 140, h);
    let new = viewport(&page, w, 71, h);
    let hit = locate(&prev, &new, w, h, 0, 0, &params());
    assert!(hit.confident);
    assert_eq!((hit.offset, hit.start, hit.end), (-69, 0, 69));
}

#[test]
fn locate_no_move_returns_zero() {
    let w = 64;
    let h = 60u32;
    let page = make_page(w, 200);
    let f = viewport(&page, w, 20, h);
    let m = locate(&f, &f, w, h, 0, 0, &params());
    assert!(m.confident);
    assert_eq!(m.offset, 0);
    assert_eq!(m.start, h);
    assert_eq!(m.end, h);
}

/// 纯色画面（全帧同样）：没有「有信息量行」，仍应判定为静止而不是失败。
#[test]
fn locate_uniform_page_is_still() {
    let (w, h) = (64u32, 60u32);
    let f = vec![240u8; (w * h * 4) as usize];
    let m = locate(&f, &f, w, h, 0, 0, &params());
    assert!(m.confident, "纯色画面不该报定位失败");
    assert_eq!(m.offset, 0);
}

/// 局部动画：行的一部分在变、外加整行横幅动画，定位仍应成功。
#[test]
fn locate_tolerates_animated_region() {
    let (w, h) = (64u32, 100u32);
    let page = make_page(w, 500);
    let prev = viewport(&page, w, 0, h);
    let mut new = viewport(&page, w, 15, h);
    // 行 20..70 的左侧 8..32 列在变（只影响 3/8 的分段）
    for y in 20..70u32 {
        for x in 8..32u32 {
            let o = ((y * w + x) * 4) as usize;
            new[o] ^= 0x55;
            new[o + 1] ^= 0x33;
        }
    }
    // 再加 10 行整行都在变（模拟横幅动画）
    for y in 80..90u32 {
        for x in 0..w {
            let o = ((y * w + x) * 4) as usize;
            new[o] ^= 0x77;
        }
    }
    let m = locate(&prev, &new, w, h, 0, 0, &params());
    assert!(m.confident, "局部动画不应导致定位失败");
    assert_eq!(m.offset, 15);
}

/// 滚动快一些（超过内容区一半、但仍在 1/5 重叠区内）也要能定位。
#[test]
fn locate_allows_fast_scroll() {
    let (w, h) = (64u32, 100u32);
    let page = make_page(w, 500);
    let prev = viewport(&page, w, 0, h);
    let new = viewport(&page, w, 70, h);
    let m = locate(&prev, &new, w, h, 0, 0, &params());
    assert!(m.confident);
    assert_eq!(m.offset, 70);
}

/// 大面积背景的页面（论坛帖 / 白底文档）真实滚动了，不能因为「s=0 得分低」
/// 而走「空白页」兼底分支被判成静止。
#[test]
fn locate_scrolls_page_with_large_blank_background() {
    let (w, h) = (64u32, 120u32);
    let page_h = 400u32;
    // 每 4 行 = 3 行纯白背景 + 1 行「文字」，行内容按索引区分
    let mut page = vec![250u8; (w * page_h * 4) as usize];
    for y in (3..page_h).step_by(4) {
        for x in 0..w {
            let o = ((y * w + x) * 4) as usize;
            page[o] = (y & 0xff) as u8;
            page[o + 1] = ((y >> 8) & 0xff) as u8;
            page[o + 2] = (x * 9) as u8;
        }
    }
    let prev = viewport(&page, w, 0, h);
    // 向下滚 60 行（4 的倍数，背景行仍能对齐）
    let new = viewport(&page, w, 60, h);
    let m = locate(&prev, &new, w, h, 0, 0, &params());
    assert!(m.confident, "大面积背景页面的真实滚动不应判失败");
    assert_eq!(m.offset, 60, "应找出真实位移，而不是判「没动」");
}

/// 粘滞侧栏：页面滚了、左侧几列却逐行没变（且有字）→ 应被识别为可遮掉的静态列。
#[test]
fn static_columns_finds_sticky_sidebar() {
    let (w, h) = (64u32, 100u32);
    let page = make_page(w, 260);
    let rail = 16u32;
    let frame = |off: u32| -> Vec<u8> {
        let mut f = viewport(&page, w, off, h);
        for y in 0..h {
            for x in 0..rail {
                let o = ((y * w + x) * 4) as usize;
                // 背景 + 隔几行一行「文字」，模拟侧栏的菜单项
                let v = if y % 10 == 0 && (2..12).contains(&x) { 20 } else { 200 };
                f[o] = v;
                f[o + 1] = v;
                f[o + 2] = v;
                f[o + 3] = 255;
            }
        }
        f
    };
    let masks = static_columns(&frame(0), &frame(61), w, h, 0, 0, 61);
    assert_eq!(masks.len(), 1, "应只识别出一段粘滞列，实际 {masks:?}");
    assert_eq!((masks[0].0, masks[0].1), (2, 12), "只遮有文字的列");
}

/// 纯色列（白底正文里的白列、侧栏空白边材）不遮：后面段落里可能有真实内容。
#[test]
fn static_columns_ignores_uniform_columns() {
    let (w, h) = (64u32, 100u32);
    let page = make_page(w, 260);
    let frame = |off: u32| -> Vec<u8> {
        let mut f = viewport(&page, w, off, h);
        for y in 0..h {
            for x in 0..16u32 {
                let o = ((y * w + x) * 4) as usize;
                f[o] = 200;
                f[o + 1] = 200;
                f[o + 2] = 200;
                f[o + 3] = 255;
            }
        }
        f
    };
    assert!(
        static_columns(&frame(0), &frame(60), w, h, 0, 0, 60).is_empty(),
        "纯色列不该被当成粘滞内容"
    );
}

/// 完全静止的一对帧（根本没滚）：不能把整屏当成「静态列」遮掉。
#[test]
fn static_columns_ignores_unscrolled_pair() {
    let (w, h) = (64u32, 100u32);
    let page = make_page(w, 140);
    let f = viewport(&page, w, 0, h);
    assert!(
        static_columns(&f, &f, w, h, 0, 0, 0).is_empty(),
        "整帧没变时不应遮任何列"
    );
}

#[test]
fn static_columns_preserves_scrolling_periodic_lanes() {
    let (w, h, shift) = (64u32, 360u32, 180u32);
    let mut page = make_page(w, h + shift);
    // 两条各 10 像素宽的低位标记随页面滚动，滚动 180 行时两个低位恰好保持同相。
    for y in 0..h + shift {
        let code = y * 7919 + 911;
        for x in 8..28 {
            let bit = (x - 8) / 10;
            let shade = if code & (1 << bit) == 0 { 0 } else { 255 };
            let index = ((y * w + x) * 4) as usize;
            page[index..index + 4].copy_from_slice(&[shade, shade, shade, 255]);
        }
    }
    let prev = viewport(&page, w, 0, h);
    let next = viewport(&page, w, shift, h);
    assert!(static_columns(&prev, &next, w, h, 0, 0, shift as i32).is_empty());
    assert!(static_columns(&next, &prev, w, h, 0, 0, -(shift as i32)).is_empty());
}

#[test]
fn fixed_regions_detects_header_footer() {
    let w = 64;
    let h = 80u32;
    // 页面：10 行固定页眉(值=900)、60 行内容、10 行固定页脚(值=901)
    let mut page = vec![0u8; (w * h * 4) as usize];
    for y in 0..10 {
        for x in 0..w {
            let o = ((y * w + x) * 4) as usize;
            page[o] = 200;
            page[o + 1] = 201;
            page[o + 2] = (x * 5) as u8;
            page[o + 3] = 255;
        }
    }
    for y in 10..70 {
        for x in 0..w {
            let o = ((y * w + x) * 4) as usize;
            page[o] = (y) as u8;
            page[o + 1] = (y >> 8) as u8;
            page[o + 2] = (x * 3) as u8;
            page[o + 3] = 255;
        }
    }
    for y in 70..80 {
        for x in 0..w {
            let o = ((y * w + x) * 4) as usize;
            page[o] = 202;
            page[o + 1] = 203;
            page[o + 2] = (x * 7) as u8;
            page[o + 3] = 255;
        }
    }
    // 第二帧整体下移 5 行（但页眉/页脚保留在原位）
    let mut frame2 = page.clone();
    for y in 10..70 {
        for x in 0..w {
            let o = ((y * w + x) * 4) as usize;
            frame2[o] = (y + 5) as u8;
            frame2[o + 1] = ((y + 5) >> 8) as u8;
            frame2[o + 2] = (x * 3) as u8;
            frame2[o + 3] = 255;
        }
    }
    let (t, b) = fixed_regions(&page, &frame2, w, h, &params());
    assert_eq!(t, 10);
    assert_eq!(b, 10);
}

/// 页眉里有一小块动画（logo 旋转）：不应因此认为页眉不固定。
#[test]
fn fixed_regions_tolerates_header_animation() {
    let w = 64;
    let h = 80u32;
    let hdr = 10u32;
    // 帧内容：页眉恒定（行内横向渐变）、内容行按「内容行号」着色。
    let frame = |shift: u32| -> Vec<u8> {
        let mut data = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let o = ((y * w + x) * 4) as usize;
                if y < hdr {
                    data[o] = 200;
                    data[o + 1] = 201;
                    data[o + 2] = (x * 5) as u8;
                } else {
                    let g = y - hdr + shift;
                    data[o] = (g & 0xff) as u8;
                    data[o + 1] = (g >> 8) as u8;
                    data[o + 2] = ((x * 3 + g * 7) & 0xff) as u8;
                }
                data[o + 3] = 255;
            }
        }
        data
    };
    let frame1 = frame(0);
    let mut frame2 = frame(5);
    // 页眉（行 0..10）左侧一小块在变：只影响 1 个分段
    for y in 2..8u32 {
        for x in 0..8u32 {
            let o = ((y * w + x) * 4) as usize;
            frame2[o] ^= 0xFF;
        }
    }
    let (t, _) = fixed_regions(&frame1, &frame2, w, h, &params());
    assert_eq!(t, hdr, "页眉里的小动画不应让页眉检测失效");
}

/// 反向滚动历史检索：命中更早的垂直位置并返回精确裁剪行数。
#[test]
fn history_locate_reverse_finds_earlier_position() {
    let (w, h) = (64u32, 60u32);
    let page = make_page(w, 300);
    // 画布已拼接页面 [0, 160)
    let mut hist = HistorySigs::new();
    let full = Signs::new(&page, w, 160);
    hist.append_from(&full, 0, 160);

    // 用户从底端 [100, 160) 回滚 40px 到 [60, 120)
    let back = Signs::new(&viewport(&page, w, 60, h), w, h);
    let delta = hist.locate_reverse(&back, h, 0, 0, h * 2, 4, &params());
    assert_eq!(delta, Some(40), "应精确命中回滚 40 行");

    // 超出 max_back 上限时不匹配
    let far = Signs::new(&viewport(&page, w, 0, h), w, h);
    assert_eq!(hist.locate_reverse(&far, h, 0, 0, 50, 4, &params()), None);
    // 放宽 max_back 后应命中 100 行
    assert_eq!(hist.locate_reverse(&far, h, 0, 0, h * 2, 4, &params()), Some(100));

    // 无关随机画面不应误判为回滚
    let noise: Vec<u8> = (0..(w * h * 4) as usize).map(|i| ((i * 53 + 17) % 251) as u8).collect();
    let noise_s = Signs::new(&noise, w, h);
    assert_eq!(hist.locate_reverse(&noise_s, h, 0, 0, h * 2, 4, &params()), None);
}

/// 回归：页面顶部与底部含大面积纯白留白（窄图/短回复，仅占左侧 <=3/8 宽度），
/// 且新帧发生浏览器 ClearType 次像素彩边切换（G 守恒、R/B 反向偏移）。
/// 绝不能把纯白留白误当匹配证据而选出反方向小重叠伪偏移，必须精确命中真实下滚位移。
#[test]
fn locate_ignores_blank_segment_false_match_with_cleartype_fringe() {
    let (w, h) = (240u32, 200u32);
    let total_h = 380u32;
    let mut page = vec![255u8; (w * total_h * 4) as usize];

    // 顶部 [0, 52)：左侧窄图（x in 10..68，仅占 2~3 段，右侧 5+ 段纯白）
    for y in 0..52u32 {
        for x in 10..68u32 {
            let o = ((y * w + x) * 4) as usize;
            page[o] = ((y * 5 + x * 3) & 0xff) as u8;
            page[o + 1] = ((y * 7 + 40) & 0xff) as u8;
            page[o + 2] = ((x * 11 + 20) & 0xff) as u8;
        }
    }
    // 中部 [52, 220)：全宽多列内容（类似论坛反应胶囊行）
    for y in 52..220u32 {
        for x in 8..232u32 {
            let o = ((y * w + x) * 4) as usize;
            let text_edge = (x + y * 3) % 9 < 3;
            let v = if text_edge { 110u8 } else { 242u8 };
            page[o] = v;
            page[o + 1] = v;
            page[o + 2] = v;
        }
    }
    // 底部 [220, 380)：左侧短回复（x in 12..70，右侧 5+ 段纯白，内容与顶部完全无关）
    for y in 220..total_h {
        for x in 12..70u32 {
            let o = ((y * w + x) * 4) as usize;
            page[o] = ((y * 13 + 90) & 0xff) as u8;
            page[o + 1] = ((x * 9 + 15) & 0xff) as u8;
            page[o + 2] = ((y * 3 + x * 5) & 0xff) as u8;
        }
    }

    let shift = 48u32;
    let prev = viewport(&page, w, 0, h);
    let mut new = viewport(&page, w, shift, h);

    // 模拟浏览器从灰度抗锯齿切到 ClearType 次像素抗锯齿：成对像素 R/B 反向偏移，G 保持不变
    for y in 0..h {
        for x in 8..232u32 {
            let o = ((y * w + x) * 4) as usize;
            if new[o] < 200 && new[o] == new[o + 1] && new[o + 1] == new[o + 2] {
                let d: i16 = if x % 2 == 0 { 52 } else { -52 };
                new[o] = (i16::from(new[o]) + d).clamp(0, 255) as u8;
                new[o + 2] = (i16::from(new[o + 2]) - d).clamp(0, 255) as u8;
            }
        }
    }

    let m = locate(&prev, &new, w, h, 0, 0, &params());
    assert!(m.confident, "ClearType 彩边 + 窄内容页不应定位失败");
    assert_eq!(m.offset, shift as i32, "应命中真实下滚 {shift}，而非纯白留白伪匹配");
    assert_eq!((m.start, m.end), (h - shift, h));
}

/// 回归：窄列页面（聊天窗、短代码行，仅占左侧 <= 2/8 宽度，右侧 6/8 为纯白背景）向下滚动，
/// `s=0` 不得因右侧纯白段一致而误判为静止。
#[test]
fn locate_scrolls_narrow_left_column_page_instead_of_returning_still() {
    let (w, h) = (240u32, 160u32);
    let mut page = vec![255u8; (w * 360 * 4) as usize];
    for y in 0..360u32 {
        for x in 8..56u32 {
            let o = ((y * w + x) * 4) as usize;
            page[o] = ((y * 9 + x * 5) & 0xff) as u8;
            page[o + 1] = ((y * 5 + x * 3) & 0xff) as u8;
            page[o + 2] = ((y * 11 + x * 7) & 0xff) as u8;
        }
    }
    let prev = viewport(&page, w, 0, h);
    let new = viewport(&page, w, 35, h);
    let m = locate(&prev, &new, w, h, 0, 0, &params());
    assert!(m.confident, "窄列页面滚动不应失败");
    assert_eq!(m.offset, 35, "窄列页面滚动不得误判为静止");
}

/// 回归：页面顶部是纯白留白 + 单侧粘滞侧栏细竖线、底部是纯白留白时，
/// 不得锁成固定页眉或固定页脚。
#[test]
fn fixed_regions_ignores_white_margin_and_narrow_sidebar_border() {
    let (w, h) = (240u32, 160u32);
    let mut page = vec![255u8; (w * 320 * 4) as usize];
    // 顶部 30 行与底部留白只有一条左侧 2px 灰色竖线
    for y in 0..320u32 {
        for x in 14..16u32 {
            let o = ((y * w + x) * 4) as usize;
            page[o] = 180;
            page[o + 1] = 180;
            page[o + 2] = 180;
        }
    }
    // 中间内容区有真实滚动文本
    for y in 40..220u32 {
        for x in 40..220u32 {
            let o = ((y * w + x) * 4) as usize;
            page[o] = ((y * 7 + x) & 0xff) as u8;
            page[o + 1] = ((y * 3 + x * 2) & 0xff) as u8;
            page[o + 2] = ((y * 5 + 30) & 0xff) as u8;
        }
    }
    let f1 = viewport(&page, w, 0, h);
    let f2 = viewport(&page, w, 16, h);
    let (t, b) = fixed_regions(&f1, &f2, w, h, &params());
    assert_eq!((t, b), (0, 0), "纯白留白和单侧竖线不应误检为固定页眉/页脚");
}

/// 回归：反向滚动历史检索在 ClearType 次像素抖动下仍应返回精确回滚行数（零像素漂移）。
#[test]
fn history_locate_reverse_aligns_exact_delta_under_cleartype() {
    let (w, h) = (160u32, 80u32);
    let page = make_page(w, 260);
    let mut hist = HistorySigs::new();
    let full = Signs::new(&page, w, 180);
    hist.append_from(&full, 0, 180);

    let mut back = viewport(&page, w, 63, h);
    for y in 0..h {
        for x in 0..w {
            let o = ((y * w + x) * 4) as usize;
            let d: i16 = if x % 2 == 0 { 12 } else { -12 };
            back[o] = (i16::from(back[o]) + d).clamp(0, 255) as u8;
            back[o + 2] = (i16::from(back[o + 2]) - d).clamp(0, 255) as u8;
        }
    }
    let back_s = Signs::new(&back, w, h);
    // 画布底端在 180，回滚到 [63, 143) -> delta = 180 - 143 = 37
    let delta = hist.locate_reverse(&back_s, h, 0, 0, h * 4, 4, &params());
    assert_eq!(delta, Some(37), "回滚检索应精确命中 37 行，无接缝漂移");
}

/// 静态列检测容忍每通道 <= 8 的 HDR/抗锯齿微抖动，但超过容差的变化仍按滚动内容处理。
#[test]
fn static_columns_tolerates_small_channel_jitter() {
    let (w, h) = (64u32, 100u32);
    let page = make_page(w, 260);
    let rail = 16u32;
    let build = |off: u32, jitter: i16| -> Vec<u8> {
        let mut f = viewport(&page, w, off, h);
        for y in 0..h {
            for x in 0..rail {
                let o = ((y * w + x) * 4) as usize;
                let base = if y % 10 == 0 && (2..12).contains(&x) {
                    20i16
                } else {
                    200i16
                };
                let v = (base + if y % 2 == 0 { jitter } else { -jitter }).clamp(0, 255) as u8;
                f[o] = v;
                f[o + 1] = v;
                f[o + 2] = v;
                f[o + 3] = 255;
            }
        }
        f
    };

    // 单通道抖动 ±3（<= 8）：侧栏文字仍应稳定识别为静态列，空白边列不误报为 varied
    let masks = static_columns(&build(0, 0), &build(61, 3), w, h, 0, 0, 61);
    assert_eq!(masks.len(), 1, "轻微通道抖动下仍应识别侧栏，实际 {masks:?}");
    assert_eq!((masks[0].0, masks[0].1), (2, 12));

    // 单通道变化 ±12（> 8）：不再视为静态列
    let too_noisy = static_columns(&build(0, 0), &build(61, 12), w, h, 0, 0, 61);
    assert!(too_noisy.is_empty(), "超出容差的变化不应被判为静态列：{too_noisy:?}");
}

/// 动态粘滞带检测：识别中途出现的顶部吸顶栏与底部浮栏，同时拒绝纯白留白与静止整帧。
#[test]
fn dynamic_fixed_regions_detects_mid_scroll_bars_and_rejects_flat_margins() {
    let (w, h) = (128u32, 120u32);
    let page = make_page(w, 300);

    // 在已有 10px 固定页眉下，再叠 14px 动态吸顶栏与 12px 底部浮栏
    let make_frame = |off: u32| -> Vec<u8> {
        let mut f = viewport(&page, w, off, h);
        for y in 0..10u32 {
            for x in 0..w {
                let o = ((y * w + x) * 4) as usize;
                f[o..o + 4].copy_from_slice(&[190, 195, (x * 5) as u8, 255]);
            }
        }
        for y in 10..24u32 {
            for x in 0..w {
                let o = ((y * w + x) * 4) as usize;
                f[o..o + 4].copy_from_slice(&[60, 120, (x * 9) as u8, 255]);
            }
        }
        for y in (h - 12)..h {
            for x in 0..w {
                let o = ((y * w + x) * 4) as usize;
                f[o..o + 4].copy_from_slice(&[40, 80, (x * 11) as u8, 255]);
            }
        }
        f
    };

    let f1 = Signs::new(&make_frame(0), w, h);
    let f2 = Signs::new(&make_frame(20), w, h);
    assert_eq!(dynamic_fixed_regions(&f1, &f2, h, 10, 0, &params()), (24, 12));

    // 两帧完全静止时不得把全屏判成动态固定带
    assert_eq!(dynamic_fixed_regions(&f1, &f1, h, 10, 0, &params()), (10, 0));

    // 纯白留白区不得误判为动态粘滞带
    let white_frame = |off: u32| -> Vec<u8> {
        let mut f = viewport(&page, w, off, h);
        for y in (0..18u32).chain((h - 16)..h) {
            for x in 0..w {
                let o = ((y * w + x) * 4) as usize;
                f[o..o + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
        f
    };
    let w1 = Signs::new(&white_frame(0), w, h);
    let w2 = Signs::new(&white_frame(20), w, h);
    assert_eq!(dynamic_fixed_regions(&w1, &w2, h, 0, 0, &params()), (0, 0));
}
