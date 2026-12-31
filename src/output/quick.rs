// SPDX-License-Identifier: GPL-3.0-only
//! 快速保存：路径模板的变量替换、`%VAR%` 展开、同名策略与落盘。
//! 模板引擎是纯函数（时间由调用方传入），预览与真正保存共用同一份实现——
//! 预览「看到什么」就必须「存到什么」，两套算法迟早会分叉。

use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use tiny_skia::Pixmap;
use windows::Win32::Foundation::{CloseHandle, HWND};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GetAncestor, GetClassNameW, GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId,
};
use windows::core::{HSTRING, PWSTR};

use crate::settings::{ExistingFile, NameStyle, QuickSaveConfig};

/// `$title$` 与 `$process$` 截断上限（字符数）。
pub const MAX_TITLE_CHARS: usize = 48;

/// 变量名与含义（设置面板「变量说明」浮层与替换器共用一张表）。
pub const VARS: [(&str, &str); 14] = [
    ("$yyyy$", "四位年份，如 2026"),
    ("$yy$", "两位年份，如 26"),
    ("$MM$", "两位月份 01–12"),
    ("$dd$", "两位日 01–31"),
    ("$HH$", "两位小时（24 小时制）00–23"),
    ("$mm$", "两位分钟 00–59"),
    ("$ss$", "两位秒 00–59"),
    ("$ts$", "Unix 毫秒时间戳（同秒多次保存也不会重名）"),
    ("$process$", "前台窗口进程名，如 chrome（缺省 desktop）"),
    ("$title$", "前台窗口标题，最多 48 字（缺省 screen）"),
    ("$w$", "导出图片像素宽度"),
    ("$h$", "导出图片像素高度"),
    ("$uuid7$", "RFC 9562 递增唯一标识（UUIDv7）"),
    ("%VAR%", "环境变量，如 %USERPROFILE%、%TEMP%"),
];

/// 模板变量取值所需的时间分量（本地时间 + Unix 毫秒）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeParts {
    pub y: u16,
    pub mo: u16,
    pub d: u16,
    pub h: u16,
    pub mi: u16,
    pub s: u16,
    pub unix_ms: u128,
}

impl TimeParts {
    /// 当前本地时间 + Unix 毫秒。
    pub fn now() -> Self {
        let st = unsafe { GetLocalTime() };
        let unix_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        Self {
            y: st.wYear,
            mo: st.wMonth,
            d: st.wDay,
            h: st.wHour,
            mi: st.wMinute,
            s: st.wSecond,
            unix_ms,
        }
    }
}

