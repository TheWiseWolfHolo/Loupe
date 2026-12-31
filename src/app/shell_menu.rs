// SPDX-License-Identifier: GPL-3.0-only
//! 资源管理器右键「使用 Loupe 贴图」（纯 HKCU 写入，零 UAC 提权）。
//!
//! 注册路径：`HKCU\Software\Classes\SystemFileAssociations\image\shell\LoupePin`。
//! 同时提供 `--pin-file <path>` 命令行参数解析与图片文件加载辅助，供主入口快速接入。

use std::path::{Path, PathBuf};

use tiny_skia::Pixmap;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, HINSTANCE, HWND};
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ, RegCloseKey,
    RegCreateKeyExW, RegDeleteTreeW, RegGetValueW, RegSetValueExW,
};
use windows::core::{PCWSTR, w};

const SHELL_SUBKEY: PCWSTR = w!("Software\\Classes\\SystemFileAssociations\\image\\shell\\LoupePin");
const COMMAND_SUBKEY: PCWSTR = w!("Software\\Classes\\SystemFileAssociations\\image\\shell\\LoupePin\\command");
const MENU_LABEL: &str = "使用 Loupe 贴图";

/// 右键菜单是否已写入当前用户注册表。
pub fn is_installed() -> bool {
    let mut size: u32 = 0;
    let err = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            COMMAND_SUBKEY,
            PCWSTR::null(),
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut size),
        )
    };
    err == ERROR_SUCCESS && size > 2
}

/// 写入当前用户图片右键菜单（无需管理员权限）。
pub fn install() -> Result<(), String> {
    let exe = current_exe_path();
    if exe.is_empty() {
        return Err("无法获取当前可执行文件路径".into());
    }
    let icon = icon_value(&exe);
    let command = command_value(&exe);

    let mut shell_key = HKEY::default();
    let err = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            SHELL_SUBKEY,
            None,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut shell_key,
            None,
        )
    };
    if err != ERROR_SUCCESS {
        return Err(format!("创建右键菜单注册表项失败，错误码 {}", err.0));
    }
    let write_shell =
        set_reg_sz(shell_key, None, MENU_LABEL).and_then(|()| set_reg_sz(shell_key, Some(w!("Icon")), &icon));
    unsafe {
        let _ = RegCloseKey(shell_key);
    }
    write_shell?;

    let mut cmd_key = HKEY::default();
    let err = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            COMMAND_SUBKEY,
            None,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut cmd_key,
            None,
        )
    };
    if err != ERROR_SUCCESS {
        return Err(format!("创建右键菜单命令项失败，错误码 {}", err.0));
    }
    let write_cmd = set_reg_sz(cmd_key, None, &command);
    unsafe {
        let _ = RegCloseKey(cmd_key);
    }
    write_cmd
}

/// 从当前用户注册表移除图片右键菜单（不存在时视为成功）。
pub fn uninstall() -> Result<(), String> {
    let err = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, SHELL_SUBKEY) };
    if err == ERROR_SUCCESS || err == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        Err(format!("移除右键菜单注册表项失败，错误码 {}", err.0))
    }
}

/// 切换图片右键菜单安装状态，返回切换后的安装状态。
pub fn toggle() -> Result<bool, String> {
    if is_installed() {
        uninstall()?;
        Ok(false)
    } else {
        install()?;
        Ok(true)
    }
}

/// 解析命令行参数中的 `--pin-file <path>` 或 `--pin-file=<path>`。
pub fn parse_pin_file_arg(args: &[String]) -> Option<PathBuf> {
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--pin-file" {
            if let Some(next) = args.get(i + 1) {
                let cleaned = next.trim();
                if !cleaned.is_empty() {
                    return Some(PathBuf::from(cleaned));
                }
            }
            return None;
        }
        if let Some(rest) = arg.strip_prefix("--pin-file=") {
            let cleaned = rest.trim();
            if !cleaned.is_empty() {
                return Some(PathBuf::from(cleaned));
            }
            return None;
        }
        i += 1;
    }
    None
}

/// 读取本地图片文件为 `Pixmap` 并直接贴到桌面中央（供 `--pin-file` 入口调用）。
#[allow(dead_code)]
pub fn pin_image_file(path: &Path, hinstance: HINSTANCE, show_border: bool) -> Result<HWND, String> {
    let pm = load_image_pixmap(path)?;
    crate::pin::create(pm, hinstance, crate::settings::PinPosition::Center, None, show_border)
}

