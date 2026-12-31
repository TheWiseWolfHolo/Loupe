// SPDX-License-Identifier: GPL-3.0-only
//! 贴图会话落盘持久化与重启恢复（`%APPDATA%\loupe\pins\`）：
//! - `save_session()`：使用单调代次号写入新一代 PNG 与 `session.json.tmp`，原子替换 `session.json`
//!   后再清理旧代次文件，确保写盘中断或磁盘满时上一份完整会话不受损；
//! - `restore_session()`：启动时按清单恢复（放宽单边上限至 65535 且总像素 <= 64M，支持超长截图贴图），
//!   并对超大贴图按目标显示器边界限幅缩放，防止铺满整屏或溢出。

use std::collections::HashSet;
use std::fs::File;
use std::io::BufReader;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK};

use serde::{Deserialize, Serialize};
use tiny_skia::{IntSize, Pixmap};
use windows::Win32::Foundation::{HINSTANCE, HWND, POINT};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint};
use windows::Win32::Storage::FileSystem::{MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};
use windows::core::PCWSTR;

use super::border::BORDER_PAD;
use super::zoom::{MAX_SIDE, SCALE_MAX, SCALE_MIN};
use super::{MAX_PINS, dib, pins, register_hwnd, scale, window};

const MANIFEST_VERSION: u32 = 1;
const MANIFEST_NAME: &str = "session.json";
const MANIFEST_TMP_NAME: &str = "session.json.tmp";
const MAX_RESTORE_DIM: u32 = 65_535;
const MAX_RESTORE_PIXELS: u64 = 64_000_000;

// 只有成功建窗后，用户的关闭动作才有删除语义。读取失败的条目跟随下一代清单。
thread_local! {
    static UNOPENED: std::cell::RefCell<Option<Vec<SavedPinEntry>>> =
        const { std::cell::RefCell::new(None) };
}

/// 贴图会话清单。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PinSessionManifest {
    pub version: u32,
    pub pins: Vec<SavedPinEntry>,
}

/// 单张贴图的持久化元数据。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SavedPinEntry {
    pub file: String,
    pub x: i32,
    pub y: i32,
    pub scale: f32,
    pub alpha: u8,
    pub topmost: bool,
    pub locked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
    #[serde(default = "super::group::default_group_name")]
    pub group: String,
}

/// 待写入磁盘的静态贴图快照。
pub(super) struct PinSnapshot {
    objects: Vec<crate::editor::Object>,
    pub(super) pixmap: Pixmap,
    pub(super) x: i32,
    pub(super) y: i32,
    pub(super) scale: f32,
    pub(super) alpha: u8,
    pub(super) topmost: bool,
    pub(super) locked: bool,
    pub(super) file_path: Option<String>,
    pub(super) group: String,
}

/// 默认会话目录：`%APPDATA%\loupe\pins`。
pub fn session_dir() -> PathBuf {
    crate::settings::Config::config_dir().join("pins")
}

/// 校验会话恢复图片尺寸（允许 `1000x10000` 等超长截图贴图，总像素封顶 64M 防 OOM）。
pub(super) fn is_valid_restore_dimensions(w: u32, h: u32) -> bool {
    w > 0
        && h > 0
        && w <= MAX_RESTORE_DIM
        && h <= MAX_RESTORE_DIM
        && (w as u64).saturating_mul(h as u64) <= MAX_RESTORE_PIXELS
}

fn next_generation_token() -> u64 {
    static LAST_GEN: AtomicU64 = AtomicU64::new(0);
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let mut prev = LAST_GEN.load(Ordering::Relaxed);
    loop {
        let next = now_ms.max(prev.saturating_add(1));
        match LAST_GEN.compare_exchange_weak(prev, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return next,
            Err(actual) => prev = actual,
        }
    }
}

