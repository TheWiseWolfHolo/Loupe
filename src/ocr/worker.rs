// SPDX-License-Identifier: GPL-3.0-only
//! 离线 OCR 子进程：显卡推理会让驱动在进程里常驻近 2 GB，会话释放后也还不干净，只有进程退出才还给系统。
//! 所以推理放进 `loupe.exe --ocr-worker <模型目录>`，按需启动、闲置后自行退出；主程序永不加载显卡推理库。
//!
//! 管道协议（小端）：
//! - 请求 `[kind u8][id u32][len u32][payload]`；识别的 payload 是 `[w u32][h u32][RGB 字节]`。
//! - 回包 `[id u32][status u8][len u32][payload]`；成功时 payload 是 JSON（引擎标签与文本行）。

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rapidocr_core::OcrCancellationToken;
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};

use super::OcrLine;
use super::inpaint_onnx;
use super::rapid::{self, RapidError};

/// 子进程模式的命令行开关。
pub const WORKER_FLAG: &str = "--ocr-worker";

/// 子进程闲置多久后自行退出。重新启动约 2 秒，截图时由覆盖层预热盖住。
const IDLE_EXIT: Duration = Duration::from_secs(60);
/// 各类型请求的绝对等待期限，避免挂死的推理子进程无限期阻塞识别、擦除或退出。
const PREWARM_DEADLINE: Duration = Duration::from_secs(30);
const REQUEST_DEADLINE: Duration = Duration::from_secs(90);
const INPAINT_DEADLINE: Duration = Duration::from_secs(60);
/// 退出时若 `CLIENT` 正被在途请求持有，带外强杀后最多等待在途线程释放锁的时长。
const SHUTDOWN_REAP_BUDGET: Duration = Duration::from_secs(1);
/// 连续这么多次请求都没能从子进程拿到回包，就不再尝试，之后一律走主进程内的 CPU 推理。
const GIVE_UP_AFTER: u32 = 3;
/// 子进程退避冷却时长：连续失败后暂停派发一段时间，到期自动恢复尝试（避免偶发崩溃永久锁死 GPU 推理）。
const FAILURE_COOLDOWN: Duration = Duration::from_secs(60);
/// MI-GAN 在交互线程上等待 `CLIENT` 锁的上限：避免覆盖层预热 DirectML 着色器期间阻塞 UI 线程数十秒。
const INPAINT_LOCK_BUDGET: Duration = Duration::from_millis(250);
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const KIND_RECOGNIZE: u8 = 1;
const KIND_CANCEL: u8 = 2;
const KIND_PREWARM: u8 = 3;
const KIND_INPAINT: u8 = 4;

const ST_OK: u8 = 0;
const ST_CANCELLED: u8 = 1;
const ST_MISSING: u8 = 2;
const ST_FAILED: u8 = 3;

#[derive(Serialize, Deserialize)]
struct Recognized {
    label: String,
    lines: Vec<OcrLine>,
}

type Frame = (u8, u32, Vec<u8>);

fn read_u32(r: &mut impl Read) -> io::Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

fn read_payload(r: &mut impl Read) -> io::Result<Vec<u8>> {
    let len = read_u32(r)? as usize;
    let mut payload = vec![0u8; len];
    r.read_exact(&mut payload)?;
    Ok(payload)
}

fn read_request(r: &mut impl Read) -> io::Result<Frame> {
    let mut kind = [0u8; 1];
    r.read_exact(&mut kind)?;
    let id = read_u32(r)?;
    Ok((kind[0], id, read_payload(r)?))
}

fn read_reply(r: &mut impl Read) -> io::Result<Frame> {
    let id = read_u32(r)?;
    let mut status = [0u8; 1];
    r.read_exact(&mut status)?;
    Ok((status[0], id, read_payload(r)?))
}

fn write_request(w: &mut impl Write, kind: u8, id: u32, parts: &[&[u8]]) -> io::Result<()> {
    let len: usize = parts.iter().map(|p| p.len()).sum();
    w.write_all(&[kind])?;
    w.write_all(&id.to_le_bytes())?;
    w.write_all(&(len as u32).to_le_bytes())?;
    for part in parts {
        w.write_all(part)?;
    }
    w.flush()
}

