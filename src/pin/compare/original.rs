// SPDX-License-Identifier: GPL-3.0-only
//! 预览和最终复制共用原始像素坐标，复制时去掉交互手柄与分割线。
use super::Pixmap;

pub(super) struct Pair {
    a: Pixmap,
    b: Pixmap,
    w: u32,
    h: u32,
    pub(super) private: bool,
    pub(super) offset: Option<(i32, i32)>,
}

impl Pair {
    pub(super) fn new(a: Pixmap, b: Pixmap, private: bool) -> Self {
        Self {
            w: a.width().max(b.width()),
            h: a.height().max(b.height()),
            a,
            b,
            private,
            offset: None,
        }
    }
    pub(super) fn center(&mut self, w: u32, h: u32) {
        self.offset = Some(((self.w as i32 - w as i32) / 2, (self.h as i32 - h as i32) / 2));
    }
    pub(super) fn scroll(&mut self, delta: i32, horizontal: bool, w: u32, h: u32) {
        if let Some((x, y)) = self.offset.as_mut() {
            let (p, length, view) = if horizontal { (x, self.w, w) } else { (y, self.h, h) };
            if length > view {
                *p = (*p - delta / 2).clamp(0, (length - view) as i32);
            }
        }
    }
    pub(super) fn viewport(&self, w: u32, h: u32) -> Option<(Pixmap, Pixmap)> {
        let Some((x, y)) = self.offset else {
            return super::prepare_pair(&self.a, &self.b);
        };
        let paint = |src: &Pixmap| {
            let mut pm = Pixmap::new(w, h)?;
            pm.fill(tiny_skia::Color::from_rgba8(30, 30, 28, 255));
            let dx = ((self.w - src.width()) / 2) as i32 - x;
            let dy = ((self.h - src.height()) / 2) as i32 - y;
            for j in dy.max(0)..(dy + src.height() as i32).min(h as i32) {
                let from = dx.max(0);
                let to = (dx + src.width() as i32).min(w as i32);
                if to <= from {
                    continue;
                }
                let start = (((j - dy) as usize * src.width() as usize) + (from - dx) as usize) * 4;
                let out = (j as usize * w as usize + from as usize) * 4;
                let n = (to - from) as usize * 4;
                let src_row = &src.data()[start..start + n];
                let dst_row = &mut pm.data_mut()[out..out + n];
                // 源图为 straight RGBA：按 SourceOver 混合到深色底图上，保留透明区域底色不透穿
                for (s, d) in src_row.as_chunks::<4>().0.iter().zip(dst_row.as_chunks_mut::<4>().0) {
                    let a = u32::from(s[3]);
                    if a == 255 {
                        d.copy_from_slice(s);
                    } else if a > 0 {
                        let inv = 255 - a;
                        d[0] = ((u32::from(s[0]) * a + u32::from(d[0]) * inv + 127) / 255) as u8;
                        d[1] = ((u32::from(s[1]) * a + u32::from(d[1]) * inv + 127) / 255) as u8;
                        d[2] = ((u32::from(s[2]) * a + u32::from(d[2]) * inv + 127) / 255) as u8;
                        d[3] = 255;
                    }
                }
            }
            Some(pm)
        };
        Some((paint(&self.a)?, paint(&self.b)?))
    }

    pub(super) fn split(&self, swap: bool, split: f32, view_w: u32) -> Option<Pixmap> {
        let divider = if let Some((x, _)) = self.offset {
            x as f32 + view_w as f32 * split
        } else {
            self.w as f32 * split
        };
        let divider = divider.round().clamp(0.0, self.w as f32) as u32;
        if (self.w as u64) * (self.h as u64) > 128 * 1024 * 1024 {
            return None;
        }
        let mut result = Pixmap::new(self.w, self.h)?;
        let (a, b) = if swap { (&self.b, &self.a) } else { (&self.a, &self.b) };
        for (src, l, r) in [(a, 0, divider), (b, divider, self.w)] {
            let (x, y) = ((self.w - src.width()) / 2, (self.h - src.height()) / 2);
            let (left, right) = (x.max(l), r.min(x + src.width()));
            if right <= left {
                continue;
            }
            let n = (right - left) as usize * 4;
            for j in 0..src.height() {
                let offset = ((y + j) * self.w + left) as usize * 4;
                let start = (j * src.width() + left - x) as usize * 4;
                result.data_mut()[offset..offset + n].copy_from_slice(&src.data()[start..start + n]);
            }
        }
        Some(result)
    }
}
