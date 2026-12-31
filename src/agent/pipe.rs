// SPDX-License-Identifier: GPL-3.0-only
//! 单实例、本机命名管道。请求在主线程取出，窗口消息只负责唤醒。

use std::collections::VecDeque;
use std::ffi::c_void;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Serialize, de::DeserializeOwned};
use windows::Win32::Foundation::{
    E_INVALIDARG, ERROR_FILE_NOT_FOUND, ERROR_INSUFFICIENT_BUFFER, ERROR_NO_DATA, ERROR_PIPE_BUSY,
    ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE, HANDLE, HLOCAL, HWND, LPARAM, LocalFree, WIN32_ERROR, WPARAM,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
};
use windows::Win32::Security::{
    GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_SHARE_MODE, FlushFileBuffers, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
    SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeServerProcessId, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_WAIT, WaitNamedPipeW,
};
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, CreateProcessW, GetCurrentProcess, OpenProcessToken, PROCESS_INFORMATION, STARTUPINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, GetWindowThreadProcessId, PostMessageW};
use windows::core::{Error, HRESULT, HSTRING, PCWSTR, PWSTR, w};

use super::{AgentError, AgentResult, ErrorCode, Request};
use crate::app::{WINDOW_CLASS, WM_AGENT_REQUEST};

const PIPE_NAME: PCWSTR = w!(r"\\.\pipe\loupe-agent");
const MAX_REQUEST_BYTES: usize = 1024 * 1024;
const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
const STARTUP_TIMEOUT: Duration = Duration::from_secs(5);
const REPLY_TIMEOUT: Duration = Duration::from_secs(125);
/// 同时接待的客户端数。步骤记录会一直占着连接等用户停止，其余请求走剩下的实例。
const PIPE_INSTANCES: u32 = 4;

pub struct Envelope {
    pub request: Request,
    pub reply: mpsc::Sender<AgentResult>,
}

static PENDING: Mutex<VecDeque<(u64, Envelope)>> = Mutex::new(VecDeque::new());
static NEXT_TICKET: AtomicU64 = AtomicU64::new(1);

/// 主线程每收到一条 `WM_AGENT_REQUEST` 取走最早的一个请求。
pub fn take_request() -> Option<Envelope> {
    PENDING
        .lock()
        .expect("agent request mutex")
        .pop_front()
        .map(|(_, envelope)| envelope)
}

fn enqueue(queue: &mut VecDeque<(u64, Envelope)>, envelope: Envelope) -> u64 {
    let ticket = NEXT_TICKET.fetch_add(1, Ordering::Relaxed);
    queue.push_back((ticket, envelope));
    ticket
}

/// 撤回尚未被主线程取走的请求，已取走的不受影响。
fn withdraw(queue: &mut VecDeque<(u64, Envelope)>, ticket: u64) -> bool {
    let before = queue.len();
    queue.retain(|(queued, _)| *queued != ticket);
    queue.len() != before
}

pub fn start(hwnd: HWND) -> Result<(), AgentError> {
    spawn_server(bind_pipe(PIPE_NAME, true)?, hwnd)?;
    for _ in 1..PIPE_INSTANCES {
        // 首个实例已能提供服务，后续实例创建失败只减少并发数。
        if let Err(error) = bind_pipe(PIPE_NAME, false).and_then(|pipe| spawn_server(pipe, hwnd)) {
            eprintln!("[loupe] agent pipe: {}", error.message);
            break;
        }
    }
    Ok(())
}

fn spawn_server(pipe: File, hwnd: HWND) -> Result<(), AgentError> {
    let window = hwnd.0 as usize;
    thread::Builder::new()
        .name("loupe-agent".into())
        .spawn(move || {
            let hwnd = HWND(window as *mut _);
            if let Err(error) = serve_loop(&pipe, hwnd) {
                eprintln!("[loupe] agent pipe: {}", error.message);
            }
        })
        .map(drop)
        .map_err(|error| AgentError::new(ErrorCode::PipeUnavailable, format!("启动管道线程失败：{error}")))
}

fn serve_loop(pipe: &File, hwnd: HWND) -> Result<(), AgentError> {
    let handle = pipe_handle(pipe);
    loop {
        if let Err(error) = connect_server(handle) {
            if matches_error(&error, ERROR_NO_DATA) {
                // 客户端在接收请求前已退出，断开这一连接后继续接受新客户端。
                let _ = unsafe { DisconnectNamedPipe(handle) };
                continue;
            }
            return Err(AgentError::new(
                ErrorCode::PipeUnavailable,
                format!("管道监听失败：{error}"),
            ));
        }
        // 读写失败时断开该连接，其他客户端仍可继续发送请求。
        let _ = serve_client(pipe, |request| forward_to_window(hwnd, request));
        let _ = unsafe { DisconnectNamedPipe(handle) };
    }
}