fn write_reply(w: &mut impl Write, id: u32, status: u8, payload: &[u8]) -> io::Result<()> {
    w.write_all(&id.to_le_bytes())?;
    w.write_all(&[status])?;
    w.write_all(&(payload.len() as u32).to_le_bytes())?;
    w.write_all(payload)?;
    w.flush()
}

// ---------------------------------------------------------------- 子进程一侧

/// 子进程主循环；返回进程退出码。父进程退出（标准输入关闭）或闲置超时即结束。
pub fn serve(model_dir: PathBuf) -> i32 {
    rapid::allow_gpu();
    let tokens: Arc<Mutex<HashMap<u32, OcrCancellationToken>>> = Arc::default();
    let (tx, rx) = mpsc::channel::<Frame>();
    let reader_tokens = tokens.clone();
    std::thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        loop {
            match read_request(&mut stdin) {
                Ok((KIND_CANCEL, id, _)) => {
                    if let Some(token) = reader_tokens.lock().ok().and_then(|m| m.get(&id).cloned()) {
                        token.cancel();
                    }
                }
                Ok(frame) => {
                    if let Ok(mut map) = reader_tokens.lock() {
                        map.insert(frame.1, OcrCancellationToken::new());
                    }
                    if tx.send(frame).is_err() {
                        return;
                    }
                }
                Err(_) => std::process::exit(0),
            }
        }
    });

    let mut out = io::stdout().lock();
    while let Ok((kind, id, payload)) = rx.recv_timeout(IDLE_EXIT) {
        let token = tokens.lock().ok().and_then(|m| m.get(&id).cloned()).unwrap_or_default();
        let (status, body) = handle(kind, &payload, &model_dir, &token);
        if let Ok(mut map) = tokens.lock() {
            map.remove(&id);
        }
        if write_reply(&mut out, id, status, &body).is_err() {
            break;
        }
    }
    0
}

fn handle(kind: u8, payload: &[u8], model_dir: &Path, cancel: &OcrCancellationToken) -> (u8, Vec<u8>) {
    let result = match kind {
        KIND_PREWARM => rapid::prewarm_local(model_dir).map(|()| Vec::new()),
        KIND_RECOGNIZE => decode_image(payload)
            .ok_or_else(|| RapidError::Failed("OCR 子进程收到的图像数据不完整".into()))
            .and_then(|rgb| rapid::recognize_local(&rgb, model_dir, cancel))
            .and_then(|(lines, label)| {
                serde_json::to_vec(&Recognized { label, lines }).map_err(|e| RapidError::Failed(e.to_string()))
            }),
        KIND_INPAINT => decode_inpaint_payload(payload)
            .ok_or_else(|| RapidError::Failed("MI-GAN 子进程收到的输入数据不完整".into()))
            .and_then(|(w, h, rgb, mask)| {
                inpaint_onnx::run_migan_local(rgb, mask, w, h, model_dir).map_err(RapidError::Failed)
            }),
        _ => Err(RapidError::Failed("OCR 子进程收到未知请求".into())),
    };
    match result {
        Ok(body) => (ST_OK, body),
        Err(RapidError::Cancelled) => (ST_CANCELLED, Vec::new()),
        Err(RapidError::MissingModels) => (ST_MISSING, Vec::new()),
        Err(RapidError::Failed(msg)) => (ST_FAILED, msg.into_bytes()),
    }
}

fn decode_image(payload: &[u8]) -> Option<image::RgbImage> {
    let (head, pixels) = payload.split_at_checked(8)?;
    let w = u32::from_le_bytes(head[..4].try_into().ok()?);
    let h = u32::from_le_bytes(head[4..].try_into().ok()?);
    image::RgbImage::from_raw(w, h, pixels.to_vec())
}

