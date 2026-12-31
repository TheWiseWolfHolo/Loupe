// SPDX-License-Identifier: GPL-3.0-only
//! 控件树查询。COM 对象只在工作线程持有，按层批量读取缓存属性。

use std::collections::VecDeque;
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::json;
use windows::Win32::Foundation::POINT;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::UI::Accessibility::{
    AutomationElementMode_Full, CUIAutomation8, IUIAutomation2, IUIAutomationCacheRequest, IUIAutomationCondition,
    IUIAutomationElement, TreeScope_Children, TreeScope_Element, UIA_BoundingRectanglePropertyId,
    UIA_ControlTypePropertyId, UIA_IsEnabledPropertyId, UIA_LocalizedControlTypePropertyId, UIA_NamePropertyId,
};

use super::{AgentError, AgentResult, ErrorCode, Rect, UiTarget, ops};

const TIMEOUT: Duration = Duration::from_secs(3);
const MAX_NODES: usize = 500;

pub(super) fn read(target: UiTarget, depth: u8) -> AgentResult {
    static ACTIVE: Mutex<()> = Mutex::new(());
    let deadline = Instant::now() + TIMEOUT;
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let result = match ACTIVE.try_lock() {
            Ok(_active) => walk(target, depth, deadline),
            Err(_) => Err(AgentError::new(ErrorCode::Busy, "上一条 UIA 查询仍在等待目标窗口")),
        };
        let _ = tx.send(result);
    });
    match rx.recv_timeout(TIMEOUT) {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => Err(timeout()),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(AgentError::new(ErrorCode::Internal, "UIA 查询线程提前退出")),
    }
}

fn timeout() -> AgentError {
    AgentError::new(ErrorCode::Timeout, "UIA 控件树查询超过 3 秒")
}

fn uia_failure(e: windows::core::Error) -> AgentError {
    AgentError::new(ErrorCode::UiaFailed, format!("UIA 查询失败：{e}"))
}

struct Apartment;

impl Apartment {
    fn initialize() -> Result<Self, AgentError> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .map_err(uia_failure)?;
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

struct Automation {
    uia: IUIAutomation2,
    cache: IUIAutomationCacheRequest,
    condition: IUIAutomationCondition,
}

impl Automation {
    fn new() -> Result<Self, windows::core::Error> {
        unsafe {
            let uia = CoCreateInstance::<_, IUIAutomation2>(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
            uia.SetConnectionTimeout(1500)?;
            uia.SetTransactionTimeout(1500)?;
            let condition = uia.CreateTrueCondition()?;
            let cache = uia.CreateCacheRequest()?;
            cache.SetTreeScope(TreeScope_Element)?;
            cache.SetAutomationElementMode(AutomationElementMode_Full)?;
            cache.SetTreeFilter(&condition)?;
            for property in [
                UIA_NamePropertyId,
                UIA_ControlTypePropertyId,
                UIA_LocalizedControlTypePropertyId,
                UIA_BoundingRectanglePropertyId,
                UIA_IsEnabledPropertyId,
            ] {
                cache.AddProperty(property)?;
            }
            Ok(Self { uia, cache, condition })
        }
    }

    fn root(&self, target: UiTarget) -> Result<IUIAutomationElement, AgentError> {
        unsafe {
            match target {
                UiTarget::Window(selector) => self
                    .uia
                    .ElementFromHandleBuildCache(ops::resolve_window(&selector)?, &self.cache),
                UiTarget::Point(x, y) => self.uia.ElementFromPointBuildCache(POINT { x, y }, &self.cache),
            }
        }
        .map_err(uia_failure)
    }
}

#[derive(Serialize)]
struct Node {
    id: usize,
    parent: Option<usize>,
    depth: u8,
    role: Option<String>,
    control_type: Option<i32>,
    name: Option<String>,
    rect: Option<Rect>,
    enabled: Option<bool>,
}

impl Node {
    fn from_cache(element: &IUIAutomationElement, id: usize, parent: Option<usize>, depth: u8) -> Self {
        unsafe {
            Self {
                id,
                parent,
                depth,
                role: element.CachedLocalizedControlType().ok().map(|v| v.to_string()),
                control_type: element.CachedControlType().ok().map(|v| v.0),
                name: element.CachedName().ok().map(|v| v.to_string()),
                rect: element.CachedBoundingRectangle().ok().map(|rc| Rect {
                    x: rc.left,
                    y: rc.top,
                    w: rc.right.saturating_sub(rc.left).max(0) as u32,
                    h: rc.bottom.saturating_sub(rc.top).max(0) as u32,
                }),
                enabled: element.CachedIsEnabled().ok().map(|v| v.as_bool()),
            }
        }
    }
}

fn walk(target: UiTarget, depth_limit: u8, deadline: Instant) -> AgentResult {
    let _apartment = Apartment::initialize()?;
    let engine = Automation::new().map_err(uia_failure)?;
    let root = engine.root(target)?;
    let mut pending = VecDeque::from([(root, None, 0)]);
    let mut nodes = Vec::new();
    let mut truncated = false;
    while let Some((el, parent, depth)) = pending.pop_front() {
        if Instant::now() >= deadline {
            return Err(timeout());
        }
        let id = nodes.len();
        nodes.push(Node::from_cache(&el, id, parent, depth));
        if depth == depth_limit {
            continue;
        }
        let room = (MAX_NODES - nodes.len() - pending.len()) as i32;
        if room == 0 {
            truncated = true;
            continue;
        }
        let children = unsafe { el.FindAllBuildCache(TreeScope_Children, &engine.condition, &engine.cache) }
            .map_err(uia_failure)?;
        let len = unsafe { children.Length() }.map_err(uia_failure)?;
        truncated |= len > room;
        for index in 0..len.min(room) {
            let child = unsafe { children.GetElement(index) }.map_err(uia_failure)?;
            pending.push_back((child, Some(id), depth + 1));
        }
    }
    Ok(json!({"nodes": nodes, "truncated": truncated}))
}
