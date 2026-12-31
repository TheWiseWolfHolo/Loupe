// SPDX-License-Identifier: GPL-3.0-only
//! 抓屏：一次性抓取全部虚拟屏幕（含负坐标/混合 DPI 布局）。
//!
//! HDR 桌面下走 DXGI Desktop Duplication 取 FP16 帧再色调映射（`hdr`）；
//! 纯 SDR 环境仍用 `BitBlt`（`CAPTUREBLT`），更快且行为已验证。
//! 两条路径输出同为 BGRA→RGBA 后的像素数据，供 tiny-skia 使用。

mod hdr;
pub(crate) mod hdr_display;
pub mod protected;
mod region;
mod tonemap;

pub use region::RegionCapture;

use std::mem::size_of;
use std::ptr::null_mut;

use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, GdiFlush, GetDC, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

/// 一次抓屏结果：整个虚拟屏幕的像素与原点。
pub struct CapturedScreen {
    /// 虚拟屏幕宽度（像素）。
    pub width: u32,
    /// 虚拟屏幕高度（像素）。
    pub height: u32,
    /// 虚拟屏幕左上角物理坐标 X（可为负，多显示器负坐标布局）。
    pub origin_x: i32,
    /// 虚拟屏幕左上角物理坐标 Y。
    pub origin_y: i32,
    /// RGBA 像素（供 tiny-skia），长度 width * height * 4。
    pub rgba: Vec<u8>,
}

/// 逐像素交换，无需假设字节切片具有 u32 对齐。
fn swap_rb(buf: &mut [u8]) {
    for pixel in buf.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
}

fn swap_rb_parallel(buf: &mut [u8]) {
    let n = buf.len() / 4;
    let workers = if buf.len() >= 1 << 20 {
        std::thread::available_parallelism()
            .map(|v| v.get())
            .unwrap_or(4)
            .clamp(1, 8)
    } else {
        1
    };
    if workers <= 1 {
        swap_rb(buf);
        return;
    }
    let chunk = n.div_ceil(workers) * 4;
    std::thread::scope(|s| {
        let mut parts = buf.chunks_mut(chunk);
        let first = parts.next();
        for part in parts {
            s.spawn(move || swap_rb(part));
        }
        if let Some(first) = first {
            swap_rb(first);
        }
    });
}

/// 抓取屏幕指定区域（长截图逐帧采集视口用）。
/// 屏幕坐标为物理像素；区域越界部分自动裁切（BitBlt 源在屏幕外返回黑像素）。
///
/// HDR 模式下走 DDA + 色调映射（否则长截图同样会过曝），纯 SDR 仍用 BitBlt。
pub fn capture_region(x: i32, y: i32, w: u32, h: u32) -> Result<CapturedScreen, String> {
    if w == 0 || h == 0 {
        return Err("区域尺寸为 0，无法抓屏".into());
    }
    if let Some(result) = hdr::capture_region(x, y, w, h) {
        return result;
    }
    // 长截图不需要 CAPTUREBLT：抓取普通窗口内容即可（分层窗口内容由目标页面自绘）。
    capture_region_bitblt(x, y, w, h, false)
}

/// 一次性抓取桌面区域，包含分层窗口并兼容跨显示器的混合 HDR 布局。
pub(crate) fn capture_desktop_region(x: i32, y: i32, w: u32, h: u32) -> Result<CapturedScreen, String> {
    let Some(screen) = hdr::capture_desktop_region(x, y, w, h) else {
        return capture_region_bitblt(x, y, w, h, true);
    };
    screen
}

/// GDI `BitBlt` 抓取指定区域。
///
/// `captureblt` 为 `true` 时带 `CAPTUREBLT`（把分层窗口一并抓入，整屏截图用）；
/// 长截图逐帧采集用 `false`（更快，且不需要额外的合成层）。
fn capture_region_bitblt(x: i32, y: i32, w: u32, h: u32, captureblt: bool) -> Result<CapturedScreen, String> {
    let mut rgba = capture_region_bgra(x, y, w, h, captureblt)?;
    swap_rb_parallel(&mut rgba);
    Ok(CapturedScreen {
        width: w,
        height: h,
        origin_x: x,
        origin_y: y,
        rgba,
    })
}

