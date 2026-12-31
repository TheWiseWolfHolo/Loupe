// SPDX-License-Identifier: GPL-3.0-only
//! 按帧稳定性、拼接位移和滚动增益闭环控制平滑连续自动滚动。

use std::time::{Duration, Instant};

use super::engine::Step;

/// 平滑巡航脉冲下限（Win32 滚轮单位，1 格 = 120）。
const MIN_CRUISE_DELTA: u16 = 20;
/// 平滑巡航脉冲上限（单次绝不发 240 双格硬踢，保证连续丝滑推进）。
const MAX_CRUISE_DELTA: u16 = 90;
/// 连续滑行时单拍允许向上加速的最大脉冲增量，防止首拍缓入误估导致突跳。
const MAX_PULSE_RAMP_UP: u16 = 20;
/// 两次自动滚轮脉冲的最小时间间隔。
const MIN_PULSE_INTERVAL: Duration = Duration::from_millis(40);
/// 连续无位移达到该时长后自动暂停。
const NO_MOVEMENT: Duration = Duration::from_millis(1_200);
/// 首次子格滚轮无响应时，升级为整格（120）探测的等待阈值（兼容只认整格滚轮的应用）。
const WHOLE_DETENT_ESCALATE: Duration = Duration::from_millis(400);
/// Win32 标准单格滚轮增量（WHEEL_DELTA）。
const FULL_DETENT: u16 = 120;
/// 连续定位失败次数上限。
const MAX_FAILURES: u8 = 3;
/// 目标单脉冲位移占视口长度的比例（约 14%，平稳且远在拼接器 80% 搜索带宽内）。
const TARGET_STEP_RATIO: f32 = 0.14;
/// 允许直接续发滑行脉冲的单拍位移占比上限（< 35%）。
const GLIDE_MAX_PCT: u64 = 35;
/// 单拍位移达到该占比（>= 38%）时主动刹车等待一拍，防过滚出搜索带宽。
const BRAKE_MIN_PCT: u64 = 38;
const PCT_DEN: u64 = 100;

/// 将物理视口长度按 DPI 缩放系数折算为逻辑像素（保证 4K 200% 短框正确分级）。
fn logical_extent(extent: u32, dpi_scale: f32) -> u32 {
    let scale = if dpi_scale.is_finite() && dpi_scale > 0.0 {
        dpi_scale
    } else {
        1.0
    };
    ((extent as f32) / scale).round().max(1.0) as u32
}

/// 首个滚轮步长：按逻辑视口长度温和起步，防止系统高滚动行数配置首拍过滚。
fn initial_detent(extent: u32, dpi_scale: f32) -> u16 {
    let logical = logical_extent(extent, dpi_scale);
    if logical < 280 {
        30
    } else if logical < 420 {
        45
    } else if logical < 650 {
        60
    } else {
        90
    }
}

fn is_glide_step(offset: u32, height: u32) -> bool {
    height > 0 && u64::from(offset) * PCT_DEN < GLIDE_MAX_PCT * u64::from(height)
}

fn is_large_step(offset: u32, height: u32) -> bool {
    height > 0 && u64::from(offset) * PCT_DEN >= BRAKE_MIN_PCT * u64::from(height)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Wait,
    /// 正数表示向下滚动的量，单位与 Win32 滚轮一致。
    Wheel(u16),
    /// 过滚丢失重叠时的反向小步回滚恢复量（正数，方向与正常滚动相反）。
    ReverseWheel(u16),
    Paused(PauseReason),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PauseReason {
    Manual,
    CursorLeft,
    NoMovement,
    LocateFailed,
    InputRejected,
    HeightLimit,
    CaptureFailed,
}

impl PauseReason {
    pub(super) fn message(self) -> &'static str {
        match self {
            Self::Manual => "自动滚动已暂停",
            Self::CursorLeft => "鼠标移出，已暂停",
            Self::NoMovement => "未检测到位移，已暂停",
            Self::LocateFailed => "定位失败，请回滚至上一帧",
            Self::InputRejected => "滚轮输入受限，已暂停",
            Self::HeightLimit => "已达高度上限",
            Self::CaptureFailed => "抓屏失败，已暂停",
        }
    }
}

