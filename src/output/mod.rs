// SPDX-License-Identifier: GPL-3.0-only
//! 输出：剪贴板 `CF_DIB` + `PNG` 格式、PNG/JPEG 文件保存。
//! 编码调用方负责放到后台线程执行。
//! 快速保存（模板渲染 + 同名策略）在 `quick`。

pub(crate) mod atomic;
pub(crate) use atomic::write_atomic;
pub mod clipboard;
pub mod history;
pub mod pdf;
pub mod quick;
pub mod recent;

/// 标准 RFC 4648 Base64 编码，供 Markdown 图片和 MCP 响应使用。
pub fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

// 文本与文件剪贴板实现在 `clipboard`，这里保留原有调用路径
#[allow(unused_imports)]
pub use clipboard::{copy_files_to_clipboard, copy_text_to_clipboard, read_text_from_clipboard};

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};

/// 运行时默认 JPEG 导出画质（与 `Config::default().jpeg_quality` 保持一致）。
static DEFAULT_JPEG_QUALITY: AtomicU8 = AtomicU8::new(92);

/// 同步配置中的 JPEG 导出画质（1..=100），供默认保存路径使用。
pub fn set_default_jpeg_quality(quality: u8) {
    DEFAULT_JPEG_QUALITY.store(quality.clamp(1, 100), Ordering::Release);
}

/// 读取当前运行时默认 JPEG 导出画质（1..=100）。
pub fn default_jpeg_quality() -> u8 {
    DEFAULT_JPEG_QUALITY.load(Ordering::Acquire).clamp(1, 100)
}

use tiny_skia::Pixmap;
/// 图片复制在准备好两种格式后才打开系统剪贴板。
pub fn copy_to_clipboard(pixmap: &Pixmap) -> Result<(), String> {
    clipboard::CopyTicket::begin(false).image(pixmap, None)
}

/// 导出编码格式（用于实时画质与文件体积估算预览）。
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Png,
    Jpeg,
    Webp,
    Pdf,
}

/// 将像素按指定格式与质量编码为内存字节流（用于导出质量与体积实时预览）。
#[allow(dead_code)]
pub fn encode_bytes(pixmap: &Pixmap, fmt: ExportFormat, quality: u8) -> Result<Vec<u8>, String> {
    match fmt {
        ExportFormat::Png => encode_png(pixmap),
        ExportFormat::Jpeg => encode_jpeg(pixmap, quality),
        ExportFormat::Webp => encode_webp(pixmap),
        ExportFormat::Pdf => pdf::encode_pdf(pixmap, quality),
    }
}

/// 保存像素为 PNG/JPEG/WebP/PDF（按扩展名决定格式，JPEG 使用当前配置画质）。
/// 扩展名缺失或不受支持时报错：对话框允许手输文件名，静默按 PNG 写出会得到
/// 内容与扩展名不符的文件。
pub fn save_file(pixmap: &Pixmap, path: &Path) -> Result<(), String> {
    save_file_with_quality(pixmap, path, default_jpeg_quality())
}

/// 按显式 JPEG 画质（1..=100）保存像素为 PNG/JPEG/WebP/PDF。
pub fn save_file_with_quality(pixmap: &Pixmap, path: &Path, jpeg_quality: u8) -> Result<(), String> {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => save_png(pixmap, path),
        Some("jpg") | Some("jpeg") => save_jpeg_with_quality(pixmap, path, jpeg_quality),
        Some("webp") => save_webp(pixmap, path),
        Some("pdf") => pdf::save_pdf_with_quality(pixmap, path, jpeg_quality),
        other => Err(format!(
            "不支持的图片格式：{}（请用 .png / .jpg / .webp / .pdf）",
            other.unwrap_or("（无扩展名）")
        )),
    }
}

/// 保存 PNG（快速压缩）。
pub fn save_png(pixmap: &Pixmap, path: &Path) -> Result<(), String> {
    let bytes = encode_png(pixmap)?;
    write_atomic(path, &bytes)
}

/// 保存 JPEG（使用已同步的配置画质，默认 92）。
pub fn save_jpeg(pixmap: &Pixmap, path: &Path) -> Result<(), String> {
    save_jpeg_with_quality(pixmap, path, default_jpeg_quality())
}

/// 按指定质量（自动钳制到 `1..=100`）保存 JPEG 文件。
pub fn save_jpeg_with_quality(pixmap: &Pixmap, path: &Path, quality: u8) -> Result<(), String> {
    save_jpeg_quality(pixmap, path, quality.clamp(1, 100))
}

