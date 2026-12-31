// SPDX-License-Identifier: GPL-3.0-only
//! Windows 原生 Media Foundation H.264 MP4 编码器（`IMFSinkWriter`），
//! 会话内带超时探测硬件 H.264 MFT，异常或超时自动回退系统软件编码器，无外部二进制依赖。

mod hw_probe;
mod nv12;
mod staged;

use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU8, Ordering};

use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::Media::MediaFoundation::{
    IMFAttributes, IMFByteStream, IMFMediaType, IMFSample, IMFSinkWriter, MF_LOW_LATENCY, MF_MT_AAC_PAYLOAD_TYPE,
    MF_MT_ALL_SAMPLES_INDEPENDENT, MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE,
    MF_MT_AUDIO_BLOCK_ALIGNMENT, MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_AVG_BITRATE,
    MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_MPEG2_PROFILE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_NOMINAL_RANGE,
    MF_MT_VIDEO_PRIMARIES, MF_MT_YUV_MATRIX, MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_VERSION, MFAudioFormat_AAC,
    MFAudioFormat_PCM, MFCreateAttributes, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
    MFCreateSinkWriterFromURL, MFMediaType_Audio, MFMediaType_Video, MFNominalRange_16_235, MFSTARTUP_NOSOCKET,
    MFShutdown, MFStartup, MFVideoFormat_H264, MFVideoFormat_NV12, MFVideoInterlace_Progressive,
    MFVideoPrimaries_BT709, MFVideoTransFunc_709, MFVideoTransferMatrix_BT709, eAVEncH264VProfile_Main,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::core::HSTRING;

use super::frames::FrameSource;
use nv12::rgba_to_nv12;
use staged::StagedOutput;

/// 1 毫秒对应的 Media Foundation 100 纳秒时间单位数。
const HNS_PER_MS: i64 = 10_000;
const HNS_PER_SECOND: u64 = 10_000_000;

/// COM 线程初始化守卫（确保退出时按需配对 `CoUninitialize`）。
pub(super) struct ComGuard {
    uninit: bool,
    _thread: PhantomData<Rc<()>>,
}

impl ComGuard {
    pub(super) fn init() -> Result<Self, String> {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_ok() {
            Ok(Self {
                uninit: true,
                _thread: PhantomData,
            })
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self {
                uninit: false,
                _thread: PhantomData,
            })
        } else {
            Err(format!("COM 初始化失败：0x{:08X}", hr.0 as u32))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.uninit {
            unsafe { CoUninitialize() };
        }
    }
}

/// Media Foundation 生命周期守卫（所有退出路径均执行 `MFShutdown`）。
pub(super) struct MfGuard;

impl MfGuard {
    pub(super) fn start() -> Result<Self, String> {
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) }.map_err(|e| format!("Media Foundation 启动失败：{e}"))?;
        Ok(Self)
    }
}

impl Drop for MfGuard {
    fn drop(&mut self) {
        let _ = unsafe { MFShutdown() };
    }
}

#[inline]
const fn pack_u64(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | (lo as u64)
}

/// H.264 要求的偶数像素宽高（边缘复制最后一行或列，不裁去内容）。
pub(crate) const fn even_dimensions(w: u32, h: u32) -> (u32, u32) {
    (w.saturating_add(1) & !1, h.saturating_add(1) & !1)
}

/// 按分辨率与帧率估算合理码率（1.5 Mbps ..= 12 Mbps）。
pub(crate) fn target_bitrate(ew: u32, eh: u32, fps: u32) -> u32 {
    let px_per_sec = (ew as u64).saturating_mul(eh as u64).saturating_mul(fps.max(1) as u64);
    (px_per_sec / 4).clamp(1_500_000, 12_000_000) as u32
}

/// 将录制帧序列编码为 Windows 原生 H.264 MP4 文件。
#[cfg(test)]
pub fn encode_mp4(
    frames: &mut dyn FrameSource,
    w: u32,
    h: u32,
    fps: u32,
    bitrate: u32,
    path: &Path,
) -> Result<(), String> {
    encode_mp4_with_progress(frames, w, h, fps, bitrate, path, None)
}