fn connect_server(handle: HANDLE) -> windows::core::Result<()> {
    match unsafe { ConnectNamedPipe(handle, None) } {
        Err(error) if matches_error(&error, ERROR_PIPE_CONNECTED) => Ok(()),
        result => result,
    }
}

fn forward_to_window(hwnd: HWND, request: Request) -> AgentResult {
    let wait_for_user = matches!(request, Request::RecordSteps);
    let (reply, receiver) = mpsc::channel();
    let ticket = {
        let mut pending = PENDING.lock().expect("agent request mutex");
        let ticket = enqueue(&mut pending, Envelope { request, reply });
        if let Err(error) = unsafe { PostMessageW(Some(hwnd), WM_AGENT_REQUEST, WPARAM(0), LPARAM(0)) } {
            withdraw(&mut pending, ticket);
            return Err(AgentError::new(
                ErrorCode::PipeUnavailable,
                format!("主窗口无法接收请求：{error}"),
            ));
        }
        ticket
    };
    let response = if wait_for_user {
        receiver.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected)
    } else {
        receiver.recv_timeout(REPLY_TIMEOUT)
    };
    match response {
        Ok(response) => response,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            withdraw(&mut PENDING.lock().expect("agent request mutex"), ticket);
            Err(AgentError::new(ErrorCode::Timeout, "等待 Loupe 处理请求超时"))
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            Err(AgentError::new(ErrorCode::Internal, "Loupe 结束处理时未返回结果"))
        }
    }
}

pub fn call(request: &Request) -> AgentResult {
    let pipe = connect_client()?;
    let mut server_pid = 0;
    unsafe { GetNamedPipeServerProcessId(pipe_handle(&pipe), &mut server_pid) }
        .map_err(|error| AgentError::new(ErrorCode::PipeUnavailable, format!("无法核验管道服务进程：{error}")))?;
    if Some(server_pid) != resident_pid() {
        return Err(AgentError::new(
            ErrorCode::PipeUnavailable,
            "管道服务进程与 Loupe 主窗口不一致",
        ));
    }
    exchange(&pipe, request)
}

pub fn running() -> bool {
    resident_pid().is_some()
}

fn resident_pid() -> Option<u32> {
    let hwnd = unsafe { FindWindowW(WINDOW_CLASS, None) }.ok()?;
    let mut pid = 0;
    let thread = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    (thread != 0).then_some(pid)
}

fn connect_client() -> Result<File, AgentError> {
    let deadline = Instant::now() + STARTUP_TIMEOUT;
    let mut launched = false;
    loop {
        match open_pipe(PIPE_NAME) {
            Ok(pipe) => return Ok(pipe),
            Err(error) if matches_error(&error, ERROR_FILE_NOT_FOUND) => {
                if !launched && !running() {
                    launch_resident()?;
                    launched = true;
                }
                thread::sleep(Duration::from_millis(30).min(deadline.saturating_duration_since(Instant::now())));
            }
            Err(error) if matches_error(&error, ERROR_PIPE_BUSY) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if !remaining.is_zero() {
                    // WaitNamedPipe 在另一客户端断开后立即唤醒，不占用它的连接。
                    let _ = unsafe { WaitNamedPipeW(PIPE_NAME, remaining.as_millis().max(1) as u32) };
                }
            }
            Err(error) => {
                return Err(AgentError::new(
                    ErrorCode::PipeUnavailable,
                    format!("无法连接 Loupe 管道：{error}"),
                ));
            }
        }
        if Instant::now() >= deadline {
            return Err(AgentError::new(ErrorCode::Timeout, "5 秒内未能连接 Loupe 管道"));
        }
    }
}

