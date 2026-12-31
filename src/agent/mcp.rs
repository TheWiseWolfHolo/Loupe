// SPDX-License-Identifier: GPL-3.0-only

mod tools;

use std::io::{self, BufRead, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use crate::output::encode_base64;

use super::cli::{cli_result, write_line};
use super::{AgentError, AgentResult, ErrorCode, Request};
use tools::Tool;

const MODERN: &str = "2026-07-28";
const LEGACY: &str = "2025-11-25";
const SUPPORTED: [&str; 2] = [MODERN, LEGACY];
const PROTOCOL_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const CLIENT_CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
const CLIENT_INFO: &str = "io.modelcontextprotocol/clientInfo";
const SERVER_INFO: &str = "io.modelcontextprotocol/serverInfo";
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);

pub(super) fn serve() -> io::Result<()> {
    serve_io(
        io::stdin().lock(),
        io::stdout(),
        super::execute,
        super::ops::embed_png,
        SHUTDOWN_TIMEOUT,
    )
}

#[derive(Default)]
struct WorkerState {
    done: bool,
    running_interactive: bool,
}

struct ActiveWorker {
    handle: JoinHandle<()>,
    state: Arc<(Mutex<WorkerState>, Condvar)>,
}

struct WorkerFinishGuard(Arc<(Mutex<WorkerState>, Condvar)>);

impl Drop for WorkerFinishGuard {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.0;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.running_interactive = false;
        guard.done = true;
        cvar.notify_all();
    }
}

struct InteractiveGuard(Arc<(Mutex<WorkerState>, Condvar)>);

impl InteractiveGuard {
    fn enter(state: &Arc<(Mutex<WorkerState>, Condvar)>) -> Self {
        let (lock, cvar) = &**state;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.running_interactive = true;
        cvar.notify_all();
        Self(Arc::clone(state))
    }
}

impl Drop for InteractiveGuard {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.0;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.running_interactive = false;
        cvar.notify_all();
    }
}

fn is_interactive_tool(tool: Tool) -> bool {
    matches!(tool, Tool::AskUserToSelect | Tool::RecordUserSteps)
}

fn prune_finished_workers(workers: &mut Vec<ActiveWorker>) {
    let mut idx = 0;
    while idx < workers.len() {
        if workers[idx].handle.is_finished() {
            let worker = workers.swap_remove(idx);
            let _ = worker.handle.join();
        } else {
            idx += 1;
        }
    }
}

fn wait_for_workers_on_eof(workers: &mut Vec<ActiveWorker>, timeout: Duration) {
    prune_finished_workers(workers);
    let deadline = Instant::now() + timeout;
    for worker in workers.drain(..) {
        let (lock, cvar) = &*worker.state;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        while !guard.done && !guard.running_interactive {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let (next, res) = cvar.wait_timeout(guard, remaining).unwrap_or_else(|e| e.into_inner());
            guard = next;
            if res.timed_out() {
                break;
            }
        }
        let finished = guard.done;
        drop(guard);
        if finished {
            let _ = worker.handle.join();
        }
    }
}

