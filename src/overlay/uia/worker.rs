// SPDX-License-Identifier: GPL-3.0-only
//! UIA 查询线程（二级）：批量 `FindAllBuildCache` + 两阶段抓取。
//!
//! 所有 COM 对象都在这个线程里创建与使用，跨线程只传纯数据（`Request` / `Reply`）。
//! 阶段 1 约 5~20ms 定点下钻光标并收获沿途兄弟；阶段 2 趁空闲做浅层 BFS，遇新请求立即让路。

use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
use windows::Win32::UI::Accessibility::{
    AutomationElementMode_Full, CUIAutomation, IUIAutomation, IUIAutomationCacheRequest, IUIAutomationCondition,
    IUIAutomationElement, IUIAutomationTreeWalker, TreeScope_Children, UIA_BoundingRectanglePropertyId,
    UIA_IsOffscreenPropertyId, UIA_ProcessIdPropertyId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowThreadProcessId, IsHungAppWindow, IsWindow, PostMessageW, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_NULL,
    WindowFromPoint,
};

use super::super::wndproc::WM_SNAP_RESULT;
use super::{Mailbox, Rect4, Reply, Request, RequestMode, debug, geom};

const MAX_DRILL_DEPTH: usize = 32;
const MAX_ANCESTOR_WALK: usize = 48;
const PHASE1_EXPANSIONS: usize = 32;
const MAX_BRANCH_PER_LEVEL: usize = 4;
const BFS_MAX_DEPTH: usize = 6;
const PHASE2_MAX_MS: u64 = 65;
const PHASE2_MAX_EXPANSIONS: usize = 90;
const MAX_RECTS: usize = 1500;
const BFS_MIN_CONTAINER: i32 = 12;
const MAX_REPLY_QUEUE: usize = 64;
const HUNG_PROBE_TIMEOUT_MS: u32 = 50;

/// 进入 UIA COM 前先检查目标窗口是否仍然响应：
/// 已被系统标为挂起或 50ms 内未响应 `WM_NULL` 时立刻跳过，避免单个卡死进程拖住整个 UIA 线程。
pub(super) fn is_window_responsive(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() || IsHungAppWindow(hwnd).as_bool() {
            return false;
        }
        SendMessageTimeoutW(
            hwnd,
            WM_NULL,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            HUNG_PROBE_TIMEOUT_MS,
            None,
        )
        .0 != 0
    }
}

/// worker 句柄：覆盖层析构时关闭信箱唤醒线程退出（不阻塞 join，避免被卡死进程拖住）。
pub(super) struct Worker {
    mailbox: Arc<Mailbox>,
    /// 回包队列：worker 追加、覆盖层在 `WM_SNAP_RESULT` 里一次性取空。
    pub(super) replies: Arc<Mutex<Vec<Reply>>>,
    _thread: std::thread::JoinHandle<()>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.mailbox.close();
    }
}

impl Worker {
    /// 起线程并做 COM 初始化（与覆盖层淡入重叠）。
    pub(super) fn spawn(overlay: HWND) -> Self {
        let mailbox = Arc::new(Mailbox::new());
        let replies: Arc<Mutex<Vec<Reply>>> = Arc::new(Mutex::new(Vec::new()));
        let (mb, q, raw) = (Arc::clone(&mailbox), Arc::clone(&replies), overlay.0 as isize);
        Self {
            mailbox,
            replies,
            _thread: std::thread::spawn(move || run(mb, HWND(raw as *mut core::ffi::c_void), q)),
        }
    }

    pub(super) fn send(&self, req: Request) -> bool {
        self.mailbox.post(req)
    }
}

struct UiaCtx {
    uia: IUIAutomation,
    cache: IUIAutomationCacheRequest,
    true_cond: IUIAutomationCondition,
    walker: Option<IUIAutomationTreeWalker>,
}