fn launch_resident() -> Result<(), AgentError> {
    let path = std::env::current_exe()
        .map_err(|error| AgentError::new(ErrorCode::PipeUnavailable, format!("无法定位 Loupe 程序：{error}")))?;
    let app = HSTRING::from(path.as_os_str());
    // 为含空格的安装路径保留完整 argv[0]，使驻留进程确实收到零个子命令参数。
    let mut command_line: Vec<u16> = std::iter::once(u16::from(b'"'))
        .chain(app.iter().copied())
        .chain([u16::from(b'"'), 0])
        .collect();
    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut process = PROCESS_INFORMATION::default();
    unsafe {
        // CLI 的调用者可能重定向了 stdout/stderr。驻留进程不能持有这些管道的写端。
        CreateProcessW(
            PCWSTR(app.as_ptr()),
            Some(PWSTR(command_line.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_NO_WINDOW,
            None,
            PCWSTR::null(),
            &startup,
            &mut process,
        )
        .map_err(|error| AgentError::new(ErrorCode::PipeUnavailable, format!("无法启动 Loupe 常驻进程：{error}")))?;
        drop(OwnedHandle::from_raw_handle(process.hThread.0));
        drop(OwnedHandle::from_raw_handle(process.hProcess.0));
    }
    Ok(())
}

fn bind_pipe(name: PCWSTR, first: bool) -> Result<File, AgentError> {
    let descriptor = same_user_descriptor()
        .map_err(|error| AgentError::new(ErrorCode::PipeUnavailable, format!("无法配置管道访问权限：{error}")))?;
    let security = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        ..Default::default()
    };
    // 只有首个实例带 FIRST_PIPE_INSTANCE：别的进程抢先占了这个名字时直接失败。
    let open_mode = if first {
        PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE
    } else {
        PIPE_ACCESS_DUPLEX
    };
    let handle = unsafe {
        CreateNamedPipeW(
            name,
            open_mode,
            PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_INSTANCES,
            64 * 1024,
            64 * 1024,
            STARTUP_TIMEOUT.as_millis() as u32,
            Some(&security),
        )
    };
    if handle.is_invalid() {
        let error = Error::from_thread();
        return Err(AgentError::new(
            ErrorCode::PipeUnavailable,
            format!("无法创建 Loupe 管道：{error}"),
        ));
    }
    Ok(unsafe { File::from_raw_handle(handle.0) })
}

fn open_pipe(name: PCWSTR) -> windows::core::Result<File> {
    let handle = unsafe {
        CreateFileW(
            name,
            (GENERIC_READ | GENERIC_WRITE).0,
            FILE_SHARE_MODE(0),
            None,
            OPEN_EXISTING,
            SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
            None,
        )
    }?;
    Ok(unsafe { File::from_raw_handle(handle.0) })
}

fn same_user_descriptor() -> windows::core::Result<LocalAllocation> {
    let mut token = HANDLE::default();
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }?;
    let token_owner = unsafe { OwnedHandle::from_raw_handle(token.0) };
    let token = HANDLE(token_owner.as_raw_handle());
    let mut required = 0;
    let probe = unsafe { GetTokenInformation(token, TokenUser, None, 0, &mut required) };
    if let Err(error) = probe
        && !matches_error(&error, ERROR_INSUFFICIENT_BUFFER)
    {
        return Err(error);
    }

    // 使用指针对齐的缓冲区存放 TOKEN_USER 及附在其后的 SID。
    let mut storage = vec![0usize; (required as usize).div_ceil(size_of::<usize>())];
    let token_user = storage.as_mut_ptr().cast::<TOKEN_USER>();
    unsafe {
        GetTokenInformation(token, TokenUser, Some(token_user.cast()), required, &mut required)?;
        let mut sid = PWSTR::null();
        ConvertSidToStringSidW((*token_user).User.Sid, &mut sid)?;
        let _sid_buffer = LocalAllocation(sid.0.cast());
        let sid = sid
            .to_string()
            .map_err(|error| Error::new(E_INVALIDARG, error.to_string()))?;
        let sddl: Vec<u16> = format!("D:P(A;;GA;;;{sid})").encode_utf16().chain([0]).collect();
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(sddl.as_ptr()), 1, &mut descriptor, None)?;
        Ok(LocalAllocation(descriptor.0))
    }
}

struct LocalAllocation(*mut c_void);

impl Drop for LocalAllocation {
    fn drop(&mut self) {
        let _ = unsafe { LocalFree(Some(HLOCAL(self.0))) };
    }
}

fn pipe_handle(pipe: &File) -> HANDLE {
    HANDLE(pipe.as_raw_handle())
}

fn matches_error(error: &Error, code: WIN32_ERROR) -> bool {
    error.code() == HRESULT::from_win32(code.0)
}

fn serve_client<T: DeserializeOwned>(pipe: &File, handle: impl FnOnce(T) -> AgentResult) -> Result<(), AgentError> {
    let result = read_frame(pipe, MAX_REQUEST_BYTES, ErrorCode::InvalidArgument).and_then(handle);
    write_frame(pipe, &result, MAX_RESPONSE_BYTES)?;
    // DisconnectNamedPipe 会丢弃尚未读出的数据，等客户端读完后再断开。
    unsafe { FlushFileBuffers(pipe_handle(pipe)) }
        .map_err(|error| AgentError::new(ErrorCode::Io, format!("无法写完管道响应：{error}")))
}

