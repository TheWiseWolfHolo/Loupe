// SPDX-License-Identifier: GPL-3.0-only
//! Agent 框选的 120 秒到期和用户取消。

use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, PostMessageW, SetTimer, WM_CLOSE};

use crate::agent::{AgentError, ErrorCode};

use super::Overlay;

pub(super) const TIMER_ID: usize = 24;

impl Overlay {
    pub(super) fn arm_agent_pick_timer(&mut self) {
        if self.agent_pick.is_none() {
            return;
        }
        if unsafe { SetTimer(Some(self.hwnd), TIMER_ID, 120_000, None) } == 0 {
            self.cancel_agent_pick(ErrorCode::Internal, "无法启动框选计时器");
        } else {
            self.show_notice_toast("框选供本机 Agent 查看，Enter 确认，Esc 取消");
        }
    }

    pub(super) fn cancel_agent_pick(&mut self, code: ErrorCode, message: &str) {
        if let Some(pick) = &self.agent_pick {
            self.cancelled = true;
            let _ = pick.send(Err(AgentError::new(code, message)));
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_ID);
                let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
    }
}
