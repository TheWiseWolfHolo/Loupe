// SPDX-License-Identifier: GPL-3.0-only
//! AI 翻译与云端识字：把识别出的文字或选区图片发给用户自己配置的大模型或 Mistral OCR 接口。
//! 默认关闭，填了接口模型或 Mistral 密钥才可用，只在用户主动触发时联网。
//!
//! 支持四种大模型接口格式：OpenAI Chat Completions、OpenAI Responses、Gemini、Claude，
//! 以及专用的 Mistral OCR 接口。

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub(crate) mod adapters;
mod jobs;
pub mod mistral;
mod paragraphs;
mod requests;
pub use jobs::*;
pub use paragraphs::*;
pub use requests::*;
mod thinking;
pub use mistral::split_tall_png_chunks;
use thinking::merge;
pub use thinking::{Dialect, Thinking, thinking_variants};

/// 文本翻译内置默认系统提示词（支持 `{target}` 占位符）。
pub const DEFAULT_TRANSLATE_PROMPT: &str = "你是翻译引擎。把用户给出的文字翻译成{target}。只输出译文，保留原有的换行、段落和 Markdown 结构（标题、列表、表格、代码块）；代码、网址、数字和专有名词原样保留；原文已经是{target}的部分不用改动。不要解释，不要加引号。";

/// 看图直译内置默认系统提示词（支持 `{target}` 占位符）。
pub const DEFAULT_VISION_TRANSLATE_PROMPT: &str = "你是看图翻译引擎。直接识别图片里的全部文字并翻译成{target}。按图片中的阅读顺序只输出译文，保留段落、列表、表格与代码块结构；代码、网址、数字和专有名词原样保留；原文已经是{target}的部分不用改动。不要输出原文，不要解释，不要加引号。";

/// 云端识字内置默认系统提示词。
pub const DEFAULT_OCR_PROMPT: &str = "你是文字识别引擎。准确提取图片中的全部文字并按阅读顺序原样输出，保留原有的换行与段落结构；不要翻译，不要补充图里没有的内容，不要解释，不要加代码块围栏。";

/// 公式识别内置默认系统提示词。
pub const DEFAULT_FORMULA_PROMPT: &str = "你是公式识别引擎。把图片里的数学公式转写成 LaTeX。只输出 LaTeX 源码，不要加 $ 或 \\[ \\] 定界符，不要代码块围栏，不要解释；有多条公式时每条一行。";

const DEFAULT_DOCUMENT_PROMPT: &str = "你是文档识别引擎。把图片里的内容原样转写成 Markdown：保留标题层级、列表和段落，表格用 Markdown 表格，公式用 $...$ 或 $$...$$ 包住的 LaTeX，代码用代码块。只输出转写结果，不要翻译，不要补充图里没有的内容，不要解释。";

/// Mistral OCR 默认接口地址。
pub const DEFAULT_MISTRAL_BASE_URL: &str = "https://api.mistral.ai/v1";

/// Mistral OCR 默认模型名。
pub const DEFAULT_MISTRAL_MODEL: &str = "mistral-ocr-latest";

/// 接口格式。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiFormat {
    /// `POST {base}/chat/completions`
    #[default]
    OpenaiChat,
    /// `POST {base}/responses`
    OpenaiResponses,
    /// `POST {base}/models/{model}:generateContent`
    Gemini,
    /// `POST {base}/messages`
    Claude,
}

impl ApiFormat {
    pub const ALL: [ApiFormat; 4] = [Self::OpenaiChat, Self::OpenaiResponses, Self::Gemini, Self::Claude];

    pub const fn label(self) -> &'static str {
        match self {
            Self::OpenaiChat => "OpenAI Chat",
            Self::OpenaiResponses => "OpenAI Responses",
            Self::Gemini => "Gemini",
            Self::Claude => "Claude",
        }
    }

    /// 没填接口地址时用的官方地址。
    pub const fn default_base(self) -> &'static str {
        match self {
            Self::OpenaiChat | Self::OpenaiResponses => "https://api.openai.com/v1",
            Self::Gemini => "https://generativelanguage.googleapis.com/v1beta",
            Self::Claude => "https://api.anthropic.com/v1",
        }
    }
}

/// 识字默认引擎。默认走本地离线识别，零联网。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloudOcrEngine {
    #[default]
    Local,
    VisionLlm,
    MistralOcr,
}

