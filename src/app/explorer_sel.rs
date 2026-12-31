// SPDX-License-Identifier: GPL-3.0-only
//! 零注入资源管理器选中项读取（纯官方 Windows Shell COM）：
//! - 仅校验前景窗口类名（`CabinetWClass` / `ExploreWClass`，兼容 Win11 多标签页资源管理器）；
//! - 经 `IShellWindows` -> `IWebBrowserApp` -> `IServiceProvider` -> `IShellBrowser` ->
//!   `QueryActiveShellView` -> `IFolderView` -> `Items::<IShellItemArray>(SVGIO_SELECTION)` 读取选中路径；
//! - 零 `explorer.exe` 内存注入、全链路 RAII 释放 COM 与 `CoTaskMemFree`、永不 panic。

use std::collections::HashSet;
use std::path::PathBuf;

use windows::Win32::Foundation::{HWND, RPC_E_CHANGED_MODE, S_FALSE, S_OK};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
    IServiceProvider,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Shell::{
    IFolderView, IShellBrowser, IShellItemArray, IShellWindows, IWebBrowserApp, SID_STopLevelBrowser,
    SIGDN_FILESYSPATH, SVGIO_SELECTION, ShellWindows,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GW_HWNDNEXT, GetClassNameW, GetForegroundWindow, GetTopWindow, GetWindow, IsIconic, IsWindowVisible,
};
use windows::core::{Interface, PCWSTR, PWSTR, w};

/// 单次从资源管理器直贴的批量路径上限。
pub const MAX_EXPLORER_SELECTION: usize = 5;

/// 校验窗口类名是否属于 Windows 资源管理器窗口（含 Win11 多标签页主窗）。
pub(crate) fn is_explorer_window_class(class: &str) -> bool {
    matches!(class, "CabinetWClass" | "ExploreWClass")
}

/// 纯判定：给定窗口类名、可见性与最小化状态，判断是否可作为托盘回退目标的资源管理器窗口。
pub(crate) fn is_visible_unminimized_explorer(class: &str, visible: bool, iconic: bool) -> bool {
    visible && !iconic && is_explorer_window_class(class)
}

/// 纯函数：从前景窗口与按 Z 序排列的顶层窗口迭代器中选择目标资源管理器窗口。
/// `allow_topmost_fallback == false`（全局热键）仅匹配前景窗口；
/// `allow_topmost_fallback == true`（托盘菜单）优先前景，否则回退到 Z 序最靠前且可见未最小化的资源管理器窗口。
pub(crate) fn select_explorer_target<T, S, I>(
    foreground: Option<(T, S)>,
    z_order_windows: I,
    allow_topmost_fallback: bool,
) -> Option<T>
where
    S: AsRef<str>,
    I: IntoIterator<Item = (T, S, bool, bool)>,
{
    if let Some((handle, class)) = foreground
        && is_explorer_window_class(class.as_ref())
    {
        return Some(handle);
    }
    if !allow_topmost_fallback {
        return None;
    }
    z_order_windows
        .into_iter()
        .find(|(_, class, visible, iconic)| is_visible_unminimized_explorer(class.as_ref(), *visible, *iconic))
        .map(|(handle, ..)| handle)
}

/// 过滤空路径、按 Windows 大小写不敏感规则保序去重，并截断至 `limit` 项。
pub(crate) fn filter_and_limit_paths<I>(paths: I, limit: usize) -> Vec<PathBuf>
where
    I: IntoIterator<Item = PathBuf>,
{
    if limit == 0 {
        return Vec::new();
    }
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(limit.min(8));
    for p in paths {
        if p.as_os_str().is_empty() {
            continue;
        }
        let key = p.to_string_lossy().to_ascii_lowercase();
        if seen.insert(key) {
            out.push(p);
            if out.len() >= limit {
                break;
            }
        }
    }
    out
}

/// RAII 守卫：在 STA 模式初始化 COM；遇到 `RPC_E_CHANGED_MODE` 时保持不失败且不误调 `CoUninitialize`。
#[derive(Debug)]
struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn init_sta() -> Result<Self, windows::core::HRESULT> {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr == S_OK || hr == S_FALSE {
            Ok(Self { should_uninit: true })
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self { should_uninit: false })
        } else {
            Err(hr)
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe { CoUninitialize() };
        }
    }
}

/// RAII 守卫：释放 `IShellItem::GetDisplayName` 分配的 COM 任务内存。
struct CoTaskPwstr(PWSTR);

impl Drop for CoTaskPwstr {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            unsafe {
                CoTaskMemFree(Some(self.0.0 as *const core::ffi::c_void));
            }
        }
    }
}