/// 编码 `KIND_INPAINT` 请求负载：`[w: u32 LE][h: u32 LE][rgb: w*h*3][mask_erase: w*h]`。
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn encode_inpaint_payload(w: u32, h: u32, rgb: &[u8], mask_erase: &[u8]) -> Result<Vec<u8>, String> {
    if w == 0 || h == 0 {
        return Err("MI-GAN 图像尺寸不能为空".into());
    }
    let pixels = (w as usize)
        .checked_mul(h as usize)
        .ok_or_else(|| "MI-GAN 图像尺寸溢出".to_string())?;
    let rgb_len = pixels
        .checked_mul(3)
        .ok_or_else(|| "MI-GAN RGB 缓冲大小溢出".to_string())?;
    if rgb.len() != rgb_len || mask_erase.len() != pixels {
        return Err("MI-GAN 输入缓冲与声明尺寸不匹配".into());
    }
    let total = 8usize
        .checked_add(rgb_len)
        .and_then(|n| n.checked_add(pixels))
        .ok_or_else(|| "MI-GAN 协议负载大小溢出".to_string())?;
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&w.to_le_bytes());
    out.extend_from_slice(&h.to_le_bytes());
    out.extend_from_slice(rgb);
    out.extend_from_slice(mask_erase);
    Ok(out)
}

/// 解码 `KIND_INPAINT` 请求负载并严格校验字节边界与溢出。
pub(crate) fn decode_inpaint_payload(payload: &[u8]) -> Option<(u32, u32, &[u8], &[u8])> {
    let (head, rest) = payload.split_at_checked(8)?;
    let w = u32::from_le_bytes(head[..4].try_into().ok()?);
    let h = u32::from_le_bytes(head[4..].try_into().ok()?);
    if w == 0 || h == 0 {
        return None;
    }
    let pixels = (w as usize).checked_mul(h as usize)?;
    let rgb_len = pixels.checked_mul(3)?;
    let expected = rgb_len.checked_add(pixels)?;
    if rest.len() != expected {
        return None;
    }
    let (rgb, mask) = rest.split_at(rgb_len);
    Some((w, h, rgb, mask))
}

// ---------------------------------------------------------------- 主进程一侧

struct Client {
    child: Child,
    stdin: ChildStdin,
    replies: Receiver<Frame>,
    next_id: u32,
}

impl Client {
    fn spawn(model_dir: &Path) -> Option<Self> {
        if SHUTTING_DOWN.load(Ordering::Acquire) {
            return None;
        }
        let exe = std::env::current_exe().ok()?;
        let mut child = Command::new(exe)
            .arg(WORKER_FLAG)
            .arg(model_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .ok()?;
        let pid = child.id();
        let Some(stdin) = child.stdin.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        };
        let Some(mut stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        };
        let (tx, replies) = mpsc::channel();
        std::thread::spawn(move || {
            while let Ok(frame) = read_reply(&mut stdout) {
                if tx.send(frame).is_err() {
                    break;
                }
            }
        });
        ACTIVE_WORKER_PID.store(pid, Ordering::Release);
        let client = Self {
            child,
            stdin,
            replies,
            next_id: 0,
        };
        if SHUTTING_DOWN.load(Ordering::Acquire) {
            drop(client);
            return None;
        }
        Some(client)
    }

    fn alive(&mut self) -> bool {
        let running = matches!(self.child.try_wait(), Ok(None));
        if !running {
            let _ = ACTIVE_WORKER_PID.compare_exchange(self.child.id(), 0, Ordering::AcqRel, Ordering::Relaxed);
        }
        running
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let pid = self.child.id();
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = ACTIVE_WORKER_PID.compare_exchange(pid, 0, Ordering::AcqRel, Ordering::Relaxed);
    }
}

struct FailureGate {
    failures: u32,
    tripped_at: Option<Instant>,
}

impl FailureGate {
    const fn new() -> Self {
        Self {
            failures: 0,
            tripped_at: None,
        }
    }

    fn is_open(&mut self) -> bool {
        if let Some(at) = self.tripped_at {
            if at.elapsed() >= FAILURE_COOLDOWN {
                self.failures = 0;
                self.tripped_at = None;
                false
            } else {
                true
            }
        } else {
            false
        }
    }

    fn record_success(&mut self) {
        self.failures = 0;
        self.tripped_at = None;
    }

    fn record_failure(&mut self) {
        self.failures = self.failures.saturating_add(1);
        if self.failures >= GIVE_UP_AFTER {
            self.tripped_at = Some(Instant::now());
        }
    }
}

static CLIENT: Mutex<Option<Client>> = Mutex::new(None);
static ACTIVE_WORKER_PID: AtomicU32 = AtomicU32::new(0);
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);
static OCR_FAILURES: Mutex<FailureGate> = Mutex::new(FailureGate::new());
static INPAINT_FAILURES: Mutex<FailureGate> = Mutex::new(FailureGate::new());

