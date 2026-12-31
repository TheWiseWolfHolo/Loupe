// SPDX-License-Identifier: GPL-3.0-only
//! 在导出副本中排序或略去误点。原始会话、手工编辑过的导出文件均不覆盖。
use super::*;
use crate::app::popmenu::{Item, popup};
use crate::theme::Palette;

pub(super) fn choose_session(owner: HWND, palette: &'static Palette) -> Result<Option<SessionLog>, String> {
    let root = crate::steps::sessions_root();
    let mut recent: Vec<(u64, bool, PathBuf)> = Vec::new();
    if root.is_dir() {
        for entry in std::fs::read_dir(&root).map_err(|e| e.to_string())?.flatten() {
            if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let name = entry.file_name();
            let Some(time) = name
                .to_str()
                .and_then(|s| s.split_once('-'))
                .and_then(|(n, _)| n.parse::<u64>().ok())
            else {
                continue;
            };
            let path = entry.path();
            if path.join("steps.json").is_file() {
                recent.push((time, false, path.clone()));
            }
            // 同时扫描会话子目录下的整理副本（`整理-<stamp>`）
            if let Ok(sub_rd) = std::fs::read_dir(&path) {
                for sub in sub_rd.flatten() {
                    if !sub.file_type().is_ok_and(|t| t.is_dir()) {
                        continue;
                    }
                    let sub_name = sub.file_name();
                    let Some(copy_ns) = sub_name
                        .to_str()
                        .and_then(|s| s.strip_prefix("整理-"))
                        .and_then(|n| n.parse::<u128>().ok())
                    else {
                        continue;
                    };
                    let sub_path = sub.path();
                    if sub_path.join("steps.json").is_file() {
                        recent.push(((copy_ns.min(u64::MAX as u128)) as u64, true, sub_path));
                    }
                }
            }
        }
    }
    recent.sort_unstable_by_key(|e| std::cmp::Reverse(e.0));
    if recent.is_empty() {
        return Err("没有可找回的步骤记录".into());
    }
    let mut page = 0usize;
    loop {
        let mut items = Vec::new();
        if page > 0 {
            items.push(Item::new(1, "上一页"));
        }
        for (i, (ns, is_copy, _)) in recent.iter().enumerate().skip(page * 10).take(10) {
            let when = crate::output::history::local_timestamp(ns / 1_000_000);
            let label = if *is_copy {
                format!("{when} · 整理副本")
            } else {
                when
            };
            items.push(Item::owned(100 + i, label));
        }
        if (page + 1) * 10 < recent.len() {
            items.push(Item::new(2, "下一页"));
        }
        match popup(owner, items, palette) {
            Some(1) => page = page.saturating_sub(1),
            Some(2) => page += 1,
            Some(id) if id >= 100 && id - 100 < recent.len() => {
                return SessionLog::recover(recent[id - 100].2.clone()).map(Some);
            }
            _ => return Ok(None),
        }
    }
}

impl StepSession {
    pub(super) fn organize(&mut self, owner: HWND, palette: &'static Palette) -> Result<(), String> {
        let Some(log) = self.log.as_ref() else { return Ok(()) };
        if log.steps.is_empty() {
            return Err("没有可整理的步骤".into());
        }
        let mut steps = log.steps.clone();
        let mut page = 0usize;
        let mut changed = false;
        loop {
            page = page.min((steps.len() - 1) / 10);
            let mut items = vec![Item::new(1, "保存整理副本"), Item::new(2, "恢复全部原始步骤")];
            for (idx, step) in steps.iter().enumerate().skip(page * 10).take(10) {
                let title = step
                    .control_name
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&step.window_title);
                let short = title.chars().filter(|c| !c.is_control()).take(36).collect::<String>();
                items.push(Item::owned(100 + idx, format!("{}. {}…", idx + 1, short)));
            }
            if page != 0 {
                items.push(Item::new(3, "上一页"));
            }
            if steps.len() > (page + 1) * 10 {
                items.push(Item::new(4, "下一页"));
            }
            let idx = match popup(owner, items, palette) {
                Some(1) if changed => break,
                Some(2) => {
                    steps = self.original.as_ref().unwrap_or(log).steps.clone();
                    changed = true;
                    page = 0;
                    continue;
                }
                Some(3) => {
                    page = page.saturating_sub(1);
                    continue;
                }
                Some(4) => {
                    page += 1;
                    continue;
                }
                Some(i) if i >= 100 && i - 100 < steps.len() => i - 100,
                _ => return Ok(()),
            };
            let mut choices = vec![Item::new(1, "定位原始截图")];
            if idx > 0 {
                choices.push(Item::new(2, "上移一步"));
            }
            if idx + 1 < steps.len() {
                choices.push(Item::new(3, "下移一步"));
            }
            if steps.len() > 1 {
                choices.push(Item::new(4, "从副本中移除"));
            }
            match popup(owner, choices, palette) {
                Some(1) => {
                    crate::output::quick::reveal_in_explorer(&steps[idx].image_path);
                    continue;
                }
                Some(2) => {
                    steps.swap(idx - 1, idx);
                    page = (idx - 1) / 10;
                }
                Some(3) => {
                    steps.swap(idx, idx + 1);
                    page = (idx + 1) / 10;
                }
                Some(4) => {
                    steps.remove(idx);
                }
                _ => continue,
            }
            changed = true;
        }
        let base = self.original.get_or_insert_with(|| log.clone());
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let directory = base.directory.join(format!("整理-{stamp}"));
        std::fs::create_dir(&directory).map_err(|e| format!("无法建立整理目录。{e}"))?;
        for (i, step) in steps.iter_mut().enumerate() {
            step.number = i + 1;
        }
        let next = SessionLog { directory, steps };
        next.checkpoint()?;
        self.count = next.steps.len();
        self.log = Some(next);
        self.export_in_background(owner, ExportTask::Markdown);
        Ok(())
    }
}