/// 将录制帧序列编码为 Windows 原生 H.264 MP4 文件，并通过 `progress` 回报真实 `0..=100%` 进度。
pub fn encode_mp4_with_progress(
    frames: &mut dyn FrameSource,
    w: u32,
    h: u32,
    fps: u32,
    bitrate: u32,
    path: &Path,
    progress: Option<&AtomicU8>,
) -> Result<(), String> {
    if frames.is_empty() {
        return Err("没有可编码的录屏帧".into());
    }
    if let Some(p) = progress {
        p.store(0, Ordering::Relaxed);
    }
    let fps = fps.max(1);
    let total = frames.len();
    let mut writer = Mp4Writer::new(path, w, h, fps, bitrate, None)?;
    let mut timestamp = 0;
    for idx in 0..total {
        let duration = i64::from(frames.delay_ms(idx).max(16)) * HNS_PER_MS;
        writer
            .write_video(frames.frame(idx)?, timestamp, duration)
            .map_err(|e| format!("第 {} 帧：{e}", idx + 1))?;
        timestamp += duration;
        if let Some(p) = progress {
            let pct = (((idx + 1) * 95) / total).min(95) as u8;
            p.store(pct, Ordering::Relaxed);
        }
    }
    if let Some(p) = progress {
        p.store(98, Ordering::Relaxed);
    }
    writer.finalize()?;
    if let Some(p) = progress {
        p.store(100, Ordering::Relaxed);
    }
    Ok(())
}

struct VideoFormat {
    source_width: u32,
    source_len: usize,
    frame_len: u32,
    width: u32,
    height: u32,
    fps: u32,
    bitrate: u32,
}

impl VideoFormat {
    fn new(w: u32, h: u32, fps: u32, bitrate: u32) -> Result<Self, String> {
        let (width, height) = even_dimensions(w, h);
        if w < 2 || h < 2 || width < w || height < h {
            return Err(format!("MP4 录制区域过小：{w}×{h}（至少 2×2 像素）"));
        }
        let source_len = (w as usize)
            .checked_mul(h as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| "MP4 帧缓冲尺寸溢出".to_string())?;
        let frame_len = width
            .checked_mul(height)
            .and_then(|pixels| pixels.checked_add(pixels / 2))
            .ok_or_else(|| "MP4 输出帧尺寸溢出".to_string())?;
        Ok(Self {
            source_width: w,
            source_len,
            frame_len,
            width,
            height,
            fps: fps.max(1),
            bitrate,
        })
    }
}

/// AAC 输入的交错 PCM16 格式。
#[derive(Clone, Copy)]
pub(super) struct AudioFormat {
    pub sample_rate: u32,
    pub channels: u16,
}

impl AudioFormat {
    fn validate(self) -> Result<Self, String> {
        if !matches!(self.sample_rate, 44_100 | 48_000) || !matches!(self.channels, 1 | 2) {
            return Err(format!(
                "AAC 音频格式不支持 {} Hz、{} 声道",
                self.sample_rate, self.channels
            ));
        }
        Ok(self)
    }

    fn time(self, frames: u64) -> i64 {
        ((u128::from(frames) * u128::from(HNS_PER_SECOND)) / u128::from(self.sample_rate)) as i64
    }
}

struct OpenSink {
    writer: IMFSinkWriter,
    _stream: IMFByteStream,
    video_index: u32,
    audio_index: Option<u32>,
}

struct AudioTrack {
    format: AudioFormat,
    index: u32,
    start: Option<i64>,
    frames: u64,
}

/// 在同一录制线程上逐帧写 H.264/AAC，提交前只写同目录的临时文件。
pub(super) struct Mp4Writer {
    // COM 接口、临时文件和运行时守卫按声明顺序释放。
    sink: Option<OpenSink>,
    staged: StagedOutput,
    _mf: MfGuard,
    _com: ComGuard,
    target: PathBuf,
    video: VideoFormat,
    video_end: Option<i64>,
    next_space_check: i64,
    audio: Option<AudioTrack>,
}

impl Mp4Writer {
    pub(super) fn new(
        path: &Path,
        w: u32,
        h: u32,
        fps: u32,
        bitrate: u32,
        audio: Option<AudioFormat>,
    ) -> Result<Self, String> {
        let video = VideoFormat::new(w, h, fps, bitrate)?;
        let audio = audio.map(AudioFormat::validate).transpose()?;
        let com = ComGuard::init()?;
        let mf = MfGuard::start()?;
        let (sink, staged) = open_sink(path, &video, audio)?;
        let audio = audio.zip(sink.audio_index).map(|(format, index)| AudioTrack {
            format,
            index,
            start: None,
            frames: 0,
        });
        Ok(Self {
            sink: Some(sink),
            staged,
            _mf: mf,
            _com: com,
            target: path.to_owned(),
            video,
            video_end: None,
            next_space_check: 0,
            audio,
        })
    }