fn gate_for_kind(kind: u8) -> Option<&'static Mutex<FailureGate>> {
    match kind {
        KIND_RECOGNIZE => Some(&OCR_FAILURES),
        KIND_INPAINT => Some(&INPAINT_FAILURES),
        _ => None,
    }
}

fn lock_client_cancellable(
    cancel: Option<&OcrCancellationToken>,
    max_wait: Option<Duration>,
) -> Option<std::sync::MutexGuard<'static, Option<Client>>> {
    let start = Instant::now();
    loop {
        if SHUTTING_DOWN.load(Ordering::Acquire) || cancel.is_some_and(OcrCancellationToken::is_cancelled) {
            return None;
        }
        match CLIENT.try_lock() {
            Ok(guard) => return Some(guard),
            Err(std::sync::TryLockError::WouldBlock) => {
                if max_wait.is_some_and(|w| start.elapsed() >= w) {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(std::sync::TryLockError::Poisoned(e)) => return Some(e.into_inner()),
        }
    }
}

fn deadline_for_kind(kind: u8) -> Duration {
    match kind {
        KIND_PREWARM => PREWARM_DEADLINE,
        KIND_INPAINT => INPAINT_DEADLINE,
        _ => REQUEST_DEADLINE,
    }
}

fn terminate_pid_out_of_band(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_TERMINATE, false, pid) else {
            return false;
        };
        let ok = TerminateProcess(handle, 1).is_ok();
        let _ = CloseHandle(handle);
        ok
    }
}

#[derive(Debug, PartialEq, Eq)]
enum WaitOutcome {
    Reply(u8, Vec<u8>),
    Cancelled,
    TimedOut,
    ShuttingDown,
    Disconnected,
}

fn wait_for_reply(
    replies: &Receiver<Frame>,
    expected_id: u32,
    deadline: Duration,
    cancel: Option<&OcrCancellationToken>,
    shutting_down: &AtomicBool,
) -> WaitOutcome {
    let start = Instant::now();
    loop {
        if shutting_down.load(Ordering::Acquire) {
            return WaitOutcome::ShuttingDown;
        }
        if cancel.is_some_and(OcrCancellationToken::is_cancelled) {
            return WaitOutcome::Cancelled;
        }
        let elapsed = start.elapsed();
        if elapsed >= deadline {
            return WaitOutcome::TimedOut;
        }
        let slice = (deadline - elapsed).min(Duration::from_millis(20));
        match replies.recv_timeout(slice) {
            Ok((status, reply_id, body)) if reply_id == expected_id => {
                return WaitOutcome::Reply(status, body);
            }
            // 已取消请求的迟到回包
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                return WaitOutcome::Disconnected;
            }
        }
    }
}

