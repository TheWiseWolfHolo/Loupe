// SPDX-License-Identifier: GPL-3.0-only
//! 主线程管理步骤记录器的状态条、结果和导出动作。

mod organize;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};

use tiny_skia::Pixmap;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, PostMessageW};

use crate::agent::{AgentError, AgentResult, ErrorCode};
use crate::steps::SessionLog;
use crate::steps::bar::{Bar, BarAction, BarState};
use crate::steps::export;
use crate::steps::worker::{CaptureWorker, Update};

use super::{App, WM_STEPS_EXPORT, message_box};

pub(super) struct StepSession {
    bar: Bar,
    worker: Option<CaptureWorker>,
    reply: Option<Sender<AgentResult>>,
    log: Option<SessionLog>,
    original: Option<SessionLog>,
    count: usize,
    finishing: bool,
    export: Option<Receiver<Result<Exported, String>>>,
}

enum Exported {
    Markdown,
    Clipboard(String, crate::output::clipboard::CopyTicket),
    Pdf(PathBuf),
    LongImage(Pixmap),
}

#[derive(Clone, Copy)]
enum ExportTask {
    Markdown,
    Copy,
    Pdf,
    LongImage,
}

impl App {
    pub(super) fn recover_steps(&mut self) {
        if self.steps.is_some() {
            message_box(Some(self.hwnd), "请先关闭当前步骤记录面板", MB_OK);
            return;
        }
        let palette = crate::theme::palette(crate::theme::resolve(self.config.theme));
        let result = (|| -> Result<(), String> {
            let Some(log) = organize::choose_session(self.hwnd, palette)? else {
                return Ok(());
            };
            let ui = crate::overlay::ui::Ui::resolve(self.config.ui_scale);
            let mut bar = Bar::open(self.hwnd, self.hinstance, ui, palette)?;
            let count = log.steps.len();
            bar.update(BarState::Review { count })?;
            self.steps = Some(StepSession {
                bar,
                count,
                worker: None,
                log: Some(log),
                original: None,
                reply: None,
                finishing: false,
                export: None,
            });
            Ok(())
        })();
        if let Err(e) = result {
            message_box(Some(self.hwnd), &e, MB_OK | MB_ICONERROR);
        }
    }

    pub(super) fn start_steps(&mut self) {
        if let Err(error) = self.open_steps(None) {
            message_box(Some(self.hwnd), &error.message, MB_OK | MB_ICONERROR);
        }
    }

    pub(super) fn start_agent_steps(&mut self, reply: Sender<AgentResult>) {
        if let Err(error) = self.open_steps(Some(reply.clone())) {
            let _ = reply.send(Err(error));
        }
    }

    fn open_steps(&mut self, reply: Option<Sender<AgentResult>>) -> Result<(), AgentError> {
        if self
            .steps
            .as_ref()
            .is_some_and(|session| session.worker.is_some() || session.export.is_some())
        {
            return Err(AgentError::new(ErrorCode::Busy, "步骤记录器正在处理会话"));
        }
        self.steps = None;
        let palette = crate::theme::palette(crate::theme::resolve(self.config.theme));
        let ui = crate::overlay::ui::Ui::resolve(self.config.ui_scale);
        let bar = Bar::open(self.hwnd, self.hinstance, ui, palette)
            .map_err(|error| AgentError::new(ErrorCode::Internal, error))?;
        let worker =
            CaptureWorker::start(self.hwnd).map_err(|error| AgentError::new(ErrorCode::CaptureFailed, error))?;
        self.steps = Some(StepSession {
            bar,
            worker: Some(worker),
            reply,
            log: None,
            original: None,
            count: 0,
            finishing: false,
            export: None,
        });
        Ok(())
    }

    pub(super) fn drain_steps(&mut self) {
        while let Some(update) = self
            .steps
            .as_ref()
            .and_then(|session| session.worker.as_ref())
            .and_then(CaptureWorker::try_update)
        {
            match update {
                Update::Progress { count, dropped } => {
                    let session = self.steps.as_mut().unwrap();
                    session.count = count;
                    let state = if session.finishing {
                        BarState::Finishing { count }
                    } else {
                        BarState::Recording { count, dropped }
                    };
                    session.set_bar(state, self.hwnd);
                }
                Update::Finished(result) => self.complete_steps(result),
                Update::Cancelled => {
                    if let Some(mut session) = self.steps.take()
                        && let Some(reply) = session.reply.take()
                    {
                        let _ = reply.send(Err(AgentError::new(ErrorCode::Cancelled, "用户取消了步骤记录")));
                    }
                }
            }
        }
    }

    fn complete_steps(&mut self, result: Result<SessionLog, String>) {
        let Some(session) = self.steps.as_mut() else { return };
        session.worker = None;
        match result {
            Ok(log) => {
                if let Some(reply) = session.reply.take() {
                    let response = serde_json::to_value(&log)
                        .map_err(|error| AgentError::new(ErrorCode::Internal, error.to_string()));
                    let _ = reply.send(response);
                }
                session.count = log.steps.len();
                session.log = Some(log);
                if session.count == 0 {
                    session.set_bar(BarState::Review { count: 0 }, self.hwnd);
                } else {
                    session.export_in_background(self.hwnd, ExportTask::Markdown);
                }
            }
            Err(error) => {
                if let Some(reply) = session.reply.take() {
                    let _ = reply.send(Err(AgentError::new(ErrorCode::Io, error.clone())));
                }
                self.steps = None;
                message_box(Some(self.hwnd), &error, MB_OK | MB_ICONERROR);
            }
        }
    }

