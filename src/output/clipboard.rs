// SPDX-License-Identifier: GPL-3.0-only
//! 剪贴板文本与文件拖放：
//! 支持 `CF_UNICODETEXT` 读写与 `CF_HDROP` 文件列表复制（可直接粘贴到微信、资源管理器、Slack）。

use std::borrow::Cow;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use tiny_skia::{IntSize, Pixmap};
use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint};

mod publish;
pub(crate) use publish::{ClipboardSession, CopyTicket, set_owner};

pub(crate) fn private_content() -> bool {
    use windows::Win32::System::DataExchange::{IsClipboardFormatAvailable, RegisterClipboardFormatW};
    unsafe {
        IsClipboardFormatAvailable(RegisterClipboardFormatW(windows::core::w!(
            "ExcludeClipboardContentFromMonitorProcessing"
        )))
        .is_ok()
    }
}
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Shell::DROPFILES;
use windows::core::BOOL;

/// 运行时快照：HiDPI 截图/长截图复制位图时是否按 100% 逻辑尺寸下采样。
static COPY_LOGICAL_SCALE: AtomicBool = AtomicBool::new(false);

/// 同步配置中的「高分屏复制按 100% 逻辑尺寸缩放」开关。
pub fn set_copy_logical_scale(enabled: bool) {
    COPY_LOGICAL_SCALE.store(enabled, Ordering::Release);
}

/// 读取当前是否开启「高分屏复制按 100% 逻辑尺寸缩放」。
pub fn copy_logical_scale_enabled() -> bool {
    COPY_LOGICAL_SCALE.load(Ordering::Acquire)
}

/// 查询屏幕坐标 `(screen_x, screen_y)` 所在显示器的有效 DPI 缩放倍率（失败回退 `1.0`）。
pub fn monitor_dpi_scale_at(screen_x: i32, screen_y: i32) -> f32 {
    scale_for_rect(screen_x, screen_y, 1, 1, true)
}

/// 跨屏区域没有唯一的逻辑缩放率，保持物理像素，避免按中心所在屏幕缩小整张图。
pub(crate) fn scale_for_rect(screen_x: i32, screen_y: i32, w: u32, h: u32, enabled: bool) -> f32 {
    if !enabled {
        return 1.0;
    }
    let pt = POINT {
        x: screen_x,
        y: screen_y,
    };
    unsafe {
        let monitor = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        if !monitor.0.is_null() {
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if !GetMonitorInfoW(monitor, &mut info).as_bool() {
                return 1.0;
            }
            let r = info.rcMonitor;
            if screen_x < r.left
                || screen_y < r.top
                || screen_x.saturating_add_unsigned(w) > r.right
                || screen_y.saturating_add_unsigned(h) > r.bottom
            {
                return 1.0;
            }
            let (mut dx, mut dy) = (96u32, 96u32);
            if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_ok() && dx > 0 {
                return (dx as f32 / 96.0).clamp(1.0, 4.0);
            }
        }
    }
    1.0
}

/// 按逻辑 100% 尺寸下采样位图（仅用于剪贴板复制，保存与贴图保持原分辨率）：
/// 当 `enabled && dpi_scale > 1.05` 时使用 Lanczos3 平滑缩放到 `round(w / dpi_scale) x round(h / dpi_scale)`，
/// 其余情况零拷贝借用原图返回。
pub fn maybe_downsample_logical_scale(pixmap: &Pixmap, dpi_scale: f32, enabled: bool) -> Cow<'_, Pixmap> {
    if !enabled || !dpi_scale.is_finite() || dpi_scale <= 1.05 {
        return Cow::Borrowed(pixmap);
    }
    let src_w = pixmap.width();
    let src_h = pixmap.height();
    let dst_w = ((src_w as f32 / dpi_scale).round() as u32).max(1);
    let dst_h = ((src_h as f32 / dpi_scale).round() as u32).max(1);
    if dst_w == src_w && dst_h == src_h {
        return Cow::Borrowed(pixmap);
    }
    // 抗锯齿边缘要在预乘空间滤波，输出仍是直通 RGBA。
    let mut source = pixmap.clone();
    crate::overlay::irregular::premultiply_in_place(&mut source);
    let Some(src_img) = image::RgbaImage::from_raw(src_w, src_h, source.take()) else {
        return Cow::Borrowed(pixmap);
    };
    let mut resized = image::imageops::resize(&src_img, dst_w, dst_h, image::imageops::FilterType::Lanczos3).into_raw();
    // 维持 tiny-skia 预乘 RGBA 不变量（防止 Lanczos3 振铃在半透明边缘让 RGB 超过 alpha）
    for px in resized.as_chunks_mut::<4>().0 {
        let a = px[3];
        if px[0] > a {
            px[0] = a;
        }
        if px[1] > a {
            px[1] = a;
        }
        if px[2] > a {
            px[2] = a;
        }
    }
    let Some(size) = IntSize::from_wh(dst_w, dst_h) else {
        return Cow::Borrowed(pixmap);
    };
    match Pixmap::from_vec(resized, size) {
        Some(mut pm) => {
            crate::overlay::irregular::unpremultiply_in_place(&mut pm);
            Cow::Owned(pm)
        }
        None => Cow::Borrowed(pixmap),
    }
}