    pub(super) fn low_disk(&mut self) -> bool {
        let end = self.video_end.unwrap_or_default();
        if end < self.next_space_check {
            return false;
        }
        self.next_space_check = end.saturating_add(10_000_000);
        self.target
            .parent()
            .and_then(super::frames::free_bytes)
            .is_some_and(|free| free < super::frames::MIN_FREE_BYTES)
    }

    pub(super) fn write_video(&mut self, rgba: &[u8], pts_hns: i64, duration_hns: i64) -> Result<(), String> {
        let format = &self.video;
        if rgba.len() != format.source_len {
            return Err(format!(
                "视频帧像素长度异常：期望 {}，实际 {}",
                format.source_len,
                rgba.len()
            ));
        }
        if pts_hns < self.video_end.unwrap_or(0) || duration_hns <= 0 {
            return Err("视频帧时间戳重叠或时长无效".into());
        }
        let end = pts_hns
            .checked_add(duration_hns)
            .ok_or_else(|| "视频帧时间戳溢出".to_string())?;
        let sample = make_sample(format.frame_len, pts_hns, duration_hns, |dst| {
            rgba_to_nv12(rgba, format.source_width, format.width, format.height, dst);
        })?;
        let sink = self.sink.as_ref().expect("recording sink");
        unsafe { sink.writer.WriteSample(sink.video_index, &sample) }.map_err(|e| format!("写入 MP4 视频失败：{e}"))?;
        self.video_end = Some(end);
        Ok(())
    }

    pub(super) fn write_audio(&mut self, pcm: &[i16], pts_hns: i64) -> Result<(), String> {
        let track = self.audio.as_mut().ok_or_else(|| "MP4 没有配置音频轨".to_string())?;
        let channels = usize::from(track.format.channels);
        if pcm.is_empty() || !pcm.len().is_multiple_of(channels) {
            return Err("PCM 音频样本为空或不完整".into());
        }
        let expected = track.start.unwrap_or(pts_hns) + track.format.time(track.frames);
        if pts_hns < 0 || pts_hns != expected {
            return Err(format!("音频时间戳不连续：期望 {expected}，实际 {pts_hns}"));
        }
        let total = track.frames + (pcm.len() / channels) as u64;
        let duration_hns = track.format.time(total) - track.format.time(track.frames);
        let frame_len = u32::try_from(std::mem::size_of_val(pcm)).map_err(|_| "PCM 音频缓冲区过大".to_string())?;
        let sample = make_sample(frame_len, pts_hns, duration_hns, |dst| {
            for (value, dest) in pcm.iter().zip(dst.as_chunks_mut::<2>().0) {
                *dest = value.to_le_bytes();
            }
        })?;
        let sink = self.sink.as_ref().expect("recording sink");
        unsafe { sink.writer.WriteSample(track.index, &sample) }.map_err(|e| format!("写入 MP4 音频失败：{e}"))?;
        track.start.get_or_insert(pts_hns);
        track.frames = total;
        Ok(())
    }

    pub(super) fn finalize(mut self) -> Result<(), String> {
        self.finalize_sink()?;
        self.staged.replace(&self.target)
    }

    pub(super) fn finalize_new(mut self) -> Result<PathBuf, String> {
        self.finalize_sink()?;
        self.staged.save_new(&self.target)
    }

    fn finalize_sink(&mut self) -> Result<(), String> {
        if self.video_end.is_none() {
            return Err("没有可编码的录屏帧".into());
        }
        let sink = self.sink.take().expect("recording sink");
        unsafe { sink.writer.Finalize() }.map_err(|e| self.staged.preserve(format!("封装 MP4 文件尾失败。{e}")))
    }
}

