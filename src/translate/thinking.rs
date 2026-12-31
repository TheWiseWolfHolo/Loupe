// SPDX-License-Identifier: GPL-3.0-only
//! 思考强度怎么写进请求。各家各代模型的字段都不一样，这里把「强度」和「写法」分开：
//! 强度由用户选，写法默认按接口格式自动挑，也可以手动指定。
//! 接口不认某种写法（HTTP 400 / 422）就换下一种，最后一种总是什么都不加。

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::ApiFormat;

/// 思考强度。翻译不需要长思考，默认关掉；`Auto` 表示不传任何思考参数，用模型自己的默认值。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Thinking {
    #[default]
    Off,
    Minimal,
    Low,
    Medium,
    High,
    Auto,
}

impl Thinking {
    pub const ALL: [Thinking; 6] = [
        Self::Off,
        Self::Minimal,
        Self::Low,
        Self::Medium,
        Self::High,
        Self::Auto,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "关闭",
            Self::Minimal => "最低",
            Self::Low => "低",
            Self::Medium => "中",
            Self::High => "高",
            Self::Auto => "模型默认",
        }
    }
}

/// 思考参数的写法。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Dialect {
    /// 按接口格式挑最常见的写法，不行再换。
    #[default]
    Auto,
    /// 不写任何思考字段。
    None,
    /// `reasoning_effort`
    OpenaiEffort,
    /// `reasoning.effort`
    OpenaiResponses,
    /// `reasoning`（OpenRouter）
    Openrouter,
    /// `thinking.budget_tokens`
    AnthropicBudget,
    /// `thinking` 自适应 + `output_config.effort`
    AnthropicAdaptive,
    /// `thinkingConfig.thinkingBudget`
    GeminiBudget,
    /// `thinkingConfig.thinkingLevel`
    GeminiLevel,
}

impl Dialect {
    pub const ALL: [Dialect; 9] = [
        Self::Auto,
        Self::None,
        Self::OpenaiEffort,
        Self::OpenaiResponses,
        Self::Openrouter,
        Self::AnthropicBudget,
        Self::AnthropicAdaptive,
        Self::GeminiBudget,
        Self::GeminiLevel,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Auto => "自动",
            Self::None => "不写思考字段",
            Self::OpenaiEffort => "OpenAI reasoning_effort",
            Self::OpenaiResponses => "OpenAI Responses reasoning.effort",
            Self::Openrouter => "OpenRouter reasoning",
            Self::AnthropicBudget => "Anthropic thinking.budget_tokens",
            Self::AnthropicAdaptive => "Anthropic adaptive + effort",
            Self::GeminiBudget => "Gemini thinkingBudget",
            Self::GeminiLevel => "Gemini thinkingLevel",
        }
    }
}

/// 档位词：从用户选的强度往下排。「关闭」和「最低」在不认 `none` / `minimal` 的模型上退到它支持的最低一档。
fn efforts(level: Thinking) -> &'static [&'static str] {
    match level {
        Thinking::Off => &["none", "minimal", "low"],
        Thinking::Minimal => &["minimal", "low"],
        Thinking::Low => &["low"],
        Thinking::Medium => &["medium"],
        Thinking::High => &["high"],
        Thinking::Auto => &[],
    }
}

fn budget(level: Thinking) -> u32 {
    match level {
        Thinking::Off | Thinking::Auto => 0,
        Thinking::Minimal => 1024,
        Thinking::Low => 2048,
        Thinking::Medium => 4096,
        Thinking::High => 16000,
    }
}

/// Gemini 的思考字段：原生接口放在 `generationConfig.thinkingConfig`，
/// 经 OpenAI 兼容接口转发时放在 `extra_body.google.thinking_config`。
fn gemini(format: ApiFormat, native: &str, compat: &str, value: Value) -> Value {
    if format == ApiFormat::Gemini {
        json!({"generationConfig": {"thinkingConfig": {native: value}}})
    } else {
        json!({"extra_body": {"google": {"thinking_config": {compat: value}}}})
    }
}

