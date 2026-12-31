// SPDX-License-Identifier: GPL-3.0-only
//! 记录本机鼠标点击和对应的窗口画面。

pub(crate) mod bar;
pub(crate) mod export;
mod hook;
pub(crate) mod worker;

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    Back,
    Forward,
    Manual,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Step {
    pub number: usize,
    pub timestamp_ms: u64,
    pub button: MouseButton,
    pub point: [i32; 2],
    pub window_title: String,
    pub process_name: String,
    pub control_name: Option<String>,
    pub control_role: Option<String>,
    pub image_path: PathBuf,
    pub image_origin: [i32; 2],
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionLog {
    pub directory: PathBuf,
    pub steps: Vec<Step>,
}

pub(crate) fn sessions_root() -> PathBuf {
    std::env::temp_dir().join("loupe").join("steps")
}

impl SessionLog {
    /// 原始截图只从受控会话目录内按安全文件名读取，清单里的任意绝对路径不用于文件操作。
    /// 同时兼容原始会话（`<root>/<session>`）与整理副本（`<root>/<session>/整理-*`）。
    pub(crate) fn recover(directory: PathBuf) -> Result<Self, String> {
        let root = sessions_root();
        let is_root_child = directory.parent() == Some(root.as_path());
        let is_organized_copy = !is_root_child
            && directory
                .parent()
                .and_then(|p| p.parent())
                .is_some_and(|gp| gp == root.as_path());
        if (!is_root_child && !is_organized_copy) || !directory.symlink_metadata().is_ok_and(|m| m.file_type().is_dir())
        {
            return Err("步骤目录无效".into());
        }
        let image_dir = if is_organized_copy {
            directory.parent().ok_or_else(|| "步骤目录无效".to_string())?
        } else {
            directory.as_path()
        };
        let file = directory.join("steps.json");
        if !file
            .symlink_metadata()
            .is_ok_and(|m| m.file_type().is_file() && m.len() <= 16 * 1024 * 1024)
        {
            return Err("步骤清单超出限制或不可读".into());
        }
        let mut log: Self = serde_json::from_slice(&std::fs::read(file).map_err(|e| e.to_string())?)
            .map_err(|_| "步骤清单损坏，已保留原文件")?;
        if log.steps.is_empty() {
            return Err("没有已完成的步骤".into());
        }
        for (i, step) in log.steps.iter_mut().enumerate() {
            step.number = i + 1;
            let safe_name = step
                .image_path
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|n| is_safe_step_png(n))
                .map(str::to_string)
                .unwrap_or_else(|| format!("step-{:04}.png", step.number));
            step.image_path = image_dir.join(safe_name);
            if !step
                .image_path
                .symlink_metadata()
                .is_ok_and(|m| m.file_type().is_file())
            {
                return Err(format!("找不到第 {} 步的原图，原会话已保留", step.number));
            }
        }
        log.directory = directory;
        Ok(log)
    }

    pub(crate) fn checkpoint(&self) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(self).map_err(|e| format!("编码步骤清单失败（{e}）"))?;
        crate::output::write_atomic(&self.directory.join("steps.json"), &bytes)
    }
}

fn is_safe_step_png(name: &str) -> bool {
    let Some(stem) = name.strip_prefix("step-").and_then(|s| s.strip_suffix(".png")) else {
        return false;
    };
    !stem.is_empty() && stem.len() <= 8 && stem.bytes().all(|b| b.is_ascii_digit())
}
