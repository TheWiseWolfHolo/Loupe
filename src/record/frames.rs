// SPDX-License-Identifier: GPL-3.0-only
//! GIF / WebP 录制的帧缓存：帧边录边写进临时文件，内存里只留最近解出来的一帧，
//! 所以录多久只取决于磁盘剩余空间。
//!
//! 屏幕录制相邻两帧大部分像素相同，每帧只存和上一帧不同的块；每隔 [`KEY_EVERY`] 帧存一张完整帧，
//! 这样剪辑时随便拖到哪一帧，最多回放 `KEY_EVERY - 1` 个差分就能还原。
//!
//! 差分帧的字节布局：重复的 `[跳过块数 u32][原样块数 u32][原样字节]`，块长 [`BLOCK`] 字节，末块可以不满。

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::core::HSTRING;

use super::RecordedFrame;

const BLOCK: usize = 1024;
const KEY_EVERY: usize = 60;
/// 临时目录所在磁盘剩余空间低于这个数就停止录制，给系统和导出文件留余地。
pub(super) const MIN_FREE_BYTES: u64 = 1 << 30;
/// 每写这么多帧查一次磁盘剩余空间。
const SPACE_CHECK_EVERY: usize = 30;
/// 高分辨率下 30 帧可能有几 GiB，写满这么多字节也要查一次。
const SPACE_CHECK_BYTES: u64 = 256 << 20;

fn space_check_due(frames: usize, unchecked_bytes: u64) -> bool {
    frames.is_multiple_of(SPACE_CHECK_EVERY) || unchecked_bytes >= SPACE_CHECK_BYTES
}
/// 上次异常退出留下的缓存文件，超过这个时间就清掉。
const STALE_AFTER: Duration = Duration::from_secs(24 * 3600);