fn spell(format: ApiFormat, dialect: Dialect, level: Thinking) -> Vec<Value> {
    let off = level == Thinking::Off;
    let words = efforts(level).iter();
    match dialect {
        Dialect::Auto | Dialect::None => Vec::new(),
        Dialect::OpenaiEffort => words.map(|e| json!({"reasoning_effort": e})).collect(),
        Dialect::OpenaiResponses => words.map(|e| json!({"reasoning": {"effort": e}})).collect(),
        Dialect::Openrouter => {
            let mut out: Vec<Value> = words.map(|e| json!({"reasoning": {"effort": e}})).collect();
            if off {
                out.insert(1, json!({"reasoning": {"enabled": false}}));
            }
            out
        }
        Dialect::AnthropicBudget | Dialect::AnthropicAdaptive if off => vec![json!({"thinking": {"type": "disabled"}})],
        // max_tokens 必须大于思考预算
        Dialect::AnthropicBudget => vec![json!({
            "thinking": {"type": "enabled", "budget_tokens": budget(level)},
            "max_tokens": budget(level) + 8192,
        })],
        Dialect::AnthropicAdaptive => {
            let effort = if level == Thinking::Minimal {
                "low"
            } else {
                efforts(level)[0]
            };
            vec![json!({"thinking": {"type": "adaptive"}, "output_config": {"effort": effort}})]
        }
        // 0 即关闭；Pro 系列关不掉，最少 128
        Dialect::GeminiBudget if off => [0, 128]
            .map(|b| gemini(format, "thinkingBudget", "thinking_budget", json!(b)))
            .to_vec(),
        Dialect::GeminiBudget => vec![gemini(
            format,
            "thinkingBudget",
            "thinking_budget",
            json!(budget(level)),
        )],
        Dialect::GeminiLevel => words
            .filter(|e| **e != "none")
            .map(|e| gemini(format, "thinkingLevel", "thinking_level", json!(e)))
            .collect(),
    }
}

/// 要依次尝试的请求体补丁。最后一项总是空对象（不带思考参数）。
pub fn thinking_variants(format: ApiFormat, dialect: Dialect, level: Thinking) -> Vec<Value> {
    let mut out = Vec::new();
    if level != Thinking::Auto {
        let low = matches!(level, Thinking::Off | Thinking::Minimal);
        let order: &[Dialect] = match (dialect, format) {
            (Dialect::Auto, ApiFormat::OpenaiChat) => &[Dialect::OpenaiEffort],
            (Dialect::Auto, ApiFormat::OpenaiResponses) => &[Dialect::OpenaiResponses],
            // 2.5 系列用预算，3 系列用档位；要压到最低时先试能彻底关掉的预算写法
            (Dialect::Auto, ApiFormat::Gemini) if low => &[Dialect::GeminiBudget, Dialect::GeminiLevel],
            (Dialect::Auto, ApiFormat::Gemini) => &[Dialect::GeminiLevel, Dialect::GeminiBudget],
            (Dialect::Auto, ApiFormat::Claude) => &[Dialect::AnthropicBudget, Dialect::AnthropicAdaptive],
            _ => std::slice::from_ref(&dialect),
        };
        for d in order {
            for patch in spell(format, *d, level) {
                if !out.contains(&patch) {
                    out.push(patch);
                }
            }
        }
    }
    out.push(json!({}));
    out
}

/// 把 `patch` 里的字段并进 `body`（对象递归合并，其余直接覆盖）。
pub(super) fn merge(body: &mut Value, patch: &Value) {
    match (body, patch) {
        (Value::Object(into), Value::Object(from)) => {
            for (key, value) in from {
                merge(into.entry(key.clone()).or_insert(Value::Null), value);
            }
        }
        (slot, value) => *slot = value.clone(),
    }
}