/// 静态图片解码安全尺寸上限（单边像素，兼容超长截图贴图，总像素数仍受 64M 硬顶约束）。
pub(crate) const MAX_IMAGE_DIM: u32 = 65_535;
/// 静态图片解码安全像素总数上限（64M 像素，对应 RGBA 约 256 MiB）。
pub(crate) const MAX_IMAGE_PIXELS: u64 = 64_000_000;
/// `image::ImageReader` 解码分配内存上限（256 MiB）。
pub(crate) const MAX_IMAGE_ALLOC_BYTES: u64 = 256 * 1024 * 1024;

/// 构造静态图片解码器的 OOM 防护限额。
pub(crate) fn image_decode_limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIM);
    limits.max_image_height = Some(MAX_IMAGE_DIM);
    limits.max_alloc = Some(MAX_IMAGE_ALLOC_BYTES);
    limits
}

/// 在分配 RGBA 缓冲区前校验图片尺寸与像素总数，拦截超大图头导致的 OOM。
pub(crate) fn validate_image_dimensions(w: u32, h: u32) -> Result<(), String> {
    if w == 0
        || h == 0
        || w > MAX_IMAGE_DIM
        || h > MAX_IMAGE_DIM
        || (w as u64).saturating_mul(h as u64) > MAX_IMAGE_PIXELS
    {
        return Err(format!("图片尺寸超出安全限制：{w}x{h}"));
    }
    Ok(())
}

/// 将常见图片文件解码为直通 RGBA `Pixmap`（带 `ImageReader::limits` 与像素总数双重 OOM 防护）。
pub fn load_image_pixmap(path: &Path) -> Result<Pixmap, String> {
    let mut reader = image::ImageReader::open(path)
        .map_err(|e| format!("无法读取图片 {}：{e}", path.display()))?
        .with_guessed_format()
        .map_err(|e| format!("无法识别图片格式 {}：{e}", path.display()))?;
    reader.limits(image_decode_limits());
    let decoded = reader
        .decode()
        .map_err(|e| format!("无法解码图片 {}：{e}", path.display()))?;
    let (w, h) = (decoded.width(), decoded.height());
    validate_image_dimensions(w, h)?;
    let rgba = decoded.to_rgba8();
    let size = tiny_skia::IntSize::from_wh(w, h).ok_or_else(|| format!("图片尺寸非法：{w}x{h}"))?;
    Pixmap::from_vec(rgba.into_raw(), size).ok_or_else(|| "创建像素画布失败".to_string())
}

fn set_reg_sz(hkey: HKEY, name: Option<PCWSTR>, value: &str) -> Result<(), String> {
    let wide: Vec<u16> = value.encode_utf16().chain([0]).collect();
    let bytes = unsafe { std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2) };
    let val_name = name.unwrap_or(PCWSTR::null());
    let err = unsafe { RegSetValueExW(hkey, val_name, None, REG_SZ, Some(bytes)) };
    if err == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(format!("写入注册表值失败，错误码 {}", err.0))
    }
}

fn current_exe_path() -> String {
    unsafe {
        let mut buf = [0u16; 1024];
        let len = GetModuleFileNameW(None, &mut buf) as usize;
        String::from_utf16_lossy(&buf[..len])
    }
}

fn icon_value(exe: &str) -> String {
    let trimmed = exe.trim_matches('"');
    format!("{trimmed},0")
}