#[derive(Default)]
enum State {
    #[default]
    Idle,
    Running(Run),
    #[cfg_attr(not(test), allow(dead_code))]
    Paused(PauseReason),
}

#[derive(Default)]
pub(super) struct AutoScroll {
    state: State,
}

impl AutoScroll {
    pub(super) fn start(&mut self) {
        self.state = State::Running(Run {
            speed_limit: MAX_CRUISE_DELTA,
            ..Run::default()
        });
    }

    pub(super) fn is_running(&self) -> bool {
        matches!(self.state, State::Running(_))
    }

    #[cfg(test)]
    pub(super) fn pause_reason(&self) -> Option<PauseReason> {
        match self.state {
            State::Paused(reason) => Some(reason),
            _ => None,
        }
    }

    pub(super) fn pause(&mut self, reason: PauseReason) {
        self.state = State::Paused(reason);
    }

    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn observe(
        &mut self,
        step: &Step,
        hash: u64,
        now: Instant,
        height: u32,
        dpi_scale: f32,
        cursor_inside: bool,
        shift_held: bool,
    ) -> Action {
        self.observe_with_fail(step, hash, now, height, dpi_scale, cursor_inside, shift_held, false)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn observe_with_fail(
        &mut self,
        step: &Step,
        hash: u64,
        now: Instant,
        height: u32,
        dpi_scale: f32,
        cursor_inside: bool,
        shift_held: bool,
        overshoot: bool,
    ) -> Action {
        let State::Running(run) = &mut self.state else {
            return Action::Wait;
        };
        let action = if !cursor_inside {
            Action::Paused(PauseReason::CursorLeft)
        } else if *step == Step::Limit {
            Action::Paused(PauseReason::HeightLimit)
        } else {
            run.observe(step, hash, now, height, dpi_scale, shift_held, overshoot)
        };
        if let Action::Paused(reason) = action {
            self.pause(reason);
        }
        action
    }
}

#[derive(Default)]
struct Run {
    last_hash: Option<u64>,
    still_streak: u8,
    attempt: Option<Attempt>,
    speed_limit: u16,
    px_per_wheel_unit: Option<f32>,
    failures: u8,
    shift_held: bool,
    /// 本轮会话是否已尝试过整格（120）探测，避免对已到页底的页面无限重复补格。
    escalated_detent: bool,
    /// 本轮过滚是否已发过反向恢复脉冲。
    reverse_recovery_sent: bool,
}

struct Attempt {
    delta: u16,
    baseline_hash: u64,
    changed: bool,
    distance: u32,
    had_failure: bool,
    sent_at: Instant,
    last_movement: Instant,
}

impl Run {
    #[allow(clippy::too_many_arguments)]
    fn observe(
        &mut self,
        step: &Step,
        hash: u64,
        now: Instant,
        height: u32,
        dpi_scale: f32,
        shift_held: bool,
        overshoot: bool,
    ) -> Action {
        let stable = self.last_hash.replace(hash) == Some(hash);
        if *step == Step::Still {
            self.still_streak = self.still_streak.saturating_add(1);
        } else {
            self.still_streak = 0;
        }
        let forward_offset = match *step {
            Step::Appended { offset, .. } if offset > 0 => offset as u32,
            _ => 0,
        };
        let movement = match *step {
            Step::Appended { offset, .. } => offset.unsigned_abs(),
            Step::Cropped { rows } => rows,
            Step::Still | Step::Failed | Step::Limit => 0,
        };

        if shift_held {
            // 按住 Shift 期间暂停发送滚轮并刷新无位移计时器，松开后可无缝续滚。
            if let Some(attempt) = self.attempt.as_mut() {
                if forward_offset > 0 {
                    attempt.distance = attempt.distance.saturating_add(forward_offset);
                }
                attempt.changed |= hash != attempt.baseline_hash;
                attempt.last_movement = now;
            }
            self.shift_held = true;
            return Action::Wait;
        }
        let resumed_from_shift = std::mem::take(&mut self.shift_held);

        let Some(attempt) = self.attempt.as_mut() else {
            // 首次观察的帧提供发出第一格前的基准；按逻辑视口长度温和起步防过滚。
            return self.wheel(initial_detent(height, dpi_scale), hash, now);
        };

        if forward_offset > 0 {
            attempt.distance = attempt.distance.saturating_add(forward_offset);
        }
        if movement > 0 {
            attempt.last_movement = now;
        }
        if *step == Step::Failed {
            attempt.had_failure = true;
        }
        attempt.changed |= hash != attempt.baseline_hash;

        if resumed_from_shift && *step == Step::Still {
            let attempt_delta = attempt.delta;
            let attempt_distance = attempt.distance;
            let had_failure = attempt.had_failure;
            if attempt_distance > 0 && !had_failure {
                self.failures = 0;
                self.update_gain(attempt_distance, attempt_delta);
            }
            let resume_delta = self.cruise_delta(height, attempt_delta);
            return self.wheel(resume_delta, hash, now);
        }

        if stable && attempt.changed && *step == Step::Failed {
            self.failures += 1;
            if self.failures >= MAX_FAILURES {
                return Action::Paused(PauseReason::LocateFailed);
            }
            // 明确判定为过滚（画面大变且有纹理却无重叠）：绝不能继续朝同方向前推扩大缺口，
            // 先降速并尝试发一次反向小步回滚拉回重叠区；若反向恢复后仍失锁则直接暂停交还用户。
            if overshoot {
                self.speed_limit = (attempt.delta / 2).max(MIN_CRUISE_DELTA);
                if self.reverse_recovery_sent {
                    return Action::Paused(PauseReason::LocateFailed);
                }
                self.reverse_recovery_sent = true;
                let back = (attempt.delta / 2).max(15);
                return self.reverse_wheel(back, hash, now);
            }
            // 同一帧的重复失败不算新一轮，滚轮必须先带来新画面。
            self.speed_limit = (attempt.delta / 2).max(1);
            return self.wheel(self.speed_limit, hash, now);
        }

        // 平滑连续滑行：正向位移安全（< 35%）且无定位失败时，不等页面动画完全停稳，
        // 达到最小脉冲间隔即续发校准后的平滑子格脉冲；单拍位移过大（>= 38%）则主动刹车等待。
        if forward_offset > 0 {
            self.reverse_recovery_sent = false;
            if is_large_step(forward_offset, height) {
                return Action::Wait;
            }
            if is_glide_step(forward_offset, height)
                && self.failures == 0
                && !attempt.had_failure
                && now.saturating_duration_since(attempt.sent_at) >= MIN_PULSE_INTERVAL
            {
                let attempt_delta = attempt.delta;
                let attempt_distance = attempt.distance;
                self.update_gain(attempt_distance, attempt_delta);
                let target = self.cruise_delta(height, attempt_delta);
                let next = if target > attempt_delta {
                    target.min(attempt_delta.saturating_add(MAX_PULSE_RAMP_UP))
                } else {
                    target
                };
                return self.wheel(next, hash, now);
            }
            return Action::Wait;
        }

        // 页面含闪烁光标或动态表情时原始帧哈希每拍都会变，连续两拍无位移同样视为滚动已停稳。
        let settled = stable || self.still_streak >= 2;
        if settled
            && attempt.distance > 0
            && *step != Step::Failed
            && now.saturating_duration_since(attempt.sent_at) >= MIN_PULSE_INTERVAL
        {
            let attempt_delta = attempt.delta;
            let attempt_distance = attempt.distance;
            let had_failure = attempt.had_failure;
            self.failures = 0;
            self.reverse_recovery_sent = false;
            if !had_failure {
                self.update_gain(attempt_distance, attempt_delta);
            }
            let next = self.cruise_delta(height, attempt_delta);
            return self.wheel(next, hash, now);
        }

        // 只认整格滚轮（WHEEL_DELTA = 120）的旧式应用会忽略 30/45/60/90 子格脉冲：
        // 若首拍无任何画面变化且尚未到达无位移超时，自动补发一次整格探测，避免 1.2 秒后直接白停。
        let idle = now.saturating_duration_since(attempt.last_movement);
        if idle >= NO_MOVEMENT {
            Action::Paused(PauseReason::NoMovement)
        } else if !self.escalated_detent
            && self.px_per_wheel_unit.is_none()
            && !attempt.changed
            && attempt.distance == 0
            && !attempt.had_failure
            && attempt.delta < FULL_DETENT
            && idle >= WHOLE_DETENT_ESCALATE
        {
            self.escalated_detent = true;
            let remain = FULL_DETENT.saturating_sub(attempt.delta).max(attempt.delta);
            self.wheel(remain.max(FULL_DETENT), hash, now)
        } else {
            Action::Wait
        }
    }

