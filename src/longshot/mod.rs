// SPDX-License-Identifier: GPL-3.0-only
//! 长截图：框选滚动视口 → 用户手动滚动 → 条带拼接 → 输出。
//!
//! 模块分工：`stitch` 条带匹配纯函数、`rows` 行缓冲画布、`engine` 拼接状态机、
//! `session` 会话状态机、`window` 执行窗口、`bar` 状态条绘制、`present` 上屏、
//! `preview` 拼接结果预览窗。

mod autoscroll;
mod bar;
mod border;
// 日志目录给设置面板的「打开日志文件夹」用，故对外可见
pub(crate) mod debug;
mod engine;
mod events;
mod present;
mod preview;
mod rows;
mod session;
mod static_mask;
mod stitch;
mod tip;
mod trim;
mod window;

pub use trim::trim_solid_margins;
pub use window::RunOptions as LongshotOptions;

use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};

/// 运行时 `longshot_auto_crop` 同步槽（0 = 未覆盖，1 = 关，2 = 开），保证同一进程内连续长截图与设置面板状态一致。
static AUTO_CROP_RUNTIME: AtomicU8 = AtomicU8::new(0);

/// 从设置面板应用配置时同步 `longshot_auto_crop` 运行时值。
pub(crate) fn sync_auto_crop_from_config(enabled: bool) {
    AUTO_CROP_RUNTIME.store(if enabled { 2 } else { 1 }, Ordering::Release);
}

/// 读取本次运行中在长截图状态条里切换过的 `longshot_auto_crop`（未切换返回 `None`）。
pub(crate) fn runtime_auto_crop() -> Option<bool> {
    match AUTO_CROP_RUNTIME.load(Ordering::Acquire) {
        1 => Some(false),
        2 => Some(true),
        _ => None,
    }
}

/// 计算新长截图会话应使用的 `auto_crop` 初值：优先本会话内最新切换值，否则取配置值。
pub(crate) fn effective_auto_crop(config_value: bool) -> bool {
    runtime_auto_crop().unwrap_or(config_value)
}

/// 在长截图状态条切换「自动裁剪」后更新运行时槽并持久化到 `config.toml`（测试构建不写磁盘）。
pub(crate) fn persist_auto_crop(enabled: bool) {
    sync_auto_crop_from_config(enabled);
    #[cfg(not(test))]
    {
        if let Ok(mut cfg) = crate::settings::Config::load()
            && cfg.longshot_auto_crop != enabled
        {
            cfg.longshot_auto_crop = enabled;
            cfg.save();
        }
    }
}

use tiny_skia::Pixmap;
use windows::Win32::Foundation::{HINSTANCE, HWND};
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_ICONINFORMATION, MB_OK};

/// JPEG 格式单边安全上限（略低于 16 位上限 65535，避免编码器越界失败）。
pub(crate) const JPEG_MAX_DIM: u32 = 65_000;

/// 尺寸是否超过 JPEG 单边上限。
pub(crate) fn exceeds_jpeg_limit(w: u32, h: u32) -> bool {
    w > JPEG_MAX_DIM || h > JPEG_MAX_DIM
}

fn is_jpeg_ext(ext: &str) -> bool {
    ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg")
}

/// 另存为对话框的默认扩展名：超 JPEG 尺寸上限时自动避开 `.jpg`/`.jpeg`，默认预填 `png`。
pub(crate) fn default_save_ext(last_ext: Option<&str>, w: u32, h: u32) -> String {
    let ext = last_ext.unwrap_or("png");
    if exceeds_jpeg_limit(w, h) && is_jpeg_ext(ext) {
        "png".to_string()
    } else {
        ext.to_string()
    }
}

/// 若长截图尺寸超过 JPEG 65000px 上限且目标路径为 JPEG，自动改存为同路径 `.png` 并返回提示文案。
/// 若改后缀后的 `.png` 已存在（未经用户在对话框确认覆盖），自动追加数字后缀避免静默覆盖已有文件。
pub(crate) fn guard_jpeg_save_path(path: PathBuf, w: u32, h: u32) -> (PathBuf, Option<String>) {
    if !exceeds_jpeg_limit(w, h) {
        return (path, None);
    }
    let is_jpg = path.extension().and_then(|e| e.to_str()).is_some_and(is_jpeg_ext);
    if !is_jpg {
        return (path, None);
    }
    let mut png_path = path;
    png_path.set_extension("png");
    if png_path.exists()
        && let Ok(unique) = crate::output::quick::unique_path(&png_path, crate::settings::ExistingFile::Rename)
    {
        png_path = unique;
    }
    let notice = format!(
        "长截图尺寸（{w}×{h}）超过 JPEG 65000px 上限，已自动改存为 PNG：{}",
        png_path.display()
    );
    (png_path, Some(notice))
}

