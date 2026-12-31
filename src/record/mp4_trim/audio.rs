// SPDX-License-Identifier: GPL-3.0-only
//! 将裁剪区间的 PCM 样本映射到从零开始的连续时间线。

use windows::Win32::Media::MediaFoundation::{
    IMFMediaType, IMFSample, IMFSourceReader, MF_E_ATTRIBUTENOTFOUND, MF_E_INVALIDSTREAMNUMBER,
    MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_BLOCK_ALIGNMENT, MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND,
    MF_MT_SUBTYPE, MF_SOURCE_READER_FIRST_AUDIO_STREAM, MFAudioFormat_PCM, MFMediaType_Audio,
};

use super::{AudioFormat, HNS_PER_SECOND, Mp4Writer, media_type, mf_result, with_buffer};

pub(super) fn select_pcm(reader: &IMFSourceReader) -> Result<Option<AudioFormat>, String> {
    let index = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
    match unsafe { reader.GetNativeMediaType(index, 0) } {
        Ok(_) => (),
        Err(error) if error.code() == MF_E_INVALIDSTREAMNUMBER => return Ok(None),
        Err(error) => return Err(format!("读取源音频格式失败（{error}）")),
    }
    let pcm = media_type(&MFMediaType_Audio, &MFAudioFormat_PCM)?;
    mf_result(
        unsafe { pcm.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16) },
        "设置 PCM 位深",
    )?;
    mf_result(
        unsafe { reader.SetCurrentMediaType(index, None, &pcm) },
        "启用 PCM 音频解码",
    )?;
    mf_result(unsafe { reader.SetStreamSelection(index, true) }, "选择音频流")?;
    let decoded = mf_result(unsafe { reader.GetCurrentMediaType(index) }, "读取解码后的音频格式")?;
    pcm_format(&decoded).map(Some)
}

pub(super) fn pcm_format(decoded: &IMFMediaType) -> Result<AudioFormat, String> {
    let subtype = mf_result(unsafe { decoded.GetGUID(&MF_MT_SUBTYPE) }, "读取解码音频格式")?;
    if subtype != MFAudioFormat_PCM {
        return Err(format!("解码输出需要 PCM，当前格式为 {subtype:?}"));
    }
    let sample_rate = mf_result(
        unsafe { decoded.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND) },
        "读取音频采样率",
    )?;
    let channels = mf_result(
        unsafe { decoded.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS) },
        "读取音频声道数",
    )?;
    let bits = mf_result(
        unsafe { decoded.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE) },
        "读取音频位深",
    )?;
    if bits != 16 || !matches!(channels, 1 | 2) || !matches!(sample_rate, 44_100 | 48_000) {
        return Err(format!(
            "裁剪暂不支持 {sample_rate} Hz、{channels} 声道、{bits} 位的录屏音轨"
        ));
    }
    let expected_alignment = channels * 2;
    let alignment = match unsafe { decoded.GetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT) } {
        Ok(alignment) => alignment,
        Err(error) if error.code() == MF_E_ATTRIBUTENOTFOUND => expected_alignment,
        Err(error) => return Err(format!("读取 PCM 采样对齐失败（{error}）")),
    };
    if alignment != expected_alignment {
        return Err(format!(
            "PCM 每帧需要 {expected_alignment} 字节，解码格式声明 {alignment} 字节"
        ));
    }
    Ok(AudioFormat {
        sample_rate,
        channels: channels as u16,
    })
}

pub(super) struct ClipAudio {
    format: AudioFormat,
    start_hns: i64,
    written: i64,
    target: i64,
}

impl ClipAudio {
    pub(super) fn new(format: AudioFormat, start_hns: i64, end_hns: i64) -> Self {
        Self {
            format,
            start_hns,
            written: 0,
            target: audio_frame(end_hns - start_hns, format.sample_rate),
        }
    }

    pub(super) fn is_done(&self) -> bool {
        self.written >= self.target
    }

    pub(super) fn push(&mut self, writer: &mut Mp4Writer, timestamp: i64, sample: &IMFSample) -> Result<(), String> {
        let start = audio_frame(timestamp - self.start_hns, self.format.sample_rate);
        let bytes_per_frame = usize::from(self.format.channels) * 2;
        with_buffer(sample, |bytes| {
            if !bytes.len().is_multiple_of(bytes_per_frame) {
                return Err("解码得到的 PCM 样本不完整".into());
            }
            let end = (start + (bytes.len() / bytes_per_frame) as i64).min(self.target);
            let copy_start = start.max(self.written);
            if copy_start >= end {
                return Ok(());
            }
            self.silence_to(writer, copy_start)?;
            let from = (copy_start - start) as usize * bytes_per_frame;
            let to = (end - start) as usize * bytes_per_frame;
            let pcm = bytes[from..to]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| i16::from_le_bytes(*pair))
                .collect::<Vec<_>>();
            self.write(writer, &pcm)
        })
    }

    pub(super) fn finish(&mut self, writer: &mut Mp4Writer) -> Result<(), String> {
        self.silence_to(writer, self.target)
    }

    fn write(&mut self, writer: &mut Mp4Writer, pcm: &[i16]) -> Result<(), String> {
        let timestamp =
            ((i128::from(self.written) * i128::from(HNS_PER_SECOND)) / i128::from(self.format.sample_rate)) as i64;
        writer.write_audio(pcm, timestamp)?;
        self.written += (pcm.len() / usize::from(self.format.channels)) as i64;
        Ok(())
    }

    fn silence_to(&mut self, writer: &mut Mp4Writer, end: i64) -> Result<(), String> {
        if self.written < end {
            let silence = [0_i16; 4096];
            let channels = usize::from(self.format.channels);
            let max_frames = (silence.len() / channels) as i64;
            while self.written < end {
                let frames = (end - self.written).min(max_frames) as usize;
                self.write(writer, &silence[..frames * channels])?;
            }
        }
        Ok(())
    }
}

fn audio_frame(timestamp_hns: i64, sample_rate: u32) -> i64 {
    let scaled = i128::from(timestamp_hns) * i128::from(sample_rate);
    let hns = i128::from(HNS_PER_SECOND);
    ((scaled + scaled.signum() * (hns / 2)) / hns) as i64
}
