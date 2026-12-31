// SPDX-License-Identifier: GPL-3.0-only
//! DirectWrite 字体角色与 CJK 回退链（现代无衬线光学排版，与液态玻璃界面语言高度统一）：
//! - `DisplaySerif`（保留枚举名兼容调用方，视觉切至光学展示无衬线）：优先 `PingFang SC` / `Segoe UI Variable Display` / `Noto Sans SC`
//! - `UiSans`：优先 `PingFang SC`（中英数字同源基线、苹果级字偶与字重）→ `Segoe UI Variable Text` → `Noto Sans SC` → 微软雅黑
//! - `Mono`：优先 `SF Mono` / `JetBrains Mono` / `Cascadia Mono` / `Consolas` + `PingFang SC` 中文回退
//!
//! 通过 `IDWriteFactory2::CreateFontFallbackBuilder` 把 CJK 码段映射到 `PingFang SC` / `Noto Sans SC`，
//! 并串联系统默认回退兜底生僻字与符号。

use std::sync::{Arc, OnceLock};

use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_UNICODE_RANGE, IDWriteFactory, IDWriteFactory2, IDWriteFontCollection,
    IDWriteFontFallback, IDWriteTextFormat, IDWriteTextFormat1,
};
use windows::core::{BOOL, Interface, PCWSTR, w};

use super::text::{DEFAULT_FAMILY, FontSpec, factory};

/// UI 排版角色（仅用于应用界面；用户标注文字仍走 `FontSpec::new` / `from_parts`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FontRole {
    /// 展示标题（保留枚举名兼容调用方）：PingFang SC / Segoe UI Variable Display / Noto Sans SC。
    DisplaySerif,
    /// 界面无衬线正文与控件：PingFang SC / Segoe UI Variable Text / Noto Sans SC。
    UiSans,
    /// 等宽技术读数（键帽 / 像素 / 色值 / 路径）：SF Mono / JetBrains Mono / Cascadia Mono / Consolas + CJK 回退。
    Mono,
}

/// 精细字重（DirectWrite 支持可变字体连续字重）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontWeight {
    Regular,
    Medium,
    SemiBold,
    Bold,
}

impl FontWeight {
    pub(super) fn to_dwrite(self) -> DWRITE_FONT_WEIGHT {
        match self {
            FontWeight::Regular => DWRITE_FONT_WEIGHT_NORMAL,
            FontWeight::Medium => DWRITE_FONT_WEIGHT_MEDIUM,
            FontWeight::SemiBold => DWRITE_FONT_WEIGHT_SEMI_BOLD,
            FontWeight::Bold => DWRITE_FONT_WEIGHT_BOLD,
        }
    }
}

/// CJK 汉字与全角标点码段：拉丁 / 数字 / `·` / `×` 留在主字体渲染，CJK 走回退链。
const CJK_RANGES: [DWRITE_UNICODE_RANGE; 7] = [
    DWRITE_UNICODE_RANGE {
        first: 0x2E80,
        last: 0x2FDF,
    },
    DWRITE_UNICODE_RANGE {
        first: 0x3000,
        last: 0x303F,
    },
    DWRITE_UNICODE_RANGE {
        first: 0x3040,
        last: 0x33FF,
    },
    DWRITE_UNICODE_RANGE {
        first: 0x3400,
        last: 0x4DBF,
    },
    DWRITE_UNICODE_RANGE {
        first: 0x4E00,
        last: 0x9FFF,
    },
    DWRITE_UNICODE_RANGE {
        first: 0xF900,
        last: 0xFFEF,
    },
    DWRITE_UNICODE_RANGE {
        first: 0x20000,
        last: 0x2FA1F,
    },
];

impl FontSpec {
    /// 默认字体族、常规字重（用户标注与兼容测试路径）。
    pub fn new(size: f32) -> Self {
        Self {
            family: Arc::from(DEFAULT_FAMILY),
            size,
            bold: false,
            italic: false,
            weight: FontWeight::Regular,
            role: None,
        }
    }

    /// 由文本对象的字段构造。
    pub fn from_parts(family: &Arc<str>, size: f32, bold: bool, italic: bool) -> Self {
        Self {
            family: family.clone(),
            size,
            bold,
            italic,
            weight: if bold { FontWeight::Bold } else { FontWeight::Regular },
            role: None,
        }
    }

    /// 社论衬线标题（设置面板节标题，克制使用）。
    pub fn display(size: f32) -> Self {
        Self::for_role(FontRole::DisplaySerif, size, FontWeight::Medium)
    }

    /// 界面正文与控件（常规）。
    pub fn ui(size: f32) -> Self {
        Self::for_role(FontRole::UiSans, size, FontWeight::Regular)
    }

    /// 界面控件强调项（选中导航 / 页签 / 按钮，Medium 500）。
    pub fn ui_medium(size: f32) -> Self {
        Self::for_role(FontRole::UiSans, size, FontWeight::Medium)
    }

    /// 等宽读数（路径、版本、模板变量）。
    pub fn mono(size: f32) -> Self {
        Self::for_role(FontRole::Mono, size, FontWeight::Regular)
    }

    /// 等宽强调读数（键帽、选区像素尺寸、取色色值）。
    pub fn mono_medium(size: f32) -> Self {
        Self::for_role(FontRole::Mono, size, FontWeight::Medium)
    }

    fn for_role(role: FontRole, size: f32, weight: FontWeight) -> Self {
        Self {
            family: Arc::from(primary_family(role)),
            size,
            bold: false,
            italic: false,
            weight,
            role: Some(role),
        }
    }
}

