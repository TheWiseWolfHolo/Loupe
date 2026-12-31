// SPDX-License-Identifier: GPL-3.0-only
//! 仅在显式导入、启用或删除时写盘。配置中不存连接密钥和地址。
use super::*;
use std::sync::{LazyLock, RwLock};

const MAX_PROFILES: usize = 40;
static PROFILES: LazyLock<RwLock<Result<Vec<Entry>, String>>> = LazyLock::new(|| RwLock::new(load()));

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    pub spec: Spec,
    binding: Option<[u8; 32]>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Task {
    Ocr,
    Translate,
    TranslateImage,
    Formula,
    Document,
    Paragraphs,
    LocalText,
}

impl Task {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Ocr => "云端识字",
            Self::Translate => "文字翻译",
            Self::TranslateImage => "看图直译",
            Self::Formula => "公式",
            Self::Document => "文档",
            Self::Paragraphs => "原位翻译",
            Self::LocalText => "本地文字",
        }
    }
    pub(super) fn job(kind: JobKind) -> Self {
        match kind {
            JobKind::Ocr => Self::Ocr,
            JobKind::Translate => Self::Translate,
            JobKind::TranslateImage => Self::TranslateImage,
            JobKind::Formula | JobKind::FormulaOmml => Self::Formula,
            JobKind::Document => Self::Document,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Spec {
    pub version: u8,
    pub name: String,
    pub task: Task,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<Http>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    steps: Vec<Step>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Step {
    TrimLines,
    DropEmpty,
    JoinLines,
    UniqueLines,
    NormalizeSpaces,
    RemoveLineBreaks,
}

impl Spec {
    pub fn local(&self, src: &str) -> Result<String, String> {
        if self.task != Task::LocalText {
            return Err("请使用对应的截图或翻译命令".into());
        }
        let mut out = src.to_owned();
        for step in &self.steps {
            out = match step {
                Step::TrimLines => out.lines().map(str::trim).collect::<Vec<_>>().join("\n"),
                Step::DropEmpty => out
                    .lines()
                    .filter(|l| !l.trim().is_empty())
                    .collect::<Vec<_>>()
                    .join("\n"),
                Step::JoinLines => out.lines().collect::<Vec<_>>().join(" "),
                Step::RemoveLineBreaks => out.lines().collect::<String>(),
                Step::UniqueLines => {
                    let mut seen = std::collections::HashSet::new();
                    out.lines().filter(|&s| seen.insert(s)).collect::<Vec<_>>().join("\n")
                }
                Step::NormalizeSpaces => out
                    .lines()
                    .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
                    .collect::<Vec<_>>()
                    .join("\n"),
            };
        }
        if out.is_empty() {
            return Err("处理后没有文字，已保留剪贴板".into());
        }
        Ok(out)
    }

    fn validate(&self) -> Result<(), String> {
        if self.version != 1
            || self.name.trim().is_empty()
            || self.name.chars().count() > 40
            || self
                .name
                .chars()
                .any(|c| c.is_control() || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
        {
            return Err("需要版本 1 和有效的模板名称".into());
        }
        match (&self.request, self.task) {
            (None, Task::LocalText) if (1..=12).contains(&self.steps.len()) => Ok(()),
            (Some(_), Task::LocalText) => Err("本地模板不能包含网络请求".into()),
            (Some(req), task) if self.steps.is_empty() => req.validate(task),
            _ => Err("请检查模板任务和处理步骤".into()),
        }
    }
}

impl Entry {
    pub fn enabled(&self) -> bool {
        self.binding.is_some()
    }
}

fn path() -> std::path::PathBuf {
    crate::settings::Config::config_dir().join("adapters.json")
}

fn load() -> Result<Vec<Entry>, String> {
    let file = path();
    match std::fs::metadata(&file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Ok(m) if m.len() <= 3 * 1024 * 1024 => {}
        _ => return Err("协议列表不可读或过大，已保留原文件".into()),
    }
    let entries: Vec<Entry> = serde_json::from_slice(&std::fs::read(file).map_err(|e| e.to_string())?)
        .map_err(|_| "协议列表损坏，已保留原文件")?;
    if entries.len() > MAX_PROFILES {
        return Err("协议数量超限".into());
    }
    for e in &entries {
        e.spec.validate()?;
    }
    Ok(entries)
}

pub(crate) fn entries() -> Result<Vec<Entry>, String> {
    PROFILES.read().map_err(|_| "协议列表不可用")?.clone()
}

fn update(change: impl FnOnce(&mut Vec<Entry>) -> Result<(), String>) -> Result<(), String> {
    let mut lock = PROFILES.write().map_err(|_| "协议列表不可用")?;
    let mut next = lock.clone()?;
    change(&mut next)?;
    let bytes = serde_json::to_vec(&next).map_err(|e| e.to_string())?;
    if bytes.len() > 3 * 1024 * 1024 {
        return Err("协议列表超过大小限制".into());
    }
    let file = path();
    std::fs::create_dir_all(file.parent().ok_or("配置目录不可用")?).map_err(|e| e.to_string())?;
    crate::output::atomic::write_atomic(&file, &bytes)?;
    *lock = Ok(next);
    Ok(())
}

pub(crate) fn import(text: &str) -> Result<(), String> {
    if text.len() > 64 * 1024 {
        return Err("模板超过 64 KiB".into());
    }
    let spec: Spec =
        serde_json::from_str(text).map_err(|e| format!("请检查 JSON 模板的第 {} 行第 {} 列", e.line(), e.column()))?;
    spec.validate()?;
    update(|list| {
        if list.len() >= MAX_PROFILES {
            return Err("已达到模板数量上限".into());
        }
        if list.iter().any(|e| e.spec.name == spec.name) {
            return Err("同名模板已存在，原模板未改动".into());
        }
        list.push(Entry { spec, binding: None });
        Ok(())
    })
}

pub(crate) fn remove(index: usize) -> Result<(), String> {
    update(|list| {
        if index >= list.len() {
            return Err("模板不存在".into());
        }
        list.remove(index);
        Ok(())
    })
}

fn identity(cfg: &TranslateConfig) -> [u8; 32] {
    Sha256::digest(format!("{}\n{}", cfg.format.label(), cfg.effective_base_url()).as_bytes()).into()
}

pub(crate) fn endpoint(spec: &Spec, cfg: &TranslateConfig) -> Result<String, String> {
    let req = spec.request.as_ref().ok_or("本地模板无需设置连接")?;
    if !cfg.enabled() {
        return Err("请先在设置的模型页配置连接和模型".into());
    }
    let base = cfg.effective_base_url();
    if base.contains(['#', '?', '\\']) {
        return Err("连接地址不能含查询参数、片段或反斜杠".into());
    }
    let url = format!("{base}{}", req.path);
    let target = crate::update::post::parse_url(&url).ok_or("连接地址无效")?;
    if !target.secure && !matches!(target.host.as_str(), "127.0.0.1" | "localhost" | "::1") {
        return Err("远程协议只接受 HTTPS 地址".into());
    }
    Ok(url)
}

pub(crate) fn toggle(index: usize, cfg: &TranslateConfig) -> Result<(), String> {
    update(|list| {
        let entry = list.get(index).ok_or("模板不存在")?;
        let activate = !entry.enabled();
        let task = entry.spec.task;
        if activate {
            endpoint(&entry.spec, cfg)?;
        }
        for (i, e) in list.iter_mut().enumerate().filter(|(_, e)| e.spec.task == task) {
            e.binding = (i == index && activate).then(|| identity(cfg));
        }
        Ok(())
    })
}

pub(super) fn selected(task: Task, cfg: Option<&TranslateConfig>) -> Result<Option<Spec>, String> {
    let lock = PROFILES.read().map_err(|_| "协议列表不可用")?;
    let list = lock.as_ref().map_err(Clone::clone)?;
    let Some(entry) = list.iter().find(|e| e.spec.task == task && e.enabled()) else {
        return Ok(None);
    };
    if cfg.map(identity) != entry.binding {
        return Err("连接已变化，请重新选择协议，未发送内容".into());
    }
    Ok(Some(entry.spec.clone()))
}