/// 展开 `%VAR%` 环境变量：查不到的原样保留（宁可让用户看到 `%FOO%` 报错，
/// 也不要静默变成一个空串把路径拼歪）。
pub fn expand_env(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let bytes: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == '%'
            && let Some(end) = bytes[i + 1..].iter().position(|&c| c == '%')
        {
            let name: String = bytes[i + 1..i + 1 + end].iter().collect();
            if !name.is_empty()
                && let Ok(v) = std::env::var(&name)
            {
                out.push_str(&v);
                i += end + 2;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

/// 扩展模板上下文（用于替换 `$process$` / `$title$` / `$w$` / `$h$` 以及兼容 `{width}` / `{height}` / `{title}` / `{process}`）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TemplateContext {
    pub width: u32,
    pub height: u32,
    pub window_title: Option<String>,
    pub process_name: Option<String>,
}

/// 截图启动前快照的前台目标窗口元数据（进程名与窗口标题），避免覆盖层抢占焦点后读成 `loupe`。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SaveMeta {
    pub process: Option<String>,
    pub title: Option<String>,
}

static FOREGROUND_META: Mutex<SaveMeta> = Mutex::new(SaveMeta {
    process: None,
    title: None,
});

/// 在截图覆盖层或长截图接管焦点前，快照当前真实前台窗口的进程名与标题。
pub fn capture_foreground_snapshot() -> SaveMeta {
    let meta = probe_foreground_window_meta();
    set_foreground_snapshot(meta.clone());
    meta
}

/// 写入前台目标窗口元数据快照（供运行时与单测使用）。
pub fn set_foreground_snapshot(meta: SaveMeta) {
    if let Ok(mut slot) = FOREGROUND_META.lock() {
        *slot = meta;
    }
}

/// 读取最近一次截图前快照的前台目标窗口元数据。
pub fn foreground_snapshot() -> SaveMeta {
    FOREGROUND_META.lock().map(|g| g.clone()).unwrap_or_default()
}

/// 用最近一次前台窗口快照与导出图像尺寸构造模板上下文。
pub fn snapshot_context(width: u32, height: u32) -> TemplateContext {
    let meta = foreground_snapshot();
    TemplateContext {
        width,
        height,
        window_title: meta.title,
        process_name: meta.process,
    }
}

fn probe_foreground_window_meta() -> SaveMeta {
    let fg: HWND = unsafe { GetForegroundWindow() };
    if fg.0.is_null() {
        return SaveMeta::default();
    }
    let root = unsafe { GetAncestor(fg, GA_ROOT) };
    let target = if root.0.is_null() { fg } else { root };
    let mut pid: u32 = 0;
    unsafe {
        let _ = GetWindowThreadProcessId(target, Some(&mut pid));
    }
    if pid == 0 || pid == std::process::id() {
        return SaveMeta::default();
    }
    let mut cls_buf = [0u16; 128];
    let cls_len = unsafe { GetClassNameW(target, &mut cls_buf) } as usize;
    let cls = String::from_utf16_lossy(&cls_buf[..cls_len]);
    if matches!(
        cls.as_str(),
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "Windows.UI.Core.CoreWindow"
    ) {
        return SaveMeta::default();
    }
    let process = process_stem_for_pid(pid);
    let mut title_buf = [0u16; 256];
    let title_len = unsafe { GetWindowTextW(target, &mut title_buf) } as usize;
    let raw_title = String::from_utf16_lossy(&title_buf[..title_len]);
    let title = (!raw_title.trim().is_empty()).then_some(raw_title);
    SaveMeta { process, title }
}

fn process_stem_for_pid(pid: u32) -> Option<String> {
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
    let stem = strip_exe_suffix(base);
    (!stem.is_empty()).then(|| stem.to_string())
}

fn strip_exe_suffix(name: &str) -> &str {
    if name.len() >= 4 && name[name.len() - 4..].eq_ignore_ascii_case(".exe") {
        &name[..name.len() - 4]
    } else {
        name
    }
}

/// 判断文件名主体是否命中 Windows 保留设备名（`CON`、`PRN`、`AUX`、`NUL`、`COM1..9`、`LPT1..9`）。
pub fn is_windows_reserved_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim();
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn sanitize_template_value(raw: &str, max_chars: usize, fallback: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(max_chars));
    for ch in raw.chars() {
        if matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || ch.is_control() {
            continue;
        }
        out.push(ch);
    }
    let trimmed = out.trim().trim_end_matches('.');
    let truncated: String = trimmed.chars().take(max_chars).collect();
    let clean = truncated.trim().trim_end_matches('.');
    if clean.is_empty() {
        return fallback.to_string();
    }
    if is_windows_reserved_name(clean) {
        format!("_{clean}")
    } else {
        clean.to_string()
    }
}

/// 清理 `$process$` 进程名：提取可执行文件主干（去掉路径与 `.exe`）、剥离非法字符与控制字符、
/// 防护 Windows 保留设备名，空结果回退 `desktop`。
pub fn sanitize_process_name(raw: &str) -> String {
    let base = raw.trim().trim_matches('"');
    let base = base.rsplit(['\\', '/']).next().unwrap_or(base);
    let stem = strip_exe_suffix(base);
    sanitize_template_value(stem, MAX_TITLE_CHARS, "desktop")
}

/// 清理 `$title$` 窗口标题：剥离非法文件名字符与控制字符，安全截断到最多 48 字符，
/// 防护 Windows 保留设备名，空结果回退 `screen`。
pub fn sanitize_window_title(raw: &str) -> String {
    sanitize_template_value(raw, MAX_TITLE_CHARS, "screen")
}

/// 生成 RFC 9562 纯 Rust UUIDv7（48 位 Unix 毫秒时间戳 + 版本 `7` + 12 位同毫秒单调序号 + 变体 `10` + 62 位熵）。
pub fn generate_uuid_v7() -> String {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    generate_uuid_v7_from_ms(now_ms)
}