fn serve_io<R, W, E, M>(mut input: R, writer: W, execute: E, embed: M, shutdown_timeout: Duration) -> io::Result<()>
where
    R: BufRead,
    W: Write + Send + 'static,
    E: Fn(Request) -> AgentResult + Send + Sync + 'static,
    M: Fn(&Path, u32) -> Result<Vec<u8>, AgentError> + Send + Sync + 'static,
{
    let execute = Arc::new(execute);
    let embed = Arc::new(embed);
    let responses = Arc::new(Mutex::new(Responses {
        writer,
        pending: Vec::new(),
    }));
    let (jobs, incoming) = mpsc::sync_channel(4);
    let stdin_closed = Arc::new(AtomicBool::new(false));
    let worker_responses = Arc::clone(&responses);
    let worker_closed = Arc::clone(&stdin_closed);
    let worker_state = Arc::new((Mutex::new(WorkerState::default()), Condvar::new()));
    let thread_state = Arc::clone(&worker_state);
    let worker_exec = Arc::clone(&execute);
    let worker_embed = Arc::clone(&embed);
    let handle = std::thread::Builder::new().name("loupe-mcp".into()).spawn(move || {
        let _finish = WorkerFinishGuard(Arc::clone(&thread_state));
        if let Err(error) = work(
            incoming,
            &worker_responses,
            &worker_closed,
            &thread_state,
            &*worker_exec,
            &*worker_embed,
        ) {
            eprintln!("[loupe] MCP stdout: {error}");
        }
    })?;
    let mut workers = vec![ActiveWorker {
        handle,
        state: worker_state,
    }];

    let mut session = Session::default();
    let mut line = Vec::new();
    while input.read_until(b'\n', &mut line)? != 0 {
        prune_finished_workers(&mut workers);
        let action = session.parse(&line);
        line.clear();
        if matches!(action, Action::Ignore) {
            continue;
        }

        let mut state = responses.lock().unwrap_or_else(|e| e.into_inner());
        match action {
            Action::Reply(reply) => write_line(&mut state.writer, &reply)?,
            Action::Cancel(id) => {
                state.take_pending(&id);
            }
            Action::Call(call) => {
                if state.pending.contains(&call.id) {
                    continue;
                }
                let id = call.id.clone();
                let modern = call.modern;
                state.pending.push(id.clone());
                if is_interactive_tool(call.tool) {
                    // 清理已结束的交互工具线程句柄，避免长会话里积累线程对象。
                    let mut idx = 0;
                    while idx < workers.len() {
                        if workers[idx].handle.is_finished() {
                            let _ = workers.remove(idx).handle.join();
                        } else {
                            idx += 1;
                        }
                    }
                    // 交互式工具硬上限（除 1 个常驻通用工作线程外，最多允许 2 个并发交互任务），防重复发起撑爆线程。
                    const MAX_TOTAL_WORKERS: usize = 3;
                    if workers.len() >= MAX_TOTAL_WORKERS {
                        state.take_pending(&id);
                        let reply = tool_reply(
                            id,
                            modern,
                            Err(AgentError::new(ErrorCode::Busy, "已有交互式工具正在等待用户操作")),
                            None,
                        );
                        write_line(&mut state.writer, &reply)?;
                        continue;
                    }
                    // 长时间阻塞等待用户操作的交互工具（步骤录制 / 人工选区）走独立工作线程，
                    // 避免占死单工作线程导致期间其它只读/截屏工具全部卡死。
                    let i_state = Arc::new((Mutex::new(WorkerState::default()), Condvar::new()));
                    let t_state = Arc::clone(&i_state);
                    let i_resp = Arc::clone(&responses);
                    let i_closed = Arc::clone(&stdin_closed);
                    let i_exec = Arc::clone(&execute);
                    let i_embed = Arc::clone(&embed);
                    let thread_id = id.clone();
                    match std::thread::Builder::new()
                        .name("loupe-mcp-interactive".into())
                        .spawn(move || {
                            let _finish = WorkerFinishGuard(Arc::clone(&t_state));
                            let Some(reply) = execute_tool_tracked(call, &i_closed, &t_state, &*i_exec, &*i_embed)
                            else {
                                i_resp
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .take_pending(&thread_id);
                                return;
                            };
                            let mut st = i_resp.lock().unwrap_or_else(|e| e.into_inner());
                            if st.take_pending(&thread_id) {
                                let _ = write_line(&mut st.writer, &reply);
                            }
                        }) {
                        Ok(h) => workers.push(ActiveWorker {
                            handle: h,
                            state: i_state,
                        }),
                        Err(_) => {
                            state.take_pending(&id);
                            let reply = tool_reply(
                                id,
                                modern,
                                Err(AgentError::new(ErrorCode::Internal, "无法启动交互工具线程")),
                                None,
                            );
                            write_line(&mut state.writer, &reply)?;
                        }
                    }
                } else if let Err(error) = jobs.try_send(call) {
                    let (call, code, message) = match error {
                        mpsc::TrySendError::Full(call) => (call, ErrorCode::Busy, "工具请求队列已满"),
                        mpsc::TrySendError::Disconnected(call) => (call, ErrorCode::Internal, "工具工作线程已退出"),
                    };
                    state.take_pending(&call.id);
                    let reply = tool_reply(call.id, call.modern, Err(AgentError::new(code, message)), None);
                    write_line(&mut state.writer, &reply)?;
                }
            }
            Action::Ignore => (),
        }
    }

    // stdin 到达 EOF：关闭入队通道，等待仍在执行的非交互工具排空并刷出响应。
    stdin_closed.store(true, Ordering::Release);
    drop(jobs);
    wait_for_workers_on_eof(&mut workers, shutdown_timeout);
    let mut state = responses.lock().unwrap_or_else(|e| e.into_inner());
    state.writer.flush()
}

