// SPDX-License-Identifier: GPL-3.0-only
//! 将 Windows 共享模式混音格式解码为双声道浮点 PCM。

use std::f32::consts::FRAC_1_SQRT_2;
use std::mem::size_of;

use windows::Win32::Media::Audio::{WAVE_FORMAT_PCM, WAVEFORMATEX, WAVEFORMATEXTENSIBLE};
use windows::Win32::Media::KernelStreaming::{
    KSDATAFORMAT_SUBTYPE_PCM, SPEAKER_BACK_LEFT, SPEAKER_BACK_RIGHT, SPEAKER_FRONT_LEFT, SPEAKER_FRONT_LEFT_OF_CENTER,
    SPEAKER_FRONT_RIGHT, SPEAKER_FRONT_RIGHT_OF_CENTER, SPEAKER_LOW_FREQUENCY, SPEAKER_SIDE_LEFT, SPEAKER_SIDE_RIGHT,
    SPEAKER_TOP_BACK_LEFT, SPEAKER_TOP_BACK_RIGHT, SPEAKER_TOP_FRONT_LEFT, SPEAKER_TOP_FRONT_RIGHT,
    WAVE_FORMAT_EXTENSIBLE,
};
use windows::Win32::Media::Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT};

pub(super) type Stereo = [f32; 2];

#[derive(Clone, Copy)]
enum Encoding {
    Pcm8,
    Pcm16,
    Pcm24,
    Pcm32,
    Float32,
}

impl Encoding {
    fn from_wave_tag(tag: u32, bits: u16) -> Result<Self, String> {
        match (tag, bits) {
            (WAVE_FORMAT_PCM, 8) => Ok(Self::Pcm8),
            (WAVE_FORMAT_PCM, 16) => Ok(Self::Pcm16),
            (WAVE_FORMAT_PCM, 24) => Ok(Self::Pcm24),
            (WAVE_FORMAT_PCM, 32) => Ok(Self::Pcm32),
            (WAVE_FORMAT_IEEE_FLOAT, 32) => Ok(Self::Float32),
            _ => Err(format!("不支持的 WASAPI 混音格式（类型 {tag:#x}，{bits} 位）")),
        }
    }

    fn decode(self, bytes: &[u8]) -> f32 {
        match self {
            Self::Pcm8 => (f32::from(bytes[0]) - 128.0) / 128.0,
            Self::Pcm16 => f32::from(i16::from_le_bytes(bytes.try_into().unwrap())) / 32768.0,
            // 按有效位在容器高位的约定读取 24/32 位 PCM。
            Self::Pcm24 => (i32::from_le_bytes([0, bytes[0], bytes[1], bytes[2]]) as f32) / 2147483648.0,
            Self::Pcm32 => (i32::from_le_bytes(bytes.try_into().unwrap()) as f32) / 2147483648.0,
            Self::Float32 => {
                let sample = f32::from_le_bytes(bytes.try_into().unwrap());
                if sample.is_finite() { sample } else { 0.0 }
            }
        }
    }
}

pub(super) struct WaveReader {
    pub rate: u32,
    pub bytes_per_frame: usize,
    bytes_per_sample: usize,
    weights: Vec<Stereo>,
    encoding: Encoding,
}

impl WaveReader {
    /// 调用方持有 WASAPI 返回的格式缓冲区。
    pub(super) unsafe fn new(ptr: *const WAVEFORMATEX) -> Result<Self, String> {
        let format = unsafe { ptr.read_unaligned() };
        let mut tag = u32::from(format.wFormatTag);
        let mut channel_mask = 0;
        if tag == WAVE_FORMAT_EXTENSIBLE {
            if usize::from(format.cbSize) < size_of::<WAVEFORMATEXTENSIBLE>() - size_of::<WAVEFORMATEX>() {
                return Err("WASAPI 扩展格式描述不完整".into());
            }
            let ext = unsafe { ptr.cast::<WAVEFORMATEXTENSIBLE>().read_unaligned() };
            let subtype = ext.SubFormat;
            tag = match subtype {
                KSDATAFORMAT_SUBTYPE_PCM => WAVE_FORMAT_PCM,
                KSDATAFORMAT_SUBTYPE_IEEE_FLOAT => WAVE_FORMAT_IEEE_FLOAT,
                _ => return Err(format!("不支持的 WASAPI 子格式 {subtype:?}")),
            };
            channel_mask = ext.dwChannelMask;
        }

        let encoding = Encoding::from_wave_tag(tag, format.wBitsPerSample)?;
        let rate = format.nSamplesPerSec;
        let channels = usize::from(format.nChannels);
        let bytes_per_sample = usize::from(format.wBitsPerSample) / 8;
        let bytes_per_frame = usize::from(format.nBlockAlign);
        if rate == 0 || channels == 0 || bytes_per_frame != channels * bytes_per_sample {
            return Err("WASAPI 格式的采样率或帧字节数无效".into());
        }
        Ok(Self {
            rate,
            bytes_per_frame,
            bytes_per_sample,
            weights: channel_weights(channels, channel_mask),
            encoding,
        })
    }

