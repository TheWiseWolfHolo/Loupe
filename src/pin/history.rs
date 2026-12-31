// SPDX-License-Identifier: GPL-3.0-only
//! 最近关闭的贴图以 PNG 保存，恢复时从磁盘读取。

use std::collections::VecDeque;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, mpsc};
use std::time::{SystemTime, UNIX_EPOCH};

use tiny_skia::Pixmap;

use super::scale;

const MAX_HISTORY: usize = 20;

#[derive(Clone)]
pub(super) struct ClosedPin {
    pub(super) path: PathBuf,
    pub(super) x: i32,
    pub(super) y: i32,
}

impl ClosedPin {
    fn new(dir: &Path, x: i32, y: i32) -> Self {
        static SEQUENCE: AtomicU32 = AtomicU32::new(0);
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let seq = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("pin-{timestamp:024}-{seq:010}_{x}_{y}.png"));
        Self { path, x, y }
    }

    fn from_path(path: PathBuf) -> Option<Self> {
        if path.extension()? != "png" {
            return None;
        }
        let (stamp, coords) = path.file_stem()?.to_str()?.strip_prefix("pin-")?.split_once('_')?;
        let (time, seq) = stamp.split_once('-')?;
        time.parse::<u128>().ok()?;
        seq.parse::<u32>().ok()?;
        let (x, y) = coords.split_once('_')?;
        let x = x.parse().ok()?;
        let y = y.parse().ok()?;
        Some(Self { path, x, y })
    }
}

#[derive(Default)]
struct HistoryRing {
    items: VecDeque<ClosedPin>,
    pending: usize,
}

impl HistoryRing {
    fn open(dir: &Path) -> io::Result<Self> {
        let files = match fs::read_dir(dir) {
            Ok(files) => files,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e),
        };
        let mut items = Vec::new();
        for entry in files {
            let entry = entry?;
            if entry.file_type()?.is_file()
                && let Some(pin) = ClosedPin::from_path(entry.path())
            {
                items.push(pin);
            }
        }
        items.sort_unstable_by(|a, b| a.path.cmp(&b.path));
        Ok(Self {
            items: items.into(),
            pending: 0,
        })
    }

    fn prune(&mut self) -> io::Result<()> {
        while self.items.len() > MAX_HISTORY {
            let oldest = self.items.front().unwrap();
            remove_file(&oldest.path)?;
            self.items.pop_front();
        }
        Ok(())
    }

    fn remove(&mut self, path: &Path) -> io::Result<()> {
        remove_file(path)?;
        self.items.retain(|pin| pin.path != path);
        Ok(())
    }
}

fn remove_file(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

enum WriteJob {
    Save(ClosedPin, Pixmap, Vec<crate::editor::Object>),
    Flush(mpsc::Sender<()>),
}

static WRITER: OnceLock<mpsc::Sender<WriteJob>> = OnceLock::new();

fn default_dir() -> PathBuf {
    super::persist::session_dir().join("closed")
}

fn lock() -> MutexGuard<'static, HistoryRing> {
    static HISTORY: OnceLock<Mutex<HistoryRing>> = OnceLock::new();
    HISTORY
        .get_or_init(|| {
            let mut ring = match HistoryRing::open(&default_dir()) {
                Ok(ring) => ring,
                Err(e) => {
                    eprintln!("[loupe] 读取已关闭的贴图列表失败：{e}");
                    HistoryRing::default()
                }
            };
            if let Err(e) = ring.prune() {
                eprintln!("[loupe] 清理超限的已关闭贴图失败：{e}");
            }
            Mutex::new(ring)
        })
        .lock()
        .unwrap()
}

fn writer() -> &'static mpsc::Sender<WriteJob> {
    WRITER.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for job in rx {
                match job {
                    WriteJob::Save(pin, raw, objects) => {
                        let saved = save_closed(&pin.path, &raw, &objects);
                        let mut ring = lock();
                        ring.pending -= 1;
                        match saved {
                            Ok(()) => {
                                ring.items.push_back(pin);
                                if let Err(e) = ring.prune() {
                                    eprintln!("[loupe] 清理超限的已关闭贴图失败：{e}");
                                }
                            }
                            Err(e) => eprintln!("[loupe] 保存已关闭的贴图失败：{e}"),
                        }
                    }
                    WriteJob::Flush(reply) => {
                        let _ = reply.send(());
                    }
                }
            }
        });
        tx
    })
}

