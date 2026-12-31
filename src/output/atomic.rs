// SPDX-License-Identifier: GPL-3.0-only
//! 在同一目录写完后再发布。自动编号的地址即使被另一个任务抢先创建也不覆盖。
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use windows::Win32::Storage::FileSystem::MoveFileW;
use windows::core::HSTRING;

pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    publish(path, bytes, true).map(|_| ())
}

pub(crate) fn publish(path: &Path, bytes: &[u8], replace: bool) -> Result<PathBuf, String> {
    publish_with_rename_retry(path, bytes, replace, None)
}

/// 原子发布文件；当 `rename_retry_base` 为 `Some(base)` 且 `replace == false` 时，
/// 若并发快速保存抢先占用了同名目标（`ERROR_ALREADY_EXISTS`），直接复用已写完的临时文件顺延编号重试。
pub(crate) fn publish_with_rename_retry(
    path: &Path,
    bytes: &[u8],
    replace: bool,
    rename_retry_base: Option<&Path>,
) -> Result<PathBuf, String> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let pending = path.with_file_name(format!(".loupe-write-{}-{n}.tmp", std::process::id()));
    let mut file = File::create_new(&pending).map_err(|e| format!("无法创建临时文件 {pending:?}。{e}"))?;
    let written = file.write_all(bytes);
    drop(file);
    let result = written.map_err(|e| format!("写入 {path:?} 失败。{e}")).and_then(|()| {
        if replace {
            std::fs::rename(&pending, path).map_err(|e| format!("替换 {path:?} 失败。{e}"))?;
            return Ok(path.to_owned());
        }
        let mut target = path.to_owned();
        let src = HSTRING::from(pending.as_os_str());
        for attempt in 0..16 {
            let dst = HSTRING::from(target.as_os_str());
            match unsafe { MoveFileW(&src, &dst) } {
                Ok(()) => return Ok(target),
                Err(e) if attempt < 15 && rename_retry_base.is_some() && is_already_exists_win32(&e) => {
                    let base = rename_retry_base.unwrap();
                    target = super::quick::unique_path(base, crate::settings::ExistingFile::Rename)?;
                }
                Err(e) => return Err(format!("未能保存到 {target:?}，原文件已保留。{e}")),
            }
        }
        Err(format!("未能保存到 {target:?}，并发同名冲突次数过多"))
    });
    if result.is_err() {
        let _ = std::fs::remove_file(pending);
    }
    result
}

fn is_already_exists_win32(err: &windows::core::Error) -> bool {
    let code = (err.code().0 as u32) & 0xFFFF;
    code == windows::Win32::Foundation::ERROR_ALREADY_EXISTS.0
        || code == windows::Win32::Foundation::ERROR_FILE_EXISTS.0
}
