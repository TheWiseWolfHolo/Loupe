// SPDX-License-Identifier: GPL-3.0-only
//! 贴图 `Ctrl+拖动` 原生 OLE 文件拖出（拖拽贴图直达微信、浏览器、Slack、VS Code、资源管理器）：
//! - 将当前贴图内容导出至 `%TEMP%\loupe-drag\loupe-pin-<ts>-<seq>.png`；
//! - 通过 `ILCreateFromPathW` + `SHBindToParent` + `IShellFolder::GetUIObjectOf::<IDataObject>` 获取系统级 Shell `IDataObject`（同时携带 `CF_HDROP` 与原生拖拽缩略图）；
//! - 调用 `OleInitialize` + `SHDoDragDrop(..., DROPEFFECT_COPY)` 执行真实 OLE 拖放，失败时安全回退绝不崩溃。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tiny_skia::Pixmap;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::IDataObject;
use windows::Win32::System::Ole::{DROPEFFECT_COPY, IDropSource, OleInitialize, OleUninitialize};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{ILCreateFromPathW, ILFree, IShellFolder, SHBindToParent, SHDoDragDrop};
use windows::core::HSTRING;

/// 临时拖出目录子名（位于 `%TEMP%\loupe-drag`）。
const DRAG_DIR_NAME: &str = "loupe-drag";
/// 保留最近临时文件上限，避免清理太早导致目标软件异步读取失败，同时不无限膨胀。
const MAX_TEMP_FILES: usize = 20;
const STALE_AGE: Duration = Duration::from_secs(600);

static SEQ: AtomicU64 = AtomicU64::new(1);

/// `%TEMP%\loupe-drag` 目录路径。
pub(super) fn drag_temp_dir() -> PathBuf {
    std::env::temp_dir().join(DRAG_DIR_NAME)
}

/// 生成唯一的贴图拖出文件名（`loupe-pin-<unix_ms>-<seq>.png`）。
pub(super) fn next_temp_filename(unix_ms: u128, seq: u64) -> String {
    format!("{}-pin-{unix_ms}-{seq}.png", crate::brand::FILE_PREFIX)
}

/// 将贴图像素导出为临时 PNG（同时顺手清理过期旧文件），返回文件路径。
/// 供 `Ctrl+拖动` OLE 拖出与右键「复制为图片文件 (`CF_HDROP`)」共用。
pub(super) fn export_temp_png(pixmap: &Pixmap) -> Result<PathBuf, String> {
    export_temp_png_in(&drag_temp_dir(), pixmap)
}

pub(super) fn export_temp_png_in(dir: &Path, pixmap: &Pixmap) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("创建临时拖放目录失败：{e}"))?;
    prune_stale_files(dir, MAX_TEMP_FILES, STALE_AGE);
    let unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let path = dir.join(next_temp_filename(unix_ms, seq));
    crate::output::save_png(pixmap, &path)?;
    Ok(path)
}

/// 清理临时目录中超过保留期限或超出数量上限的最旧 PNG 文件。
pub(super) fn prune_stale_files(dir: &Path, max_keep: usize, max_age: Duration) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let now = SystemTime::now();
    let mut files: Vec<(PathBuf, SystemTime)> = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let is_png = p
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("png"));
        if !is_png {
            continue;
        }
        let mtime = entry.metadata().and_then(|m| m.modified()).unwrap_or(UNIX_EPOCH);
        if now.duration_since(mtime).unwrap_or_default() > max_age {
            let _ = std::fs::remove_file(&p);
        } else {
            files.push((p, mtime));
        }
    }
    if files.len() > max_keep {
        files.sort_by_key(|(_, t)| *t);
        let remove_count = files.len() - max_keep;
        for (p, _) in files.into_iter().take(remove_count) {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// RAII 守卫：配对 `OleInitialize` / `OleUninitialize`。
struct OleGuard {
    active: bool,
}

impl OleGuard {
    fn init() -> Result<Self, String> {
        let hr = unsafe { OleInitialize(None) };
        if hr.is_ok() {
            Ok(Self { active: true })
        } else {
            Err(format!("OleInitialize 失败：{hr:?}"))
        }
    }
}

impl Drop for OleGuard {
    fn drop(&mut self) {
        if self.active {
            unsafe { OleUninitialize() };
        }
    }
}

/// RAII 守卫：自动释放 `ILCreateFromPathW` 返回的 PIDL。
struct PidlGuard(*mut ITEMIDLIST);

impl Drop for PidlGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { ILFree(Some(self.0)) };
        }
    }
}

/// 导出贴图到临时 PNG 并启动同步 Win32 OLE 文件拖放循环（返回 `Ok(true)` 表示拖放被目标接收）。
pub(super) fn start_file_drag(hwnd: HWND, pixmap: &Pixmap) -> Result<bool, String> {
    let path = export_temp_png(pixmap)?;
    drag_existing_file(hwnd, &path)
}

/// 对已落盘文件发起系统级 OLE 文件拖放（携带 `CF_HDROP` 与 Shell 缩略图）。
pub(super) fn drag_existing_file(hwnd: HWND, path: &Path) -> Result<bool, String> {
    let _ole = OleGuard::init()?;
    let wide = HSTRING::from(path.as_os_str());
    unsafe {
        let pidl_full = ILCreateFromPathW(&wide);
        if pidl_full.is_null() {
            return Err("ILCreateFromPathW 返回空指针".into());
        }
        let _pidl_guard = PidlGuard(pidl_full);

        let mut pidl_child: *mut ITEMIDLIST = std::ptr::null_mut();
        let folder: IShellFolder = SHBindToParent(pidl_full as *const _, Some(&mut pidl_child))
            .map_err(|e| format!("SHBindToParent 失败：{e}"))?;
        if pidl_child.is_null() {
            return Err("SHBindToParent 返回空子项 PIDL".into());
        }
        let children = [pidl_child as *const ITEMIDLIST];
        let data_obj: IDataObject = folder
            .GetUIObjectOf(hwnd, &children, None)
            .map_err(|e| format!("GetUIObjectOf(IDataObject) 失败：{e}"))?;

        let effect = SHDoDragDrop(Some(hwnd), &data_obj, Option::<&IDropSource>::None, DROPEFFECT_COPY)
            .map_err(|e| format!("SHDoDragDrop 失败：{e}"))?;
        Ok(effect == DROPEFFECT_COPY)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temp_filename_is_unique_and_png() {
        let a = next_temp_filename(1_760_000_000_000, 1);
        let b = next_temp_filename(1_760_000_000_000, 2);
        assert_ne!(a, b);
        assert!(a.starts_with("loupe-pin-") && a.ends_with(".png"));
    }

    #[test]
    fn export_temp_png_writes_valid_png_and_prunes_excess() {
        let dir = std::env::temp_dir().join(format!("loupe-drag-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut pm = Pixmap::new(6, 6).unwrap();
        pm.fill(tiny_skia::Color::from_rgba8(217, 119, 87, 255));

        let p = export_temp_png_in(&dir, &pm).expect("应写出临时 PNG");
        assert!(p.is_file());
        let bytes = std::fs::read(&p).unwrap();
        assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));

        // 超过数量上限时清理最旧文件
        for i in 0..5 {
            std::fs::write(dir.join(format!("extra-{i}.png")), b"x").unwrap();
        }
        prune_stale_files(&dir, 3, Duration::from_secs(3600));
        let remaining = std::fs::read_dir(&dir).unwrap().count();
        assert!(remaining <= 3, "应裁切到不超过 3 个临时文件，实际 {remaining}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