struct Responses<W> {
    writer: W,
    pending: Vec<Value>,
}

impl<W> Responses<W> {
    fn take_pending(&mut self, id: &Value) -> bool {
        if let Some(index) = self.pending.iter().position(|pending| pending == id) {
            self.pending.swap_remove(index);
            true
        } else {
            false
        }
    }
}

fn work<W, E, M>(
    jobs: mpsc::Receiver<Call>,
    responses: &Mutex<Responses<W>>,
    stdin_closed: &AtomicBool,
    worker_state: &Arc<(Mutex<WorkerState>, Condvar)>,
    execute: &E,
    embed: &M,
) -> io::Result<()>
where
    W: Write,
    E: Fn(Request) -> AgentResult,
    M: Fn(&Path, u32) -> Result<Vec<u8>, AgentError>,
{
    while let Ok(call) = jobs.recv() {
        let id = call.id.clone();
        if !responses
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pending
            .contains(&id)
        {
            continue;
        }
        let Some(reply) = execute_tool_tracked(call, stdin_closed, worker_state, execute, embed) else {
            responses.lock().unwrap_or_else(|e| e.into_inner()).take_pending(&id);
            continue;
        };
        let mut state = responses.lock().unwrap_or_else(|e| e.into_inner());
        if state.take_pending(&id) {
            write_line(&mut state.writer, &reply)?;
        }
    }
    Ok(())
}

#[derive(Default)]
struct Session {
    legacy_initialized: bool,
    modern_seen: bool,
}

enum Action {
    Ignore,
    Reply(Value),
    Call(Call),
    Cancel(Value),
}

struct Call {
    id: Value,
    modern: bool,
    tool: Tool,
    arguments: Value,
}

impl Session {
    fn parse(&mut self, message: &[u8]) -> Action {
        let Ok(value) = serde_json::from_slice::<Value>(message) else {
            return Action::Reply(rpc_error(Value::Null, -32700, "Parse error", None));
        };
        let invalid = || Action::Reply(rpc_error(Value::Null, -32600, "Invalid request", None));
        if value.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return invalid();
        }
        let Some(method) = value.get("method").and_then(Value::as_str) else {
            return invalid();
        };
        let params = value.get("params");
        let Some(id) = value.get("id") else {
            if method == "notifications/cancelled"
                && let Some(id) = params
                    .and_then(|params| params.get("requestId"))
                    .filter(|id| valid_id(id))
            {
                return Action::Cancel(id.clone());
            }
            return Action::Ignore;
        };
        if !valid_id(id) {
            return invalid();
        }
        let invalid_params = |message| Action::Reply(rpc_error(id.clone(), -32602, message, None));
        let (params, empty) = (params.and_then(Value::as_object), Map::new());
        if params.is_none() && value.get("params").is_some() {
            return invalid_params("params must be an object");
        }
        let params = params.unwrap_or(&empty);