fn exchange(pipe: &File, request: &impl Serialize) -> AgentResult {
    write_frame(pipe, request, MAX_REQUEST_BYTES)?;
    read_frame(pipe, MAX_RESPONSE_BYTES, ErrorCode::Io)?
}

fn read_frame<T: DeserializeOwned>(pipe: &File, limit: usize, code: ErrorCode) -> Result<T, AgentError> {
    let mut frame = Vec::new();
    BufReader::new(pipe)
        .take((limit + 1) as u64)
        .read_until(b'\n', &mut frame)
        .map_err(|error| AgentError::new(ErrorCode::Io, format!("读取管道失败：{error}")))?;
    if frame.len() > limit || frame.last() != Some(&b'\n') {
        return Err(AgentError::new(code, "管道消息过长或缺少换行符"));
    }
    serde_json::from_slice(&frame).map_err(|error| AgentError::new(code, format!("无效的管道 JSON：{error}")))
}

fn write_frame(mut pipe: &File, message: &impl Serialize, limit: usize) -> Result<(), AgentError> {
    let mut frame = serde_json::to_vec(message)
        .map_err(|error| AgentError::new(ErrorCode::Internal, format!("无法编码管道消息：{error}")))?;
    if frame.len() >= limit {
        return Err(AgentError::new(ErrorCode::InvalidArgument, "管道消息超过长度限制"));
    }
    frame.push(b'\n');
    pipe.write_all(&frame)
        .map_err(|error| AgentError::new(ErrorCode::Io, format!("写入管道失败：{error}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn named_pipe_round_trips_json_to_a_fake_handler() {
        let name: Vec<u16> = format!(r"\\.\pipe\loupe-agent-test-{}", std::process::id())
            .encode_utf16()
            .chain([0])
            .collect();
        let server = bind_pipe(PCWSTR(name.as_ptr()), true).unwrap();
        let worker = thread::spawn(move || {
            connect_server(pipe_handle(&server)).unwrap();
            serve_client(&server, |value: Value| Ok(json!({"echo": value}))).unwrap();
        });
        let client = open_pipe(PCWSTR(name.as_ptr())).unwrap();
        let request = json!({"command":"测试", "path":"D:\\Screenshots\\1.png"});
        assert_eq!(exchange(&client, &request).unwrap(), json!({"echo": request}));
        worker.join().unwrap();
    }

    #[test]
    fn second_client_is_served_while_the_first_connection_waits_for_the_user() {
        let name: Vec<u16> = format!(r"\\.\pipe\loupe-agent-test-busy-{}", std::process::id())
            .encode_utf16()
            .chain([0])
            .collect();
        let held = bind_pipe(PCWSTR(name.as_ptr()), true).unwrap();
        let free = bind_pipe(PCWSTR(name.as_ptr()), false).unwrap();
        let (release, wait) = mpsc::channel::<()>();
        let holder = thread::spawn(move || {
            connect_server(pipe_handle(&held)).unwrap();
            serve_client(&held, |value: Value| {
                wait.recv().unwrap();
                Ok(json!({"held": value}))
            })
            .unwrap();
        });
        let long_client = open_pipe(PCWSTR(name.as_ptr())).unwrap();
        write_frame(&long_client, &json!("steps"), MAX_REQUEST_BYTES).unwrap();

        let quick = thread::spawn(move || {
            connect_server(pipe_handle(&free)).unwrap();
            serve_client(&free, |value: Value| Ok(json!({"quick": value}))).unwrap();
        });
        let short_client = open_pipe(PCWSTR(name.as_ptr())).unwrap();
        assert_eq!(exchange(&short_client, &json!("ocr")).unwrap(), json!({"quick": "ocr"}));

        release.send(()).unwrap();
        let held_reply: AgentResult = read_frame(&long_client, MAX_RESPONSE_BYTES, ErrorCode::Io).unwrap();
        assert_eq!(held_reply.unwrap(), json!({"held": "steps"}));
        holder.join().unwrap();
        quick.join().unwrap();
    }

    #[test]
    fn withdraw_removes_only_the_timed_out_request() {
        let mut queue = VecDeque::new();
        let envelope = || Envelope {
            request: Request::Windows,
            reply: mpsc::channel().0,
        };
        let first = enqueue(&mut queue, envelope());
        let second = enqueue(&mut queue, envelope());
        assert!(withdraw(&mut queue, first));
        assert!(!withdraw(&mut queue, first), "已撤回或已被取走的请求不重复撤回");
        assert_eq!(queue.len(), 1);
        assert_eq!(queue.front().map(|(ticket, _)| *ticket), Some(second));
    }
}
