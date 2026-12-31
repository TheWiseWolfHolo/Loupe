// SPDX-License-Identifier: GPL-3.0-only
//! 截图历史与轻量元数据索引落盘（`history/shots/*.png` + `history/index.json`）。
//! 解码缓存随覆盖层创建和释放，绝不在后台空闲自动跑 OCR。

mod index;
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::{self, ErrorKind, Read};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tiny_skia::Pixmap;
use windows::Win32::Storage::FileSystem::{MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::core::PCWSTR;

pub const DEFAULT_MAX_SHOTS: usize = 50;
const MEMORY_CACHE_CAP: usize = 5;
const MAX_PENDING_OCR_TARGETS: usize = 64;

static HISTORY_SEQ: AtomicU32 = AtomicU32::new(0);
static GENERATION: AtomicU64 = AtomicU64::new(0);
static DISK: Mutex<()> = Mutex::new(());
static RECENT: Mutex<Option<RecentEdit>> = Mutex::new(None);
static LAST_SUBMITTED: AtomicU64 = AtomicU64::new(0);

#[derive(Clone)]
pub(crate) struct RecentEdit {
    pub(crate) filename: String,
    pub(crate) rect: crate::overlay::geometry::SelRect,
    pub(crate) origin: (i32, i32),
    pub(crate) objects: Vec<crate::editor::Object>,
}
pub(crate) fn can_resume() -> bool {
    RECENT.lock().is_ok_and(|slot| slot.is_some())
}

pub(crate) fn resume() -> Result<(Pixmap, RecentEdit), String> {
    let edit = RECENT
        .lock()
        .map_err(|_| "截图记录不可用")?
        .clone()
        .ok_or("没有可继续编辑的截图")?;
    let full = load_shot_pixmap(&edit.filename)?;
    let r = edit.rect;
    let rect = tiny_skia::IntRect::from_xywh(r.x, r.y, r.w as u32, r.h as u32).ok_or("选区尺寸无效")?;
    let pixels = full
        .clone_rect(rect)
        .filter(|pm| pm.width() == r.w as u32 && pm.height() == r.h as u32)
        .ok_or("截图尺寸已改变")?;
    if !RECENT
        .lock()
        .is_ok_and(|s| s.as_ref().is_some_and(|e| e.filename == edit.filename))
    {
        return Err("历史截图已更改".into());
    }
    Ok((pixels, edit))
}

/// 异步云端 OCR / 文档 / 公式任务与其归属截图的精确绑定。
#[derive(Clone, Debug, PartialEq, Eq)]
struct AsyncOcrTarget {
    filename: String,
    generation: u64,
}

static PENDING_ASYNC_OCR_TARGETS: Mutex<Option<HashMap<u64, AsyncOcrTarget>>> = Mutex::new(None);

/// 历史截图索引条目（保存在 `history/index.json`）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HistoryEntry {
    pub filename: String,
    pub unix_ms: u64,
    pub width: u32,
    pub height: u32,
    pub process: String,
    pub title: String,
    pub ocr_text: String,
    #[serde(default)]
    pub ocr_indexed: bool,
}

impl HistoryEntry {
    /// 是否已完成 OCR 索引（兼容旧版 index.json：非空 `ocr_text` 视为已索引）。
    pub fn is_ocr_indexed(&self) -> bool {
        self.ocr_indexed || !self.ocr_text.trim().is_empty()
    }
}

fn default_dir() -> PathBuf {
    crate::settings::Config::config_dir().join("history").join("shots")
}

/// 索引文件路径：`.../history/shots` 旁边的 `.../history/index.json`。
/// 若测试传入自定义扁平目录（末段不是 `shots`），则放在该目录的兄弟或自身内部以避免污染全局临时目录。
fn index_path_for(shots_dir: &Path) -> PathBuf {
    if shots_dir.file_name().is_some_and(|n| n.eq_ignore_ascii_case("shots"))
        && let Some(parent) = shots_dir.parent()
    {
        return parent.join("index.json");
    }
    shots_dir.join("index.json")
}

/// 当前系统 Unix 毫秒时间戳。
pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u64::MAX as u128) as u64
}

fn clear_async_ocr_targets() {
    if let Ok(mut guard) = PENDING_ASYNC_OCR_TARGETS.lock()
        && let Some(map) = guard.as_mut()
    {
        map.clear();
    }
}

/// 将异步云端 OCR / 公式 / 文档任务 ID 精确绑定到对应已保存截图的文件名。
/// 当 `shot_filename` 为 `None`（例如未保存截图的直接云端识字或贴图识字）时移除该任务绑定，
/// 回包时不会改动任何无关历史截图。
#[allow(dead_code)]
pub fn bind_async_ocr_target(task_id: u64, shot_filename: Option<String>) {
    if task_id == 0 {
        return;
    }
    let cur_gen = GENERATION.load(Ordering::Acquire);
    let Ok(mut guard) = PENDING_ASYNC_OCR_TARGETS.lock() else {
        return;
    };
    let map = guard.get_or_insert_with(HashMap::new);
    match shot_filename {
        Some(filename) if is_safe_shot_filename(&filename) => {
            if map.len() >= MAX_PENDING_OCR_TARGETS {
                map.retain(|_, v| v.generation == cur_gen);
                if map.len() >= MAX_PENDING_OCR_TARGETS
                    && let Some(&oldest) = map.keys().min()
                {
                    map.remove(&oldest);
                }
            }
            map.insert(
                task_id,
                AsyncOcrTarget {
                    filename,
                    generation: cur_gen,
                },
            );
        }
        _ => {
            map.remove(&task_id);
        }
    }
}

fn take_async_ocr_target(task_id: u64) -> Option<AsyncOcrTarget> {
    if task_id == 0 {
        return None;
    }
    let mut guard = PENDING_ASYNC_OCR_TARGETS.lock().ok()?;
    guard.as_mut()?.remove(&task_id)
}

/// 异步云端 OCR / 公式 / 文档回包时，仅更新绑定到该 `task_id` 且尚未失效/删除的对应截图。
/// 若该任务未关联已保存截图、或中途已清空/关闭历史，则安全丢弃并返回 `Ok(false)`。
pub fn apply_async_ocr_result(task_id: u64, text: &str) -> Result<bool, String> {
    let _disk = DISK.lock().unwrap_or_else(|e| e.into_inner());
    apply_async_ocr_result_in(&default_dir(), task_id, text)
}

