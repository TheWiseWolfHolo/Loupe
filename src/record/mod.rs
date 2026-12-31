// SPDX-License-Identifier: GPL-3.0-only
//! 纯本地原生录屏：支持 GIF、动图 WebP 与 Windows 原生 H.264 MP4，
//! 内置鼠标指针与点击波纹标注、按键回显 HUD、录前 3 秒倒计时与录后剪辑重导出，
//! 无外部二进制依赖，未录制时零 CPU 轮询且不常驻键盘钩子。

mod audio;
mod bar;
pub(crate) mod border;
pub(crate) mod cursor;
pub(crate) mod encode_gif;
pub(crate) mod encode_mp4;
pub(crate) mod encode_webp;
mod engine;
pub(crate) mod frames;
pub mod keystroke;
pub(crate) mod motion;
mod mp4_trim;
pub(crate) mod preview;
pub mod trim;
mod trim_ui;
mod wgc;
mod window;

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::HINSTANCE;
use windows::Win32::System::SystemInformation::GetLocalTime;

/// 录屏输出格式。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RecordFormat {
    Gif,
    Webp,
    Mp4,
}

impl RecordFormat {
    /// 界面分段选择顺序。
    pub const ALL: [RecordFormat; 3] = [RecordFormat::Gif, RecordFormat::Webp, RecordFormat::Mp4];

    /// 文件扩展名（不含前导点）。
    pub const fn ext(self) -> &'static str {
        match self {
            RecordFormat::Gif => "gif",
            RecordFormat::Webp => "webp",
            RecordFormat::Mp4 => "mp4",
        }
    }

    /// 默认采集帧率。
    pub const fn fps(self) -> u32 {
        match self {
            RecordFormat::Gif => 12,
            RecordFormat::Webp => 15,
            RecordFormat::Mp4 => 24,
        }
    }

    /// 界面显示标签。
    pub const fn label(self) -> &'static str {
        match self {
            RecordFormat::Gif => "GIF",
            RecordFormat::Webp => "WebP",
            RecordFormat::Mp4 => "MP4",
        }
    }

    /// 定时抓帧间隔（毫秒）。
    pub const fn frame_interval_ms(self) -> u32 {
        let ms = 1000 / self.fps();
        if ms < 16 { 16 } else { ms }
    }
}

/// 录屏档位，三种格式共用。旧配置里的 `standard` / `high` 分别读作均衡 / 质量。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RecordQuality {
    #[serde(alias = "high")]
    Quality,
    #[default]
    #[serde(alias = "standard")]
    Balanced,
    Size,
}

impl RecordQuality {
    /// 界面循环切换顺序。
    pub(crate) const fn next(self) -> Self {
        match self {
            Self::Quality => Self::Balanced,
            Self::Balanced => Self::Size,
            Self::Size => Self::Quality,
        }
    }

    /// MP4 码率。
    pub(crate) fn bitrate(self, w: u32, h: u32, fps: u32) -> u32 {
        let balanced = encode_mp4::target_bitrate(w, h, fps);
        match self {
            Self::Quality => balanced * 3 / 2,
            Self::Balanced => balanced,
            Self::Size => balanced * 3 / 5,
        }
    }

    /// GIF 与 WebP 的帧间差分参数。「质量」逐像素保真；
    /// 「体积」放宽判定并把帧率压到每秒 10 帧以内。
    pub(crate) const fn anim(self) -> motion::AnimTuning {
        match self {
            Self::Quality => motion::AnimTuning {
                fuzz: 0,
                min_delay_ms: 0,
                gif_speed: 6,
            },
            Self::Balanced => motion::AnimTuning {
                fuzz: 2,
                min_delay_ms: 0,
                gif_speed: 10,
            },
            Self::Size => motion::AnimTuning {
                fuzz: 6,
                min_delay_ms: 100,
                gif_speed: 16,
            },
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Quality => "质量",
            Self::Balanced => "均衡",
            Self::Size => "体积",
        }
    }
}

/// 录屏可选帧率。
pub const FPS_CHOICES: [u32; 4] = [15, 24, 30, 60];

/// 录屏控制条使用的偏好。系统声音和麦克风需要用户开启。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RecordPrefs {
    #[serde(rename = "format")]
    pub default_format: RecordFormat,
    pub fps: u32,
    pub cursor_highlight: bool,
    pub keystroke_echo: bool,
    pub countdown_3s: bool,
    pub system_audio: bool,
    pub microphone: bool,
    pub quality: RecordQuality,
    pub default_speed: trim::PlaybackSpeed,
}