/// 快速保存若配置为 JPEG 且长截图超过 65000px 上限，自动降级为 PNG 并返回提示文案。
pub(crate) fn guard_quick_save_format(cfg: &mut crate::settings::QuickSaveConfig, w: u32, h: u32) -> Option<String> {
    if exceeds_jpeg_limit(w, h) && cfg.format == crate::settings::SaveFormat::Jpeg {
        cfg.format = crate::settings::SaveFormat::Png;
        return Some(format!(
            "长截图尺寸（{w}×{h}）超过 JPEG 65000px 上限，快速保存已自动改存为 PNG。"
        ));
    }
    None
}

/// 长截图完成后的动作去向。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinishMode {
    /// 默认完成：复制到剪贴板并保存到默认目录。
    Copy,
    /// 直接贴到桌面。
    Pin,
    /// 另存为（用户已在对话框选定路径）。
    Save,
    /// 快速保存（按快速保存模板落盘，按配置决定是否同时复制）。
    QuickSave,
    /// 送入标注编辑器继续标注。
    Edit,
    /// 执行离线 OCR 并复制识别文字。
    Ocr,
}

/// 长截图执行完成后的结构化结果，便于上层按 `mode` 路由到编辑器、贴图或 OCR。
pub struct LongshotResult {
    pub mode: FinishMode,
    pub pixmap: Pixmap,
    /// 仅 `FinishMode::Save` 时为 `Some`，保存用户在对话框中选定的路径。
    pub save_as: Option<PathBuf>,
    /// 结束时的最终视口 `(x, y, w, h)`（兼容中途拖拽/调整选区后的真实落点与显示器 DPI）。
    pub viewport: (i32, i32, u32, u32),
}

/// 调试日志用的相对时间戳（毫秒，从本模块首调用起算）。
pub(crate) fn window_start_ms() -> u128 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_millis()
}

/// 运行长截图执行窗口（带显式选项：高度上限、自动裁剪与纯色边距裁剪）并返回结构化结果。
#[allow(clippy::too_many_arguments)]
pub fn run_with_options(
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    hinstance: HINSTANCE,
    opts: LongshotOptions,
    palette: &'static crate::theme::Palette,
    ui_scale: crate::settings::UiScale,
    save: crate::settings::SavePrefs,
) -> Option<LongshotResult> {
    let outcome = window::run_with_options(x, y, w, h, hinstance, opts, palette, ui_scale, save)?;
    Some(LongshotResult {
        mode: outcome.mode,
        pixmap: outcome.pixmap,
        save_as: outcome.save_as,
        viewport: outcome.viewport,
    })
}

/// 运行长截图执行窗口并返回结构化结果（取消或失败返回 `None`）。
#[allow(clippy::too_many_arguments)]
pub fn run_with_result(
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    hinstance: HINSTANCE,
    max_height: u32,
    palette: &'static crate::theme::Palette,
    ui_scale: crate::settings::UiScale,
    save: crate::settings::SavePrefs,
) -> Option<LongshotResult> {
    let cfg = crate::settings::Config::load().unwrap_or_default();
    let opts = LongshotOptions {
        max_height,
        auto_crop: effective_auto_crop(cfg.longshot_auto_crop),
        trim_margin: cfg.longshot_trim_margin,
    };
    run_with_options(x, y, w, h, hinstance, opts, palette, ui_scale, save)
}

