// SPDX-License-Identifier: GPL-3.0-only
//! 本机命令行、stdio MCP 和应用进程间请求。

pub(crate) mod cli;
pub(crate) mod history;
mod mcp;
pub(crate) mod ops;
pub(crate) mod pipe;
pub(crate) mod recognize;
mod uia_tree;

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub type AgentResult = Result<Value, AgentError>;
pub(crate) type PickSender = std::sync::mpsc::Sender<Result<ops::CapturedImage, AgentError>>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentError {
    pub code: ErrorCode,
    pub message: String,
}

impl AgentError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    InvalidArgument,
    Io,
    CaptureFailed,
    WindowNotFound,
    UiaFailed,
    OcrUnavailable,
    OcrFailed,
    Cancelled,
    Timeout,
    Busy,
    PipeUnavailable,
    Internal,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Request {
    Capture(CaptureRequest),
    Ocr {
        path: PathBuf,
        format: OcrFormat,
    },
    Windows,
    UiTree {
        target: UiTarget,
        depth: u8,
    },
    Select {
        ocr: bool,
    },
    Pin {
        path: PathBuf,
        at: Option<(i32, i32)>,
    },
    RecordSteps,
    Doctor,
    History {
        query: String,
        limit: u32,
    },
    Point {
        rect: Rect,
        label: Option<String>,
        seconds: u32,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureRequest {
    pub target: CaptureTarget,
    pub out: Option<PathBuf>,
    pub ocr: bool,
    pub redact: bool,
    pub max_side: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CaptureTarget {
    Monitor(u32),
    Window(String),
    Region(Rect),
    Active,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum UiTarget {
    Window(String),
    Point(i32, i32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OcrFormat {
    Text,
    Markdown,
    Json,
}

/// 命令行和 MCP 共用入口。跨进程请求的路径先在发起进程解析。
pub fn execute(mut request: Request) -> AgentResult {
    match &mut request {
        Request::Capture(capture) => {
            if let Some(out) = &mut capture.out {
                make_absolute(out)?;
            }
            if capture.ocr || capture.redact {
                return pipe::call(&request);
            }
            let image = ops::capture(&capture.target)?;
            ops::finish_capture(image, capture.out.as_deref(), capture.max_side)
        }
        Request::Windows => ops::windows(),
        Request::UiTree { target, depth } => uia_tree::read(target.clone(), *depth),
        Request::Doctor => Ok(recognize::doctor()),
        Request::Ocr { path, .. } | Request::Pin { path, .. } => {
            make_absolute(path)?;
            pipe::call(&request)
        }
        // 历史索引由常驻进程持锁读写，查询也交给它，避免两个进程同时改写索引。
        Request::Select { .. } | Request::RecordSteps | Request::History { .. } | Request::Point { .. } => {
            pipe::call(&request)
        }
    }
}

/// 命令行和 MCP 共用的参数检查：说明压成一行，停留时间落在允许范围内。
pub(crate) fn point_request(rect: Rect, label: Option<String>, seconds: Option<u32>) -> Result<Request, AgentError> {
    use crate::app::pointer::{DEFAULT_SECONDS, MAX_LABEL_CHARS, MAX_SECONDS};
    let invalid = |message: String| AgentError::new(ErrorCode::InvalidArgument, message);
    if rect.w == 0 || rect.h == 0 {
        return Err(invalid("rect 的宽和高必须为正整数".into()));
    }
    let seconds = seconds.unwrap_or(DEFAULT_SECONDS);
    if !(1..=MAX_SECONDS).contains(&seconds) {
        return Err(invalid(format!("seconds 需要在 1 到 {MAX_SECONDS} 之间")));
    }
    let label = label
        .map(|text| text.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|text| !text.is_empty());
    if label
        .as_ref()
        .is_some_and(|text| text.chars().count() > MAX_LABEL_CHARS)
    {
        return Err(invalid(format!("label 最多 {MAX_LABEL_CHARS} 个字符")));
    }
    Ok(Request::Point { rect, label, seconds })
}

fn make_absolute(path: &mut PathBuf) -> Result<(), AgentError> {
    *path = std::path::absolute(&*path).map_err(|e| AgentError::new(ErrorCode::InvalidArgument, e.to_string()))?;
    Ok(())
}
