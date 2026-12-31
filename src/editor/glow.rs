// SPDX-License-Identifier: GPL-3.0-only
//! 聚光灯（Glow）背景暗化透明度：可调范围 15%..=90%，默认 70%（贴近 PixPin 默认值 69%）。
//! 百分比表示压暗遮罩的不透明度：值越高，聚光框以外的背景越暗、主体对比越强。

/// 默认聚光灯遮罩透明度（%）。
pub const DEFAULT_GLOW_OPACITY: u8 = 70;

/// 聚光灯遮罩透明度可调范围（%）。
pub const GLOW_OPACITY_RANGE: (u8, u8) = (15, 90);

/// 滚轮单步与按钮步进（%）。
pub const GLOW_OPACITY_WHEEL_STEP: i32 = 5;
pub const GLOW_OPACITY_BTN_STEP: i32 = 10;

/// 把遮罩不透明度百分比限制在有效范围。
pub fn clamp_glow_opacity(pct: i32) -> u8 {
    pct.clamp(GLOW_OPACITY_RANGE.0 as i32, GLOW_OPACITY_RANGE.1 as i32) as u8
}

/// 把聚光遮罩不透明度百分比换算为像素亮度乘法系数 `k`（范围 `0..=256`，RGB 乘 `k >> 8`）。
/// 例如 `70%` 遮罩对应保留 `30%` 亮度（`k = 77`），`20%` 遮罩对应保留 `80%` 亮度（`k = 205`）。
pub fn glow_dim_k(opacity_pct: u8) -> u32 {
    let pct = clamp_glow_opacity(opacity_pct as i32) as u32;
    ((100 - pct) * 256 + 50) / 100
}

/// 从对象列表取当前生效的聚光遮罩不透明度（无 Glow 对象时回退默认值）。
pub fn effective_glow_opacity(objects: &[super::Object], fallback: u8) -> u8 {
    objects
        .iter()
        .rev()
        .find(|o| matches!(o.kind, super::Kind::Glow { .. }))
        .map(|o| clamp_glow_opacity(o.style.glow_opacity as i32))
        .unwrap_or_else(|| clamp_glow_opacity(fallback as i32))
}

/// 覆盖层线程改过的聚光灯透明度：主线程在截图结束时取出并写回配置。
static GLOW_OPACITY: std::sync::Mutex<Option<u8>> = std::sync::Mutex::new(None);

/// 记录本次改过的聚光灯透明度（覆盖层线程调用）。
pub fn glow_opacity_store(pct: u8) {
    if let Ok(mut g) = GLOW_OPACITY.lock() {
        *g = Some(clamp_glow_opacity(pct as i32));
    }
}

/// 取出并清空记录的聚光灯透明度（主线程写回配置用）。
pub fn glow_opacity_take() -> Option<u8> {
    GLOW_OPACITY.lock().ok().and_then(|mut g| g.take())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glow_dim_k_decreases_monotonically_with_opacity() {
        let light = glow_dim_k(20);
        let mid = glow_dim_k(50);
        let strong = glow_dim_k(70);
        let dark = glow_dim_k(90);
        assert!(light > mid && mid > strong && strong > dark);
        assert_eq!(mid, 128);
        assert_eq!(strong, 77);
        assert_eq!(glow_dim_k(0), glow_dim_k(GLOW_OPACITY_RANGE.0));
        assert_eq!(glow_dim_k(100), glow_dim_k(GLOW_OPACITY_RANGE.1));
    }

    #[test]
    fn glow_opacity_memory_roundtrip() {
        let _ = glow_opacity_take();
        glow_opacity_store(45);
        assert_eq!(glow_opacity_take(), Some(45));
        assert_eq!(glow_opacity_take(), None);
        glow_opacity_store(99);
        assert_eq!(glow_opacity_take(), Some(GLOW_OPACITY_RANGE.1));
    }
}
