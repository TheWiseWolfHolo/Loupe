// SPDX-License-Identifier: GPL-3.0-only
//! 本地配置导出/导入文件选择器（纯原生 `GetSaveFileNameW` / `GetOpenFileNameW`，零外部依赖）。
//! 固定使用 `OFN_NOCHANGEDIR`，避免打开对话框后污染当前进程工作目录。

use std::path::PathBuf;

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, GetSaveFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT,
    OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows::core::{PCWSTR, PWSTR};

/// 构造 `OPENFILENAMEW.lpstrFilter` 所需的双 NUL 结尾宽字符筛选串。
fn toml_filter_wide() -> Vec<u16> {
    "TOML 配置文件 (*.toml)\0*.toml\0所有文件 (*.*)\0*.*\0\0"
        .encode_utf16()
        .collect()
}

fn wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// 弹出「导出本地配置」保存对话框，默认文件名 `loupe-config.toml`。
pub fn pick_export_path(owner: HWND) -> Option<PathBuf> {
    let filter = toml_filter_wide();
    let title = wide_z("导出 Loupe 本地配置");
    let def_ext = wide_z("toml");
    let mut file_buf = [0u16; 1024];
    let default_name: Vec<u16> = "loupe-config.toml".encode_utf16().collect();
    file_buf[..default_name.len()].copy_from_slice(&default_name);

    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        nFilterIndex: 1,
        lpstrFile: PWSTR(file_buf.as_mut_ptr()),
        nMaxFile: file_buf.len() as u32,
        lpstrTitle: PCWSTR(title.as_ptr()),
        lpstrDefExt: PCWSTR(def_ext.as_ptr()),
        Flags: OFN_EXPLORER | OFN_PATHMUSTEXIST | OFN_OVERWRITEPROMPT | OFN_NOCHANGEDIR,
        ..Default::default()
    };

    if unsafe { GetSaveFileNameW(&mut ofn) }.as_bool() {
        path_from_wide_buf(&file_buf)
    } else {
        None
    }
}

/// 弹出「导入本地配置」打开对话框。
pub fn pick_import_path(owner: HWND) -> Option<PathBuf> {
    let filter = toml_filter_wide();
    let title = wide_z("导入 Loupe 本地配置");
    let def_ext = wide_z("toml");
    let mut file_buf = [0u16; 1024];

    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        nFilterIndex: 1,
        lpstrFile: PWSTR(file_buf.as_mut_ptr()),
        nMaxFile: file_buf.len() as u32,
        lpstrTitle: PCWSTR(title.as_ptr()),
        lpstrDefExt: PCWSTR(def_ext.as_ptr()),
        Flags: OFN_EXPLORER | OFN_PATHMUSTEXIST | OFN_FILEMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };

    if unsafe { GetOpenFileNameW(&mut ofn) }.as_bool() {
        path_from_wide_buf(&file_buf)
    } else {
        None
    }
}

fn path_from_wide_buf(buf: &[u16]) -> Option<PathBuf> {
    let len = buf.iter().position(|&u| u == 0).unwrap_or(buf.len());
    if len == 0 {
        return None;
    }
    Some(PathBuf::from(String::from_utf16_lossy(&buf[..len])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_ends_with_double_nul_and_path_decodes_cleanly() {
        let f = toml_filter_wide();
        assert!(f.ends_with(&[0, 0]), "OPENFILENAMEW 筛选器必须双 NUL 结尾");
        let mut buf = [0u16; 64];
        let sample: Vec<u16> = r"D:\backup\loupe.toml".encode_utf16().collect();
        buf[..sample.len()].copy_from_slice(&sample);
        assert_eq!(path_from_wide_buf(&buf), Some(PathBuf::from(r"D:\backup\loupe.toml")));
        assert_eq!(path_from_wide_buf(&[0u16; 8]), None);
    }
}
