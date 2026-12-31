// SPDX-License-Identifier: GPL-3.0-only
//! 防截屏保护窗口快照与提示匹配：
//! 截图启动前快速枚举可见的顶层窗口，筛出设置了 `WDA_MONITOR` (0x01) 或
//! `WDA_EXCLUDEFROMCAPTURE` (0x11) 的外部窗口（跳过本进程自身的贴图与浮窗），
//! 同时按 Z 序记录位于其上方的不透明普通窗口作为遮挡体（`occluders_above`），
//! 供覆盖层在光标悬停或框选重合时给出非阻塞暖琥珀提示，避免被完全遮住的后台保护窗误报。

use std::mem::size_of;

use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_EXSTYLE, GetLayeredWindowAttributes, GetWindowDisplayAffinity, GetWindowLongPtrW, GetWindowRect,
    GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible, LAYERED_WINDOW_ATTRIBUTES_FLAGS, LWA_ALPHA,
    LWA_COLORKEY, WDA_EXCLUDEFROMCAPTURE, WDA_MONITOR, WS_EX_LAYERED, WS_EX_TRANSPARENT,
};
use windows::core::{BOOL, PWSTR};

/// 过滤系统不可见辅助窗或极小浮标的最小边长阈值（物理像素）。
const MIN_WINDOW_EDGE: i32 = 32;
/// 通用提示标签最大字符数，避免超长窗口标题把提示条撑宽。
const MAX_LABEL_CHARS: usize = 28;

/// 开启了防截屏保护（`WDA_MONITOR` 或 `WDA_EXCLUDEFROMCAPTURE`）的外部可见窗口快照。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProtectedWindow {
    /// 窗口边界 `(left, top, right, bottom)`，快照时为虚拟屏幕物理坐标，
    /// 进入覆盖层后可经 `to_canvas_coords` 平移到画布坐标。
    pub rect: (i32, i32, i32, i32),
    /// 窗口标题（已去除首尾空白）。
    pub title: String,
    /// 可执行文件名主体（不含路径与 `.exe`，例如 `"WeChat"`、`"Weixin"`、`"msedge"`）。
    pub process: String,
    /// 窗口显示亲和性：`WDA_MONITOR` (1) 或 `WDA_EXCLUDEFROMCAPTURE` (0x11)。
    pub affinity: u32,
    /// 按 Z 序排在该保护窗口之上、与其相交的不透明外部顶层窗口矩形列表（与 `rect` 同坐标系）。
    pub occluders_above: Vec<(i32, i32, i32, i32)>,
}

struct EnumCtx {
    self_pid: u32,
    occluders: Vec<(i32, i32, i32, i32)>,
    out: Vec<ProtectedWindow>,
}

/// 枚举当前所有可见、未最小化、未被 DWM 隐身且开启防截屏保护的外部顶层窗口（按 Z 序从顶到底），
/// 同时记录位于保护窗口上方的不透明普通窗口矩形以剔除被遮挡区域的误报。
pub fn snapshot_protected_windows() -> Vec<ProtectedWindow> {
    let mut ctx = EnumCtx {
        self_pid: unsafe { GetCurrentProcessId() },
        occluders: Vec::new(),
        out: Vec::new(),
    };
    let _ = unsafe { EnumWindows(Some(enum_protected_proc), LPARAM((&raw mut ctx) as isize)) };
    ctx.out
}