/// 编码器读取帧的统一入口：磁盘缓存、剪辑后的片段和测试用的内存帧都实现它。
pub trait FrameSource {
    fn len(&self) -> usize;
    fn delay_ms(&self, idx: usize) -> u32;
    /// 取第 `idx` 帧的 RGBA 像素。返回的切片在下一次调用前有效。
    fn frame(&mut self, idx: usize) -> Result<&[u8], String>;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl FrameSource for Vec<RecordedFrame> {
    fn len(&self) -> usize {
        <[RecordedFrame]>::len(self)
    }

    fn delay_ms(&self, idx: usize) -> u32 {
        self[idx].delay_ms
    }

    fn frame(&mut self, idx: usize) -> Result<&[u8], String> {
        Ok(&self[idx].rgba)
    }
}

struct Entry {
    offset: u64,
    len: u32,
    key: bool,
    delay_ms: u32,
}

pub struct FrameStore {
    file: File,
    path: PathBuf,
    frame_bytes: usize,
    entries: Vec<Entry>,
    end: u64,
    /// 写入一侧：上一帧的完整像素，用来算差分。
    prev: Vec<u8>,
    scratch: Vec<u8>,
    /// 读取一侧：最近解出来的帧及其下标。
    cache: Vec<u8>,
    cached: Option<usize>,
    low_disk: bool,
    /// 上次查剩余空间之后写入的字节数。
    unchecked_bytes: u64,
}

fn spool_dir() -> PathBuf {
    std::env::temp_dir().join("loupe")
}

fn purge_stale(dir: &Path) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in read.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !(name.starts_with("rec-") && name.ends_with(".frames")) {
            continue;
        }
        let stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| SystemTime::now().duration_since(t).ok())
            .is_some_and(|age| age > STALE_AFTER);
        if stale {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

pub(super) fn free_bytes(dir: &Path) -> Option<u64> {
    let mut free = 0u64;
    unsafe { GetDiskFreeSpaceExW(&HSTRING::from(dir.as_os_str()), Some(&mut free), None, None) }.ok()?;
    Some(free)
}

impl FrameStore {
    pub fn create(w: u32, h: u32) -> Result<Self, String> {
        let dir = spool_dir();
        std::fs::create_dir_all(&dir).map_err(|e| format!("创建录屏缓存目录失败：{e}"))?;
        purge_stale(&dir);
        if free_bytes(&dir).is_some_and(|free| free < MIN_FREE_BYTES) {
            return Err(format!(
                "临时目录所在磁盘剩余空间不足 1 GB，无法录制：{}",
                dir.display()
            ));
        }
        let stamp = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let path = dir.join(format!("rec-{}-{stamp}.frames", std::process::id()));
        Self::create_at(path, w, h)
    }

    fn create_at(path: PathBuf, w: u32, h: u32) -> Result<Self, String> {
        let frame_bytes = (w as usize)
            .checked_mul(h as usize)
            .and_then(|n| n.checked_mul(4))
            .filter(|n| *n > 0)
            .ok_or("录屏区域尺寸无效")?;
        let file = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| format!("创建录屏缓存文件失败：{e}"))?;
        Ok(Self {
            file,
            path,
            frame_bytes,
            entries: Vec::new(),
            end: 0,
            prev: Vec::new(),
            scratch: Vec::new(),
            cache: Vec::new(),
            cached: None,
            low_disk: false,
            unchecked_bytes: 0,
        })
    }

    /// 磁盘剩余空间已低于下限；录制方看到后应当收尾。
    pub fn low_disk(&self) -> bool {
        self.low_disk
    }

    pub fn delays(&self) -> Vec<u32> {
        self.entries.iter().map(|e| e.delay_ms).collect()
    }

    pub fn push(&mut self, rgba: &[u8], delay_ms: u32) -> Result<(), String> {
        if rgba.len() != self.frame_bytes {
            return Err(format!(
                "录屏帧像素长度异常：期望 {}，实际 {}",
                self.frame_bytes,
                rgba.len()
            ));
        }
        let key = self.entries.len().is_multiple_of(KEY_EVERY);
        let body: &[u8] = if key {
            rgba
        } else {
            encode_delta(&self.prev, rgba, &mut self.scratch);
            &self.scratch
        };
        self.file
            .seek(SeekFrom::Start(self.end))
            .and_then(|_| self.file.write_all(body))
            .map_err(|e| format!("写入录屏缓存失败：{e}"))?;
        self.entries.push(Entry {
            offset: self.end,
            len: body.len() as u32,
            key,
            delay_ms,
        });
        self.end += body.len() as u64;
        self.prev.clear();
        self.prev.extend_from_slice(rgba);
        self.unchecked_bytes += body.len() as u64;
        if space_check_due(self.entries.len(), self.unchecked_bytes)
            && let Some(dir) = self.path.parent()
        {
            self.unchecked_bytes = 0;
            self.low_disk = free_bytes(dir).is_some_and(|free| free < MIN_FREE_BYTES);
        }
        Ok(())
    }

    fn read_body(&mut self, idx: usize) -> Result<(), String> {
        let entry = &self.entries[idx];
        self.scratch.resize(entry.len as usize, 0);
        self.file
            .seek(SeekFrom::Start(entry.offset))
            .and_then(|_| self.file.read_exact(&mut self.scratch))
            .map_err(|e| format!("读取录屏缓存失败：{e}"))
    }

    fn step_to(&mut self, idx: usize) -> Result<(), String> {
        self.read_body(idx)?;
        if self.entries[idx].key {
            self.cache.clear();
            self.cache.extend_from_slice(&self.scratch);
        } else {
            apply_delta(&mut self.cache, &self.scratch)?;
        }
        if self.cache.len() != self.frame_bytes {
            return Err("录屏缓存已损坏".into());
        }
        self.cached = Some(idx);
        Ok(())
    }
}

impl FrameSource for FrameStore {
    fn len(&self) -> usize {
        self.entries.len()
    }

    fn delay_ms(&self, idx: usize) -> u32 {
        self.entries[idx].delay_ms
    }

    fn frame(&mut self, idx: usize) -> Result<&[u8], String> {
        if idx >= self.entries.len() {
            return Err("录屏帧下标越界".into());
        }
        if self.cached != Some(idx) {
            // 顺着已解出的帧往后走最省；否则从最近的完整帧开始回放
            let from = match self.cached {
                Some(at) if at < idx && !(at + 1..=idx).any(|i| self.entries[i].key) => at + 1,
                _ => (0..=idx).rev().find(|i| self.entries[*i].key).unwrap_or(0),
            };
            self.cached = None;
            for i in from..=idx {
                self.step_to(i)?;
            }
        }
        Ok(&self.cache)
    }
}

