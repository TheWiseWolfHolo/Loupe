// SPDX-License-Identifier: GPL-3.0-only
//! 使用 Media Foundation 定位 MP4 预览帧并流式导出时间段。

mod audio;
mod video;

use std::mem::ManuallyDrop;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};

use windows::Win32::Media::MediaFoundation::{
    IMFAttributes, IMFMediaType, IMFSample, IMFSourceReader, MF_MT_FRAME_RATE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
    MF_PD_DURATION, MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_ANY_STREAM,
    MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_SOURCE_READER_MEDIASOURCE,
    MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED, MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READERF_ERROR,
    MF_SOURCE_READERF_NATIVEMEDIATYPECHANGED, MFCreateAttributes, MFCreateMediaType, MFCreateSourceReaderFromURL,
    MFMediaType_Audio, MFMediaType_Video, MFVideoFormat_RGB32,
};
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0, PropVariantClear, PropVariantToUInt64,
};
use windows::Win32::System::Variant::VT_I8;
use windows::core::{GUID, HSTRING};

use super::RecordedFrame;
use super::encode_mp4::{AudioFormat, ComGuard, MfGuard, Mp4Writer, target_bitrate};

const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
const ANY: u32 = MF_SOURCE_READER_ANY_STREAM.0 as u32;
const HNS_PER_SECOND: i64 = 10_000_000;

#[derive(Clone, Copy)]
pub(super) struct Mp4Info {
    pub width: u32,
    pub height: u32,
    pub duration_hns: i64,
    pub fps: u32,
}

/// Source Reader 与 COM 通过同一预览线程连续持有。
/// 内部维护包围目标时刻的双样本滑窗 `(prev_sample, next_sample)`：
/// 连续正向播放时直接沿已解样本推进，不跳帧、不因读到 EOF 丢失末帧，也不每帧回退关键帧重解。
pub(super) struct Mp4Trim {
    source: Reader,
    prev_sample: Option<(i64, IMFSample, video::Layout)>,
    next_sample: Option<(i64, IMFSample, video::Layout)>,
    eof: bool,
}

impl Mp4Trim {
    pub(super) fn open(path: &Path) -> Result<Self, String> {
        Ok(Self {
            source: Reader::open(path, false)?,
            prev_sample: None,
            next_sample: None,
            eof: false,
        })
    }

    pub(super) fn info(&self) -> Mp4Info {
        self.source.info
    }

    pub(super) fn frame_at(&mut self, pts_hns: i64) -> Result<RecordedFrame, String> {
        let goal = pts_hns.clamp(0, self.source.info.duration_hns.saturating_sub(1));
        let sequential = self
            .prev_sample
            .as_ref()
            .is_some_and(|(pts, _, _)| goal >= *pts && goal.saturating_sub(*pts) <= 2 * HNS_PER_SECOND);
        if !sequential {
            self.source.seek(goal)?;
            self.prev_sample = None;
            self.next_sample = None;
            self.eof = false;
        }

        // 先推进已缓存的 next_sample：只要 next <= goal，它就成为新的 prev_sample，避免丢帧。
        if let Some((next_pts, _, _)) = &self.next_sample
            && *next_pts <= goal
        {
            self.prev_sample = self.next_sample.take();
        }

        // 若还没有包围 goal 的后继样本且未到流尾，顺序读取直到找到 >= goal 的样本或 EOF。
        while self.next_sample.is_none() && !self.eof {
            if let Some((prev_pts, _, _)) = &self.prev_sample
                && *prev_pts == goal
            {
                break;
            }
            let event = self.source.read(VIDEO)?;
            if let Some(sample) = event.sample {
                let entry = (event.timestamp, sample, event.video_layout);
                if entry.0 <= goal {
                    self.prev_sample = Some(entry);
                } else {
                    self.next_sample = Some(entry);
                    break;
                }
            }
            if event.end {
                self.eof = true;
                break;
            }
        }

        let (_, sample, layout) = self
            .prev_sample
            .as_ref()
            .or(self.next_sample.as_ref())
            .ok_or_else(|| "无法读取该位置的视频帧".to_string())?;
        let rgba = with_buffer(sample, |bytes| layout.rgba(bytes))?;
        let nominal_duration_ms = 1000 / self.info().fps.max(1);
        let delay_ms = unsafe { sample.GetSampleDuration() }
            .ok()
            .and_then(|duration| u32::try_from(duration / 10_000).ok())
            .filter(|duration| *duration != 0)
            .unwrap_or(nominal_duration_ms.max(1));
        Ok(RecordedFrame { rgba, delay_ms })
    }
}