fn atomic_replace_file(src: &Path, dst: &Path) -> Result<(), String> {
    let src_w: Vec<u16> = src.as_os_str().encode_wide().chain([0]).collect();
    let dst_w: Vec<u16> = dst.as_os_str().encode_wide().chain([0]).collect();
    unsafe {
        MoveFileExW(
            PCWSTR(src_w.as_ptr()),
            PCWSTR(dst_w.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    }
    .map_err(|e| format!("原子替换贴图会话清单失败：{e}"))
}

/// 将所有当前存活的静态贴图保存到 `%APPDATA%\loupe\pins\`（PNG + `session.json`）。
/// 采用分代写入与原子替换：新代次全部落盘并替换清单后才清理旧代次 PNG；若无打开贴图则移除清单并清理。
#[allow(dead_code)]
pub fn save_session() {
    let hwnds = pins().clone();
    let mut snapshots = Vec::new();
    for h in hwnds {
        let hwnd = HWND(h as *mut _);
        unsafe {
            let Some(win) = dib::pin_from(hwnd) else {
                continue;
            };
            // 仅持久化静态贴图（跳过动图）
            if win.is_animated() || win.private {
                continue;
            }
            win.finalize_preview();
            let layers = win.can_store_layers();
            let Some(pm) = scale::unpremultiply_pixmap(if layers { &win.clean_raw } else { &win.raw }) else {
                crate::app::message_box(None, "贴图未能保存，已保留上一次会话。", MB_OK | MB_ICONERROR);
                return;
            };
            let (cx, cy, _, _) = win.content_screen_rect();
            let effective_scale = win.persisted_scale();
            snapshots.push(PinSnapshot {
                objects: if layers { win.annotations.clone() } else { Vec::new() },
                pixmap: pm,
                x: cx,
                y: cy,
                scale: effective_scale,
                alpha: win.alpha,
                topmost: win.is_topmost(),
                locked: win.locked,
                file_path: win.file_path.as_ref().map(|p| p.to_string_lossy().into_owned()),
                group: win.group.clone(),
            });
        }
    }
    let dir = session_dir();
    let result = UNOPENED.with(|pending| {
        if let Some(entries) = pending.borrow().as_ref() {
            write_generation(&dir, &snapshots, entries, crate::output::save_png)
        } else if dir.join(MANIFEST_NAME).try_exists().map_err(|e| e.to_string())? {
            if snapshots.is_empty() {
                return Ok(());
            }
            let recovery = dir.join(format!("recovery-{}", next_generation_token()));
            save_snapshots_to_dir(&recovery, &snapshots)?;
            Err(format!("原清单未能载入，已保留。新会话另存于 {}", recovery.display()))
        } else {
            save_snapshots_to_dir(&dir, &snapshots)
        }
    });
    if let Err(e) = result {
        crate::app::message_box(None, &format!("贴图会话需要处理。{e}"), MB_OK | MB_ICONERROR);
    }
}

/// 将给定快照列表写入指定目录（独立于 Win32 句柄，便于单测）。
pub(super) fn save_snapshots_to_dir(dir: &Path, snapshots: &[PinSnapshot]) -> Result<(), String> {
    save_snapshots_to_dir_with(dir, snapshots, crate::output::save_png)
}

/// 可注入 PNG 写入器的分代原子保存核心（用于写失败故障注入测试）。
fn save_snapshots_to_dir_with<F>(dir: &Path, snapshots: &[PinSnapshot], write_png: F) -> Result<(), String>
where
    F: FnMut(&Pixmap, &Path) -> Result<(), String>,
{
    write_generation(dir, snapshots, &[], write_png)
}

fn write_generation<F>(
    dir: &Path,
    snapshots: &[PinSnapshot],
    pending: &[SavedPinEntry],
    mut write_png: F,
) -> Result<(), String>
where
    F: FnMut(&Pixmap, &Path) -> Result<(), String>,
{
    if snapshots.is_empty() && pending.is_empty() {
        let manifest_path = dir.join(MANIFEST_NAME);
        match std::fs::remove_file(&manifest_path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("删除贴图会话清单失败：{e}")),
        }
        prune_stale_session_files(dir, &HashSet::new());
        return Ok(());
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("创建贴图会话目录失败：{e}"))?;

    let generation = next_generation_token();
    let mut entries = Vec::with_capacity(snapshots.len());
    let mut written_paths: Vec<PathBuf> = Vec::with_capacity(snapshots.len());

    for (idx, snap) in snapshots.iter().take(MAX_PINS).enumerate() {
        let file = format!("pin-{generation}-{idx:03}.png");
        let path = dir.join(&file);
        let write = if snap.objects.is_empty() {
            write_png(&snap.pixmap, &path)
        } else {
            super::edit::save_document(&path, &snap.pixmap, &snap.objects)
        };
        if let Err(e) = write {
            // 新代次写盘失败：仅清理本次已写出的半成品文件，保持上一份会话清单与 PNG 完整不动
            let _ = std::fs::remove_file(&path);
            for p in &written_paths {
                let _ = std::fs::remove_file(p);
            }
            return Err(e);
        }
        written_paths.push(path);
        entries.push(SavedPinEntry {
            file,
            x: snap.x,
            y: snap.y,
            scale: snap.scale.clamp(SCALE_MIN, SCALE_MAX),
            alpha: snap.alpha,
            topmost: snap.topmost,
            locked: snap.locked,
            file_path: snap.file_path.clone(),
            group: super::group::normalize_group_name(&snap.group),
        });
    }

    entries.extend_from_slice(pending);
    let manifest = PinSessionManifest {
        version: MANIFEST_VERSION,
        pins: entries,
    };
    let json = serde_json::to_string_pretty(&manifest).map_err(|e| {
        for p in &written_paths {
            let _ = std::fs::remove_file(p);
        }
        format!("序列化贴图会话失败：{e}")
    })?;

    let tmp_path = dir.join(MANIFEST_TMP_NAME);
    let manifest_path = dir.join(MANIFEST_NAME);
    if let Err(e) = std::fs::write(&tmp_path, json) {
        let _ = std::fs::remove_file(&tmp_path);
        for p in &written_paths {
            let _ = std::fs::remove_file(p);
        }
        return Err(format!("写入贴图会话临时清单失败：{e}"));
    }
    if let Err(e) = atomic_replace_file(&tmp_path, &manifest_path) {
        let _ = std::fs::remove_file(&tmp_path);
        for p in &written_paths {
            let _ = std::fs::remove_file(p);
        }
        return Err(e);
    }

    // 仅在清单原子替换成功后，删除上一代遗留的 pin-*.png 与临时清单文件
    let keep: HashSet<&str> = manifest.pins.iter().map(|e| e.file.as_str()).collect();
    prune_stale_session_files(dir, &keep);
    Ok(())
}

/// 从指定目录读取并校验会话清单。
pub(super) fn load_manifest_from_dir(dir: &Path) -> Option<PinSessionManifest> {
    let text = std::fs::read_to_string(dir.join(MANIFEST_NAME)).ok()?;
    let manifest: PinSessionManifest = serde_json::from_str(&text).ok()?;
    if manifest.version != MANIFEST_VERSION || manifest.pins.is_empty() {
        return None;
    }
    Some(manifest)
}

/// 清理目录中不在 `keep_pngs` 集合内的陈旧 `pin-*.png` 与临时清单文件。
fn prune_stale_session_files(dir: &Path, keep_pngs: &HashSet<&str>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let is_stale_pin = name.starts_with("pin-") && name.ends_with(".png") && !keep_pngs.contains(name);
        if is_stale_pin || name == MANIFEST_TMP_NAME {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// 解码会话持久化 PNG（按 `is_valid_restore_dimensions` 放行超长贴图并在分配前校验像素预算）。
#[cfg(test)]
pub(super) fn decode_session_png(path: &Path) -> Result<Pixmap, String> {
    decode_document(path).map(|p| p.0)
}

pub(super) fn decode_document(path: &Path) -> Result<(Pixmap, Vec<crate::editor::Object>), String> {
    let file = File::open(path).map_err(|e| format!("打开贴图会话 PNG 失败：{e}"))?;
    decode_png(BufReader::new(file), true)
}

pub(super) fn decode_png(
    reader: impl std::io::BufRead + std::io::Seek,
    session: bool,
) -> Result<(Pixmap, Vec<crate::editor::Object>), String> {
    let mut dec = png::Decoder::new(reader);
    dec.set_transformations(png::Transformations::normalize_to_color8() | png::Transformations::EXPAND);
    let mut reader = dec.read_info().map_err(|e| format!("读取贴图会话 PNG 信息失败：{e}"))?;
    let (w, h) = reader.info().size();
    if !session {
        crate::app::shell_menu::validate_image_dimensions(w, h)?;
    } else if !is_valid_restore_dimensions(w, h) {
        return Err(format!("贴图会话 PNG 尺寸超出安全恢复限制：{w}x{h}"));
    }
    let needed = (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| "贴图会话 PNG 尺寸溢出".to_string())?;
    let buf_len = reader.output_buffer_size().unwrap_or(needed);
    let mut raw = vec![0u8; buf_len];
    let info = reader
        .next_frame(&mut raw)
        .map_err(|e| format!("解码贴图会话 PNG 帧失败：{e}"))?;
    if (info.width, info.height) != (w, h) {
        return Err("PNG 帧与画布尺寸不符".into());
    }
    let objects = if session
        && let Some(chunk) = reader
            .info()
            .utf8_text
            .iter()
            .find(|c| c.keyword == super::edit::LAYER_KEY)
    {
        super::edit::read_layers(&chunk.get_text().map_err(|_| "标注内容损坏")?)?
    } else {
        Vec::new()
    };
    let bytes = &raw[..info.buffer_size()];
    let mut rgba = if info.color_type == png::ColorType::Rgba {
        Vec::new()
    } else {
        vec![0u8; needed]
    };
    match info.color_type {
        png::ColorType::Rgba => {
            if bytes.len() < needed {
                return Err("贴图会话 PNG RGBA 像素数据不足".into());
            }
            raw.truncate(needed);
            rgba = raw;
        }
        png::ColorType::Rgb => {
            for (dst, src) in rgba.as_chunks_mut::<4>().0.iter_mut().zip(bytes.as_chunks::<3>().0) {
                dst[0] = src[0];
                dst[1] = src[1];
                dst[2] = src[2];
                dst[3] = 255;
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for (dst, src) in rgba.as_chunks_mut::<4>().0.iter_mut().zip(bytes.as_chunks::<2>().0) {
                dst[0] = src[0];
                dst[1] = src[0];
                dst[2] = src[0];
                dst[3] = src[1];
            }
        }
        png::ColorType::Grayscale => {
            for (dst, &v) in rgba.as_chunks_mut::<4>().0.iter_mut().zip(bytes.iter()) {
                dst[0] = v;
                dst[1] = v;
                dst[2] = v;
                dst[3] = 255;
            }
        }
        other => return Err(format!("不支持的贴图会话 PNG 色彩类型：{other:?}")),
    }
    let size = IntSize::from_wh(w, h).ok_or_else(|| "贴图会话 PNG 尺寸非法".to_string())?;
    Pixmap::from_vec(rgba, size)
        .map(|pm| (pm, objects))
        .ok_or_else(|| "构建贴图会话画布失败".into())
}

/// 按显示器工作区边界限幅恢复后的缩放倍率与窗口左上角，避免超大贴图盖满整屏或跑到断开的副屏外。
/// 返回 `(win_x, win_y, clamped_scale)`。
pub(super) fn clamp_restored_geometry(
    raw_w: u32,
    raw_h: u32,
    pad: u32,
    saved_x: i32,
    saved_y: i32,
    saved_scale: f32,
    monitor: (i32, i32, i32, i32),
) -> (i32, i32, f32) {
    let (mx, my, mw, mh) = monitor;
    let orig_w = (raw_w + pad * 2).max(1) as f32;
    let orig_h = (raw_h + pad * 2).max(1) as f32;

    // 限制单张恢复贴图不超过所在显示器工作区宽高的 90%，且不越过 MAX_SIDE；
    // 超高长图（原始高度超过工作区 88% 且明显为竖长图）按宽度约束缩放倍率，把高度交给垂直滚动视口裁切，避免压成不可读的细条。
    let max_w = ((mw as f32 * 0.90).floor().max(64.0)).min(MAX_SIDE as f32);
    let max_h = ((mh as f32 * 0.90).floor().max(64.0)).min(MAX_SIDE as f32);
    let tall_limit = (mh as f32 * super::scroll::WORK_AREA_MAX_HEIGHT_RATIO)
        .floor()
        .max(64.0);
    let is_tall = orig_h > tall_limit && orig_h > orig_w * 1.5;
    let fit_scale = if is_tall {
        (max_w / orig_w).min(SCALE_MAX)
    } else {
        (max_w / orig_w).min(max_h / orig_h).min(SCALE_MAX)
    };

    let desired = if saved_scale.is_finite() {
        saved_scale.clamp(SCALE_MIN, SCALE_MAX)
    } else {
        1.0
    };
    let final_scale = desired.min(fit_scale).max(SCALE_MIN);

    let win_w = ((orig_w * final_scale).round() as i32).clamp(1, MAX_SIDE as i32);
    let win_h = if is_tall {
        ((orig_h * final_scale).round() as i32).clamp(1, max_h as i32)
    } else {
        ((orig_h * final_scale).round() as i32).clamp(1, MAX_SIDE as i32)
    };
    let off = (pad as f32 * final_scale).round() as i32;
    let raw_win_x = saved_x - off;
    let raw_win_y = saved_y - off;

    let min_x = mx + 4;
    let max_x = (mx + mw - win_w - 4).max(min_x);
    let min_y = my + 4;
    let max_y = (my + mh - win_h - 4).max(min_y);
    (
        raw_win_x.clamp(min_x, max_x),
        raw_win_y.clamp(min_y, max_y),
        final_scale,
    )
}

/// 查询点 `(x, y)` 最近显示器的工作区矩形 `(x, y, w, h)`；失败时回退虚拟屏。
fn monitor_work_area_for(x: i32, y: i32) -> (i32, i32, i32, i32) {
    unsafe {
        let mon = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        if !mon.0.is_null() {
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(mon, &mut info).as_bool() {
                let r = info.rcWork;
                let w = (r.right - r.left).max(1);
                let h = (r.bottom - r.top).max(1);
                return (r.left, r.top, w, h);
            }
        }
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
            GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
        )
    }
}

/// 启动时从 `%APPDATA%\loupe\pins\` 恢复已保存贴图（返回成功恢复的数量）。
#[allow(dead_code)]
pub fn restore_session(hinstance: HINSTANCE, show_border: bool) -> usize {
    let dir = session_dir();
    let Some(manifest) = load_manifest_from_dir(&dir) else {
        return 0;
    };
    let mut restored = 0usize;

    let mut pending = Vec::new();
    for entry in manifest.pins {
        if pins().len() >= MAX_PINS {
            pending.push(entry);
            continue;
        }
        // 防路径穿越：只允许纯文件名
        if entry.file.contains(['\\', '/', ':']) || entry.file.is_empty() {
            continue;
        }
        let img_path = dir.join(&entry.file);
        let Ok((pm, objects)) = decode_document(&img_path) else {
            pending.push(entry);
            continue;
        };
        let eff_border = super::border::default_border_for_pixmap(&pm, show_border);
        let pad = if eff_border { BORDER_PAD } else { 0 };
        let mon = monitor_work_area_for(entry.x, entry.y);
        let (wx, wy, clamped_scale) =
            clamp_restored_geometry(pm.width(), pm.height(), pad, entry.x, entry.y, entry.scale, mon);

        let spawn_res = if let Some(ref raw_path) = entry.file_path
            && !raw_path.is_empty()
        {
            window::spawn_file_card(pm, PathBuf::from(raw_path), hinstance, wx, wy, eff_border)
        } else if !objects.is_empty() {
            window::spawn_with_objects(pm, objects, hinstance, wx, wy, eff_border, false).inspect(|&hwnd| {
                if let Some(win) = unsafe { dib::pin_from(hwnd) } {
                    win.start_quiet_ocr();
                }
            })
        } else {
            window::spawn(pm, hinstance, wx, wy, eff_border)
        };
        let Ok(hwnd) = spawn_res else {
            pending.push(entry);
            continue;
        };
        register_hwnd(hwnd);
        unsafe {
            if let Some(win) = dib::pin_from(hwnd) {
                win.group = super::group::normalize_group_name(&entry.group);
                win.apply_restored_state(wx, wy, clamped_scale, entry.alpha, entry.topmost, entry.locked);
            }
        }
        restored += 1;
    }
    UNOPENED.with(|slot| *slot.borrow_mut() = Some(pending));
    restored
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_pm(w: u32, h: u32, rgba: [u8; 4]) -> Pixmap {
        let mut pm = Pixmap::new(w, h).unwrap();
        pm.fill(tiny_skia::Color::from_rgba8(rgba[0], rgba[1], rgba[2], rgba[3]));
        pm
    }

    fn unique_test_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "loupe-persist-{tag}-{}-{}",
            std::process::id(),
            next_generation_token()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn session_save_load_and_empty_clears_manifest() {
        let dir = unique_test_dir("roundtrip");
        // 放入一个陈旧贴图文件验证清理逻辑
        std::fs::write(dir.join("pin-099.png"), b"stale").unwrap();

        let snaps = vec![
            PinSnapshot {
                objects: Vec::new(),
                pixmap: sample_pm(12, 8, [217, 119, 87, 255]),
                x: 120,
                y: 80,
                scale: 1.25,
                alpha: 220,
                topmost: true,
                locked: true,
                file_path: Some(r"C:\docs\spec.pdf".into()),
                group: "设计稿".into(),
            },
            PinSnapshot {
                objects: Vec::new(),
                pixmap: sample_pm(6, 10, [40, 120, 200, 255]),
                x: 400,
                y: 260,
                scale: 0.75,
                alpha: 180,
                topmost: false,
                locked: false,
                file_path: None,
                group: super::super::group::DEFAULT_GROUP.into(),
            },
        ];
        save_snapshots_to_dir(&dir, &snaps).expect("应成功保存会话");
        assert!(!dir.join("pin-099.png").exists(), "旧文件应在新清单原子替换后清除");
        assert!(!dir.join(MANIFEST_TMP_NAME).exists(), "临时清单文件应已原子替换移走");

        let loaded = load_manifest_from_dir(&dir).expect("应读回会话清单");
        assert_eq!(loaded.version, MANIFEST_VERSION);
        assert_eq!(loaded.pins.len(), 2);
        assert!(loaded.pins[0].file.starts_with("pin-") && loaded.pins[0].file.ends_with("-000.png"));
        assert!(loaded.pins[1].file.starts_with("pin-") && loaded.pins[1].file.ends_with("-001.png"));
        assert!(dir.join(&loaded.pins[0].file).is_file());
        assert!(dir.join(&loaded.pins[1].file).is_file());
        assert_eq!(loaded.pins[0].x, 120);
        assert_eq!(loaded.pins[0].alpha, 220);
        assert!(loaded.pins[0].locked);
        assert_eq!(loaded.pins[0].file_path.as_deref(), Some(r"C:\docs\spec.pdf"));
        assert_eq!(loaded.pins[0].group, "设计稿");
        assert!(!loaded.pins[1].topmost);
        assert_eq!(loaded.pins[1].file_path, None);
        assert_eq!(loaded.pins[1].group, super::super::group::DEFAULT_GROUP);

        let pm0 = decode_session_png(&dir.join(&loaded.pins[0].file)).unwrap();
        assert_eq!((pm0.width(), pm0.height()), (12, 8));
        assert_eq!(&pm0.data()[0..4], &[217, 119, 87, 255]);

        let gen1_file0 = loaded.pins[0].file.clone();
        // 0 张贴图时应删除清单并清理所有代次贴图 PNG
        save_snapshots_to_dir(&dir, &[]).expect("空会话清理应成功");
        assert!(!dir.join(MANIFEST_NAME).exists());
        assert!(!dir.join(&gen1_file0).exists());
        assert!(load_manifest_from_dir(&dir).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fault_injection_png_write_failure_preserves_previous_session_intact() {
        let dir = unique_test_dir("fault-inject");
        let gen1_snaps = vec![
            PinSnapshot {
                objects: Vec::new(),
                pixmap: sample_pm(10, 10, [11, 22, 33, 255]),
                x: 100,
                y: 120,
                scale: 1.0,
                alpha: 255,
                topmost: true,
                locked: false,
                file_path: None,
                group: super::super::group::DEFAULT_GROUP.into(),
            },
            PinSnapshot {
                objects: Vec::new(),
                pixmap: sample_pm(8, 8, [44, 55, 66, 255]),
                x: 320,
                y: 240,
                scale: 1.5,
                alpha: 200,
                topmost: false,
                locked: true,
                file_path: None,
                group: super::super::group::DEFAULT_GROUP.into(),
            },
        ];
        save_snapshots_to_dir(&dir, &gen1_snaps).expect("初代会话保存应成功");
        let gen1_manifest = load_manifest_from_dir(&dir).expect("应读回初代清单");

        // 注入故障：保存第 2 代 3 张贴图时第 3 张写盘失败（模拟磁盘满）
        let gen2_snaps = vec![
            PinSnapshot {
                objects: Vec::new(),
                pixmap: sample_pm(12, 12, [200, 10, 10, 255]),
                x: 10,
                y: 20,
                scale: 1.0,
                alpha: 255,
                topmost: true,
                locked: false,
                file_path: None,
                group: super::super::group::DEFAULT_GROUP.into(),
            },
            PinSnapshot {
                objects: Vec::new(),
                pixmap: sample_pm(12, 12, [10, 200, 10, 255]),
                x: 30,
                y: 40,
                scale: 1.0,
                alpha: 255,
                topmost: true,
                locked: false,
                file_path: None,
                group: super::super::group::DEFAULT_GROUP.into(),
            },
            PinSnapshot {
                objects: Vec::new(),
                pixmap: sample_pm(12, 12, [10, 10, 200, 255]),
                x: 50,
                y: 60,
                scale: 1.0,
                alpha: 255,
                topmost: true,
                locked: false,
                file_path: None,
                group: super::super::group::DEFAULT_GROUP.into(),
            },
        ];
        let mut calls = 0usize;
        let err = save_snapshots_to_dir_with(&dir, &gen2_snaps, |pm, path| {
            calls += 1;
            if calls == 3 {
                return Err("simulated disk full on 3rd pin".into());
            }
            crate::output::save_png(pm, path)
        })
        .expect_err("第 3 张写盘失败应返回 Err");
        assert!(err.contains("disk full"));

        // 验证初代清单与 PNG 100% 完好，且第 2 代半成品 PNG 已回滚清理
        let after = load_manifest_from_dir(&dir).expect("失败后上一份会话清单必须保持完好");
        assert_eq!(after, gen1_manifest);
        for (entry, expected_rgba) in after.pins.iter().zip([[11u8, 22, 33, 255], [44, 55, 66, 255]]) {
            let pm = decode_session_png(&dir.join(&entry.file)).expect("上一代 PNG 必须仍可完整解码");
            assert_eq!(&pm.data()[0..4], &expected_rgba);
        }
        let remaining_pngs: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter_map(|e| {
                let n = e.file_name().to_str()?.to_string();
                (n.starts_with("pin-") && n.ends_with(".png")).then_some(n)
            })
            .collect();
        assert_eq!(
            remaining_pngs.len(),
            2,
            "失败代次的半成品 PNG 应已清理干净：{remaining_pngs:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tall_longshot_pin_over_8192px_survives_save_and_restore_decode() {
        assert!(is_valid_restore_dimensions(1000, 10_000), "1000x10000 长图必须允许恢复");
        assert!(
            is_valid_restore_dimensions(500, 20_000),
            "500x20000 超长图在 64M 像素预算内应允许"
        );
        assert!(!is_valid_restore_dimensions(0, 100));
        assert!(!is_valid_restore_dimensions(65_536, 10), "超过单边 65535 上限应拒绝");
        assert!(
            !is_valid_restore_dimensions(10_000, 10_000),
            "100M 像素超出 64M 上限应拒绝防 OOM"
        );

        let dir = unique_test_dir("tall-pin");
        // 用真实 1000x10000 超长截图验证完整落盘保存 + 清单读取 + 恢复解码往返（超过原 8192 单边限制）
        let tall = sample_pm(1000, 10_000, [217, 119, 87, 255]);
        let snaps = vec![PinSnapshot {
            objects: Vec::new(),
            pixmap: tall,
            x: 160,
            y: 40,
            scale: 1.0,
            alpha: 255,
            topmost: true,
            locked: false,
            file_path: None,
            group: super::super::group::DEFAULT_GROUP.into(),
        }];
        save_snapshots_to_dir(&dir, &snaps).expect("超长贴图保存应成功");

        let manifest = load_manifest_from_dir(&dir).expect("应读回超长贴图清单");
        assert_eq!(manifest.pins.len(), 1);
        let restored = decode_session_png(&dir.join(&manifest.pins[0].file)).expect("超长贴图必须能解码恢复");
        assert_eq!((restored.width(), restored.height()), (1000, 10_000));
        assert_eq!(&restored.data()[0..4], &[217, 119, 87, 255]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clamp_restored_geometry_shrinks_oversized_and_pulls_offscreen_in() {
        let monitor = (0, 0, 1920, 1080);
        // 超大贴图（3840x2160 @ 1.5x）必须被限幅到不超过 90% 显示器尺寸
        let (x, y, s) = clamp_restored_geometry(3840, 2160, BORDER_PAD, -500, 3000, 1.5, monitor);
        let max_w = 1920.0 * 0.90;
        let max_h = 1080.0 * 0.90;
        assert!((3840 + BORDER_PAD * 2) as f32 * s <= max_w + 1.0);
        assert!((2160 + BORDER_PAD * 2) as f32 * s <= max_h + 1.0);
        assert!(x >= 4 && y >= 4, "越界坐标应钳入显示器内：({x}, {y})");

        // 正常小贴图保持原始位置与缩放
        let (nx, ny, ns) = clamp_restored_geometry(300, 200, BORDER_PAD, 500, 300, 1.0, monitor);
        assert_eq!((nx, ny), (500 - BORDER_PAD as i32, 300 - BORDER_PAD as i32));
        assert!((ns - 1.0).abs() < 1e-4);

        // NaN 缩放值安全回退为 1.0
        let (_, _, safe_s) = clamp_restored_geometry(200, 200, 0, 100, 100, f32::NAN, monitor);
        assert!((safe_s - 1.0).abs() < 1e-4);
    }

    #[test]
    fn legacy_manifest_without_file_path_or_group_deserializes_with_defaults() {
        let json = r#"{
            "version": 1,
            "pins": [
                {
                    "file": "pin-1-000.png",
                    "x": 50,
                    "y": 60,
                    "scale": 1.0,
                    "alpha": 255,
                    "topmost": true,
                    "locked": false
                }
            ]
        }"#;
        let manifest: PinSessionManifest = serde_json::from_str(json).expect("旧版清单应兼容反序列化");
        assert_eq!(manifest.pins.len(), 1);
        assert_eq!(manifest.pins[0].file_path, None);
        assert_eq!(manifest.pins[0].group, super::super::group::DEFAULT_GROUP);
    }
}