    pub(super) fn handle_steps_action(&mut self, wparam: WPARAM, lparam: LPARAM) {
        let Some(action) = BarAction::from_wparam(wparam) else {
            return;
        };
        let Some(session) = self.steps.as_mut() else { return };
        if !session.bar.is_window(HWND(lparam.0 as *mut _)) {
            return;
        }
        match action {
            BarAction::Add => {
                if let Some(worker) = &session.worker
                    && let Err(error) = worker.manual_step()
                {
                    message_box(Some(self.hwnd), &error, MB_OK | MB_ICONERROR);
                }
            }
            BarAction::Stop | BarAction::Cancel => {
                if let Some(worker) = &mut session.worker {
                    if action == BarAction::Stop {
                        worker.stop();
                    } else {
                        worker.cancel();
                    }
                    session.finishing = true;
                    session.set_bar(BarState::Finishing { count: session.count }, self.hwnd);
                }
            }
            BarAction::Organize => {
                if session.export.is_none() && session.worker.is_none() {
                    let palette = crate::theme::palette(crate::theme::resolve(self.config.theme));
                    if let Err(e) = session.organize(self.hwnd, palette) {
                        message_box(Some(self.hwnd), &e, MB_OK | MB_ICONERROR);
                    }
                }
            }
            BarAction::OpenFolder => {
                if let Some(log) = &session.log {
                    crate::output::quick::open_folder(&log.directory);
                }
            }
            BarAction::CopyMarkdown => session.export_in_background(self.hwnd, ExportTask::Copy),
            BarAction::ExportPdf => session.export_in_background(self.hwnd, ExportTask::Pdf),
            BarAction::PinLong => session.export_in_background(self.hwnd, ExportTask::LongImage),
            BarAction::Close if session.worker.is_none() => self.steps = None,
            BarAction::Close => {}
        }
    }

    pub(super) fn finish_steps_on_exit(&mut self) {
        let Some(session) = self.steps.as_mut() else { return };
        if let Some(worker) = session.worker.as_mut() {
            worker.finish_before_exit();
        }
        self.drain_steps();
        if let Some(session) = self.steps.as_mut()
            && let Some(export) = session.export.take()
        {
            match export.recv() {
                Ok(Ok(_)) => {}
                Ok(Err(e)) => message_box(Some(self.hwnd), &e, MB_OK | MB_ICONERROR),
                Err(_) => message_box(Some(self.hwnd), "步骤导出线程意外结束", MB_OK | MB_ICONERROR),
            }
        }
    }

    pub(super) fn finish_steps_export(&mut self) {
        let Some(session) = self.steps.as_mut() else { return };
        let Some(result) = session.export.as_ref().and_then(|rx| rx.try_recv().ok()) else {
            return;
        };
        session.export = None;
        session.set_bar(BarState::Review { count: session.count }, self.hwnd);
        let result = result.and_then(|exported| match exported {
            Exported::Markdown => Ok(()),
            Exported::Clipboard(text, ticket) => ticket.text(&text),
            Exported::Pdf(path) => {
                crate::output::quick::reveal_in_explorer(&path);
                Ok(())
            }
            Exported::LongImage(pixmap) => crate::pin::create(
                pixmap,
                self.hinstance,
                crate::settings::PinPosition::Center,
                None,
                self.config.pin_border,
            )
            .map(|_| ()),
        });
        if let Err(error) = result {
            message_box(Some(self.hwnd), &error, MB_OK | MB_ICONERROR);
        }
    }
}

impl StepSession {
    fn set_bar(&mut self, state: BarState, owner: HWND) {
        if let Err(error) = self.bar.update(state) {
            message_box(Some(owner), &error, MB_OK | MB_ICONERROR);
        }
    }

    fn export_in_background(&mut self, owner: HWND, task: ExportTask) {
        let Some(log) = &self.log else { return };
        if self.export.is_some() {
            return;
        }
        if log.steps.is_empty() {
            message_box(Some(owner), "当前会话没有记录到步骤。", MB_OK | MB_ICONERROR);
            return;
        }
        let log = log.clone();
        self.set_bar(BarState::Finishing { count: self.count }, owner);
        let owner = owner.0 as usize;
        let (tx, rx) = channel();
        self.export = Some(rx);
        let ticket = matches!(task, ExportTask::Copy).then(|| crate::output::clipboard::CopyTicket::begin(false));
        std::thread::spawn(move || {
            let result = match task {
                ExportTask::Markdown => export::markdown(&log).map(|_| Exported::Markdown),
                ExportTask::Copy => {
                    let path = log.directory.join("步骤.md");
                    let path = if path.is_file() {
                        Ok(path)
                    } else {
                        export::markdown(&log)
                    };
                    path.and_then(|p| std::fs::read_to_string(p).map_err(|e| e.to_string()))
                        .map(|text| Exported::Clipboard(text, ticket.expect("copy task")))
                }
                ExportTask::Pdf => export::pdf(&log).map(Exported::Pdf),
                ExportTask::LongImage => export::long_image(&log).map(Exported::LongImage),
            };
            if tx.send(result).is_ok() {
                unsafe {
                    let _ = PostMessageW(Some(HWND(owner as *mut _)), WM_STEPS_EXPORT, WPARAM(0), LPARAM(0));
                }
            }
        });
    }
}