unsafe extern "system" fn enum_protected_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = unsafe { &mut *(lparam.0 as *mut EnumCtx) };
    if unsafe { !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() } {
        return BOOL(1);
    }
    let mut pid = 0u32;
    unsafe {
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    // 跳过 Loupe 自身进程（贴图、状态胶囊、倒计时等由 CaptureExcludeGuard 自行管理）
    if pid == 0 || pid == ctx.self_pid {
        return BOOL(1);
    }
    // 先用廉价 GetWindowRect 筛掉零面积或小于 32x32 的隐藏辅助窗
    let mut raw_rc = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut raw_rc) }.is_err() {
        return BOOL(1);
    }
    if !meets_min_size(raw_rc.left, raw_rc.top, raw_rc.right, raw_rc.bottom) {
        return BOOL(1);
    }

    let mut affinity = 0u32;
    let is_protected =
        unsafe { GetWindowDisplayAffinity(hwnd, &mut affinity) }.is_ok() && is_protected_affinity(affinity);

    if !is_protected {
        // 普通外部窗口：仅当非隐身且不透明时作为更高 Z 序遮挡体记录
        if is_opaque_occluder_window(hwnd) && !is_window_cloaked(hwnd) {
            let occ_rect =
                extended_frame_bounds(hwnd).unwrap_or((raw_rc.left, raw_rc.top, raw_rc.right, raw_rc.bottom));
            if meets_min_size(occ_rect.0, occ_rect.1, occ_rect.2, occ_rect.3) {
                ctx.occluders.push(occ_rect);
            }
        }
        return BOOL(1);
    }

    // 命中防截屏标记的窗口：确认非 DWM 隐身并取扩展边框、标题、进程名与相交的上层遮挡体
    if is_window_cloaked(hwnd) {
        return BOOL(1);
    }
    let rect = extended_frame_bounds(hwnd).unwrap_or((raw_rc.left, raw_rc.top, raw_rc.right, raw_rc.bottom));
    if !meets_min_size(rect.0, rect.1, rect.2, rect.3) {
        return BOOL(1);
    }
    let occluders_above: Vec<(i32, i32, i32, i32)> = ctx
        .occluders
        .iter()
        .copied()
        .filter(|&occ| intersect_rect(rect, occ).is_some())
        .collect();
    let title = read_window_title(hwnd);
    let process = read_process_stem(pid).unwrap_or_default();
    ctx.out.push(ProtectedWindow {
        rect,
        title,
        process,
        affinity,
        occluders_above,
    });
    BOOL(1)
}

/// 判断窗口扩展样式是否代表不透明顶层遮挡体（排除穿透层、逐像素分层窗与半透明/色键分层窗）。
fn is_opaque_occluder_window(hwnd: HWND) -> bool {
    let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
    if (ex_style & WS_EX_TRANSPARENT.0) != 0 {
        return false;
    }
    if (ex_style & WS_EX_LAYERED.0) != 0 {
        let mut alpha = 0u8;
        let mut flags = LAYERED_WINDOW_ATTRIBUTES_FLAGS(0);
        if unsafe { GetLayeredWindowAttributes(hwnd, None, Some(&mut alpha), Some(&mut flags)) }.is_err() {
            // UpdateLayeredWindow 逐像素 alpha 窗可能含大片透明区域，不视为实心遮挡体
            return false;
        }
        if (flags.0 & LWA_COLORKEY.0) != 0 {
            return false;
        }
        if (flags.0 & LWA_ALPHA.0) != 0 && alpha < 255 {
            return false;
        }
    }
    true
}

/// 判断 `GetWindowDisplayAffinity` 返回值是否属于会隐藏窗口内容的防截屏保护模式。
pub fn is_protected_affinity(affinity: u32) -> bool {
    affinity == WDA_EXCLUDEFROMCAPTURE.0 || affinity == WDA_MONITOR.0
}

fn translate_rect(r: (i32, i32, i32, i32), origin_x: i32, origin_y: i32) -> (i32, i32, i32, i32) {
    (
        r.0.saturating_sub(origin_x),
        r.1.saturating_sub(origin_y),
        r.2.saturating_sub(origin_x),
        r.3.saturating_sub(origin_y),
    )
}

