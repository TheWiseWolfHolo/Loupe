// SPDX-License-Identifier: GPL-3.0-only

use std::path::PathBuf;

use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::agent::{AgentError, CaptureRequest, CaptureTarget, ErrorCode, OcrFormat, Rect, Request, UiTarget, history};
use crate::app::pointer;

const IMAGE_SIDE: u32 = 1568;

#[derive(Clone, Copy)]
pub(super) enum Tool {
    CaptureScreen,
    CaptureWindow,
    ListWindows,
    OcrImage,
    ReadUiTree,
    AskUserToSelect,
    PinImage,
    RecordUserSteps,
    SearchHistory,
    PointAt,
}

const TOOLS: [(&str, Tool); 10] = [
    ("capture_screen", Tool::CaptureScreen),
    ("capture_window", Tool::CaptureWindow),
    ("list_windows", Tool::ListWindows),
    ("ocr_image", Tool::OcrImage),
    ("read_ui_tree", Tool::ReadUiTree),
    ("ask_user_to_select", Tool::AskUserToSelect),
    ("pin_image", Tool::PinImage),
    ("record_user_steps", Tool::RecordUserSteps),
    ("search_history", Tool::SearchHistory),
    ("point_at", Tool::PointAt),
];

impl Tool {
    pub(super) fn find(name: &str) -> Option<Self> {
        TOOLS
            .iter()
            .find_map(|(tool_name, tool)| (*tool_name == name).then_some(*tool))
    }

    pub(super) fn invoke(self, arguments: Value) -> Result<Invocation, AgentError> {
        let request = match self {
            Self::CaptureScreen => return screen_request(decode(arguments)?),
            Self::CaptureWindow => {
                let arg: WindowArgs = decode(arguments)?;
                let target = CaptureTarget::Window(nonempty(arg.window, "window")?);
                return capture_request(target, arg.ocr, arg.redact, arg.max_side);
            }
            Self::ListWindows => {
                decode::<NoArgs>(arguments)?;
                Request::Windows
            }
            Self::OcrImage => {
                let arg: OcrArgs = decode(arguments)?;
                let path = PathBuf::from(nonempty(arg.path, "path")?);
                Request::Ocr {
                    path,
                    format: arg.format.unwrap_or(OcrFormat::Text),
                }
            }
            Self::ReadUiTree => {
                let arg: TreeArgs = decode(arguments)?;
                let target = match (arg.window, arg.point) {
                    (Some(window), None) => UiTarget::Window(nonempty(window, "window")?),
                    (None, Some([x, y])) => UiTarget::Point(x, y),
                    _ => return Err(invalid("只可指定 window 或 point 其中一个")),
                };
                Request::UiTree {
                    target,
                    depth: arg.depth.unwrap_or(6),
                }
            }
            Self::AskUserToSelect => {
                let arg: SelectArgs = decode(arguments)?;
                return Ok(Invocation {
                    request: Request::Select { ocr: arg.ocr },
                    image_side: Some(IMAGE_SIDE),
                });
            }
            Self::PinImage => {
                let arg: PinArgs = decode(arguments)?;
                let path = PathBuf::from(nonempty(arg.path, "path")?);
                Request::Pin {
                    path,
                    at: arg.at.map(|[x, y]| (x, y)),
                }
            }
            Self::RecordUserSteps => {
                decode::<NoArgs>(arguments)?;
                Request::RecordSteps
            }
            Self::SearchHistory => {
                let arg: HistoryArgs = decode(arguments)?;
                Request::History {
                    query: arg.query,
                    limit: arg.limit.unwrap_or(history::DEFAULT_LIMIT),
                }
            }
            Self::PointAt => {
                let arg: PointArgs = decode(arguments)?;
                let (x, y, w, h) = arg.rect;
                crate::agent::point_request(Rect { x, y, w, h }, arg.label, arg.seconds)?
            }
        };
        Ok(Invocation {
            request,
            image_side: None,
        })
    }
}

pub(super) struct Invocation {
    pub request: Request,
    pub image_side: Option<u32>,
}

fn screen_request(arg: ScreenArgs) -> Result<Invocation, AgentError> {
    let target = match (arg.monitor, arg.region, arg.active) {
        (None, None, true) => CaptureTarget::Active,
        (None, Some((x, y, w, h)), false) if w > 0 && h > 0 => CaptureTarget::Region(Rect { x, y, w, h }),
        (None, Some(_), false) => return Err(invalid("region 的宽和高必须为正整数")),
        (index, None, false) => CaptureTarget::Monitor(index.unwrap_or(0)),
        _ => return Err(invalid("只可指定一种截图范围")),
    };
    capture_request(target, arg.ocr, arg.redact, arg.max_side)
}

