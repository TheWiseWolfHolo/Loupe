// SPDX-License-Identifier: GPL-3.0-only
//! 开机自启：当前用户注册表 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`。
//! 主程序以普通用户权限（`asInvoker`）运行，写 HKCU Run 无需提权且零外部子进程开销。

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ, RegCloseKey,
    RegCreateKeyExW, RegDeleteValueW, RegGetValueW, RegOpenKeyExW, RegSetValueExW,
};
use windows::core::{PCWSTR, w};

const RUN_SUBKEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");

/// 注册表 Run 值名（与品牌显示名一致：`Loupe`）。
fn value_name_wide() -> Vec<u16> {
    crate::brand::APP_NAME.encode_utf16().chain([0]).collect()
}

/// 开机自启是否启用：`HKCU\...\Run` 存在非空启动项。
pub fn autostart_enabled() -> bool {
    let name = value_name_wide();
    let mut size: u32 = 0;
    let err = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_SUBKEY,
            PCWSTR(name.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut size),
        )
    };
    err == ERROR_SUCCESS && size > 2
}

/// 设置开机自启：写入或删除 `HKCU\...\Run\Loupe`。
pub fn set_autostart(enabled: bool) -> bool {
    let name = value_name_wide();
    if enabled {
        let mut hkey = HKEY::default();
        let err = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                RUN_SUBKEY,
                None,
                None,
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut hkey,
                None,
            )
        };
        if err != ERROR_SUCCESS {
            return false;
        }
        let wide_val: Vec<u16> = quote_exe_path(&current_exe_path()).encode_utf16().chain([0]).collect();
        let bytes = unsafe { std::slice::from_raw_parts(wide_val.as_ptr() as *const u8, wide_val.len() * 2) };
        let set_err = unsafe { RegSetValueExW(hkey, PCWSTR(name.as_ptr()), None, REG_SZ, Some(bytes)) };
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        set_err == ERROR_SUCCESS
    } else {
        let mut hkey = HKEY::default();
        let err = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, RUN_SUBKEY, None, KEY_SET_VALUE, &mut hkey) };
        if err == ERROR_FILE_NOT_FOUND {
            return true;
        }
        if err != ERROR_SUCCESS {
            return false;
        }
        let del_err = unsafe { RegDeleteValueW(hkey, PCWSTR(name.as_ptr())) };
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        del_err == ERROR_SUCCESS || del_err == ERROR_FILE_NOT_FOUND
    }
}

/// 当前可执行文件路径。
fn current_exe_path() -> String {
    unsafe {
        let mut buf = [0u16; 1024];
        let len = GetModuleFileNameW(None, &mut buf) as usize;
        String::from_utf16_lossy(&buf[..len])
    }
}

/// 用双引号包裹路径，兼容 `C:\Program Files\Loupe\loupe.exe` 等含空格目录。
fn quote_exe_path(path: &str) -> String {
    let trimmed = path.trim_matches('"');
    format!("\"{trimmed}\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quote_exe_path_wraps_spaces_without_doubling() {
        assert_eq!(
            quote_exe_path(r"C:\Program Files\Loupe\loupe.exe"),
            r#""C:\Program Files\Loupe\loupe.exe""#
        );
        assert_eq!(
            quote_exe_path(r#""C:\Program Files\Loupe\loupe.exe""#),
            r#""C:\Program Files\Loupe\loupe.exe""#
        );
    }
}