/// 导出半开时间段 `[start_hns, end_hns)`，按唯一文件名保存完整结果。
#[cfg(test)]
pub(super) fn export_mp4(source: &Path, output: &Path, start_hns: i64, end_hns: i64) -> Result<PathBuf, String> {
    export_mp4_with_progress(source, output, start_hns, end_hns, None)
}

/// 导出半开时间段 `[start_hns, end_hns)` 并回报真实 `0..=100%` 重编码进度。
pub(super) fn export_mp4_with_progress(
    source: &Path,
    output: &Path,
    start_hns: i64,
    end_hns: i64,
    progress: Option<&AtomicU8>,
) -> Result<PathBuf, String> {
    if let Some(p) = progress {
        p.store(0, Ordering::Relaxed);
    }
    let mut source = Reader::open(source, true)?;
    let info = source.info;
    if start_hns < 0 || end_hns <= start_hns || end_hns > info.duration_hns {
        return Err("裁剪范围超出录屏时长".into());
    }
    source.seek(start_hns)?;
    let span_hns = (end_hns - start_hns).max(1) as u128;
    let bitrate = target_bitrate(info.width, info.height, info.fps);
    let mut writer = Mp4Writer::new(output, info.width, info.height, info.fps, bitrate, source.audio)?;
    let mut audio = source
        .audio
        .map(|format| audio::ClipAudio::new(format, start_hns, end_hns));
    let mut video_done = false;
    let mut audio_done = audio.is_none();
    let mut previous: Option<(i64, IMFSample, video::Layout)> = None;
    while !video_done || !audio_done {
        let event = source.read(ANY)?;
        let kind = unsafe { source.reader.GetCurrentMediaType(event.stream) }
            .and_then(|media| unsafe { media.GetGUID(&MF_MT_MAJOR_TYPE) })
            .map_err(|e| format!("读取录屏流类型失败（{e}）"))?;
        if kind == MFMediaType_Video {
            let boundary = if event.end {
                end_hns
            } else {
                event.timestamp.min(end_hns)
            };
            if event.end || event.sample.is_some() {
                if let Some((timestamp, sample, layout)) = previous.take() {
                    let start = std::cmp::max(timestamp, start_hns);
                    if boundary > start {
                        let rgba = with_buffer(&sample, |bytes| layout.rgba(bytes))?;
                        writer.write_video(&rgba, start - start_hns, boundary - start)?;
                        if let Some(p) = progress {
                            let done_hns = (boundary - start_hns).max(0) as u128;
                            let pct = ((done_hns * 95) / span_hns).min(95) as u8;
                            p.store(pct, Ordering::Relaxed);
                        }
                    }
                }
                if event.end || event.timestamp >= end_hns {
                    video_done = true;
                    source.deselect(event.stream)?;
                } else {
                    previous = event.sample.map(|sample| (event.timestamp, sample, event.video_layout));
                }
            }
        } else if kind == MFMediaType_Audio {
            let track = audio.as_mut().expect("only selected audio is read");
            if let Some(sample) = event.sample {
                track.push(&mut writer, event.timestamp, &sample)?;
            }
            if event.end || track.is_done() {
                track.finish(&mut writer)?;
                audio_done = true;
                source.deselect(event.stream)?;
            }
        }
    }
    if let Some(p) = progress {
        p.store(98, Ordering::Relaxed);
    }
    let saved = writer.finalize_new()?;
    if let Some(p) = progress {
        p.store(100, Ordering::Relaxed);
    }
    Ok(saved)
}

struct Reader {
    reader: IMFSourceReader,
    _mf: MfGuard,
    _com: ComGuard,
    info: Mp4Info,
    video_layout: video::Layout,
    audio: Option<AudioFormat>,
}

struct ReaderEvent {
    stream: u32,
    timestamp: i64,
    sample: Option<IMFSample>,
    end: bool,
    video_layout: video::Layout,
}