impl Drop for FrameStore {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn encode_delta(prev: &[u8], cur: &[u8], out: &mut Vec<u8>) {
    out.clear();
    let mut blocks = prev.chunks(BLOCK).zip(cur.chunks(BLOCK)).peekable();
    while blocks.peek().is_some() {
        let mut skip = 0u32;
        while blocks.next_if(|(a, b)| a == b).is_some() {
            skip += 1;
        }
        let head = out.len();
        out.extend_from_slice(&skip.to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        let mut literal = 0u32;
        while let Some((_, b)) = blocks.next_if(|(a, b)| a != b) {
            out.extend_from_slice(b);
            literal += 1;
        }
        out[head + 4..head + 8].copy_from_slice(&literal.to_le_bytes());
    }
}

fn apply_delta(frame: &mut [u8], delta: &[u8]) -> Result<(), String> {
    let bad = || "录屏缓存已损坏".to_string();
    let (mut pos, mut at) = (0usize, 0usize);
    while pos < delta.len() {
        let head = delta.get(pos..pos + 8).ok_or_else(bad)?;
        let skip = u32::from_le_bytes(head[..4].try_into().unwrap()) as usize;
        let literal = u32::from_le_bytes(head[4..].try_into().unwrap()) as usize;
        pos += 8;
        at = at
            .checked_add(skip.checked_mul(BLOCK).ok_or_else(bad)?)
            .ok_or_else(bad)?;
        if literal == 0 {
            continue;
        }
        let len = literal
            .checked_mul(BLOCK)
            .ok_or_else(bad)?
            .min(frame.len().checked_sub(at).ok_or_else(bad)?);
        let src = delta.get(pos..pos + len).ok_or_else(bad)?;
        frame.get_mut(at..at + len).ok_or_else(bad)?.copy_from_slice(src);
        pos += len;
        at += len;
    }
    Ok(())
}

/// 剪辑后待导出的片段：从缓存里取 `[start, start + delays.len())`，每帧时长已按倍速换算。
pub struct Clip<S: FrameSource> {
    source: S,
    start: usize,
    delays: Vec<u32>,
}

impl<S: FrameSource> Clip<S> {
    pub fn new(source: S, start: usize, delays: Vec<u32>) -> Self {
        Self { source, start, delays }
    }

    /// 导出失败时交还底层帧源，让用户回到剪辑态重试或换格式/目录，不丢掉唯一录屏缓存。
    pub fn into_source(self) -> S {
        self.source
    }
}

impl<S: FrameSource> FrameSource for Clip<S> {
    fn len(&self) -> usize {
        self.delays.len()
    }

    fn delay_ms(&self, idx: usize) -> u32 {
        self.delays[idx]
    }