impl UiaCtx {
    fn init() -> Option<Self> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let uia: IUIAutomation = unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
            .inspect_err(|e| debug(&format!("CoCreateInstance 失败：{}", e.message())))
            .ok()?;
        let true_cond = unsafe { uia.CreateTrueCondition() }
            .inspect_err(|e| debug(&format!("CreateTrueCondition 失败：{}", e.message())))
            .ok()?;
        let cache = unsafe {
            let c = uia.CreateCacheRequest().ok()?;
            let _ = c.AddProperty(UIA_BoundingRectanglePropertyId);
            let _ = c.AddProperty(UIA_IsOffscreenPropertyId);
            let _ = c.AddProperty(UIA_ProcessIdPropertyId);
            let _ = c.SetAutomationElementMode(AutomationElementMode_Full);
            let _ = c.SetTreeFilter(&true_cond);
            c
        };
        let walker = unsafe { uia.ControlViewWalker().ok() };
        Some(Self {
            uia,
            cache,
            true_cond,
            walker,
        })
    }

    /// 光标点穿透查询（仅在覆盖层尚未挡住目标且命中的非本进程元素时生效）：
    /// 一步穿透深层 DOM 树并沿 `ControlViewWalker` 向上回溯祖先容器链，每步检查新请求与时间预算以便快速让路。
    fn probe_point_ancestors(
        &self,
        req: &Request,
        mailbox: &Mailbox,
        deadline: Instant,
        seen: &mut HashSet<Rect4>,
        out: &mut Vec<Rect4>,
    ) {
        if mailbox.has_pending() || Instant::now() >= deadline {
            return;
        }
        let pt = POINT { x: req.x, y: req.y };
        let self_pid = std::process::id();
        // 覆盖层全屏置顶显示期间 WindowFromPoint 命中的必是本进程窗口：
        // 直接跳过，避免 ElementFromPointBuildCache 给自家 UI 线程发同步 WM_GETOBJECT 造成悬停卡顿。
        let top_hwnd = unsafe { WindowFromPoint(pt) };
        if !top_hwnd.0.is_null() {
            let mut hit_pid = 0u32;
            unsafe { GetWindowThreadProcessId(top_hwnd, Some(&mut hit_pid)) };
            if hit_pid == self_pid {
                return;
            }
        }
        let Ok(mut cur) = (unsafe { self.uia.ElementFromPointBuildCache(pt, &self.cache) }) else {
            return;
        };
        if unsafe { cur.CachedProcessId().ok() } == Some(self_pid as i32) {
            return;
        }
        for _ in 0..MAX_ANCESTOR_WALK {
            if mailbox.has_pending() || Instant::now() >= deadline {
                break;
            }
            let offscreen = unsafe { cur.CachedIsOffscreen().ok().is_some_and(|b| b.as_bool()) };
            if !offscreen
                && let Some(raw) = rect_of(&cur)
                && let Some(clipped) = geom::clip(raw, req.frame)
                && geom::contains(clipped, (req.x, req.y))
            {
                if geom::is_emittable(clipped, req.frame) {
                    push_unique(seen, out, clipped);
                }
                if geom::is_near_frame(clipped, req.frame) {
                    break;
                }
            }
            let Some(walker) = self.walker.as_ref() else {
                break;
            };
            match unsafe { walker.GetParentElementBuildCache(&cur, &self.cache) } {
                Ok(parent) => cur = parent,
                Err(_) => break,
            }
        }
    }

    /// 单次跨进程 COM IPC 展开直接子元素，过滤离屏与极小元素；整窗包装层只标 `emit = false` 仍继续下钻。
    fn expand_children(&self, parent: &IUIAutomationElement, frame: Rect4) -> Vec<ChildNode> {
        let Ok(arr) = (unsafe { parent.FindAllBuildCache(TreeScope_Children, &self.true_cond, &self.cache) }) else {
            return Vec::new();
        };
        let len = unsafe { arr.Length() }.unwrap_or(0).max(0);
        let mut out = Vec::with_capacity((len as usize).min(64));
        for i in 0..len {
            let Ok(el) = (unsafe { arr.GetElement(i) }) else {
                continue;
            };
            if unsafe { el.CachedIsOffscreen().ok().is_some_and(|b| b.as_bool()) } {
                continue;
            }
            let Some(clipped) = rect_of(&el)
                .and_then(|raw| geom::clip(raw, frame))
                .filter(|c| c.2 > 2 && c.3 > 2)
            else {
                continue;
            };
            out.push(ChildNode {
                el,
                clipped,
                emit: geom::is_emittable(clipped, frame),
            });
        }
        out
    }
}

struct ChildNode {
    el: IUIAutomationElement,
    clipped: Rect4,
    emit: bool,
}