impl Reader {
    fn open(path: &Path, audio: bool) -> Result<Self, String> {
        let com = ComGuard::init()?;
        let mf = MfGuard::start()?;
        let mut attrs: Option<IMFAttributes> = None;
        mf_result(unsafe { MFCreateAttributes(&mut attrs, 1) }, "创建解码属性")?;
        let attrs = attrs.expect("created MF attribute store");
        mf_result(
            unsafe { attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1) },
            "启用 RGB 解码转换",
        )?;
        let path = HSTRING::from(path.as_os_str());
        let reader = mf_result(unsafe { MFCreateSourceReaderFromURL(&path, &attrs) }, "打开 MP4")?;
        mf_result(
            unsafe { reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false) },
            "取消预选媒体流",
        )?;
        let native = mf_result(unsafe { reader.GetNativeMediaType(VIDEO, 0) }, "读取视频格式")?;
        let (width, height) = video::visible_size(&native)?;
        let frames_per_second = mf_result(unsafe { native.GetUINT64(&MF_MT_FRAME_RATE) }, "读取源视频帧率")?;
        let rate_numerator = frames_per_second >> 32;
        let rate_denominator = frames_per_second & u64::from(u32::MAX);
        let fps = rate_numerator
            .div_ceil(rate_denominator.max(1))
            .clamp(1, u64::from(u32::MAX)) as u32;
        let output = media_type(&MFMediaType_Video, &MFVideoFormat_RGB32)?;
        mf_result(
            unsafe { reader.SetCurrentMediaType(VIDEO, None, &output) },
            "启用 RGB32 视频解码",
        )?;
        mf_result(unsafe { reader.SetStreamSelection(VIDEO, true) }, "选择视频流")?;
        let current = mf_result(unsafe { reader.GetCurrentMediaType(VIDEO) }, "读取解码后的视频格式")?;
        let video_layout = video::Layout::read(&current, (width, height))?;
        let duration_hns = read_duration(&reader)?;
        let audio = if audio { audio::select_pcm(&reader)? } else { None };
        Ok(Self {
            reader,
            _mf: mf,
            _com: com,
            info: Mp4Info {
                width,
                height,
                duration_hns,
                fps,
            },
            video_layout,
            audio,
        })
    }

    fn seek(&self, timestamp: i64) -> Result<(), String> {
        let position = PROPVARIANT {
            Anonymous: PROPVARIANT_0 {
                Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                    vt: VT_I8,
                    Anonymous: PROPVARIANT_0_0_0 { hVal: timestamp },
                    ..Default::default()
                }),
            },
        };
        mf_result(
            unsafe { self.reader.SetCurrentPosition(&GUID::zeroed(), &position) },
            "定位 MP4",
        )
    }

    fn read(&mut self, source: u32) -> Result<ReaderEvent, String> {
        let (mut stream, mut timestamp, mut flags, mut sample) = (0, 0, 0, None);
        mf_result(
            unsafe {
                self.reader.ReadSample(
                    source,
                    0,
                    Some(&mut stream),
                    Some(&mut flags),
                    Some(&mut timestamp),
                    Some(&mut sample),
                )
            },
            "解码 MP4 样本",
        )?;
        if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
            return Err("MP4 解码失败".into());
        }
        let type_changed =
            (MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 | MF_SOURCE_READERF_NATIVEMEDIATYPECHANGED.0) as u32;
        if flags & type_changed != 0 {
            self.recheck_format(stream)?;
        }
        Ok(ReaderEvent {
            stream,
            timestamp,
            sample,
            end: (flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0,
            video_layout: self.video_layout,
        })
    }

    fn recheck_format(&mut self, stream: u32) -> Result<(), String> {
        let current = mf_result(
            unsafe { self.reader.GetCurrentMediaType(stream) },
            "读取变化后的解码格式",
        )?;
        let major = mf_result(unsafe { current.GetGUID(&MF_MT_MAJOR_TYPE) }, "读取变化后的媒体类型")?;
        if major == MFMediaType_Video {
            self.video_layout = video::Layout::read(&current, (self.info.width, self.info.height))?;
        } else if major == MFMediaType_Audio {
            let decoded = audio::pcm_format(&current)?;
            let expected = self.audio.expect("only selected audio is read");
            if (decoded.sample_rate, decoded.channels) != (expected.sample_rate, expected.channels) {
                return Err(format!(
                    "录屏音频变为 {} Hz、{} 声道",
                    decoded.sample_rate, decoded.channels
                ));
            }
        }
        Ok(())
    }

    fn deselect(&self, stream: u32) -> Result<(), String> {
        mf_result(
            unsafe { self.reader.SetStreamSelection(stream, false) },
            "结束读取媒体流",
        )
    }
}

