// SPDX-License-Identifier: GPL-3.0-only
//! 录屏时钟、可等待定时器和控制事件。

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

use windows::Win32::Foundation::{ERROR_INVALID_PARAMETER, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateEventW, CreateWaitableTimerExW, INFINITE, SetEvent, SetWaitableTimer,
    TIMER_ALL_ACCESS, WaitForMultipleObjects,
};

pub(super) const HNS_PER_SECOND: i64 = 10_000_000;
pub(super) const HNS_PER_MS: i64 = 10_000;

pub(super) fn control_event() -> Result<OwnedHandle, String> {
    let handle = unsafe { CreateEventW(None, false, false, None) }.map_err(|e| format!("创建录屏控制事件失败：{e}"))?;
    Ok(unsafe { OwnedHandle::from_raw_handle(handle.0) })
}

pub(super) fn signal(event: &OwnedHandle) -> Result<(), String> {
    unsafe { SetEvent(raw(event)) }.map_err(|e| format!("发送录屏控制事件失败：{e}"))
}

fn raw(handle: &OwnedHandle) -> HANDLE {
    HANDLE(handle.as_raw_handle())
}

pub(super) struct FrameTimer(OwnedHandle);

impl FrameTimer {
    pub(super) fn new() -> Result<Self, String> {
        let create = |flags| unsafe { CreateWaitableTimerExW(None, None, flags, TIMER_ALL_ACCESS.0) };
        let handle = match create(CREATE_WAITABLE_TIMER_HIGH_RESOLUTION) {
            // 部分 Windows 10 版本只支持普通可等待定时器。
            Err(e) if e.code() == ERROR_INVALID_PARAMETER.to_hresult() => create(0),
            result => result,
        }
        .map_err(|e| format!("创建录屏节拍定时器失败：{e}"))?;
        Ok(Self(unsafe { OwnedHandle::from_raw_handle(handle.0) }))
    }

    pub(super) fn wait(&self, control: &OwnedHandle, delay_hns: Option<i64>) -> Result<(), String> {
        let timer = raw(&self.0);
        let handles = [raw(control), timer];
        let active = if let Some(delay) = delay_hns {
            // 负数是 100 ns 单位的相对时间。一次性定时器，不累积定时器消息。
            let due = -delay.max(1);
            unsafe { SetWaitableTimer(timer, &due, 0, None, None, false) }
                .map_err(|e| format!("设置录屏节拍定时器失败：{e}"))?;
            &handles[..]
        } else {
            // 暂停时只等待控制消息，不等待定时器。
            &handles[..1]
        };
        let result = unsafe { WaitForMultipleObjects(active, false, INFINITE) };
        if !(WAIT_OBJECT_0.0..WAIT_OBJECT_0.0 + active.len() as u32).contains(&result.0) {
            return Err(format!("等待录屏事件失败：{}", windows::core::Error::from_thread()));
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Timeline {
    active: i64,
    start: Option<i64>,
}

impl Timeline {
    pub(super) fn elapsed(&self, now: i64) -> i64 {
        self.active + self.segment_elapsed(now)
    }

    pub(super) fn segment_elapsed(&self, now: i64) -> i64 {
        self.start.map_or(0, |start| (now - start).max(0))
    }

    pub(super) fn running(&self) -> bool {
        self.start.is_some()
    }

    pub(super) fn resume(&mut self, now: i64) {
        self.start = Some(now);
    }

    pub(super) fn pause(&mut self, now: i64) -> i64 {
        let segment = self.segment_elapsed(now);
        self.active += segment;
        self.start = None;
        segment
    }
}

pub(super) struct Cadence {
    fps: i64,
    next: i64,
}

impl Cadence {
    pub(super) fn new(fps: u32) -> Self {
        Self {
            fps: i64::from(fps),
            next: 0,
        }
    }

    pub(super) fn interval_hns(&self) -> i64 {
        (HNS_PER_SECOND + self.fps - 1) / self.fps
    }

    pub(super) fn next_timestamp(&self) -> i64 {
        (self.next * HNS_PER_SECOND + self.fps - 1) / self.fps
    }

    pub(super) fn consume(&mut self, active_hns: i64) -> u64 {
        let slot = active_hns * self.fps / HNS_PER_SECOND;
        let dropped = (slot - self.next).max(0) as u64;
        self.next = slot.max(self.next) + 1;
        dropped
    }

    pub(super) fn skip_before(&mut self, active_hns: i64) -> u64 {
        let next = (active_hns * self.fps + HNS_PER_SECOND - 1) / HNS_PER_SECOND;
        let dropped = (next - self.next).max(0) as u64;
        self.next = self.next.max(next);
        dropped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_timeline_omits_pauses() {
        let mut time = Timeline::default();
        time.resume(1000);
        assert_eq!(time.pause(1400), 400);
        assert_eq!(time.elapsed(6000), 400);
        time.resume(7000);
        assert_eq!(time.elapsed(7100), 500);
        assert_eq!(time.pause(7200), 200);
        assert_eq!(time.elapsed(7300), 600);
    }

    #[test]
    fn fractional_cadence_does_not_drift_or_burst() {
        let mut clock = Cadence::new(30);
        assert_eq!(clock.consume(0), 0);
        assert_eq!(clock.next_timestamp(), 333_334);
        assert_eq!(clock.consume(333_334), 0);
        assert_eq!(clock.next_timestamp(), 666_667);
        assert_eq!(clock.consume(2 * HNS_PER_SECOND), 58);
        assert_eq!(clock.next_timestamp(), 20_333_334);
        assert_eq!(clock.skip_before(21_000_000), 2);
        assert_eq!(clock.next_timestamp(), 21_000_000);
    }
}
