// SPDX-License-Identifier: GPL-3.0-only
use super::*;

impl PinWindow {
    pub(in crate::pin) fn is_file_card(&self) -> bool {
        self.file_path.is_some()
    }

    /// 双击或右键打开文件/文件夹贴图卡片关联的真实路径。
    pub(in crate::pin) fn open_file_card(&mut self) {
        let Some(path) = self.file_path.clone() else {
            return;
        };
        if !path.exists() {
            self.show_toast("文件或文件夹已不存在");
            return;
        }
        let target = HSTRING::from(path.as_os_str());
        unsafe {
            ShellExecuteW(None, w!("open"), &target, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
        }
    }

    /// 在资源管理器中选中并定位文件/文件夹卡片关联路径。
    pub(in crate::pin) fn locate_file_card_in_explorer(&mut self) {
        let Some(path) = self.file_path.clone() else {
            return;
        };
        if !path.exists() {
            self.show_toast("文件或文件夹已不存在");
            return;
        }
        let args = HSTRING::from(format!("/select,\"{}\"", path.display()));
        unsafe {
            ShellExecuteW(
                None,
                w!("open"),
                w!("explorer.exe"),
                &args,
                PCWSTR::null(),
                SW_SHOWNORMAL,
            );
        }
    }

    /// 若当前为文件/文件夹贴图卡片，复制其完整本地路径到剪贴板并返回 `true`。
    pub(in crate::pin) fn copy_file_card_path(&mut self) -> bool {
        let Some(path) = self.file_path.as_ref() else {
            return false;
        };
        let text = path.to_string_lossy().into_owned();
        match crate::output::copy_text_to_clipboard(&text) {
            Ok(()) => self.show_toast("已复制文件路径"),
            Err(e) => self.show_toast(format!("复制路径失败：{}", crate::pin::tools::truncate_chars(&e, 18))),
        }
        true
    }

    /// 将文件/文件夹卡片关联的真实本地路径以 `CF_HDROP` 写入剪贴板。
    pub(in crate::pin) fn copy_file_card_hdrop(&mut self) {
        let Some(path) = self.file_path.clone() else {
            return;
        };
        if !path.exists() {
            self.show_toast("文件或文件夹已不存在");
            return;
        }
        let is_dir = path.is_dir();
        match crate::output::copy_files_to_clipboard(&[path]) {
            Ok(()) => self.show_toast(if is_dir {
                "已复制文件夹"
            } else {
                "已复制文件"
            }),
            Err(e) => self.show_toast(format!("复制失败：{}", crate::pin::tools::truncate_chars(&e, 20))),
        }
    }
}