        let meta = params.get("_meta");
        let has_modern_meta = [PROTOCOL_VERSION, CLIENT_CAPABILITIES, CLIENT_INFO]
            .iter()
            .any(|key| meta.and_then(|meta| meta.get(key)).is_some());
        if method == "initialize" && !has_modern_meta {
            if params.get("protocolVersion").and_then(Value::as_str).is_none()
                || params.get("capabilities").and_then(Value::as_object).is_none()
                || !params.get("clientInfo").is_some_and(valid_implementation)
            {
                return invalid_params("initialize requires protocolVersion, capabilities and clientInfo");
            }
            self.legacy_initialized = true;
            return Action::Reply(success(
                id.clone(),
                false,
                json!({
                    "protocolVersion": LEGACY,
                    "capabilities": {"tools": {}},
                    "serverInfo": server_info()
                }),
            ));
        }
        let modern = has_modern_meta
            || method == "server/discover"
            || (!self.legacy_initialized && (method != "ping" || self.modern_seen));
        if modern {
            let version = meta.and_then(|meta| meta.get(PROTOCOL_VERSION)).and_then(Value::as_str);
            let capabilities = meta
                .and_then(|meta| meta.get(CLIENT_CAPABILITIES))
                .and_then(Value::as_object);
            let (Some(version), Some(_)) = (version, capabilities) else {
                return invalid_params("params._meta requires protocolVersion and clientCapabilities");
            };
            if meta
                .and_then(|meta| meta.get(CLIENT_INFO))
                .is_some_and(|info| !valid_implementation(info))
            {
                return invalid_params("clientInfo requires name and version");
            }
            if version != MODERN {
                return Action::Reply(rpc_error(
                    id.clone(),
                    -32022,
                    "Unsupported protocol version",
                    Some(json!({
                        "supported": SUPPORTED,
                        "requested": version
                    })),
                ));
            }
            self.modern_seen = true;
        }

        let result = match method {
            "ping" => json!({}),
            "server/discover" => json!({
                "supportedVersions": SUPPORTED,
                "capabilities": {"tools": {}},
                "ttlMs": 3_600_000,
                "cacheScope": "public"
            }),
            "tools/list" => {
                if params.contains_key("cursor") {
                    return invalid_params("Unknown page cursor");
                }
                if modern {
                    json!({"tools": tools::list(), "ttlMs": 300_000, "cacheScope": "public"})
                } else {
                    json!({"tools": tools::list()})
                }
            }
            "tools/call" => {
                let Some(name) = params.get("name").and_then(Value::as_str) else {
                    return invalid_params("Tool name is required");
                };
                let Some(tool) = Tool::find(name) else {
                    return Action::Reply(rpc_error(id.clone(), -32602, &format!("Unknown tool: {name}"), None));
                };
                let arguments = match params.get("arguments") {
                    Some(args) if args.is_object() => args.clone(),
                    Some(_) => return invalid_params("Tool arguments must be an object"),
                    None => json!({}),
                };
                return Action::Call(Call {
                    id: id.clone(),
                    modern,
                    tool,
                    arguments,
                });
            }
            _ => return Action::Reply(rpc_error(id.clone(), -32601, "Method not found", None)),
        };
        Action::Reply(success(id.clone(), modern, result))
    }
}

fn valid_id(id: &Value) -> bool {
    id.is_string() || id.is_i64() || id.is_u64()
}

fn valid_implementation(info: &Value) -> bool {
    ["name", "version"]
        .iter()
        .all(|key| info.get(key).and_then(Value::as_str).is_some())
}

fn server_info() -> Value {
    json!({"name":"loupe", "version": env!("CARGO_PKG_VERSION")})
}

fn success(id: Value, modern: bool, mut result: Value) -> Value {
    if modern {
        result["resultType"] = Value::String("complete".into());
        result["_meta"] = json!({SERVER_INFO: server_info()});
    }
    json!({"jsonrpc":"2.0", "id": id, "result": result})
}

fn rpc_error(id: Value, code: i32, message: &str, data: Option<Value>) -> Value {
    let mut error = json!({"code":code, "message":message});
    if let Some(data) = data {
        error["data"] = data;
    }
    json!({"jsonrpc":"2.0", "id":id, "error":error})
}

