// SPDX-License-Identifier: GPL-3.0-only
//! 视频输出。MP4 只保留计算时长所需的上一帧，GIF 与 WebP 的帧写进磁盘缓存。

use std::sync::atomic::{AtomicU8, Ordering};

use super::super::RecordFormat;
use super::super::encode_mp4::{AudioFormat, Mp4Writer};
use super::super::frames::FrameStore;
use super::timing::HNS_PER_MS;
use super::{EngineOpts, EngineOutcome};

enum Target {
    Mp4(Mp4Writer),
    Buffer(FrameStore),
}

struct Pending {
    rgba: Vec<u8>,
    timestamp: i64,
}

pub(super) struct Sink {
    target: Target,
    pending: Option<Pending>,
}

impl Sink {
    pub(super) fn new(opts: &EngineOpts, audio: Option<AudioFormat>) -> Result<Self, String> {
        let target = if opts.prefs.default_format == RecordFormat::Mp4 {
            let path = opts.mp4_path.clone().ok_or("没有指定 MP4 保存路径")?;
            let (_, _, w, h) = opts.viewport;
            let fps = opts.prefs.fps;
            let writer = Mp4Writer::new(&path, w, h, fps, opts.prefs.quality.bitrate(w, h, fps), audio)?;
            Target::Mp4(writer)
        } else {
            let (_, _, w, h) = opts.viewport;
            Target::Buffer(FrameStore::create(w, h)?)
        };
        Ok(Self { target, pending: None })
    }

    pub(super) fn push(&mut self, rgba: Vec<u8>, timestamp: i64) -> Result<(), String> {
        self.write_pending(timestamp)?;
        self.pending = Some(Pending { rgba, timestamp });
        Ok(())
    }

    pub(super) fn write_audio(&mut self, pcm: &[i16], timestamp: i64) -> Result<(), String> {
        match &mut self.target {
            Target::Mp4(writer) => writer.write_audio(pcm, timestamp),
            Target::Buffer(_) => unreachable!("只有 MP4 录制启动音频采集"),
        }
    }

    fn write_pending(&mut self, end: i64) -> Result<(), String> {
        let Some(frame) = self.pending.take() else {
            return Ok(());
        };
        let duration = (end - frame.timestamp).max(1);
        match &mut self.target {
            Target::Mp4(writer) => writer.write_video(&frame.rgba, frame.timestamp, duration),
            Target::Buffer(frames) => {
                let delay_ms = ((duration + HNS_PER_MS / 2) / HNS_PER_MS).clamp(1, i64::from(u32::MAX)) as u32;
                frames.push(&frame.rgba, delay_ms)
            }
        }
    }

    /// 缓存所在磁盘快满了，录制应当收尾。MP4 直接写目标文件，不在这里判断。
    pub(super) fn low_disk(&mut self) -> bool {
        match &mut self.target {
            Target::Buffer(frames) => frames.low_disk(),
            Target::Mp4(writer) => writer.low_disk(),
        }
    }

    pub(super) fn finish(
        mut self,
        end: i64,
        limit_reached: bool,
        progress: &AtomicU8,
    ) -> Result<EngineOutcome, String> {
        progress.store(20, Ordering::Relaxed);
        self.write_pending(end)?;
        progress.store(50, Ordering::Relaxed);
        match self.target {
            Target::Mp4(writer) => {
                if crate::app::mouse::debug_enabled() {
                    eprintln!("[loupe] MP4 最后一帧已写入，开始封装文件");
                }
                let saved = writer.finalize_new()?;
                progress.store(100, Ordering::Relaxed);
                Ok(EngineOutcome::Mp4(saved, limit_reached))
            }
            Target::Buffer(frames) => {
                progress.store(100, Ordering::Relaxed);
                Ok(EngineOutcome::Buffered { frames, limit_reached })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffered_frames_span_dropped_slots_without_gaps() {
        use super::super::super::frames::FrameSource;
        let mut sink = Sink {
            target: Target::Buffer(FrameStore::create(1, 1).unwrap()),
            pending: None,
        };
        sink.push(vec![1; 4], 0).unwrap();
        sink.push(vec![2; 4], 67 * HNS_PER_MS).unwrap();
        let progress = AtomicU8::new(0);
        let EngineOutcome::Buffered {
            mut frames,
            limit_reached,
        } = sink.finish(100 * HNS_PER_MS, true, &progress).unwrap()
        else {
            panic!("expected buffered recording");
        };
        assert_eq!(progress.load(Ordering::Relaxed), 100);
        assert!(limit_reached);
        assert_eq!(frames.delays(), [67, 33]);
        assert_eq!(frames.frame(1).unwrap(), [2; 4]);
    }
}