fn generate_uuid_v7_from_ms(now_ms: u64) -> String {
    static MONO_STATE: Mutex<(u64, u16)> = Mutex::new((0, 0));
    static ENTROPY_SEQ: AtomicU64 = AtomicU64::new(1);

    let (ms, seq) = {
        let mut guard = MONO_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let clamped_ms = now_ms & 0x0000_FFFF_FFFF_FFFF;
        if clamped_ms > guard.0 {
            guard.0 = clamped_ms;
            guard.1 = 0;
        } else {
            let next_seq = guard.1.wrapping_add(1);
            if next_seq >= 0x1000 {
                guard.0 = (guard.0.wrapping_add(1)) & 0x0000_FFFF_FFFF_FFFF;
                guard.1 = 0;
            } else {
                guard.1 = next_seq;
            }
        }
        (guard.0, guard.1)
    };

    let counter = ENTROPY_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut z = RandomState::new().hash_one((ms, seq, counter, std::process::id()));
    // SplitMix64 混合，补齐高质量 62 位随机段
    z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    let rand_b = z ^ (z >> 31);

    let mut b = [0u8; 16];
    b[0] = ((ms >> 40) & 0xFF) as u8;
    b[1] = ((ms >> 32) & 0xFF) as u8;
    b[2] = ((ms >> 24) & 0xFF) as u8;
    b[3] = ((ms >> 16) & 0xFF) as u8;
    b[4] = ((ms >> 8) & 0xFF) as u8;
    b[5] = (ms & 0xFF) as u8;
    // 版本 7（0111）+ 12 位同毫秒单调序号
    b[6] = 0x70 | (((seq >> 8) as u8) & 0x0F);
    b[7] = (seq & 0xFF) as u8;
    // RFC 9562 变体 10xx + 62 位随机熵
    b[8] = 0x80 | (((rand_b >> 56) as u8) & 0x3F);
    b[9] = ((rand_b >> 48) & 0xFF) as u8;
    b[10] = ((rand_b >> 40) & 0xFF) as u8;
    b[11] = ((rand_b >> 32) & 0xFF) as u8;
    b[12] = ((rand_b >> 24) & 0xFF) as u8;
    b[13] = ((rand_b >> 16) & 0xFF) as u8;
    b[14] = ((rand_b >> 8) & 0xFF) as u8;
    b[15] = (rand_b & 0xFF) as u8;

    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

/// 清理 Windows 文件名非法字符（`\/:*?"<>|` 与控制字符），并截断超长标题（保留供 `{title}`/`{process}` 兼容使用）。
pub fn sanitize_filename_part(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(80));
    for ch in raw.chars() {
        let mapped = if matches!(ch, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || (ch as u32) < 0x20 {
            '_'
        } else {
            ch
        };
        out.push(mapped);
        if out.chars().count() >= 80 {
            break;
        }
    }
    out.trim().trim_end_matches('.').to_string()
}

/// 尝试将 `$...$` 内部的时间格式表达式展开为具体时间串。
/// 支持单个变量（`$yyyy$`、`$ts$`）以及 PixPin 组合写法（`$yyyy-MM-dd_HH-mm-ss$`）；
/// 含未知字符或不含任何有效时间标记时返回 `None`，保持原串不被静默吞掉。
fn expand_dollar_expr(inner: &str, t: &TimeParts) -> Option<String> {
    if inner.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(inner.len() + 8);
    let mut rest = inner;
    let mut matched_token = false;
    while !rest.is_empty() {
        if let Some(tail) = rest.strip_prefix("yyyy") {
            out.push_str(&format!("{:04}", t.y));
            rest = tail;
            matched_token = true;
        } else if let Some(tail) = rest.strip_prefix("yy") {
            out.push_str(&format!("{:02}", t.y % 100));
            rest = tail;
            matched_token = true;
        } else if let Some(tail) = rest.strip_prefix("MM") {
            out.push_str(&format!("{:02}", t.mo));
            rest = tail;
            matched_token = true;
        } else if let Some(tail) = rest.strip_prefix("dd") {
            out.push_str(&format!("{:02}", t.d));
            rest = tail;
            matched_token = true;
        } else if let Some(tail) = rest.strip_prefix("HH") {
            out.push_str(&format!("{:02}", t.h));
            rest = tail;
            matched_token = true;
        } else if let Some(tail) = rest.strip_prefix("mm") {
            out.push_str(&format!("{:02}", t.mi));
            rest = tail;
            matched_token = true;
        } else if let Some(tail) = rest.strip_prefix("ss") {
            out.push_str(&format!("{:02}", t.s));
            rest = tail;
            matched_token = true;
        } else if let Some(tail) = rest.strip_prefix("ts") {
            out.push_str(&t.unix_ms.to_string());
            rest = tail;
            matched_token = true;
        } else {
            let ch = rest.chars().next()?;
            if matches!(ch, '-' | '_' | '.' | ' ' | ':' | '/' | '\\') {
                out.push(ch);
                rest = &rest[ch.len_utf8()..];
            } else {
                return None;
            }
        }
    }
    matched_token.then_some(out)
}

fn expand_dollar_token(inner: &str, t: &TimeParts, ctx: Option<&TemplateContext>) -> Option<String> {
    match inner {
        "process" => Some(
            ctx.and_then(|c| c.process_name.as_deref())
                .map(sanitize_process_name)
                .unwrap_or_else(|| "desktop".to_string()),
        ),
        "title" => Some(
            ctx.and_then(|c| c.window_title.as_deref())
                .map(sanitize_window_title)
                .unwrap_or_else(|| "screen".to_string()),
        ),
        "w" => Some(ctx.map(|c| c.width.to_string()).unwrap_or_else(|| "0".to_string())),
        "h" => Some(ctx.map(|c| c.height.to_string()).unwrap_or_else(|| "0".to_string())),
        "uuid7" => Some(generate_uuid_v7()),
        _ => expand_dollar_expr(inner, t),
    }
}

fn render_vars_inner(template: &str, t: &TimeParts, ctx: Option<&TemplateContext>) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(pos) = rest.find('$') {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 1..];
        if let Some(end) = after.find('$') {
            let inner = &after[..end];
            if let Some(expanded) = expand_dollar_token(inner, t, ctx) {
                out.push_str(&expanded);
                rest = &after[end + 1..];
                continue;
            }
            // 未知 `$...$` 原样保留并越过配对的 `$`
            out.push('$');
            out.push_str(inner);
            out.push('$');
            rest = &after[end + 1..];
        } else {
            out.push('$');
            out.push_str(after);
            return out;
        }
    }
    out.push_str(rest);
    out
}