    fn update_gain(&mut self, distance_px: u32, delta: u16) {
        if distance_px == 0 || delta == 0 {
            return;
        }
        let sample = distance_px as f32 / f32::from(delta);
        if !sample.is_finite() || sample <= 0.0 {
            return;
        }
        self.px_per_wheel_unit = Some(match self.px_per_wheel_unit {
            None => sample,
            Some(prev) => {
                // 观测到滚动更快时提高权重以迅速降速防过滚，变慢时平滑过渡防抖动。
                let alpha = if sample > prev { 0.45 } else { 0.30 };
                prev + alpha * (sample - prev)
            }
        });
    }

    fn cruise_delta(&self, height: u32, fallback_delta: u16) -> u16 {
        let cap = MAX_CRUISE_DELTA.min(self.speed_limit).max(1);
        let floor = MIN_CRUISE_DELTA.min(cap);
        let raw = match self.px_per_wheel_unit {
            Some(gain) if gain.is_finite() && gain > 0.0 && height > 0 => {
                let target_px = (height as f32) * TARGET_STEP_RATIO;
                (target_px / gain).round().clamp(1.0, f32::from(MAX_CRUISE_DELTA)) as u16
            }
            _ => fallback_delta,
        };
        raw.clamp(floor, cap)
    }

    fn wheel(&mut self, delta: u16, hash: u64, now: Instant) -> Action {
        self.still_streak = 0;
        self.attempt = Some(Attempt {
            delta,
            baseline_hash: hash,
            changed: false,
            distance: 0,
            had_failure: false,
            sent_at: now,
            last_movement: now,
        });
        Action::Wheel(delta)
    }