fn open_sink(
    target: &Path,
    video: &VideoFormat,
    audio: Option<AudioFormat>,
) -> Result<(OpenSink, StagedOutput), String> {
    let use_hw = hw_probe::hw_encoder_available();
    let ((sink, staged), _) = hw_probe::open_with_hw_fallback(use_hw, |enable_hw| {
        let (staged, url, stream) = StagedOutput::open(target)?;
        let sink = setup_sink_writer(&url, stream, video, audio, enable_hw)?;
        Ok((sink, staged))
    })?;
    Ok((sink, staged))
}

/// 在独立探测线程上以 1080p NV12 绑定测试硬件 H.264 MFT 是否能及时初始化。
pub(super) fn probe_mf_hw_h264() -> Result<(), String> {
    let _com = ComGuard::init()?;
    let _mf = MfGuard::start()?;
    let probe_video = VideoFormat::new(1920, 1080, 30, target_bitrate(1920, 1080, 30))?;
    let probe_target = std::env::temp_dir().join("loupe-hw-probe.mp4");
    let (_staged, url, stream) = StagedOutput::open(&probe_target)?;
    let sink = setup_sink_writer(&url, stream, &probe_video, None, true)?;
    drop(sink);
    Ok(())
}

fn setup_sink_writer(
    url: &HSTRING,
    stream: IMFByteStream,
    video: &VideoFormat,
    audio: Option<AudioFormat>,
    enable_hw: bool,
) -> Result<OpenSink, String> {
    let mut attrs: Option<IMFAttributes> = None;
    let attr_count = if enable_hw { 2 } else { 1 };
    unsafe { MFCreateAttributes(&mut attrs, attr_count) }.map_err(|e| format!("创建 MP4 属性失败：{e}"))?;
    let attrs = attrs.as_ref().expect("已创建 MP4 属性");
    unsafe { attrs.SetUINT32(&MF_LOW_LATENCY, 1) }.map_err(|e| format!("启用 MP4 低延迟编码失败：{e}"))?;
    if enable_hw {
        unsafe { attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1) }
            .map_err(|e| format!("启用 MP4 硬件转换失败：{e}"))?;
    }
    let trace = crate::app::mouse::debug_enabled();
    if trace {
        let kind = if enable_hw { "硬件" } else { "软件" };
        eprintln!("[loupe] 初始化{kind} MP4 写入器");
    }
    let writer =
        unsafe { MFCreateSinkWriterFromURL(url, &stream, attrs) }.map_err(|e| format!("创建 MP4 写入器失败：{e}"))?;
    if trace {
        eprintln!("[loupe] 配置 MP4 的 NV12 视频流");
    }
    let video_index = add_video_stream(&writer, video)?;
    let audio_index = audio.map(|format| add_audio_stream(&writer, format)).transpose()?;
    if trace {
        eprintln!("[loupe] 启动 MP4 写入");
    }
    unsafe { writer.BeginWriting() }.map_err(|e| format!("启动 MP4 写入失败：{e}"))?;
    if trace {
        eprintln!("[loupe] MP4 写入器已启动");
    }
    Ok(OpenSink {
        writer,
        _stream: stream,
        video_index,
        audio_index,
    })
}

fn add_video_stream(writer: &IMFSinkWriter, video: &VideoFormat) -> Result<u32, String> {
    let size = pack_u64(video.width, video.height);
    let rate = pack_u64(video.fps, 1);

    let out_type = unsafe { MFCreateMediaType() }.map_err(|e| format!("创建 H.264 输出媒体类型失败：{e}"))?;
    unsafe {
        out_type
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .and_then(|()| out_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264))
            .and_then(|()| out_type.SetUINT32(&MF_MT_AVG_BITRATE, video.bitrate))
            .and_then(|()| out_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32))
            .and_then(|()| out_type.SetUINT64(&MF_MT_FRAME_SIZE, size))
            .and_then(|()| out_type.SetUINT64(&MF_MT_FRAME_RATE, rate))
            .and_then(|()| out_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u64(1, 1)))
            .and_then(|()| out_type.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Main.0 as u32))
            .and_then(|()| set_video_color(&out_type))
    }
    .map_err(|e| format!("配置 H.264 输出参数失败：{e}"))?;

    if crate::app::mouse::debug_enabled() {
        eprintln!("[loupe] 添加 H.264 输出流");
    }
    let stream_index = unsafe { writer.AddStream(&out_type) }.map_err(|e| format!("添加 H.264 视频流失败：{e}"))?;

    let in_type = unsafe { MFCreateMediaType() }.map_err(|e| format!("创建 NV12 输入媒体类型失败：{e}"))?;
    unsafe {
        in_type
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .and_then(|()| in_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12))
            .and_then(|()| in_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32))
            .and_then(|()| in_type.SetUINT64(&MF_MT_FRAME_SIZE, size))
            .and_then(|()| in_type.SetUINT64(&MF_MT_FRAME_RATE, rate))
            .and_then(|()| in_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u64(1, 1)))
            .and_then(|()| in_type.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1))
            .and_then(|()| in_type.SetUINT32(&MF_MT_DEFAULT_STRIDE, video.width))
            .and_then(|()| set_video_color(&in_type))
    }
    .map_err(|e| format!("配置 NV12 输入参数失败：{e}"))?;

    if crate::app::mouse::debug_enabled() {
        eprintln!("[loupe] 绑定 NV12 输入流");
    }
    unsafe { writer.SetInputMediaType(stream_index, &in_type, None::<&IMFAttributes>) }
        .map_err(|e| format!("绑定 NV12 输入流失败：{e}"))?;
    Ok(stream_index)
}