impl CloudOcrEngine {
    pub const ALL: [CloudOcrEngine; 3] = [Self::Local, Self::VisionLlm, Self::MistralOcr];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Local => "本地离线",
            Self::VisionLlm => "视觉模型",
            Self::MistralOcr => "Mistral OCR",
        }
    }
}

/// `config.toml` 的 `[cloud_ocr]` 段。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CloudOcrConfig {
    pub engine: CloudOcrEngine,
    /// Mistral OCR 接口地址，到版本号为止（留空用 `https://api.mistral.ai/v1`）。
    pub mistral_base_url: String,
    /// Mistral OCR 模型名（留空用 `mistral-ocr-latest`）。
    pub mistral_model: String,
    /// Mistral OCR 密钥。留空时读环境变量 `LOUPE_OCR_KEY`。
    pub mistral_api_key: String,
}

impl CloudOcrConfig {
    const fn const_default() -> Self {
        Self {
            engine: CloudOcrEngine::Local,
            mistral_base_url: String::new(),
            mistral_model: String::new(),
            mistral_api_key: String::new(),
        }
    }

    /// 实际请求的 Mistral 接口基地址（已去掉末尾 `/`）。
    pub fn effective_mistral_base_url(&self) -> &str {
        let base = self.mistral_base_url.trim().trim_end_matches('/');
        if base.is_empty() {
            DEFAULT_MISTRAL_BASE_URL
        } else {
            base
        }
    }

    /// 实际请求的 Mistral 模型名。
    pub fn effective_mistral_model(&self) -> &str {
        let model = self.mistral_model.trim();
        if model.is_empty() { DEFAULT_MISTRAL_MODEL } else { model }
    }

    /// 优先取配置里的密钥，留空时回退环境变量 `LOUPE_OCR_KEY`。
    pub fn mistral_key(&self) -> String {
        let key = self.mistral_api_key.trim();
        if key.is_empty() {
            std::env::var("LOUPE_OCR_KEY").unwrap_or_default().trim().to_string()
        } else {
            key.to_string()
        }
    }

    /// Mistral OCR 是否已配置密钥和有效模型名。
    pub fn mistral_configured(&self) -> bool {
        !self.mistral_key().is_empty() && !self.effective_mistral_model().is_empty()
    }
}

/// `config.toml` 的 `[translate]` 段。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TranslateConfig {
    pub format: ApiFormat,
    /// 接口地址，到版本号为止（如 `https://api.openai.com/v1`）。留空用官方地址。
    pub base_url: String,
    pub model: String,
    /// 接口密钥。留空时读环境变量 `LOUPE_TRANSLATE_KEY`。
    pub api_key: String,
    /// 译文语言，直接写进提示词（如「简体中文」「English」）。
    pub target: String,
    /// 原文已是目标语言时的回退目标语言（默认空串表示自动回退；填 `"none"` 关闭回退）。
    #[serde(default)]
    pub fallback_target_lang: String,
    /// 思考强度，默认关闭。
    pub thinking: Thinking,
    /// 思考参数的写法，默认按接口格式自动挑。
    pub dialect: Dialect,
    /// 翻译方式：`false` 先本地识字再译文本（默认），`true` 直接把截图发给视觉模型一次译出。
    pub vision_translate: bool,
    /// 自定义文本翻译提示词（留空用默认，支持 `{target}`）。
    pub translate_prompt: String,
    /// 自定义看图直译提示词（留空用默认，支持 `{target}`）。
    pub vision_translate_prompt: String,
    /// 自定义云端识字提示词（留空用默认）。
    pub ocr_prompt: String,
    /// 自定义公式识别提示词（留空用默认）。
    pub formula_prompt: String,
}

impl Default for TranslateConfig {
    fn default() -> Self {
        Self {
            format: ApiFormat::OpenaiChat,
            base_url: String::new(),
            model: String::new(),
            api_key: String::new(),
            target: "简体中文".into(),
            fallback_target_lang: String::new(),
            thinking: Thinking::Off,
            dialect: Dialect::Auto,
            vision_translate: false,
            translate_prompt: String::new(),
            vision_translate_prompt: String::new(),
            ocr_prompt: String::new(),
            formula_prompt: String::new(),
        }
    }
}

impl TranslateConfig {
    /// 填了模型才算启用；地址可以留空用官方的。
    pub fn enabled(&self) -> bool {
        !self.model.trim().is_empty()
    }

