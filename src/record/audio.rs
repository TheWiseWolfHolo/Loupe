// SPDX-License-Identifier: GPL-3.0-only
//! 录制期间采集默认播放和录音设备，用 QPC 统一时间戳并输出双声道 PCM16。

mod wave;

use std::collections::VecDeque;
use std::slice;

use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_LOOPBACK, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    WAVEFORMATEX, eCapture, eConsole, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

use super::encode_mp4::ComGuard;
use wave::{Stereo, WaveReader};

const HNS_PER_SECOND: i64 = 10_000_000;
const CAPTURE_BUFFER_HNS: i64 = HNS_PER_SECOND / 4;
const TIMESTAMP_WINDOW_HNS: i64 = HNS_PER_SECOND / 2;
const MIX_DELAY_HNS: i64 = 60 * HNS_PER_SECOND / 1_000;

pub(super) struct QpcClock(i64);

impl QpcClock {
    pub(super) fn new() -> Result<Self, String> {
        let mut frequency = 0;
        unsafe { QueryPerformanceFrequency(&mut frequency) }.map_err(|e| format!("读取计时器频率失败：{e}"))?;
        if frequency <= 0 {
            return Err("计时器频率无效".into());
        }
        Ok(Self(frequency))
    }

    pub(super) fn now_hns(&self) -> Result<i64, String> {
        let mut ticks = 0;
        unsafe { QueryPerformanceCounter(&mut ticks) }.map_err(|e| format!("读取计时器失败：{e}"))?;
        Ok((i128::from(ticks) * i128::from(HNS_PER_SECOND) / i128::from(self.0)) as i64)
    }
}

/// 系统声音与麦克风独立增益（已钳制到 `0.0..=2.0`）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct AudioGains {
    pub(super) system: f32,
    pub(super) microphone: f32,
}

impl Default for AudioGains {
    fn default() -> Self {
        Self {
            system: crate::settings::DEFAULT_RECORD_GAIN,
            microphone: crate::settings::DEFAULT_RECORD_GAIN,
        }
    }
}

impl AudioGains {
    pub(super) fn new(system: f32, microphone: f32) -> Self {
        Self {
            system: crate::settings::clamp_record_gain(system),
            microphone: crate::settings::clamp_record_gain(microphone),
        }
    }
}

pub(super) struct AudioCapture {
    tracks: Vec<Track>,
    timeline: Timeline,
    _com: ComGuard,
}

impl AudioCapture {
    pub(super) fn new(system: bool, microphone: bool, gains: AudioGains) -> Result<Option<Self>, String> {
        if !system && !microphone {
            return Ok(None);
        }
        let gains = AudioGains::new(gains.system, gains.microphone);
        let com = ComGuard::init()?;
        let enumerator: IMMDeviceEnumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
            .map_err(|e| format!("枚举音频设备失败：{e}"))?;
        let mut tracks = Vec::with_capacity(usize::from(system) + usize::from(microphone));
        if system {
            tracks.push(Track::new(&enumerator, true, gains.system)?);
        }
        if microphone {
            tracks.push(Track::new(&enumerator, false, gains.microphone)?);
        }
        // AAC 支持 44.1 / 48 kHz。双路优先保留回环的原生采样率。
        let rate = match tracks[0].wave.rate {
            rate @ (44_100 | 48_000) => rate,
            _ => 48_000,
        };
        Ok(Some(Self {
            tracks,
            timeline: Timeline::new(rate),
            _com: com,
        }))
    }

    pub(super) fn sample_rate(&self) -> u32 {
        self.timeline.rate
    }

    /// 开始采集后取 QPC 起点，视频线程用同一个值作为本段时间原点。
    pub(super) fn begin_segment(&mut self, clock: &QpcClock) -> Result<i64, String> {
        for track in &mut self.tracks {
            unsafe { track.client.Start() }.map_err(|e| format!("启动{}采集失败：{e}", track.name))?;
            track.started = true;
        }
        let origin = clock.now_hns()?;
        self.timeline.origin_hns = origin;
        Ok(origin)
    }