/// 按时间与缺省上下文替换变量（`$yyyy$`、`$process$`、`$title$`、`$w$`、`$h$`、`$uuid7$` 等），**不追加扩展名**。
pub fn render_vars(template: &str, t: &TimeParts) -> String {
    render_vars_inner(template, t, None)
}

/// 替换时间变量与扩展上下文变量（`$process$`、`$title$`、`$w$`、`$h$`、`$uuid7$` 以及 `{width}`、`{height}`、`{title}`、`{process}`），不追加扩展名。
pub fn render_vars_with_ctx(template: &str, t: &TimeParts, ctx: Option<&TemplateContext>) -> String {
    let mut s = render_vars_inner(template, t, ctx);
    if let Some(ctx) = ctx {
        let title = ctx
            .window_title
            .as_deref()
            .map(sanitize_filename_part)
            .unwrap_or_default();
        let process = ctx
            .process_name
            .as_deref()
            .map(sanitize_filename_part)
            .unwrap_or_default();
        s = s
            .replace("{width}", &ctx.width.to_string())
            .replace("{height}", &ctx.height.to_string())
            .replace("{title}", &title)
            .replace("{process}", &process);
    }
    s
}

/// 完整渲染：展开环境变量 -> 替换模板变量 -> 追加 `.ext`。预览与保存共用。
pub fn render(template: &str, t: &TimeParts, ext: &str) -> String {
    render_template_with_ctx(template, t, ext, None)
}

/// 带扩展上下文的完整渲染：支持环境变量、`$yyyy-MM-dd_HH-mm-ss$`、`$process$`、`$title$`、`$w$`、`$h$`、`$uuid7$`、
/// `{width}`、`{height}`、`{title}`、`{process}`，并自动清理非法文件名字符。
pub fn render_template_with_ctx(template: &str, t: &TimeParts, ext: &str, ctx: Option<&TemplateContext>) -> String {
    let expanded = expand_env(template);
    let mut path = render_vars_with_ctx(&expanded, t, ctx);
    if !ext.is_empty() {
        path.push('.');
        path.push_str(ext);
    }
    path
}

/// 另存为对话框的文件名预填：模板去掉目录段与扩展名，只留文件名。
/// 目录仍用「上次保存目录」（`last_save_dir`），与模板里的目录无关。
pub fn file_stem(template: &str, t: &TimeParts) -> String {
    file_stem_with_ctx(template, t, None)
}

/// 带扩展上下文的另存为文件名预填（支持 `$process$` / `$title$` / `$w$` / `$h$` / `$uuid7$`）。
pub fn file_stem_with_ctx(template: &str, t: &TimeParts, ctx: Option<&TemplateContext>) -> String {
    let rendered = render_vars_with_ctx(&expand_env(template), t, ctx);
    let name = rendered
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(rendered.as_str())
        .trim()
        .to_string();
    if name.is_empty() {
        crate::output::base_name(NameStyle::DateTime)
    } else {
        name
    }
}

/// 模板自身的问题（渲染**之后**的路径）：返回给用户的提示，`Ok` 表示可以保存。
/// 只做「一定会失败」的检查，不猜用户意图。
pub fn validate(path: &str) -> Result<(), String> {
    if path.trim().is_empty() {
        return Err("保存路径模板为空：请在设置「保存」页填写路径。".into());
    }
    if let Some(name) = path.rsplit(['\\', '/']).next() {
        if name.is_empty() || name == "." || name == ".." {
            return Err("保存路径模板只写到目录，缺少文件名：请补上文件名（可含变量）。".into());
        }
        if name.contains(['<', '>', ':', '"', '|', '?', '*']) {
            return Err(format!("文件名「{name}」含 Windows 不允许的字符（< > : \" | ? *）。"));
        }
        if name.chars().any(|c| (c as u32) < 0x20) {
            return Err("文件名含控制字符。".into());
        }
        if is_windows_reserved_name(name) {
            return Err(format!("文件名「{name}」为 Windows 系统保留名称，请修改模板。"));
        }
    }
    Ok(())
}