    fn effective_target(&self) -> &str {
        let target = self.target.trim();
        if target.is_empty() { "简体中文" } else { target }
    }

    fn effective_base_url(&self) -> &str {
        let base = self.base_url.trim().trim_end_matches('/');
        if base.is_empty() {
            self.format.default_base()
        } else {
            base
        }
    }

    /// 构造任务实际使用的系统提示词：用户自定义非空时优先，否则回退内置默认，并替换 `{target}`。
    /// 文本翻译任务会结合 `fallback_target_lang` 自动避开「原文已是目标语言」的情况。
    pub fn effective_system(&self, job: &Job) -> String {
        let target_owned = match job {
            Job::Translate(text) => resolve_effective_target_lang(text, self),
            _ => self.effective_target().to_string(),
        };
        let (custom, fallback) = match job {
            Job::Translate(_) => (self.translate_prompt.as_str(), DEFAULT_TRANSLATE_PROMPT),
            Job::TranslateImage(_) => (self.vision_translate_prompt.as_str(), DEFAULT_VISION_TRANSLATE_PROMPT),
            Job::Ocr(_) => (self.ocr_prompt.as_str(), DEFAULT_OCR_PROMPT),
            Job::Formula(_) | Job::FormulaOmml(_) => (self.formula_prompt.as_str(), DEFAULT_FORMULA_PROMPT),
            Job::Document(_) => ("", DEFAULT_DOCUMENT_PROMPT),
        };
        let template = custom.trim();
        let template = if template.is_empty() { fallback } else { template };
        template.replace("{target}", &target_owned)
    }