    pub(super) fn pump(
        &mut self,
        segment_elapsed_hns: i64,
        write: impl FnMut(&[i16], i64) -> Result<(), String>,
    ) -> Result<(), String> {
        for track in &mut self.tracks {
            track.drain(&self.timeline, segment_elapsed_hns)?;
        }
        let limit = (segment_elapsed_hns - MIX_DELAY_HNS).max(0);
        self.timeline.emit_until(limit, &mut self.tracks, write)
    }

    pub(super) fn finish_segment(
        &mut self,
        segment_elapsed_hns: i64,
        write: impl FnMut(&[i16], i64) -> Result<(), String>,
    ) -> Result<(), String> {
        for track in &mut self.tracks {
            unsafe { track.client.Stop() }.map_err(|e| format!("停止{}采集失败：{e}", track.name))?;
            track.started = false;
            track.drain(&self.timeline, segment_elapsed_hns)?;
        }
        self.timeline.emit_until(segment_elapsed_hns, &mut self.tracks, write)?;
        self.timeline.completed_hns += segment_elapsed_hns;
        for track in &mut self.tracks {
            unsafe { track.client.Reset() }.map_err(|e| format!("重置{}采集失败：{e}", track.name))?;
            track.queue = AudioQueue::default();
        }
        Ok(())
    }
}

struct Track {
    capture: IAudioCaptureClient,
    client: IAudioClient,
    wave: WaveReader,
    queue: AudioQueue,
    gain: f32,
    name: &'static str,
    started: bool,
}

impl Track {
    fn new(enumerator: &IMMDeviceEnumerator, loopback: bool, gain: f32) -> Result<Self, String> {
        let (flow, flags, name) = if loopback {
            (eRender, AUDCLNT_STREAMFLAGS_LOOPBACK, "系统声音")
        } else {
            (eCapture, 0, "麦克风")
        };
        let device = unsafe { enumerator.GetDefaultAudioEndpoint(flow, eConsole) }
            .map_err(|e| format!("无法打开默认{name}设备：{e}"))?;
        let client: IAudioClient =
            unsafe { device.Activate(CLSCTX_ALL, None) }.map_err(|e| format!("激活{name}设备失败：{e}"))?;
        let format = MixFormat(unsafe { client.GetMixFormat() }.map_err(|e| format!("读取{name}混音格式失败：{e}"))?);
        let wave = unsafe { WaveReader::new(format.0) }.map_err(|e| format!("{name}设备：{e}"))?;
        unsafe { client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, CAPTURE_BUFFER_HNS, 0, format.0, None) }
            .map_err(|e| format!("初始化{name}采集失败：{e}"))?;
        let capture = unsafe { client.GetService() }.map_err(|e| format!("获取{name}采集接口失败：{e}"))?;
        Ok(Self {
            capture,
            client,
            wave,
            queue: AudioQueue::default(),
            gain: crate::settings::clamp_record_gain(gain),
            name,
            started: false,
        })
    }

    fn drain(&mut self, timeline: &Timeline, elapsed_hns: i64) -> Result<(), String> {
        let now_hns = timeline.origin_hns + elapsed_hns;
        while self.next_packet_size()? != 0 {
            let mut data = std::ptr::null_mut();
            let (mut frames, mut flags, mut position, mut timestamp) = (0, 0, 0, 0);
            unsafe {
                self.capture.GetBuffer(
                    &mut data,
                    &mut frames,
                    &mut flags,
                    Some(&mut position),
                    Some(&mut timestamp),
                )
            }
            .map_err(|e| format!("读取{}数据包失败：{e}", self.name))?;
            if frames == 0 {
                break;
            }
            let samples = if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
                vec![[0.0; 2]; frames as usize]
            } else {
                // 数据只在 GetBuffer 与 ReleaseBuffer 之间有效，先复制并转换。
                let bytes = unsafe { slice::from_raw_parts(data, frames as usize * self.wave.bytes_per_frame) };
                self.wave.decode(bytes)
            };
            unsafe { self.capture.ReleaseBuffer(frames) }.map_err(|e| format!("释放{}数据包失败：{e}", self.name))?;

            let timestamp = timestamp as i64;
            let valid = flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 == 0
                && timestamp.abs_diff(now_hns) <= TIMESTAMP_WINDOW_HNS as u64;
            let qpc = if valid {
                timestamp
            } else {
                self.queue
                    .previous
                    .and_then(|prev| {
                        position
                            .checked_sub(prev.position)
                            .map(|delta| prev.qpc + frame_time(delta as i64, self.wave.rate))
                    })
                    .unwrap_or_else(|| now_hns - frame_time(frames.into(), self.wave.rate))
            };
            let media_hns = timeline.completed_hns + qpc - timeline.origin_hns;
            let packet = Packet {
                position,
                qpc,
                media_hns,
                samples,
            };
            self.queue.push(packet, self.wave.rate, timeline.rate);
        }
        Ok(())
    }

    fn next_packet_size(&self) -> Result<u32, String> {
        unsafe { self.capture.GetNextPacketSize() }.map_err(|e| format!("读取{}采集状态失败：{e}", self.name))
    }
}