impl Default for RecordPrefs {
    fn default() -> Self {
        Self {
            default_format: RecordFormat::Gif,
            fps: 15,
            cursor_highlight: true,
            keystroke_echo: true,
            countdown_3s: false,
            system_audio: false,
            microphone: false,
            quality: RecordQuality::Balanced,
            default_speed: trim::PlaybackSpeed::Normal,
        }
    }
}

/// 录制缓存的单帧数据（不透明 RGBA，宽 × 高与本次录制区域一致）。
pub struct RecordedFrame {
    /// 像素数据（长度 = width * height * 4）。
    pub rgba: Vec<u8>,
    /// 该帧显示时长（毫秒）。
    pub delay_ms: u32,
}

/// 按时间分量拼出录屏文件名：`loupe_rec_YYYYMMDD_HHMMSS.{ext}`。
pub(crate) fn format_filename(y: u16, mo: u16, d: u16, h: u16, mi: u16, s: u16, format: RecordFormat) -> String {
    format!(
        "{}_rec_{y:04}{mo:02}{d:02}_{h:02}{mi:02}{s:02}.{}",
        crate::brand::FILE_PREFIX,
        format.ext()
    )
}

/// 生成默认录屏落盘路径：`Pictures\Loupe\loupe_rec_YYYYMMDD_HHMMSS.{ext}`。
/// 自动创建目录并在同名时追加序号，避免覆盖已有录屏。
pub(crate) fn default_output_path(format: RecordFormat) -> Result<PathBuf, String> {
    let dir = crate::output::default_save_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建保存目录 {dir:?} 失败：{e}"))?;
    let st = unsafe { GetLocalTime() };
    let cand = dir.join(format_filename(
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond, format,
    ));
    crate::output::quick::unique_path(&cand, crate::settings::ExistingFile::Rename)
}

/// 录屏主入口：在选定屏幕区域 `(x, y, w, h)` 上打开边框与悬浮控制条并阻塞运行。
#[allow(clippy::too_many_arguments)]
pub fn run(
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    hinstance: HINSTANCE,
    palette: &'static crate::theme::Palette,
    ui_scale: crate::settings::UiScale,
    save: crate::settings::SavePrefs,
) {
    if w == 0 || h == 0 {
        return;
    }
    window::run(x, y, w, h, hinstance, palette, ui_scale, save);
}

/// 带用户偏好和持久化回调的录屏入口。
#[allow(clippy::too_many_arguments)]
pub fn run_with_prefs(
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    hinstance: HINSTANCE,
    palette: &'static crate::theme::Palette,
    ui_scale: crate::settings::UiScale,
    save: crate::settings::SavePrefs,
    prefs: RecordPrefs,
    on_preferences: impl Fn(RecordPrefs) + 'static,
) {
    if w == 0 || h == 0 {
        return;
    }
    window::run_with_prefs(x, y, w, h, hinstance, palette, ui_scale, save, prefs, on_preferences);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_metadata_matches_spec() {
        assert_eq!(RecordFormat::Gif.ext(), "gif");
        assert_eq!(RecordFormat::Webp.ext(), "webp");
        assert_eq!(RecordFormat::Mp4.ext(), "mp4");

        assert_eq!(RecordFormat::Gif.fps(), 12);
        assert_eq!(RecordFormat::Webp.fps(), 15);
        assert_eq!(RecordFormat::Mp4.fps(), 24);

        assert_eq!(RecordFormat::Gif.label(), "GIF");
        assert_eq!(RecordFormat::Webp.label(), "WebP");
        assert_eq!(RecordFormat::Mp4.label(), "MP4");

        assert_eq!(RecordFormat::Gif.frame_interval_ms(), 83);
        assert_eq!(RecordFormat::Webp.frame_interval_ms(), 66);
        assert_eq!(RecordFormat::Mp4.frame_interval_ms(), 41);
    }

    #[test]
    fn default_prefs_match_spec() {
        let p = RecordPrefs::default();
        assert_eq!(p.default_format, RecordFormat::Gif);
        assert!(p.cursor_highlight);
        assert!(p.keystroke_echo);
        assert!(!p.countdown_3s);
        assert_eq!(p.default_speed, trim::PlaybackSpeed::Normal);
    }

    #[test]
    fn filename_follows_expected_template() {
        assert_eq!(
            format_filename(2026, 11, 22, 9, 5, 3, RecordFormat::Gif),
            "loupe_rec_20261122_090503.gif"
        );
        assert_eq!(
            format_filename(2026, 11, 22, 18, 30, 59, RecordFormat::Mp4),
            "loupe_rec_20261122_183059.mp4"
        );
    }
}
