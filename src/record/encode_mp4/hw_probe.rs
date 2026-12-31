// SPDX-License-Identifier: GPL-3.0-only
//! MP4 硬件 H.264 编码器会话探测：在独立工作线程上以有界超时验证硬件 MFT 与 NV12 输入绑定，
//! 失败或超时即缓存并静默回退到系统软件 H.264 编码器，避免异常 GPU 驱动卡死录制。

use std::sync::{OnceLock, mpsc};
use std::thread;
use std::time::Duration;

/// 硬件编码器单次探测超时上限（1500ms）。
pub(super) const HW_PROBE_TIMEOUT: Duration = Duration::from_millis(1500);

/// 硬件编码器探测结论。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HwProbeResult {
    Available,
    Failed,
    TimedOut,
}

impl HwProbeResult {
    pub(super) const fn is_available(self) -> bool {
        matches!(self, Self::Available)
    }
}

static HW_PROBE_CACHE: OnceLock<HwProbeResult> = OnceLock::new();

/// 按会话缓存硬件 H.264 编码器可用性（首次调用在独立工作线程以 1500ms 超时探测）。
pub(super) fn hw_encoder_available() -> bool {
    HW_PROBE_CACHE
        .get_or_init(|| run_probe_with_timeout(HW_PROBE_TIMEOUT, super::probe_mf_hw_h264))
        .is_available()
}

/// 在独立工作线程上带超时执行探测闭包；超时或错误时立即返回并记录精简日志。
pub(super) fn run_probe_with_timeout<F>(timeout: Duration, probe: F) -> HwProbeResult
where
    F: FnOnce() -> Result<(), String> + Send + 'static,
{
    let (tx, rx) = mpsc::channel();
    let spawn = thread::Builder::new().name("loupe-mf-hw-probe".into()).spawn(move || {
        let result = probe();
        let _ = tx.send(result);
    });
    if let Err(err) = spawn {
        eprintln!("[loupe] MP4 硬件编码探测线程启动失败，回退软件编码：{err}");
        return HwProbeResult::Failed;
    }
    match rx.recv_timeout(timeout) {
        Ok(Ok(())) => HwProbeResult::Available,
        Ok(Err(err)) => {
            eprintln!("[loupe] MP4 硬件编码探测失败，回退软件编码：{err}");
            HwProbeResult::Failed
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            eprintln!(
                "[loupe] MP4 硬件编码探测超时（{}ms），回退软件编码",
                timeout.as_millis()
            );
            HwProbeResult::TimedOut
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            eprintln!("[loupe] MP4 硬件编码探测线程提前退出，回退软件编码");
            HwProbeResult::Failed
        }
    }
}

/// 优先按 `use_hw` 初始化硬件写入器；若运行时初始化失败则记录日志并自动回退软件写入器。
pub(super) fn open_with_hw_fallback<T, F>(use_hw: bool, mut open: F) -> Result<(T, bool), String>
where
    F: FnMut(bool) -> Result<T, String>,
{
    if use_hw {
        match open(true) {
            Ok(value) => return Ok((value, true)),
            Err(err) => {
                eprintln!("[loupe] MP4 硬件编码器初始化失败，回退软件编码：{err}");
            }
        }
    }
    open(false).map(|value| (value, false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn probe_reports_available_when_hw_succeeds() {
        let res = run_probe_with_timeout(Duration::from_millis(200), || Ok(()));
        assert_eq!(res, HwProbeResult::Available);
        assert!(res.is_available());
    }

    #[test]
    fn probe_falls_back_on_hw_error() {
        let res = run_probe_with_timeout(Duration::from_millis(200), || Err("driver rejected NV12".into()));
        assert_eq!(res, HwProbeResult::Failed);
        assert!(!res.is_available());
    }

    #[test]
    fn probe_falls_back_on_timeout_without_hanging() {
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let started = Instant::now();
        let res = run_probe_with_timeout(Duration::from_millis(40), move || {
            let _ = release_rx.recv_timeout(Duration::from_secs(2));
            Ok(())
        });
        let elapsed = started.elapsed();
        let _ = release_tx.send(());
        assert_eq!(res, HwProbeResult::TimedOut);
        assert!(!res.is_available());
        assert!(elapsed < Duration::from_millis(500), "超时回退耗时过长：{elapsed:?}");
    }

    #[test]
    fn runtime_hw_init_error_silently_falls_back_to_software() {
        let mut attempts = Vec::new();
        let (encoder, used_hw) = open_with_hw_fallback(true, |enable_hw| {
            attempts.push(enable_hw);
            if enable_hw {
                Err("unsupported dimensions for HW MFT".into())
            } else {
                Ok("sw-h264")
            }
        })
        .expect("运行时硬件初始化失败应自动回退软件编码");
        assert_eq!(attempts, vec![true, false]);
        assert_eq!(encoder, "sw-h264");
        assert!(!used_hw);

        let (encoder_direct, used_hw_direct) =
            open_with_hw_fallback(false, |enable_hw| Ok(if enable_hw { "hw" } else { "sw" })).unwrap();
        assert_eq!(encoder_direct, "sw");
        assert!(!used_hw_direct);
    }
}
