// SPDX-License-Identifier: GPL-3.0-only
//! 弹出菜单左侧图标：映射到全局图标集（`render::icon`），与工具栏同一套线宽与网格。

use tiny_skia::Pixmap;

use crate::render::icon::{self, Icon};

/// 弹出菜单左侧语义图标。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuIcon {
    Capture,
    CustomArea,
    Record,
    Timer,
    Pin,
    LiveWindow,
    Qr,
    Eye,
    EyeOff,
    Restore,
    Mouse,
    Settings,
    Power,
    Edit,
    Ocr,
    Table,
    Doc,
    Barcode,
    Copy,
    File,
    Code,
    Save,
    Crop,
    Thumb,
    PlayPause,
    RotateCw,
    RotateCcw,
    FlipH,
    FlipV,
    Filter,
    Reset,
    Topmost,
    Lock,
    AlignH,
    AlignV,
    Close,
    Trash,
    Compare,
}

impl MenuIcon {
    fn glyph(self) -> Icon {
        match self {
            MenuIcon::Capture => Icon::Capture,
            MenuIcon::CustomArea => Icon::CustomArea,
            MenuIcon::Record => Icon::Record,
            MenuIcon::Timer => Icon::Timer,
            MenuIcon::Pin => Icon::Pin,
            MenuIcon::LiveWindow => Icon::LiveWindow,
            MenuIcon::Qr => Icon::Qr,
            MenuIcon::Eye => Icon::Eye,
            MenuIcon::EyeOff => Icon::EyeOff,
            MenuIcon::Restore => Icon::Restore,
            MenuIcon::Mouse => Icon::Mouse,
            MenuIcon::Settings => Icon::Settings,
            MenuIcon::Power => Icon::Power,
            MenuIcon::Edit => Icon::Edit,
            MenuIcon::Ocr => Icon::Ocr,
            MenuIcon::Table => Icon::Table,
            MenuIcon::Doc => Icon::Doc,
            MenuIcon::Barcode => Icon::Barcode,
            MenuIcon::Copy => Icon::Copy,
            MenuIcon::File => Icon::File,
            MenuIcon::Code => Icon::Code,
            MenuIcon::Save => Icon::Save,
            MenuIcon::Crop => Icon::Crop,
            MenuIcon::Thumb => Icon::Thumb,
            MenuIcon::PlayPause => Icon::Play,
            MenuIcon::RotateCw => Icon::RotateCw,
            MenuIcon::RotateCcw => Icon::RotateCcw,
            MenuIcon::FlipH => Icon::FlipH,
            MenuIcon::FlipV => Icon::FlipV,
            MenuIcon::Filter => Icon::Filter,
            MenuIcon::Reset => Icon::Reset,
            MenuIcon::Topmost => Icon::Topmost,
            MenuIcon::Lock => Icon::Lock,
            MenuIcon::AlignH => Icon::AlignH,
            MenuIcon::AlignV => Icon::AlignV,
            MenuIcon::Close => Icon::Cross,
            MenuIcon::Trash => Icon::Delete,
            MenuIcon::Compare => Icon::Compare,
        }
    }
}

/// 在 `(x, y, size, size)` 格内绘制菜单图标。
pub(super) fn draw_icon(pixmap: &mut Pixmap, icon: MenuIcon, x: f32, y: f32, size: f32, color: [u8; 4]) {
    icon::draw_glyph(pixmap, icon.glyph(), x + size * 0.5, y + size * 0.5, size, color);
}

/// 勾选项的对勾。
pub(super) fn draw_check(pixmap: &mut Pixmap, x: f32, y: f32, size: f32, color: [u8; 4]) {
    icon::draw_glyph(pixmap, Icon::Check, x + size * 0.5, y + size * 0.5, size, color);
}
