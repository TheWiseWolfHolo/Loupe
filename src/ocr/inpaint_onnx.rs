// SPDX-License-Identifier: GPL-3.0-only
//! 离线 AI 智能擦除引擎（MI-GAN ONNX）与按需模型下载器。
//!
//! 设计约定：
//! - 推理入口 `run_migan_local` 仅在 `--ocr-worker` 子进程中调用，主进程永不加载 `onnxruntime.dll`；
//! - 复用 `rapidocr_core::OcrRuntime` 共享进程内唯一的 ONNX Runtime `Environment`，与 PP-OCR 共存无冲突；
//! - 模型下载走系统 WinHTTP（30s 连接/读取超时，自动跟随 HTTPS 跳转），主源 HuggingFace 失败自动回退
//!   `hf-mirror.com`，流式计算 SHA-256 校验通过后再原子移入目标路径。

use std::ffi::c_void;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use ort::ep;
use ort::session::Session;
use ort::session::builder::GraphOptimizationLevel;
use ort::value::TensorRef;
use rapidocr_core::OcrRuntime;
use sha2::{Digest, Sha256};
use windows::Win32::Foundation::{GetLastError, HWND, LPARAM, WPARAM};
use windows::Win32::Networking::WinHttp::{
    INTERNET_DEFAULT_HTTPS_PORT, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE,
    WINHTTP_OPTION_CONNECT_TIMEOUT, WINHTTP_OPTION_RECEIVE_TIMEOUT, WINHTTP_QUERY_CONTENT_LENGTH,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen,
    WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetOption,
};
use windows::Win32::Storage::FileSystem::{MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use windows::core::{PCWSTR, w};

pub const MIGAN_FILENAME: &str = "migan_pipeline_v2.onnx";
pub const MIGAN_SHA256: &str = "6f1f3530a1a2324b19752018ce756088b07973cda8d7d890034ace5c8a48c40b";
pub const MIGAN_SIZE_BYTES: u64 = 28_079_181;

const MIGAN_PRIMARY_URL: &str = "https://huggingface.co/andraniksargsyan/migan/resolve/406830d0fa60666da0071c342ad2fbc8f30c5c64/migan_pipeline_v2.onnx";
const MIGAN_FALLBACK_URL: &str = "https://hf-mirror.com/andraniksargsyan/migan/resolve/406830d0fa60666da0071c342ad2fbc8f30c5c64/migan_pipeline_v2.onnx";

const CONNECT_TIMEOUT_MS: i32 = 30_000;
const RECEIVE_TIMEOUT_MS: i32 = 30_000;
const DOWNLOAD_CHUNK_BYTES: usize = 64 * 1024;
/// 允许的内容长度上限（略高于精确体积，拦截异常超大响应）。
const MAX_DOWNLOAD_BYTES: u64 = MIGAN_SIZE_BYTES + 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DownloadStatus {
    Idle,
    Downloading(u8),
    Ready,
    Failed(String),
}

static DOWNLOAD_STATE: Mutex<DownloadStatus> = Mutex::new(DownloadStatus::Idle);

#[derive(Clone, Debug, PartialEq, Eq)]
struct VerifiedModelCache {
    path: PathBuf,
    mtime: Option<SystemTime>,
    size: u64,
    expected_sha256: String,
    valid: bool,
}

static VERIFIED_MODEL_CACHE: Mutex<Option<VerifiedModelCache>> = Mutex::new(None);

/// 返回 MI-GAN 模型文件位置：优先已安装文件（配置目录 `models\` 或可执行文件旁 `models\`），
/// 均未安装时返回配置目录 `models\migan_pipeline_v2.onnx` 作为默认下载落点。
pub fn model_path() -> PathBuf {
    let primary = crate::settings::Config::config_dir()
        .join("models")
        .join(MIGAN_FILENAME);
    if is_valid_model_file(&primary) {
        return primary;
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(bundled) = exe.parent().map(|d| d.join("models").join(MIGAN_FILENAME))
        && is_valid_model_file(&bundled)
    {
        return bundled;
    }
    primary
}

fn verify_file_sha256(path: &Path, expected_size: u64, expected_sha256: &str) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; DOWNLOAD_CHUNK_BYTES];
    let mut total: u64 = 0;
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                total = total.saturating_add(n as u64);
                if total > expected_size {
                    return false;
                }
                hasher.update(&buf[..n]);
            }
            Err(_) => return false,
        }
    }
    if total != expected_size {
        return false;
    }
    encode_hex_lower(&hasher.finalize()).eq_ignore_ascii_case(expected_sha256)
}

