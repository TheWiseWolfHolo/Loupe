// SPDX-License-Identifier: GPL-3.0-only
//! 纯 Rust PDF 1.4 导出器（无外部 PDF 依赖）：
//! 支持单页等比导出与长截图自动 A4 分页导出，图像经 JPEG（`/DCTDecode`）嵌入，
//! 生成标准 `/Catalog`、`/Pages`、`/Page`、`/XObject /Image`、`/Contents` 与精确字节偏移 `xref` 表。

use std::fmt::Write as _;
use std::path::Path;

use tiny_skia::Pixmap;

/// 默认 PDF 内嵌 JPEG 压缩质量。
const DEFAULT_PDF_JPEG_QUALITY: u8 = 92;
/// PDF 1.4 单页 MediaBox 边长上限（点，200 英寸）。
const MAX_PAGE_POINTS: f64 = 14_400.0;
/// A4 纸张宽度（点，210mm）。
const A4_WIDTH_PT: f64 = 595.28;
/// A4 纸张高度（点，297mm）。
const A4_HEIGHT_PT: f64 = 841.89;
/// A4 高宽比（297 / 210）。
const A4_ASPECT: f64 = 297.0 / 210.0;

/// 单页绘制数据：页面尺寸、图像绘制框与 JPEG 字节流。
struct PageData {
    page_w: f64,
    page_h: f64,
    draw_w: f64,
    draw_h: f64,
    draw_y: f64,
    img_w: u32,
    img_h: u32,
    jpeg: Vec<u8>,
}

/// 自动选择单页或分页模式保存为 PDF：
/// 普通截图导出单页，长截图（`h > w * 2.5 && h > 2400`）自动按 A4 比例分页。
#[allow(dead_code)]
pub fn save_pdf(pixmap: &Pixmap, path: &Path) -> Result<(), String> {
    save_pdf_with_quality(pixmap, path, DEFAULT_PDF_JPEG_QUALITY)
}

/// 按显式 JPEG 质量保存为 PDF（自动单页 / 长图 A4 分页）。
pub fn save_pdf_with_quality(pixmap: &Pixmap, path: &Path, jpeg_quality: u8) -> Result<(), String> {
    let bytes = encode_pdf(pixmap, jpeg_quality.clamp(1, 100))?;
    super::write_atomic(path, &bytes)
}

/// 单页模式保存为 PDF（按 96 DPI 换算为点尺寸）。
#[allow(dead_code)]
pub fn save_pdf_single(pixmap: &Pixmap, path: &Path, jpeg_quality: u8) -> Result<(), String> {
    let bytes = encode_pdf_single(pixmap, jpeg_quality)?;
    super::write_atomic(path, &bytes)
}

/// 分页模式保存为 PDF：高长图（`h > w * 2.2`）按 A4 比例纵向切片为多页，零像素丢失。
#[allow(dead_code)]
pub fn save_pdf_paginated(pixmap: &Pixmap, path: &Path, jpeg_quality: u8) -> Result<(), String> {
    let bytes = encode_pdf_paginated(pixmap, jpeg_quality)?;
    super::write_atomic(path, &bytes)
}

/// 编码 PDF 字节流（自动模式，供体积预览与文件保存共用）。
pub fn encode_pdf(pixmap: &Pixmap, jpeg_quality: u8) -> Result<Vec<u8>, String> {
    let (w, h) = (pixmap.width(), pixmap.height());
    if (h as f64) > (w as f64) * 2.5 && h > 2400 {
        encode_pdf_paginated(pixmap, jpeg_quality)
    } else {
        encode_pdf_single(pixmap, jpeg_quality)
    }
}

/// 编码单页 PDF 1.4 字节流。
pub fn encode_pdf_single(pixmap: &Pixmap, jpeg_quality: u8) -> Result<Vec<u8>, String> {
    Ok(build_pdf(&[image_page(pixmap, jpeg_quality)?]))
}

/// 按输入顺序将不同尺寸的图片各放在一页。
pub(crate) fn encode_generated_pages(pages: impl Iterator<Item = Result<Pixmap, String>>) -> Result<Vec<u8>, String> {
    let data = pages
        .map(|page| image_page(&page?, DEFAULT_PDF_JPEG_QUALITY))
        .collect::<Result<Vec<_>, _>>()?;
    if data.is_empty() {
        return Err("没有可导出的 PDF 页面".into());
    }
    Ok(build_pdf(&data))
}

