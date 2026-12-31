// SPDX-License-Identifier: GPL-3.0-only
//! RGB32 解码布局和可见区域。H.264 解码器可以返回包含宏块填充的图像。

use windows::Win32::Media::MediaFoundation::{
    IMFMediaType, MF_E_ATTRIBUTENOTFOUND, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE, MF_MT_GEOMETRIC_APERTURE,
    MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_SUBTYPE, MFGetStrideForBitmapInfoHeader, MFVideoArea, MFVideoFormat_RGB32,
};

use super::mf_result;

#[derive(Clone, Copy)]
struct Aperture {
    origin: (u32, u32),
    size: (u32, u32),
}

impl Aperture {
    fn fits(self, coded: (u32, u32)) -> bool {
        self.origin
            .0
            .checked_add(self.size.0)
            .is_some_and(|right| right <= coded.0)
            && self
                .origin
                .1
                .checked_add(self.size.1)
                .is_some_and(|bottom| bottom <= coded.1)
    }
}

#[derive(Clone, Copy)]
pub(super) struct Layout {
    coded: (u32, u32),
    stride: i32,
    visible: Aperture,
}

impl Layout {
    pub(super) fn read(media: &IMFMediaType, size: (u32, u32)) -> Result<Self, String> {
        let subtype = mf_result(unsafe { media.GetGUID(&MF_MT_SUBTYPE) }, "读取解码视频像素格式")?;
        if subtype != MFVideoFormat_RGB32 {
            return Err(format!("解码输出需要 RGB32，当前格式为 {subtype:?}"));
        }
        let coded = frame_size(media)?;
        let stride = match unsafe { media.GetUINT32(&MF_MT_DEFAULT_STRIDE) } {
            Ok(stride) => stride as i32,
            Err(error) if error.code() == MF_E_ATTRIBUTENOTFOUND => mf_result(
                unsafe { MFGetStrideForBitmapInfoHeader(MFVideoFormat_RGB32.data1, coded.0) },
                "计算 RGB32 行距",
            )?,
            Err(error) => return Err(format!("读取 RGB32 行距失败（{error}）")),
        };
        if u64::from(stride.unsigned_abs()) < u64::from(coded.0) * 4 {
            return Err(format!("RGB32 行距 {stride} 无法容纳 {} 像素", coded.0));
        }

        let aperture = display_aperture(media, coded, Some(size))?;
        let visible = match aperture {
            Some(area) => area,
            None if is_macroblock_size(coded.0, size.0) && is_macroblock_size(coded.1, size.1) => {
                // 自身编码的 H.264 将原尺寸图像放在宏块左上角。
                Aperture { origin: (0, 0), size }
            }
            None => {
                return Err(format!(
                    "录屏视频尺寸变为 {}×{}，与原尺寸 {}×{} 不兼容",
                    coded.0, coded.1, size.0, size.1
                ));
            }
        };
        Ok(Self { coded, stride, visible })
    }

    pub(super) fn rgba(self, bytes: &[u8]) -> Result<Vec<u8>, String> {
        let (x, y) = (self.visible.origin.0 as usize, self.visible.origin.1 as usize);
        let row_len = self.visible.size.0 as usize * 4;
        let visible_h = self.visible.size.1 as usize;
        let coded_h = self.coded.1 as usize;
        let pitch = self.stride.unsigned_abs() as usize;
        let needed = pitch
            .checked_mul(coded_h - 1)
            .and_then(|n| n.checked_add(self.coded.0 as usize * 4));
        if needed.is_none_or(|n| n > bytes.len()) {
            return Err("解码视频帧的尺寸和像素缓冲不一致".into());
        }
        let mut rgba = vec![0; row_len * visible_h];
        for (index, row) in rgba.chunks_exact_mut(row_len).enumerate() {
            let display_y = index + y;
            let raw_y = if self.stride < 0 {
                coded_h - display_y - 1
            } else {
                display_y
            };
            let row_start = raw_y * pitch + x * 4;
            let source = &bytes[row_start..row_start + row_len];
            for (pixel, target) in source.as_chunks::<4>().0.iter().zip(row.as_chunks_mut::<4>().0) {
                *target = [pixel[2], pixel[1], pixel[0], 255];
            }
        }
        Ok(rgba)
    }
}