#[cfg(test)]
fn execute_tool(
    call: Call,
    execute: impl FnOnce(Request) -> AgentResult,
    embed: impl FnOnce(&Path, u32) -> Result<Vec<u8>, AgentError>,
) -> Value {
    let mut image = None;
    let result = call.tool.invoke(call.arguments).and_then(|invocation| {
        let result = execute(invocation.request)?;
        if let Some(max_side) = invocation.image_side {
            let path = result
                .get("path")
                .and_then(Value::as_str)
                .ok_or_else(|| AgentError::new(ErrorCode::Internal, "截图结果缺少图片路径"))?;
            image = Some(embed(Path::new(path), max_side)?);
        }
        Ok(result)
    });
    tool_reply(call.id, call.modern, result, image)
}

fn execute_tool_tracked(
    call: Call,
    stdin_closed: &AtomicBool,
    worker_state: &Arc<(Mutex<WorkerState>, Condvar)>,
    execute: &impl Fn(Request) -> AgentResult,
    embed: &impl Fn(&Path, u32) -> Result<Vec<u8>, AgentError>,
) -> Option<Value> {
    let interactive = is_interactive_tool(call.tool);
    let mut image = None;
    let result = match call.tool.invoke(call.arguments) {
        Err(err) => Err(err),
        Ok(invocation) => {
            if interactive && stdin_closed.load(Ordering::Acquire) {
                return None;
            }
            let _interactive = interactive.then(|| InteractiveGuard::enter(worker_state));
            execute(invocation.request).and_then(|result| {
                if let Some(max_side) = invocation.image_side {
                    let path = result
                        .get("path")
                        .and_then(Value::as_str)
                        .ok_or_else(|| AgentError::new(ErrorCode::Internal, "截图结果缺少图片路径"))?;
                    image = Some(embed(Path::new(path), max_side)?);
                }
                Ok(result)
            })
        }
    };
    Some(tool_reply(call.id, call.modern, result, image))
}