/// `CF_UNICODETEXT` 的字节序列：UTF-16 码元 + 结尾 NUL（漏了 NUL，粘贴方会读到垃圾）。
pub(crate) fn text_units(text: &str) -> Vec<u16> {
    let mut units: Vec<u16> = text.encode_utf16().collect();
    units.push(0);
    units
}

pub fn copy_text_to_clipboard(text: &str) -> Result<(), String> {
    CopyTicket::begin(false).text(text)
}

/// 与文字贴图共用受 GlobalSize 限制的读取逻辑。
pub fn read_text_from_clipboard() -> Option<String> {
    crate::pin::clipboard::read_text()
}

/// 构造 Win32 `CF_HDROP` 内存块：`DROPFILES` 头（`fWide = TRUE`）+ 双 NUL 结尾 UTF-16LE 路径列表。
pub(crate) fn dropfiles_bytes(paths: &[PathBuf]) -> Result<Vec<u8>, String> {
    let valid: Vec<&PathBuf> = paths.iter().filter(|p| !p.as_os_str().is_empty()).collect();
    if valid.is_empty() {
        return Err("文件路径列表为空".into());
    }

    let header = DROPFILES {
        pFiles: size_of::<DROPFILES>() as u32,
        pt: POINT { x: 0, y: 0 },
        fNC: BOOL(0),
        fWide: BOOL(1),
    };
    let mut wide_units: Vec<u16> = Vec::new();
    for path in valid {
        wide_units.extend(path.as_os_str().encode_wide());
        wide_units.push(0);
    }
    // 列表末尾追加第二个 NUL 形成双 NUL 终止
    wide_units.push(0);

    let header_len = size_of::<DROPFILES>();
    let mut buf = Vec::with_capacity(header_len + wide_units.len() * size_of::<u16>());
    let header_bytes = unsafe { std::slice::from_raw_parts(&header as *const DROPFILES as *const u8, header_len) };
    buf.extend_from_slice(header_bytes);
    for u in wide_units {
        buf.extend_from_slice(&u.to_le_bytes());
    }
    Ok(buf)
}

/// 将一个或多个本地文件路径以 `CF_HDROP`（15）写入剪贴板，
/// 支持直接 Ctrl+V 作为文件粘贴到微信、资源管理器或 Slack。
#[allow(dead_code)]
pub fn copy_files_to_clipboard(paths: &[PathBuf]) -> Result<(), String> {
    CopyTicket::begin(false).files(&dropfiles_bytes(paths)?)
}

