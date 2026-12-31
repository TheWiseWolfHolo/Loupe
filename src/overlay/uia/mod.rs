// SPDX-License-Identifier: GPL-3.0-only
//! 控件级捕捉的覆盖层侧状态（二级）：请求调度、回包队列取用与熔断。
//! 真正的 UIA 调用在 `worker` 线程里（无响应目标会阻塞 10 秒）。
//!
//! 配合 `snap::cache` 的每窗口空间矩形缓存：worker 阶段 1 约 5~20ms 返回光标路径与沿途兄弟，
//! 阶段 2 趁空闲扫完浅层 BFS，此后窗口内移动全程纯 Rust 零等待命中。

mod geom;
mod worker;

use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, IsHungAppWindow};

pub(super) use geom::Rect4;

/// 慢窗口或出错窗口的冷却时间：卡死或拒绝访问后先跳过，冷却后再重试一次。
const BLOCK_FOR: Duration = Duration::from_secs(30);
/// 超过它就判定这个窗口慢，进入熔断冷却。
const SLOW_MS: u64 = 1000;

/// 查询模式：首次访问窗口或缓存未完时做两阶段快照；已完成窗口只按需深钻大区域。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RequestMode {
    Snapshot,
    DrillOnly,
}

/// 发给 worker 线程的单次查询请求。
pub(super) struct Request {
    pub(super) seq: u64,
    pub(super) hwnd: isize,
    pub(super) x: i32,
    pub(super) y: i32,
    /// 该窗口的 DWM 扩展边框（屏幕物理像素）。
    pub(super) frame: Rect4,
    pub(super) mode: RequestMode,
}

/// worker 回包（纯屏幕物理像素数据）。
pub(super) struct Reply {
    pub(super) seq: u64,
    pub(super) hwnd: isize,
    pub(super) frame: Rect4,
    /// 本次收集到的可见子元素矩形（已裁到 `frame`、不含整窗与微小噪点）。
    pub(super) rects: Vec<Rect4>,
    /// 该窗口整窗映射是否已完成（阶段 1 为 false；阶段 2 自然结束或 `DrillOnly` 为 true）。
    pub(super) is_complete: bool,
    /// 阶段 1 定点下钻的屏幕坐标，供覆盖层记录已钻位置。
    pub(super) drilled_point: Option<(i32, i32)>,
    pub(super) elapsed_ms: u64,
    pub(super) error: Option<String>,
}

impl Reply {
    pub(super) fn ok(
        req: &Request,
        rects: Vec<Rect4>,
        is_complete: bool,
        drilled_point: Option<(i32, i32)>,
        elapsed_ms: u64,
    ) -> Self {
        Self {
            seq: req.seq,
            hwnd: req.hwnd,
            frame: req.frame,
            rects,
            is_complete,
            drilled_point,
            elapsed_ms,
            error: None,
        }
    }

    pub(super) fn err(req: &Request, elapsed_ms: u64, msg: String) -> Self {
        Self {
            seq: req.seq,
            hwnd: req.hwnd,
            frame: req.frame,
            rects: Vec::new(),
            is_complete: true,
            drilled_point: None,
            elapsed_ms,
            error: Some(msg),
        }
    }
}

struct MailboxState {
    latest: Option<Request>,
    closed: bool,
}

/// 覆盖最新请求的线程安全信箱：永不丢弃最新窗口请求，并支持阶段 2 随时抢占退出。
pub(super) struct Mailbox {
    state: Mutex<MailboxState>,
    cv: Condvar,
}

impl Mailbox {
    pub(super) fn new() -> Self {
        Self {
            state: Mutex::new(MailboxState {
                latest: None,
                closed: false,
            }),
            cv: Condvar::new(),
        }
    }

    pub(super) fn post(&self, req: Request) -> bool {
        let Ok(mut st) = self.state.lock() else {
            return false;
        };
        if st.closed {
            return false;
        }
        st.latest = Some(req);
        self.cv.notify_one();
        true
    }

    pub(super) fn take_blocking(&self) -> Option<Request> {
        let mut st = self.state.lock().ok()?;
        loop {
            if st.closed {
                return None;
            }
            if let Some(req) = st.latest.take() {
                return Some(req);
            }
            st = self.cv.wait(st).ok()?;
        }
    }

    /// 是否有新请求到来或 worker 已请求退出（供阶段 2 每次迭代前立即抢占）。
    pub(super) fn has_pending(&self) -> bool {
        self.state
            .lock()
            .map(|st| st.closed || st.latest.is_some())
            .unwrap_or(true)
    }

    pub(super) fn close(&self) {
        if let Ok(mut st) = self.state.lock() {
            st.closed = true;
            st.latest = None;
            self.cv.notify_all();
        }
    }
}

