// SPDX-License-Identifier: GPL-3.0-only
//! 剪贴板读图：优先 "PNG" 注册格式 → CF_DIB → CF_BITMAP 三级回退。
//! 只读不改剪贴板内容；解码在调用线程同步完成（贴图数据量小，无需后台）。

use std::ffi::OsString;
use std::io::Cursor;
use std::mem::size_of;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use tiny_skia::Pixmap;
use windows::Win32::Foundation::{HANDLE, HGLOBAL};
use windows::Win32::Graphics::Gdi::{
    BI_BITFIELDS, BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
    GetDIBits, GetObjectW, HBITMAP, HGDIOBJ,
};
use windows::Win32::System::DataExchange::{GetClipboardData, IsClipboardFormatAvailable, RegisterClipboardFormatW};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{CF_BITMAP, CF_DIB, CF_DIBV5, CF_HDROP, CF_UNICODETEXT};
use windows::core::w;

/// 剪贴板读图错误：区分「没有图片」与真正的读取异常。
/// 「没有图片」是常见情况（复制了文字就按贴图键），调用方应静默忽略。
pub(super) enum ReadError {
    /// 剪贴板里没有任何图片格式。
    NoImage,
    /// 其它失败（无法打开剪贴板 / 图片损坏）。
    Failed(String),
}

/// 校验像素图是否适合贴图：拦截 0 尺寸、极小占位追踪像素（`<= 2x2`）及全透明空图（所有像素 alpha == 0）。
pub(crate) fn is_valid_pin_pixmap(pm: &Pixmap) -> bool {
    let (w, h) = (pm.width(), pm.height());
    if w == 0 || h == 0 || (w <= 2 && h <= 2) {
        return false;
    }
    pm.data().as_chunks::<4>().0.iter().any(|px| px[3] != 0)
}

/// 读取剪贴板图片，失败返回 [`ReadError`]（格式不支持 / 内容损坏）。
/// 自动过滤 1x1 / 2x2 追踪像素与全透明占位位图，避免贴出几乎看不见且难以关闭的幽灵贴图。
pub(super) fn read_image() -> Result<Pixmap, ReadError> {
    let _clip = crate::output::clipboard::ClipboardSession::open(None)
        .map_err(|_| ReadError::Failed("无法打开剪贴板".into()))?;
    unsafe {
        // 1) "PNG" 注册格式（现代程序偏好，直接 PNG 字节解码）
        let png_fmt = RegisterClipboardFormatW(w!("PNG"));
        if png_fmt != 0
            && IsClipboardFormatAvailable(png_fmt).is_ok()
            && let Ok(h) = GetClipboardData(png_fmt)
            && let Some(pm) = try_png(h).filter(is_valid_pin_pixmap)
        {
            return Ok(pm);
        }

        // 2) CF_DIB（BITMAPINFOHEADER + 像素）
        for format in [CF_DIBV5, CF_DIB] {
            if IsClipboardFormatAvailable(format.0 as u32).is_ok()
                && let Ok(h) = GetClipboardData(format.0 as u32)
                && let Some(pm) = try_dib(h).filter(is_valid_pin_pixmap)
            {
                return Ok(pm);
            }
        }

        // 3) CF_BITMAP（GDI 位图句柄）
        if IsClipboardFormatAvailable(CF_BITMAP.0 as u32).is_ok()
            && let Ok(h) = GetClipboardData(CF_BITMAP.0 as u32)
            && let Some(pm) = try_gdi_bitmap(h).filter(is_valid_pin_pixmap)
        {
            return Ok(pm);
        }

        Err(ReadError::NoImage)
    }
}

/// 锁内临时读取剪贴板数据并计算（数据仅在调用返回前有效，故用闭包而非返回切片；审查 P3-2）。
unsafe fn with_data<T>(h: HANDLE, f: impl FnOnce(&[u8]) -> Option<T>) -> Option<T> {
    unsafe {
        let hg = HGLOBAL(h.0);
        let ptr = GlobalLock(hg);
        if ptr.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(ptr as *const u8, GlobalSize(hg) as usize);
        let out = f(bytes);
        let _ = GlobalUnlock(hg);
        out
    }
}