fn set_video_color(media: &IMFMediaType) -> windows::core::Result<()> {
    unsafe {
        media.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        media.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        media.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        media.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)
    }
}

fn add_audio_stream(writer: &IMFSinkWriter, audio: AudioFormat) -> Result<u32, String> {
    let channels = u32::from(audio.channels);
    let block = channels * 2;
    let byte_rate = if channels == 1 { 12_000 } else { 16_000 };
    let output = unsafe { MFCreateMediaType() }.map_err(|e| format!("创建 AAC 输出媒体类型失败：{e}"))?;
    unsafe {
        output
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)
            .and_then(|()| output.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC))
            .and_then(|()| output.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16))
            .and_then(|()| output.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels))
            .and_then(|()| output.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, audio.sample_rate))
            .and_then(|()| output.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, byte_rate))
            .and_then(|()| output.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0))
    }
    .map_err(|e| format!("配置 AAC 输出参数失败：{e}"))?;
    let index = unsafe { writer.AddStream(&output) }.map_err(|e| format!("添加 AAC 音频流失败：{e}"))?;
    let input = unsafe { MFCreateMediaType() }.map_err(|e| format!("创建 PCM 输入媒体类型失败：{e}"))?;
    unsafe {
        input
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)
            .and_then(|()| input.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM))
            .and_then(|()| input.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16))
            .and_then(|()| input.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels))
            .and_then(|()| input.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, audio.sample_rate))
            .and_then(|()| input.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, block))
            .and_then(|()| input.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, audio.sample_rate * block))
            .and_then(|()| writer.SetInputMediaType(index, &input, None::<&IMFAttributes>))
    }
    .map_err(|e| format!("绑定 PCM 输入流失败：{e}"))?;
    Ok(index)
}