fn command_value(exe: &str) -> String {
    let trimmed = exe.trim_matches('"');
    format!("\"{trimmed}\" --pin-file \"%1\"")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn formats_icon_and_command_values_cleanly() {
        let exe = r"C:\Program Files\Loupe\loupe.exe";
        assert_eq!(icon_value(exe), r"C:\Program Files\Loupe\loupe.exe,0");
        assert_eq!(
            command_value(exe),
            r#""C:\Program Files\Loupe\loupe.exe" --pin-file "%1""#
        );
        assert_eq!(
            command_value(r#""C:\Program Files\Loupe\loupe.exe""#),
            r#""C:\Program Files\Loupe\loupe.exe" --pin-file "%1""#
        );
    }

    #[test]
    fn parse_pin_file_arg_handles_both_forms_and_edge_cases() {
        let args = vec![
            "loupe.exe".to_string(),
            "--pin-file".to_string(),
            r"C:\Users\Alice\Pictures\shot 01.png".to_string(),
        ];
        assert_eq!(
            parse_pin_file_arg(&args),
            Some(PathBuf::from(r"C:\Users\Alice\Pictures\shot 01.png"))
        );

        let eq_args = vec!["loupe.exe".to_string(), r"--pin-file=C:\Images\demo.webp".to_string()];
        assert_eq!(
            parse_pin_file_arg(&eq_args),
            Some(PathBuf::from(r"C:\Images\demo.webp"))
        );

        assert_eq!(parse_pin_file_arg(&["loupe.exe".to_string()]), None);
        assert_eq!(
            parse_pin_file_arg(&["loupe.exe".to_string(), "--pin-file".to_string()]),
            None
        );
        assert_eq!(
            parse_pin_file_arg(&["loupe.exe".to_string(), "--pin-file=".to_string()]),
            None
        );
        assert_eq!(
            parse_pin_file_arg(&["loupe.exe".to_string(), "--pin-file".to_string(), "   ".to_string()]),
            None
        );
    }

    fn png_crc32(chunk_type: &[u8; 4], data: &[u8]) -> u32 {
        let mut crc: u32 = 0xFFFF_FFFF;
        for &b in chunk_type.iter().chain(data.iter()) {
            crc ^= b as u32;
            for _ in 0..8 {
                crc = if (crc & 1) != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    fn push_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(chunk_type);
        out.extend_from_slice(data);
        out.extend_from_slice(&png_crc32(chunk_type, data).to_be_bytes());
    }

    /// 构造仅约 70 字节的合法 PNG 文件头，但 IHDR 声明超大尺寸（如 30000x30000）以测试 OOM 拦截。
    pub(crate) fn build_synthetic_huge_header_png(width: u32, height: u32) -> Vec<u8> {
        let mut out = Vec::with_capacity(96);
        out.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        let mut ihdr = [0u8; 13];
        ihdr[0..4].copy_from_slice(&width.to_be_bytes());
        ihdr[4..8].copy_from_slice(&height.to_be_bytes());
        ihdr[8] = 8; // bit depth
        ihdr[9] = 6; // RGBA
        push_png_chunk(&mut out, b"IHDR", &ihdr);
        push_png_chunk(&mut out, b"IDAT", &[0x78, 0x9C, 0x03, 0x00, 0x00, 0x00, 0x00, 0x01]);
        push_png_chunk(&mut out, b"IEND", &[]);
        out
    }

    #[test]
    fn load_image_pixmap_rejects_huge_synthetic_png_and_accepts_normal_png() {
        let base = std::env::temp_dir().join(format!("loupe-oom-shell-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();

        let huge_path = base.join("huge-30000.png");
        let huge_bytes = build_synthetic_huge_header_png(30_000, 30_000);
        assert!(huge_bytes.len() < 128);
        std::fs::write(&huge_path, &huge_bytes).unwrap();
        let err = load_image_pixmap(&huge_path).expect_err("30000x30000 PNG 必须立即被限额拒绝");
        assert!(!err.is_empty());

        // 验证正常小 PNG 能通过同一条 ImageReader 路径解码
        let ok_path = base.join("ok-2x2.png");
        let mut ok_bytes = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut ok_bytes, 2, 2);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc.write_header().unwrap();
            writer.write_image_data(&[255u8; 2 * 2 * 4]).unwrap();
        }
        std::fs::write(&ok_path, &ok_bytes).unwrap();
        let pm = load_image_pixmap(&ok_path).expect("正常 2x2 PNG 应解码成功");
        assert_eq!((pm.width(), pm.height()), (2, 2));

        // 维度校验边界：单边超 65535 或总像素超 64M 应被拒绝；常规 8000x8000 与长截图 1080x25000 允许
        assert!(validate_image_dimensions(0, 100).is_err());
        assert!(validate_image_dimensions(65_536, 1).is_err());
        assert!(validate_image_dimensions(16_384, 16_384).is_err());
        assert!(validate_image_dimensions(8_000, 8_000).is_ok());
        assert!(validate_image_dimensions(1_080, 25_000).is_ok());

        let _ = std::fs::remove_dir_all(&base);
    }
}