/// 将虚拟屏幕坐标下的保护窗口列表及其上层遮挡矩形平移到覆盖层画布坐标（减去 `origin_x, origin_y`）。
pub fn to_canvas_coords(wins: &[ProtectedWindow], origin_x: i32, origin_y: i32) -> Vec<ProtectedWindow> {
    wins.iter()
        .map(|w| ProtectedWindow {
            rect: translate_rect(w.rect, origin_x, origin_y),
            title: w.title.clone(),
            process: w.process.clone(),
            affinity: w.affinity,
            occluders_above: w
                .occluders_above
                .iter()
                .map(|&occ| translate_rect(occ, origin_x, origin_y))
                .collect(),
        })
        .collect()
}

fn rect_contains_point(r: (i32, i32, i32, i32), vx: i32, vy: i32) -> bool {
    let (l, t, right, b) = r;
    right > l && b > t && vx >= l && vx < right && vy >= t && vy < b
}

fn intersect_rect(a: (i32, i32, i32, i32), b: (i32, i32, i32, i32)) -> Option<(i32, i32, i32, i32)> {
    let l = a.0.max(b.0);
    let t = a.1.max(b.1);
    let r = a.2.min(b.2);
    let bot = a.3.min(b.3);
    (r > l && bot > t).then_some((l, t, r, bot))
}

fn rect_area_i64(r: (i32, i32, i32, i32)) -> i64 {
    let w = i64::from(r.2) - i64::from(r.0);
    let h = i64::from(r.3) - i64::from(r.1);
    if w <= 0 || h <= 0 { 0 } else { w * h }
}

/// 计算 `target` 减去所有 `occluders` 遮挡后实际可见的面积（基于精确 X 扫描线并集，无网格近似误差）。
fn visible_area_after_occluders(target: (i32, i32, i32, i32), occluders: &[(i32, i32, i32, i32)]) -> i64 {
    let total = rect_area_i64(target);
    if total == 0 || occluders.is_empty() {
        return total;
    }
    let mut clipped: Vec<(i32, i32, i32, i32)> = Vec::new();
    for &occ in occluders {
        if let Some(inter) = intersect_rect(target, occ) {
            if inter == target {
                return 0;
            }
            clipped.push(inter);
        }
    }
    if clipped.is_empty() {
        return total;
    }

    let mut xs: Vec<i32> = Vec::with_capacity(clipped.len() * 2);
    for &(l, _, r, _) in &clipped {
        xs.push(l);
        xs.push(r);
    }
    xs.sort_unstable();
    xs.dedup();

    let mut ys: Vec<(i32, i32)> = Vec::with_capacity(clipped.len());
    let mut covered_area = 0i64;
    for pair in xs.windows(2) {
        let x0 = pair[0];
        let x1 = pair[1];
        if x1 <= x0 {
            continue;
        }
        ys.clear();
        for &(l, t, r, b) in &clipped {
            if l <= x0 && r >= x1 {
                ys.push((t, b));
            }
        }
        if ys.is_empty() {
            continue;
        }
        ys.sort_unstable();
        let mut merged_y = 0i64;
        let mut cur_t = ys[0].0;
        let mut cur_b = ys[0].1;
        for &(t, b) in &ys[1..] {
            if t <= cur_b {
                cur_b = cur_b.max(b);
            } else {
                merged_y += i64::from(cur_b) - i64::from(cur_t);
                cur_t = t;
                cur_b = b;
            }
        }
        merged_y += i64::from(cur_b) - i64::from(cur_t);
        covered_area += (i64::from(x1) - i64::from(x0)) * merged_y;
    }
    total.saturating_sub(covered_area)
}

/// 查找包含指定点 `(vx, vy)` 且在该点未被更高 Z 序不透明窗口遮挡的最顶层防截屏保护窗口（半开区间）。
pub fn find_protected_at_point(wins: &[ProtectedWindow], vx: i32, vy: i32) -> Option<&ProtectedWindow> {
    wins.iter().find(|w| {
        rect_contains_point(w.rect, vx, vy) && !w.occluders_above.iter().any(|&occ| rect_contains_point(occ, vx, vy))
    })
}