    fn frame(&mut self, idx: usize) -> Result<&[u8], String> {
        self.source.frame(self.start + idx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn space_is_rechecked_by_frame_count_or_by_bytes_written() {
        assert!(space_check_due(30, 0));
        assert!(!space_check_due(7, SPACE_CHECK_BYTES - 1));
        // 7680×4320 RGBA 的关键帧约 127 MiB，三帧内就要查一次
        assert!(space_check_due(3, 3 * 7680 * 4320 * 4));
    }

    fn store(w: u32, h: u32, tag: &str) -> FrameStore {
        let dir = spool_dir();
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("test-{}-{tag}.frames", std::process::id()));
        let _ = std::fs::remove_file(&path);
        FrameStore::create_at(path, w, h).unwrap()
    }

    /// 第 `i` 帧：大部分像素不变，只有一小段随帧号变化；偶尔整帧全变。
    fn frame(i: usize, len: usize) -> Vec<u8> {
        let mut px = vec![7u8; len];
        if i % 17 == 5 {
            px.iter_mut().enumerate().for_each(|(k, b)| *b = (k + i) as u8);
        }
        let at = (i * 37) % (len - 8);
        px[at..at + 8].copy_from_slice(&(i as u64).to_le_bytes());
        px
    }

    #[test]
    fn every_frame_reads_back_exactly_in_any_order() {
        // 帧长故意不是块长的整数倍，覆盖末块不满的情况
        let (w, h) = (53, 41);
        let len = (w * h * 4) as usize;
        let mut s = store(w, h, "order");
        let count = KEY_EVERY * 2 + 9;
        for i in 0..count {
            s.push(&frame(i, len), 10 + i as u32).unwrap();
        }
        assert_eq!(s.len(), count);
        assert_eq!(s.delays()[3], 13);
        for i in 0..count {
            assert_eq!(s.frame(i).unwrap(), frame(i, len), "顺序读第 {i} 帧");
        }
        for i in [count - 1, 0, KEY_EVERY + 1, KEY_EVERY - 1, 5, KEY_EVERY, 4, count - 2] {
            assert_eq!(s.frame(i).unwrap(), frame(i, len), "跳读第 {i} 帧");
        }
        assert!(s.frame(count).is_err());
    }

    #[test]
    fn static_screen_costs_almost_nothing_on_disk() {
        let (w, h) = (320, 200);
        let len = (w * h * 4) as usize;
        let mut s = store(w, h, "static");
        let still = vec![42u8; len];
        for _ in 0..KEY_EVERY {
            s.push(&still, 66).unwrap();
        }
        // 一张完整帧，加上 59 个只有 8 字节头的差分
        assert_eq!(s.end, (len + (KEY_EVERY - 1) * 8) as u64);
    }

    #[test]
    fn rejects_wrong_sized_frame_and_removes_file_on_drop() {
        let mut s = store(4, 4, "drop");
        assert!(s.push(&[0; 63], 10).is_err());
        s.push(&[0; 64], 10).unwrap();
        let path = s.path.clone();
        assert!(path.exists());
        drop(s);
        assert!(!path.exists());
    }

    #[test]
    fn clip_maps_indices_and_delays() {
        let frames: Vec<RecordedFrame> = (0..5u8)
            .map(|i| RecordedFrame {
                rgba: vec![i; 4],
                delay_ms: 50,
            })
            .collect();
        let mut clip = Clip::new(frames, 1, vec![25, 25, 25]);
        assert_eq!(clip.len(), 3);
        assert_eq!(clip.delay_ms(2), 25);
        assert_eq!(clip.frame(0).unwrap(), [1; 4]);
        assert_eq!(clip.frame(2).unwrap(), [3; 4]);
    }

    #[test]
    fn corrupt_delta_is_an_error_not_a_panic() {
        let mut frame = vec![0u8; 100];
        assert!(apply_delta(&mut frame, &[1, 0, 0, 0]).is_err());
        let mut bad = Vec::new();
        bad.extend_from_slice(&5u32.to_le_bytes());
        bad.extend_from_slice(&1u32.to_le_bytes());
        assert!(apply_delta(&mut frame, &bad).is_err());
    }

    /// 量落盘缓存和三档编码的耗时与体积：
    /// `cargo test -- --ignored benchmark_spool_and_encoders --nocapture`
    /// 画面模拟普通屏幕录制：静止背景上有一块滚动的文字区和一个移动的小方块。
    #[test]
    #[ignore]
    fn benchmark_spool_and_encoders() {
        use crate::record::{RecordQuality, encode_gif, encode_webp};
        use std::time::Instant;

        let (w, h) = (1920u32, 1080u32);
        let len = (w * h * 4) as usize;
        let count = 300usize;
        let mut base = vec![245u8; len];
        base.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p[3] = 255);
        let render = |i: usize| {
            let mut px = base.clone();
            // 600×400 的「文字区」每帧向上滚 3 行
            for y in 300..700usize {
                for x in 200..800usize {
                    let v = if ((y + i * 3) / 9).is_multiple_of(2) && !(x / 7 + (y + i * 3) / 18).is_multiple_of(3) {
                        30
                    } else {
                        250
                    };
                    let at = (y * w as usize + x) * 4;
                    px[at..at + 3].fill(v);
                }
            }
            // 24×24 的方块横向移动
            let bx = 900 + (i * 5) % 800;
            for y in 800..824usize {
                for x in bx..bx + 24 {
                    let at = (y * w as usize + x) * 4;
                    px[at..at + 3].copy_from_slice(&[217, 119, 87]);
                }
            }
            px
        };

        let mut s = store(w, h, "bench");
        let mut push_ms = 0.0f64;
        let mut worst_ms = 0.0f64;
        for i in 0..count {
            let px = render(i);
            let t = Instant::now();
            s.push(&px, 33).unwrap();
            let ms = t.elapsed().as_secs_f64() * 1000.0;
            push_ms += ms;
            worst_ms = worst_ms.max(ms);
        }
        eprintln!(
            "落盘 {count} 帧 {w}×{h}：平均 {:.1} ms/帧，最慢 {:.1} ms，缓存文件 {:.1} MB（原始像素 {:.0} MB）",
            push_ms / count as f64,
            worst_ms,
            s.end as f64 / 1048576.0,
            (len * count) as f64 / 1048576.0
        );
        let t = Instant::now();
        for i in (0..count).rev().step_by(37) {
            s.frame(i).unwrap();
        }
        eprintln!(
            "倒着跳读 {} 帧：{:.0} ms",
            count.div_ceil(37),
            t.elapsed().as_secs_f64() * 1000.0
        );

        let dir = spool_dir();
        for quality in [RecordQuality::Quality, RecordQuality::Balanced, RecordQuality::Size] {
            for (ext, is_gif) in [("gif", true), ("webp", false)] {
                let path = dir.join(format!("bench-{}.{ext}", quality.label()));
                let t = Instant::now();
                if is_gif {
                    encode_gif::encode_gif(&mut s, w, h, &path, quality.anim()).unwrap();
                } else {
                    encode_webp::encode_webp(&mut s, w, h, &path, quality.anim()).unwrap();
                }
                eprintln!(
                    "{ext:<4} {}：{:.1} MB，编码 {:.1} 秒",
                    quality.label(),
                    std::fs::metadata(&path).unwrap().len() as f64 / 1048576.0,
                    t.elapsed().as_secs_f64()
                );
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}