    fn reverse_wheel(&mut self, delta: u16, hash: u64, now: Instant) -> Action {
        self.still_streak = 0;
        self.attempt = Some(Attempt {
            delta,
            baseline_hash: hash,
            changed: false,
            distance: 0,
            had_failure: true,
            sent_at: now,
            last_movement: now,
        });
        Action::ReverseWheel(delta)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use super::super::session::{Session, Source};
    use super::*;

    const DETENT: u16 = 120;

    struct FakePage {
        pixels: Rc<Vec<u8>>,
        offset: Rc<Cell<u32>>,
        width: u32,
        height: u32,
    }

    impl Source for FakePage {
        fn capture(&mut self) -> Result<Vec<u8>, String> {
            let stride = self.width as usize * 4;
            let begin = self.offset.get() as usize * stride;
            Ok(self.pixels[begin..begin + self.height as usize * stride].to_vec())
        }
    }

    #[test]
    fn rolls_to_bottom_then_pauses_with_a_complete_manual_result() {
        let (width, height, full_height) = (64, 80, 250);
        let mut pixels = Vec::new();
        for y in 0..full_height {
            for x in 0..width {
                pixels.extend_from_slice(&[(y & 0xff) as u8, (y >> 8) as u8, (x * 7 + y * 3) as u8, 255]);
            }
        }
        let pixels = Rc::new(pixels);
        let offset = Rc::new(Cell::new(0));
        let source = FakePage {
            pixels: Rc::clone(&pixels),
            offset: Rc::clone(&offset),
            width,
            height,
        };
        let mut session = Session::with_source(Box::new(source), width, height, 1024).unwrap();
        let mut auto = AutoScroll::default();
        let start = Instant::now();
        auto.start();
        let mut sent = Vec::new();
        for tick in 0..100 {
            let (_, sample) = session.tick_sample();
            let Some((step, hash)) = sample else { continue };
            match auto.observe(
                &step,
                hash,
                start + Duration::from_millis(tick * 45),
                height,
                1.0,
                true,
                false,
            ) {
                Action::Wheel(delta) => {
                    sent.push(delta);
                    offset.set((offset.get() + u32::from(delta) * 20 / u32::from(DETENT)).min(full_height - height));
                }
                Action::Paused(reason) => {
                    assert_eq!(reason, PauseReason::NoMovement);
                    break;
                }
                Action::ReverseWheel(delta) => {
                    offset.set(offset.get().saturating_sub(u32::from(delta) * 20 / u32::from(DETENT)));
                }
                Action::Wait => {}
            }
        }
        assert_eq!(sent[0], 30, "极短视口（80px < 280px）首拍应以 30 起步");
        assert!(
            sent.iter().all(|&d| (MIN_CRUISE_DELTA..=MAX_CRUISE_DELTA).contains(&d)),
            "平滑巡航脉冲应始终控制在 20..=90 内，绝不发 240 硬踢：{sent:?}"
        );
        assert!(sent.len() >= 10, "应通过连续平滑子格脉冲滚完页面：{sent:?}");
        assert_eq!(offset.get(), full_height - height);
        assert_eq!(auto.pause_reason(), Some(PauseReason::NoMovement));
        assert!(!session.finished && !session.cancelled);
        let result = session.result().expect("拼接保留用户可完成的结果");
        assert_eq!(result.height(), full_height);
        assert_eq!(result.data(), pixels.as_slice());
    }

    #[test]
    fn smooth_glide_emits_steady_sub_detent_pulses_without_waiting_for_dead_stop() {
        let mut auto = AutoScroll::default();
        let start = Instant::now();
        auto.start();

        // 视口 600px，首拍温和起步 60。
        assert_eq!(
            auto.observe(&Step::Still, 1, start, 600, 1.0, true, false),
            Action::Wheel(60)
        );

        // 间隔不足 40ms 时即使已有位移也不重复连发。
        let early = Step::Appended { offset: 40, rows: 40 };
        assert_eq!(
            auto.observe(&early, 2, start + Duration::from_millis(20), 600, 1.0, true, false),
            Action::Wait
        );

        // 随后每 45ms 持续处于滑动中（帧哈希每拍变化、从未 Step::Still），
        // 只要位移 < 35% 即应连续续发平滑子格脉冲（<= 90），绝不卡死等停稳。
        let mut pulses = Vec::new();
        for tick in 1..=8u64 {
            let step = Step::Appended { offset: 84, rows: 84 };
            let action = auto.observe(
                &step,
                10 + tick,
                start + Duration::from_millis(tick * 45),
                600,
                1.0,
                true,
                false,
            );
            match action {
                Action::Wheel(delta) => {
                    assert!(
                        (MIN_CRUISE_DELTA..=MAX_CRUISE_DELTA).contains(&delta),
                        "连续滑行脉冲越界：{delta}"
                    );
                    pulses.push(delta);
                }
                other => panic!("tick {tick} 应连续发出滑行脉冲，实际得到 {other:?}"),
            }
        }
        assert_eq!(pulses.len(), 8);
        // 高增益（每拍 84px）下后续脉冲应自适应收敛到稳态巡航区间而非冲向 90 满载。
        assert!(*pulses.last().unwrap() <= 60, "脉冲应按观测增益自适应回调：{pulses:?}");
    }

    #[test]
    fn large_single_tick_displacement_yields_wait_instead_of_overscrolling() {
        let mut auto = AutoScroll::default();
        let start = Instant::now();
        let tick = |n: u64| start + Duration::from_millis(n * 45);
        auto.start();

        // 视口 400px，首拍 45。
        assert_eq!(
            auto.observe(&Step::Still, 0, start, 400, 1.0, true, false),
            Action::Wheel(45)
        );

        // 单拍位移恰达 38%（152 / 400）或 45%（180 / 400）：必须主动 Wait 刹车，不能继续追加滚轮。
        let at_brake = Step::Appended { offset: 152, rows: 152 };
        assert_eq!(
            auto.observe(&at_brake, 10, tick(1), 400, 1.0, true, false),
            Action::Wait
        );
        let fast = Step::Appended { offset: 180, rows: 180 };
        assert_eq!(auto.observe(&fast, 20, tick(2), 400, 1.0, true, false), Action::Wait);

        // 停稳后依据累计大位移（332px / 45 单位）自动将巡航脉冲压低到安全下限附近。
        assert_eq!(
            auto.observe(&Step::Still, 20, tick(3), 400, 1.0, true, false),
            Action::Wheel(MIN_CRUISE_DELTA)
        );
    }

    #[test]
    fn initial_detent_classifies_logical_extent_across_dpi_scales() {
        let start = Instant::now();
        for (extent, dpi_scale, expected) in [
            (200, 1.0, 30),
            (279, 1.0, 30),
            (280, 1.0, 45),
            (419, 1.0, 45),
            (420, 1.0, 60),
            (649, 1.0, 60),
            (650, 1.0, 90),
            (1080, 1.0, 90),
            // 4K 200% DPI：500 物理像素 = 250 逻辑像素 (< 280)，必须归入最小档 30
            (500, 2.0, 30),
            // 4K 200% DPI：700 物理像素 = 350 逻辑像素 (< 420) -> 45
            (700, 2.0, 45),
            // 4K 200% DPI：1000 物理像素 = 500 逻辑像素 (< 650) -> 60
            (1000, 2.0, 60),
            // 4K 200% DPI：1400 物理像素 = 700 逻辑像素 (>= 650) -> 90
            (1400, 2.0, 90),
        ] {
            let mut auto = AutoScroll::default();
            auto.start();
            assert_eq!(
                auto.observe(&Step::Still, 1, start, extent, dpi_scale, true, false),
                Action::Wheel(expected),
                "extent={extent} dpi_scale={dpi_scale}"
            );
        }
    }

    #[test]
    fn shift_hold_pauses_wheel_without_tripping_no_movement_and_resumes_immediately() {
        let mut auto = AutoScroll::default();
        let start = Instant::now();
        auto.start();

        // 开局按住 Shift 超过 2 倍无位移超时：始终 Wait，不发滚轮也不暂停
        for n in 0..30u64 {
            assert_eq!(
                auto.observe(
                    &Step::Still,
                    1,
                    start + Duration::from_millis(n * 100),
                    700,
                    1.0,
                    true,
                    true
                ),
                Action::Wait
            );
        }
        assert!(auto.is_running());

        // 松开 Shift 立即发出温和起步滚轮
        let t_release = start + Duration::from_secs(3);
        assert_eq!(
            auto.observe(&Step::Still, 1, t_release, 700, 1.0, true, false),
            Action::Wheel(90)
        );

        // 平滑滑行收到位移后连续续发平滑脉冲（<= 90），随后按住 Shift 超过 2 倍无位移超时
        let moved = Step::Appended { offset: 80, rows: 80 };
        let Action::Wheel(glide_delta) =
            auto.observe(&moved, 2, t_release + Duration::from_millis(45), 700, 1.0, true, false)
        else {
            panic!("安全滑行步长应直接续发滚轮脉冲");
        };
        assert!((MIN_CRUISE_DELTA..=MAX_CRUISE_DELTA).contains(&glide_delta));

        for n in 1..=30u64 {
            assert_eq!(
                auto.observe(
                    &Step::Still,
                    2,
                    t_release + Duration::from_millis(45 + n * 100),
                    700,
                    1.0,
                    true,
                    true
                ),
                Action::Wait
            );
        }
        assert!(auto.is_running());

        // 松开 Shift 后立即以平滑巡航脉冲续滚，不触发 NoMovement 且不发 240
        let t_resume = t_release + Duration::from_millis(3_200);
        let Action::Wheel(resume1) = auto.observe(&Step::Still, 2, t_resume, 700, 1.0, true, false) else {
            panic!("松开 Shift 应立即续滚");
        };
        assert!((MIN_CRUISE_DELTA..=MAX_CRUISE_DELTA).contains(&resume1));

        // 尚未收到新位移时再次按住 Shift 等待懒加载，松开后同样立即续发平滑脉冲
        for n in 1..=25u64 {
            assert_eq!(
                auto.observe(
                    &Step::Still,
                    2,
                    t_resume + Duration::from_millis(n * 100),
                    700,
                    1.0,
                    true,
                    true
                ),
                Action::Wait
            );
        }
        let Action::Wheel(resume2) = auto.observe(
            &Step::Still,
            2,
            t_resume + Duration::from_millis(2_600),
            700,
            1.0,
            true,
            false,
        ) else {
            panic!("二次松开 Shift 应立即续滚");
        };
        assert!((MIN_CRUISE_DELTA..=MAX_CRUISE_DELTA).contains(&resume2));
    }

    #[test]
    fn lazy_loading_can_pause_then_continue_on_request() {
        let mut auto = AutoScroll::default();
        let start = Instant::now();
        auto.start();
        assert_eq!(
            auto.observe(&Step::Still, 1, start, 400, 1.0, true, false),
            Action::Wheel(45)
        );
        assert_eq!(
            auto.observe(&Step::Still, 1, start + NO_MOVEMENT, 400, 1.0, true, false),
            Action::Paused(PauseReason::NoMovement)
        );
        let loaded = Step::Appended { offset: 24, rows: 24 };
        let later = start + Duration::from_secs(4);
        assert_eq!(auto.observe(&loaded, 2, later, 400, 1.0, true, false), Action::Wait);
        auto.start();
        assert_eq!(
            auto.observe(&Step::Still, 2, later, 400, 1.0, true, false),
            Action::Wheel(45)
        );
        // 重新启动后有正向位移即连续滑行发出平滑子格脉冲（<= 90）
        let Action::Wheel(next) = auto.observe(&loaded, 3, later + Duration::from_millis(45), 400, 1.0, true, false)
        else {
            panic!("重启后收到正向位移应续发平滑脉冲");
        };
        assert!((MIN_CRUISE_DELTA..=MAX_CRUISE_DELTA).contains(&next));
    }

    #[test]
    fn waits_for_new_settled_failed_frames_and_retries_with_smaller_wheels() {
        let mut auto = AutoScroll::default();
        let start = Instant::now();
        auto.start();
        assert_eq!(
            auto.observe(&Step::Still, 1, start, 700, 1.0, true, false),
            Action::Wheel(90)
        );
        let tick = |n: u64| start + Duration::from_millis(45 * n);
        for (n, hash, expected) in [
            (1, 2, Action::Wait),
            (2, 3, Action::Wait),
            (3, 3, Action::Wheel(45)),
            (4, 3, Action::Wait), // 仍是前一轮的失败帧。
            (5, 4, Action::Wait),
            (6, 4, Action::Wheel(22)),
            (7, 5, Action::Wait),
            (8, 5, Action::Paused(PauseReason::LocateFailed)),
        ] {
            assert_eq!(
                auto.observe(&Step::Failed, hash, tick(n), 700, 1.0, true, false),
                expected
            );
        }
    }

    #[test]
    fn failure_halts_continuous_glide_until_settled_then_caps_speed() {
        let mut auto = AutoScroll::default();
        let start = Instant::now();
        let tick = |n: u64| start + Duration::from_millis(45 * n);
        auto.start();
        assert_eq!(
            auto.observe(&Step::Still, 1, start, 700, 1.0, true, false),
            Action::Wheel(90)
        );
        // 首次定位失败并停稳：speed_limit 减半到 45，轻柔重试。
        assert_eq!(
            auto.observe(&Step::Failed, 2, tick(1), 700, 1.0, true, false),
            Action::Wait
        );
        assert_eq!(
            auto.observe(&Step::Failed, 2, tick(2), 700, 1.0, true, false),
            Action::Wheel(45)
        );
        // 重试期间收到位移时（failures > 0）必须暂停连续滑行，先等这一拍停稳。
        let moved = Step::Appended { offset: 40, rows: 40 };
        assert_eq!(auto.observe(&moved, 3, tick(3), 700, 1.0, true, false), Action::Wait);
        // 停稳后清除失败计数，并遵守减半后的 speed_limit（<= 45）继续发出滚轮。
        assert_eq!(
            auto.observe(&Step::Still, 3, tick(4), 700, 1.0, true, false),
            Action::Wheel(45)
        );
        // 此后再次收到安全正向位移即可恢复平滑连续滑行，且仍不突破 speed_limit。
        let Action::Wheel(glided) = auto.observe(&moved, 4, tick(5), 700, 1.0, true, false) else {
            panic!("恢复成功后应重开平滑连续滑行");
        };
        assert!(glided <= 45, "恢复后的巡航脉冲必须受 speed_limit 约束：{glided}");
    }

    #[test]
    fn mouse_exit_limit_and_external_pause_keep_manual_control() {
        let mut auto = AutoScroll::default();
        let now = Instant::now();
        auto.start();
        assert_eq!(
            auto.observe(&Step::Still, 0, now, 400, 1.0, false, false),
            Action::Paused(PauseReason::CursorLeft)
        );
        assert_eq!(auto.observe(&Step::Still, 0, now, 400, 1.0, true, false), Action::Wait);
        auto.start();
        assert_eq!(
            auto.observe(&Step::Limit, 1, now, 400, 1.0, true, false),
            Action::Paused(PauseReason::HeightLimit)
        );
        auto.start();
        auto.pause(PauseReason::InputRejected);
        assert_eq!(auto.pause_reason(), Some(PauseReason::InputRejected));
        assert!(!auto.is_running());
        assert_eq!(AutoScroll::default().pause_reason(), None);
    }

    /// 回归：页面含闪烁光标或动态表情导致原始帧哈希每拍都变时，
    /// 连续两拍 `Step::Still` 应判定滚动已停稳并继续发平滑脉冲，不再在 1.2s 后误报无位移暂停。
    #[test]
    fn continues_scrolling_when_blinking_cursor_changes_hash_every_tick() {
        let mut auto = AutoScroll::default();
        let start = Instant::now();
        let tick = |n: u64| start + Duration::from_millis(n * 45);
        auto.start();
        assert_eq!(
            auto.observe(&Step::Still, 1, start, 400, 1.0, true, false),
            Action::Wheel(45)
        );
        // 发生大步长位移触发刹车等待停稳
        let moved = Step::Appended { offset: 160, rows: 160 };
        assert_eq!(auto.observe(&moved, 2, tick(1), 400, 1.0, true, false), Action::Wait);
        // 滚动停下但哈希每拍都变（光标闪烁 / 动态表情）
        assert_eq!(
            auto.observe(&Step::Still, 3, tick(2), 400, 1.0, true, false),
            Action::Wait
        );
        let Action::Wheel(next) = auto.observe(&Step::Still, 4, tick(3), 400, 1.0, true, false) else {
            panic!("连续两拍 Still 应判定停稳并继续发出平滑脉冲");
        };
        assert!((MIN_CRUISE_DELTA..=MAX_CRUISE_DELTA).contains(&next));
    }
}