impl Drop for Track {
    fn drop(&mut self) {
        if self.started {
            let _ = unsafe { self.client.Stop() };
        }
    }
}

struct MixFormat(*mut WAVEFORMATEX);

impl Drop for MixFormat {
    fn drop(&mut self) {
        unsafe { CoTaskMemFree(Some(self.0.cast())) };
    }
}

struct Timeline {
    rate: u32,
    origin_hns: i64,
    completed_hns: i64,
    written: i64,
    mixed: Vec<Stereo>,
    pcm: Vec<i16>,
}

impl Timeline {
    fn new(rate: u32) -> Self {
        let frames_per_chunk = rate as usize / 50; // 20 ms
        Self {
            rate,
            origin_hns: 0,
            completed_hns: 0,
            written: 0,
            mixed: vec![[0.0; 2]; frames_per_chunk],
            pcm: Vec::with_capacity(frames_per_chunk * 2),
        }
    }

    fn emit_until(
        &mut self,
        segment_hns: i64,
        tracks: &mut [Track],
        mut write: impl FnMut(&[i16], i64) -> Result<(), String>,
    ) -> Result<(), String> {
        let end_frame = sample_at(self.completed_hns + segment_hns, self.rate);
        while self.written < end_frame {
            let len = (end_frame - self.written).min(self.mixed.len() as i64) as usize;
            let mixed = &mut self.mixed[..len];
            mixed.fill([0.0; 2]);
            for track in &mut *tracks {
                track.queue.mix_into_with_gain(self.written, track.gain, mixed);
            }
            mix_to_pcm16(mixed, &mut self.pcm);
            write(&self.pcm, frame_time(self.written, self.rate))?;
            self.written += len as i64;
        }
        Ok(())
    }
}

fn frame_time(frame: i64, rate: u32) -> i64 {
    (i128::from(frame) * i128::from(HNS_PER_SECOND) / i128::from(rate)) as i64
}

fn sample_at(hns: i64, rate: u32) -> i64 {
    let position = i128::from(hns) * i128::from(rate);
    let half = i128::from(HNS_PER_SECOND / 2);
    ((position + position.signum() * half) / i128::from(HNS_PER_SECOND)) as i64
}