/// 按指定质量（1..=100）保存 JPEG 文件。
pub fn save_jpeg_quality(pixmap: &Pixmap, path: &Path, quality: u8) -> Result<(), String> {
    let bytes = encode_jpeg(pixmap, quality.clamp(1, 100))?;
    write_atomic(path, &bytes)
}

/// 默认保存目录：`%USERPROFILE%\Pictures\Loupe`。
pub fn default_save_dir() -> PathBuf {
    let home = std::env::var("USERPROFILE").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join("Pictures").join(crate::brand::SAVE_DIR_NAME)
}

/// 生成时间戳文件名，如 `loupe-20240101-120000.png`。
pub fn timestamped_filename(ext: &str) -> String {
    use windows::Win32::System::SystemInformation::GetLocalTime;
    let st = unsafe { GetLocalTime() };
    format!(
        "{}-{:04}{:02}{:02}-{:02}{:02}{:02}.{ext}",
        crate::brand::FILE_PREFIX,
        st.wYear,
        st.wMonth,
        st.wDay,
        st.wHour,
        st.wMinute,
        st.wSecond
    )
}

/// 保存 WebP（无损 VP8L）：纯 Rust 编码（image-webp），无 C 依赖。
pub fn save_webp(pixmap: &Pixmap, path: &Path) -> Result<(), String> {
    let out = encode_webp(pixmap)?;
    write_atomic(path, &out)
}

/// 按命名模板生成基础文件名（不含扩展名）：
/// 保存对话框用它预填文件名，扩展名由对话框按所选格式补上。
pub fn base_name(style: crate::settings::NameStyle) -> String {
    use crate::settings::NameStyle;
    use windows::Win32::System::SystemInformation::GetLocalTime;
    match style {
        // Unix 毫秒：同一秒内连续保存两次也不重名
        NameStyle::Timestamp => std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis().to_string())
            .unwrap_or_default(),
        NameStyle::DateTime | NameStyle::Date => {
            let st = unsafe { GetLocalTime() };
            let (y, mo, d) = (st.wYear, st.wMonth, st.wDay);
            if let NameStyle::Date = style {
                format!("{}-{y:04}{mo:02}{d:02}", crate::brand::FILE_PREFIX)
            } else {
                let (h, mi, s) = (st.wHour, st.wMinute, st.wSecond);
                format!("{}-{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}", crate::brand::FILE_PREFIX)
            }
        }
    }
}

/// RGBA → BGRA（就地语义复制出新缓冲）。
pub fn rgba_to_bgra(rgba: &[u8]) -> Vec<u8> {
    let mut bgra = Vec::with_capacity(rgba.len());
    for px in rgba.as_chunks::<4>().0 {
        bgra.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
    }
    bgra
}

/// 将 straight RGBA 按白底合成并转为不透明 BGRA（供 `CF_DIB` 兼容旧应用使用）。
#[cfg(test)]
fn rgba_to_dib_bgra_white_matte(rgba: &[u8]) -> Vec<u8> {
    rgba.as_chunks::<4>().0.iter().flat_map(|p| dib_pixel(*p)).collect()
}

fn white_rgb([r, g, b, a]: [u8; 4]) -> [u8; 3] {
    if a == 255 {
        return [r, g, b];
    }
    let a = u32::from(a);
    [r, g, b].map(|v| ((u32::from(v) * a + 255 * (255 - a) + 127) / 255) as u8)
}

fn dib_pixel(pixel: [u8; 4]) -> [u8; 4] {
    let [r, g, b] = white_rgb(pixel);
    [b, g, r, 255]
}

fn straight_rgba_to_white_rgb(rgba: &[u8]) -> Vec<u8> {
    rgba.as_chunks::<4>().0.iter().flat_map(|p| white_rgb(*p)).collect()
}

/// 编码 JPEG（将 straight RGBA 抗锯齿合成到纯白底后按 RGB 编码）。
fn encode_jpeg(pixmap: &Pixmap, quality: u8) -> Result<Vec<u8>, String> {
    let (w, h) = (pixmap.width(), pixmap.height());
    if w == 0 || h == 0 || w > u16::MAX as u32 || h > u16::MAX as u32 {
        return Err(format!("JPEG 尺寸越界：{w}x{h}"));
    }
    let rgb = straight_rgba_to_white_rgb(pixmap.data());
    let mut out = Vec::new();
    let enc = jpeg_encoder::Encoder::new(&mut out, quality.clamp(1, 100));
    enc.encode(&rgb, w as u16, h as u16, jpeg_encoder::ColorType::Rgb)
        .map_err(|e| format!("JPEG 编码失败：{e}"))?;
    Ok(out)
}