/// 查找 Win11 多标签页资源管理器当前激活的 `ShellTabWindowClass` 子窗口（Win10 无此子窗时返回 `None`）。
fn active_explorer_tab_hwnd(explorer_hwnd: HWND) -> Option<HWND> {
    let mut first: Option<HWND> = None;
    let mut prev: Option<HWND> = None;
    for _ in 0..64 {
        let Ok(child) =
            (unsafe { FindWindowExW(Some(explorer_hwnd), prev, w!("ShellTabWindowClass"), PCWSTR::null()) })
        else {
            break;
        };
        if child.0.is_null() {
            break;
        }
        if first.is_none() {
            first = Some(child);
        }
        if unsafe { IsWindowVisible(child).as_bool() } {
            return Some(child);
        }
        prev = Some(child);
    }
    first
}

/// 从指定 `IShellBrowser` 的当前活动视图中提取选中的文件系统路径（最多 `MAX_EXPLORER_SELECTION` 项）。
fn extract_selection_from_browser(browser: &IShellBrowser) -> Vec<PathBuf> {
    let Ok(view) = (unsafe { browser.QueryActiveShellView() }) else {
        return Vec::new();
    };
    let Ok(folder_view) = view.cast::<IFolderView>() else {
        return Vec::new();
    };
    let Ok(items) = (unsafe { folder_view.Items::<IShellItemArray>(SVGIO_SELECTION) }) else {
        return Vec::new();
    };
    let Ok(count) = (unsafe { items.GetCount() }) else {
        return Vec::new();
    };
    let mut raw = Vec::new();
    for idx in 0..count {
        if raw.len() >= MAX_EXPLORER_SELECTION * 2 {
            break;
        }
        let Ok(item) = (unsafe { items.GetItemAt(idx) }) else {
            continue;
        };
        let Ok(pwstr) = (unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }) else {
            continue;
        };
        let _guard = CoTaskPwstr(pwstr);
        if let Ok(path_str) = unsafe { pwstr.to_string() } {
            let pb = PathBuf::from(path_str);
            if pb.exists() {
                raw.push(pb);
            }
        }
    }
    filter_and_limit_paths(raw, MAX_EXPLORER_SELECTION)
}

fn window_class_name(hwnd: HWND) -> String {
    let mut class_buf = [0u16; 128];
    let len = unsafe { GetClassNameW(hwnd, &mut class_buf) } as usize;
    String::from_utf16_lossy(&class_buf[..len.min(class_buf.len())])
}

/// 解析目标资源管理器窗口句柄：前景命中直接返回；允许回退时惰性遍历顶层 Z 序。
fn find_target_explorer_hwnd(allow_topmost_fallback: bool) -> Option<HWND> {
    let fg = unsafe { GetForegroundWindow() };
    let foreground = (!fg.0.is_null()).then(|| (fg, window_class_name(fg)));
    let mut next_hwnd = if allow_topmost_fallback {
        unsafe { GetTopWindow(None) }.ok()
    } else {
        None
    };
    let mut remaining = 2048usize;
    let z_order = std::iter::from_fn(move || {
        if remaining == 0 {
            return None;
        }
        let cur = next_hwnd?;
        if cur.0.is_null() {
            next_hwnd = None;
            return None;
        }
        remaining -= 1;
        next_hwnd = match unsafe { GetWindow(cur, GW_HWNDNEXT) } {
            Ok(n) if !n.0.is_null() && n != cur => Some(n),
            _ => None,
        };
        let visible = unsafe { IsWindowVisible(cur).as_bool() };
        let iconic = unsafe { IsIconic(cur).as_bool() };
        let class = if visible && !iconic {
            window_class_name(cur)
        } else {
            String::new()
        };
        Some((cur, class, visible, iconic))
    });
    select_explorer_target(foreground, z_order, allow_topmost_fallback)
}

/// 通过官方 `IShellWindows` COM 接口读取指定资源管理器窗口当前活动标签页的选中路径（最多 5 项）。
fn selected_paths_for_explorer_hwnd(explorer_hwnd: HWND) -> Vec<PathBuf> {
    let active_tab = active_explorer_tab_hwnd(explorer_hwnd);
    let Ok(_com) = ComGuard::init_sta() else {
        return Vec::new();
    };
    let Ok(shell_windows): windows::core::Result<IShellWindows> =
        (unsafe { CoCreateInstance(&ShellWindows, None, CLSCTX_ALL) })
    else {
        return Vec::new();
    };
    let count = unsafe { shell_windows.Count() }.unwrap_or(0);
    if count <= 0 {
        return Vec::new();
    }

    let target_raw = explorer_hwnd.0 as isize;
    let mut fallback: Option<Vec<PathBuf>> = None;

    for i in 0..count {
        let index = VARIANT::from(i);
        let Ok(disp) = (unsafe { shell_windows.Item(&index) }) else {
            continue;
        };
        let Ok(web_app) = disp.cast::<IWebBrowserApp>() else {
            continue;
        };
        let Ok(hwnd_ptr) = (unsafe { web_app.HWND() }) else {
            continue;
        };
        if hwnd_ptr.0 != target_raw {
            continue;
        }
        let Ok(service_provider) = web_app.cast::<IServiceProvider>() else {
            continue;
        };
        let Ok(browser): windows::core::Result<IShellBrowser> =
            (unsafe { service_provider.QueryService(&SID_STopLevelBrowser) })
        else {
            continue;
        };

        if let Some(tab_hwnd) = active_tab {
            let browser_hwnd = unsafe { browser.GetWindow() }.ok();
            if browser_hwnd == Some(tab_hwnd) {
                return extract_selection_from_browser(&browser);
            }
            if fallback.is_none() {
                let candidate = extract_selection_from_browser(&browser);
                if !candidate.is_empty() {
                    fallback = Some(candidate);
                }
            }
        } else {
            return extract_selection_from_browser(&browser);
        }
    }

    fallback.unwrap_or_default()
}