fn apply_async_ocr_result_in(dir: &Path, task_id: u64, text: &str) -> Result<bool, String> {
    let Some(target) = take_async_ocr_target(task_id) else {
        return Ok(false);
    };
    if target.generation != GENERATION.load(Ordering::Acquire) {
        return Ok(false);
    }
    update_entry_ocr_if_exists_in(dir, &target.filename, text)
}

/// 防止清空历史或关闭开关后，在途截图或异步 OCR 重新写入历史。
pub fn invalidate_sessions() {
    let _disk = DISK.lock().unwrap_or_else(|e| e.into_inner());
    GENERATION.fetch_add(1, Ordering::AcqRel);
    clear_async_ocr_targets();
    if let Ok(mut slot) = RECENT.lock() {
        *slot = None;
    }
}

/// 清理已保存在本机的截图与元数据索引，并取消之前会话的在途写入与异步 OCR 绑定。
pub fn clear() -> Result<(), String> {
    let _disk = DISK.lock().unwrap_or_else(|e| e.into_inner());
    GENERATION.fetch_add(1, Ordering::AcqRel);
    clear_async_ocr_targets();
    if let Ok(mut slot) = RECENT.lock() {
        *slot = None;
    }
    clear_with_dir(&default_dir()).map_err(|e| format!("清空截图历史失败：{e}"))
}

fn clear_with_dir(dir: &Path) -> io::Result<()> {
    for path in entries(dir)? {
        fs::remove_file(path)?;
    }
    let idx_path = index_path_for(dir);
    if let Err(e) = fs::remove_file(&idx_path)
        && e.kind() != ErrorKind::NotFound
    {
        return Err(e);
    }
    Ok(())
}

/// 在第一次翻阅时加载索引和 PNG，避免在截图首帧之前访问磁盘。
/// 同时持有本次覆盖层会话独享的截图 ID、前台元数据与离线 OCR 暂存文本，取消即随对象丢弃。
pub struct SessionHistory {
    request: SaveRequest,
    store: Option<ShotHistory>,
}

impl SessionHistory {
    pub fn new(max: usize) -> Self {
        let (filename, unix_ms) = shot_name_with_ts();
        Self {
            request: SaveRequest {
                generation: GENERATION.load(Ordering::Acquire),
                max,
                filename,
                unix_ms,
                process: String::new(),
                title: String::new(),
                ocr_text: String::new(),
            },
            store: None,
        }
    }

    /// 返回本会话预分配的确定性截图文件名。
    #[allow(dead_code)]
    pub fn shot_filename(&self) -> &str {
        &self.request.filename
    }

    /// 清空本覆盖层会话暂存的 OCR 文本（重新识字或取消关闭时调用）。
    pub fn clear_staged_ocr(&mut self) {
        self.request.ocr_text.clear();
    }

