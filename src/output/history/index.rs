// SPDX-License-Identifier: GPL-3.0-only
use super::*;

pub(super) fn is_safe_shot_filename(name: &str) -> bool {
    !name.is_empty()
        && !name.contains(['/', '\\', '\0', ':'])
        && name.starts_with("shot-")
        && name != "."
        && name != ".."
        && !name.contains("..")
        && Path::new(name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
}

pub(super) fn shot_name_with_ts() -> (String, u64) {
    let unix_ms = now_unix_ms();
    let seq = HISTORY_SEQ.fetch_add(1, Ordering::Relaxed);
    (format!("shot-{unix_ms:016}-{seq:010}.png"), unix_ms)
}

#[cfg(test)]
pub(super) fn shot_name() -> String {
    shot_name_with_ts().0
}

pub(super) fn parse_unix_ms_from_filename(name: &str) -> Option<u64> {
    let stem = name.strip_suffix(".png").or_else(|| name.strip_suffix(".PNG"))?;
    let rest = stem.strip_prefix("shot-")?;
    let ts_part = rest.split('-').next()?;
    ts_part.parse::<u64>().ok()
}

/// 只读 PNG IHDR 前 24 字节获取宽高，避免为孤儿 PNG 解码整图。
pub(super) fn read_png_dimensions(path: &Path) -> Option<(u32, u32)> {
    let mut f = fs::File::open(path).ok()?;
    let mut head = [0u8; 24];
    f.read_exact(&mut head).ok()?;
    if &head[0..8] != b"\x89PNG\r\n\x1a\n" || &head[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes(head[16..20].try_into().ok()?);
    let h = u32::from_be_bytes(head[20..24].try_into().ok()?);
    Some((w, h))
}

pub(super) fn file_mtime_unix_ms(path: &Path) -> u64 {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis().min(u64::MAX as u128) as u64)
        .unwrap_or(0)
}

pub(super) fn backup_corrupt_index(path: &Path) {
    let Some(parent) = path.parent() else {
        return;
    };
    let ts = now_unix_ms();
    let mut candidate = parent.join(format!("index.json.corrupt.{ts}"));
    let mut seq = 1u32;
    while candidate.exists() && seq < 1000 {
        candidate = parent.join(format!("index.json.corrupt.{ts}.{seq}"));
        seq += 1;
    }
    if fs::rename(path, &candidate).is_err() {
        let _ = fs::copy(path, &candidate);
    }
}

pub(super) fn load_raw_index(dir: &Path) -> io::Result<Vec<HistoryEntry>> {
    let path = index_path_for(dir);
    let mut last_err = None;
    let mut bytes = None;
    for attempt in 0..4 {
        match fs::read(&path) {
            Ok(b) => {
                bytes = Some(b);
                break;
            }
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => {
                last_err = Some(e);
                if attempt < 3 {
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
            }
        }
    }
    let Some(bytes) = bytes else {
        // 瞬时 I/O / 杀软锁文件错误绝不覆盖原索引，也绝不制造 .corrupt 垃圾文件，原样向上报错。
        return Err(last_err.unwrap_or_else(|| io::Error::other("读取历史索引失败")));
    };
    match serde_json::from_slice::<Vec<HistoryEntry>>(&bytes) {
        Ok(entries) => Ok(entries),
        Err(e) => {
            eprintln!("[loupe] 解析历史索引失败，已备份损坏文件：{e}");
            backup_corrupt_index(&path);
            Ok(Vec::new())
        }
    }
}

pub(super) fn replace_file_atomic(src: &Path, dst: &Path) -> io::Result<()> {
    let src_w: Vec<u16> = src.as_os_str().encode_wide().chain(Some(0)).collect();
    let dst_w: Vec<u16> = dst.as_os_str().encode_wide().chain(Some(0)).collect();
    unsafe {
        MoveFileExW(
            PCWSTR::from_raw(src_w.as_ptr()),
            PCWSTR::from_raw(dst_w.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    }
    .map_err(|e| io::Error::other(format!("原子替换历史索引失败：{e}")))
}

pub(super) fn save_index(dir: &Path, entries: &[HistoryEntry]) -> io::Result<()> {
    let idx_path = index_path_for(dir);
    if let Some(parent) = idx_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let bytes = serde_json::to_vec_pretty(entries).map_err(|e| io::Error::other(e.to_string()))?;
    let tmp_path = idx_path.with_extension("json.tmp");
    fs::write(&tmp_path, &bytes)?;
    if let Err(e) = replace_file_atomic(&tmp_path, &idx_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    Ok(())
}

pub(super) fn reconcile_entries(dir: &Path) -> io::Result<Vec<HistoryEntry>> {
    let raw = load_raw_index(dir)?;
    reconcile_with_raw(dir, raw)
}

pub(super) fn reconcile_with_raw(dir: &Path, raw: Vec<HistoryEntry>) -> io::Result<Vec<HistoryEntry>> {
    let disk_paths = entries(dir)?;
    let mut map: HashMap<String, HistoryEntry> = HashMap::with_capacity(raw.len());
    for item in raw {
        map.insert(item.filename.clone(), item);
    }

    let mut out = Vec::with_capacity(disk_paths.len());
    for path in disk_paths {
        let Some(fname) = path.file_name().and_then(|n| n.to_str()).map(str::to_string) else {
            continue;
        };
        let mut entry = map.remove(&fname).unwrap_or_else(|| HistoryEntry {
            filename: fname.clone(),
            ..Default::default()
        });
        if entry.unix_ms == 0 {
            entry.unix_ms = parse_unix_ms_from_filename(&fname).unwrap_or_else(|| file_mtime_unix_ms(&path));
        }
        if (entry.width == 0 || entry.height == 0)
            && let Some((w, h)) = read_png_dimensions(&path)
        {
            entry.width = w;
            entry.height = h;
        }
        if !entry.ocr_text.trim().is_empty() {
            entry.ocr_indexed = true;
        }
        out.push(entry);
    }

    out.sort_unstable_by(|a, b| b.unix_ms.cmp(&a.unix_ms).then_with(|| b.filename.cmp(&a.filename)));
    Ok(out)
}

pub(super) fn write_shot_with_meta(dir: &Path, max: usize, bytes: &[u8], entry: HistoryEntry) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    crate::output::atomic::publish(&dir.join(&entry.filename), bytes, false).map_err(io::Error::other)?;
    for path in entries(dir)?.into_iter().skip(max) {
        let _ = fs::remove_file(path);
    }
    let mut raw = load_raw_index(dir)?;
    raw.retain(|e| e.filename != entry.filename);
    raw.push(entry);
    let reconciled = reconcile_with_raw(dir, raw)?;
    save_index(dir, &reconciled)?;
    Ok(())
}

#[cfg(test)]
pub(super) fn write_shot(dir: &Path, name: &str, max: usize, bytes: &[u8]) -> io::Result<()> {
    let entry = HistoryEntry {
        filename: name.to_string(),
        unix_ms: parse_unix_ms_from_filename(name).unwrap_or_else(now_unix_ms),
        ..Default::default()
    };
    write_shot_with_meta(dir, max, bytes, entry)
}

pub(super) fn entries(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let files = match fs::read_dir(dir) {
        Ok(files) => files,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut paths = Vec::new();
    for entry in files {
        let entry = entry?;
        let path = entry.path();
        let is_shot = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .is_some_and(|stem| stem.starts_with("shot-"));
        if is_shot
            && path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
            && entry.file_type()?.is_file()
        {
            paths.push(path);
        }
    }
    paths.sort_unstable_by(|a, b| b.cmp(a));
    Ok(paths)
}