/// 读取剪贴板复制的全部本地文件与文件夹路径（`CF_HDROP`）：过滤存在项并保序去重。
pub(super) fn read_hdrop_paths() -> Vec<PathBuf> {
    let raw = unsafe {
        if IsClipboardFormatAvailable(CF_HDROP.0 as u32).is_err() {
            return Vec::new();
        }
        let Ok(_clip) = crate::output::clipboard::ClipboardSession::open(None) else {
            return Vec::new();
        };
        GetClipboardData(CF_HDROP.0 as u32)
            .ok()
            .and_then(|h| with_data(h, |bytes| Some(parse_hdrop_paths(bytes))))
            .unwrap_or_default()
    };
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for p in raw {
        if !p.exists() {
            continue;
        }
        let key = p.to_string_lossy().to_ascii_lowercase();
        if seen.insert(key) {
            out.push(p);
        }
    }
    out
}

/// 读取剪贴板复制的图片文件路径（`CF_HDROP`）：返回首个存在的支持格式图片或动图文件。
pub(super) fn read_image_file_path_from_hdrop() -> Option<PathBuf> {
    read_hdrop_paths()
        .into_iter()
        .find(|p| is_supported_image_path(p) && p.is_file())
}

/// 读取剪贴板复制的图片文件（`CF_HDROP`）：取首个存在的支持格式图片文件并解码为 straight RGBA。
#[allow(dead_code)]
pub(super) fn read_image_file_from_hdrop() -> Option<Pixmap> {
    let path = read_image_file_path_from_hdrop()?;
    decode_image_file(&path)
}

/// 读取剪贴板纯文本（`CF_UNICODETEXT`）。
pub(crate) fn read_text() -> Option<String> {
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_err() {
            return None;
        }
        let _clip = crate::output::clipboard::ClipboardSession::open(None).ok()?;
        GetClipboardData(CF_UNICODETEXT.0 as u32)
            .ok()
            .and_then(|h| with_data(h, decode_utf16z))
    }
}

/// 解析 Windows `DROPFILES` 20 字节头与双 NUL 结尾的文件路径列表（无剪贴板依赖，便于单测）。
fn parse_hdrop_paths(bytes: &[u8]) -> Vec<PathBuf> {
    const HEADER_LEN: usize = 20;
    if bytes.len() < HEADER_LEN {
        return Vec::new();
    }
    let p_files = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    let f_wide = i32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    if p_files < HEADER_LEN || p_files >= bytes.len() {
        return Vec::new();
    }
    let rest = &bytes[p_files..];
    let mut out = Vec::new();
    if f_wide != 0 {
        let mut cur = Vec::new();
        for pair in rest.as_chunks::<2>().0 {
            let unit = u16::from_le_bytes([pair[0], pair[1]]);
            if unit == 0 {
                if cur.is_empty() {
                    break;
                }
                out.push(PathBuf::from(OsString::from_wide(&cur)));
                cur.clear();
            } else {
                cur.push(unit);
            }
        }
    } else {
        for part in rest.split(|&b| b == 0) {
            if part.is_empty() {
                break;
            }
            out.push(PathBuf::from(String::from_utf8_lossy(part).into_owned()));
        }
    }
    out
}

pub(super) fn is_supported_image_path(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|ext| {
        matches!(
            ext.to_ascii_lowercase().as_str(),
            "png" | "jpg" | "jpeg" | "webp" | "bmp" | "gif"
        )
    })
}

fn decode_image_file(path: &Path) -> Option<Pixmap> {
    crate::app::shell_menu::load_image_pixmap(path).ok()
}

fn decode_utf16z(bytes: &[u8]) -> Option<String> {
    const MAX_UNITS: usize = 1 << 20;
    let mut units = Vec::new();
    for pair in bytes.as_chunks::<2>().0.iter().take(MAX_UNITS) {
        let u = u16::from_le_bytes([pair[0], pair[1]]);
        if u == 0 {
            break;
        }
        units.push(u);
    }
    if units.is_empty() {
        return None;
    }
    Some(String::from_utf16_lossy(&units))
}