fn run(mailbox: Arc<Mailbox>, overlay: HWND, replies: Arc<Mutex<Vec<Reply>>>) {
    let Some(ctx) = UiaCtx::init() else {
        mailbox.close();
        return;
    };
    if !mailbox.has_pending() {
        let p = POINT {
            x: i32::MIN,
            y: i32::MIN,
        };
        let _ = unsafe { ctx.uia.ElementFromPointBuildCache(p, &ctx.cache) };
    }
    let mut push_reply = |reply: Reply| {
        if let Ok(mut q) = replies.lock() {
            if q.len() >= MAX_REPLY_QUEUE {
                q.drain(..MAX_REPLY_QUEUE / 2);
            }
            q.push(reply);
        }
        unsafe {
            let _ = PostMessageW(Some(overlay), WM_SNAP_RESULT, WPARAM(0), LPARAM(0));
        }
    };
    while let Some(req) = mailbox.take_blocking() {
        run_request(&ctx, &mailbox, &req, &mut push_reply);
    }
}

fn rect_of(el: &IUIAutomationElement) -> Option<Rect4> {
    unsafe {
        let rc: RECT = el.CachedBoundingRectangle().ok()?;
        let (w, h) = (rc.right.saturating_sub(rc.left), rc.bottom.saturating_sub(rc.top));
        (w > 0 && h > 0).then_some((rc.left, rc.top, w, h))
    }
}

fn push_unique(seen: &mut HashSet<Rect4>, out: &mut Vec<Rect4>, r: Rect4) {
    if seen.len() < MAX_RECTS && seen.insert(r) {
        out.push(r);
    }
}

fn maybe_queue_bfs(frontier: &mut VecDeque<(IUIAutomationElement, usize)>, ch: ChildNode, next_depth: usize) {
    if next_depth < BFS_MAX_DEPTH && ch.clipped.2 >= BFS_MIN_CONTAINER && ch.clipped.3 >= BFS_MIN_CONTAINER {
        frontier.push_back((ch.el, next_depth));
    }
}

/// 阶段 1：向 `(req.x, req.y)` 定点下钻并顺手收获沿途全部可见兄弟，剩余分支移交阶段 2 队列。
/// 每步展开前均检查新请求抢占与时间预算，防止鼠标快速划过复杂 DOM 时把旧请求跑满 48 次展开。
fn phase1_drill(
    ctx: &UiaCtx,
    root: IUIAutomationElement,
    req: &Request,
    mailbox: &Mailbox,
    deadline: Instant,
    seen: &mut HashSet<Rect4>,
) -> (Vec<Rect4>, VecDeque<(IUIAutomationElement, usize)>, usize) {
    let mut rects = Vec::new();
    let is_snapshot = req.mode == RequestMode::Snapshot;
    if is_snapshot {
        for r in geom::seed_window_rects(req.hwnd, req.frame) {
            push_unique(seen, &mut rects, r);
        }
    }
    // 优先用 ElementFromPoint 一步直达光标下最深节点并回溯完整祖先链（穿透深层 DOM 与 WebView2）
    ctx.probe_point_ancestors(req, mailbox, deadline, seen, &mut rects);
    // 紧致优先 DFS 下钻：优先展开包含光标的最小面积子节点直达 32 层深（穿透 Chrome/Electron/WebView2 深层 DOM），
    // 彻底避免旧 BFS 在 3~4 层重叠容器处耗尽配额导致锁不到内嵌滚动面板的问题。
    let mut drill_stack = vec![(root, 0usize)];
    let mut frontier = VecDeque::new();
    let mut expansions = 0usize;

    while let Some((node, depth)) = drill_stack.pop() {
        if mailbox.has_pending() || Instant::now() >= deadline {
            break;
        }
        if expansions >= PHASE1_EXPANSIONS {
            if is_snapshot && depth < BFS_MAX_DEPTH {
                frontier.push_back((node, depth));
            }
            continue;
        }
        expansions += 1;
        let mut containing: Vec<(i64, ChildNode)> = Vec::new();
        for ch in ctx.expand_children(&node, req.frame) {
            if ch.emit {
                push_unique(seen, &mut rects, ch.clipped);
            }
            if geom::contains(ch.clipped, (req.x, req.y)) {
                containing.push((ch.clipped.2 as i64 * ch.clipped.3 as i64, ch));
            } else if is_snapshot {
                maybe_queue_bfs(&mut frontier, ch, depth + 1);
            }
        }
        containing.sort_by_key(|(area, _)| *area);
        let mut to_push: Vec<IUIAutomationElement> = Vec::new();
        for (idx, (_, ch)) in containing.into_iter().enumerate() {
            if idx < MAX_BRANCH_PER_LEVEL && depth + 1 < MAX_DRILL_DEPTH {
                to_push.push(ch.el);
            } else if is_snapshot {
                maybe_queue_bfs(&mut frontier, ch, depth + 1);
            }
        }
        // 逆序压栈，确保面积最小（最紧致）的包含容器最先被弹出下钻
        for el in to_push.into_iter().rev() {
            drill_stack.push((el, depth + 1));
        }
    }
    if !is_snapshot
        && rects.is_empty()
        && let Some(ca) = geom::client_area(req.hwnd, req.frame)
    {
        push_unique(seen, &mut rects, ca);
    }
    (rects, frontier, expansions)
}