/// 各角色的首选字族名（进程内按系统字体集合探测一次并缓存）。
pub fn primary_family(role: FontRole) -> &'static str {
    static FAMILIES: OnceLock<[&'static str; 3]> = OnceLock::new();
    let arr = FAMILIES.get_or_init(|| {
        let coll = system_collection();
        [
            pick_present(
                coll.as_ref(),
                &[
                    "PingFang SC",
                    "Segoe UI Variable Display",
                    "Noto Sans SC",
                    DEFAULT_FAMILY,
                ],
            ),
            pick_present(
                coll.as_ref(),
                &["PingFang SC", "Segoe UI Variable Text", "Noto Sans SC", DEFAULT_FAMILY],
            ),
            pick_present(
                coll.as_ref(),
                &["SF Mono", "JetBrains Mono", "Cascadia Mono", "Consolas", DEFAULT_FAMILY],
            ),
        ]
    });
    arr[role_index(role)]
}

/// 为指定角色的 `IDWriteTextFormat` 挂载缓存的 CJK 字体回退链。
pub(super) fn apply_fallback(fmt: &IDWriteTextFormat, role: Option<FontRole>) {
    let Some(role) = role else { return };
    let Some(fb) = cached_fallback(role) else { return };
    if let Ok(fmt1) = fmt.cast::<IDWriteTextFormat1>() {
        let _ = unsafe { fmt1.SetFontFallback(fb) };
    }
}

fn role_index(role: FontRole) -> usize {
    match role {
        FontRole::DisplaySerif => 0,
        FontRole::UiSans => 1,
        FontRole::Mono => 2,
    }
}

fn system_collection() -> Option<IDWriteFontCollection> {
    let f = factory()?;
    let mut coll = None;
    unsafe { f.GetSystemFontCollection(&mut coll, false) }.ok()?;
    coll
}

fn has_family(coll: &IDWriteFontCollection, name: &str) -> bool {
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let mut idx = 0u32;
    let mut exists = BOOL(0);
    unsafe { coll.FindFamilyName(PCWSTR(wide.as_ptr()), &mut idx, &mut exists) }.is_ok() && exists.as_bool()
}

fn pick_present(coll: Option<&IDWriteFontCollection>, candidates: &[&'static str]) -> &'static str {
    if let Some(c) = coll {
        for &name in candidates {
            if has_family(c, name) {
                return name;
            }
        }
    }
    DEFAULT_FAMILY
}

fn cached_fallback(role: FontRole) -> Option<&'static IDWriteFontFallback> {
    static FALLBACKS: OnceLock<[Option<IDWriteFontFallback>; 3]> = OnceLock::new();
    let arr = FALLBACKS.get_or_init(|| {
        let Some(f) = factory() else {
            return [None, None, None];
        };
        let coll = system_collection();
        [
            build_fallback(f, coll.as_ref(), &["PingFang SC", "Noto Sans SC", DEFAULT_FAMILY]),
            build_fallback(f, coll.as_ref(), &["PingFang SC", "Noto Sans SC", DEFAULT_FAMILY]),
            build_fallback(f, coll.as_ref(), &["PingFang SC", "Noto Sans SC", DEFAULT_FAMILY]),
        ]
    });
    arr[role_index(role)].as_ref()
}

fn build_fallback(
    f: &IDWriteFactory,
    coll: Option<&IDWriteFontCollection>,
    cjk_candidates: &[&str],
) -> Option<IDWriteFontFallback> {
    let f2: IDWriteFactory2 = f.cast().ok()?;
    let builder = unsafe { f2.CreateFontFallbackBuilder() }.ok()?;
    let sys = unsafe { f2.GetSystemFontFallback() }.ok()?;

    let present: Vec<Vec<u16>> = cjk_candidates
        .iter()
        .filter(|&&n| coll.is_none_or(|c| has_family(c, n)))
        .map(|n| n.encode_utf16().chain(std::iter::once(0)).collect())
        .collect();
    if !present.is_empty() {
        let ptrs: Vec<*const u16> = present.iter().map(|v| v.as_ptr()).collect();
        let _ = unsafe {
            builder.AddMapping(
                &CJK_RANGES,
                &ptrs,
                None::<&IDWriteFontCollection>,
                w!("zh-CN"),
                PCWSTR::null(),
                1.0,
            )
        };
    }
    let _ = unsafe { builder.AddMappings(&sys) };
    unsafe { builder.CreateFontFallback() }.ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::Point;
    use crate::render::text::{draw, measure};
    use tiny_skia::{Pixmap, Transform};

    #[test]
    fn roles_resolve_and_render_mixed_cjk_latin() {
        for spec in [
            FontSpec::display(22.0),
            FontSpec::ui(14.5),
            FontSpec::ui_medium(14.5),
            FontSpec::mono(13.5),
            FontSpec::mono_medium(13.5),
        ] {
            assert!(!spec.family.is_empty());
            let (w, h) = measure("Loupe 通用 · 1920 × 1080", &spec);
            assert!(w > 20.0 && h > 10.0, "{spec:?} 测量异常: {w}x{h}");
            let mut pm = Pixmap::new(320, 60).unwrap();
            pm.fill(tiny_skia::Color::BLACK);
            draw(
                &mut pm,
                Point::new(4.0, 4.0),
                "Loupe 通用 1920×1080",
                &spec,
                [250, 249, 245, 255],
                Transform::identity(),
            );
            let ink = pm.data().as_chunks::<4>().0.iter().filter(|px| px[0] > 80).count();
            assert!(ink > 30, "{spec:?} 渲染着墨不足: {ink}");
        }
    }

    #[test]
    fn fallback_builds_for_all_roles() {
        for role in [FontRole::DisplaySerif, FontRole::UiSans, FontRole::Mono] {
            assert!(cached_fallback(role).is_some(), "{role:?} 应构建出自定义回退链");
        }
    }
}
