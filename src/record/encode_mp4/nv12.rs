// SPDX-License-Identifier: GPL-3.0-only
//! 顶向下的 RGBA 转为 H.264 编码器原生接收的 NV12（BT.709、视频范围）。

pub(super) fn rgba_to_nv12(src: &[u8], src_width: u32, width: u32, height: u32, dst: &mut [u8]) {
    let stride = src_width as usize * 4;
    let w = width as usize;
    let h = height as usize;
    let (luma, chroma) = dst.split_at_mut(w * h);

    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("ssse3") {
        // 输入已由写入器验证，输出为紧密排列的偶数宽高。
        unsafe { x86::convert(src, stride, w, h, luma, chroma) };
        return;
    }

    for row in (0..h).step_by(2) {
        let (y0, y1) = luma[row * w..(row + 2) * w].split_at_mut(w);
        scalar_row(
            source_row(src, stride, w, row),
            source_row(src, stride, w, row + 1),
            y0,
            y1,
            &mut chroma[(row / 2) * w..(row / 2 + 1) * w],
        );
    }
}

// 奇数高的最后一对行复用末行。奇数宽的尾像素留给标量路径。
fn source_row(src: &[u8], stride: usize, w: usize, row: usize) -> &[u8] {
    let start = row.min(src.len() / stride - 1) * stride;
    &src[start..start + stride.min(w * 4)]
}

const LUMA: [i16; 3] = [47, 157, 16];
const CB: [i16; 3] = [-26, -86, 112];
const CR: [i16; 3] = [112, -102, -10];

fn color(rgb: [u8; 3], coefficients: [i16; 3], offset: i32) -> u8 {
    let sum = i32::from(rgb[0]) * i32::from(coefficients[0])
        + i32::from(rgb[1]) * i32::from(coefficients[1])
        + i32::from(rgb[2]) * i32::from(coefficients[2]);
    (((sum + 128) >> 8) + offset) as u8
}

fn scalar_row(top: &[u8], bottom: &[u8], y0: &mut [u8], y1: &mut [u8], uv: &mut [u8]) {
    if top.len() % 8 == 4 {
        let last = top.len() / 4 - 1;
        let pair = |row: &[u8]| {
            let mut p = [0u8; 8];
            p[..4].copy_from_slice(&row[last * 4..]);
            p.copy_within(0..4, 4);
            p
        };
        scalar_row(
            &pair(top),
            &pair(bottom),
            &mut y0[last..],
            &mut y1[last..],
            &mut uv[last..],
        );
    }
    let avg = |a: u8, b: u8| -> u8 { (u16::from(a) + u16::from(b)).div_ceil(2) as u8 };
    for ((a, b), ((top_y, bottom_y), uv_pair)) in top.as_chunks::<8>().0.iter().zip(bottom.as_chunks::<8>().0).zip(
        y0.as_chunks_mut::<2>()
            .0
            .iter_mut()
            .zip(y1.as_chunks_mut::<2>().0)
            .zip(uv.as_chunks_mut::<2>().0),
    ) {
        *top_y = [color([a[0], a[1], a[2]], LUMA, 16), color([a[4], a[5], a[6]], LUMA, 16)];
        *bottom_y = [color([b[0], b[1], b[2]], LUMA, 16), color([b[4], b[5], b[6]], LUMA, 16)];
        let rgb = [0, 1, 2].map(|i| avg(avg(a[i], b[i]), avg(a[i + 4], b[i + 4])));
        *uv_pair = [color(rgb, CB, 128), color(rgb, CR, 128)];
    }
}

#[cfg(target_arch = "x86_64")]
mod x86 {
    use std::arch::x86_64::*;

    use super::{CB, CR, LUMA, scalar_row, source_row};

    #[inline(always)]
    unsafe fn coefficient_vector([r, g, b]: [i16; 3]) -> __m128i {
        unsafe { _mm_setr_epi16(r, g, b, 0, r, g, b, 0) }
    }

    #[inline(always)]
    unsafe fn convert_four(pixels: __m128i, coeff: __m128i, offset: __m128i) -> __m128i {
        unsafe {
            let zero = _mm_setzero_si128();
            let low = _mm_madd_epi16(_mm_unpacklo_epi8(pixels, zero), coeff);
            let high = _mm_madd_epi16(_mm_unpackhi_epi8(pixels, zero), coeff);
            let total = _mm_add_epi32(_mm_hadd_epi32(low, high), _mm_set1_epi32(128));
            _mm_add_epi32(_mm_srai_epi32(total, 8), offset)
        }
    }