/// PNG 字节解码（"PNG" 注册格式）。
unsafe fn try_png(h: HANDLE) -> Option<Pixmap> {
    unsafe {
        with_data(h, |bytes| {
            super::persist::decode_png(Cursor::new(bytes), false)
                .ok()
                .map(|(pm, _)| pm)
        })
    }
}

/// CF_DIB：解析 BITMAPINFOHEADER + 像素（32/24bpp、BI_RGB、上下行皆支持）。
unsafe fn try_dib(h: HANDLE) -> Option<Pixmap> {
    unsafe {
        with_data(h, |bytes| {
            if bytes.len() < size_of::<BITMAPINFOHEADER>() {
                return None;
            }
            let header: BITMAPINFOHEADER = std::ptr::read_unaligned(bytes.as_ptr() as *const BITMAPINFOHEADER);
            decode_dib(bytes, &header)
        })
    }
}

/// 从 DIB 字节解码为 Pixmap（无剪贴板依赖，便于单测）。
fn decode_dib(bytes: &[u8], header: &BITMAPINFOHEADER) -> Option<Pixmap> {
    let bi_size = header.biSize as usize;
    if bi_size < size_of::<BITMAPINFOHEADER>() || bytes.len() < bi_size + 4 {
        return None;
    }
    let w = header.biWidth.max(0) as u32;
    let h_abs = header.biHeight.unsigned_abs();
    crate::app::shell_menu::validate_image_dimensions(w, h_abs).ok()?;
    if w == 0 || h_abs == 0 || header.biPlanes != 1 {
        return None;
    }
    let top_down = header.biHeight < 0;
    let bpp = header.biBitCount;
    if !matches!(bpp, 32 | 24) {
        return None;
    }
    let mut offset = bi_size;
    let (r_idx, b_idx, explicit_alpha) = if header.biCompression == BI_BITFIELDS.0 {
        if bpp != 32 || (bi_size != 40 && bi_size < 52) {
            return None;
        }
        if bi_size == 40 {
            offset += 12;
        }
        let mask = |n: usize| Some(u32::from_le_bytes(bytes.get(n..n + 4)?.try_into().ok()?));
        let (r, b) = match (mask(40)?, mask(44)?, mask(48)?) {
            (0xff0000, 0xff00, 0xff) => (2, 0),
            (0xff, 0xff00, 0xff0000) => (0, 2),
            _ => return None,
        };
        (r, b, bi_size >= 56 && mask(52)? == 0xff000000)
    } else if header.biCompression == BI_RGB.0 {
        (2, 0, false)
    } else {
        return None;
    };
    offset = offset.checked_add((header.biClrUsed as usize).checked_mul(4)?)?;
    let px_bytes = bpp as usize / 8;
    let row_bytes = align4(w as usize * px_bytes);
    if offset.checked_add(row_bytes.checked_mul(h_abs as usize)?)? > bytes.len() {
        return None; // 长度不符，防越界
    }

    // 透明边距可能覆盖首行，只有整图的 alpha 都为 0 才按无 alpha 的 DIB 读取。
    let use_alpha = explicit_alpha
        || bpp == 32
            && header.biCompression == BI_RGB.0
            && bytes[offset..offset + row_bytes * h_abs as usize]
                .as_chunks::<4>()
                .0
                .iter()
                .any(|p| p[3] != 0);
    let mut pm = Pixmap::new(w, h_abs)?;
    let stride = w as usize * 4;
    for y in 0..h_abs as usize {
        let src_row = if top_down { y } else { h_abs as usize - 1 - y };
        let row = &bytes[offset + src_row * row_bytes..];
        let dst = &mut pm.data_mut()[y * stride..(y + 1) * stride];
        for (i, px) in dst.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let off = i * px_bytes;
            px[0] = row[off + r_idx];
            px[1] = row[off + 1];
            px[2] = row[off + b_idx];
            px[3] = if use_alpha { row[off + 3] } else { 255 };
        }
    }
    Some(pm)
}