/// 平滑软膝限幅器：`|x| <= 0.7` 严格直通，`> 0.7` 经 `tanh` 柔顺压缩至 `[-1.0, 1.0]`，
/// 防止双轨叠加或增益拉升后出现硬削波失真。
pub(crate) fn soft_limit_sample(x: f32) -> f32 {
    if !x.is_finite() {
        return 0.0;
    }
    const KNEE: f32 = 0.7;
    const HEADROOM: f32 = 1.0 - KNEE;
    let abs = x.abs();
    if abs <= KNEE {
        x
    } else {
        x.signum() * (KNEE + HEADROOM * ((abs - KNEE) / HEADROOM).tanh())
    }
}

fn mix_to_pcm16(mixed: &[Stereo], pcm: &mut Vec<i16>) {
    pcm.clear();
    pcm.extend(mixed.iter().flatten().copied().map(soft_limit_sample).map(to_pcm16));
}

fn to_pcm16(sample: f32) -> i16 {
    (sample.clamp(-1.0, 1.0) * 32768.0).round() as i16
}

struct Packet {
    position: u64,
    qpc: i64,
    media_hns: i64,
    samples: Vec<Stereo>,
}

#[derive(Clone, Copy)]
struct Timing {
    position: u64,
    qpc: i64,
    input_end: u64,
    output_end: i64,
}

struct Chunk {
    first: i64,
    samples: Vec<Stereo>,
}

#[derive(Default)]
struct AudioQueue {
    chunks: VecDeque<Chunk>,
    previous: Option<Timing>,
}

impl AudioQueue {
    fn push(&mut self, packet: Packet, input_rate: u32, output_rate: u32) {
        let input_end = packet.position + packet.samples.len() as u64;
        let mut first = sample_at(packet.media_hns, output_rate);
        if let Some(prev) = self.previous
            && prev.input_end == packet.position
            && first.abs_diff(prev.output_end) <= u64::from(output_rate / 1_000)
        {
            // 连续设备帧的微小时间戳误差不应形成逐包静音或丢样。
            first = prev.output_end;
        }
        let samples = resample(packet.samples, packet.position, input_rate, output_rate);
        self.previous = Some(Timing {
            position: packet.position,
            qpc: packet.qpc,
            input_end,
            output_end: first + samples.len() as i64,
        });
        if !samples.is_empty() {
            self.chunks.push_back(Chunk { first, samples });
        }
    }

    #[cfg(test)]
    fn mix_into(&mut self, first: i64, output: &mut [Stereo]) {
        self.mix_into_with_gain(first, 1.0, output);
    }

    fn mix_into_with_gain(&mut self, first: i64, gain: f32, output: &mut [Stereo]) {
        let gain = crate::settings::clamp_record_gain(gain);
        let mut cursor = first;
        let end = first + output.len() as i64;
        while let Some(chunk) = self.chunks.front() {
            let chunk_end = chunk.first + chunk.samples.len() as i64;
            let begin = chunk.first.max(cursor);
            let limit = chunk_end.min(end);
            if begin < limit {
                if gain > 0.0 {
                    let dest = &mut output[(begin - first) as usize..(limit - first) as usize];
                    let src = &chunk.samples[(begin - chunk.first) as usize..(limit - chunk.first) as usize];
                    for (out, input) in dest.iter_mut().zip(src) {
                        out[0] += input[0] * gain;
                        out[1] += input[1] * gain;
                    }
                }
                cursor = limit;
            }
            if chunk_end > end {
                break;
            }
            self.chunks.pop_front();
        }
    }
}

