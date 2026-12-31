// SPDX-License-Identifier: GPL-3.0-only
//! 调度本机 Agent 请求。贴图窗口留在主线程，抓屏和 OCR 在工作线程执行。

use std::sync::atomic::Ordering;
use std::sync::mpsc::{Sender, channel};

use serde_json::json;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::UnregisterHotKey;
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::agent::{AgentError, AgentResult, ErrorCode, Request, pipe::Envelope, recognize};
use crate::settings::{DoubleClickAction, PinPosition, ToolbarSlot};

use super::{App, ID_HOTKEY_PIN, OVERLAY_RUNNING, WM_AGENT_OCR_DONE, WM_OVERLAY_DONE};

impl App {
    pub(super) fn handle_agent_request(&mut self, envelope: Envelope) {
        let Envelope { request, reply } = envelope;
        match request {
            Request::Capture(request) => self.run_agent_ocr(reply, move || recognize::screen(request)),
            Request::Ocr { path, format } => self.run_agent_ocr(reply, move || recognize::image_file(&path, format)),
            Request::Select { ocr } => self.agent_select(reply, ocr),
            Request::RecordSteps => self.start_agent_steps(reply),
            Request::History { query, limit } => {
                std::thread::spawn(move || {
                    let _ = reply.send(crate::agent::history::search(&query, limit));
                });
            }
            Request::Point { rect, label, seconds } => {
                let _ = reply.send(self.agent_point(rect, label.as_deref(), seconds));
            }
            Request::Pin { path, at } => {
                let place = if at.is_some() {
                    PinPosition::Original
                } else {
                    PinPosition::Center
                };
                let result = crate::pin::create_from_file_at(&path, self.hinstance, place, at, self.config.pin_border)
                    .map(|hwnd| json!({"hwnd": format!("{:#x}", hwnd.0 as usize)}))
                    .map_err(|error| AgentError::new(ErrorCode::Io, error));
                let _ = reply.send(result);
            }
            _ => {
                let _ = reply.send(Err(AgentError::new(
                    ErrorCode::InvalidArgument,
                    "此操作应在发起进程执行",
                )));
            }
        }
    }

    fn agent_point(&self, rect: crate::agent::Rect, label: Option<&str>, seconds: u32) -> AgentResult {
        let side = |value: u32| i32::try_from(value).unwrap_or(i32::MAX);
        let target = crate::overlay::geometry::SelRect {
            x: rect.x,
            y: rect.y,
            w: side(rect.w),
            h: side(rect.h),
        };
        let palette = crate::theme::palette(crate::theme::resolve(self.config.theme));
        let ui = crate::overlay::ui::Ui::resolve_for_point(self.config.ui_scale, (rect.x, rect.y));
        let shown = super::pointer::show(self.hinstance, target, label, seconds, palette, ui)
            .map_err(|error| AgentError::new(ErrorCode::InvalidArgument, error))?;
        Ok(json!({"rect": [shown.x, shown.y, shown.w, shown.h], "seconds": seconds}))
    }

    fn run_agent_ocr(&self, reply: Sender<AgentResult>, work: impl FnOnce() -> AgentResult + Send + 'static) {
        let main = self.hwnd.0 as usize;
        std::thread::spawn(move || {
            let result = work();
            notify(main, WM_AGENT_OCR_DONE);
            let _ = reply.send(result);
        });
    }

    fn agent_select(&self, reply: Sender<AgentResult>, ocr: bool) {
        if OVERLAY_RUNNING.swap(true, Ordering::AcqRel) {
            let _ = reply.send(Err(AgentError::new(ErrorCode::Busy, "已有截图覆盖层打开")));
            return;
        }
        super::countdown::cancel_active();
        let (pick, selected) = channel();
        let mut opts = super::actions::build_overlay_opts(&self.config, Some(DoubleClickAction::Copy), None, false);
        opts.agent_pick = Some(pick);
        opts.shot_history = crate::output::history::SessionHistory::new(0);
        opts.confirm_cancel = false;
        for slot in [
            ToolbarSlot::Pin,
            ToolbarSlot::Longshot,
            ToolbarSlot::Record,
            ToolbarSlot::Save,
            ToolbarSlot::QuickSave,
            ToolbarSlot::Ocr,
            ToolbarSlot::Copy,
        ] {
            opts.visibility.set_visible(slot, slot == ToolbarSlot::Copy);
        }

        let hinstance = self.hinstance.0 as usize;
        let main = self.hwnd.0 as usize;
        let _ = unsafe { UnregisterHotKey(Some(self.hwnd), ID_HOTKEY_PIN) };
        std::thread::spawn(move || {
            let selection = match crate::capture::capture_virtual_screen() {
                Ok(screen) => {
                    crate::overlay::run(screen, opts, HINSTANCE(hinstance as *mut _), HWND(main as *mut _));
                    selected
                        .recv()
                        .unwrap_or_else(|_| Err(AgentError::new(ErrorCode::Cancelled, "用户取消了框选")))
                }
                Err(error) => Err(AgentError::new(ErrorCode::CaptureFailed, error)),
            };
            OVERLAY_RUNNING.store(false, Ordering::Release);
            notify(main, WM_OVERLAY_DONE);
            let result = selection.and_then(|image| recognize::finish(image, None, None, ocr, false));
            if ocr {
                notify(main, WM_AGENT_OCR_DONE);
            }
            let _ = reply.send(result);
        });
    }
}

fn notify(main: usize, message: u32) {
    unsafe {
        let _ = PostMessageW(Some(HWND(main as *mut _)), message, WPARAM(0), LPARAM(0));
    }
}