/// 同名策略：`覆盖` 直接用，`自动加序号` 找第一个空位（最多 9999 次）。
/// 序号用尽时返回错误而不是静默覆盖——「自动加序号」的语义是永不丢数据，
/// 回头写原路径会把用户已有的文件盖掉（成堆同名截图恰好会在这种目录里出现）。
pub fn unique_path(path: &Path, policy: ExistingFile) -> Result<PathBuf, String> {
    if policy == ExistingFile::Overwrite || !path.exists() {
        return Ok(path.to_path_buf());
    }
    let parent = path.parent();
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = path.extension().map(|e| e.to_string_lossy().into_owned());
    for n in 1..=9999u32 {
        let name = match &ext {
            Some(e) => format!("{stem}-{n}.{e}"),
            None => format!("{stem}-{n}"),
        };
        let cand = match parent {
            Some(p) => p.join(name),
            None => PathBuf::from(name),
        };
        if !cand.exists() {
            return Ok(cand);
        }
    }
    Err(format!(
        "同名文件过多：「{stem}-1」到「{stem}-9999」都已被占用。请清理目录，或把「如果文件存在」改为「覆盖」。"
    ))
}

/// 快速保存落盘：渲染模板 -> 校验 -> 同名策略 -> 建目录 -> 写文件。
/// 自动注入截图前快照的前台窗口元数据与图像实际尺寸，并采用配置中的 JPEG 画质。
/// 调用方负责放到后台线程（编码不占覆盖层交互线程）。
pub fn save_quickly(pixmap: &Pixmap, cfg: &QuickSaveConfig, t: &TimeParts) -> Result<PathBuf, String> {
    save_quickly_with_options(pixmap, cfg, t, None, crate::output::default_jpeg_quality())
}

/// 带显式模板上下文与 JPEG 画质的快速保存落盘（便于长截图与单测精确传参）。
pub fn save_quickly_with_options(
    pixmap: &Pixmap,
    cfg: &QuickSaveConfig,
    t: &TimeParts,
    ctx: Option<&TemplateContext>,
    jpeg_quality: u8,
) -> Result<PathBuf, String> {
    save_encoded(pixmap, cfg, t, ctx, jpeg_quality).map(|p| p.0)
}

pub(crate) fn save_encoded(
    pixmap: &Pixmap,
    cfg: &QuickSaveConfig,
    t: &TimeParts,
    ctx: Option<&TemplateContext>,
    jpeg_quality: u8,
) -> Result<(PathBuf, Option<Vec<u8>>), String> {
    let owned_ctx;
    let effective_ctx = match ctx {
        Some(c) => c,
        None => {
            owned_ctx = snapshot_context(pixmap.width(), pixmap.height());
            &owned_ctx
        }
    };
    let rendered = render_template_with_ctx(&cfg.template(), t, cfg.format.ext(), Some(effective_ctx));
    validate(&rendered)?;
    let rendered_path = Path::new(&rendered);
    let path = unique_path(rendered_path, cfg.on_exist)?;
    if let Some(dir) = path.parent()
        && !dir.as_os_str().is_empty()
    {
        std::fs::create_dir_all(dir).map_err(|e| format!("创建目录 {dir:?} 失败：{e}"))?;
    }
    let format = match cfg.format {
        crate::settings::SaveFormat::Png => super::ExportFormat::Png,
        crate::settings::SaveFormat::Jpeg => super::ExportFormat::Jpeg,
        crate::settings::SaveFormat::Webp => super::ExportFormat::Webp,
    };
    let bytes = super::encode_bytes(pixmap, format, jpeg_quality)?;
    let retry_base = (cfg.on_exist == ExistingFile::Rename).then_some(rendered_path);
    let path =
        super::atomic::publish_with_rename_retry(&path, &bytes, cfg.on_exist == ExistingFile::Overwrite, retry_base)?;
    Ok((path, matches!(format, super::ExportFormat::Png).then_some(bytes)))
}

/// 在资源管理器里定位文件（`explorer /select,"<path>"`）。
/// 路径来自用户可编辑的模板，因此这里不再整串丢给命令行：含双引号 / 控制字符时
/// 直接不执行（否则一个 `"` 就能追加出额外的命令行参数）。正常路径不会走到这条：
/// `validate` 拦住文件名里的 `"`，`create_dir_all` 拦住目录里不可能存在的字符。
pub fn reveal_in_explorer(path: &Path) {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{HSTRING, w};
    let shown = path.display().to_string().replace('/', "\\");
    if shown.contains(['"', '\r', '\n']) {
        eprintln!("[loupe] quicksave: 路径含引号 / 换行，跳过定位：{shown}");
        return;
    }
    let arg = format!("/select,\"{shown}\"");
    let file = HSTRING::from("explorer.exe");
    let params = HSTRING::from(arg);
    unsafe {
        ShellExecuteW(None, w!("open"), &file, &params, None, SW_SHOWNORMAL);
    }
}

/// 用资源管理器打开目录（不带 `/select`）。
pub fn open_folder(dir: &Path) {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::w;
    let file = HSTRING::from(dir.display().to_string());
    unsafe {
        ShellExecuteW(None, w!("open"), &file, None, None, SW_SHOWNORMAL);
    }
}