fn tool_reply(id: Value, modern: bool, result: AgentResult, image: Option<Vec<u8>>) -> Value {
    let (data, code) = cli_result(result);
    let mut content = Vec::with_capacity(2);
    if let Some(png) = image {
        content.push(json!({"type":"image", "mimeType":"image/png", "data":encode_base64(&png)}));
    }
    content.push(json!({"type":"text", "text":data.to_string()}));
    success(id, modern, json!({"content":content, "isError":code != 0}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{CaptureRequest, CaptureTarget, OcrFormat};

    fn parse(session: &mut Session, input: Value) -> Action {
        session.parse(&serde_json::to_vec(&input).unwrap())
    }

    fn reply(session: &mut Session, request: Value) -> Value {
        let Action::Reply(reply) = parse(session, request) else {
            panic!("expected response")
        };
        reply
    }

    fn call(session: &mut Session, request: Value) -> Call {
        let Action::Call(call) = parse(session, request) else {
            panic!("expected tool call")
        };
        call
    }

    fn modern_meta() -> Value {
        json!({PROTOCOL_VERSION: MODERN, CLIENT_CAPABILITIES: {}})
    }

    fn legacy_init(session: &mut Session) -> Value {
        reply(
            session,
            json!({
                "jsonrpc":"2.0", "id":1, "method":"initialize", "params":{
                    "protocolVersion":"2025-11-25", "capabilities":{},
                    "clientInfo":{"name":"client", "version":"1.0"}
                }
            }),
        )
    }

    #[test]
    fn legacy_handshake_listing_and_call() {
        let mut session = Session::default();
        assert_eq!(
            legacy_init(&mut session),
            json!({
                "jsonrpc":"2.0", "id":1, "result":{
                    "protocolVersion":"2025-11-25", "capabilities":{"tools":{}}, "serverInfo":server_info()
                }
            })
        );
        assert!(matches!(
            parse(
                &mut session,
                json!({"jsonrpc":"2.0", "method":"notifications/initialized"})
            ),
            Action::Ignore
        ));
        let listing = reply(&mut session, json!({"jsonrpc":"2.0", "id":2, "method":"tools/list"}));
        assert_eq!(
            listing,
            json!({"jsonrpc":"2.0", "id":2, "result":{"tools":tools::list()}})
        );
        let names = listing["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["name"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            [
                "capture_screen",
                "capture_window",
                "list_windows",
                "ocr_image",
                "read_ui_tree",
                "ask_user_to_select",
                "pin_image",
                "record_user_steps",
                "search_history",
                "point_at"
            ]
        );
        let tool = call(
            &mut session,
            json!({"jsonrpc":"2.0", "id":3, "method":"tools/call",
            "params":{"name":"ocr_image", "arguments":{"path":"demo.png", "format":"markdown"}}}),
        );
        let result = execute_tool(
            tool,
            |request| {
                assert_eq!(
                    request,
                    Request::Ocr {
                        path: "demo.png".into(),
                        format: OcrFormat::Markdown
                    }
                );
                Ok(json!({"markdown":"你好"}))
            },
            |_, _| panic!("no image"),
        );
        assert_eq!(
            result,
            json!({"jsonrpc":"2.0", "id":3, "result":{
                "content":[{"type":"text", "text":"{\"markdown\":\"你好\",\"ok\":true}"}], "isError":false
            }})
        );
    }

    #[test]
    fn modern_metadata_discovery_cache_and_image_result() {
        let mut session = Session::default();
        let discovered = reply(
            &mut session,
            json!({"jsonrpc":"2.0", "id":"d", "method":"server/discover",
            "params":{"_meta": modern_meta()}}),
        );
        assert_eq!(
            discovered,
            json!({"jsonrpc":"2.0", "id":"d", "result": {
                "resultType":"complete", "supportedVersions":["2026-07-28", "2025-11-25"], "capabilities":{"tools":{}},
                "_meta":{"io.modelcontextprotocol/serverInfo":server_info()}, "ttlMs":3600000, "cacheScope":"public"
            }})
        );
        let listed = reply(
            &mut session,
            json!({"jsonrpc":"2.0", "id":"l", "method":"tools/list",
            "params":{"_meta": modern_meta()}}),
        );
        assert_eq!(
            listed["result"],
            json!({"resultType":"complete", "tools":tools::list(),
            "_meta":{"io.modelcontextprotocol/serverInfo":server_info()}, "ttlMs":300000, "cacheScope":"public"})
        );
        let tool = call(
            &mut Session::default(),
            json!({"jsonrpc":"2.0", "id":"cap", "method":"tools/call",
            "params":{"name":"capture_screen", "_meta":modern_meta()}}),
        );
        let result = execute_tool(
            tool,
            |request| {
                assert_eq!(
                    request,
                    Request::Capture(CaptureRequest {
                        target: CaptureTarget::Monitor(0),
                        out: None,
                        ocr: false,
                        redact: false,
                        max_side: Some(1568),
                    })
                );
                Ok(json!({"path":"demo.png"}))
            },
            |path, side| {
                assert_eq!(path, Path::new("demo.png"));
                assert_eq!(side, 1568);
                Ok(b"\x89PNG\r\n\x1a\n".to_vec())
            },
        );
        assert_eq!(
            result,
            json!({"jsonrpc":"2.0", "id":"cap", "result": {
                "resultType":"complete", "_meta":{"io.modelcontextprotocol/serverInfo":server_info()}, "isError":false,
                "content":[{"type":"image", "data":"iVBORw0KGgo=", "mimeType":"image/png"},
                    {"type":"text", "text":"{\"ok\":true,\"path\":\"demo.png\"}"}]
            }})
        );
    }

    #[test]
    fn validates_modern_version_fields_and_invocation_errors() {
        let mut session = Session::default();
        let invalid = reply(
            &mut session,
            json!({"jsonrpc":"2.0", "id":1, "method":"server/discover",
            "params":{"_meta":{PROTOCOL_VERSION:MODERN}}}),
        );
        assert_eq!(invalid["error"]["code"], -32602);
        let unsupported = reply(
            &mut session,
            json!({"jsonrpc":"2.0", "id":2, "method":"server/discover",
            "params":{"_meta":{PROTOCOL_VERSION:"2099-01-01", CLIENT_CAPABILITIES:{}}}}),
        );
        assert_eq!(
            unsupported["error"],
            json!({"code":-32022, "message":"Unsupported protocol version",
            "data":{"requested":"2099-01-01", "supported":["2026-07-28", "2025-11-25"]}})
        );
        let unknown = reply(
            &mut session,
            json!({"jsonrpc":"2.0", "id":3, "method":"tools/call",
            "params":{"name":"bad", "_meta":modern_meta()}}),
        );
        assert_eq!(unknown["error"]["code"], -32602);
        let tool = call(
            &mut session,
            json!({"jsonrpc":"2.0", "id":4, "method":"tools/call",
            "params":{"name":"capture_window", "arguments":{}, "_meta":modern_meta()}}),
        );
        let result = execute_tool(
            tool,
            |_| panic!("required field not handled"),
            |_, _| panic!("no image"),
        );
        assert_eq!(result["result"]["isError"], true);
        let data = serde_json::from_str::<Value>(result["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(data["error"]["code"], "invalid_argument");
    }

    #[test]
    fn parse_errors_and_cancellation_do_not_enter_tool_worker() {
        let mut session = Session::default();
        let Action::Reply(error) = session.parse(b"{") else {
            panic!("expected parse error")
        };
        assert_eq!(
            error,
            json!({"jsonrpc":"2.0", "id":null, "error":{"code":-32700, "message":"Parse error"}})
        );
        let Action::Cancel(id) = parse(
            &mut session,
            json!({"jsonrpc":"2.0", "method":"notifications/cancelled",
            "params":{"requestId":"job"}}),
        ) else {
            panic!("expected cancellation")
        };
        let mut state = Responses {
            writer: Vec::<u8>::new(),
            pending: vec![json!("job")],
        };
        assert!(state.take_pending(&id));
        assert!(!state.take_pending(&id));
    }

    #[derive(Clone, Default)]
    struct SharedWriter(Arc<Mutex<Vec<u8>>>);

    impl Write for SharedWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap_or_else(|e| e.into_inner()).extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn parse_output_lines(buf: &SharedWriter) -> Vec<Value> {
        let bytes = buf.0.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let text = String::from_utf8(bytes).expect("MCP 输出应为有效 UTF-8");
        text.lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str::<Value>(line).expect("每行应为合法 JSON-RPC"))
            .collect()
    }

    #[test]
    fn batch_initialize_and_missing_path_ocr_call_both_flush_before_eof_return() {
        let init = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "batch-client", "version": "1.0"}
            }
        });
        let bad_ocr = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {"name": "ocr_image", "arguments": {}}
        });
        let payload = format!("{init}\n{bad_ocr}\n");
        let output = SharedWriter::default();

        serve_io(
            io::Cursor::new(payload.into_bytes()),
            output.clone(),
            |_| panic!("missing path should fail argument validation before execute"),
            |_, _| panic!("no image"),
            Duration::from_secs(5),
        )
        .expect("批处理 stdin EOF 应正常返回");

        let lines = parse_output_lines(&output);
        assert_eq!(
            lines.len(),
            2,
            "initialize 与 ocr_image 两条响应都必须完整写回：{lines:?}"
        );
        assert_eq!(lines[0]["id"], json!(1));
        assert_eq!(lines[0]["result"]["protocolVersion"], json!(LEGACY));
        assert_eq!(lines[1]["id"], json!(2));
        assert_eq!(lines[1]["result"]["isError"], json!(true));
        let body = serde_json::from_str::<Value>(lines[1]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(body["error"]["code"], json!("invalid_argument"));
    }

    #[test]
    fn eof_waits_for_in_flight_non_interactive_tool_response() {
        let init = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "batch-client", "version": "1.0"}
            }
        });
        let ocr = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {"name": "ocr_image", "arguments": {"path": "sample.png"}}
        });
        let payload = format!("{init}\n{ocr}\n");
        let output = SharedWriter::default();

        serve_io(
            io::Cursor::new(payload.into_bytes()),
            output.clone(),
            |_req| {
                std::thread::sleep(Duration::from_millis(40));
                Ok(json!({"text": "Project Loupe 4207"}))
            },
            |_, _| panic!("no image"),
            Duration::from_secs(5),
        )
        .expect("在途非交互调用应在 EOF 前排空");

        let lines = parse_output_lines(&output);
        assert_eq!(lines.len(), 2, "延迟返回的非交互工具响应不应在 EOF 丢失：{lines:?}");
        assert_eq!(lines[1]["id"], json!(2));
        assert_eq!(lines[1]["result"]["isError"], json!(false));
        let body = serde_json::from_str::<Value>(lines[1]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(body["text"], json!("Project Loupe 4207"));
    }

    #[test]
    fn eof_does_not_hang_on_blocked_interactive_tool() {
        let call_req = json!({
            "jsonrpc": "2.0",
            "id": "sel-1",
            "method": "tools/call",
            "params": {"name": "ask_user_to_select", "arguments": {}, "_meta": modern_meta()}
        });
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Arc::new(Mutex::new(release_rx));
        let output = SharedWriter::default();

        // 自定义输入源：发完一条交互工具调用后等 worker 进入执行，再触发 EOF
        struct StagedInput {
            first: Option<Vec<u8>>,
            started_rx: mpsc::Receiver<()>,
        }
        impl io::Read for StagedInput {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if let Some(bytes) = self.first.take() {
                    let n = bytes.len().min(buf.len());
                    buf[..n].copy_from_slice(&bytes[..n]);
                    return Ok(n);
                }
                let _ = self.started_rx.recv_timeout(Duration::from_secs(2));
                Ok(0)
            }
        }

        let staged = io::BufReader::new(StagedInput {
            first: Some(format!("{call_req}\n").into_bytes()),
            started_rx,
        });
        let t0 = Instant::now();
        let release_for_worker = Arc::clone(&release_rx);
        serve_io(
            staged,
            output,
            move |_| {
                let _ = started_tx.send(());
                let _ = release_for_worker
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .recv_timeout(Duration::from_secs(5));
                Ok(json!({"path": "unused.png"}))
            },
            |_, _| Ok(Vec::new()),
            Duration::from_secs(10),
        )
        .expect("阻塞中的交互工具不应卡死 EOF 退出");
        let elapsed = t0.elapsed();
        let _ = release_tx.send(());
        assert!(
            elapsed < Duration::from_secs(2),
            "交互工具在 stdin EOF 后不应等待 10s 超时，实际耗时 {elapsed:?}"
        );
    }

    #[test]
    fn eof_respects_shutdown_timeout_for_hung_non_interactive_tool() {
        let ocr = json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": {"name": "ocr_image", "arguments": {"path": "hang.png"}, "_meta": modern_meta()}
        });
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Arc::new(Mutex::new(release_rx));
        let release_for_worker = Arc::clone(&release_rx);
        let output = SharedWriter::default();

        let t0 = Instant::now();
        serve_io(
            io::Cursor::new(format!("{ocr}\n").into_bytes()),
            output,
            move |_| {
                let _ = release_for_worker
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .recv_timeout(Duration::from_secs(5));
                Ok(json!({"text": "late"}))
            },
            |_, _| Ok(Vec::new()),
            Duration::from_millis(80),
        )
        .expect("超时退出应返回 Ok");
        let elapsed = t0.elapsed();
        let _ = release_tx.send(());
        assert!(
            elapsed < Duration::from_secs(2),
            "超时的非交互任务应按关闭上限及时退出，实际耗时 {elapsed:?}"
        );
    }
}