    /// 记录当前覆盖层会话识别得到的完整 OCR 文本（严格归属本会话，绝不跨截图覆盖）。
    pub fn set_staged_ocr(&mut self, text: &str) {
        if !self.request.is_current() {
            self.request.ocr_text.clear();
            return;
        }
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            self.request.ocr_text = trimmed.to_string();
        }
    }

    /// 仅当新文本不少于已暂存文本时更新（避免局部拖选复制短词冲掉整区识别结果）。
    pub fn stage_ocr_if_longer(&mut self, text: &str) {
        if !self.request.is_current() {
            self.request.ocr_text.clear();
            return;
        }
        let trimmed = text.trim();
        if !trimmed.is_empty() && trimmed.len() >= self.request.ocr_text.len() {
            self.request.ocr_text = trimmed.to_string();
        }
    }

    /// 在覆盖层确认输出（复制 / 贴图 / 保存）时记录来源进程名与窗口标题。
    pub fn stage_meta(&mut self, process: String, title: String) {
        if !self.request.is_current() {
            return;
        }
        self.request.process = process;
        self.request.title = title;
    }

    pub fn save_request(&self) -> Option<SaveRequest> {
        self.request.is_current().then(|| self.request.clone())
    }

    pub fn load(&mut self, index: usize) -> Result<Option<(Pixmap, usize)>, String> {
        if self.request.max == 0 {
            return Err("截图历史已关闭".into());
        }
        let _disk = DISK.lock().unwrap_or_else(|e| e.into_inner());
        if !self.request.is_current() {
            self.store = None;
            return Err("截图历史已更改".into());
        }
        if self.store.is_none() {
            let store =
                ShotHistory::open(&default_dir(), self.request.max).map_err(|e| format!("打开截图历史失败：{e}"))?;
            self.store = Some(store);
        }
        let store = self.store.as_mut().unwrap();
        store
            .get(index)
            .map(|image| image.map(|image| (image, store.entries.len())))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveRequest {
    generation: u64,
    max: usize,
    filename: String,
    unix_ms: u64,
    process: String,
    title: String,
    ocr_text: String,
}

impl SaveRequest {
    fn is_current(&self) -> bool {
        self.max != 0 && self.generation == GENERATION.load(Ordering::Acquire)
    }

    /// 返回本保存请求预分配的确定性截图文件名。
    #[allow(dead_code)]
    pub fn shot_filename(&self) -> &str {
        &self.filename
    }

    /// 异步写入历史截图（自动携带本会话暂存的前台元数据与 OCR 文本），返回确定性文件名。
    pub(crate) fn record_editable(mut self, pixmap: Pixmap, edit: Option<RecentEdit>) {
        if !self.is_current() {
            return;
        }
        let stamp = LAST_SUBMITTED.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        let name = self.filename.clone();
        let process = std::mem::take(&mut self.process);
        let title = std::mem::take(&mut self.title);
        let ocr = std::mem::take(&mut self.ocr_text);
        std::thread::spawn(move || {
            match self.record_with_meta(&default_dir(), &name, self.unix_ms, &pixmap, process, title, ocr) {
                Ok(Some(_)) => {
                    let _disk = DISK.lock().unwrap_or_else(|e| e.into_inner());
                    if self.is_current()
                        && let Ok(mut slot) = RECENT.lock()
                        && LAST_SUBMITTED.load(Ordering::Acquire) == stamp
                        && shot_path(&name).is_file()
                    {
                        *slot = edit;
                    }
                }
                Ok(None) => {}
                Err(e) => eprintln!("[loupe] 写入截图历史失败。{e}"),
            }
        });
    }

    #[cfg(test)]
    fn record(&self, dir: &Path, name: &str, pixmap: &Pixmap) -> Result<(), String> {
        let unix_ms = parse_unix_ms_from_filename(name).unwrap_or_else(now_unix_ms);
        self.record_with_meta(dir, name, unix_ms, pixmap, String::new(), String::new(), String::new())
            .map(|_| ())
    }

    #[cfg(test)]
    fn record_sync(&self, dir: &Path, pixmap: &Pixmap) -> Result<Option<String>, String> {
        self.record_with_meta(
            dir,
            &self.filename,
            self.unix_ms,
            pixmap,
            self.process.clone(),
            self.title.clone(),
            self.ocr_text.clone(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn record_with_meta(
        &self,
        dir: &Path,
        name: &str,
        unix_ms: u64,
        pixmap: &Pixmap,
        process: String,
        title: String,
        ocr_text: String,
    ) -> Result<Option<String>, String> {
        if !self.is_current() {
            return Ok(None);
        }
        let bytes = encode_fast_png(pixmap)?;
        let _disk = DISK.lock().unwrap_or_else(|e| e.into_inner());
        if self.is_current() {
            let trimmed_ocr = ocr_text.trim().to_string();
            let ocr_indexed = !trimmed_ocr.is_empty();
            let entry = HistoryEntry {
                filename: name.to_string(),
                unix_ms,
                width: pixmap.width(),
                height: pixmap.height(),
                process,
                title,
                ocr_text: trimmed_ocr,
                ocr_indexed,
            };
            write_shot_with_meta(dir, self.max, &bytes, entry).map_err(|e| e.to_string())?;
            return Ok(Some(name.to_string()));
        }
        Ok(None)
    }
}

/// 历史截图在磁盘上的完整路径。
pub fn shot_path(filename: &str) -> PathBuf {
    default_dir().join(filename)
}

/// 本地时区的 `YYYY-MM-DD HH:MM:SS`。
pub fn local_timestamp(unix_ms: u64) -> String {
    let (y, mo, d, h, mi, s) = local_parts_with_offset(unix_ms, local_utc_offset_secs());
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}")
}

/// 列出全部历史截图条目（自动兼容未入索引的孤儿 PNG 并忽略已失效条目，按最新优先排序）。
pub fn list_entries() -> Vec<HistoryEntry> {
    let _disk = DISK.lock().unwrap_or_else(|e| e.into_inner());
    reconcile_entries(&default_dir()).unwrap_or_default()
}

/// 多关键词大小写不敏感 AND 搜索（匹配 `ocr_text`、`title`、`process`、本地日期时间与 `WxH`），
/// 返回命中下标并按时间由新到旧排序。
pub fn search_entries(entries: &[HistoryEntry], query: &str) -> Vec<usize> {
    search_entries_with_offset(entries, query, local_utc_offset_secs())
}

fn search_entries_with_offset(entries: &[HistoryEntry], query: &str, tz_offset_secs: i64) -> Vec<usize> {
    let tokens: Vec<String> = query
        .split_whitespace()
        .map(|tok| tok.to_lowercase())
        .filter(|tok| !tok.is_empty())
        .collect();

    let mut matched: Vec<usize> = if tokens.is_empty() {
        (0..entries.len()).collect()
    } else {
        entries
            .iter()
            .enumerate()
            .filter_map(|(idx, entry)| {
                let hay = build_search_haystack(entry, tz_offset_secs);
                tokens.iter().all(|tok| hay.contains(tok.as_str())).then_some(idx)
            })
            .collect()
    };

    matched.sort_unstable_by(|&a, &b| {
        entries[b]
            .unix_ms
            .cmp(&entries[a].unix_ms)
            .then_with(|| entries[b].filename.cmp(&entries[a].filename))
    });
    matched
}

fn build_search_haystack(entry: &HistoryEntry, tz_offset_secs: i64) -> String {
    let (y, mo, d, h, mi, s) = local_parts_with_offset(entry.unix_ms, tz_offset_secs);
    let mut hay = String::with_capacity(
        entry.ocr_text.len() + entry.title.len() + entry.process.len() + entry.filename.len() + 64,
    );
    hay.push_str(&entry.ocr_text.to_lowercase());
    hay.push('\n');
    hay.push_str(&entry.title.to_lowercase());
    hay.push('\n');
    hay.push_str(&entry.process.to_lowercase());
    hay.push('\n');
    hay.push_str(&format!(
        "{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02} {y:04}/{mo:02}/{d:02} {}x{} {}×{}",
        entry.width, entry.height, entry.width, entry.height
    ));
    hay
}

/// 更新指定历史截图的 OCR 文本并标记 `ocr_indexed = true`，持久化到 `history/index.json`。
#[allow(dead_code)]
pub fn update_entry_ocr(filename: &str, ocr_text: &str) -> Result<(), String> {
    let _disk = DISK.lock().unwrap_or_else(|e| e.into_inner());
    update_entry_ocr_in(&default_dir(), filename, ocr_text)
}

fn update_entry_ocr_in(dir: &Path, filename: &str, ocr_text: &str) -> Result<(), String> {
    if !is_safe_shot_filename(filename) {
        return Err(format!("非法历史截图文件名：{filename}"));
    }
    let mut list = reconcile_entries(dir).map_err(|e| format!("读取历史索引失败：{e}"))?;
    let Some(item) = list.iter_mut().find(|e| e.filename == filename) else {
        return Err(format!("未找到历史截图：{filename}"));
    };
    item.ocr_text = ocr_text.trim().to_string();
    item.ocr_indexed = true;
    save_index(dir, &list).map_err(|e| format!("保存历史索引失败：{e}"))
}

/// 仅当指定文件名的历史截图依然存在时更新其 OCR 文本与索引标记；
/// 若该截图已被删除、被 LRU 淘汰或历史已被清空，安全忽略并返回 `Ok(false)`。
#[allow(dead_code)]
pub fn update_entry_ocr_if_exists(filename: &str, ocr_text: &str) -> Result<bool, String> {
    let _disk = DISK.lock().unwrap_or_else(|e| e.into_inner());
    update_entry_ocr_if_exists_in(&default_dir(), filename, ocr_text)
}

fn update_entry_ocr_if_exists_in(dir: &Path, filename: &str, ocr_text: &str) -> Result<bool, String> {
    if !is_safe_shot_filename(filename) {
        return Err(format!("非法历史截图文件名：{filename}"));
    }
    let mut list = reconcile_entries(dir).map_err(|e| format!("读取历史索引失败：{e}"))?;
    let Some(item) = list.iter_mut().find(|e| e.filename == filename) else {
        return Ok(false);
    };
    item.ocr_text = ocr_text.trim().to_string();
    item.ocr_indexed = true;
    save_index(dir, &list).map_err(|e| format!("保存历史索引失败：{e}"))?;
    Ok(true)
}

/// 批量更新多条历史截图的 OCR 结果并一次性原子写入 `history/index.json`。
/// 即使识别文本为空也会设置 `ocr_indexed = true`，防止无字截图反复排队；已删除条目自动跳过。
pub fn update_entries_ocr_batch(updates: &[(String, String)]) -> Result<(), String> {
    if updates.is_empty() {
        return Ok(());
    }
    let _disk = DISK.lock().unwrap_or_else(|e| e.into_inner());
    update_entries_ocr_batch_in(&default_dir(), updates)
}

fn update_entries_ocr_batch_in(dir: &Path, updates: &[(String, String)]) -> Result<(), String> {
    if updates.is_empty() {
        return Ok(());
    }
    for (filename, _) in updates {
        if !is_safe_shot_filename(filename) {
            return Err(format!("非法历史截图文件名：{filename}"));
        }
    }
    let mut list = reconcile_entries(dir).map_err(|e| format!("读取历史索引失败：{e}"))?;
    let pos_map: HashMap<String, usize> = list.iter().enumerate().map(|(i, e)| (e.filename.clone(), i)).collect();
    let mut changed = false;
    for (filename, ocr_text) in updates {
        if let Some(&idx) = pos_map.get(filename) {
            list[idx].ocr_text = ocr_text.trim().to_string();
            list[idx].ocr_indexed = true;
            changed = true;
        }
    }
    if changed {
        save_index(dir, &list).map_err(|e| format!("保存历史索引失败：{e}"))?;
    }
    Ok(())
}

/// 从磁盘和索引中删除指定的历史截图。
pub fn delete_entry(filename: &str) -> Result<(), String> {
    let _disk = DISK.lock().unwrap_or_else(|e| e.into_inner());
    delete_entry_in(&default_dir(), filename)
}

fn delete_entry_in(dir: &Path, filename: &str) -> Result<(), String> {
    if !is_safe_shot_filename(filename) {
        return Err(format!("非法历史截图文件名：{filename}"));
    }
    // 先校验索引可读，再把 PNG 移到可回滚临时位，索引更新成功后才真正删除文件，避免索引失败却丢图。
    let mut raw_index = load_raw_index(dir).map_err(|e| format!("读取历史索引失败：{e}"))?;
    let path = dir.join(filename);
    let trash_path = dir.join(format!(".del.{}.{filename}", std::process::id()));
    let mut moved_to_trash = false;
    match fs::rename(&path, &trash_path) {
        Ok(()) => moved_to_trash = true,
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(format!("删除历史截图文件失败：{e}")),
    }

    let before = raw_index.len();
    raw_index.retain(|e| e.filename != filename);
    let removed_index = raw_index.len() != before;
    let commit = reconcile_with_raw(dir, raw_index)
        .map_err(|e| format!("刷新历史索引失败：{e}"))
        .and_then(|reconciled| save_index(dir, &reconciled).map_err(|e| format!("保存历史索引失败：{e}")));

    if let Err(err) = commit {
        if moved_to_trash {
            let _ = fs::rename(&trash_path, &path);
        }
        return Err(err);
    }
    if moved_to_trash {
        let _ = fs::remove_file(&trash_path);
    }
    if let Ok(mut slot) = RECENT.lock()
        && slot.as_ref().is_some_and(|e| e.filename == filename)
    {
        *slot = None;
    }
    if !moved_to_trash && !removed_index {
        return Err(format!("未找到历史截图：{filename}"));
    }
    Ok(())
}

/// 读取历史截图的原始 PNG 字节（用于删除前短时内存暂存以支持 Ctrl+Z 撤销）。
pub fn read_shot_bytes(filename: &str) -> Result<Vec<u8>, String> {
    read_shot_bytes_in(&default_dir(), filename)
}

fn read_shot_bytes_in(dir: &Path, filename: &str) -> Result<Vec<u8>, String> {
    if !is_safe_shot_filename(filename) {
        return Err(format!("非法历史截图文件名：{filename}"));
    }
    fs::read(dir.join(filename)).map_err(|e| format!("读取历史截图失败：{e}"))
}

/// 恢复刚删除的历史截图与元数据条目（配合历史搜索窗口的短时 Ctrl+Z 撤销）。
pub fn restore_entry(entry: HistoryEntry, png_bytes: &[u8]) -> Result<(), String> {
    let _disk = DISK.lock().unwrap_or_else(|e| e.into_inner());
    restore_entry_in(&default_dir(), entry, png_bytes)
}

fn restore_entry_in(dir: &Path, mut entry: HistoryEntry, png_bytes: &[u8]) -> Result<(), String> {
    if !is_safe_shot_filename(&entry.filename) {
        return Err(format!("非法历史截图文件名：{}", entry.filename));
    }
    if !entry.ocr_text.trim().is_empty() {
        entry.ocr_indexed = true;
    }
    fs::create_dir_all(dir).map_err(|e| format!("创建历史目录失败：{e}"))?;
    // 先校验索引可读再写入图片，若后续保存索引失败则回滚刚写出的图片，保证重试不会撞同名。
    let mut raw = load_raw_index(dir).map_err(|e| format!("读取历史索引失败：{e}"))?;
    let shot_path = dir.join(&entry.filename);
    super::atomic::publish(&shot_path, png_bytes, false).map_err(|e| format!("恢复历史截图失败：{e}"))?;
    raw.retain(|e| e.filename != entry.filename);
    raw.push(entry);
    let commit = reconcile_with_raw(dir, raw)
        .map_err(|e| format!("刷新历史索引失败：{e}"))
        .and_then(|reconciled| save_index(dir, &reconciled).map_err(|e| format!("保存历史索引失败：{e}")));
    if let Err(err) = commit {
        let _ = fs::remove_file(&shot_path);
        return Err(err);
    }
    Ok(())
}

/// 按文件名读取并解码完整分辨率历史截图。
pub fn load_shot_pixmap(filename: &str) -> Result<Pixmap, String> {
    load_shot_pixmap_in(&default_dir(), filename)
}

fn load_shot_pixmap_in(dir: &Path, filename: &str) -> Result<Pixmap, String> {
    if !is_safe_shot_filename(filename) {
        return Err(format!("非法历史截图文件名：{filename}"));
    }
    let bytes = fs::read(dir.join(filename)).map_err(|e| format!("读取历史截图失败：{e}"))?;
    Pixmap::decode_png(&bytes).map_err(|e| format!("解码历史截图失败：{e}"))
}

use index::*;
struct ShotHistory {
    entries: Vec<PathBuf>,
    cache: VecDeque<(usize, Pixmap)>,
}

impl ShotHistory {
    fn open(dir: &Path, max: usize) -> io::Result<Self> {
        let mut entries = entries(dir)?;
        entries.truncate(max);
        Ok(Self {
            entries,
            cache: VecDeque::with_capacity(MEMORY_CACHE_CAP),
        })
    }

    fn get(&mut self, index: usize) -> Result<Option<Pixmap>, String> {
        let Some(path) = self.entries.get(index) else {
            return Ok(None);
        };
        let hit = self.cache.iter().position(|(key, _)| *key == index);
        let item = if let Some(position) = hit {
            self.cache.remove(position).unwrap()
        } else {
            let bytes = fs::read(path).map_err(|e| format!("读取截图历史失败：{e}"))?;
            let image = Pixmap::decode_png(&bytes).map_err(|e| format!("解码截图历史失败：{e}"))?;
            (index, image)
        };
        // 单张大画面直接转交调用方，避免在 4K/多显示器上保留五份整屏副本。
        const CACHE_BYTES: usize = 64 * 1024 * 1024;
        if item.1.data().len() > CACHE_BYTES {
            return Ok(Some(item.1));
        }
        while self.cache.iter().map(|(_, pm)| pm.data().len()).sum::<usize>() + item.1.data().len() > CACHE_BYTES {
            self.cache.pop_back();
        }
        let image = item.1.clone();
        if self.cache.len() == MEMORY_CACHE_CAP {
            self.cache.pop_back();
        }
        self.cache.push_front(item);
        Ok(Some(image))
    }
}

/// 快速编码标准非预乘 RGBA PNG（与 `Pixmap::decode_png` 无损往返）。
fn encode_fast_png(pixmap: &Pixmap) -> Result<Vec<u8>, String> {
    if pixmap.data().as_chunks::<4>().0.iter().all(|px| px[3] == 255) {
        return super::encode_png(pixmap);
    }
    let mut straight = pixmap.clone();
    crate::overlay::irregular::unpremultiply_in_place(&mut straight);
    super::encode_png(&straight)
}

/// 格式化历史卡片上展示的相对时间 / 本地时钟字符串。
pub fn format_display_time(unix_ms: u64, now_ms: u64) -> String {
    format_display_time_with_offset(unix_ms, now_ms, local_utc_offset_secs())
}

fn format_display_time_with_offset(unix_ms: u64, now_ms: u64, offset_secs: i64) -> String {
    if now_ms >= unix_ms {
        let diff_secs = (now_ms - unix_ms) / 1000;
        if diff_secs < 60 {
            return "刚刚".to_string();
        }
        if diff_secs < 3600 {
            return format!("{} 分钟前", diff_secs / 60);
        }
    }
    let (y, mo, d, h, mi, _) = local_parts_with_offset(unix_ms, offset_secs);
    let (ny, nmo, nd, _, _, _) = local_parts_with_offset(now_ms, offset_secs);
    if (y, mo, d) == (ny, nmo, nd) {
        format!("{h:02}:{mi:02}")
    } else if y == ny {
        format!("{mo:02}-{d:02} {h:02}:{mi:02}")
    } else {
        format!("{y:04}-{mo:02}-{d:02}")
    }
}

fn local_utc_offset_secs() -> i64 {
    let st = unsafe { GetLocalTime() };
    let local_days = days_from_civil(st.wYear as i32, st.wMonth as u32, st.wDay as u32);
    let local_secs = local_days * 86_400 + st.wHour as i64 * 3600 + st.wMinute as i64 * 60 + st.wSecond as i64;
    let utc_secs = (now_unix_ms() / 1000) as i64;
    // 取整到分钟消除本地与 UTC 读取间的亚秒误差
    ((local_secs - utc_secs + 30).div_euclid(60)) * 60
}

fn local_parts_with_offset(unix_ms: u64, offset_secs: i64) -> (i32, u32, u32, u32, u32, u32) {
    let secs = (unix_ms / 1000) as i64 + offset_secs;
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400) as u32;
    let (y, mo, d) = civil_from_days(days);
    let h = sod / 3600;
    let mi = (sod % 3600) / 60;
    let s = sod % 60;
    (y, mo, d, h, mi, s)
}

/// Howard Hinnant 公历转纪元天数（1970-01-01 -> 0）。
fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
    let y = i64::from(year) - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let d = u64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

/// Howard Hinnant 纪元天数转公历 `(year, month, day)`。
fn civil_from_days(z: i64) -> (i32, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (year as i32, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    static TEST_GEN_LOCK: Mutex<()> = Mutex::new(());

    fn solid_pixmap(r: u8, g: u8, b: u8) -> Pixmap {
        let mut pm = Pixmap::new(12, 8).unwrap();
        pm.fill(tiny_skia::Color::from_rgba8(r, g, b, 255));
        pm
    }

    fn first_rgb(pm: &Pixmap) -> (u8, u8, u8) {
        let d = pm.data();
        (d[0], d[1], d[2])
    }

    fn temp_history_root(tag: &str) -> (PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!("loupe-history-test-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let shots = root.join("shots");
        (root, shots)
    }

    #[test]
    fn default_max_shots_is_50_and_lru_caps_and_serves_entries() {
        assert_eq!(DEFAULT_MAX_SHOTS, 50);
        let (root, dir) = temp_history_root("lru");

        for i in 1..=55u8 {
            let bytes = encode_fast_png(&solid_pixmap(i.wrapping_mul(4), i.wrapping_mul(2), 200)).unwrap();
            write_shot(&dir, &shot_name(), DEFAULT_MAX_SHOTS, &bytes).unwrap();
        }
        assert_eq!(entries(&dir).unwrap().len(), 50);
        let indexed = reconcile_entries(&dir).unwrap();
        assert_eq!(indexed.len(), 50, "index.json 应同步裁剪到 50 条");

        let mut hist = ShotHistory::open(&dir, DEFAULT_MAX_SHOTS).unwrap();
        assert_eq!(hist.entries.len(), 50);
        for i in 0..7 {
            assert!(hist.get(i).unwrap().is_some());
        }
        assert_eq!(hist.cache.len(), MEMORY_CACHE_CAP);
        assert_eq!(first_rgb(&hist.get(0).unwrap().unwrap()), (220, 110, 200));
        assert_eq!(first_rgb(&hist.get(49).unwrap().unwrap()), (24, 12, 200));
        assert!(hist.get(50).unwrap().is_none());
        assert_eq!(hist.cache.len(), MEMORY_CACHE_CAP);

        // 新会话只打开磁盘索引，首次翻阅前没有解码缓存。
        let mut reopened = ShotHistory::open(&dir, DEFAULT_MAX_SHOTS).unwrap();
        assert!(reopened.cache.is_empty());
        assert_eq!(first_rgb(&reopened.get(49).unwrap().unwrap()), (24, 12, 200));

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn clear_removes_disk_files_index_and_invalidates_pending_saves() {
        let _guard = TEST_GEN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (root, dir) = temp_history_root("clear");
        let image = solid_pixmap(10, 20, 30);
        let pending = SessionHistory::new(10).save_request().unwrap();
        let bytes = encode_fast_png(&image).unwrap();
        write_shot(&dir, &shot_name(), 10, &bytes).unwrap();
        assert_eq!(entries(&dir).unwrap().len(), 1);
        assert!(root.join("index.json").is_file());
        assert!(SessionHistory::new(0).save_request().is_none());

        invalidate_sessions();
        clear_with_dir(&dir).unwrap();
        pending.record(&dir, &shot_name(), &image).unwrap();
        assert!(entries(&dir).unwrap().is_empty());
        assert!(!root.join("index.json").exists(), "清空历史应一并移除 index.json");

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn index_persists_meta_prunes_deleted_and_discovers_orphan_pngs() {
        let (root, dir) = temp_history_root("reconcile");
        let pm1 = solid_pixmap(100, 120, 140);
        let pm2 = Pixmap::new(32, 18).unwrap();

        let f1 = "shot-0001763000100000-0000000001.png";
        let f2 = "shot-0001763000200000-0000000002.png";
        let orphan = "shot-0001763000150000-0000000000.png";

        write_shot_with_meta(
            &dir,
            10,
            &encode_fast_png(&pm1).unwrap(),
            HistoryEntry {
                filename: f1.into(),
                unix_ms: 1_763_000_100_000,
                width: 12,
                height: 8,
                process: "Code".into(),
                title: "main.rs - Loupe".into(),
                ocr_text: "fn main()".into(),
                ocr_indexed: true,
            },
        )
        .unwrap();
        write_shot_with_meta(
            &dir,
            10,
            &encode_fast_png(&pm2).unwrap(),
            HistoryEntry {
                filename: f2.into(),
                unix_ms: 1_763_000_200_000,
                width: 32,
                height: 18,
                process: "chrome".into(),
                title: "设计文档".into(),
                ocr_text: String::new(),
                ocr_indexed: false,
            },
        )
        .unwrap();

        // 手动写入一个无索引记录的旧版孤儿 PNG，并手动删掉 f1 模拟外部清理
        fs::write(dir.join(orphan), encode_fast_png(&pm2).unwrap()).unwrap();
        fs::remove_file(dir.join(f1)).unwrap();

        let list = reconcile_entries(&dir).unwrap();
        assert_eq!(list.len(), 2, "已删除的 f1 应被剔除，孤儿 PNG 应被自动发现");
        assert_eq!(list[0].filename, f2);
        assert_eq!(list[0].process, "chrome");
        assert_eq!(list[0].title, "设计文档");
        assert_eq!(list[1].filename, orphan);
        assert_eq!(list[1].unix_ms, 1_763_000_150_000, "应从孤儿文件名解析 unix_ms");
        assert_eq!((list[1].width, list[1].height), (32, 18), "应从 PNG IHDR 读取宽高");

        // 加载像素图应成功，非法穿越路径应拒绝
        let loaded = load_shot_pixmap_in(&dir, f2).unwrap();
        assert_eq!((loaded.width(), loaded.height()), (32, 18));
        assert!(load_shot_pixmap_in(&dir, "../index.json").is_err());

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn search_entries_supports_multi_token_cjk_english_meta_date_and_dimensions() {
        let entries = vec![
            HistoryEntry {
                filename: "shot-0001763000100000-0000000001.png".into(),
                unix_ms: 1_763_000_100_000, // UTC 2025-11-13 02:15:00
                width: 1920,
                height: 1080,
                process: "Code".into(),
                title: "Loupe v0.18 Plan".into(),
                ocr_text: "截图历史支持 OCR 全文搜索与快捷贴图".into(),
                ocr_indexed: true,
            },
            HistoryEntry {
                filename: "shot-0001763000300000-0000000002.png".into(),
                unix_ms: 1_763_000_300_000,
                width: 800,
                height: 600,
                process: "WeChat".into(),
                title: "研发群".into(),
                ocr_text: "Release checklist: Rustfmt + Cargo Test".into(),
                ocr_indexed: true,
            },
            HistoryEntry {
                filename: "shot-0001763000200000-0000000003.png".into(),
                unix_ms: 1_763_000_200_000,
                width: 1280,
                height: 720,
                process: "chrome".into(),
                title: "GitHub Issues".into(),
                ocr_text: "Mixed DPI WM_DPICHANGED fix".into(),
                ocr_indexed: true,
            },
        ];

        // 空查询按最新优先返回全部索引
        assert_eq!(search_entries_with_offset(&entries, "   ", 0), vec![1, 2, 0]);
        // 中文 + 英文大小写无关多词 AND
        assert_eq!(search_entries_with_offset(&entries, "ocr 贴图 code", 0), vec![0]);
        // 英文大小写无关 + 进程 + 标题
        assert_eq!(search_entries_with_offset(&entries, "wechat 研发群 cargo", 0), vec![1]);
        // 尺寸匹配（支持 x 与 ×）
        assert_eq!(search_entries_with_offset(&entries, "1280x720 dpi", 0), vec![2]);
        assert_eq!(search_entries_with_offset(&entries, "1920×1080", 0), vec![0]);
        // 日期时间匹配（UTC+8 下 1_763_000_100_000 = 2025-11-13 10:15:00）
        assert_eq!(
            search_entries_with_offset(&entries, "2025-11-13 10:15", 8 * 3600),
            vec![0]
        );
        // 任意一个 token 不命中则过滤掉
        assert!(search_entries_with_offset(&entries, "wechat loupe", 0).is_empty());
    }

    #[test]
    fn update_entry_ocr_if_exists_delete_and_restore_work_cleanly() {
        let (root, dir) = temp_history_root("crud");
        let f1 = "shot-0001763000100000-0000000001.png";
        let f2 = "shot-0001763000200000-0000000002.png";
        let bytes = encode_fast_png(&solid_pixmap(40, 80, 120)).unwrap();

        write_shot_with_meta(
            &dir,
            10,
            &bytes,
            HistoryEntry {
                filename: f1.into(),
                unix_ms: 1_763_000_100_000,
                width: 12,
                height: 8,
                process: "notepad".into(),
                title: "notes.txt".into(),
                ocr_text: String::new(),
                ocr_indexed: false,
            },
        )
        .unwrap();
        write_shot_with_meta(
            &dir,
            10,
            &bytes,
            HistoryEntry {
                filename: f2.into(),
                unix_ms: 1_763_000_200_000,
                width: 12,
                height: 8,
                process: "chrome".into(),
                title: "Docs".into(),
                ocr_text: String::new(),
                ocr_indexed: false,
            },
        )
        .unwrap();

        assert!(update_entry_ocr_if_exists_in(&dir, f2, "首轮识别文本内容").unwrap());
        assert!(
            !update_entry_ocr_if_exists_in(&dir, "shot-0001763999999999-0000000099.png", "不存在条目").unwrap(),
            "不存在的文件名应安全忽略"
        );
        let list = reconcile_entries(&dir).unwrap();
        assert_eq!(list[0].filename, f2);
        assert_eq!(list[0].ocr_text, "首轮识别文本内容");
        assert!(list[0].ocr_indexed);

        // update_entry_ocr 定点更新指定条目
        update_entry_ocr_in(&dir, f1, "  更新后的 OCR 索引  ").unwrap();
        let list = reconcile_entries(&dir).unwrap();
        assert_eq!(list[1].ocr_text, "更新后的 OCR 索引");
        assert!(list[1].ocr_indexed);

        // 删除前读字节，删除后支持无损恢复
        let saved_f2 = list[0].clone();
        let saved_bytes = read_shot_bytes_in(&dir, f2).unwrap();
        delete_entry_in(&dir, f2).unwrap();
        assert!(!dir.join(f2).exists());
        assert!(delete_entry_in(&dir, f2).is_err(), "重复删除不存在条目应报错");

        restore_entry_in(&dir, saved_f2.clone(), &saved_bytes).unwrap();
        assert!(dir.join(f2).exists());
        let restored = reconcile_entries(&dir).unwrap();
        assert_eq!(restored.len(), 2);
        assert_eq!(restored[0].filename, f2);
        assert_eq!(restored[0].ocr_text, "首轮识别文本内容");

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn ocr_attribution_handles_out_of_order_async_replies() {
        let _guard = TEST_GEN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (root, dir) = temp_history_root("attr-ooo");
        let pm = solid_pixmap(30, 60, 90);

        let mut sess_a = SessionHistory::new(10);
        sess_a.stage_meta("Code".into(), "Window A".into());
        let fname_a = sess_a.save_request().unwrap().record_sync(&dir, &pm).unwrap().unwrap();

        let mut sess_b = SessionHistory::new(10);
        sess_b.stage_meta("chrome".into(), "Window B".into());
        let fname_b = sess_b.save_request().unwrap().record_sync(&dir, &pm).unwrap().unwrap();

        bind_async_ocr_target(101, Some(fname_a.clone()));
        bind_async_ocr_target(102, Some(fname_b.clone()));

        // B 的异步结果先到，A 的异步结果后到：各自只写回自身条目
        assert!(apply_async_ocr_result_in(&dir, 102, "B-only-text").unwrap());
        assert!(apply_async_ocr_result_in(&dir, 101, "A-only-text").unwrap());

        let list = reconcile_entries(&dir).unwrap();
        let entry_a = list.iter().find(|e| e.filename == fname_a).unwrap();
        let entry_b = list.iter().find(|e| e.filename == fname_b).unwrap();
        assert_eq!(entry_a.title, "Window A");
        assert_eq!(entry_a.ocr_text, "A-only-text");
        assert_eq!(entry_b.title, "Window B");
        assert_eq!(entry_b.ocr_text, "B-only-text");

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn ocr_attribution_cancelled_session_and_unbound_cloud_never_overwrite_a() {
        let _guard = TEST_GEN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (root, dir) = temp_history_root("attr-cancel");
        let pm = solid_pixmap(50, 90, 130);

        let mut sess_a = SessionHistory::new(10);
        sess_a.stage_meta("notepad".into(), "Window A".into());
        let fname_a = sess_a.save_request().unwrap().record_sync(&dir, &pm).unwrap().unwrap();

        // 覆盖层 B 识别了文字但取消关闭（不落盘）
        {
            let mut sess_b = SessionHistory::new(10);
            sess_b.set_staged_ocr("B-only-text");
            sess_b.clear_staged_ocr();
        }
        // 未关联历史截图的云端 OCR 任务（如直接云端识字或贴图识字）回包
        bind_async_ocr_target(202, None);
        assert!(!apply_async_ocr_result_in(&dir, 202, "B-cloud-only").unwrap());
        assert!(!apply_async_ocr_result_in(&dir, 999, "Unbound-cloud-only").unwrap());

        let list = reconcile_entries(&dir).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].filename, fname_a);
        assert_eq!(list[0].title, "Window A");
        assert_eq!(list[0].ocr_text, "", "取消的 B 绝不能覆写 A 的 OCR");
        assert!(!list[0].is_ocr_indexed());

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn ocr_attribution_disabled_and_reenabled_history_discards_stale_session() {
        let _guard = TEST_GEN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (root, dir) = temp_history_root("attr-toggle");
        let pm = solid_pixmap(70, 110, 150);

        let mut sess_a = SessionHistory::new(10);
        sess_a.stage_meta("Code".into(), "Shot A".into());
        sess_a.set_staged_ocr("A-local-ocr");
        let fname_a = sess_a.save_request().unwrap().record_sync(&dir, &pm).unwrap().unwrap();

        // 在途会话 B 暂存了文本，此时用户关闭历史
        let mut sess_b = SessionHistory::new(10);
        sess_b.set_staged_ocr("stale-B-ocr");
        let req_b = sess_b.save_request().unwrap();
        bind_async_ocr_target(301, Some(fname_a.clone()));
        invalidate_sessions();

        // 关闭状态下新会话不可保存，旧会话 B 与在途异步 OCR 均被丢弃
        let mut disabled = SessionHistory::new(0);
        disabled.set_staged_ocr("disabled-ocr");
        assert!(disabled.save_request().is_none());
        assert!(req_b.record_sync(&dir, &pm).unwrap().is_none());
        assert!(!apply_async_ocr_result_in(&dir, 301, "stale-cloud-ocr").unwrap());

        // 重新开启历史后保存新截图 C
        let mut sess_c = SessionHistory::new(10);
        sess_c.stage_meta("WeChat".into(), "Shot C".into());
        sess_c.set_staged_ocr("C-local-ocr");
        let fname_c = sess_c.save_request().unwrap().record_sync(&dir, &pm).unwrap().unwrap();

        let list = reconcile_entries(&dir).unwrap();
        assert_eq!(list.len(), 2);
        let entry_a = list.iter().find(|e| e.filename == fname_a).unwrap();
        let entry_c = list.iter().find(|e| e.filename == fname_c).unwrap();
        assert_eq!(entry_a.ocr_text, "A-local-ocr", "A 必须保留自己的原文");
        assert_eq!(entry_c.ocr_text, "C-local-ocr");

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn ocr_attribution_clear_mid_ocr_discards_stale_write() {
        let _guard = TEST_GEN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (root, dir) = temp_history_root("attr-clear-mid");
        let pm = solid_pixmap(80, 120, 160);

        let mut sess_a = SessionHistory::new(10);
        sess_a.stage_meta("chrome".into(), "Shot A".into());
        let fname_a = sess_a.save_request().unwrap().record_sync(&dir, &pm).unwrap().unwrap();
        bind_async_ocr_target(401, Some(fname_a.clone()));

        // OCR 进行到一半时清空历史，随后产生新截图 C
        invalidate_sessions();
        clear_with_dir(&dir).unwrap();

        let mut sess_c = SessionHistory::new(10);
        sess_c.stage_meta("Code".into(), "Shot C".into());
        let fname_c = sess_c.save_request().unwrap().record_sync(&dir, &pm).unwrap().unwrap();

        // A 的过期回包到达：必须静默丢弃，不能复活 A，也不能污染 C
        assert!(!apply_async_ocr_result_in(&dir, 401, "stale-A-ocr").unwrap());
        assert!(!update_entry_ocr_if_exists_in(&dir, &fname_a, "stale-A-direct").unwrap());

        let list = reconcile_entries(&dir).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].filename, fname_c);
        assert_eq!(list[0].ocr_text, "");

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn corrupt_index_json_is_backed_up_before_rebuilding_from_pngs() {
        let (root, dir) = temp_history_root("corrupt-backup");
        fs::create_dir_all(&dir).unwrap();
        let f1 = "shot-0001763000100000-0000000001.png";
        let bytes = encode_fast_png(&solid_pixmap(12, 34, 56)).unwrap();
        fs::write(dir.join(f1), &bytes).unwrap();

        // 缺少 index.json（ErrorKind::NotFound）时不应生成任何 .corrupt 备份
        let list = reconcile_entries(&dir).unwrap();
        assert_eq!(list.len(), 1);
        let corrupt_before: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with("index.json.corrupt."))
            .collect();
        assert!(corrupt_before.is_empty(), "缺失 index.json 不应产生损坏备份");

        // 写入截断损坏的 JSON，触发备份与重建
        let broken = b"[{\"filename\": \"shot-broken";
        fs::write(root.join("index.json"), broken).unwrap();
        let rebuilt = reconcile_entries(&dir).unwrap();
        assert_eq!(rebuilt.len(), 1);
        assert_eq!(rebuilt[0].filename, f1);
        assert_eq!((rebuilt[0].width, rebuilt[0].height), (12, 8));

        let backups: Vec<PathBuf> = fs::read_dir(&root)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("index.json.corrupt."))
            })
            .collect();
        assert_eq!(
            backups.len(),
            1,
            "损坏的 index.json 必须被备份为 index.json.corrupt.<unix_ms>"
        );
        assert_eq!(fs::read(&backups[0]).unwrap(), broken);

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn ocr_indexed_handles_textless_entries_legacy_compat_and_batch_update() {
        let (root, dir) = temp_history_root("ocr-batch");
        let bytes = encode_fast_png(&solid_pixmap(20, 40, 60)).unwrap();
        let f1 = "shot-0001763000100000-0000000001.png";
        let f2 = "shot-0001763000200000-0000000002.png";
        let f3 = "shot-0001763000300000-0000000003.png";
        let missing = "shot-0001763000999999-0000000099.png";

        for f in [f1, f2, f3] {
            write_shot(&dir, f, 10, &bytes).unwrap();
        }

        // 模拟旧版无 ocr_indexed 字段的 JSON：有文本者向后兼容视为已索引，空文本视为未索引
        let legacy_json = format!(
            r#"[
                {{"filename":"{f1}","unix_ms":1763000100000,"width":12,"height":8,"process":"Code","title":"Legacy","ocr_text":"已有旧正文"}},
                {{"filename":"{f2}","unix_ms":1763000200000,"width":12,"height":8,"process":"Figma","title":"Blank","ocr_text":""}},
                {{"filename":"{f3}","unix_ms":1763000300000,"width":12,"height":8,"process":"WeChat","title":"Chat","ocr_text":""}}
            ]"#
        );
        fs::write(root.join("index.json"), legacy_json).unwrap();

        let before = reconcile_entries(&dir).unwrap();
        assert!(before.iter().find(|e| e.filename == f1).unwrap().is_ocr_indexed());
        assert!(!before.iter().find(|e| e.filename == f2).unwrap().is_ocr_indexed());
        assert!(!before.iter().find(|e| e.filename == f3).unwrap().is_ocr_indexed());

        // 批量写入：f2 为无字截图，f3 识别出正文，missing 已被删除应自动忽略
        update_entries_ocr_batch_in(
            &dir,
            &[
                (f2.to_string(), "   ".to_string()),
                (f3.to_string(), "  批量索引成功  ".to_string()),
                (missing.to_string(), "should-skip".to_string()),
            ],
        )
        .unwrap();

        let after = reconcile_entries(&dir).unwrap();
        let e2 = after.iter().find(|e| e.filename == f2).unwrap();
        let e3 = after.iter().find(|e| e.filename == f3).unwrap();
        assert_eq!(e2.ocr_text, "");
        assert!(e2.ocr_indexed, "无字图片识别完成后也必须标记 ocr_indexed = true");
        assert!(e2.is_ocr_indexed());
        assert_eq!(e3.ocr_text, "批量索引成功");
        assert!(e3.ocr_indexed);

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn display_time_formats_relative_same_day_and_older_dates() {
        let base = 1_763_000_100_000u64; // UTC 2025-11-13 02:15:00 -> UTC+8 10:15:00
        let tz = 8 * 3600;
        assert_eq!(format_display_time_with_offset(base, base + 20_000, tz), "刚刚");
        assert_eq!(format_display_time_with_offset(base, base + 5 * 60_000, tz), "5 分钟前");
        assert_eq!(format_display_time_with_offset(base, base + 3 * 3_600_000, tz), "10:15");
        assert_eq!(
            format_display_time_with_offset(base, base + 48 * 3_600_000, tz),
            "11-13 10:15"
        );
    }
}