fn make_sample(len: u32, pts: i64, duration: i64, fill: impl FnOnce(&mut [u8])) -> Result<IMFSample, String> {
    let buffer = unsafe { MFCreateMemoryBuffer(len) }.map_err(|e| format!("分配 MP4 样本缓冲失败：{e}"))?;
    let mut ptr = std::ptr::null_mut();
    unsafe { buffer.Lock(&mut ptr, None, None) }.map_err(|e| format!("锁定 MP4 样本缓冲失败：{e}"))?;
    fill(unsafe { std::slice::from_raw_parts_mut(ptr, len as usize) });
    unsafe { buffer.Unlock().and_then(|()| buffer.SetCurrentLength(len)) }
        .map_err(|e| format!("设置 MP4 样本长度失败：{e}"))?;
    let sample = unsafe { MFCreateSample() }.map_err(|e| format!("创建 MP4 样本失败：{e}"))?;
    unsafe {
        sample
            .AddBuffer(&buffer)
            .and_then(|()| sample.SetSampleTime(pts))
            .and_then(|()| sample.SetSampleDuration(duration))
    }
    .map_err(|e| format!("设置 MP4 样本时间戳失败：{e}"))?;
    Ok(sample)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::RecordedFrame;

    #[test]
    fn even_dimensions_and_bitrate_clamp() {
        assert_eq!(even_dimensions(1921, 1081), (1922, 1082));
        assert_eq!(even_dimensions(640, 480), (640, 480));
        assert_eq!(target_bitrate(64, 64, 10), 1_500_000);
        assert_eq!(target_bitrate(3840, 2160, 60), 12_000_000);
    }

    #[test]
    fn encodes_valid_mp4_with_media_foundation() {
        let path = std::env::temp_dir().join("loupe-test-record.mp4");
        let _ = std::fs::remove_file(&path);
        let (w, h) = (64, 64);
        let mut frames: Vec<RecordedFrame> = (0..4)
            .map(|i| {
                let mut rgba = Vec::with_capacity((w * h * 4) as usize);
                for y in 0..h {
                    for x in 0..w {
                        rgba.extend_from_slice(&[((x + i * 30) & 0xFF) as u8, (y * 3) as u8, 120, 255]);
                    }
                }
                RecordedFrame { rgba, delay_ms: 42 }
            })
            .collect();

        let progress = AtomicU8::new(0);
        encode_mp4_with_progress(&mut frames, w, h, 24, 1_500_000, &path, Some(&progress))
            .expect("Media Foundation H.264 MP4 编码应成功");
        assert_eq!(progress.load(Ordering::Relaxed), 100);
        let bytes = std::fs::read(&path).expect("读取输出 MP4");
        let _ = std::fs::remove_file(&path);
        assert!(bytes.len() > 256, "MP4 文件过小：{}", bytes.len());
        assert_eq!(&bytes[4..8], b"ftyp", "MP4 应包含 ISO BMFF ftyp 头");
    }

    #[test]
    fn rejects_invalid_inputs() {
        let path = std::env::temp_dir().join("loupe-test-invalid.mp4");
        assert!(encode_mp4(&mut Vec::new(), 64, 64, 24, 1_500_000, &path).is_err());
        let mut tiny = vec![RecordedFrame {
            rgba: vec![255; 4],
            delay_ms: 42,
        }];
        assert!(encode_mp4(&mut tiny, 1, 1, 24, 1_500_000, &path).is_err());
    }

    #[test]
    fn streams_video_with_aac_audio() {
        let path = std::env::temp_dir().join(format!("loupe-test-record-aac-{}.mp4", std::process::id()));
        let cleanup = StagedOutput { path, cleanup: true };
        let audio = AudioFormat {
            sample_rate: 48_000,
            channels: 2,
        };
        let mut writer = Mp4Writer::new(&cleanup.path, 64, 64, 25, 1_500_000, Some(audio)).unwrap();
        let frame = vec![200; 64 * 64 * 4];
        let pcm = vec![0_i16; 1920 * 2];
        for index in 0..6 {
            let pts = audio.time(index * 1920);
            writer.write_video(&frame, pts, 400_000).unwrap();
            writer.write_audio(&pcm, pts).unwrap();
        }
        assert!(writer.write_video(&frame, 0, 400_000).is_err());
        assert!(writer.write_audio(&pcm, audio.time(6 * 1920) + 1).is_err());
        assert!(!cleanup.path.exists());
        std::fs::write(&cleanup.path, b"existing file").unwrap();
        let saved = StagedOutput {
            path: writer.finalize_new().unwrap(),
            cleanup: true,
        };
        assert_ne!(&cleanup.path, &saved.path);
        assert_eq!(std::fs::read(&cleanup.path).unwrap(), b"existing file");
        let bytes = std::fs::read(&saved.path).unwrap();
        assert_eq!(&bytes[4..8], b"ftyp");
        assert!(bytes.windows(4).any(|tag| tag == b"avc1"));
        assert!(bytes.windows(4).any(|tag| tag == b"mp4a"));
    }

    #[test]
    fn abandoned_writer_removes_temporary_file_and_preserves_destination() {
        let path = std::env::temp_dir().join(format!("loupe-test-record-abort-{}.mp4", std::process::id()));
        let cleanup = StagedOutput { path, cleanup: true };
        std::fs::write(&cleanup.path, b"existing file").unwrap();
        let mut writer = Mp4Writer::new(&cleanup.path, 64, 64, 25, 1_500_000, None).unwrap();
        let staged_path = writer.staged.path.clone();
        writer.write_video(&vec![200; 64 * 64 * 4], 0, 400_000).unwrap();
        assert!(staged_path.exists());
        drop(writer);
        assert!(!staged_path.exists());
        assert_eq!(std::fs::read(&cleanup.path).unwrap(), b"existing file");
    }
}