/// `LOUPE_DEBUG=1` 时打一行调试日志（与仓库其它调试输出同一口径）。
fn debug(msg: &str) {
    if crate::app::mouse::debug_enabled() {
        eprintln!("[loupe] uia: {msg}");
    }
}

/// 控件级捕捉的运行态。
#[derive(Default)]
pub(super) struct Uia {
    worker: Option<worker::Worker>,
    /// 最近发出的在途请求 `(代次, 目标窗口, 模式)`，用于避免同窗口反复重发打断阶段 2 BFS。
    in_flight: Option<(u64, isize, RequestMode)>,
    /// 熔断表：`(窗口, 解封时刻)`。
    blocked: Vec<(isize, Instant)>,
    next_gen: u64,
}

impl Uia {
    /// 起 worker（幂等）。COM 初始化与预热都在里面付掉，覆盖层不等它。
    pub(super) fn spawn(&mut self, overlay: HWND) {
        if self.worker.is_none() {
            debug("起 worker");
            self.worker = Some(worker::Worker::spawn(overlay));
        }
    }

    /// 异步请求扫描或深钻某个窗口。允许新请求覆盖旧窗口的未开始请求，不因旧窗口卡住切窗。
    pub(super) fn request(&mut self, hwnd: isize, x: i32, y: i32, frame: Rect4, mode: RequestMode) -> bool {
        if self.blocked(hwnd) {
            debug("目标窗口在熔断冷却中，跳过");
            return false;
        }
        if unsafe { IsHungAppWindow(HWND(hwnd as *mut core::ffi::c_void)) }.as_bool() {
            debug(&format!("目标窗口已挂起，提前熔断跳过 hwnd={hwnd:#x}"));
            self.block(hwnd);
            return false;
        }
        let Some(w) = &self.worker else {
            debug("worker 未起，跳过");
            return false;
        };
        self.next_gen += 1;
        let seq = self.next_gen;
        if !w.send(Request {
            seq,
            hwnd,
            x,
            y,
            frame,
            mode,
        }) {
            debug(&format!("seq={seq} worker 信箱已关闭，跳过"));
            return false;
        }
        debug(&format!(
            "seq={seq} 发请求 hwnd={hwnd:#x} 点({x},{y}) 边框={frame:?} 模式={mode:?}"
        ));
        self.in_flight = Some((seq, hwnd, mode));
        true
    }

    /// 一次性取走队列里全部已到达的回包，维护在途状态与熔断表。
    /// 不因光标已移走而丢弃有效回包：每个窗口的数据都交给覆盖层合入缓存。
    pub(super) fn take_all(&mut self) -> Vec<Reply> {
        let Some(batch) = ({
            let Some(w) = self.worker.as_ref() else {
                return Vec::new();
            };
            w.replies.lock().ok().map(|mut q| std::mem::take(&mut *q))
        }) else {
            self.in_flight = None;
            return Vec::new();
        };
        self.process_replies(batch)
    }

    fn process_replies(&mut self, batch: Vec<Reply>) -> Vec<Reply> {
        let mut ok_replies = Vec::with_capacity(batch.len());
        for reply in batch {
            debug(&format!(
                "seq={} 回包 hwnd={:#x} 矩形 {} 完成={} 耗时 {}ms 错误 {:?}",
                reply.seq,
                reply.hwnd,
                reply.rects.len(),
                reply.is_complete,
                reply.elapsed_ms,
                reply.error
            ));
            if self.in_flight.is_some_and(|(seq, _, _)| seq == reply.seq)
                && (reply.is_complete || reply.error.is_some())
            {
                self.in_flight = None;
            }
            if reply.elapsed_ms >= SLOW_MS || reply.error.is_some() {
                self.block(reply.hwnd);
            }
            if reply.error.is_none() {
                ok_replies.push(reply);
            }
        }
        ok_replies
    }

    /// 指定窗口是否已有未完成请求在途（同窗口正在跑阶段 1/2 时不再重复打断）。
    pub(super) fn is_in_flight_for(&self, hwnd: isize) -> bool {
        self.in_flight.is_some_and(|(_, h, _)| h == hwnd)
    }

    /// 该窗口是否处于熔断冷却中。过期的记录顺手清掉，冷却后允许重试一次。
    pub(super) fn blocked(&mut self, hwnd: isize) -> bool {
        let now = Instant::now();
        self.blocked.retain(|(_, until)| *until > now);
        self.blocked.iter().any(|(h, _)| *h == hwnd)
    }

    fn block(&mut self, hwnd: isize) {
        let until = Instant::now() + BLOCK_FOR;
        match self.blocked.iter_mut().find(|(h, _)| *h == hwnd) {
            Some(e) => e.1 = until,
            None => self.blocked.push((hwnd, until)),
        }
    }
}