/// 长截图主流程：创建执行窗口阻塞运行，完成后按去向执行贴图、快速保存、OCR 或复制并保存。
/// 保持对外签名向后兼容；需要自行承接 `FinishMode::Edit` 时可调用 [`run_with_options`] / [`run_with_result`]。
#[allow(clippy::too_many_arguments)]
pub fn run(
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    hinstance: HINSTANCE,
    main_hwnd: HWND,
    max_height: u32,
    palette: &'static crate::theme::Palette,
    ui_scale: crate::settings::UiScale,
    save: crate::settings::SavePrefs,
) {
    let Some(res) = run_with_result(x, y, w, h, hinstance, max_height, palette, ui_scale, save.clone()) else {
        return; // 取消或失败（窗口内已提示）
    };
    let LongshotResult {
        mode,
        pixmap,
        save_as,
        viewport: (vx, vy, vw, vh),
    } = res;
    let dpi_scale = crate::output::clipboard::scale_for_rect(vx, vy, vw, vh, true);
    match mode {
        FinishMode::Pin => crate::app::delivery::pin(main_hwnd, pixmap, (vx, vy), false),
        FinishMode::QuickSave => {
            let ticket = crate::output::clipboard::CopyTicket::observe(false);
            std::thread::spawn(move || {
                let cfg = match crate::settings::Config::load() {
                    Ok(config) => config,
                    Err(error) => {
                        crate::app::message_box(None, &error, MB_OK | MB_ICONERROR);
                        return;
                    }
                };
                let mut quick_cfg = cfg.quick_save;
                let jpeg_quality = cfg.jpeg_quality;
                let logical_scale = cfg.copy_logical_scale;
                if quick_cfg.name.is_none() && save.name_template.is_some() {
                    quick_cfg.name = save.name_template;
                }
                let jpeg_notice = guard_quick_save_format(&mut quick_cfg, pixmap.width(), pixmap.height());
                let t = crate::output::quick::TimeParts::now();
                match crate::output::quick::save_quickly_with_options(&pixmap, &quick_cfg, &t, None, jpeg_quality) {
                    Ok(_) => {
                        if let Some(msg) = jpeg_notice {
                            crate::app::message_box(None, &msg, MB_OK | MB_ICONINFORMATION);
                        }
                        if quick_cfg.also_copy {
                            let to_copy = crate::output::clipboard::maybe_downsample_logical_scale(
                                &pixmap,
                                dpi_scale,
                                logical_scale,
                            );
                            if let Err(e) = ticket.image(to_copy.as_ref(), Some((vx, vy))) {
                                crate::app::message_box(None, &format!("复制失败：{e}"), MB_OK | MB_ICONERROR);
                            }
                        }
                    }
                    Err(e) => crate::app::message_box(None, &format!("快速保存失败：{e}"), MB_OK | MB_ICONERROR),
                }
            });
        }
        FinishMode::Ocr => finish_ocr(pixmap, (vx, vy), main_hwnd),
        FinishMode::Copy | FinishMode::Save | FinishMode::Edit => {
            // 输出：复制 + 保存（与普通截图 Enter / Ctrl+S 行为一致；
            // 未接入 run_with_result 的旧入口收到 Edit 时先复制并落盘保底，避免丢失结果）
            let ticket = crate::output::clipboard::CopyTicket::begin(false);
            std::thread::spawn(move || {
                let cfg = crate::settings::Config::load().unwrap_or_default();
                let to_copy = crate::output::clipboard::maybe_downsample_logical_scale(
                    &pixmap,
                    dpi_scale,
                    cfg.copy_logical_scale,
                );
                if let Err(e) = ticket.image(to_copy.as_ref(), Some((vx, vy))) {
                    crate::app::message_box(None, &format!("复制失败：{e}"), MB_OK | MB_ICONERROR);
                }
                // 另存为：用户已选好路径与格式，不再额外往默认目录写一份
                let raw_path = match save_as {
                    Some(path) => path,
                    None => {
                        let dir = crate::output::default_save_dir();
                        let _ = std::fs::create_dir_all(&dir);
                        dir.join(crate::output::timestamped_filename("png"))
                    }
                };
                let (path, jpeg_notice) = guard_jpeg_save_path(raw_path, pixmap.width(), pixmap.height());
                if let Err(e) = crate::output::save_file_with_quality(&pixmap, &path, cfg.jpeg_quality) {
                    crate::app::message_box(None, &format!("保存失败：{e}"), MB_OK | MB_ICONERROR);
                } else if let Some(msg) = jpeg_notice {
                    crate::app::message_box(None, &msg, MB_OK | MB_ICONINFORMATION);
                }
            });
        }
    }
}