/// 读取当前前景资源管理器窗口中选中的文件与文件夹路径（最多 5 项）。
/// 供全局热键调用：严格匹配前景资源管理器，前景非资源管理器时安全返回空列表，永不 panic。
pub fn selected_paths() -> Vec<PathBuf> {
    selected_paths_with_fallback(false)
}

/// 读取资源管理器窗口中选中的文件与文件夹路径（最多 5 项）。
/// `allow_topmost_fallback == true`（托盘菜单触发，菜单已抢走前景焦点）时，
/// 优先匹配前景窗口，否则沿顶层 Z 序回退到最靠前且可见、未最小化的资源管理器窗口。
pub fn selected_paths_with_fallback(allow_topmost_fallback: bool) -> Vec<PathBuf> {
    let Some(target) = find_target_explorer_hwnd(allow_topmost_fallback) else {
        return Vec::new();
    };
    selected_paths_for_explorer_hwnd(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explorer_window_class_matcher_only_accepts_explorer_classes() {
        assert!(is_explorer_window_class("CabinetWClass"));
        assert!(is_explorer_window_class("ExploreWClass"));
        assert!(!is_explorer_window_class("Progman"));
        assert!(!is_explorer_window_class("WorkerW"));
        assert!(!is_explorer_window_class("Chrome_WidgetWin_1"));
        assert!(!is_explorer_window_class(""));
    }

    #[test]
    fn select_explorer_target_respects_foreground_and_z_order_fallback() {
        let z = [
            (1usize, "Shell_TrayWnd", true, false),
            (2usize, "CabinetWClass", false, false), // 隐藏窗口跳过
            (3usize, "CabinetWClass", true, true),   // 最小化窗口跳过
            (4usize, "CabinetWClass", true, false),  // 最靠前可见未最小化
            (5usize, "ExploreWClass", true, false),
        ];
        // 全局热键模式：前景为任务栏时不回退
        assert_eq!(select_explorer_target(Some((1, "Shell_TrayWnd")), z, false), None);
        // 托盘菜单模式：前景被托盘/菜单抢走时回退到 Z 序最靠前的可见未最小化资源管理器
        assert_eq!(select_explorer_target(Some((1, "Shell_TrayWnd")), z, true), Some(4));
        // 前景本身已是资源管理器时，两种模式均直接命中前景
        assert_eq!(select_explorer_target(Some((5, "ExploreWClass")), z, false), Some(5));
        assert_eq!(select_explorer_target(Some((5, "ExploreWClass")), z, true), Some(5));
        // 无可用资源管理器窗口时返回 None
        assert_eq!(select_explorer_target(None, z[..3].iter().copied(), true), None);
    }

    #[test]
    fn filter_and_limit_paths_dedups_case_insensitively_and_caps_limit() {
        let input = vec![
            PathBuf::from(""),
            PathBuf::from(r"C:\Work\Spec.pdf"),
            PathBuf::from(r"c:\work\spec.pdf"),
            PathBuf::from(r"C:\Work\Assets"),
            PathBuf::from(r"C:\Work\a.rs"),
            PathBuf::from(r"C:\Work\b.rs"),
            PathBuf::from(r"C:\Work\c.rs"),
            PathBuf::from(r"C:\Work\d.rs"),
        ];
        let out = filter_and_limit_paths(input, MAX_EXPLORER_SELECTION);
        assert_eq!(out.len(), 5);
        assert_eq!(out[0], PathBuf::from(r"C:\Work\Spec.pdf"));
        assert_eq!(out[1], PathBuf::from(r"C:\Work\Assets"));
        assert_eq!(out[4], PathBuf::from(r"C:\Work\c.rs"));
        assert!(filter_and_limit_paths([PathBuf::from(r"C:\a.txt")], 0).is_empty());
    }

    #[test]
    fn com_guard_initializes_and_drops_cleanly() {
        let guard = ComGuard::init_sta();
        assert!(guard.is_ok(), "COM STA 初始化或兼容模式应成功：{guard:?}");
    }
}