fn capture_request(
    target: CaptureTarget,
    ocr: bool,
    redact: bool,
    max_side: Option<u32>,
) -> Result<Invocation, AgentError> {
    let image_side = max_side.unwrap_or(IMAGE_SIDE);
    if image_side == 0 {
        return Err(invalid("max_side 必须为正整数"));
    }
    let request = Request::Capture(CaptureRequest {
        target,
        ocr,
        redact,
        out: None,
        max_side: Some(image_side),
    });
    Ok(Invocation {
        request,
        image_side: Some(image_side),
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScreenArgs {
    monitor: Option<u32>,
    region: Option<(i32, i32, u32, u32)>,
    #[serde(default)]
    active: bool,
    #[serde(default)]
    ocr: bool,
    #[serde(default)]
    redact: bool,
    max_side: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WindowArgs {
    window: String,
    #[serde(default)]
    ocr: bool,
    #[serde(default)]
    redact: bool,
    max_side: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OcrArgs {
    path: String,
    format: Option<OcrFormat>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TreeArgs {
    window: Option<String>,
    point: Option<[i32; 2]>,
    depth: Option<u8>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SelectArgs {
    #[serde(default)]
    ocr: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PinArgs {
    path: String,
    at: Option<[i32; 2]>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HistoryArgs {
    #[serde(default)]
    query: String,
    limit: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PointArgs {
    rect: (i32, i32, u32, u32),
    label: Option<String>,
    seconds: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

fn decode<T: DeserializeOwned>(arguments: Value) -> Result<T, AgentError> {
    serde_json::from_value(arguments).map_err(|error| invalid(format!("工具参数无效：{error}")))
}

fn nonempty(value: String, key: &str) -> Result<String, AgentError> {
    if value.trim().is_empty() {
        return Err(invalid(format!("{key} 不能为空")));
    }
    Ok(value)
}

fn invalid(message: impl Into<String>) -> AgentError {
    AgentError::new(ErrorCode::InvalidArgument, message)
}

pub(super) fn list() -> Vec<Value> {
    TOOLS.into_iter().map(|(name, tool)| describe(name, tool)).collect()
}

fn describe(name: &str, tool: Tool) -> Value {
    let ocr = json!({"type":"boolean", "description":"附带本地 OCR 结果。", "default":false});
    let redact = json!({"type":"boolean", "description":"打码并只返回命中类别。", "default":false});
    let max_side = json!({"type":"integer", "minimum":1, "maximum":u32::MAX, "default":IMAGE_SIDE});
    let window = json!({"type":"string", "minLength":1, "description":"窗口句柄或标题片段。"});
    let path = json!({"type":"string", "minLength":1, "description":"本机图像文件路径。"});
    let point = json!({"type":"array", "items":{"type":"integer"}, "minItems":2, "maxItems":2});
    let (description, properties, required): (_, _, &[&str]) = match tool {
        Tool::CaptureScreen => (
            "截取显示器、矩形区域或前台窗口。monitor、region、active 三选一，默认主显示器。",
            json!({"monitor":{"type":"integer", "minimum":0, "maximum":u32::MAX},
                "region":{"type":"array", "items":{"type":"integer"}, "minItems":4, "maxItems":4,
                    "description":"屏幕物理像素 x、y、宽、高。"},
                "active":{"type":"boolean"}, "ocr":ocr, "redact":redact, "max_side":max_side}),
            &[],
        ),
        Tool::CaptureWindow => (
            "截取指定的窗口。返回的 source 为 window 时画面直接取自该窗口；             为 desktop 时是从桌面裁出的，窗口被遮挡的部分会是前面窗口的内容。",
            json!({"window":window, "ocr":ocr, "redact":redact, "max_side":max_side}),
            &["window"],
        ),
        Tool::ListWindows => ("列出可见顶层窗口。", json!({}), &[]),
        Tool::OcrImage => (
            "在本机识别图片中的文本。json 格式包含行坐标。",
            json!({"path":path, "format":{"enum":["text","markdown","json"], "default":"text"}}),
            &["path"],
        ),
        Tool::ReadUiTree => (
            "读取指定窗口或屏幕坐标下的 UI Automation 控件树。window、point 二选一。",
            json!({"window":window, "point":point, "depth":{"type":"integer","minimum":0,"maximum":255,"default":6}}),
            &[],
        ),
        Tool::AskUserToSelect => ("请用户框选区域，确认后返回图片。", json!({"ocr":ocr}), &[]),
        Tool::PinImage => (
            "将本机图片贴到桌面，at 为屏幕物理像素坐标。",
            json!({"path":path, "at":point}),
            &["path"],
        ),
        Tool::RecordUserSteps => ("打开步骤记录器，用户停止后返回步骤和本机图片路径。", json!({}), &[]),
        Tool::SearchHistory => (
            "搜索用户亲手截过的图。按识别出的文字、窗口标题、进程名、日期或尺寸匹配，多个词需同时命中，             query 留空则列出最近的截图。返回图片路径、时间、来源窗口和文字摘录，由新到旧。",
            json!({"query":{"type":"string", "description":"空格分隔的关键词。"},
                "limit":{"type":"integer", "minimum":1, "maximum":history::MAX_LIMIT, "default":history::DEFAULT_LIMIT}}),
            &[],
        ),
        Tool::PointAt => (
            "在用户屏幕上圈出一块区域并附一行说明，到时自动消失，不拦截鼠标。             rect 用屏幕物理像素，可直接取 read_ui_tree 返回的控件 rect。",
            json!({"rect":{"type":"array", "items":{"type":"integer"}, "minItems":4, "maxItems":4,
                    "description":"屏幕物理像素 x、y、宽、高。"},
                "label":{"type":"string", "maxLength":pointer::MAX_LABEL_CHARS, "description":"显示在圈旁边的一行说明。"},
                "seconds":{"type":"integer", "minimum":1, "maximum":pointer::MAX_SECONDS, "default":pointer::DEFAULT_SECONDS}}),
            &["rect"],
        ),
    };
    json!({"name":name, "description":description,
        "inputSchema":{"type":"object", "properties":properties, "required":required, "additionalProperties":false}})
}
