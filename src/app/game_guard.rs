// SPDX-License-Identifier: GPL-3.0-only
//! 可选全屏游戏热键屏蔽与前景进程忽略列表（默认关闭，待机 0 系统调用）。
//!
//! 仅在用户显式开启「全屏游戏时暂停热键」或配置了 `ignored_processes` 时才在热键触发瞬间查询，
//! 不起后台轮询线程，保持待机 CPU 为 0%。

use windows::Win32::Foundation::{CloseHandle, HWND};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::Shell::{QUNS_BUSY, QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
use windows::core::PWSTR;

/// 判断当前是否应当屏蔽全局热键。
///
/// 快路径：`pause_on_fullscreen == false` 且 `ignored` 为空时直接返回 `false`，不产生任何系统调用。
pub fn should_suppress_hotkey(pause_on_fullscreen: bool, ignored: &[String]) -> bool {
    if !pause_on_fullscreen && ignored.is_empty() {
        return false;
    }
    if pause_on_fullscreen && is_fullscreen_busy() {
        return true;
    }
    if !ignored.is_empty()
        && let Some(proc_name) = foreground_process_name()
        && matches_ignored_process(&proc_name, ignored)
    {
        return true;
    }
    false
}

/// 查询系统用户通知状态：全屏 Direct3D 游戏或全屏演示忙态返回 `true`。
fn is_fullscreen_busy() -> bool {
    match unsafe { SHQueryUserNotificationState() } {
        Ok(state) => state == QUNS_BUSY || state == QUNS_RUNNING_D3D_FULL_SCREEN,
        Err(_) => false,
    }
}

/// 读取当前前台窗口所属进程的可执行文件名（如 `cs2.exe`）。
fn foreground_process_name() -> Option<String> {
    let hwnd: HWND = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        return None;
    }
    let mut pid: u32 = 0;
    unsafe {
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    process_name(pid)
}

pub(crate) fn process_name(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = unsafe {
        QueryFullProcessImageNameW(handle, PROCESS_NAME_FORMAT(0), PWSTR(buf.as_mut_ptr()), &mut len).is_ok()
    };
    unsafe {
        let _ = CloseHandle(handle);
    }
    if !ok || len == 0 {
        return None;
    }
    let full = String::from_utf16_lossy(&buf[..len as usize]);
    let base = extract_basename(&full);
    if base.is_empty() {
        None
    } else {
        Some(base.to_ascii_lowercase())
    }
}

/// 从完整路径或文件名中提取末级文件名。
pub(crate) fn extract_basename(path: &str) -> &str {
    let trimmed = path.trim().trim_matches('"');
    trimmed.rsplit(['\\', '/']).next().unwrap_or(trimmed).trim()
}

/// 归一化进程名用于不区分大小写比对，兼容是否带有 `.exe` 后缀。
pub(crate) fn normalize_process_name(name: &str) -> String {
    let base = extract_basename(name).to_ascii_lowercase();
    base.strip_suffix(".exe").unwrap_or(&base).to_string()
}

/// 判断给定进程名是否命中忽略列表（忽略空项、路径前缀、大小写与 `.exe` 后缀差异）。
pub(crate) fn matches_ignored_process(process_name: &str, ignored: &[String]) -> bool {
    let needle = normalize_process_name(process_name);
    if needle.is_empty() {
        return false;
    }
    ignored.iter().any(|entry| {
        let norm = normalize_process_name(entry);
        !norm.is_empty() && norm == needle
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_path_returns_false_when_disabled_and_empty() {
        assert!(!should_suppress_hotkey(false, &[]));
    }

    #[test]
    fn config_default_fullscreen_pause_hotkeys_is_off() {
        let cfg = crate::settings::Config::default();
        assert!(
            !cfg.fullscreen_pause_hotkeys,
            "全屏游戏屏蔽热键必须默认关闭，不能擅自开启"
        );
        assert!(cfg.ignored_processes.is_empty(), "默认忽略进程列表应为空");
    }

    #[test]
    fn process_matching_is_case_insensitive_and_exe_agnostic() {
        let list = vec![
            "CS2.exe".to_string(),
            "valorant".to_string(),
            r"D:\Games\GenshinImpact.EXE".to_string(),
            "   ".to_string(),
        ];
        assert!(matches_ignored_process("cs2.exe", &list));
        assert!(matches_ignored_process("CS2", &list));
        assert!(matches_ignored_process(r"C:\Steam\bin\cs2.EXE", &list));
        assert!(matches_ignored_process("VALORANT.exe", &list));
        assert!(matches_ignored_process("genshinimpact.exe", &list));
        assert!(!matches_ignored_process("notepad.exe", &list));
        assert!(!matches_ignored_process("", &list));
        assert!(!matches_ignored_process("cs2.exe", &[]));
    }

    #[test]
    fn extract_basename_handles_windows_and_unix_separators() {
        assert_eq!(extract_basename(r"C:\Games\App\game.exe"), "game.exe");
        assert_eq!(extract_basename("/usr/bin/tool.exe"), "tool.exe");
        assert_eq!(extract_basename(r#" "cs2.exe" "#), "cs2.exe");
    }
}
