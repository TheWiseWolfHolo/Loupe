// SPDX-License-Identifier: GPL-3.0-only
use super::*;

impl Overlay {
    pub(super) fn tool_shortcut(&self, t: Tool) -> String {
        let vk = match t {
            Tool::Rect => self.tool_keys.rect,
            Tool::Ellipse => self.tool_keys.ellipse,
            Tool::Glow => self.tool_keys.glow,
            Tool::Freehand => self.tool_keys.freehand,
            Tool::Highlight => self.tool_keys.highlight,
            Tool::Arrow => self.tool_keys.arrow,
            Tool::Line => self.tool_keys.line,
            Tool::Loupe => self.tool_keys.loupe,
            Tool::Text => self.tool_keys.text,
            Tool::Number => self.tool_keys.number,
            Tool::Blur => self.tool_keys.blur,
        };
        if vk == UNBOUND { String::new() } else { vk_name(vk) }
    }

    pub(super) fn build_tool_menu_entries(&self, group: ToolGroup) -> Vec<ToolMenuEntry> {
        let cur = self.mode.tool();
        let mut entries = Vec::new();
        let mut push_tool = |t: Tool, icon: Icon, label: &'static str| {
            if self.visibility.visible(ToolbarSlot::Tool(t)) {
                entries.push(ToolMenuEntry {
                    icon,
                    label,
                    shortcut: self.tool_shortcut(t),
                    action: ToolMenuAction::Tool(t),
                    active: cur == Some(t),
                });
            }
        };
        match group {
            ToolGroup::Shapes => {
                push_tool(Tool::Rect, Icon::Rect, "矩形");
                push_tool(Tool::Ellipse, Icon::Ellipse, "椭圆");
                push_tool(Tool::Glow, Icon::Glow, "聚光灯");
            }
            ToolGroup::Pen => {
                push_tool(Tool::Freehand, Icon::Freehand, "画笔");
                push_tool(Tool::Highlight, Icon::Highlight, "荧光笔");
            }
            ToolGroup::ArrowLine => {
                push_tool(Tool::Arrow, Icon::Arrow, "箭头");
                push_tool(Tool::Line, Icon::Line, "直线");
                push_tool(Tool::Loupe, Icon::Loupe, "放大镜");
            }
            ToolGroup::Text => {
                push_tool(Tool::Text, Icon::Text, "文本");
                entries.push(ToolMenuEntry {
                    icon: Icon::Watermark,
                    label: "置顶水印",
                    shortcut: "Shift+W".to_string(),
                    action: ToolMenuAction::Watermark,
                    active: self.has_watermark(),
                });
            }
            ToolGroup::Blur => {
                push_tool(Tool::Blur, Icon::Blur, "马赛克 / 模糊");
                let active_auto = self.smart_mask.as_ref().map(|s| s.mode);
                for (mode, icon, label) in [
                    (AutoMosaicMode::Privacy, Icon::AutoPrivacy, "隐私智能打码"),
                    (AutoMosaicMode::Avatar, Icon::AutoAvatar, "头像人脸打码"),
                    (AutoMosaicMode::All, Icon::AutoAllText, "全文智能打码"),
                ] {
                    entries.push(ToolMenuEntry {
                        icon,
                        label,
                        shortcut: String::new(),
                        action: ToolMenuAction::AutoMosaic(mode),
                        active: active_auto == Some(mode),
                    });
                }
            }
        }
        entries
    }

    pub(super) fn build_more_menu_entries(&self) -> Vec<MoreMenuEntry> {
        let quick_key = if self.quick.key == UNBOUND {
            String::new()
        } else {
            key_name(self.quick.key, self.quick.modifiers)
        };
        let mut entries = Vec::with_capacity(12);
        if !self.locked_selection && self.agent_pick.is_none() {
            entries.push(MoreMenuEntry {
                icon: Icon::Lock,
                label: "本次私密截图",
                shortcut: "Ctrl+Shift+P".into(),
                action: MoreAction::Private,
                active: self.private,
            });
            entries.push(MoreMenuEntry {
                icon: Icon::Crop,
                label: "精确尺寸",
                shortcut: "Ctrl+G".into(),
                action: MoreAction::ExactSize,
                active: false,
            });
            if self.history_idx.is_none() {
                entries.push(MoreMenuEntry {
                    icon: Icon::Copy,
                    label: "复制并继续",
                    shortcut: "Ctrl+Enter".into(),
                    action: MoreAction::Continue,
                    active: false,
                });
                entries.push(MoreMenuEntry {
                    icon: Icon::Copy,
                    label: "加入纵向拼图",
                    shortcut: "Ctrl+Shift+Enter".into(),
                    action: MoreAction::Collect,
                    active: !self.series.pieces.is_empty(),
                });
            }
        }
        if !self.locked_selection {
            entries.extend([
                MoreMenuEntry {
                    icon: Icon::Translate,
                    label: "翻译选区文字",
                    shortcut: String::new(),
                    action: MoreAction::Translate,
                    active: false,
                },
                MoreMenuEntry {
                    icon: Icon::Translate,
                    label: "看图直译（发送选区图片）",
                    shortcut: String::new(),
                    action: MoreAction::TranslateImage,
                    active: false,
                },
                MoreMenuEntry {
                    icon: Icon::TableOcr,
                    label: "表格识别 TSV",
                    shortcut: "Shift+Q".to_string(),
                    action: MoreAction::TableOcr,
                    active: false,
                },
                MoreMenuEntry {
                    icon: Icon::Latex,
                    label: "LaTeX 公式识别",
                    shortcut: String::new(),
                    action: MoreAction::LatexFormula,
                    active: false,
                },
                MoreMenuEntry {
                    icon: Icon::DocMd,
                    label: "文档识别 Markdown",
                    shortcut: "Shift+E".to_string(),
                    action: MoreAction::DocMarkdown,
                    active: false,
                },
            ]);
        }
        entries.extend([
            MoreMenuEntry {
                icon: Icon::QuickSave,
                label: "快速保存",
                shortcut: quick_key,
                action: MoreAction::QuickSave,
                active: false,
            },
            MoreMenuEntry {
                icon: Icon::Copy,
                label: "复制 Markdown 图片",
                shortcut: "Ctrl+Shift+C".to_string(),
                action: MoreAction::CopyMdImage,
                active: false,
            },
            MoreMenuEntry {
                icon: Icon::Beautify,
                label: "导出美化圆角",
                shortcut: "B".to_string(),
                action: MoreAction::ToggleBeautify,
                active: self.beautify.enabled,
            },
        ]);
        entries
    }
}