pub fn encode_pdf_pages(pixmaps: &[Pixmap]) -> Result<Vec<u8>, String> {
    if pixmaps.is_empty() {
        return Err("没有可导出的 PDF 页面".into());
    }
    let pages = pixmaps
        .iter()
        .map(|image| image_page(image, DEFAULT_PDF_JPEG_QUALITY))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(build_pdf(&pages))
}

fn image_page(pixmap: &Pixmap, jpeg_quality: u8) -> Result<PageData, String> {
    let (w, h) = (pixmap.width(), pixmap.height());
    validate_dimensions(w, h)?;
    let rgb = slice_to_rgb_on_white(pixmap, 0, h);
    let jpeg = encode_rgb_jpeg(&rgb, w, h, jpeg_quality)?;
    let (page_w, page_h) = single_page_points(w, h);
    Ok(PageData {
        page_w,
        page_h,
        draw_w: page_w,
        draw_h: page_h,
        draw_y: 0.0,
        img_w: w,
        img_h: h,
        jpeg,
    })
}

/// 编码多页 A4 PDF 1.4 字节流；高度未达到长图阈值（`h <= w * 2.2`）时退回单页。
pub fn encode_pdf_paginated(pixmap: &Pixmap, jpeg_quality: u8) -> Result<Vec<u8>, String> {
    let (w, h) = (pixmap.width(), pixmap.height());
    if w == 0 || h == 0 {
        return Err("PDF 导出失败：图像尺寸不能为 0".into());
    }
    if (h as f64) <= (w as f64) * 2.2 {
        return encode_pdf_single(pixmap, jpeg_quality);
    }
    if w > u16::MAX as u32 {
        return Err(format!("PDF 导出失败：图像宽度 {w} 超过 JPEG 编码上限"));
    }

    let slice_h = ((w as f64 * A4_ASPECT).round() as u32).clamp(1, u16::MAX as u32);
    let mut pages = Vec::new();
    let mut y = 0u32;
    while y < h {
        let sh = (h - y).min(slice_h);
        let rgb = slice_to_rgb_on_white(pixmap, y, sh);
        let jpeg = encode_rgb_jpeg(&rgb, w, sh, jpeg_quality)?;
        let draw_w = A4_WIDTH_PT;
        let draw_h = (A4_WIDTH_PT * (sh as f64 / w as f64)).min(A4_HEIGHT_PT);
        // PDF 坐标原点在左下角，末页不足整页时贴顶部对齐，避免拉伸变形
        let draw_y = (A4_HEIGHT_PT - draw_h).max(0.0);
        pages.push(PageData {
            page_w: A4_WIDTH_PT,
            page_h: A4_HEIGHT_PT,
            draw_w,
            draw_h,
            draw_y,
            img_w: w,
            img_h: sh,
            jpeg,
        });
        y += sh;
    }
    Ok(build_pdf(&pages))
}

/// 校验单张 JPEG 切片的像素尺寸。
fn validate_dimensions(w: u32, h: u32) -> Result<(), String> {
    if w == 0 || h == 0 {
        return Err("PDF 导出失败：图像尺寸不能为 0".into());
    }
    if w > u16::MAX as u32 || h > u16::MAX as u32 {
        return Err(format!("PDF 导出失败：单页尺寸 {w}x{h} 超过 JPEG 上限"));
    }
    Ok(())
}

/// 按 96 DPI 换算为 PDF 点（72 pt/in），超出规范上限时等比缩放。
fn single_page_points(w: u32, h: u32) -> (f64, f64) {
    let mut pw = (w as f64 * 72.0 / 96.0).max(1.0);
    let mut ph = (h as f64 * 72.0 / 96.0).max(1.0);
    let max_dim = pw.max(ph);
    if max_dim > MAX_PAGE_POINTS {
        let scale = MAX_PAGE_POINTS / max_dim;
        pw = (pw * scale).max(1.0);
        ph = (ph * scale).max(1.0);
    }
    (pw, ph)
}

/// 将 `Pixmap` 的指定行区间合成到纯白背景上并转为紧致 RGB 字节缓冲。
/// 输入与 PNG、WebP、JPEG 共用直通 RGBA。
fn slice_to_rgb_on_white(pixmap: &Pixmap, y0: u32, sh: u32) -> Vec<u8> {
    let stride = pixmap.width() as usize * 4;
    super::straight_rgba_to_white_rgb(&pixmap.data()[y0 as usize * stride..(y0 + sh) as usize * stride])
}

/// 将 RGB 缓冲编码为标准 JPEG（供 `/DCTDecode` 嵌入）。
fn encode_rgb_jpeg(rgb: &[u8], w: u32, h: u32, quality: u8) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let enc = jpeg_encoder::Encoder::new(&mut out, quality.clamp(1, 100));
    enc.encode(rgb, w as u16, h as u16, jpeg_encoder::ColorType::Rgb)
        .map_err(|e| format!("PDF JPEG 编码失败：{e}"))?;
    Ok(out)
}