fn verify_model_file_with_cache(
    path: &Path,
    expected_size: u64,
    expected_sha256: &str,
    cache: &Mutex<Option<VerifiedModelCache>>,
) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    let size = meta.len();
    if !meta.is_file() || size != expected_size {
        return false;
    }
    let mtime = meta.modified().ok();
    if let Ok(guard) = cache.lock()
        && let Some(entry) = guard.as_ref()
        && entry.path == path
        && entry.mtime == mtime
        && entry.size == size
        && entry.expected_sha256.eq_ignore_ascii_case(expected_sha256)
    {
        return entry.valid;
    }

    let valid = verify_file_sha256(path, expected_size, expected_sha256);
    if let Ok(mut guard) = cache.lock() {
        *guard = Some(VerifiedModelCache {
            path: path.to_path_buf(),
            mtime,
            size,
            expected_sha256: expected_sha256.to_ascii_lowercase(),
            valid,
        });
    }
    valid
}

/// 校验既有模型文件的精确体积与流式 SHA-256（按 `(path, mtime, size)` 进程内缓存一次结果）。
pub(crate) fn is_valid_model_file_with_spec(path: &Path, expected_size: u64, expected_sha256: &str) -> bool {
    verify_model_file_with_cache(path, expected_size, expected_sha256, &VERIFIED_MODEL_CACHE)
}

fn is_valid_model_file(path: &Path) -> bool {
    is_valid_model_file_with_spec(path, MIGAN_SIZE_BYTES, MIGAN_SHA256)
}

/// 检查 MI-GAN 离线模型是否已完整就绪。
pub fn is_model_installed() -> bool {
    is_valid_model_file(&model_path())
}

/// 检查本地是否能定位到 `onnxruntime.dll`（与 `worker.rs` 使用相同的 `ocr::model_dir()` 探测，不加载 DLL）。
pub fn is_runtime_available() -> bool {
    super::rapid::find_ort_dylib(&super::model_dir()).is_some()
}

/// 查询当前模型下载/就绪状态（供设置面板实时展示）。
pub fn download_status() -> DownloadStatus {
    let guard = DOWNLOAD_STATE.lock().unwrap_or_else(|e| e.into_inner());
    if matches!(*guard, DownloadStatus::Downloading(_)) {
        return guard.clone();
    }
    if is_model_installed() {
        return DownloadStatus::Ready;
    }
    match &*guard {
        DownloadStatus::Ready => DownloadStatus::Idle,
        other => other.clone(),
    }
}