/// 测试用：剪贴板操作的全局锁（避免并行用例互相把句柄弄成悬野指针）。
#[cfg(test)]
pub(crate) fn test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 剪贴板是**进程级共享资源**：并行用例里一个 `EmptyClipboard` 会把另一个刚取到的
    /// `HGLOBAL` 变成悬野句柄，对悬野句柄 `GlobalLock` 会坏堆（实测全量并行跑约 20%
    /// 概率 `STATUS_HEAP_CORRUPTION`）。碰剪贴板的用例都先拿这把锁。
    #[test]
    fn text_units_end_with_nul() {
        let _guard = crate::output::clipboard::test_lock();
        let text = "Loupe v0.13 · 快速保存";
        let units = text_units(text);
        assert_eq!(units.last(), Some(&0), "必须以 NUL 结尾：{units:?}");
        assert_eq!(
            &units[..units.len() - 1],
            &text.encode_utf16().collect::<Vec<_>>()[..],
            "正文应是原串的 UTF-16 码元"
        );
    }

    /// 写入后读回（不硬断言：剪贴板是全局共享资源，与其它用例 / 其它程序竞争时
    /// 内容可能被覆盖，与既有图片剪贴板用例保持同一尺度）。
    #[test]
    fn text_clipboard_write_then_read() {
        let _guard = crate::output::clipboard::test_lock();
        let text = "Loupe · 快速保存 roundtrip";
        match copy_text_to_clipboard(text) {
            Ok(()) => match read_text_from_clipboard() {
                Some(got) if got == text => println!("text clipboard roundtrip ok"),
                other => println!("text clipboard read back: {other:?}"),
            },
            Err(e) => println!("text clipboard err: {e}"),
        }
    }

    /// `CF_HDROP` 负载布局：20 字节 `DROPFILES`（`fWide = 1`）+ UTF-16LE 路径 + 双 NUL 结尾。
    #[test]
    fn dropfiles_payload_layout_is_valid() {
        assert!(dropfiles_bytes(&[]).is_err(), "空路径列表应报错");
        assert!(copy_files_to_clipboard(&[]).is_err());

        let paths = vec![PathBuf::from(r"C:\shots\a.png"), PathBuf::from(r"D:\录屏\b.mp4")];
        let buf = dropfiles_bytes(&paths).expect("构造 DROPFILES 负载应成功");
        let hdr_len = size_of::<DROPFILES>();
        assert_eq!(hdr_len, 20);
        let p_files = u32::from_le_bytes(buf[0..4].try_into().unwrap());
        let f_wide = i32::from_le_bytes(buf[16..20].try_into().unwrap());
        assert_eq!(p_files as usize, hdr_len);
        assert_eq!(f_wide, 1, "fWide 必须为 TRUE");

        let units: Vec<u16> = buf[hdr_len..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        assert!(units.ends_with(&[0, 0]), "必须以双 NUL 结尾");
        let parts: Vec<String> = units[..units.len() - 1]
            .split(|&u| u == 0)
            .filter(|s| !s.is_empty())
            .map(String::from_utf16_lossy)
            .collect();
        assert_eq!(parts, vec![r"C:\shots\a.png", r"D:\录屏\b.mp4"]);
    }

    #[test]
    fn copy_files_to_clipboard_smoke() {
        let _guard = crate::output::clipboard::test_lock();
        let path = std::env::temp_dir().join("loupe-hdrop-smoke.png");
        match copy_files_to_clipboard(&[path]) {
            Ok(()) => println!("hdrop clipboard ok"),
            Err(e) => println!("hdrop clipboard err: {e}"),
        }
    }

    /// HiDPI 逻辑缩放辅助：开启且倍率 > 1.05 时按比例平滑缩小，关闭或 100% 屏保持原图零拷贝。
    #[test]
    fn maybe_downsample_logical_scale_handles_scales_and_disabled() {
        let mut pm = Pixmap::new(200, 100).unwrap();
        pm.fill(tiny_skia::Color::from_rgba8(64, 128, 192, 255));

        // 200% DPI + 开启 -> 精确减半
        let half = maybe_downsample_logical_scale(&pm, 2.0, true);
        assert!(matches!(half, Cow::Owned(_)), "2.0x 开启应生成下采样副本");
        assert_eq!((half.width(), half.height()), (100, 50));
        let mid_off = ((25 * 100 + 50) * 4) as usize;
        assert_eq!(&half.data()[mid_off..mid_off + 4], &[64, 128, 192, 255]);

        // 150% DPI + 开启 -> 四舍五入
        let s150 = maybe_downsample_logical_scale(&pm, 1.5, true);
        assert_eq!((s150.width(), s150.height()), (133, 67));

        // 100% DPI -> 保持原图不变且零拷贝借用
        let same_100 = maybe_downsample_logical_scale(&pm, 1.0, true);
        assert!(matches!(same_100, Cow::Borrowed(_)), "1.0x 不应缩放");
        assert_eq!((same_100.width(), same_100.height()), (200, 100));

        // 低于阈值 1.05 -> 保持原图不变
        let same_tiny = maybe_downsample_logical_scale(&pm, 1.04, true);
        assert!(matches!(same_tiny, Cow::Borrowed(_)));

        // 关闭开关 -> 即使 2.0x 也不缩放
        let disabled = maybe_downsample_logical_scale(&pm, 2.0, false);
        assert!(matches!(disabled, Cow::Borrowed(_)), "关闭时不应缩放");
        assert_eq!((disabled.width(), disabled.height()), (200, 100));

        // 非法倍率与极小图像安全兜底
        assert!(matches!(
            maybe_downsample_logical_scale(&pm, f32::NAN, true),
            Cow::Borrowed(_)
        ));
        let one = Pixmap::new(1, 1).unwrap();
        let kept = maybe_downsample_logical_scale(&one, 2.0, true);
        assert_eq!((kept.width(), kept.height()), (1, 1));
    }
}