/// 查找与指定矩形 `rect = (left, top, right, bottom)` 在未遮挡可见区域内显著重合的最顶层防截屏保护窗口。
///
/// 触发阈值：未被上层不透明窗口遮挡的实际可见交集面积 >= 选区面积的 25% 或 >= 保护窗口面积的 25%。
pub fn find_protected_overlapping_rect(
    wins: &[ProtectedWindow],
    rect: (i32, i32, i32, i32),
) -> Option<&ProtectedWindow> {
    let sel = (
        rect.0.min(rect.2),
        rect.1.min(rect.3),
        rect.0.max(rect.2),
        rect.1.max(rect.3),
    );
    let sel_area = rect_area_i64(sel);
    if sel_area <= 0 {
        return None;
    }
    wins.iter().find(|w| {
        let win_area = rect_area_i64(w.rect);
        if win_area <= 0 {
            return false;
        }
        let Some(inter) = intersect_rect(sel, w.rect) else {
            return false;
        };
        let visible_overlap = visible_area_after_occluders(inter, &w.occluders_above);
        visible_overlap > 0 && (visible_overlap * 4 >= sel_area || visible_overlap * 4 >= win_area)
    })
}

/// 为防截屏保护窗口生成面向用户的简短中文提示文案。
pub fn format_protected_hint(win: &ProtectedWindow) -> String {
    if is_wechat_window(win) {
        return "检测到微信防截屏保护，请在微信设置中关闭「演示屏幕时隐藏主窗口」".to_string();
    }
    let proc_label = strip_exe_suffix(win.process.trim()).trim();
    let title_label = win.title.trim();
    let raw_label = if !proc_label.is_empty() {
        proc_label
    } else {
        title_label
    };
    if !raw_label.is_empty() {
        let label = truncate_label(raw_label, MAX_LABEL_CHARS);
        format!("「{label}」已开启防截屏保护，系统将隐藏其窗口内容")
    } else {
        "当前区域包含防截屏保护窗口，系统将隐藏其窗口内容".to_string()
    }
}

fn is_wechat_window(win: &ProtectedWindow) -> bool {
    let stem = strip_exe_suffix(win.process.trim()).trim();
    if stem.eq_ignore_ascii_case("wechat")
        || stem.eq_ignore_ascii_case("weixin")
        || stem.eq_ignore_ascii_case("wechatappex")
    {
        return true;
    }
    win.title.contains("微信") || win.title.to_ascii_lowercase().contains("wechat")
}

fn strip_exe_suffix(name: &str) -> &str {
    if name.len() >= 4 && name[name.len() - 4..].eq_ignore_ascii_case(".exe") {
        &name[..name.len() - 4]
    } else {
        name
    }
}

fn truncate_label(label: &str, max_chars: usize) -> String {
    if label.chars().count() <= max_chars {
        return label.to_string();
    }
    let prefix: String = label.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{}…", prefix.trim_end())
}

fn meets_min_size(l: i32, t: i32, r: i32, b: i32) -> bool {
    r.saturating_sub(l) >= MIN_WINDOW_EDGE && b.saturating_sub(t) >= MIN_WINDOW_EDGE
}

fn is_window_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    let ok = unsafe { DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&raw mut cloaked).cast(), size_of::<u32>() as u32) }
        .is_ok();
    ok && cloaked != 0
}

fn extended_frame_bounds(hwnd: HWND) -> Option<(i32, i32, i32, i32)> {
    let mut rc = RECT::default();
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut rc).cast(),
            size_of::<RECT>() as u32,
        )
    }
    .ok()?;
    (rc.right > rc.left && rc.bottom > rc.top).then_some((rc.left, rc.top, rc.right, rc.bottom))
}

fn read_window_title(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let len = unsafe { GetWindowTextW(hwnd, &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..len]).trim().to_string()
}