/// 启动后台 WinHTTP 下载（HuggingFace 固定提交地址失败时自动回退 `hf-mirror.com`），
/// 流式校验 SHA-256 与 `MIGAN_SHA256` 一致后原子移入 `model_path()`，
/// 并在进度变化与结束时向指定窗口投递 `notify_msg`。
/// 若已在下载中或模型已就绪，返回 `false`。
pub fn start_download_async(notify_hwnd: isize, notify_msg: u32) -> bool {
    {
        let mut guard = DOWNLOAD_STATE.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(*guard, DownloadStatus::Downloading(_)) {
            return false;
        }
        if is_model_installed() {
            *guard = DownloadStatus::Ready;
            return false;
        }
        *guard = DownloadStatus::Downloading(0);
    }
    post_notify(notify_hwnd, notify_msg);

    let dest = model_path();
    let spawn = std::thread::Builder::new()
        .name("loupe-migan-dl".into())
        .spawn(move || {
            let outcome = download_migan_to(&dest, |pct| {
                let mut changed = false;
                {
                    let mut guard = DOWNLOAD_STATE.lock().unwrap_or_else(|e| e.into_inner());
                    if *guard != DownloadStatus::Downloading(pct) {
                        *guard = DownloadStatus::Downloading(pct);
                        changed = true;
                    }
                }
                if changed {
                    post_notify(notify_hwnd, notify_msg);
                }
            });
            {
                let mut guard = DOWNLOAD_STATE.lock().unwrap_or_else(|e| e.into_inner());
                *guard = match outcome {
                    Ok(()) => DownloadStatus::Ready,
                    Err(err) => DownloadStatus::Failed(err),
                };
            }
            post_notify(notify_hwnd, notify_msg);
        });

    if let Err(e) = spawn {
        let mut guard = DOWNLOAD_STATE.lock().unwrap_or_else(|e| e.into_inner());
        *guard = DownloadStatus::Failed(format!("启动下载线程失败: {e}"));
        post_notify(notify_hwnd, notify_msg);
        return false;
    }
    true
}

fn post_notify(notify_hwnd: isize, notify_msg: u32) {
    if notify_hwnd == 0 {
        return;
    }
    unsafe {
        let _ = PostMessageW(Some(HWND(notify_hwnd as *mut _)), notify_msg, WPARAM(0), LPARAM(0));
    }
}

// ---------------------------------------------------------------- WinHTTP 流式下载与校验

struct WinHttpHandle(*mut c_void);

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

struct TempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn wide_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn split_https_url(url: &str) -> Option<(String, String)> {
    let rest = url.strip_prefix("https://")?;
    let (host, path) = match rest.split_once('/') {
        Some((h, p)) => (h, format!("/{p}")),
        None => (rest, "/".to_string()),
    };
    if host.is_empty() {
        return None;
    }
    let host = host.split(':').next().unwrap_or(host).to_string();
    Some((host, path))
}

unsafe fn set_winhttp_timeout(handle: *mut c_void, option: u32, ms: i32) {
    let bytes = ms.to_le_bytes();
    unsafe {
        let _ = WinHttpSetOption(Some(handle), option, Some(&bytes));
    }
}

fn query_status_code(request: *mut c_void) -> Result<u32, String> {
    let mut code = 0u32;
    let mut len = std::mem::size_of::<u32>() as u32;
    unsafe {
        WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut code as *mut u32 as *mut c_void),
            &mut len,
            std::ptr::null_mut(),
        )
        .map_err(|e| format!("读取 HTTP 状态码失败: {e}"))?;
    }
    Ok(code)
}

fn query_content_length(request: *mut c_void) -> Option<u64> {
    let mut len = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    let ok = unsafe {
        WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut len as *mut u32 as *mut c_void),
            &mut size,
            std::ptr::null_mut(),
        )
        .is_ok()
    };
    (ok && len > 0).then_some(u64::from(len))
}

fn download_migan_to(dest: &Path, mut on_progress: impl FnMut(u8)) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建模型目录失败: {e}"))?;
    }
    let staged = dest.with_extension(format!("onnx.{}.download", std::process::id()));
    let urls = [MIGAN_PRIMARY_URL, MIGAN_FALLBACK_URL];
    let mut last_err = String::from("下载失败");

    for (idx, url) in urls.iter().enumerate() {
        if idx > 0 {
            on_progress(0);
        }
        let _ = fs::remove_file(&staged);
        let mut guard = TempFileGuard::new(staged.clone());
        match download_and_verify_single(url, &staged, &mut on_progress) {
            Ok(()) => {
                atomic_replace(&staged, dest)?;
                guard.disarm();
                if let Ok(mut cache) = VERIFIED_MODEL_CACHE.lock() {
                    *cache = None;
                }
                return Ok(());
            }
            Err(err) => {
                last_err = err;
            }
        }
    }
    Err(last_err)
}