/// CF_BITMAP：GDI 位图句柄 → GetDIBits 提取 32bpp 像素。
unsafe fn try_gdi_bitmap(h: HANDLE) -> Option<Pixmap> {
    unsafe {
        let hbmp = HBITMAP(h.0);
        let mut bm = BITMAP::default();
        if GetObjectW(
            HGDIOBJ(hbmp.0),
            size_of::<BITMAP>() as i32,
            Some(&mut bm as *mut _ as *mut core::ffi::c_void),
        ) == 0
        {
            return None;
        }
        let (w, h) = (bm.bmWidth.max(0) as u32, bm.bmHeight.unsigned_abs());
        if w == 0 || h == 0 {
            return None;
        }
        crate::app::shell_menu::validate_image_dimensions(w, h).ok()?;
        let mut pm = Pixmap::new(w, h)?;
        let mem_dc = CreateCompatibleDC(None);
        if mem_dc.0.is_null() {
            return None;
        }
        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            bmiColors: [Default::default()],
        };
        let got = GetDIBits(
            mem_dc,
            hbmp,
            0,
            h,
            Some(pm.data_mut().as_mut_ptr() as *mut core::ffi::c_void),
            &mut bmi,
            DIB_RGB_COLORS,
        );
        let _ = DeleteDC(mem_dc);
        if got == 0 || got as u32 != h {
            return None;
        }
        // GetDIBits 输出 BGRA → RGBA，alpha 无意义置 255
        for px in pm.data_mut().as_chunks_mut::<4>().0 {
            let (b, g, r) = (px[0], px[1], px[2]);
            px[0] = r;
            px[1] = g;
            px[2] = b;
            px[3] = 255;
        }
        Some(pm)
    }
}