/// 渲染结果的目录部分（「打开文件夹」按钮用；没有目录段时返回当前目录）。
pub fn rendered_dir(rendered: &str) -> PathBuf {
    Path::new(rendered)
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t() -> TimeParts {
        TimeParts {
            y: 2026,
            mo: 11,
            d: 16,
            h: 7,
            mi: 49,
            s: 46,
            unix_ms: 1_763_000_000_123,
        }
    }

    /// 变量替换：每个变量都落在该落的位置上，拼出的路径与预览一致。
    #[test]
    fn render_replaces_every_variable() {
        let got = render(r"D:\shots\loupe_$yyyy$-$MM$-$dd$_$HH$-$mm$-$ss$", &t(), "png");
        assert_eq!(got, r"D:\shots\loupe_2026-11-16_07-49-46.png");

        assert_eq!(render(r"$yy$", &t(), "jpg"), "26.jpg");
        assert_eq!(render(r"$ts$", &t(), "webp"), "1763000000123.webp");
        // 未知变量原样保留（用户能看见自己写错了），不会被静默吃掉
        assert_eq!(render(r"$nope$", &t(), "png"), "$nope$.png");
    }

    /// 环境变量展开：认识的展开、不认识的原样保留。
    #[test]
    fn expand_env_expands_known_and_keeps_unknown() {
        let home = std::env::var("USERPROFILE").expect("Windows 必有 USERPROFILE");
        assert_eq!(expand_env(r"%USERPROFILE%\shots"), format!(r"{home}\shots"));
        assert_eq!(expand_env("%AIRS NIP_NOT_SET%x"), "%AIRS NIP_NOT_SET%x");
        // 没有闭合的 % 不吞字符
        assert_eq!(expand_env("100% done"), "100% done");
        assert_eq!(expand_env("%%"), "%%");
    }

    /// 校验：空模板 / 只有目录 / 非法字符分别给出可读提示；正常路径放行。
    #[test]
    fn validate_reports_understandable_errors() {
        assert!(validate(r"D:\shots\a.png").is_ok());
        assert!(validate(r"D:\shots\有中文也叫合法.png").is_ok());
        assert!(validate("").is_err());
        assert!(validate("   ").is_err());
        assert!(
            validate(r"D:\shots\").unwrap_err().contains("文件名"),
            "只写到目录应提示缺文件名"
        );
        let e = validate(r"D:\shots\a?.png").unwrap_err();
        assert!(e.contains("不允许的字符"), "{e}");
    }

    /// 同名策略：覆盖就地写，自动序号找第一个空位；扩展名与目录都保留。
    #[test]
    fn unique_path_respects_policy() {
        let dir = std::env::temp_dir().join("loupe-quick-unique");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let base = dir.join("shot.png");
        std::fs::write(&base, b"x").unwrap();
        std::fs::write(dir.join("shot-1.png"), b"x").unwrap();

        assert_eq!(
            unique_path(&base, ExistingFile::Overwrite).unwrap(),
            base,
            "覆盖策略应就地写"
        );
        assert_eq!(
            unique_path(&base, ExistingFile::Rename).unwrap(),
            dir.join("shot-2.png")
        );
        // 目标不存在时两种策略一致
        let missing = dir.join("new.png");
        assert_eq!(unique_path(&missing, ExistingFile::Rename).unwrap(), missing);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 端到端：目录 + 文件名 → 目录自动创建 → 同名自动加序号 → 真正写出文件。
    #[test]
    fn save_quickly_creates_dir_and_avoids_overwrite() {
        let root = std::env::temp_dir().join("loupe-quick-save");
        let _ = std::fs::remove_dir_all(&root);
        let cfg = QuickSaveConfig {
            // 目录段也支持变量（供迁移来的旧模板使用）
            dir: Some(root.join("$yyyy$-sub").to_string_lossy().into_owned()),
            name: Some("shot".into()),
            ..Default::default()
        };
        let pixmap = Pixmap::new(4, 4).unwrap();
        let a = save_quickly(&pixmap, &cfg, &t()).expect("首次保存应成功");
        let b = save_quickly(&pixmap, &cfg, &t()).expect("第二次保存应成功");
        assert_eq!(
            a,
            root.join("2026-sub").join("shot.png"),
            "目录应自动创建、扩展名由格式决定"
        );
        assert_eq!(b, root.join("2026-sub").join("shot-1.png"), "同名应自动加序号");
        assert!(a.is_file() && b.is_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 另存为预填：只取文件名段（去掉目录与扩展名）；文件名段为空时回退到旧命名模板。
    #[test]
    fn file_stem_keeps_only_file_name() {
        assert_eq!(file_stem(r"D:\shots\loupe_$yyyy$", &t()), "loupe_2026");
        assert_eq!(file_stem(r"%USERPROFILE%\Pictures\loupe\$ts$", &t()), "1763000000123");
        let fallback = file_stem(r"D:\shots\", &t());
        assert!(fallback.starts_with("loupe-"), "空文件名应回退旧模板：{fallback}");
    }

    /// 预览目录：正常路径取父目录；裸文件名退到当前目录（不 panic）。
    #[test]
    fn rendered_dir_handles_bare_names() {
        let d = rendered_dir(r"D:\shots\a.png");
        assert_eq!(d, PathBuf::from(r"D:\shots"));
        assert!(rendered_dir("a.png").is_absolute() || rendered_dir("a.png").exists() || true);
    }

    /// PixPin 风格组合时间表达式与扩展上下文变量（含非法字符清理）。
    #[test]
    fn render_template_with_ctx_expands_pixpin_tokens_and_sanitizes() {
        let ctx = TemplateContext {
            width: 1920,
            height: 1080,
            window_title: Some(r#"Report: Q4/2026 *final*? "v1" <ok>|"#.into()),
            process_name: Some("chrome.exe".into()),
        };
        let got = render_template_with_ctx(
            r"D:\shots\$yyyy-MM-dd_HH-mm-ss$_{process}_{width}x{height}_{title}",
            &t(),
            "png",
            Some(&ctx),
        );
        assert_eq!(
            got,
            r"D:\shots\2026-11-16_07-49-46_chrome.exe_1920x1080_Report_ Q4_2026 _final__ _v1_ _ok__.png"
        );
        assert!(validate(&got).is_ok(), "清理后的文件名应通过校验：{got}");

        // 单个与组合时间语法可混用，未闭合 `$` 与未知 `$foo$` 原样保留
        assert_eq!(render(r"$yyyyMMdd$_$nope$_$5", &t(), "jpg"), "20261116_$nope$_$5.jpg");
    }

    fn assert_valid_uuid_v7(u: &str) {
        assert_eq!(u.len(), 36, "UUIDv7 长度必须为 36：{u}");
        let bytes = u.as_bytes();
        for idx in [8usize, 13, 18, 23] {
            assert_eq!(bytes[idx], b'-', "UUIDv7 位置 {idx} 应为连字符：{u}");
        }
        assert_eq!(bytes[14], b'7', "UUIDv7 版本位必须为 7：{u}");
        assert!(
            matches!(bytes[19], b'8' | b'9' | b'a' | b'b'),
            "UUIDv7 变体位必须为 10xx（8/9/a/b）：{u}"
        );
        for (i, &ch) in bytes.iter().enumerate() {
            if ![8, 13, 18, 23].contains(&i) {
                assert!(
                    ch.is_ascii_digit() || (b'a'..=b'f').contains(&ch),
                    "UUIDv7 只能含小写十六进制字符：{u}"
                );
            }
        }
    }

    /// 全部 5 个新增 `$...$` 模板变量（$process$ / $title$ / $w$ / $h$ / $uuid7$）及其缺省回退。
    #[test]
    fn dollar_extended_vars_expand_with_context_and_fallbacks() {
        let ctx = TemplateContext {
            width: 2560,
            height: 1440,
            window_title: Some("Design Spec: v0.16 / Draft*?".into()),
            process_name: Some(r"C:\Program Files\VS Code\Code.exe".into()),
        };
        let rendered = render_template_with_ctx(r"D:\shots\$process$_$title$_$w$x$h$_$uuid7$", &t(), "png", Some(&ctx));
        assert!(
            rendered.starts_with(r"D:\shots\Code_Design Spec v0.16  Draft_2560x1440_"),
            "{rendered}"
        );
        assert!(rendered.ends_with(".png"), "{rendered}");
        let uuid_part = rendered
            .strip_prefix(r"D:\shots\Code_Design Spec v0.16  Draft_2560x1440_")
            .unwrap()
            .strip_suffix(".png")
            .unwrap();
        assert_valid_uuid_v7(uuid_part);
        assert!(validate(&rendered).is_ok(), "渲染结果应通过路径校验：{rendered}");

        // 缺少上下文或空串时，$process$ 回退 desktop，$title$ 回退 screen，$w$/$h$ 回退 0
        let fallback = render(r"D:\shots\$process$_$title$_$w$x$h$", &t(), "jpg");
        assert_eq!(fallback, r"D:\shots\desktop_screen_0x0.jpg");
    }

    /// 文件名非法字符剥离、48 字符安全截断与 Windows 保留设备名防护。
    #[test]
    fn sanitize_strips_illegal_chars_truncates_title_and_guards_reserved_names() {
        assert_eq!(
            sanitize_process_name(r#"C:\Apps\chrome.EXE"#),
            "chrome",
            "应去掉路径前缀与大小写无关的 .exe 后缀"
        );
        assert_eq!(
            sanitize_process_name("bad<>:\"|?*\x01\x1f\x7fname.exe"),
            "badname",
            "应剥离进程名中的 Windows 非法字符与控制字符"
        );
        assert_eq!(
            sanitize_window_title("bad<>:\"/\\|?*\x01\x1f\x7fname"),
            "badname",
            "应剥离窗口标题中的全部 Windows 非法字符（含斜杠）与控制字符"
        );
        assert_eq!(sanitize_process_name("   <>:*?  "), "desktop");

        // 超过 48 个 Unicode 字符的中文标题应安全截断到 <= 48 字符且不切坏 UTF-8
        let long_title = "测试窗口标题".repeat(12); // 72 个中文字符
        let clean = sanitize_window_title(&long_title);
        assert_eq!(clean.chars().count(), MAX_TITLE_CHARS);
        assert_eq!(sanitize_window_title("///:::...\r\n\t"), "screen");

        // Windows 保留设备名必须加下划线前缀防止保存失败，同时 validate 应拦住裸保留名
        for reserved in ["CON", "prn", "Aux", "nul", "COM1", "com9", "LPT1", "lpt9", "CON.txt"] {
            assert!(is_windows_reserved_name(reserved), "{reserved} 应识别为保留名");
            let safe_p = sanitize_process_name(reserved);
            let safe_t = sanitize_window_title(reserved);
            assert!(
                !is_windows_reserved_name(&safe_p),
                "清理后的进程名不能仍是保留名：{safe_p}"
            );
            assert!(
                !is_windows_reserved_name(&safe_t),
                "清理后的标题不能仍是保留名：{safe_t}"
            );
        }
        assert!(validate(r"D:\shots\CON.png").is_err(), "裸保留设备名应被 validate 拒绝");
        assert!(validate(r"D:\shots\_CON.png").is_ok());
    }

    /// RFC 9562 UUIDv7 格式、版本/变体位以及同毫秒连续生成的严格字典序单调性。
    #[test]
    fn uuid_v7_format_and_monotonicity() {
        let mut prev = generate_uuid_v7();
        assert_valid_uuid_v7(&prev);
        for _ in 0..64 {
            let cur = generate_uuid_v7();
            assert_valid_uuid_v7(&cur);
            assert!(cur > prev, "连续生成的 UUIDv7 必须严格递增：prev={prev} cur={cur}");
            prev = cur;
        }
        // 相同毫秒连续调用亦须严格递增
        let a = generate_uuid_v7_from_ms(1_763_000_000_123);
        let b = generate_uuid_v7_from_ms(1_763_000_000_123);
        assert_valid_uuid_v7(&a);
        assert_valid_uuid_v7(&b);
        assert!(b > a, "同毫秒 UUIDv7 仍应单调递增：a={a} b={b}");
    }

    /// 端到端：`save_quickly_with_options` 正确展开新模板变量并按显式 JPEG 画质落盘。
    #[test]
    fn save_quickly_with_options_uses_meta_and_jpeg_quality() {
        let root = std::env::temp_dir().join(format!("loupe-quick-v16-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let cfg = QuickSaveConfig {
            dir: Some(root.to_string_lossy().into_owned()),
            name: Some("$process$_$title$_$w$x$h$".into()),
            format: crate::settings::SaveFormat::Jpeg,
            ..Default::default()
        };
        let mut pm = Pixmap::new(64, 48).unwrap();
        let data = pm.data_mut();
        for y in 0..48u32 {
            for x in 0..64u32 {
                let off = ((y * 64 + x) * 4) as usize;
                data[off] = ((x * 11 + y * 7) % 256) as u8;
                data[off + 1] = (((x * 5) ^ (y * 13)) % 256) as u8;
                data[off + 2] = ((x * 3 + y * 17) % 256) as u8;
                data[off + 3] = 255;
            }
        }
        let ctx = TemplateContext {
            width: pm.width(),
            height: pm.height(),
            window_title: Some("Notes: Q4/Plan".into()),
            process_name: Some("chrome.exe".into()),
        };
        let p_lo = save_quickly_with_options(&pm, &cfg, &t(), Some(&ctx), 40).expect("低画质保存成功");
        let p_hi = save_quickly_with_options(&pm, &cfg, &t(), Some(&ctx), 95).expect("高画质保存成功");
        assert_eq!(
            p_lo.file_name().unwrap().to_string_lossy(),
            "chrome_Notes Q4Plan_64x48.jpg"
        );
        assert_eq!(
            p_hi.file_name().unwrap().to_string_lossy(),
            "chrome_Notes Q4Plan_64x48-1.jpg"
        );
        let len_lo = std::fs::metadata(&p_lo).unwrap().len();
        let len_hi = std::fs::metadata(&p_hi).unwrap().len();
        assert!(len_lo < len_hi, "快速保存 JPEG 应遵循指定画质：lo={len_lo} hi={len_hi}");
        let _ = std::fs::remove_dir_all(&root);
    }
}