/// 编码 WebP（无损 VP8L）。
fn encode_webp(pixmap: &Pixmap) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    image_webp::WebPEncoder::new(&mut out)
        .encode(
            pixmap.data(),
            pixmap.width(),
            pixmap.height(),
            image_webp::ColorType::Rgba8,
        )
        .map_err(|e| format!("WebP 编码失败：{e}"))?;
    Ok(out)
}

/// 编码 PNG（快速压缩）。
pub(crate) fn encode_png(pixmap: &Pixmap) -> Result<Vec<u8>, String> {
    encode_png_with_metadata(pixmap, None)
}

pub(crate) fn encode_png_with_metadata(pixmap: &Pixmap, meta: Option<(&str, String)>) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, pixmap.width(), pixmap.height());
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        if let Some((key, text)) = meta {
            enc.add_itxt_chunk(key.to_owned(), text).map_err(|e| e.to_string())?;
        }
        let mut writer = enc.write_header().map_err(|e| e.to_string())?;
        writer.write_image_data(pixmap.data()).map_err(|e| e.to_string())?;
        writer.finish().map_err(|e| e.to_string())?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_roundtrip() {
        // 与文本剪贴板用例共用一把锁（回归：并行时互相把 HGLOBAL 弄成悬野指针会坏堆）
        let _guard = clipboard::test_lock();
        let pixmap = Pixmap::new(8, 8).unwrap();
        match copy_to_clipboard(&pixmap) {
            Ok(()) => println!("clipboard ok"),
            Err(e) => println!("clipboard err: {e}"),
        }
    }

    /// 文本剪贴板：编码为 UTF-16 且以 NUL 结尾；写入失败只打印（
    /// 剪贴板可能与其它测试/程序竞争，不在这里做强断言）。
    // 注：文本剪贴板的用例已随实现搬到 `output::clipboard`。
    /// WebP 无损编码：输出应是合法的 RIFF/WEBP 容器。
    #[test]
    fn webp_encode_produces_riff_container() {
        let mut pixmap = Pixmap::new(16, 16).unwrap();
        pixmap.fill(tiny_skia::Color::from_rgba8(200, 30, 30, 255));
        let mut out = Vec::new();
        image_webp::WebPEncoder::new(&mut out)
            .encode(pixmap.data(), 16, 16, image_webp::ColorType::Rgba8)
            .expect("WebP 编码应成功");
        assert!(out.len() > 20, "WebP 输出不应为空：{}", out.len());
        assert_eq!(&out[0..4], b"RIFF");
        assert_eq!(&out[8..12], b"WEBP");
    }

    /// 命名模板：三种模板格式正确，时间戳为 13 位 Unix 毫秒。
    #[test]
    fn base_name_matches_templates() {
        use crate::settings::NameStyle;
        let dt = base_name(NameStyle::DateTime);
        assert!(dt.starts_with("loupe-"), "{dt}");
        assert_eq!(dt.len(), "loupe-20241231-235959".len(), "{dt}");
        // Unix 毫秒：纯数字、13 位（当前纪元）、且单调递增
        let ts = base_name(NameStyle::Timestamp);
        assert!(ts.chars().all(|c| c.is_ascii_digit()), "时间戳应为纯数字：{ts}");
        assert_eq!(ts.len(), 13, "时间戳应为 13 位毫秒：{ts}");
        assert!(base_name(NameStyle::Timestamp) >= ts, "时间戳不应倒退");
        let d = base_name(NameStyle::Date);
        assert!(d.starts_with("loupe-"), "{d}");
        assert_eq!(d.len(), "loupe-20241231".len(), "{d}");
    }

    /// save_file 只接受四种扩展名：其余报错，避免内容与扩展名不符。
    #[test]
    fn save_file_dispatches_by_extension() {
        let pixmap = Pixmap::new(4, 4).unwrap();
        let dir = std::env::temp_dir();
        for bad in ["t.bmp", "t", "t.gif"] {
            assert!(save_file(&pixmap, &dir.join(bad)).is_err(), "{bad} 应被拒绝");
        }
        for name in ["out.png", "out.jpg", "out.webp", "out.pdf"] {
            let path = dir.join(format!("loupe-test-{name}"));
            let r = save_file(&pixmap, &path);
            assert!(r.is_ok(), "{name} 应写入成功：{r:?}");
            let _ = std::fs::remove_file(&path);
        }
    }

    /// encode_bytes 覆盖 PNG/JPEG/WebP/PDF 四种格式，且 JPEG 质量调节直接影响输出体积。
    #[test]
    fn encode_bytes_supports_all_formats_and_quality() {
        let mut pm = Pixmap::new(64, 64).unwrap();
        let data = pm.data_mut();
        for y in 0..64u32 {
            for x in 0..64u32 {
                let off = ((y * 64 + x) * 4) as usize;
                data[off] = ((x * 7 + y * 3) % 256) as u8;
                data[off + 1] = (((x * 5) ^ (y * 11)) % 256) as u8;
                data[off + 2] = ((y * 13 + x) % 256) as u8;
                data[off + 3] = 255;
            }
        }

        let png = encode_bytes(&pm, ExportFormat::Png, 90).unwrap();
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));

        let jpg_lo = encode_bytes(&pm, ExportFormat::Jpeg, 30).unwrap();
        let jpg_hi = encode_bytes(&pm, ExportFormat::Jpeg, 95).unwrap();
        assert!(jpg_lo.starts_with(&[0xFF, 0xD8]));
        assert!(jpg_hi.starts_with(&[0xFF, 0xD8]));
        assert!(
            jpg_lo.len() < jpg_hi.len(),
            "低质量 JPEG 体积应小于高质量：lo={} hi={}",
            jpg_lo.len(),
            jpg_hi.len()
        );

        let webp = encode_bytes(&pm, ExportFormat::Webp, 90).unwrap();
        assert_eq!(&webp[0..4], b"RIFF");
        assert_eq!(&webp[8..12], b"WEBP");

        let pdf = encode_bytes(&pm, ExportFormat::Pdf, 85).unwrap();
        assert!(pdf.starts_with(b"%PDF-1.4\n"));
    }

    /// `save_jpeg_with_quality` 质量 40 与 95 均写出合法 JPEG 且体积明显区分；越界值安全钳制。
    #[test]
    fn save_jpeg_with_quality_distinguishes_40_and_95() {
        let mut pm = Pixmap::new(96, 96).unwrap();
        let data = pm.data_mut();
        for y in 0..96u32 {
            for x in 0..96u32 {
                let off = ((y * 96 + x) * 4) as usize;
                data[off] = ((x * 13 + y * 5) % 256) as u8;
                data[off + 1] = (((x * 17) ^ (y * 19)) % 256) as u8;
                data[off + 2] = ((y * 23 + x * 3) % 256) as u8;
                data[off + 3] = 255;
            }
        }
        let dir = std::env::temp_dir().join(format!("loupe-jpeg-q-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p40 = dir.join("q40.jpg");
        let p95 = dir.join("q95.jpg");
        let p_clamp_lo = dir.join("q0.jpg");
        let p_clamp_hi = dir.join("q200.jpg");

        save_jpeg_with_quality(&pm, &p40, 40).expect("q=40 应保存成功");
        save_jpeg_with_quality(&pm, &p95, 95).expect("q=95 应保存成功");
        save_file_with_quality(&pm, &p_clamp_lo, 0).expect("q=0 应钳制到 1 并保存成功");
        save_file_with_quality(&pm, &p_clamp_hi, 200).expect("q=200 应钳制到 100 并保存成功");

        let b40 = std::fs::read(&p40).unwrap();
        let b95 = std::fs::read(&p95).unwrap();
        let blo = std::fs::read(&p_clamp_lo).unwrap();
        let bhi = std::fs::read(&p_clamp_hi).unwrap();
        for bytes in [&b40, &b95, &blo, &bhi] {
            assert!(bytes.starts_with(&[0xFF, 0xD8]), "JPEG 应以 SOI 开头");
            assert!(bytes.ends_with(&[0xFF, 0xD9]), "JPEG 应以 EOI 结尾");
        }
        assert!(
            b40.len() < b95.len(),
            "q=40 体积应显著小于 q=95：q40={} q95={}",
            b40.len(),
            b95.len()
        );
        assert!(blo.len() < bhi.len(), "钳制后的最小/最大质量应拉开体积差距");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn straight_rgba_white_matte_blends_aa_edges_without_blowout() {
        let rgba = [
            200, 100, 50, 255, // 全不透明
            0, 0, 0, 0, // 全透明
            200, 0, 0, 128, // 50% 直通红
        ];
        let rgb = straight_rgba_to_white_rgb(&rgba);
        assert_eq!(&rgb[0..3], &[200, 100, 50]);
        assert_eq!(&rgb[3..6], &[255, 255, 255]);
        // 正确混合：(200*128 + 255*127 + 127) / 255 = 227，而非错误的 200+127=255
        assert_eq!(&rgb[6..9], &[227, 127, 127]);

        let dib = rgba_to_dib_bgra_white_matte(&rgba);
        assert_eq!(&dib[0..4], &[50, 100, 200, 255]);
        assert_eq!(&dib[4..8], &[255, 255, 255, 255]);
        assert_eq!(&dib[8..12], &[127, 127, 227, 255]);
    }
}