/// 组装完整 PDF 1.4 字节流并计算每个对象的精确 `xref` 偏移。
fn build_pdf(pages: &[PageData]) -> Vec<u8> {
    let total_objs = 3 + pages.len() * 3;
    let mut offsets = vec![0usize; total_objs];
    let est_size: usize = pages.iter().map(|p| p.jpeg.len() + 512).sum::<usize>() + 512;
    let mut out = Vec::with_capacity(est_size);

    // PDF 1.4 文件头与二进制标记注释
    out.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");

    // 1 0 obj：Catalog
    offsets[1] = out.len();
    out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");

    // 2 0 obj：Pages
    offsets[2] = out.len();
    let mut kids = String::new();
    for i in 0..pages.len() {
        let page_id = 3 + i * 3;
        if i > 0 {
            kids.push(' ');
        }
        let _ = write!(kids, "{page_id} 0 R");
    }
    let pages_obj = format!(
        "2 0 obj\n<< /Type /Pages /Kids [{kids}] /Count {} >>\nendobj\n",
        pages.len()
    );
    out.extend_from_slice(pages_obj.as_bytes());

    // 每页包含 Page、Image XObject、Contents 三个连续对象
    for (i, page) in pages.iter().enumerate() {
        let page_id = 3 + i * 3;
        let img_id = 4 + i * 3;
        let content_id = 5 + i * 3;

        // Page 对象
        offsets[page_id] = out.len();
        let page_obj = format!(
            "{page_id} 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {:.2} {:.2}] /Resources << /XObject << /Im0 {img_id} 0 R >> >> /Contents {content_id} 0 R >>\nendobj\n",
            page.page_w, page.page_h
        );
        out.extend_from_slice(page_obj.as_bytes());

        // Image XObject
        offsets[img_id] = out.len();
        let img_header = format!(
            "{img_id} 0 obj\n<< /Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>\nstream\n",
            page.img_w,
            page.img_h,
            page.jpeg.len()
        );
        out.extend_from_slice(img_header.as_bytes());
        out.extend_from_slice(&page.jpeg);
        out.extend_from_slice(b"\nendstream\nendobj\n");

        // Contents 绘制流
        offsets[content_id] = out.len();
        let stream = format!(
            "q\n{:.2} 0 0 {:.2} 0 {:.2} cm\n/Im0 Do\nQ\n",
            page.draw_w, page.draw_h, page.draw_y
        );
        let content_obj = format!(
            "{content_id} 0 obj\n<< /Length {} >>\nstream\n{stream}endstream\nendobj\n",
            stream.len()
        );
        out.extend_from_slice(content_obj.as_bytes());
    }

    // 交叉引用表（PDF 1.4 规范要求每条记录严格 20 字节）
    let xref_offset = out.len();
    let mut xref = format!("xref\n0 {total_objs}\n0000000000 65535 f \n");
    for &off in &offsets[1..total_objs] {
        let _ = writeln!(xref, "{off:010} 00000 n ");
    }
    out.extend_from_slice(xref.as_bytes());

    // Trailer 与 EOF
    let trailer = format!("trailer\n<< /Size {total_objs} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n");
    out.extend_from_slice(trailer.as_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 解析并严格校验 PDF 的 `startxref`、`xref` 20 字节条目与每个对象的精确字节偏移。
    fn assert_valid_pdf_structure(bytes: &[u8], expected_pages: usize) {
        assert!(bytes.starts_with(b"%PDF-1.4\n"), "应以 %PDF-1.4 头开头");
        assert!(bytes.ends_with(b"%%EOF\n"), "应以 %%EOF 结尾");

        let text = String::from_utf8_lossy(bytes);
        assert!(text.contains("/Type /Catalog"), "缺少 /Catalog");
        assert!(text.contains("/Type /Pages"), "缺少 /Pages");
        assert!(text.contains("/Filter /DCTDecode"), "缺少 /DCTDecode 图像流");
        assert!(
            text.contains(&format!("/Count {expected_pages}")),
            "页数不符：期望 {expected_pages}"
        );

        let startxref_pos = bytes
            .windows(b"startxref\n".len())
            .rposition(|w| w == b"startxref\n")
            .expect("缺少 startxref");
        let after = &bytes[startxref_pos + b"startxref\n".len()..];
        let eol = after.iter().position(|&b| b == b'\n').expect("startxref 后应换行");
        let xref_offset: usize = std::str::from_utf8(&after[..eol])
            .expect("xref 偏移应为 UTF-8 数字")
            .trim()
            .parse()
            .expect("xref 偏移应可解析");

        assert!(
            bytes[xref_offset..].starts_with(b"xref\n"),
            "startxref 偏移 {xref_offset} 处应指向 xref"
        );

        let xref_section = &bytes[xref_offset..startxref_pos];
        let mut lines = xref_section.split_inclusive(|&b| b == b'\n');
        assert_eq!(lines.next(), Some(&b"xref\n"[..]));
        let range_line = std::str::from_utf8(lines.next().unwrap()).unwrap().trim();
        let total_objs = 3 + expected_pages * 3;
        assert_eq!(range_line, format!("0 {total_objs}"));

        // 0 号自由条目
        let free = lines.next().unwrap();
        assert_eq!(free.len(), 20, "xref 自由条目必须严格 20 字节");
        assert_eq!(free, b"0000000000 65535 f \n");

        // 逐个校验 1..total_objs 的精确偏移
        for obj_id in 1..total_objs {
            let entry = lines.next().expect("xref 条目数量不足");
            assert_eq!(entry.len(), 20, "xref 条目 {obj_id} 必须严格 20 字节");
            let entry_str = std::str::from_utf8(entry).unwrap();
            let offset: usize = entry_str[..10].parse().unwrap();
            let expected_head = format!("{obj_id} 0 obj\n");
            assert!(
                bytes[offset..].starts_with(expected_head.as_bytes()),
                "对象 {obj_id} 偏移 {offset} 未指向 {expected_head:?}"
            );
        }
    }

    #[test]
    fn single_page_pdf_has_valid_header_dct_and_exact_xref() {
        let mut pm = Pixmap::new(320, 200).unwrap();
        pm.fill(tiny_skia::Color::from_rgba8(40, 120, 220, 255));
        let pdf = encode_pdf_single(&pm, 90).expect("单页 PDF 编码应成功");
        assert_valid_pdf_structure(&pdf, 1);

        let text = String::from_utf8_lossy(&pdf);
        // 320 * 72 / 96 = 240.00, 200 * 72 / 96 = 150.00
        assert!(
            text.contains("/MediaBox [0 0 240.00 150.00]"),
            "单页尺寸应按 96 DPI 换算"
        );
    }

    #[test]
    fn tall_longshot_auto_paginates_with_zero_pixel_loss() {
        let mut pm = Pixmap::new(400, 3000).unwrap();
        pm.fill(tiny_skia::Color::from_rgba8(245, 244, 240, 255));
        let pdf = encode_pdf(&pm, 85).expect("长图自动分页 PDF 编码应成功");
        // slice_h = round(400 * 297 / 210) = 566 -> ceil(3000 / 566) = 6 页
        assert_valid_pdf_structure(&pdf, 6);

        // 统计所有 Image XObject 的 /Height 之和，确认等于原图高度 3000（零像素丢失）
        let text = String::from_utf8_lossy(&pdf);
        let total_height: u32 = text
            .split("/Height ")
            .skip(1)
            .map(|part| part.split_whitespace().next().unwrap().parse::<u32>().unwrap())
            .sum();
        assert_eq!(total_height, 3000, "分页切片总高度必须严格等于原图高度");
    }

    #[test]
    fn individual_images_produce_one_page_each_in_order() {
        let images = [Pixmap::new(64, 48).unwrap(), Pixmap::new(48, 64).unwrap()];
        let bytes = encode_pdf_pages(&images).unwrap();
        assert_valid_pdf_structure(&bytes, 2);
        let text = String::from_utf8_lossy(&bytes);
        let landscape = text.find("/MediaBox [0 0 48.00 36.00]").unwrap();
        let portrait = text.find("/MediaBox [0 0 36.00 48.00]").unwrap();
        assert!(landscape < portrait);
        assert!(encode_pdf_pages(&[]).is_err());
    }

    #[test]
    fn save_pdf_writes_file_to_disk() {
        let mut pm = Pixmap::new(64, 64).unwrap();
        pm.fill(tiny_skia::Color::from_rgba8(200, 80, 60, 128));
        let path = std::env::temp_dir().join("loupe-pdf-test.pdf");
        save_pdf(&pm, &path).expect("save_pdf 应成功写盘");
        let bytes = std::fs::read(&path).expect("应能读回 PDF 文件");
        let _ = std::fs::remove_file(&path);
        assert_valid_pdf_structure(&bytes, 1);
    }
}
