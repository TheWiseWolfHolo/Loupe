// SPDX-License-Identifier: GPL-3.0-only

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, GetLastError, STILL_ACTIVE};
use windows::Win32::Media::MediaFoundation::{
    IMFByteStream, MF_ACCESSMODE_READWRITE, MF_FILEFLAGS_NONE, MF_OPENMODE_FAIL_IF_EXIST, MFCreateFile,
};
use windows::Win32::Storage::FileSystem::MoveFileW;
use windows::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::core::HSTRING;

use crate::settings::ExistingFile;

pub(super) struct StagedOutput {
    pub(super) path: PathBuf,
    pub(super) cleanup: bool,
}

impl StagedOutput {
    pub(super) fn open(target: &Path) -> Result<(Self, HSTRING, IMFByteStream), String> {
        if let Some(dir) = target.parent() {
            cleanup_stale_in(dir);
        }
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = target.with_file_name(format!(".loupe-record-{}-{sequence}.mp4", std::process::id()));
        let url = HSTRING::from(path.as_os_str());
        let stream = unsafe {
            MFCreateFile(
                MF_ACCESSMODE_READWRITE,
                MF_OPENMODE_FAIL_IF_EXIST,
                MF_FILEFLAGS_NONE,
                &url,
            )
        }
        .map_err(|e| format!("创建 MP4 临时文件失败：{e}"))?;
        Ok((Self { path, cleanup: true }, url, stream))
    }

    pub(super) fn preserve(&mut self, reason: String) -> String {
        self.cleanup = false;
        format!(
            "{reason} 已保留临时文件 {}，未完成封装的内容可能无法播放。",
            self.path.display()
        )
    }

    pub(super) fn replace(&mut self, target: &Path) -> Result<(), String> {
        self.cleanup = false;
        std::fs::rename(&self.path, target)
            .map_err(|e| format!("保存 MP4 失败。{e} 已完成的录屏保存在 {}", self.path.display()))?;
        Ok(())
    }

    pub(super) fn save_new(&mut self, target: &Path) -> Result<PathBuf, String> {
        // 已封装的文件可恢复。即使保存路径刚被占用，也保留已存在的文件。
        self.cleanup = false;
        let recoverable = |error: &dyn std::fmt::Display| {
            format!("保存 MP4 失败（{error}）。已完成的录屏保存在 {}", self.path.display())
        };
        let target =
            crate::output::quick::unique_path(target, ExistingFile::Rename).map_err(|error| recoverable(&error))?;
        let src = HSTRING::from(self.path.as_os_str());
        let dst = HSTRING::from(target.as_os_str());
        unsafe { MoveFileW(&src, &dst) }.map_err(|error| recoverable(&error))?;
        Ok(target)
    }
}

impl Drop for StagedOutput {
    fn drop(&mut self) {
        if self.cleanup {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn parse_staged_pid(file_name: &str) -> Option<u32> {
    let rest = file_name.strip_prefix(".loupe-record-")?.strip_suffix(".mp4")?;
    let (pid_str, seq_str) = rest.split_once('-')?;
    if seq_str.is_empty() || !seq_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    pid_str.parse::<u32>().ok()
}

fn is_process_dead(pid: u32) -> bool {
    unsafe {
        match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Ok(handle) => {
                let mut code = 0u32;
                let alive = GetExitCodeProcess(handle, &mut code).is_ok() && code == STILL_ACTIVE.0 as u32;
                let _ = CloseHandle(handle);
                !alive
            }
            // ERROR_INVALID_PARAMETER 表示该 PID 当前不存在；权限不足等其它错误按存活保守处理。
            Err(_) => GetLastError() == ERROR_INVALID_PARAMETER,
        }
    }
}

/// 仅清理已退出旧进程遗留的 **0 字节空壳** `.loupe-record-<pid>-<seq>.mp4`：
/// 任何非空文件都可能是失败后明确告知用户保留的可恢复录屏，绝不自动删除。
fn cleanup_stale_in(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let my_pid = std::process::id();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let Some(pid) = parse_staged_pid(name_str) else {
            continue;
        };
        if pid == my_pid || !is_process_dead(pid) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_file() && meta.len() == 0 {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}