fn read_duration(reader: &IMFSourceReader) -> Result<i64, String> {
    let mut value = mf_result(
        unsafe { reader.GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION) },
        "读取录屏时长",
    )?;
    let duration = unsafe { PropVariantToUInt64(&value) };
    let _ = unsafe { PropVariantClear(&mut value) };
    let duration = mf_result(duration, "转换录屏时长")?;
    i64::try_from(duration)
        .ok()
        .filter(|duration| *duration > 0)
        .ok_or_else(|| "录屏时长无效".into())
}

fn media_type(major: &GUID, subtype: &GUID) -> Result<IMFMediaType, String> {
    let media = mf_result(unsafe { MFCreateMediaType() }, "创建媒体格式")?;
    mf_result(
        unsafe {
            media
                .SetGUID(&MF_MT_MAJOR_TYPE, major)
                .and_then(|()| media.SetGUID(&MF_MT_SUBTYPE, subtype))
        },
        "配置解码格式",
    )?;
    Ok(media)
}

fn with_buffer<T>(sample: &IMFSample, read: impl FnOnce(&[u8]) -> Result<T, String>) -> Result<T, String> {
    let buffer = mf_result(unsafe { sample.ConvertToContiguousBuffer() }, "合并解码缓冲")?;
    let (mut ptr, mut len) = (std::ptr::null_mut(), 0);
    mf_result(unsafe { buffer.Lock(&mut ptr, None, Some(&mut len)) }, "读取解码缓冲")?;
    let result = if len == 0 {
        read(&[])
    } else {
        read(unsafe { std::slice::from_raw_parts(ptr, len as usize) })
    };
    mf_result(unsafe { buffer.Unlock() }, "释放解码缓冲")?;
    result
}

fn mf_result<T>(result: windows::core::Result<T>, action: &str) -> Result<T, String> {
    result.map_err(|e| format!("{action}失败（{e}）"))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestOutput(PathBuf);

    impl TestOutput {
        fn new(label: &str) -> Self {
            Self(std::env::temp_dir().join(format!("loupe-test-mp4-trim-{label}-{}.mp4", std::process::id())))
        }
    }

    impl Drop for TestOutput {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn test_source(path: &Path, audio: Option<AudioFormat>) {
        let mut writer = Mp4Writer::new(path, 64, 64, 25, 1_500_000, audio).unwrap();
        let mut rgba = vec![255; 64 * 64 * 4];
        for (i, pixel) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *pixel = if i / 64 < 32 {
                [210, 15, 25, 255]
            } else {
                [15, 25, 210, 255]
            };
        }
        let pcm = vec![500_i16; 1920 * 2];
        for index in 0..10 {
            let timestamp = index * 400_000;
            writer.write_video(&rgba, timestamp, 400_000).unwrap();
            if audio.is_some() {
                writer.write_audio(&pcm, timestamp).unwrap();
            }
        }
        writer.finalize().unwrap();
    }

    #[test]
    fn source_reader_seeks_to_frame_with_correct_orientation() {
        let source = TestOutput::new("preview");
        test_source(&source.0, None);
        let mut preview = Mp4Trim::open(&source.0).unwrap();
        let info = preview.info();
        assert_eq!((info.width, info.height, info.fps), (64, 64, 25));
        assert!(info.duration_hns >= 4_000_000);
        let frame = preview.frame_at(1_250_000).unwrap();
        assert_eq!(frame.rgba.len(), 64 * 64 * 4);
        let top = &frame.rgba[16 * 64 * 4..];
        let bottom = &frame.rgba[48 * 64 * 4..];
        assert!(top[0] > top[2], "upper half should be red: {:?}", &top[..4]);
        assert!(bottom[2] > bottom[0], "lower half should be blue: {:?}", &bottom[..4]);
    }

    #[test]
    fn source_reader_reencodes_an_arbitrary_range_with_aac() {
        let source = TestOutput::new("audio-source");
        let output = TestOutput::new("audio-export");
        test_source(
            &source.0,
            Some(AudioFormat {
                sample_rate: 48_000,
                channels: 2,
            }),
        );
        let start = 650_000;
        let end = 2_350_000;
        let progress = AtomicU8::new(0);
        let actual = TestOutput(export_mp4_with_progress(&source.0, &output.0, start, end, Some(&progress)).unwrap());
        assert_eq!(progress.load(Ordering::Relaxed), 100);
        let reader = Reader::open(&actual.0, true).unwrap();
        assert!((reader.info.duration_hns - (end - start)).abs() <= 500_000);
        assert_eq!(reader.audio.unwrap().sample_rate, 48_000);
        assert!(source.0.exists());
        assert!(export_mp4(&source.0, &output.0, end, start).is_err());
    }
}