fn shutdown_with<T, F>(
    slot: &Mutex<Option<T>>,
    active_pid: &AtomicU32,
    shutting_down: &AtomicBool,
    wait_budget: Duration,
    mut terminate_pid: F,
) where
    F: FnMut(u32) -> bool,
{
    shutting_down.store(true, Ordering::Release);
    match slot.try_lock() {
        Ok(mut guard) => {
            if let Some(client) = guard.take() {
                drop(client);
            }
            let pid = active_pid.swap(0, Ordering::AcqRel);
            if pid != 0 {
                let _ = terminate_pid(pid);
            }
        }
        Err(std::sync::TryLockError::WouldBlock) => {
            // 互斥锁正被阻塞请求占用时，直接按带外 PID 终止子进程以触发管道 EOF，避免退出或更新死锁。
            let mut last_killed = 0u32;
            let pid = active_pid.load(Ordering::Acquire);
            if pid != 0 {
                let _ = terminate_pid(pid);
                last_killed = pid;
            }
            let deadline = Instant::now() + wait_budget;
            while Instant::now() < deadline {
                match slot.try_lock() {
                    Ok(mut guard) => {
                        if let Some(client) = guard.take() {
                            drop(client);
                        }
                        let leftover = active_pid.swap(0, Ordering::AcqRel);
                        if leftover != 0 && leftover != last_killed {
                            let _ = terminate_pid(leftover);
                        }
                        return;
                    }
                    Err(std::sync::TryLockError::WouldBlock) => {
                        let current_pid = active_pid.load(Ordering::Acquire);
                        if current_pid != 0 && current_pid != last_killed {
                            let _ = terminate_pid(current_pid);
                            last_killed = current_pid;
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(std::sync::TryLockError::Poisoned(e)) => {
                        let mut guard = e.into_inner();
                        if let Some(client) = guard.take() {
                            drop(client);
                        }
                        let leftover = active_pid.swap(0, Ordering::AcqRel);
                        if leftover != 0 && leftover != last_killed {
                            let _ = terminate_pid(leftover);
                        }
                        return;
                    }
                }
            }
        }
        Err(std::sync::TryLockError::Poisoned(e)) => {
            let mut guard = e.into_inner();
            if let Some(client) = guard.take() {
                drop(client);
            }
            let pid = active_pid.swap(0, Ordering::AcqRel);
            if pid != 0 {
                let _ = terminate_pid(pid);
            }
        }
    }
}

/// 子进程当前是否在运行（不阻塞正在进行的识别）。
pub fn is_alive() -> bool {
    match CLIENT.try_lock() {
        Ok(mut guard) => guard.as_mut().is_some_and(Client::alive),
        Err(std::sync::TryLockError::WouldBlock) => true,
        Err(std::sync::TryLockError::Poisoned(_)) => false,
    }
}

/// 显式终止并等待已启动的 `--ocr-worker` 子进程退出，释放对可执行文件的句柄占用。
/// 即使 `CLIENT` 正被挂死的推理请求占用，也会通过带外 `ACTIVE_WORKER_PID` 直接终止子进程，不产生死锁。
pub fn shutdown() {
    shutdown_with(
        &CLIENT,
        &ACTIVE_WORKER_PID,
        &SHUTTING_DOWN,
        SHUTDOWN_REAP_BUDGET,
        terminate_pid_out_of_band,
    );
}

/// 发一次请求并等回包。`None` 表示子进程用不了，调用方应退回进程内推理。
/// 子进程恰好在闲置退出的瞬间收到请求时会断管，所以失败后重启再试一次。
fn call(kind: u8, parts: &[&[u8]], model_dir: &Path, cancel: Option<&OcrCancellationToken>) -> Option<(u8, Vec<u8>)> {
    if cfg!(test) || SHUTTING_DOWN.load(Ordering::Acquire) {
        return None;
    }
    if let Some(gate) = gate_for_kind(kind)
        && gate.lock().ok().is_some_and(|mut g| g.is_open())
    {
        return None;
    }
    let deadline = deadline_for_kind(kind);
    let lock_budget = (kind == KIND_INPAINT).then_some(INPAINT_LOCK_BUDGET);
    let mut guard = match lock_client_cancellable(cancel, lock_budget) {
        Some(g) => g,
        None => {
            if cancel.is_some_and(OcrCancellationToken::is_cancelled) {
                return Some((ST_CANCELLED, Vec::new()));
            }
            return None;
        }
    };
    for _ in 0..2 {
        if SHUTTING_DOWN.load(Ordering::Acquire) {
            *guard = None;
            return None;
        }
        if cancel.is_some_and(OcrCancellationToken::is_cancelled) {
            return Some((ST_CANCELLED, Vec::new()));
        }
        if !guard.as_mut().is_some_and(Client::alive) {
            *guard = Client::spawn(model_dir);
        }
        let Some(client) = guard.as_mut() else {
            break;
        };
        client.next_id = client.next_id.wrapping_add(1);
        let id = client.next_id;
        if write_request(&mut client.stdin, kind, id, parts).is_err() {
            *guard = None;
            continue;
        }
        match wait_for_reply(&client.replies, id, deadline, cancel, &SHUTTING_DOWN) {
            WaitOutcome::Reply(status, body) => {
                if let Some(gate) = gate_for_kind(kind)
                    && let Ok(mut g) = gate.lock()
                {
                    g.record_success();
                }
                return Some((status, body));
            }
            WaitOutcome::Cancelled => {
                let _ = write_request(&mut client.stdin, KIND_CANCEL, id, &[]);
                return Some((ST_CANCELLED, Vec::new()));
            }
            WaitOutcome::TimedOut => {
                *guard = None;
                break;
            }
            WaitOutcome::ShuttingDown => {
                *guard = None;
                return None;
            }
            WaitOutcome::Disconnected => {
                *guard = None;
                if SHUTTING_DOWN.load(Ordering::Acquire) {
                    return None;
                }
            }
        }
    }
    if SHUTTING_DOWN.load(Ordering::Acquire) {
        return None;
    }
    if let Some(gate) = gate_for_kind(kind)
        && let Ok(mut g) = gate.lock()
    {
        g.record_failure();
    }
    None
}

/// 让子进程提前加载会话并完成显卡着色器首次编译。
pub fn prewarm(model_dir: &Path) {
    let _ = call(KIND_PREWARM, &[], model_dir, None);
}

/// 交给子进程识别。`None` 表示子进程用不了；若应用正在退出则直接返回已取消，绝不回落到主进程加载 ONNX。
pub fn recognize(
    rgb: &image::RgbImage,
    model_dir: &Path,
    cancel: &OcrCancellationToken,
) -> Option<Result<(Vec<OcrLine>, String), RapidError>> {
    if SHUTTING_DOWN.load(Ordering::Acquire) {
        return Some(Err(RapidError::Cancelled));
    }
    let (w, h) = (rgb.width().to_le_bytes(), rgb.height().to_le_bytes());
    let Some((status, body)) = call(KIND_RECOGNIZE, &[&w, &h, rgb.as_raw()], model_dir, Some(cancel)) else {
        if SHUTTING_DOWN.load(Ordering::Acquire) {
            return Some(Err(RapidError::Cancelled));
        }
        return None;
    };
    Some(match status {
        ST_OK => serde_json::from_slice::<Recognized>(&body)
            .map(|r| (r.lines, r.label))
            .map_err(|e| RapidError::Failed(format!("OCR 子进程回包无法解析：{e}"))),
        ST_CANCELLED => Err(RapidError::Cancelled),
        ST_MISSING => Err(RapidError::MissingModels),
        _ => Err(RapidError::Failed(String::from_utf8_lossy(&body).into_owned())),
    })
}

/// 通过 `--ocr-worker` 子进程执行 MI-GAN 智能擦除推理；主进程永不加载 ONNX Runtime。
/// 若模型未安装则立即返回 `Err`，不拉起子进程。
pub fn inpaint_migan(rgb: &[u8], mask_erase: &[u8], w: u32, h: u32) -> Result<Vec<u8>, String> {
    if w == 0 || h == 0 {
        return Err("MI-GAN 图像尺寸不能为空".into());
    }
    let pixels = (w as usize)
        .checked_mul(h as usize)
        .ok_or_else(|| "MI-GAN 图像尺寸溢出".to_string())?;
    let rgb_len = pixels
        .checked_mul(3)
        .ok_or_else(|| "MI-GAN RGB 缓冲大小溢出".to_string())?;
    if rgb.len() != rgb_len || mask_erase.len() != pixels {
        return Err("MI-GAN 输入缓冲与声明尺寸不匹配".into());
    }
    if !inpaint_onnx::is_model_installed() {
        return Err("未安装 MI-GAN 离线模型".into());
    }
    let model_dir = super::model_dir();
    let (w_le, h_le) = (w.to_le_bytes(), h.to_le_bytes());
    let (status, body) = call(KIND_INPAINT, &[&w_le, &h_le, rgb, mask_erase], &model_dir, None)
        .ok_or_else(|| "推理子进程不可用".to_string())?;
    match status {
        ST_OK => {
            if body.len() != rgb_len {
                return Err(format!(
                    "MI-GAN 子进程返回字节数异常: 期望 {rgb_len}, 实际 {}",
                    body.len()
                ));
            }
            Ok(body)
        }
        ST_MISSING => Err("未安装 MI-GAN 离线模型".into()),
        ST_CANCELLED => Err("MI-GAN 推理已取消".into()),
        _ => Err(String::from_utf8_lossy(&body).into_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_and_reply_frames_round_trip() {
        let mut buf = Vec::new();
        write_request(&mut buf, KIND_RECOGNIZE, 7, &[&[1, 2], &[3]]).unwrap();
        write_request(&mut buf, KIND_CANCEL, 7, &[]).unwrap();
        let mut r = buf.as_slice();
        assert_eq!(read_request(&mut r).unwrap(), (KIND_RECOGNIZE, 7, vec![1, 2, 3]));
        assert_eq!(read_request(&mut r).unwrap(), (KIND_CANCEL, 7, vec![]));
        assert!(read_request(&mut r).is_err());

        let mut buf = Vec::new();
        write_reply(&mut buf, 9, ST_FAILED, "坏了".as_bytes()).unwrap();
        assert_eq!(
            read_reply(&mut buf.as_slice()).unwrap(),
            (ST_FAILED, 9, "坏了".as_bytes().to_vec())
        );
    }

    #[test]
    fn image_payload_must_match_its_declared_size() {
        let mut payload = Vec::new();
        payload.extend_from_slice(&2u32.to_le_bytes());
        payload.extend_from_slice(&1u32.to_le_bytes());
        payload.extend_from_slice(&[1, 2, 3, 4, 5, 6]);
        assert_eq!(decode_image(&payload).unwrap().dimensions(), (2, 1));
        payload.pop();
        assert!(decode_image(&payload).is_none());
        assert!(decode_image(&[0; 4]).is_none());
    }

    #[test]
    fn lines_survive_the_json_round_trip() {
        let line = OcrLine {
            text: "中a".into(),
            quad: [[0.0, 0.0], [10.0, 0.0], [10.0, 5.0], [0.0, 5.0]],
            bbox: [0.0, 0.0, 10.0, 5.0],
            chars: rapid::build_char_boxes_weighted("中a", [0.0, 0.0, 10.0, 5.0]),
            score: 0.9,
            same_row_as_prev: false,
            row_gap_px: 0.0,
            paragraph: 0,
        };
        let body = serde_json::to_vec(&Recognized {
            label: "x".into(),
            lines: vec![line],
        })
        .unwrap();
        let back: Recognized = serde_json::from_slice(&body).unwrap();
        assert_eq!(back.lines[0].text, "中a");
        assert_eq!(back.lines[0].chars.len(), 2);
        assert_eq!(back.lines[0].chars[1].byte_start, 3);
    }

    #[test]
    fn inpaint_payload_roundtrip_and_bounds_validation() {
        let rgb = vec![10u8, 20, 30, 40, 50, 60];
        let mask = vec![0u8, 1];
        let encoded = encode_inpaint_payload(2, 1, &rgb, &mask).expect("编码成功");
        assert_eq!(encoded.len(), 8 + 6 + 2);

        let (w, h, out_rgb, out_mask) = decode_inpaint_payload(&encoded).expect("解码成功");
        assert_eq!((w, h), (2, 1));
        assert_eq!(out_rgb, rgb.as_slice());
        assert_eq!(out_mask, mask.as_slice());

        // 截断、多余字节、零尺寸、头不完整与乘法溢出均须拒绝
        assert!(decode_inpaint_payload(&encoded[..encoded.len() - 1]).is_none());
        let mut extra = encoded.clone();
        extra.push(0);
        assert!(decode_inpaint_payload(&extra).is_none());
        assert!(decode_inpaint_payload(&[0; 4]).is_none());
        assert!(decode_inpaint_payload(&[0; 8]).is_none());
        let mut overflow = Vec::new();
        overflow.extend_from_slice(&u32::MAX.to_le_bytes());
        overflow.extend_from_slice(&u32::MAX.to_le_bytes());
        assert!(decode_inpaint_payload(&overflow).is_none());

        assert!(encode_inpaint_payload(0, 1, &[], &[]).is_err());
        assert!(encode_inpaint_payload(2, 1, &[0; 5], &[0; 2]).is_err());
        assert!(encode_inpaint_payload(2, 1, &[0; 6], &[0; 1]).is_err());
    }

    #[test]
    fn deadline_for_kind_uses_bounded_per_operation_limits() {
        assert_eq!(deadline_for_kind(KIND_PREWARM), Duration::from_secs(30));
        assert_eq!(deadline_for_kind(KIND_INPAINT), Duration::from_secs(60));
        assert_eq!(deadline_for_kind(KIND_RECOGNIZE), Duration::from_secs(90));
    }

    #[test]
    fn wait_for_reply_respects_deadline_cancel_and_shutdown_flags() {
        // 1. 静默不回包的子进程必须在期限到达时返回 TimedOut
        let (_tx_hang, rx_hang) = mpsc::channel::<Frame>();
        let shutting_down = AtomicBool::new(false);
        let t0 = Instant::now();
        let outcome = wait_for_reply(&rx_hang, 1, Duration::from_millis(45), None, &shutting_down);
        assert_eq!(outcome, WaitOutcome::TimedOut);
        assert!(t0.elapsed() < Duration::from_secs(1), "超时等待不得无限阻塞");

        // 2. 忽略过期回包并匹配目标 id
        let (tx_ok, rx_ok) = mpsc::channel::<Frame>();
        tx_ok.send((ST_OK, 1, b"stale".to_vec())).unwrap();
        tx_ok.send((ST_OK, 2, b"fresh".to_vec())).unwrap();
        assert_eq!(
            wait_for_reply(&rx_ok, 2, Duration::from_secs(1), None, &shutting_down),
            WaitOutcome::Reply(ST_OK, b"fresh".to_vec())
        );

        // 3. 取消令牌置位后立刻返回 Cancelled
        let (_tx_cancel, rx_cancel) = mpsc::channel::<Frame>();
        let token = OcrCancellationToken::new();
        token.cancel();
        assert_eq!(
            wait_for_reply(&rx_cancel, 3, Duration::from_secs(5), Some(&token), &shutting_down),
            WaitOutcome::Cancelled
        );

        // 4. 外部置位 shutting_down 后立刻退出等待
        let (_tx_sd, rx_sd) = mpsc::channel::<Frame>();
        let sd = Arc::new(AtomicBool::new(false));
        let sd_bg = Arc::clone(&sd);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(25));
            sd_bg.store(true, Ordering::Release);
        });
        assert_eq!(
            wait_for_reply(&rx_sd, 4, Duration::from_secs(5), None, &sd),
            WaitOutcome::ShuttingDown
        );
    }

    #[test]
    fn out_of_band_shutdown_breaks_blocked_client_without_deadlock() {
        let slot = Arc::new(Mutex::new(Some(1u8)));
        let active_pid = Arc::new(AtomicU32::new(424_242));
        let shutting_down = Arc::new(AtomicBool::new(false));
        let (tx_eof, rx_eof) = mpsc::channel::<Frame>();
        let tx_holder = Arc::new(Mutex::new(Some(tx_eof)));
        let (locked_tx, locked_rx) = mpsc::channel::<()>();

        let slot_bg = Arc::clone(&slot);
        let sd_bg = Arc::clone(&shutting_down);
        let active_pid_bg = Arc::clone(&active_pid);
        let holder = std::thread::spawn(move || {
            let mut guard = slot_bg.lock().unwrap();
            locked_tx.send(()).unwrap();
            let outcome = wait_for_reply(&rx_eof, 7, Duration::from_secs(30), None, &sd_bg);
            *guard = None;
            active_pid_bg.store(0, Ordering::Release);
            outcome
        });

        locked_rx.recv().unwrap();
        let killed_pids = Arc::new(Mutex::new(Vec::new()));
        let killed_bg = Arc::clone(&killed_pids);
        let tx_for_kill = Arc::clone(&tx_holder);

        let started = Instant::now();
        shutdown_with(&slot, &active_pid, &shutting_down, Duration::from_secs(1), |pid| {
            killed_bg.lock().unwrap().push(pid);
            // 模拟 TerminateProcess 导致子进程 stdout 立即 EOF
            if let Ok(mut tx) = tx_for_kill.lock() {
                tx.take();
            }
            true
        });

        let outcome = holder.join().expect("在途请求线程应干净退出");
        assert!(
            matches!(outcome, WaitOutcome::Disconnected | WaitOutcome::ShuttingDown),
            "带外终止后在途等待应立刻脱困，实际：{outcome:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(1), "shutdown 不得死锁");
        assert!(shutting_down.load(Ordering::Acquire));
        assert_eq!(active_pid.load(Ordering::Acquire), 0);
        assert_eq!(*killed_pids.lock().unwrap(), vec![424_242]);
        assert!(slot.lock().unwrap().is_none());
    }
}