    pub(super) fn decode(&self, bytes: &[u8]) -> Vec<Stereo> {
        bytes
            .chunks_exact(self.bytes_per_frame)
            .map(|frame| {
                let mut stereo = [0.0; 2];
                for (sample, weights) in frame.chunks_exact(self.bytes_per_sample).zip(&self.weights) {
                    let sample = self.encoding.decode(sample);
                    stereo[0] += sample * weights[0];
                    stereo[1] += sample * weights[1];
                }
                stereo
            })
            .collect()
    }
}

fn channel_weights(channels: usize, mask: u32) -> Vec<Stereo> {
    if channels == 1 {
        return vec![[1.0, 1.0]];
    }
    if mask.count_ones() as usize != channels {
        let mut weights = vec![[FRAC_1_SQRT_2; 2]; channels];
        weights[0] = [1.0, 0.0];
        weights[1] = [0.0, 1.0];
        return weights;
    }

    (0..u32::BITS)
        .map(|index| 1 << index)
        .filter(|bit| mask & bit != 0)
        .map(|bit| match bit {
            SPEAKER_FRONT_LEFT => [1.0, 0.0],
            SPEAKER_FRONT_RIGHT => [0.0, 1.0],
            SPEAKER_BACK_LEFT
            | SPEAKER_FRONT_LEFT_OF_CENTER
            | SPEAKER_SIDE_LEFT
            | SPEAKER_TOP_BACK_LEFT
            | SPEAKER_TOP_FRONT_LEFT => [FRAC_1_SQRT_2, 0.0],
            SPEAKER_BACK_RIGHT
            | SPEAKER_FRONT_RIGHT_OF_CENTER
            | SPEAKER_SIDE_RIGHT
            | SPEAKER_TOP_BACK_RIGHT
            | SPEAKER_TOP_FRONT_RIGHT => [0.0, FRAC_1_SQRT_2],
            SPEAKER_LOW_FREQUENCY => [0.5, 0.5],
            _ => [FRAC_1_SQRT_2; 2],
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mono_pcm24_duplicates_signed_samples_to_both_channels() {
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 1,
            nSamplesPerSec: 48000,
            nBlockAlign: 3,
            wBitsPerSample: 24,
            ..Default::default()
        };
        let reader = unsafe { WaveReader::new(&format) }.unwrap();
        assert_eq!(reader.decode(&[0, 0, 0x80, 0, 0, 0x40]), [[-1.0, -1.0], [0.5, 0.5]]);
    }

    #[test]
    fn extensible_float32_uses_the_speaker_mask() {
        let format = WAVEFORMATEXTENSIBLE {
            Format: WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_EXTENSIBLE as u16,
                nChannels: 3,
                nSamplesPerSec: 48000,
                nBlockAlign: 12,
                wBitsPerSample: 32,
                cbSize: (size_of::<WAVEFORMATEXTENSIBLE>() - size_of::<WAVEFORMATEX>()) as u16,
                ..Default::default()
            },
            dwChannelMask: SPEAKER_FRONT_LEFT | SPEAKER_FRONT_RIGHT | 4,
            SubFormat: KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
            ..Default::default()
        };
        let reader = unsafe { WaveReader::new(&raw const format.Format) }.unwrap();
        let bytes: Vec<u8> = [0.25_f32, 0.5, 0.25].into_iter().flat_map(f32::to_le_bytes).collect();
        assert_eq!(
            reader.decode(&bytes),
            [[0.25 + 0.25 * FRAC_1_SQRT_2, 0.5 + 0.25 * FRAC_1_SQRT_2]]
        );
    }
}