/// 统一处理长截图 `FinishMode::Ocr`（`longshot::run` 与 `app::actions::handle_longshot_result` 共用）：
/// 优先将拼接长图直接贴到桌面并立即进入显式交互 OCR 模式（提供可视化选字框、屏幕内操作条、云端识字与翻译）；
/// 达到贴图数量上限时仅做本地识别，按当前排版偏好复制。
pub(crate) fn finish_ocr(pixmap: Pixmap, origin: (i32, i32), main_hwnd: HWND) {
    if crate::pin::count() < crate::pin::MAX_PINS {
        crate::app::delivery::pin(main_hwnd, pixmap, origin, true);
        return;
    }
    // 无法开贴图时只做本地识别，不能扩大先前授权。
    let ticket = crate::output::clipboard::CopyTicket::begin(false);
    std::thread::spawn(move || {
        let cancel = rapidocr_core::OcrCancellationToken::new();
        match crate::ocr::recognize(&pixmap, &cancel) {
            crate::ocr::OcrOutcome::Ready(doc) => {
                let text = if crate::settings::tuning::get().ocr_keep_layout {
                    doc.copy_markdown()
                } else {
                    crate::ocr::layout::extract_text(&doc, None, true)
                };
                if text.trim().is_empty() {
                    crate::app::message_box(None, "长截图未识别到文字", MB_OK | MB_ICONINFORMATION);
                } else if let Err(e) = ticket.text(&text) {
                    crate::app::message_box(None, &format!("复制文字失败：{e}"), MB_OK | MB_ICONERROR);
                }
            }
            crate::ocr::OcrOutcome::MissingModels(dir) => {
                crate::app::message_box(
                    None,
                    &format!("未检测到离线 OCR 模型目录：{}", dir.display()),
                    MB_OK | MB_ICONERROR,
                );
            }
            crate::ocr::OcrOutcome::Failed(msg) => {
                crate::app::message_box(None, &format!("文字识别失败：{msg}"), MB_OK | MB_ICONERROR);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jpeg_limit_guard_falls_back_to_png_with_notice() {
        assert!(!exceeds_jpeg_limit(1920, 65_000));
        assert!(exceeds_jpeg_limit(1920, 65_001));
        assert!(exceeds_jpeg_limit(65_001, 1080));

        assert_eq!(default_save_ext(Some("jpg"), 1920, 65_000), "jpg");
        assert_eq!(default_save_ext(Some("jpg"), 1920, 65_001), "png");
        assert_eq!(default_save_ext(Some("JPEG"), 65_001, 800), "png");
        assert_eq!(default_save_ext(Some("webp"), 1920, 70_000), "webp");

        // 超限且选了 .jpg / .jpeg：自动改 .png 并返回清晰提示
        for raw in [r"C:\shots\long.jpg", r"C:\shots\LONG.JPEG"] {
            let (out, notice) = guard_jpeg_save_path(PathBuf::from(raw), 1200, 66_000);
            assert_eq!(out.extension().and_then(|e| e.to_str()), Some("png"));
            let msg = notice.expect("超限 JPEG 必须给出降级提示");
            assert!(msg.contains("65000px") && msg.contains("PNG"), "{msg}");
        }

        // 未超限时保持 .jpg 不变
        let (same, notice) = guard_jpeg_save_path(PathBuf::from(r"C:\shots\ok.jpg"), 1200, 65_000);
        assert_eq!(same, PathBuf::from(r"C:\shots\ok.jpg"));
        assert!(notice.is_none());

        // 超限但原本就是 .png / .webp：不改动且无多余提示
        let (png, notice) = guard_jpeg_save_path(PathBuf::from(r"C:\shots\ok.png"), 1200, 70_000);
        assert_eq!(png, PathBuf::from(r"C:\shots\ok.png"));
        assert!(notice.is_none());

        // 快速保存 JPEG 配置在超限时自动降级为 PNG
        let mut qcfg = crate::settings::QuickSaveConfig {
            format: crate::settings::SaveFormat::Jpeg,
            ..Default::default()
        };
        let qmsg = guard_quick_save_format(&mut qcfg, 1200, 70_000).expect("应降级为 PNG");
        assert_eq!(qcfg.format, crate::settings::SaveFormat::Png);
        assert!(qmsg.contains("65000px"));
        assert!(guard_quick_save_format(&mut qcfg, 1200, 70_000).is_none());
    }

    #[test]
    fn auto_crop_runtime_persistence_roundtrips() {
        let prev = AUTO_CROP_RUNTIME.load(Ordering::Acquire);
        AUTO_CROP_RUNTIME.store(0, Ordering::Release);
        assert_eq!(runtime_auto_crop(), None);
        assert!(!effective_auto_crop(false));
        assert!(effective_auto_crop(true));

        persist_auto_crop(true);
        assert_eq!(runtime_auto_crop(), Some(true));
        assert!(effective_auto_crop(false));

        sync_auto_crop_from_config(false);
        assert_eq!(runtime_auto_crop(), Some(false));
        assert!(!effective_auto_crop(true));

        AUTO_CROP_RUNTIME.store(prev, Ordering::Release);
    }
}