fn is_macroblock_size(coded: u32, visible: u32) -> bool {
    coded == visible || u64::from(coded) == u64::from(visible).next_multiple_of(16)
}

pub(super) fn visible_size(media: &IMFMediaType) -> Result<(u32, u32), String> {
    let coded = frame_size(media)?;
    Ok(display_aperture(media, coded, None)?.map_or(coded, |area| area.size))
}

fn frame_size(media: &IMFMediaType) -> Result<(u32, u32), String> {
    let size = mf_result(unsafe { media.GetUINT64(&MF_MT_FRAME_SIZE) }, "读取录屏尺寸")?;
    let dims = ((size >> 32) as u32, size as u32);
    if dims.0 == 0 || dims.1 == 0 {
        return Err("录屏尺寸无效".into());
    }
    Ok(dims)
}

fn display_aperture(
    media: &IMFMediaType,
    coded: (u32, u32),
    size: Option<(u32, u32)>,
) -> Result<Option<Aperture>, String> {
    for key in [MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_GEOMETRIC_APERTURE] {
        let mut bytes = [0_u8; std::mem::size_of::<MFVideoArea>()];
        let mut len = 0;
        match unsafe { media.GetBlob(&key, &mut bytes, Some(&mut len)) } {
            Err(error) if error.code() == MF_E_ATTRIBUTENOTFOUND => continue,
            Err(error) => return Err(format!("读取视频可见区域失败（{error}）")),
            Ok(()) if len as usize != bytes.len() => continue,
            Ok(()) => (),
        }
        // MFVideoArea 仅由整数成员组成，GetBlob 返回 SDK 原生结构体的字节布局。
        let area = unsafe { bytes.as_ptr().cast::<MFVideoArea>().read_unaligned() };
        if area.OffsetX.value < 0 || area.OffsetY.value < 0 || area.Area.cx <= 0 || area.Area.cy <= 0 {
            continue;
        }
        // 像素裁剪按左上像素取整。
        let result = Aperture {
            origin: (area.OffsetX.value as u32, area.OffsetY.value as u32),
            size: (area.Area.cx as u32, area.Area.cy as u32),
        };
        if result.fits(coded) && size.is_none_or(|size| size == result.size) {
            return Ok(Some(result));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crops_1088_line_rgb32_buffers_to_1080_at_either_stride_sign() {
        assert!(is_macroblock_size(1088, 1080));
        assert!(!is_macroblock_size(1090, 1080));
        for stride in [24_i32, -24] {
            for top in [0, 4] {
                let coded = (4, 1088);
                let layout = Layout {
                    coded,
                    stride,
                    visible: Aperture {
                        origin: (1, top),
                        size: (2, 1080),
                    },
                };
                let pitch = stride.unsigned_abs() as usize;
                let mut bytes = vec![0; pitch * coded.1 as usize];
                let start = |y: u32| {
                    let raw = if stride < 0 { coded.1 - y - 1 } else { y };
                    raw as usize * pitch + 4
                };
                let first = start(top);
                bytes[first..first + 4].copy_from_slice(&[9, 11, 227, 0]);
                let last = start(top + 1079) + 4;
                bytes[last..last + 4].copy_from_slice(&[201, 17, 19, 0]);
                let rgba = layout.rgba(&bytes).unwrap();
                assert_eq!(rgba.len(), 2 * 1080 * 4);
                assert_eq!(&rgba[..4], &[227, 11, 9, 255]);
                assert_eq!(&rgba[rgba.len() - 4..], &[19, 17, 201, 255]);
            }
        }
    }
}
