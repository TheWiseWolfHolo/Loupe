// SPDX-License-Identifier: GPL-3.0-only
//! 箭头样式（PixPin 风格多样式箭头）：经典实心 / 锥形镖头 / 开口折线 / 空心三角 / 双向箭头。
//! 样式归属 `Style`（与颜色 / 线宽 / 线型同一语义：改当前样式同步作用于选中箭头），
//! 跨截图记忆走静态槽（`arrow_style_store` / `arrow_style_take`，同 `linestyle` 模式）。

use serde::{Deserialize, Serialize};

/// 箭头外观样式。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArrowStyle {
    /// 经典实心三角箭头（等宽线身 + 实心三角头）。
    #[default]
    Solid,
    /// 锥形镖头（PixPin 经典样式：细尾渐宽线身 + 微凹燕尾镖头）。
    Tapered,
    /// 极简开口箭头（线身 + 圆角 V 形开口翼）。
    Open,
    /// 空心三角箭头（描边轮廓三角头，内部透出底图）。
    Hollow,
    /// 双向箭头（起止两端均带实心三角头）。
    Double,
}

impl ArrowStyle {
    /// 二级工具栏展示顺序。
    pub const ALL: [ArrowStyle; 5] = [
        ArrowStyle::Solid,
        ArrowStyle::Tapered,
        ArrowStyle::Open,
        ArrowStyle::Hollow,
        ArrowStyle::Double,
    ];

    /// 简体中文提示名称。
    pub fn label(self) -> &'static str {
        match self {
            ArrowStyle::Solid => "实心箭头",
            ArrowStyle::Tapered => "锥形箭头",
            ArrowStyle::Open => "折线箭头",
            ArrowStyle::Hollow => "空心箭头",
            ArrowStyle::Double => "双向箭头",
        }
    }
}

/// 覆盖层线程改过的箭头样式：主线程在截图结束时取出并写回配置。
static ARROW_STYLE: std::sync::Mutex<Option<ArrowStyle>> = std::sync::Mutex::new(None);

/// 记录本次改过的箭头样式（覆盖层线程调用）。
pub fn arrow_style_store(s: ArrowStyle) {
    if let Ok(mut g) = ARROW_STYLE.lock() {
        *g = Some(s);
    }
}

/// 取出并清空记录的箭头样式（主线程写回配置用）。
pub fn arrow_style_take() -> Option<ArrowStyle> {
    ARROW_STYLE.lock().ok().and_then(|mut g| g.take())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrow_style_all_covers_five_distinct_variants() {
        assert_eq!(ArrowStyle::ALL.len(), 5);
        assert_eq!(ArrowStyle::default(), ArrowStyle::Solid);
        for (i, a) in ArrowStyle::ALL.iter().enumerate() {
            assert!(!a.label().is_empty());
            for b in &ArrowStyle::ALL[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }

    #[test]
    fn arrow_style_memory_roundtrip() {
        let _ = arrow_style_take();
        arrow_style_store(ArrowStyle::Tapered);
        assert_eq!(arrow_style_take(), Some(ArrowStyle::Tapered));
        assert_eq!(arrow_style_take(), None);
    }
}