impl super::Overlay {
    /// 尽早起 worker 并立刻为当前光标下窗口发起首帧快照：
    /// 与覆盖层淡入重叠，按下热键后无需晃动鼠标即可在 ~20ms 内自动吸附到悬停控件。
    pub(super) fn spawn_uia_worker(&mut self) {
        self.uia.spawn(self.hwnd);
        if self.control_snap
            && !self.locked_selection
            && self.snap.hwnd() != 0
            && let Some(win) = self.snap.window()
        {
            let mut p = POINT::default();
            if unsafe { GetCursorPos(&mut p) }.is_ok() {
                self.request_controls(self.snap.hwnd(), p.x, p.y, win, RequestMode::Snapshot);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_req(seq: u64, hwnd: isize) -> Request {
        Request {
            seq,
            hwnd,
            x: 100,
            y: 100,
            frame: (0, 0, 800, 600),
            mode: RequestMode::Snapshot,
        }
    }

    /// 熔断：卡过的窗口在冷却期内被拒，冷却过后允许重试。
    #[test]
    fn blocked_window_expires() {
        let mut u = Uia::default();
        assert!(!u.blocked(42));
        u.block(42);
        assert!(u.blocked(42), "刚熔断的窗口应被拒绝");
        assert!(!u.blocked(43), "熔断不应连坐同进程的其他窗口");
        u.blocked[0].1 = Instant::now();
        assert!(!u.blocked(42), "冷却结束后应允许重试");
    }

    /// 信箱覆盖：连续投递只保留最新一条，永不因通道满丢弃最新窗口请求。
    #[test]
    fn mailbox_overwrites_older_pending_request() {
        let mb = Mailbox::new();
        assert!(!mb.has_pending());
        assert!(mb.post(sample_req(1, 10)));
        assert!(mb.post(sample_req(2, 20)));
        assert!(mb.has_pending());
        let got = mb.take_blocking().expect("应取到最新请求");
        assert_eq!(got.seq, 2);
        assert_eq!(got.hwnd, 20);
        assert!(!mb.has_pending());
    }

    /// 关闭信箱：立刻唤醒阻塞等待、标记 has_pending 供阶段 2 抢占退出，并拒绝后续投递。
    #[test]
    fn mailbox_close_unblocks_and_signals_pending() {
        let mb = Mailbox::new();
        assert!(mb.post(sample_req(1, 10)));
        mb.close();
        assert!(mb.has_pending(), "关闭后应让阶段 2 立刻中止");
        assert!(mb.take_blocking().is_none(), "关闭后应返回 None 退出循环");
        assert!(!mb.post(sample_req(2, 20)), "关闭后不应再接受新请求");
    }

    /// 在途状态与回包处理：阶段 1 保留在途标记防止打断阶段 2；阶段 2 完成清标记；错误进熔断。
    #[test]
    fn in_flight_tracks_two_phase_and_errors() {
        let mut u = Uia {
            in_flight: Some((1, 100, RequestMode::Snapshot)),
            ..Default::default()
        };
        assert!(u.is_in_flight_for(100));
        assert!(!u.is_in_flight_for(200));

        let p1 = Reply {
            seq: 1,
            hwnd: 100,
            frame: (0, 0, 800, 600),
            rects: vec![(10, 10, 40, 20)],
            is_complete: false,
            drilled_point: Some((20, 15)),
            elapsed_ms: 12,
            error: None,
        };
        assert_eq!(u.process_replies(vec![p1]).len(), 1);
        assert!(u.is_in_flight_for(100), "阶段 1 后阶段 2 仍在运行");

        let p2 = Reply {
            seq: 1,
            hwnd: 100,
            frame: (0, 0, 800, 600),
            rects: vec![(100, 10, 40, 20)],
            is_complete: true,
            drilled_point: None,
            elapsed_ms: 48,
            error: None,
        };
        assert_eq!(u.process_replies(vec![p2]).len(), 1);
        assert!(!u.is_in_flight_for(100), "阶段 2 完成后应清在途标记");

        u.in_flight = Some((2, 200, RequestMode::Snapshot));
        let err = Reply {
            seq: 2,
            hwnd: 200,
            frame: (0, 0, 800, 600),
            rects: Vec::new(),
            is_complete: true,
            drilled_point: None,
            elapsed_ms: 3,
            error: Some("denied".into()),
        };
        assert!(u.process_replies(vec![err]).is_empty());
        assert!(!u.is_in_flight_for(200));
        assert!(u.blocked(200), "访问失败的窗口应进入冷却避免空转");
    }
}