    #[inline(always)]
    unsafe fn write_four(dst: *mut u8, values: __m128i) {
        unsafe {
            let words = _mm_packs_epi32(values, _mm_setzero_si128());
            let bytes = _mm_packus_epi16(words, _mm_setzero_si128());
            dst.cast::<i32>().write_unaligned(_mm_cvtsi128_si32(bytes));
        }
    }

    #[target_feature(enable = "ssse3")]
    pub(super) unsafe fn convert(src: &[u8], stride: usize, w: usize, h: usize, luma: &mut [u8], chroma: &mut [u8]) {
        let luma_coeff = unsafe { coefficient_vector(LUMA) };
        let cb_coeff = unsafe { coefficient_vector(CB) };
        let cr_coeff = unsafe { coefficient_vector(CR) };
        let y_offset = _mm_set1_epi32(16);
        let uv_offset = _mm_set1_epi32(128);
        let vectorized = w.min(stride / 4) & !3;

        for row in (0..h).step_by(2) {
            let (y0, y1) = luma[row * w..(row + 2) * w].split_at_mut(w);
            let top = source_row(src, stride, w, row);
            let bottom = source_row(src, stride, w, row + 1);
            let uv = &mut chroma[(row / 2) * w..(row / 2 + 1) * w];
            let p0 = top.as_ptr();
            let p1 = bottom.as_ptr();
            let t0 = y0.as_mut_ptr();
            let t1 = y1.as_mut_ptr();
            let dst = uv.as_mut_ptr();

            for x in (0..vectorized).step_by(4) {
                unsafe {
                    let first = _mm_loadu_si128(p0.add(x * 4).cast());
                    let second = _mm_loadu_si128(p1.add(x * 4).cast());
                    write_four(t0.add(x), convert_four(first, luma_coeff, y_offset));
                    write_four(t1.add(x), convert_four(second, luma_coeff, y_offset));

                    // 垂直与水平分别做 2 点平均，选偶数列生成一对交错 Cb/Cr。
                    let vertical = _mm_avg_epu8(first, second);
                    let square = _mm_avg_epu8(vertical, _mm_srli_si128(vertical, 4));
                    let cb = convert_four(square, cb_coeff, uv_offset);
                    let cr = convert_four(square, cr_coeff, uv_offset);
                    let uv0 = _mm_unpacklo_epi32(cb, cr);
                    let uv1 = _mm_unpackhi_epi32(cb, cr);
                    write_four(dst.add(x), _mm_unpacklo_epi64(uv0, uv1));
                }
            }

            if vectorized < w {
                scalar_row(
                    &top[vectorized * 4..],
                    &bottom[vectorized * 4..],
                    &mut y0[vectorized..],
                    &mut y1[vectorized..],
                    &mut uv[vectorized..],
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nv12_keeps_top_down_order_and_crops_odd_edges() {
        let source: Vec<u8> = [
            [0, 0, 0, 255],
            [255, 0, 0, 255],
            [0, 0, 235, 255],
            [255, 255, 255, 255],
            [0, 255, 0, 255],
            [0, 0, 235, 255],
            [0, 0, 235, 255],
            [0, 0, 235, 255],
            [0, 0, 235, 255],
        ]
        .into_iter()
        .flatten()
        .collect();
        let mut result = [0; 6];
        rgba_to_nv12(&source, 3, 2, 2, &mut result);
        assert_eq!(result, [16, 63, 235, 172, 100, 131]);
    }

    #[test]
    fn optimized_and_scalar_conversion_agree_for_full_blocks_and_tail() {
        let source: Vec<u8> = (0..8 * 7 * 4).map(|index| (index * 71 + 3) as u8).collect();
        let mut result = [0; 54];
        rgba_to_nv12(&source, 7, 6, 6, &mut result);
        let mut scalar = [0; 54];
        let (y, uv) = scalar.split_at_mut(36);
        for row in (0..6).step_by(2) {
            let (y0, y1) = y[6 * row..6 * (row + 2)].split_at_mut(6);
            scalar_row(
                &source[row * 28..row * 28 + 24],
                &source[(row + 1) * 28..(row + 1) * 28 + 24],
                y0,
                y1,
                &mut uv[3 * row..3 * row + 6],
            );
        }
        assert_eq!(result, scalar);
    }
}