/// 只冻结并复制顶向下的 GDI 像素。步骤记录在钩子线程使用此入口，颜色转换留给工作线程。
pub(crate) fn capture_region_bgra(x: i32, y: i32, w: u32, h: u32, captureblt: bool) -> Result<Vec<u8>, String> {
    if w == 0 || h == 0 || w > i32::MAX as u32 || h > i32::MAX as u32 {
        return Err("抓屏区域尺寸无效".into());
    }
    let len = w
        .checked_mul(h)
        .and_then(|n| n.checked_mul(4))
        .ok_or("抓屏区域尺寸溢出")? as usize;
    unsafe {
        let hdc_screen = GetDC(None);
        if hdc_screen.0.is_null() {
            return Err("GetDC 失败".into());
        }
        let hdc_mem = CreateCompatibleDC(None);
        if hdc_mem.0.is_null() {
            let _ = ReleaseDC(None, hdc_screen);
            return Err("CreateCompatibleDC 失败".into());
        }

        let bmi = BITMAPINFO {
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
        let mut bits: *mut core::ffi::c_void = null_mut();
        let hbmp = match CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(hbmp) => hbmp,
            Err(e) => {
                let _ = DeleteDC(hdc_mem);
                let _ = ReleaseDC(None, hdc_screen);
                return Err(format!("CreateDIBSection 失败：{e}"));
            }
        };

        let previous = SelectObject(hdc_mem, hbmp.into());
        let rop = if captureblt { SRCCOPY | CAPTUREBLT } else { SRCCOPY };
        if previous.0.is_null()
            || bits.is_null()
            || BitBlt(hdc_mem, 0, 0, w as i32, h as i32, Some(hdc_screen), x, y, rop).is_err()
            || !GdiFlush().as_bool()
        {
            let _ = SelectObject(hdc_mem, previous);
            let _ = DeleteObject(hbmp.into());
            let _ = DeleteDC(hdc_mem);
            let _ = ReleaseDC(None, hdc_screen);
            return Err("BitBlt 失败".into());
        }

        // BI_RGB 的第四字节没有透明度语义，桌面合成内容应始终不透明。
        let mut pixels = std::slice::from_raw_parts(bits as *const u8, len).to_vec();
        for p in pixels.as_chunks_mut::<4>().0 {
            p[3] = 255;
        }

        let _ = SelectObject(hdc_mem, previous);
        let _ = DeleteObject(hbmp.into());
        let _ = DeleteDC(hdc_mem);
        let _ = ReleaseDC(None, hdc_screen);

        Ok(pixels)
    }
}

/// 抓取整个虚拟屏幕（一次，冻结画面）。
///
/// 有显示器处于 HDR 模式时走 DDA + 色调映射，否则走 GDI `BitBlt`。
pub fn capture_virtual_screen() -> Result<CapturedScreen, String> {
    // HDR 路径返回 None 表示无需介入（纯 SDR 环境），继续走下面的 BitBlt。
    if let Some(result) = hdr::capture_virtual_screen() {
        return result;
    }
    capture_virtual_screen_bitblt()
}

/// GDI `BitBlt` 抓取整个虚拟屏幕（纯 SDR 环境的快路径）。
fn capture_virtual_screen_bitblt() -> Result<CapturedScreen, String> {
    let t0 = std::time::Instant::now();
    unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN) as u32;
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN) as u32;
        if vw == 0 || vh == 0 {
            return Err("虚拟屏幕尺寸为 0，无法抓屏".into());
        }

        let result = capture_region_bitblt(vx, vy, vw, vh, true);
        if std::env::var_os("LOUPE_TIMING").is_some() {
            eprintln!("[loupe] 抓屏耗时 {:?}", t0.elapsed());
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_screen_works() {
        let screen = capture_virtual_screen().expect("抓屏失败");
        assert!(screen.width > 0 && screen.height > 0);
        assert_eq!(screen.rgba.len(), (screen.width * screen.height * 4) as usize);
    }

    #[test]
    fn swap_rb_swaps_channels() {
        let mut buf = vec![1u8, 2, 3, 4, 5, 6, 7, 8];
        swap_rb(&mut buf);
        assert_eq!(buf, vec![3u8, 2, 1, 4, 7, 6, 5, 8]);
    }

    /// 对比 SRCCOPY 与 SRCCOPY|CAPTUREBLT 的全屏抓取耗时，供权衡。
    #[test]
    fn bitblt_rop_timing() {
        use std::time::Instant;
        unsafe {
            let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
            let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
            let hdc_screen = GetDC(None);
            let hdc_mem = CreateCompatibleDC(None);
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: vw,
                    biHeight: -vh,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                bmiColors: [Default::default()],
            };
            let mut bits: *mut core::ffi::c_void = null_mut();
            let hbmp = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
            let _ = SelectObject(hdc_mem, hbmp.into());

            for (name, rop) in [("SRCCOPY", SRCCOPY), ("SRCCOPY|CAPTUREBLT", SRCCOPY | CAPTUREBLT)] {
                let t = Instant::now();
                for _ in 0..5 {
                    let _ = BitBlt(hdc_mem, 0, 0, vw, vh, Some(hdc_screen), vx, vy, rop);
                }
                println!("BitBlt {name}: {:?}/次", t.elapsed() / 5);
            }

            let _ = DeleteObject(hbmp.into());
            let _ = DeleteDC(hdc_mem);
            let _ = ReleaseDC(None, hdc_screen);
        }
    }
}