fn read_process_stem(pid: u32) -> Option<String> {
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
    let base = full.rsplit(['\\', '/']).next().unwrap_or(&full).trim();
    let stem = strip_exe_suffix(base).trim();
    (!stem.is_empty()).then(|| stem.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_win(rect: (i32, i32, i32, i32), title: &str, process: &str, affinity: u32) -> ProtectedWindow {
        ProtectedWindow {
            rect,
            title: title.to_string(),
            process: process.to_string(),
            affinity,
            occluders_above: Vec::new(),
        }
    }

    fn mk_win_with_occluders(
        rect: (i32, i32, i32, i32),
        title: &str,
        process: &str,
        affinity: u32,
        occluders_above: Vec<(i32, i32, i32, i32)>,
    ) -> ProtectedWindow {
        ProtectedWindow {
            rect,
            title: title.to_string(),
            process: process.to_string(),
            affinity,
            occluders_above,
        }
    }

    #[test]
    fn protected_affinity_accepts_monitor_and_exclude_only() {
        assert!(!is_protected_affinity(0));
        assert!(is_protected_affinity(WDA_MONITOR.0));
        assert!(is_protected_affinity(WDA_EXCLUDEFROMCAPTURE.0));
        assert!(!is_protected_affinity(0x02));
        assert!(!is_protected_affinity(0x10));
    }

    #[test]
    fn point_hit_uses_half_open_bounds_and_z_order_priority() {
        let top = mk_win((100, 100, 300, 300), "微信", "Weixin", WDA_EXCLUDEFROMCAPTURE.0);
        let bottom = mk_win((50, 50, 400, 400), "Netflix", "msedge", WDA_MONITOR.0);
        let wins = [top.clone(), bottom.clone()];

        // 重叠区优先命中 Z 序更靠前的顶层窗口
        assert_eq!(find_protected_at_point(&wins, 150, 150), Some(&top));
        // 仅在下层窗口范围内时命中下层
        assert_eq!(find_protected_at_point(&wins, 75, 75), Some(&bottom));
        // 半开区间边界：左上角包含，右下边界不含
        assert_eq!(find_protected_at_point(&wins, 100, 100), Some(&top));
        assert_eq!(find_protected_at_point(&wins, 300, 150), Some(&bottom));
        assert_eq!(find_protected_at_point(&wins, 400, 200), None);
        assert_eq!(find_protected_at_point(&wins, 200, 400), None);
        assert_eq!(find_protected_at_point(&wins, 10, 10), None);
    }

    #[test]
    fn rect_overlap_enforces_25_percent_threshold_on_selection_or_window() {
        // 保护窗口 200x200 (面积 40_000)
        let win = mk_win((100, 100, 300, 300), "KeepassXC", "KeePassXC", WDA_EXCLUDEFROMCAPTURE.0);
        let wins = [win.clone()];

        // 选区 100x100 (面积 10_000)，与窗口交集 50x50 = 2_500，恰好占选区 25% -> 命中
        assert_eq!(find_protected_overlapping_rect(&wins, (50, 50, 150, 150)), Some(&win));

        // 选区 100x100，交集 49x50 = 2_450 < 25% 选区且 < 25% 窗口 -> 不命中
        assert_eq!(find_protected_overlapping_rect(&wins, (50, 50, 149, 150)), None);

        // 大选区 1000x1000 (面积 1_000_000)，交集 100x100 = 10_000 (仅占选区 1%，但占保护窗口 25%) -> 命中
        assert_eq!(find_protected_overlapping_rect(&wins, (0, 0, 200, 200)), Some(&win));
        assert_eq!(
            find_protected_overlapping_rect(&wins, (-800, -800, 200, 200)),
            Some(&win)
        );

        // 大选区与保护窗口交集 99x100 = 9_900 < 25% 保护窗口且 < 25% 选区 -> 不命中
        assert_eq!(find_protected_overlapping_rect(&wins, (-800, -800, 199, 200)), None);

        // 空选区或完全不相交 -> 不命中
        assert_eq!(find_protected_overlapping_rect(&wins, (120, 120, 120, 200)), None);
        assert_eq!(find_protected_overlapping_rect(&wins, (300, 100, 500, 300)), None);
    }

    #[test]
    fn rect_overlap_respects_z_order_priority() {
        let front = mk_win((100, 100, 300, 300), "微信", "WeChat", WDA_EXCLUDEFROMCAPTURE.0);
        let back = mk_win((80, 80, 320, 320), "DRM Video", "msedge", WDA_MONITOR.0);
        let wins = [front.clone(), back];
        assert_eq!(
            find_protected_overlapping_rect(&wins, (110, 110, 290, 290)),
            Some(&front)
        );
    }

    #[test]
    fn canvas_coord_conversion_handles_negative_multi_monitor_origin() {
        // 左侧副屏原点 (-1920, -100)
        let win = mk_win((-1800, 20, -1000, 620), "微信", "Weixin", WDA_EXCLUDEFROMCAPTURE.0);
        let mapped = to_canvas_coords(&[win], -1920, -100);
        assert_eq!(mapped[0].rect, (120, 120, 920, 720));
        assert!(find_protected_at_point(&mapped, 200, 200).is_some());
        assert!(find_protected_at_point(&mapped, 50, 200).is_none());
    }

    #[test]
    fn format_hint_detects_wechat_variants_and_generic_apps() {
        let wechat_hint = "检测到微信防截屏保护，请在微信设置中关闭「演示屏幕时隐藏主窗口」";

        for w in [
            mk_win((0, 0, 400, 400), "Main", "WeChat", WDA_EXCLUDEFROMCAPTURE.0),
            mk_win((0, 0, 400, 400), "Main", "weixin", WDA_EXCLUDEFROMCAPTURE.0),
            mk_win((0, 0, 400, 400), "Main", "WeChat.exe", WDA_EXCLUDEFROMCAPTURE.0),
            mk_win((0, 0, 400, 400), "微信", "unknown", WDA_EXCLUDEFROMCAPTURE.0),
            mk_win((0, 0, 400, 400), "WeChat Work", "other", WDA_MONITOR.0),
        ] {
            assert_eq!(format_protected_hint(&w), wechat_hint);
        }

        // 通用受保护应用：优先使用进程名主体
        let edge = mk_win((0, 0, 800, 600), "Netflix - Edge", "msedge", WDA_MONITOR.0);
        assert_eq!(
            format_protected_hint(&edge),
            "「msedge」已开启防截屏保护，系统将隐藏其窗口内容"
        );

        // 进程名为空时回退到窗口标题
        let titled = mk_win((0, 0, 800, 600), "隐私银行插件", "", WDA_EXCLUDEFROMCAPTURE.0);
        assert_eq!(
            format_protected_hint(&titled),
            "「隐私银行插件」已开启防截屏保护，系统将隐藏其窗口内容"
        );

        // 进程名与标题均为空时的兜底文案
        let anon = mk_win((0, 0, 800, 600), "   ", "", WDA_MONITOR.0);
        assert_eq!(
            format_protected_hint(&anon),
            "当前区域包含防截屏保护窗口，系统将隐藏其窗口内容"
        );
    }

    #[test]
    fn snapshot_protected_windows_runs_fast_and_skips_own_pid() {
        let t0 = std::time::Instant::now();
        let wins = snapshot_protected_windows();
        let elapsed = t0.elapsed();
        assert!(
            elapsed < std::time::Duration::from_millis(50),
            "保护窗口枚举耗时过长：{elapsed:?}"
        );
        for w in &wins {
            assert!(is_protected_affinity(w.affinity));
            assert!(meets_min_size(w.rect.0, w.rect.1, w.rect.2, w.rect.3));
        }
    }

    #[test]
    fn z_order_occluder_suppresses_point_hit_and_buried_rect_false_positives() {
        // 保护窗口 [100, 100, 300, 300] 被前景不透明窗口 [50, 50, 350, 350] 完全盖住
        let buried = mk_win_with_occluders(
            (100, 100, 300, 300),
            "微信",
            "Weixin",
            WDA_EXCLUDEFROMCAPTURE.0,
            vec![(50, 50, 350, 350)],
        );
        let wins = [buried];
        assert_eq!(find_protected_at_point(&wins, 150, 150), None);
        assert_eq!(find_protected_overlapping_rect(&wins, (100, 100, 300, 300)), None);
        assert_eq!(find_protected_overlapping_rect(&wins, (120, 120, 280, 280)), None);

        // 两块并排的前景窗口共同把保护窗口 100% 盖住：精确扫描线并集判定可见面积为 0
        let dual_buried = mk_win_with_occluders(
            (100, 100, 300, 300),
            "KeepassXC",
            "KeePassXC",
            WDA_EXCLUDEFROMCAPTURE.0,
            vec![(100, 100, 210, 300), (200, 100, 300, 300)],
        );
        assert_eq!(
            find_protected_at_point(std::slice::from_ref(&dual_buried), 205, 200),
            None
        );
        assert_eq!(
            find_protected_overlapping_rect(&[dual_buried], (100, 100, 300, 300)),
            None
        );
    }

    #[test]
    fn partial_occlusion_triggers_only_on_visible_region_and_translates_to_canvas() {
        // 保护窗口 [-1800, 100, -1600, 300]（200x200），左半边 [-1800, 100, -1700, 300] 被前景窗遮挡，右半边可见
        let partial = mk_win_with_occluders(
            (-1800, 100, -1600, 300),
            "微信",
            "Weixin",
            WDA_EXCLUDEFROMCAPTURE.0,
            vec![(-1850, 80, -1700, 320)],
        );
        // 平移到画布坐标（左侧副屏原点 -1920, 0）-> rect=(120, 100, 320, 300), occ=(70, 80, 220, 320)
        let mapped = to_canvas_coords(&[partial], -1920, 0);
        assert_eq!(mapped[0].rect, (120, 100, 320, 300));
        assert_eq!(mapped[0].occluders_above, vec![(70, 80, 220, 320)]);

        // 悬停在被遮挡的左半边不提示，移到露出的右半边立即提示
        assert_eq!(find_protected_at_point(&mapped, 150, 200), None);
        assert_eq!(find_protected_at_point(&mapped, 260, 200), Some(&mapped[0]));

        // 仅框选被遮挡的左半边：可见重合为 0 -> 不提示
        assert_eq!(find_protected_overlapping_rect(&mapped, (120, 100, 220, 300)), None);
        // 框选露出的右半边：可见重合 100% -> 提示
        assert_eq!(
            find_protected_overlapping_rect(&mapped, (220, 100, 320, 300)),
            Some(&mapped[0])
        );
        // 框选整个窗口：可见面积 50% >= 25% -> 提示
        assert_eq!(
            find_protected_overlapping_rect(&mapped, (120, 100, 320, 300)),
            Some(&mapped[0])
        );

        // 仅露出极窄 10% 边缘（180px 被遮挡，20px 露出）：整窗框选仅 10% 可见 < 25% -> 不提示；紧贴露出的边缘框选 -> 提示
        let sliver = mk_win_with_occluders(
            (100, 100, 300, 300),
            "DRM",
            "msedge",
            WDA_MONITOR.0,
            vec![(100, 100, 280, 300)],
        );
        assert_eq!(
            find_protected_overlapping_rect(std::slice::from_ref(&sliver), (100, 100, 300, 300)),
            None
        );
        assert_eq!(
            find_protected_overlapping_rect(std::slice::from_ref(&sliver), (280, 100, 300, 300)),
            Some(&sliver)
        );
    }
}