enum Phase2Stop {
    Done,
    Preempted,
    Hung,
}

/// 阶段 2：趁空闲做全窗浅层 BFS，每次迭代前检查信箱与窗口响应，遇新请求让路、遇挂起报告错误以触发熔断。
fn phase2_bfs(
    ctx: &UiaCtx,
    hwnd: HWND,
    mut frontier: VecDeque<(IUIAutomationElement, usize)>,
    mailbox: &Mailbox,
    frame: Rect4,
    t0: Instant,
    seen: &mut HashSet<Rect4>,
) -> (Vec<Rect4>, usize, Phase2Stop) {
    let mut rects = Vec::new();
    let mut expansions = 0usize;
    let mut stop = Phase2Stop::Done;
    while let Some((node, depth)) = frontier.pop_front() {
        if mailbox.has_pending() {
            stop = Phase2Stop::Preempted;
            break;
        }
        if unsafe { IsHungAppWindow(hwnd) }.as_bool() {
            stop = Phase2Stop::Hung;
            break;
        }
        if expansions >= PHASE2_MAX_EXPANSIONS
            || seen.len() >= MAX_RECTS
            || t0.elapsed().as_millis() as u64 >= PHASE2_MAX_MS
        {
            break;
        }
        expansions += 1;
        for ch in ctx.expand_children(&node, frame) {
            if ch.emit {
                push_unique(seen, &mut rects, ch.clipped);
            }
            maybe_queue_bfs(&mut frontier, ch, depth + 1);
        }
    }
    (rects, expansions, stop)
}