fn align4(n: usize) -> usize {
    n.div_ceil(4) * 4
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(w: i32, h: i32, bpp: u16, comp: u32) -> BITMAPINFOHEADER {
        BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: h,
            biPlanes: 1,
            biBitCount: bpp,
            biCompression: comp,
            ..Default::default()
        }
    }

    fn to_bytes(hdr: &BITMAPINFOHEADER) -> Vec<u8> {
        let mut out = vec![0u8; hdr.biSize as usize];
        unsafe {
            std::ptr::copy_nonoverlapping(hdr as *const _ as *const u8, out.as_mut_ptr(), hdr.biSize as usize);
        }
        out
    }

    #[test]
    fn dib_24bpp_bottom_up() {
        // 3x2 24bpp：bottom-up，每行 12 字节（9 像素 + 3 对齐）。
        // 数据序：行0=蓝绿红+pad，行1=红绿蓝+pad；图上首行应为红绿蓝。
        let hdr = header(3, -2, 24, BI_RGB.0);
        let mut bytes = to_bytes(&hdr);
        bytes.extend_from_slice(&[0, 0, 255, 0, 255, 0, 255, 0, 0, 0, 0, 0]); // 行0（图底）：蓝 绿 红
        bytes.extend_from_slice(&[255, 0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0]); // 行1（图顶）：红 绿 蓝
        let pm = decode_dib(&bytes, &hdr).unwrap();
        assert_eq!((pm.width(), pm.height()), (3, 2));
        let d = pm.data();
        assert_eq!(&d[0..4], &[255, 0, 0, 255]); // 首行红
        assert_eq!(&d[4..8], &[0, 255, 0, 255]);
        assert_eq!(&d[8..12], &[0, 0, 255, 255]);
    }

    #[test]
    fn dib_32bpp_alpha_probe() {
        let hdr = header(2, 1, 32, BI_RGB.0);
        let mut bytes = to_bytes(&hdr);
        bytes.extend_from_slice(&[1, 2, 3, 0, 4, 5, 6, 0]); // alpha 全 0 → 不透明
        let pm = decode_dib(&bytes, &hdr).unwrap();
        assert_eq!(&pm.data()[0..4], &[3, 2, 1, 255]);
        assert_eq!(&pm.data()[4..8], &[6, 5, 4, 255]);

        let hdr2 = header(1, 1, 32, BI_RGB.0);
        let mut bytes2 = to_bytes(&hdr2);
        bytes2.extend_from_slice(&[1, 2, 3, 128]); // 有真实 alpha → 保留
        let pm2 = decode_dib(&bytes2, &hdr2).unwrap();
        assert_eq!(&pm2.data()[0..4], &[3, 2, 1, 128]);
    }

    #[test]
    fn dib_24bpp_row_padding() {
        let hdr = header(2, 1, 24, BI_RGB.0);
        let mut bytes = to_bytes(&hdr);
        bytes.extend_from_slice(&[1, 2, 3, 4, 5, 6, 0, 0]); // BGR BGR pad pad
        let pm = decode_dib(&bytes, &hdr).unwrap();
        assert_eq!(&pm.data()[0..4], &[3, 2, 1, 255]);
        assert_eq!(&pm.data()[4..8], &[6, 5, 4, 255]);
    }

    #[test]
    fn dib_truncated_rejected() {
        let hdr = header(100, 100, 32, BI_RGB.0);
        let bytes = vec![0u8; 64];
        assert!(decode_dib(&bytes, &hdr).is_none());
    }

    #[test]
    fn hdrop_parses_utf16_list_and_filters_image_extensions() {
        let mut buf = Vec::new();
        buf.extend_from_slice(&20u32.to_le_bytes()); // pFiles
        buf.extend_from_slice(&0i32.to_le_bytes()); // pt.x
        buf.extend_from_slice(&0i32.to_le_bytes()); // pt.y
        buf.extend_from_slice(&0i32.to_le_bytes()); // fNC
        buf.extend_from_slice(&1i32.to_le_bytes()); // fWide = 1
        for s in [r"C:\tmp\readme.txt", r"C:\tmp\photo.JPG", r"C:\tmp\shot.webp"] {
            for u in s.encode_utf16().chain([0]) {
                buf.extend_from_slice(&u.to_le_bytes());
            }
        }
        buf.extend_from_slice(&0u16.to_le_bytes()); // 双 NUL 终止

        let paths = parse_hdrop_paths(&buf);
        assert_eq!(paths.len(), 3);
        assert!(!is_supported_image_path(&paths[0]));
        assert!(is_supported_image_path(&paths[1]));
        assert!(is_supported_image_path(&paths[2]));
        assert!(parse_hdrop_paths(&[0u8; 10]).is_empty());
    }

    #[test]
    fn decode_utf16z_stops_at_nul() {
        let mut raw = Vec::new();
        for u in "你好 Loupe\0trailing".encode_utf16() {
            raw.extend_from_slice(&u.to_le_bytes());
        }
        assert_eq!(decode_utf16z(&raw).as_deref(), Some("你好 Loupe"));
        assert_eq!(decode_utf16z(&[0, 0]), None);
    }

    #[test]
    fn valid_pin_pixmap_rejects_tiny_junk_and_fully_transparent_images() {
        for (w, h) in [(1, 1), (1, 2), (2, 1), (2, 2)] {
            let mut tiny = Pixmap::new(w, h).unwrap();
            tiny.fill(tiny_skia::Color::from_rgba8(255, 255, 255, 255));
            assert!(!is_valid_pin_pixmap(&tiny), "{w}x{h} 追踪像素应被拦截");
        }

        let mut blank = Pixmap::new(64, 64).unwrap();
        blank.fill(tiny_skia::Color::TRANSPARENT);
        assert!(!is_valid_pin_pixmap(&blank), "全透明图应被拦截");

        let mut icon = Pixmap::new(16, 16).unwrap();
        icon.fill(tiny_skia::Color::from_rgba8(217, 119, 87, 255));
        assert!(is_valid_pin_pixmap(&icon), "正常 16x16 图标应允许贴图");

        let mut strip = Pixmap::new(3, 1).unwrap();
        strip.fill(tiny_skia::Color::from_rgba8(20, 20, 19, 255));
        assert!(is_valid_pin_pixmap(&strip), "3x1 以上非透明图应允许贴图");
    }
}
