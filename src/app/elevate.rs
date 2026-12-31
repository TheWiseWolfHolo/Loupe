// SPDX-License-Identifier: GPL-3.0-only
//! 可选管理员提权重启（仅按需从托盘触发，默认保持 `asInvoker` 零开机 UAC 弹窗）。

use std::mem::size_of;

use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, GetLastError, HANDLE};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{PCWSTR, w};

/// 提权新实例的启动参数：提示单实例锁短暂等待旧进程退出后再接管。
pub const RESTART_FLAG: &str = "--elevated-restart";

/// 用户在 UAC 对话框点取消时返回的友好文案。
pub const CANCELLED_MSG: &str = "已取消管理员重启";

/// 查询当前进程令牌是否已具备管理员提权状态。
pub fn is_elevated() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut ret_len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut TOKEN_ELEVATION as *mut core::ffi::c_void),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elevation.TokenIsElevated != 0
    }
}

/// 获取当前可执行文件的 NUL 结尾 UTF-16 完整路径（自动扩容以兼容长路径）。
fn current_exe_wide() -> Result<Vec<u16>, String> {
    let mut cap = 260usize;
    loop {
        let mut buf = vec![0u16; cap];
        let len = unsafe { GetModuleFileNameW(None, &mut buf) } as usize;
        if len == 0 {
            return Err("无法解析当前程序路径".to_string());
        }
        if len < cap {
            buf.truncate(len + 1);
            buf[len] = 0;
            return Ok(buf);
        }
        if cap >= 32_768 {
            return Err("当前程序路径过长".to_string());
        }
        cap *= 2;
    }
}

/// 从 `windows::core::Error` 的 HRESULT 与 `GetLastError` 提取 Win32 错误码。
fn extract_win32_code(hresult: u32, last_err: u32) -> u32 {
    if (hresult & 0xFFFF_0000) == 0x8007_0000 {
        hresult & 0xFFFF
    } else if last_err != 0 {
        last_err
    } else {
        hresult
    }
}

/// 将 `ShellExecuteExW` 失败错误码映射为用户可读提示（取消 UAC 单独给出温和提示）。
fn map_shell_execute_error(err_code: u32) -> String {
    if err_code == ERROR_CANCELLED.0 {
        CANCELLED_MSG.to_string()
    } else {
        format!("以管理员身份重启失败（错误码 {err_code}）")
    }
}

/// 通过 `ShellExecuteExW("runas")` 启动一个新的管理员权限 Loupe 实例。
/// - 若用户在 UAC 弹窗点取消，返回 `Err("已取消管理员重启")`，调用方保持当前实例继续运行；
/// - 若拉起成功，关闭子进程句柄并返回 `Ok(())`，调用方随即关闭 `--ocr-worker` 并退出当前实例。
pub fn restart_as_admin() -> Result<(), String> {
    let exe = current_exe_wide()?;
    let params: Vec<u16> = RESTART_FLAG.encode_utf16().chain([0]).collect();
    let mut sei = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(exe.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    if let Err(err) = unsafe { ShellExecuteExW(&mut sei) } {
        let last_err = unsafe { GetLastError().0 };
        let code = extract_win32_code(err.code().0 as u32, last_err);
        return Err(map_shell_execute_error(code));
    }
    if !sei.hProcess.0.is_null() {
        unsafe {
            let _ = CloseHandle(sei.hProcess);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_elevated_and_exe_path_probe_safely() {
        let first = is_elevated();
        let second = is_elevated();
        assert_eq!(first, second, "连续探测提权状态应保持一致");

        let wide = current_exe_wide().expect("应能解析当前进程可执行路径");
        assert_eq!(wide.last().copied(), Some(0), "路径必须以 NUL 结尾");
        let path = String::from_utf16_lossy(&wide[..wide.len() - 1]);
        assert!(
            path.to_ascii_lowercase().ends_with(".exe"),
            "当前测试可执行路径应以 .exe 结尾：{path}"
        );
    }

    #[test]
    fn shell_execute_error_mapping_handles_uac_cancel_and_other_codes() {
        let hresult_cancelled = 0x8007_0000 | ERROR_CANCELLED.0;
        assert_eq!(extract_win32_code(hresult_cancelled, 0), ERROR_CANCELLED.0);
        assert_eq!(extract_win32_code(0, ERROR_CANCELLED.0), ERROR_CANCELLED.0);
        assert_eq!(map_shell_execute_error(ERROR_CANCELLED.0), CANCELLED_MSG);

        let other = map_shell_execute_error(5);
        assert!(other.contains("5") && other != CANCELLED_MSG, "意外错误文案：{other}");
    }
}
