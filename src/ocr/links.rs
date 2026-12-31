// SPDX-License-Identifier: GPL-3.0-only
//! 识别截图中的 HTTP(S) 链接。中英文交界处的空格在 OCR 后经常消失。
use super::OcrLine;
use tiny_skia::Pixmap;

fn is_url_stop(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '<' | '>'
                | '"'
                | '\''
                | '，'
                | '。'
                | '；'
                | '：'
                | '、'
                | '！'
                | '？'
                | '（'
                | '）'
                | '「'
                | '」'
                | '『'
                | '』'
                | '《'
                | '》'
                | '【'
                | '】'
                | '“'
                | '”'
                | '‘'
                | '’'
        )
}

pub(super) fn first(text: &str) -> Option<&str> {
    text.match_indices("http").find_map(|(at, _)| {
        if text[..at].ends_with(|c: char| c.is_ascii_alphanumeric() || c == '_') {
            return None;
        }
        // 在空白、引号与中文句末/成对标点处截断，同时保留合法中文路径与国际化域名。
        let mut url = text[at..].split(is_url_stop).next()?;
        loop {
            let trimmed = url.trim_end_matches([',', ';', '.']);
            let next = if let Some(stripped) = trimmed.strip_suffix(')') {
                let open = trimmed.bytes().filter(|&b| b == b'(').count();
                let close = trimmed.bytes().filter(|&b| b == b')').count();
                if close > open { stripped } else { trimmed }
            } else if let Some(stripped) = trimmed.strip_suffix(']') {
                let open = trimmed.bytes().filter(|&b| b == b'[').count();
                let close = trimmed.bytes().filter(|&b| b == b']').count();
                if close > open { stripped } else { trimmed }
            } else {
                trimmed
            };
            if next.len() == url.len() {
                break;
            }
            url = next;
        }
        let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))?;
        let host = rest.split(['/', '?', '#']).next()?;
        (!host.is_empty() && !url.contains(['\\', '\0'])).then_some(url)
    })
}

/// 仅对协议分隔符里的可疑竖笔画核对原图。只替换等长 ASCII，字符框和选字偏移不变。
pub(super) fn check_slashes(line: &mut OcrLine, image: &Pixmap) {
    if !line.text.contains("http") {
        return;
    }
    for pair in line.chars.windows(2) {
        let start = pair[0].byte_start;
        let end = pair[1].byte_end;
        let Some(&[a, b]) = line.text.as_bytes().get(start..end) else {
            continue;
        };
        if !matches!(
            (a, b),
            (b'/', b'l' | b'I' | b'1' | b'|') | (b'l' | b'I' | b'1' | b'|', b'/')
        ) {
            continue;
        }
        let prefix = &line.text[..start];
        if (prefix.ends_with("https:") || prefix.ends_with("http:"))
            && parallel_slashes(image, pair[0].rect, pair[1].rect)
        {
            line.text.replace_range(start..end, "//");
        }
    }
}

/// 按行测量两笔之间的空隙。两侧边缘都必须向左倾斜，且斜率近似。
/// 若只有一条斜线、对比度太低或定位框不可靠，保留识别原文。
fn parallel_slashes(image: &Pixmap, left: [f32; 4], right: [f32; 4]) -> bool {
    let x0 = left[0].ceil() as u32;
    let x1 = (right[2] as u32).min(image.width());
    let y0 = left[1].max(right[1]).ceil() as u32;
    let y1 = (left[3].min(right[3]) as u32).min(image.height());
    let h = y1.saturating_sub(y0);
    if !(10..=256).contains(&h) || !(6..=h).contains(&x1.saturating_sub(x0)) {
        return false;
    }
    let mid = x0 + (x1 - x0) / 2;
    let pixels = image.data().as_chunks::<4>().0;
    let stride = image.width() as usize;
    let bg = pixels[y0 as usize * stride + x0 as usize];
    let mut first = None;
    let mut rows = 0;
    for y in y0..y1 {
        let row = &pixels[y as usize * stride..];
        let ink = |&x: &u32| (0..3).any(|i| bg[i].abs_diff(row[x as usize][i]) > 64);
        let (Some(l), Some(r)) = ((x0..mid).rfind(ink), (mid..x1).find(ink)) else {
            continue;
        };
        if r - l < 3 || r - l > h / 2 {
            continue;
        }
        let (top, l0, r0) = *first.get_or_insert((y, l, r));
        if (r - l).abs_diff(r0 - l0) > 1 {
            continue;
        }
        let span = y - top;
        rows += 1;
        if span * 2 < h || rows * 4 < span * 3 {
            continue;
        }
        let dl = l0.saturating_sub(l);
        let dr = r0.saturating_sub(r);
        if dl.min(dr) * 7 >= span && dl.max(dr) * 2 <= span && dl.abs_diff(dr) <= 1 {
            return true;
        }
    }
    false
}