fn download_and_verify_single(url: &str, staged: &Path, on_progress: &mut impl FnMut(u8)) -> Result<(), String> {
    let (host, path) = split_https_url(url).ok_or_else(|| format!("无效的 HTTPS 地址: {url}"))?;
    let agent = wide_nul("loupe-model-downloader");
    let host_w = wide_nul(&host);
    let path_w = wide_nul(&path);

    let mut file = File::create(staged).map_err(|e| format!("创建临时文件失败: {e}"))?;
    let mut hasher = Sha256::new();
    let mut received: u64 = 0;

    unsafe {
        let session = WinHttpHandle(WinHttpOpen(
            PCWSTR(agent.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ));
        if session.0.is_null() {
            return Err("WinHttpOpen 失败".into());
        }
        set_winhttp_timeout(session.0, WINHTTP_OPTION_CONNECT_TIMEOUT, CONNECT_TIMEOUT_MS);
        set_winhttp_timeout(session.0, WINHTTP_OPTION_RECEIVE_TIMEOUT, RECEIVE_TIMEOUT_MS);

        let connect = WinHttpHandle(WinHttpConnect(
            session.0,
            PCWSTR(host_w.as_ptr()),
            INTERNET_DEFAULT_HTTPS_PORT,
            0,
        ));
        if connect.0.is_null() {
            return Err(format!("无法连接 {host}"));
        }

        let request = WinHttpHandle(WinHttpOpenRequest(
            connect.0,
            w!("GET"),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        ));
        if request.0.is_null() {
            return Err("WinHttpOpenRequest 失败".into());
        }

        let headers: Vec<u16> = "Accept: */*\r\n".encode_utf16().collect();
        if WinHttpSendRequest(request.0, Some(&headers), None, 0, 0, 0).is_err() {
            let err = GetLastError();
            return Err(format!("请求 {host} 失败 (错误码 {})", err.0));
        }
        if WinHttpReceiveResponse(request.0, std::ptr::null_mut()).is_err() {
            let err = GetLastError();
            return Err(format!("{host} 未响应 (错误码 {})", err.0));
        }

        let status = query_status_code(request.0)?;
        if !(200..300).contains(&status) {
            return Err(format!("{host} 返回 HTTP {status}"));
        }
        let total = query_content_length(request.0).unwrap_or(MIGAN_SIZE_BYTES).max(1);

        let mut buf = vec![0u8; DOWNLOAD_CHUNK_BYTES];
        loop {
            let mut read = 0u32;
            if WinHttpReadData(
                request.0,
                buf.as_mut_ptr() as *mut c_void,
                DOWNLOAD_CHUNK_BYTES as u32,
                &mut read,
            )
            .is_err()
            {
                let err = GetLastError();
                return Err(format!("读取下载流失败 (错误码 {})", err.0));
            }
            if read == 0 {
                break;
            }
            let chunk = &buf[..read as usize];
            received = received.saturating_add(chunk.len() as u64);
            if received > MAX_DOWNLOAD_BYTES {
                return Err("下载文件超过预期大小，已中止".into());
            }
            file.write_all(chunk).map_err(|e| format!("写入模型文件失败: {e}"))?;
            hasher.update(chunk);

            // 校验完成前上限停在 99%，避免尚未验签就显示 100%
            let pct = ((received.saturating_mul(100)) / total).min(99) as u8;
            on_progress(pct);
        }
    }

    file.flush().map_err(|e| format!("刷新模型文件失败: {e}"))?;
    drop(file);

    if received != MIGAN_SIZE_BYTES {
        return Err(format!(
            "模型体积异常: 期望 {MIGAN_SIZE_BYTES} 字节，实际 {received} 字节"
        ));
    }
    let actual_hex = encode_hex_lower(&hasher.finalize());
    if actual_hex != MIGAN_SHA256 {
        return Err("模型 SHA-256 校验失败".into());
    }
    Ok(())
}

fn encode_hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn atomic_replace(src: &Path, dst: &Path) -> Result<(), String> {
    let src_w: Vec<u16> = src.as_os_str().encode_wide().chain([0]).collect();
    let dst_w: Vec<u16> = dst.as_os_str().encode_wide().chain([0]).collect();
    unsafe {
        MoveFileExW(
            PCWSTR(src_w.as_ptr()),
            PCWSTR(dst_w.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    }
    .map_err(|e| format!("原子移入模型文件失败: {e}"))
}

// ---------------------------------------------------------------- MI-GAN ONNX 推理（仅子进程调用）

struct CachedSession {
    model_path: PathBuf,
    session: Session,
    used_dml: bool,
}

static MIGAN_SESSION: Mutex<Option<CachedSession>> = Mutex::new(None);

/// 将 HWC RGB (`w*h*3`) 与擦除遮罩 (`w*h`, `>0` 为擦除) 打包为 MI-GAN 约定的 CHW 字节缓冲：
/// - `image`: `[1, 3, H, W]` u8 RGB
/// - `mask`:  `[1, 1, H, W]` u8（MI-GAN 约定：`0 = 擦除重绘`，`255 = 保留原图`）
pub(crate) fn pack_migan_inputs(rgb: &[u8], mask_erase: &[u8], w: u32, h: u32) -> Result<(Vec<u8>, Vec<u8>), String> {
    if w == 0 || h == 0 {
        return Err("MI-GAN 输入图像尺寸不能为空".into());
    }
    let pixels = (w as usize)
        .checked_mul(h as usize)
        .ok_or_else(|| "MI-GAN 输入像素数溢出".to_string())?;
    let rgb_len = pixels
        .checked_mul(3)
        .ok_or_else(|| "MI-GAN RGB 缓冲大小溢出".to_string())?;
    if rgb.len() != rgb_len {
        return Err(format!("MI-GAN RGB 长度不匹配: 期望 {rgb_len}, 实际 {}", rgb.len()));
    }
    if mask_erase.len() != pixels {
        return Err(format!(
            "MI-GAN 遮罩长度不匹配: 期望 {pixels}, 实际 {}",
            mask_erase.len()
        ));
    }

    let mut image_chw = vec![0u8; rgb_len];
    let (plane_r, rest) = image_chw.split_at_mut(pixels);
    let (plane_g, plane_b) = rest.split_at_mut(pixels);
    for (i, px) in rgb.as_chunks::<3>().0.iter().enumerate() {
        plane_r[i] = px[0];
        plane_g[i] = px[1];
        plane_b[i] = px[2];
    }

    let mut mask_chw = vec![255u8; pixels];
    for (dst, &erase) in mask_chw.iter_mut().zip(mask_erase.iter()) {
        if erase > 0 {
            *dst = 0;
        }
    }
    Ok((image_chw, mask_chw))
}

/// 校验 MI-GAN 输出张量形状 `[1, 3, H, W]` 并从 CHW 解包为 HWC RGB (`w*h*3`)。
pub(crate) fn unpack_migan_output(shape: &[i64], data: &[u8], w: u32, h: u32) -> Result<Vec<u8>, String> {
    let expected_shape = [1i64, 3, h as i64, w as i64];
    if shape != expected_shape {
        return Err(format!(
            "MI-GAN 输出形状不匹配: 期望 {expected_shape:?}, 实际 {shape:?}"
        ));
    }
    let pixels = (w as usize)
        .checked_mul(h as usize)
        .ok_or_else(|| "MI-GAN 输出像素数溢出".to_string())?;
    let expected_len = pixels
        .checked_mul(3)
        .ok_or_else(|| "MI-GAN 输出字节数溢出".to_string())?;
    if data.len() != expected_len {
        return Err(format!(
            "MI-GAN 输出长度不匹配: 期望 {expected_len}, 实际 {}",
            data.len()
        ));
    }

    let plane_r = &data[..pixels];
    let plane_g = &data[pixels..pixels * 2];
    let plane_b = &data[pixels * 2..];
    let mut rgb_out = vec![0u8; expected_len];
    for i in 0..pixels {
        let off = i * 3;
        rgb_out[off] = plane_r[i];
        rgb_out[off + 1] = plane_g[i];
        rgb_out[off + 2] = plane_b[i];
    }
    Ok(rgb_out)
}

fn resolve_local_model_file(model_dir: &Path) -> Option<PathBuf> {
    let direct = model_dir.join(MIGAN_FILENAME);
    if is_valid_model_file(&direct) {
        return Some(direct);
    }
    let fallback = model_path();
    if is_valid_model_file(&fallback) {
        return Some(fallback);
    }
    None
}

fn build_migan_session(model_file: &Path, model_dir: &Path, allow_dml: bool) -> Result<(Session, bool), String> {
    let runtime = match super::rapid::find_ort_dylib(model_dir) {
        Some(dll) => {
            OcrRuntime::load_from(&dll).map_err(|e| format!("加载 ONNX Runtime 失败 ({}): {e}", dll.display()))?
        }
        None => OcrRuntime::new().map_err(|e| format!("初始化 ONNX Runtime 失败: {e}"))?,
    };

    let threads = std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, 8))
        .unwrap_or(4);

    // 1) 优先 DirectML（显存/算力加速，必须关闭 parallel_execution 与 memory_pattern）
    if allow_dml
        && let Ok(builder) = Session::builder(runtime.environment())
        && let Ok(builder) = builder.with_optimization_level(GraphOptimizationLevel::Level3)
        && let Ok(builder) = builder.with_intra_threads(threads)
        && let Ok(builder) = builder.with_inter_threads(1)
        && let Ok(builder) = builder.with_parallel_execution(false)
        && let Ok(builder) = builder.with_memory_pattern(false)
        && let Ok(mut builder) = builder.with_execution_providers([
            ep::DirectML::default().build().error_on_failure(),
            ep::CPU::default().with_arena_allocator(true).build(),
        ])
        && let Ok(session) = builder.commit_from_file(model_file)
    {
        return Ok((session, true));
    }

    // 2) 静默回退多线程 CPU EP
    let session = Session::builder(runtime.environment())
        .map_err(|e| format!("创建 MI-GAN 会话构造器失败: {e}"))?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(|e| format!("设置 MI-GAN 优化等级失败: {e}"))?
        .with_intra_threads(threads)
        .map_err(|e| format!("设置 MI-GAN 线程数失败: {e}"))?
        .with_inter_threads(1)
        .map_err(|e| format!("设置 MI-GAN 间线程数失败: {e}"))?
        .with_parallel_execution(false)
        .map_err(|e| format!("设置 MI-GAN 执行模式失败: {e}"))?
        .with_memory_pattern(false)
        .map_err(|e| format!("设置 MI-GAN 内存模式失败: {e}"))?
        .with_execution_providers([ep::CPU::default().with_arena_allocator(true).build()])
        .map_err(|e| format!("配置 MI-GAN CPU 执行提供器失败: {e}"))?
        .commit_from_file(model_file)
        .map_err(|e| format!("加载 MI-GAN 模型失败 ({}): {e}", model_file.display()))?;
    Ok((session, false))
}

/// 在 `--ocr-worker` 子进程内执行 MI-GAN ONNX 推理（主进程禁止直接调用）。
/// `rgb` 为 HWC RGB (`w*h*3`)，`mask_erase` 为擦除遮罩 (`w*h`, `>0` 表示擦除)。
pub fn run_migan_local(rgb: &[u8], mask_erase: &[u8], w: u32, h: u32, model_dir: &Path) -> Result<Vec<u8>, String> {
    let model_file = resolve_local_model_file(model_dir).ok_or_else(|| "未安装 MI-GAN 离线模型".to_string())?;
    let (image_chw, mask_chw) = pack_migan_inputs(rgb, mask_erase, w, h)?;

    let mut guard = MIGAN_SESSION.lock().map_err(|_| "MI-GAN 会话锁异常".to_string())?;
    let need_init = match guard.as_ref() {
        Some(cached) => cached.model_path != model_file,
        None => true,
    };
    if need_init {
        let (session, used_dml) = build_migan_session(&model_file, model_dir, true)?;
        *guard = Some(CachedSession {
            model_path: model_file.clone(),
            session,
            used_dml,
        });
    }

    let run_once = |session: &mut Session| -> Result<Vec<u8>, String> {
        let img_tensor = TensorRef::from_array_view(([1usize, 3, h as usize, w as usize], image_chw.as_slice()))
            .map_err(|e| format!("构造 MI-GAN 图像张量失败: {e}"))?;
        let mask_tensor = TensorRef::from_array_view(([1usize, 1, h as usize, w as usize], mask_chw.as_slice()))
            .map_err(|e| format!("构造 MI-GAN 遮罩张量失败: {e}"))?;
        let outputs = session
            .run(ort::inputs!["image" => img_tensor, "mask" => mask_tensor])
            .map_err(|e| format!("MI-GAN 推理执行失败: {e}"))?;
        let out_val = if let Some(val) = outputs.get("result") {
            val
        } else if outputs.len() > 0 {
            &outputs[0]
        } else {
            return Err("MI-GAN 模型未返回任何输出".into());
        };
        let (shape, data) = out_val
            .try_extract_tensor::<u8>()
            .map_err(|e| format!("提取 MI-GAN 输出张量失败: {e}"))?;
        unpack_migan_output(shape, data, w, h)
    };

    let used_dml = guard.as_ref().is_some_and(|c| c.used_dml);
    match run_once(&mut guard.as_mut().expect("MI-GAN 会话已初始化").session) {
        Ok(rgb_out) => Ok(rgb_out),
        Err(first_err) if used_dml => {
            // DirectML 执行失败（如驱动重置/算子回退失败）：清除失效会话并单次回落至纯 CPU 会话
            *guard = None;
            let (mut cpu_session, _) = build_migan_session(&model_file, model_dir, false)?;
            let rgb_out = run_once(&mut cpu_session).map_err(|_| first_err)?;
            *guard = Some(CachedSession {
                model_path: model_file,
                session: cpu_session,
                used_dml: false,
            });
            Ok(rgb_out)
        }
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_and_unpack_migan_chw_hwc_roundtrip_and_mask_polarity() {
        let (w, h) = (3u32, 2u32);
        // 6 个不同 RGB 像素，验证通道平面拆分与还原严格一一对应
        let rgb: Vec<u8> = vec![
            10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120, 130, 140, 150, 160, 170, 180,
        ];
        // mask_erase: 非零表示擦除，0 表示保留
        let mask_erase: Vec<u8> = vec![0, 1, 255, 0, 42, 0];

        let (img_chw, mask_chw) = pack_migan_inputs(&rgb, &mask_erase, w, h).expect("打包成功");
        assert_eq!(img_chw.len(), 18);
        assert_eq!(&img_chw[0..6], &[10, 40, 70, 100, 130, 160], "R 平面顺序错误");
        assert_eq!(&img_chw[6..12], &[20, 50, 80, 110, 140, 170], "G 平面顺序错误");
        assert_eq!(&img_chw[12..18], &[30, 60, 90, 120, 150, 180], "B 平面顺序错误");

        // MI-GAN 约定：mask_erase > 0 -> 0u8（擦除），mask_erase == 0 -> 255u8（保留）
        assert_eq!(mask_chw, vec![255, 0, 0, 255, 0, 255]);

        let back = unpack_migan_output(&[1, 3, h as i64, w as i64], &img_chw, w, h).expect("解包成功");
        assert_eq!(back, rgb);
    }

    #[test]
    fn pack_and_unpack_reject_invalid_shapes_and_lengths() {
        assert!(pack_migan_inputs(&[], &[], 0, 2).is_err());
        assert!(pack_migan_inputs(&[0; 5], &[0; 2], 2, 1).is_err());
        assert!(pack_migan_inputs(&[0; 6], &[0; 1], 2, 1).is_err());

        assert!(unpack_migan_output(&[1, 3, 2, 2], &[0; 12], 3, 2).is_err());
        assert!(unpack_migan_output(&[1, 1, 2, 3], &[0; 18], 3, 2).is_err());
        assert!(unpack_migan_output(&[1, 3, 2, 3], &[0; 17], 3, 2).is_err());
    }

    #[test]
    fn url_splitter_and_hex_encoder_behave_strictly() {
        assert_eq!(
            split_https_url(MIGAN_PRIMARY_URL),
            Some((
                "huggingface.co".to_string(),
                "/andraniksargsyan/migan/resolve/406830d0fa60666da0071c342ad2fbc8f30c5c64/migan_pipeline_v2.onnx"
                    .to_string()
            ))
        );
        assert_eq!(
            split_https_url(MIGAN_FALLBACK_URL),
            Some((
                "hf-mirror.com".to_string(),
                "/andraniksargsyan/migan/resolve/406830d0fa60666da0071c342ad2fbc8f30c5c64/migan_pipeline_v2.onnx"
                    .to_string()
            ))
        );
        assert_eq!(split_https_url("http://example.com/model.onnx"), None);
        assert_eq!(encode_hex_lower(&[0x00, 0xab, 0xff]), "00abff");
        assert_eq!(MIGAN_SHA256.len(), 64);
    }

    #[test]
    fn existing_model_verification_rejects_same_size_corrupt_file_and_caches_valid_result() {
        let stamp = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("loupe-migan-verify-{}-{stamp}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();

        // 1. 合法模型文件通过精确体积与 SHA-256 校验，并命中缓存
        let good_bytes = b"migan-valid-model-fixture-0123456789abcdef";
        let expected_sha = encode_hex_lower(&Sha256::digest(good_bytes));
        let good_path = dir.join("good.onnx");
        fs::write(&good_path, good_bytes).unwrap();
        assert!(is_valid_model_file_with_spec(
            &good_path,
            good_bytes.len() as u64,
            &expected_sha
        ));
        assert!(is_valid_model_file_with_spec(
            &good_path,
            good_bytes.len() as u64,
            &expected_sha
        ));

        // 2. 同体积但字节被篡改的损坏文件必须被拒绝
        let mut bad_bytes = good_bytes.to_vec();
        bad_bytes[0] ^= 0xff;
        assert_eq!(bad_bytes.len(), good_bytes.len());
        let bad_path = dir.join("same-size-corrupt.onnx");
        fs::write(&bad_path, &bad_bytes).unwrap();
        assert!(
            !is_valid_model_file_with_spec(&bad_path, good_bytes.len() as u64, &expected_sha),
            "同体积但哈希不匹配的损坏文件必须拒绝"
        );

        // 3. 真实 MI-GAN 精确体积 (28,079,181 字节) 的损坏文件也必须被拒绝
        let full_size_corrupt = dir.join("migan-corrupt-fullsize.onnx");
        let file = File::create(&full_size_corrupt).unwrap();
        file.set_len(MIGAN_SIZE_BYTES).unwrap();
        drop(file);
        assert_eq!(fs::metadata(&full_size_corrupt).unwrap().len(), MIGAN_SIZE_BYTES);
        assert!(
            !is_valid_model_file_with_spec(&full_size_corrupt, MIGAN_SIZE_BYTES, MIGAN_SHA256),
            "28,079,181 字节全零伪造模型必须被 SHA-256 校验拒绝"
        );

        // 4. 文件体积变化时立即失效缓存并拒绝
        let cache = Mutex::new(None);
        assert!(verify_model_file_with_cache(
            &good_path,
            good_bytes.len() as u64,
            &expected_sha,
            &cache
        ));
        fs::write(&good_path, &good_bytes[..good_bytes.len() - 1]).unwrap();
        assert!(!verify_model_file_with_cache(
            &good_path,
            good_bytes.len() as u64,
            &expected_sha,
            &cache
        ));

        let _ = fs::remove_dir_all(&dir);
    }
}