#[cfg(test)]
fn save_png(path: &Path, raw: &Pixmap) -> Result<(), String> {
    save_closed(path, raw, &[])
}

fn save_closed(path: &Path, raw: &Pixmap, objects: &[crate::editor::Object]) -> Result<(), String> {
    let straight = scale::unpremultiply_pixmap(raw).ok_or("贴图尺寸无效")?;
    let dir = path.parent().ok_or("贴图目录无效")?;
    fs::create_dir_all(dir).map_err(|e| format!("创建贴图目录失败。{e}"))?;
    if objects.is_empty() {
        crate::output::save_png(&straight, path)
    } else {
        super::edit::save_document(path, &straight, objects)
    }
}

/// 关闭时只移交原图，PNG 编码和写盘在后台串行完成。
pub(super) fn record_closed(raw_premul: Pixmap, x: i32, y: i32, objects: Vec<crate::editor::Object>) {
    let pin = ClosedPin::new(&default_dir(), x, y);
    lock().pending += 1;
    if writer().send(WriteJob::Save(pin, raw_premul, objects)).is_err() {
        lock().pending -= 1;
        eprintln!("[loupe] 无法将已关闭贴图发送给写入线程");
    }
}

/// 恢复与退出前等待已经关闭的贴图写入完成。
pub(super) fn flush() {
    if let Some(writer) = WRITER.get() {
        let (tx, rx) = mpsc::channel();
        if writer.send(WriteJob::Flush(tx)).is_ok() {
            let _ = rx.recv();
        }
    }
}

pub(super) fn latest() -> Option<ClosedPin> {
    flush();
    lock().items.back().cloned()
}

pub(super) fn skip_unreadable(path: &Path) {
    lock().items.retain(|pin| pin.path != path);
}

pub(super) fn remove(path: &Path) -> io::Result<()> {
    lock().remove(path)
}

pub(super) fn count() -> usize {
    let ring = lock();
    (ring.items.len() + ring.pending).min(MAX_HISTORY)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tiny_skia::IntSize;

    #[test]
    fn ring_restores_disk_order_coordinates_and_capacity() {
        let dir = std::env::temp_dir().join("loupe-closed-pins-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        for i in 0..MAX_HISTORY as i32 + 3 {
            let pin = ClosedPin::new(&dir, -i * 10, i * 20);
            fs::write(&pin.path, []).unwrap();
        }

        let mut ring = HistoryRing::open(&dir).unwrap();
        ring.prune().unwrap();
        assert_eq!(ring.items.len(), MAX_HISTORY);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), MAX_HISTORY);
        let newest = ring.items.back().unwrap().clone();
        assert_eq!((newest.x, newest.y), (-220, 440));
        let oldest = ring.items.front().unwrap();
        assert_eq!((oldest.x, oldest.y), (-30, 60));

        ring.remove(&newest.path).unwrap();
        assert!(!newest.path.exists());
        assert_eq!(HistoryRing::open(&dir).unwrap().items.len(), MAX_HISTORY - 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn record_and_restore_preserves_translucent_pin() {
        let dir = std::env::temp_dir().join("loupe-closed-pin-alpha-test");
        let _ = fs::remove_dir_all(&dir);
        let pin = ClosedPin::new(&dir, -47, 54);
        let premul = Pixmap::from_vec(vec![100, 50, 25, 128], IntSize::from_wh(1, 1).unwrap()).unwrap();
        save_png(&pin.path, &premul).unwrap();
        let straight = super::super::anim::decode_png_file(&pin.path).unwrap();
        let d = straight.data();
        assert_eq!(d[3], 128);
        assert!((d[0] as i32 - 200).abs() <= 2);
        assert!((d[1] as i32 - 100).abs() <= 2);
        assert!((d[2] as i32 - 50).abs() <= 2);
        fs::remove_dir_all(dir).unwrap();
    }
}