fn run_request(ctx: &UiaCtx, mailbox: &Mailbox, req: &Request, push_reply: &mut impl FnMut(Reply)) {
    let t0 = Instant::now();
    let hwnd = HWND(req.hwnd as *mut core::ffi::c_void);
    if !is_window_responsive(hwnd) {
        let ms = t0.elapsed().as_millis() as u64;
        debug(&format!(
            "seq={} 窗口无响应，跳过 UIA COM hwnd={:#x} 耗时 {ms}ms",
            req.seq, req.hwnd
        ));
        push_reply(Reply::err(req, ms, "窗口无响应".into()));
        return;
    }
    let root = match unsafe { ctx.uia.ElementFromHandleBuildCache(hwnd, &ctx.cache) } {
        Ok(e) => e,
        Err(e) => {
            push_reply(Reply::err(req, t0.elapsed().as_millis() as u64, e.message()));
            return;
        }
    };

    let mut seen = HashSet::new();
    let phase1_deadline = t0 + std::time::Duration::from_millis(100);
    let (p1_rects, frontier, p1_exp) = phase1_drill(ctx, root, req, mailbox, phase1_deadline, &mut seen);
    let p1_ms = t0.elapsed().as_millis() as u64;
    let (seq, x, y, mode, p1_n) = (req.seq, req.x, req.y, req.mode, p1_rects.len());
    debug(&format!(
        "seq={seq} 阶段1 点({x},{y}) 模式={mode:?} 展开 {p1_exp} 矩形 {p1_n} 耗时 {p1_ms}ms"
    ));
    let p1_done = mode == RequestMode::DrillOnly;
    push_reply(Reply::ok(req, p1_rects, p1_done, Some((x, y)), p1_ms));

    if mode != RequestMode::Snapshot || mailbox.has_pending() {
        return;
    }
    let (p2_rects, p2_exp, stop) = phase2_bfs(ctx, hwnd, frontier, mailbox, req.frame, t0, &mut seen);
    match stop {
        Phase2Stop::Hung => {
            let ms = t0.elapsed().as_millis() as u64;
            debug(&format!("seq={seq} 阶段2 目标窗口挂起，立即中止并熔断 耗时 {ms}ms"));
            push_reply(Reply::err(req, ms, "窗口在扫描期间无响应".into()));
        }
        Phase2Stop::Preempted if p2_rects.is_empty() => {
            debug(&format!("seq={seq} 阶段2 被新请求抢占，立即让路"));
        }
        Phase2Stop::Preempted | Phase2Stop::Done => {
            let done = matches!(stop, Phase2Stop::Done);
            let (p2_ms, p2_n) = (t0.elapsed().as_millis() as u64, p2_rects.len());
            debug(&format!(
                "seq={seq} 阶段2 展开 {p2_exp} 新增矩形 {p2_n} 完成={done} 总耗时 {p2_ms}ms"
            ));
            push_reply(Reply::ok(req, p2_rects, done, None, p2_ms));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GW_HWNDNEXT, GetClassNameW, GetTopWindow, GetWindow, GetWindowRect,
        HWND_MESSAGE, IsIconic, IsWindowVisible, WINDOW_EX_STYLE, WINDOW_STYLE,
    };
    use windows::core::w;

    #[test]
    fn responsive_check_rejects_null_and_unresponsive_windows_and_accepts_live_window() {
        assert!(!is_window_responsive(HWND::default()));

        // 同线程消息窗口直接响应 WM_NULL
        let live = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!(""),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }
        .expect("创建测试消息窗口");
        assert!(is_window_responsive(live));
        unsafe {
            let _ = DestroyWindow(live);
        }

        // 不泵消息的后台线程窗口：应在 ~50ms 超时返回 false，绝不阻塞
        let (tx_hwnd, rx_hwnd) = mpsc::channel::<isize>();
        let (tx_done, rx_done) = mpsc::channel::<()>();
        let handle = std::thread::spawn(move || {
            let hung = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("STATIC"),
                    w!(""),
                    WINDOW_STYLE(0),
                    0,
                    0,
                    0,
                    0,
                    Some(HWND_MESSAGE),
                    None,
                    None,
                    None,
                )
            }
            .expect("创建阻塞线程消息窗口");
            let _ = tx_hwnd.send(hung.0 as isize);
            let _ = rx_done.recv();
            unsafe {
                let _ = DestroyWindow(hung);
            }
        });
        let raw = rx_hwnd.recv().expect("收到窗口句柄");
        let hung = HWND(raw as *mut core::ffi::c_void);
        let t0 = Instant::now();
        let ok = is_window_responsive(hung);
        let elapsed = t0.elapsed();
        let _ = tx_done.send(());
        let _ = handle.join();
        assert!(!ok, "未泵消息的窗口应被判定为无响应");
        assert!(
            elapsed.as_millis() < 500,
            "无响应预检应快速超时返回，实际耗时 {elapsed:?}"
        );
    }

    /// 真桌面集成测试（手动触发）：逐个可见顶层窗口跑两阶段扫描，打印矩形数与耗时。
    /// `cargo test -- --ignored --nocapture uia_query_each_window`
    #[test]
    #[ignore = "需要真实桌面"]
    fn uia_query_each_window() {
        let Some(ctx) = UiaCtx::init() else {
            panic!("UIA 初始化失败");
        };
        let mb = Mailbox::new();
        let mut hwnd = unsafe { GetTopWindow(None) }.unwrap_or_default();
        let mut seen = 0;
        while !hwnd.is_invalid() {
            if unsafe { IsWindowVisible(hwnd).as_bool() } && !unsafe { IsIconic(hwnd).as_bool() } {
                let mut buf = [0u16; 128];
                let n = unsafe { GetClassNameW(hwnd, &mut buf) };
                let class = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
                let mut rc = RECT::default();
                if unsafe { GetWindowRect(hwnd, &mut rc) }.is_ok() {
                    let frame = (rc.left, rc.top, rc.right - rc.left, rc.bottom - rc.top);
                    if frame.2 > 40 && frame.3 > 40 {
                        let req = Request {
                            seq: 1,
                            hwnd: hwnd.0 as isize,
                            x: frame.0 + frame.2 / 2,
                            y: frame.1 + frame.3 / 2,
                            frame,
                            mode: RequestMode::Snapshot,
                        };
                        let mut replies = Vec::new();
                        run_request(&ctx, &mb, &req, &mut |r| replies.push(r));
                        let total_rects: usize = replies.iter().map(|r| r.rects.len()).sum();
                        let last_ms = replies.last().map_or(0, |r| r.elapsed_ms);
                        println!(
                            "{class} 框{}x{}@{},{} -> {} 包 共 {total_rects} 个矩形 耗时 {last_ms}ms",
                            frame.2,
                            frame.3,
                            frame.0,
                            frame.1,
                            replies.len()
                        );
                        seen += 1;
                    }
                }
            }
            hwnd = match unsafe { GetWindow(hwnd, GW_HWNDNEXT) } {
                Ok(h) => h,
                Err(_) => break,
            };
        }
        println!("共 {seen} 个窗口");
    }
}