    fn key(&self) -> String {
        let key = self.api_key.trim();
        if key.is_empty() {
            std::env::var("LOUPE_TRANSLATE_KEY")
                .unwrap_or_default()
                .trim()
                .to_string()
        } else {
            key.to_string()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LangClass {
    Chinese,
    English,
    Japanese,
    Korean,
    Other,
}

fn detect_dominant_lang(text: &str) -> LangClass {
    let mut han = 0usize;
    let mut kana = 0usize;
    let mut hangul = 0usize;
    let mut ascii_latin = 0usize;
    let mut ext_latin = 0usize;
    let mut other_alpha = 0usize;

    for c in text.chars() {
        let cp = c as u32;
        if matches!(cp, 0x3040..=0x309F | 0x30A0..=0x30FF | 0x31F0..=0x31FF) {
            kana += 1;
        } else if matches!(cp, 0xAC00..=0xD7AF | 0x1100..=0x11FF | 0x3130..=0x318F) {
            hangul += 1;
        } else if matches!(cp, 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF) {
            han += 1;
        } else if c.is_ascii_alphabetic() {
            ascii_latin += 1;
        } else if matches!(cp, 0x00C0..=0x024F | 0x1E00..=0x1EFF) {
            ext_latin += 1;
        } else if c.is_alphabetic() {
            other_alpha += 1;
        }
    }

    let total = han + kana + hangul + ascii_latin + ext_latin + other_alpha;
    if total == 0 {
        return LangClass::Other;
    }
    if kana > 0 && (kana + han) * 100 >= total * 45 {
        return LangClass::Japanese;
    }
    if hangul * 100 >= total * 30 {
        return LangClass::Korean;
    }
    if kana == 0 && hangul == 0 && han * 100 >= total * 45 {
        return LangClass::Chinese;
    }
    // 带变音符的扩展拉丁字母（法/德/西/葡/越等）不误判为英语，避免主目标 English 时被自动回退翻成中文
    if ext_latin > 0 {
        return LangClass::Other;
    }
    if (han == 0 && kana == 0 && hangul == 0 && ascii_latin * 100 >= total * 70) || ascii_latin * 100 >= total * 80 {
        let words: Vec<&str> = text
            .split(|c: char| !c.is_ascii_alphabetic())
            .filter(|w| !w.is_empty())
            .collect();
        // 纯 ASCII 拉丁文本若出现常见非英语拉丁语虚词且不含英语核心词，归为 Other 防止误判为英语；
        // 保留普通英文 UI 短句、命令与专名（如 "Please restart Windows Explorer"）的英语判定。
        if has_non_english_latin_cue(&words) && !has_english_cue(&words) {
            return LangClass::Other;
        }
        return LangClass::English;
    }
    LangClass::Other
}

fn has_english_cue(words: &[&str]) -> bool {
    const EN_CUES: [&str; 42] = [
        "the", "and", "that", "have", "for", "not", "with", "you", "this", "but", "his", "from", "they", "say", "she",
        "will", "one", "all", "would", "there", "their", "what", "about", "which", "when", "make", "can", "like",
        "time", "just", "know", "take", "into", "your", "some", "could", "them", "other", "than", "then", "are", "is",
    ];
    words.iter().any(|w| EN_CUES.iter().any(|c| w.eq_ignore_ascii_case(c)))
}

fn has_non_english_latin_cue(words: &[&str]) -> bool {
    const NON_EN_CUES: [&str; 36] = [
        "bonjour", "merci", "avec", "pour", "dans", "tout", "monde", "une", "les", "des", "est", "sont", "hola",
        "gracias", "para", "como", "esta", "estas", "pero", "donde", "porque", "der", "die", "das", "und", "nicht",
        "ein", "eine", "mit", "ist", "sind", "dengan", "yang", "tidak", "adalah", "untuk",
    ];
    words
        .iter()
        .any(|w| NON_EN_CUES.iter().any(|c| w.eq_ignore_ascii_case(c)))
}

fn classify_target_lang(target: &str) -> LangClass {
    let trimmed = target.trim();
    let lower = trimmed.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "zh" | "zh-cn" | "zh_cn" | "zh-hans" | "zh-tw" | "zh-hk" | "zh-hant" | "chinese"
    ) || trimmed.contains("中文")
        || trimmed.contains("汉语")
        || trimmed.contains("漢語")
        || trimmed.contains("國語")
    {
        return LangClass::Chinese;
    }
    if matches!(lower.as_str(), "en" | "en-us" | "en-gb" | "english")
        || trimmed.contains("英文")
        || trimmed.contains("英语")
        || trimmed.contains("英語")
    {
        return LangClass::English;
    }
    if matches!(lower.as_str(), "ja" | "jp" | "japanese")
        || trimmed.contains("日文")
        || trimmed.contains("日语")
        || trimmed.contains("日本語")
    {
        return LangClass::Japanese;
    }
    if matches!(lower.as_str(), "ko" | "kr" | "korean")
        || trimmed.contains("韩文")
        || trimmed.contains("韩语")
        || trimmed.contains("한국어")
    {
        return LangClass::Korean;
    }
    LangClass::Other
}

/// 根据待译文本的主导语种与配置决定实际目标语言：
/// - 若 `fallback_target_lang` 为 `"none"`（不区分大小写），关闭自动回退，始终使用主目标语言；
/// - 若原文主体已是主目标语言（例如主目标中文且原文汉字占比高且不含假名/谚文，或主目标英文且原文主体为拉丁字母），
///   自动切到 `fallback_target_lang`（留空时主目标中文默认回退 `"en"`，其余默认回退 `"zh-CN"`）。
pub fn resolve_effective_target_lang(text: &str, cfg: &TranslateConfig) -> String {
    let primary = cfg.effective_target();
    let fallback_raw = cfg.fallback_target_lang.trim();
    if fallback_raw.eq_ignore_ascii_case("none") {
        return primary.to_string();
    }

    let detected = detect_dominant_lang(text);
    let target_class = classify_target_lang(primary);
    if detected != LangClass::Other && detected == target_class {
        if !fallback_raw.is_empty() {
            return fallback_raw.to_string();
        }
        return if target_class == LangClass::Chinese {
            "en".to_string()
        } else {
            "zh-CN".to_string()
        };
    }
    primary.to_string()
}

// ============================================================================
// 进程内线程安全有界 LRU 翻译缓存（上限 64 条，SHA-256 隔离全部上下文参数）
// ============================================================================

const TRANSLATE_CACHE_CAPACITY: usize = 64;

struct TranslationLruCache {
    capacity: usize,
    entries: VecDeque<([u8; 32], String)>,
}

impl TranslationLruCache {
    const fn new(capacity: usize) -> Self {
        Self {
            capacity,
            entries: VecDeque::new(),
        }
    }

    fn get(&mut self, key: &[u8; 32]) -> Option<String> {
        let pos = self.entries.iter().position(|(k, _)| k == key)?;
        let (k, v) = self.entries.remove(pos)?;
        let out = v.clone();
        self.entries.push_back((k, v));
        Some(out)
    }

    fn put(&mut self, key: [u8; 32], value: String) {
        if self.capacity == 0 {
            return;
        }
        if let Some(pos) = self.entries.iter().position(|(k, _)| *k == key) {
            self.entries.remove(pos);
        }
        while self.entries.len() >= self.capacity {
            self.entries.pop_front();
        }
        self.entries.push_back((key, value));
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    fn clear(&mut self) {
        self.entries.clear();
    }
}

static TRANSLATE_CACHE: Mutex<TranslationLruCache> = Mutex::new(TranslationLruCache::new(TRANSLATE_CACHE_CAPACITY));

pub(super) fn build_cache_key(
    mode: &str,
    format: &str,
    model: &str,
    base_url: &str,
    effective_target: &str,
    custom_prompt: &str,
    payload: &[u8],
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    for field in [
        mode.as_bytes(),
        format.as_bytes(),
        model.trim().as_bytes(),
        base_url.trim().trim_end_matches('/').as_bytes(),
        effective_target.trim().as_bytes(),
        custom_prompt.trim().as_bytes(),
        payload,
    ] {
        hasher.update((field.len() as u64).to_le_bytes());
        hasher.update(field);
    }
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

pub(super) fn cache_get(key: &[u8; 32]) -> Option<String> {
    TRANSLATE_CACHE.lock().ok()?.get(key)
}

pub(super) fn cache_put(key: [u8; 32], value: String) {
    if let Ok(mut cache) = TRANSLATE_CACHE.lock() {
        cache.put(key, value);
    }
}

#[cfg(test)]
pub(crate) fn clear_translate_cache() {
    if let Ok(mut cache) = TRANSLATE_CACHE.lock() {
        cache.clear();
    }
}

fn job_cache_key(cfg: &TranslateConfig, job: &Job) -> [u8; 32] {
    let eff_target = match job {
        Job::Translate(text) => resolve_effective_target_lang(text, cfg),
        Job::TranslateImage(_) => cfg.effective_target().to_string(),
        _ => String::new(),
    };
    let custom_prompt = cfg.effective_system(job);
    build_cache_key(
        job.cache_mode(),
        cfg.format.label(),
        cfg.model.trim(),
        cfg.effective_base_url(),
        &eff_target,
        &custom_prompt,
        job.payload_bytes(),
    )
}

fn run_single(cfg: &TranslateConfig, job: &Job, generation: Option<u64>) -> Result<String, String> {
    if generation.is_some_and(|g| !is_active(g)) {
        return Err("已取消".into());
    }
    if !cfg.enabled() {
        return Err("还没有配置翻译接口：在设置的「模型」里填上模型".into());
    }
    let key = cfg.key();
    if key.is_empty() {
        return Err("还没有填翻译接口的密钥".into());
    }
    let cache_key = job_cache_key(cfg, job);
    if let Some(hit) = cache_get(&cache_key) {
        return Ok(hit);
    }
    let request = build_request(cfg, &key, job);
    let reply = send_request_with_thinking(cfg, &request, || generation.is_some_and(|g| !is_active(g)))?;
    if generation.is_some_and(|g| !is_active(g)) {
        return Err("已取消".into());
    }
    cache_put(cache_key, reply.clone());
    Ok(reply)
}

fn join_chunks(parts: Vec<String>, empty_msg: &str) -> Result<String, String> {
    let non_empty: Vec<String> = parts
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if non_empty.is_empty() {
        return Err(empty_msg.into());
    }
    let mut merged = non_empty[0].clone();
    for next in &non_empty[1..] {
        let prev_lines: Vec<&str> = merged.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        let next_raw: Vec<&str> = next.lines().collect();
        let next_trimmed: Vec<(usize, &str)> = next_raw
            .iter()
            .enumerate()
            .filter_map(|(i, l)| {
                let t = l.trim();
                (!t.is_empty()).then_some((i, t))
            })
            .collect();
        let max_k = prev_lines.len().min(next_trimmed.len()).min(6);
        let mut overlap = 0usize;
        for k in (1..=max_k).rev() {
            let tail = &prev_lines[prev_lines.len() - k..];
            // 单行去重仅对较长实体行（>= 24 字符）生效，防止交界处两条真实的短重复状态（如「已签收」）被吞掉。
            if k == 1 && tail[0].chars().count() < 24 {
                continue;
            }
            let head_ok = tail.iter().zip(&next_trimmed[..k]).all(|(a, (_, b))| a == b);
            if head_ok {
                overlap = k;
                break;
            }
        }
        let body_owned: String;
        let body = if overlap == 0 {
            next.as_str()
        } else if overlap >= next_trimmed.len() {
            ""
        } else {
            let start_line = next_trimmed[overlap].0;
            body_owned = next_raw[start_line..].join("\n");
            body_owned.trim()
        };
        if !body.is_empty() {
            merged.push_str("\n\n");
            merged.push_str(body);
        }
    }
    Ok(merged)
}

fn run_mistral_chunks(cloud: &CloudOcrConfig, png: &[u8], generation: Option<u64>) -> Result<String, String> {
    let chunks = split_tall_png_chunks(png, mistral::MAX_CHUNK_HEIGHT);
    let mut parts = Vec::with_capacity(chunks.len());
    for chunk in &chunks {
        if let Some(g) = generation
            && !is_active(g)
        {
            return Err("已取消".into());
        }
        parts.push(mistral::run_cancellable(cloud, chunk, || {
            generation.is_some_and(|g| !is_active(g))
        })?);
    }
    join_chunks(parts, "Mistral OCR 没有识别到文字")
}

/// 执行云端 OCR：
/// - `MistralOcr` 严格走 Mistral OCR 分片接口；
/// - `VisionLlm` 严格走视觉模型 `Job::Ocr`；
/// - `Local` 下被显式触发云端 OCR（例如操作条里的「云端 OCR」快捷按钮）时，优先走已配置的 Mistral OCR，其次回退视觉模型。
pub fn run_ocr(cloud: &CloudOcrConfig, translate: Option<&TranslateConfig>, png: &[u8]) -> Result<String, String> {
    run_ocr_for_gen(cloud, translate, png, None)
}

fn run_ocr_for_gen(
    cloud: &CloudOcrConfig,
    translate: Option<&TranslateConfig>,
    png: &[u8],
    generation: Option<u64>,
) -> Result<String, String> {
    match cloud.engine {
        CloudOcrEngine::MistralOcr => {
            if cloud.mistral_configured() {
                run_mistral_chunks(cloud, png, generation)
            } else {
                Err("还没有填 Mistral OCR 的密钥（也可设置环境变量 LOUPE_OCR_KEY）".into())
            }
        }
        CloudOcrEngine::VisionLlm => {
            if let Some(cfg) = translate.filter(|c| c.enabled()) {
                run_for_gen(cfg, &Job::Ocr(png.to_vec()), generation)
            } else {
                Err("还没有配置视觉模型接口：在设置的「模型」里填上模型".into())
            }
        }
        CloudOcrEngine::Local => {
            if cloud.mistral_configured() {
                run_mistral_chunks(cloud, png, generation)
            } else if let Some(cfg) = translate.filter(|c| c.enabled()) {
                run_for_gen(cfg, &Job::Ocr(png.to_vec()), generation)
            } else {
                Err("还没有配置云端 OCR 接口：在设置的「模型」里填上模型或 Mistral 密钥".into())
            }
        }
    }
}

/// 执行一件事。会阻塞到接口返回，调用方放在后台线程里。
/// `Job::Ocr` 与 `Job::TranslateImage` 对超长图片自动按 3200px 分片发送并拼接结果。
pub fn run(cfg: &TranslateConfig, job: &Job) -> Result<String, String> {
    run_for_gen(cfg, job, None)
}

fn run_for_gen(cfg: &TranslateConfig, job: &Job, generation: Option<u64>) -> Result<String, String> {
    match job {
        Job::Ocr(png) => {
            let chunks = split_tall_png_chunks(png, mistral::MAX_CHUNK_HEIGHT);
            if chunks.len() == 1 {
                return run_single(cfg, job, generation);
            }
            let mut parts = Vec::with_capacity(chunks.len());
            for chunk in chunks {
                if let Some(g) = generation
                    && !is_active(g)
                {
                    return Err("已取消".into());
                }
                parts.push(run_single(cfg, &Job::Ocr(chunk), generation)?);
            }
            join_chunks(parts, "接口的回复里没有内容，请检查接口格式是否选对")
        }
        Job::TranslateImage(png) => {
            let chunks = split_tall_png_chunks(png, mistral::MAX_CHUNK_HEIGHT);
            if chunks.len() == 1 {
                return run_single(cfg, job, generation);
            }
            let mut parts = Vec::with_capacity(chunks.len());
            for chunk in chunks {
                if let Some(g) = generation
                    && !is_active(g)
                {
                    return Err("已取消".into());
                }
                parts.push(run_single(cfg, &Job::TranslateImage(chunk), generation)?);
            }
            join_chunks(parts, "接口的回复里没有内容，请检查接口格式是否选对")
        }
        Job::FormulaOmml(png) => {
            let latex = run_single(cfg, &Job::Formula(png.clone()), generation)?;
            if let Some(g) = generation
                && !is_active(g)
            {
                return Err("已取消".into());
            }
            Ok(crate::ocr::omml::latex_to_omml(&latex))
        }
        _ => run_single(cfg, job, generation),
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod cancel_retry_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    fn start_retry_server(
        status: &'static str,
        reply: &'static str,
        on_first_request: impl FnOnce() + Send + 'static,
    ) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://127.0.0.1:{}/v1", listener.local_addr().unwrap().port());
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_bg = Arc::clone(&hits);
        std::thread::spawn(move || {
            let mut hook = Some(on_first_request);
            // 最多等待 2 次连接，若取消逻辑失效则会接到第 2 次重试请求
            let _ = listener.set_nonblocking(false);
            for _ in 0..2 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut raw = Vec::new();
                let mut buf = [0u8; 4096];
                while let Ok(n) = stream.read(&mut buf) {
                    raw.extend_from_slice(&buf[..n]);
                    if let Some(at) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&raw[..at]).to_ascii_lowercase();
                        let want = head
                            .lines()
                            .find_map(|l| {
                                l.strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                            })
                            .unwrap_or(0);
                        if raw.len() >= at + 4 + want {
                            break;
                        }
                    }
                    if n == 0 {
                        break;
                    }
                }
                hits_bg.fetch_add(1, Ordering::AcqRel);
                if let Some(f) = hook.take() {
                    f();
                }
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                );
            }
        });
        (base, hits)
    }