fn resample(samples: Vec<Stereo>, position: u64, source_rate: u32, target_rate: u32) -> Vec<Stereo> {
    if source_rate == target_rate {
        return samples;
    }
    // 用设备样本索引计算边界，连续小包的四舍五入不会不断累积。
    let source = i128::from(source_rate);
    let target = i128::from(target_rate);
    let first_source = i128::from(position);
    let last_source = first_source + samples.len() as i128;
    let first = (first_source * target + source / 2) / source;
    let last = (last_source * target + source / 2) / source;
    let start = (first * source - first_source * target) as f64 / f64::from(target_rate);
    let step = f64::from(source_rate) / f64::from(target_rate);
    (0..(last - first))
        .map(|i| {
            let p = (start + i as f64 * step).clamp(0.0, (samples.len() - 1) as f64);
            let index = p as usize;
            let left = samples[index];
            let right = samples[(index + 1).min(samples.len() - 1)];
            let t = (p - index as f64) as f32;
            [left[0] + (right[0] - left[0]) * t, left[1] + (right[1] - left[1]) * t]
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(position: u64, frame: i64, frames: usize, sample: f32) -> Packet {
        Packet {
            position,
            qpc: frame_time(frame, 48_000),
            media_hns: frame_time(frame, 48_000),
            samples: vec![[sample; 2]; frames],
        }
    }

    #[test]
    fn missing_track_data_is_silent_and_two_tracks_mix_in_time() {
        let mut playback = AudioQueue::default();
        playback.push(packet(0, 0, 2, 0.75), 48_000, 48_000);
        playback.push(packet(4, 4, 2, 0.5), 48_000, 48_000);
        let mut mic = AudioQueue::default();
        mic.push(packet(0, 1, 2, 0.5), 48_000, 48_000);

        let mut output = [[0.0; 2]; 6];
        playback.mix_into(0, &mut output);
        mic.mix_into(0, &mut output);
        assert_eq!(output, [[0.75; 2], [1.25; 2], [0.5; 2], [0.0; 2], [0.5; 2], [0.5; 2]]);
        assert_eq!(to_pcm16(output[1][0]), i16::MAX);
    }

    #[test]
    fn consecutive_packets_snap_to_previous_sample_despite_timestamp_rounding() {
        let mut queue = AudioQueue::default();
        queue.push(packet(40, 0, 4, 0.25), 48_000, 48_000);
        queue.push(packet(44, 6, 3, 0.5), 48_000, 48_000);
        let mut output = [[0.0; 2]; 7];
        queue.mix_into(0, &mut output[..5]);
        queue.mix_into(5, &mut output[5..]);
        assert_eq!(
            output,
            [[0.25; 2], [0.25; 2], [0.25; 2], [0.25; 2], [0.5; 2], [0.5; 2], [0.5; 2]]
        );
    }

    #[test]
    fn linear_resampling_preserves_duration_and_interpolates() {
        let samples = vec![[0.0; 2], [0.5; 2], [1.0; 2]];
        assert_eq!(
            resample(samples, 0, 24_000, 48_000),
            [[0.0; 2], [0.25; 2], [0.5; 2], [0.75; 2], [1.0; 2], [1.0; 2]]
        );
        let frames = (0..100)
            .map(|n| resample(vec![[0.0; 2]; 441], n * 441, 44_100, 48_000).len())
            .sum::<usize>();
        assert_eq!(frames, 48_000);
    }

    #[test]
    fn wholly_silent_segments_pad_and_continue_after_pause() {
        let mut timeline = Timeline::new(44_100);
        let mut output_frames = 0;
        let mut write = |pcm: &[i16], start| {
            assert_eq!(start, frame_time(output_frames, 44_100));
            assert!(pcm.iter().all(|sample| *sample == 0));
            output_frames += pcm.len() as i64 / 2;
            Ok(())
        };
        let first = 9_876_543;
        timeline.emit_until(first, &mut [], &mut write).unwrap();
        timeline.completed_hns = first;
        timeline.origin_hns = 370_000_000; // QPC moves while paused, recorded time does not.
        timeline
            .emit_until(HNS_PER_SECOND - first, &mut [], &mut write)
            .unwrap();
        assert_eq!(output_frames, 44_100);
    }

    #[test]
    fn soft_limiter_is_exact_identity_below_knee_and_bounds_overdrive() {
        for x in [-0.7_f32, -0.5, -0.1, 0.0, 0.25, 0.6999, 0.7] {
            assert_eq!(soft_limit_sample(x), x, "膝点内应严格直通: {x}");
        }
        assert_eq!(soft_limit_sample(f32::NAN), 0.0);
        assert_eq!(soft_limit_sample(f32::INFINITY), 0.0);
        assert_eq!(soft_limit_sample(f32::NEG_INFINITY), 0.0);

        let mid = soft_limit_sample(1.0);
        assert!(mid > 0.7 && mid < 1.0, "1.0 应平滑压在 (0.7, 1.0): {mid}");
        assert!((soft_limit_sample(-1.0) + mid).abs() < 1e-6, "正负对称");

        let plus_6db = soft_limit_sample(2.0);
        assert!(
            plus_6db > mid && plus_6db < 1.0,
            "+6dB 过载应严格低于 1.0 不硬削波: {plus_6db}"
        );
        let neg_6db = soft_limit_sample(-2.0);
        assert!(neg_6db < -mid && neg_6db > -1.0, "-6dB 过载应严格高于 -1.0: {neg_6db}");

        // 极端过载依然严格落在 [-1.0, 1.0]
        for extreme in [-50.0_f32, -4.0, 4.0, 50.0] {
            let y = soft_limit_sample(extreme);
            assert!((-1.0..=1.0).contains(&y), "极端样本 {extreme} 越界: {y}");
        }
    }

    #[test]
    fn per_source_gains_scale_separately_and_mix_soft_limits_before_pcm16() {
        let mut sys = AudioQueue::default();
        sys.push(packet(0, 0, 2, 0.4), 48_000, 48_000);
        let mut mic = AudioQueue::default();
        mic.push(packet(0, 0, 2, 0.3), 48_000, 48_000);

        let gains = AudioGains::new(1.5, 0.5);
        let mut mixed = [[0.0; 2]; 2];
        sys.mix_into_with_gain(0, gains.system, &mut mixed);
        mic.mix_into_with_gain(0, gains.microphone, &mut mixed);
        // 0.4 * 1.5 + 0.3 * 0.5 = 0.75
        assert!((mixed[0][0] - 0.75).abs() < 1e-6);

        let mut pcm = Vec::new();
        mix_to_pcm16(&mixed, &mut pcm);
        let expected = to_pcm16(soft_limit_sample(0.75));
        assert_eq!(pcm, vec![expected; 4]);

        // 双轨满幅度 1.0 + 1.0 = 2.0 (+6dB) 经软限幅后不硬顶在 32767
        let mut loud_sys = AudioQueue::default();
        loud_sys.push(packet(0, 0, 1, 1.0), 48_000, 48_000);
        let mut loud_mic = AudioQueue::default();
        loud_mic.push(packet(0, 0, 1, 1.0), 48_000, 48_000);
        let mut hot = [[0.0; 2]; 1];
        loud_sys.mix_into_with_gain(0, 1.0, &mut hot);
        loud_mic.mix_into_with_gain(0, 1.0, &mut hot);
        assert_eq!(hot[0], [2.0, 2.0]);
        mix_to_pcm16(&hot, &mut pcm);
        assert!(
            pcm[0] > 32_000 && pcm[0] < i16::MAX,
            "双轨过载应软限幅而非硬削波: {}",
            pcm[0]
        );

        // 静音轨 (0.0) 不叠加且正常消费队列，越界增益被钳制在 0.0..=2.0
        let mut muted = AudioQueue::default();
        muted.push(packet(0, 0, 2, 0.9), 48_000, 48_000);
        let mut out = [[0.0; 2]; 2];
        muted.mix_into_with_gain(0, 0.0, &mut out);
        assert_eq!(out, [[0.0; 2]; 2]);
        assert!(muted.chunks.is_empty(), "静音轨同样应消费过期音频包避免堆积");

        let clamped = AudioGains::new(9.0, -3.0);
        assert_eq!(clamped.system, 2.0);
        assert_eq!(clamped.microphone, 0.0);
    }
}