    #[test]
    fn thinking_retry_loop_aborts_when_generation_cancelled() {
        let _guard = crate::ocr::select::OCR_GLOBAL_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        clear_translate_cache();

        let generation = next_gen();
        let (base, hits) = start_retry_server(
            "400 Bad Request",
            r#"{"error":{"message":"Unsupported value: 'none'"}}"#,
            || {
                let _ = cancel_current();
            },
        );
        let cfg = TranslateConfig {
            format: ApiFormat::OpenaiChat,
            base_url: base,
            model: "cancel-retry-model".into(),
            api_key: "sk-cancel-gen".into(),
            target: "English".into(),
            thinking: Thinking::Off,
            dialect: Dialect::Auto,
            ..Default::default()
        };

        let err = run_for_gen(&cfg, &Job::Translate("取消重试测试-代次".into()), Some(generation))
            .expect_err("取消后必须立即中断思考参数回退重试");
        assert_eq!(err, "已取消");
        assert_eq!(
            hits.load(Ordering::Acquire),
            1,
            "取消后不得继续发出后续思考参数重试请求"
        );
    }

    #[test]
    fn translate_paragraphs_retry_loop_aborts_when_cancel_flag_set() {
        clear_translate_cache();

        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = Arc::clone(&cancel);
        let (base, hits) = start_retry_server(
            "422 Unprocessable Entity",
            r#"{"error":{"message":"Unsupported reasoning_effort"}}"#,
            move || {
                cancel_bg.store(true, Ordering::Release);
            },
        );
        let cfg = TranslateConfig {
            format: ApiFormat::OpenaiChat,
            base_url: base,
            model: "cancel-batch-model".into(),
            api_key: "sk-cancel-flag".into(),
            target: "简体中文".into(),
            thinking: Thinking::Off,
            dialect: Dialect::Auto,
            ..Default::default()
        };
        let paragraphs = vec![(0usize, "Hello cancellation retry test".to_string())];

        let err = translate_paragraphs(&paragraphs, &cfg, &cancel).expect_err("置位取消后必须中止后续重试");
        assert_eq!(err, "已取消");
        assert_eq!(hits.load(Ordering::Acquire), 1, "置位取消后不得再发第 2 次 HTTP 重试");
    }
}
