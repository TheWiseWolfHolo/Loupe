// SPDX-License-Identifier: GPL-3.0-only
use super::*;

/// 一次请求：地址、额外请求头、JSON 请求体。
#[derive(Debug, PartialEq)]
pub struct Request {
    pub url: String,
    pub headers: Vec<(&'static str, String)>,
    pub body: Value,
}

/// 交给模型的一件事。文本翻译只发文字；公式、文档、云端识字与看图直译发选区 PNG 图片。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Job {
    Translate(String),
    /// 把图里的公式写成 LaTeX（PNG 字节）。
    Formula(Vec<u8>),
    /// 把图里的公式识别为 LaTeX 后转为 Word / WPS 原生可编辑 OMML XML（PNG 字节）。
    FormulaOmml(Vec<u8>),
    /// 把图里的文档转成 Markdown，表格和公式一并保留（PNG 字节）。
    Document(Vec<u8>),
    /// 云端识字：按配置走 Mistral OCR 或视觉模型提取文字（PNG 字节）。
    Ocr(Vec<u8>),
    /// 看图直译：一次视觉模型调用直接把图里文字译成目标语言（PNG 字节）。
    TranslateImage(Vec<u8>),
}

impl Job {
    /// 任务类别。
    pub fn kind(&self) -> JobKind {
        match self {
            Job::Translate(_) => JobKind::Translate,
            Job::Formula(_) => JobKind::Formula,
            Job::FormulaOmml(_) => JobKind::FormulaOmml,
            Job::Document(_) => JobKind::Document,
            Job::Ocr(_) => JobKind::Ocr,
            Job::TranslateImage(_) => JobKind::TranslateImage,
        }
    }

    /// 进度胶囊展示的简短中文文案。
    pub fn progress_label(&self) -> &'static str {
        self.kind().progress_label()
    }

    /// 用户消息里的文字部分。
    pub(super) fn prompt(&self) -> &str {
        match self {
            Job::Translate(text) => text,
            Job::Formula(_) | Job::FormulaOmml(_) => "识别这张图里的公式。",
            Job::Document(_) => "转写这张图里的文档。",
            Job::Ocr(_) => "识别这张图里的全部文字。",
            Job::TranslateImage(_) => "识别并翻译这张图里的文字。",
        }
    }

    pub(super) fn image(&self) -> Option<String> {
        match self {
            Job::Translate(_) => None,
            Job::Formula(png)
            | Job::FormulaOmml(png)
            | Job::Document(png)
            | Job::Ocr(png)
            | Job::TranslateImage(png) => Some(crate::output::encode_base64(png)),
        }
    }

    pub(super) fn cache_mode(&self) -> &'static str {
        match self {
            Job::Translate(_) => "translate",
            Job::Formula(_) => "formula",
            Job::FormulaOmml(_) => "formula_omml",
            Job::Document(_) => "document",
            Job::Ocr(_) => "ocr",
            Job::TranslateImage(_) => "translate_image",
        }
    }

    pub(super) fn payload_bytes(&self) -> &[u8] {
        match self {
            Job::Translate(text) => text.as_bytes(),
            Job::Formula(png)
            | Job::FormulaOmml(png)
            | Job::Document(png)
            | Job::Ocr(png)
            | Job::TranslateImage(png) => png.as_slice(),
        }
    }
}

/// 按接口格式拼出请求。
pub fn build_request(cfg: &TranslateConfig, key: &str, job: &Job) -> Request {
    let system = cfg.effective_system(job);
    build_request_parts(cfg, key, &system, job.prompt(), job.image().as_deref())
}

pub(super) fn build_request_parts(
    cfg: &TranslateConfig,
    key: &str,
    system: &str,
    text: &str,
    image: Option<&str>,
) -> Request {
    let base = cfg.effective_base_url();
    let model = cfg.model.trim();
    match cfg.format {
        ApiFormat::OpenaiChat => Request {
            url: format!("{base}/chat/completions"),
            headers: vec![("Authorization", format!("Bearer {key}"))],
            body: json!({
                "model": model,
                "messages": [
                    {"role": "system", "content": system},
                    {"role": "user", "content": match image {
                        None => json!(text),
                        Some(b64) => json!([
                            {"type": "text", "text": text},
                            {"type": "image_url", "image_url": {"url": format!("data:image/png;base64,{b64}")}},
                        ]),
                    }},
                ],
            }),
        },
        ApiFormat::OpenaiResponses => Request {
            url: format!("{base}/responses"),
            headers: vec![("Authorization", format!("Bearer {key}"))],
            body: json!({
                "model": model,
                "instructions": system,
                "input": match image {
                    None => json!(text),
                    Some(b64) => json!([{"role": "user", "content": [
                        {"type": "input_text", "text": text},
                        {"type": "input_image", "image_url": format!("data:image/png;base64,{b64}")},
                    ]}]),
                },
            }),
        },
        ApiFormat::Gemini => {
            let mut parts = vec![json!({"text": text})];
            if let Some(b64) = image {
                parts.push(json!({"inlineData": {"mimeType": "image/png", "data": b64}}));
            }
            Request {
                url: format!("{base}/models/{model}:generateContent"),
                headers: vec![("x-goog-api-key", key.to_string())],
                body: json!({
                    "systemInstruction": {"parts": [{"text": system}]},
                    "contents": [{"role": "user", "parts": parts}],
                }),
            }
        }
        ApiFormat::Claude => Request {
            url: format!("{base}/messages"),
            headers: vec![
                ("x-api-key", key.to_string()),
                ("anthropic-version", "2023-06-01".to_string()),
            ],
            body: json!({
                "model": model,
                "max_tokens": 8192,
                "system": system,
                "messages": [{"role": "user", "content": match image {
                    None => json!(text),
                    Some(b64) => json!([
                        {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": b64}},
                        {"type": "text", "text": text},
                    ]),
                }}],
            }),
        },
    }
}

pub(super) fn joined(parts: impl Iterator<Item = Option<String>>) -> Option<String> {
    let text: String = parts.flatten().collect();
    (!text.trim().is_empty()).then(|| text.trim().to_string())
}

pub(super) fn text_of(v: &Value) -> Option<String> {
    v.as_str().map(str::to_string)
}

/// 从响应里取出译文。
pub fn parse_response(format: ApiFormat, body: &Value) -> Option<String> {
    match format {
        ApiFormat::OpenaiChat => {
            let content = &body["choices"][0]["message"]["content"];
            // 有的网关按内容块数组返回
            match content.as_array() {
                Some(blocks) => joined(blocks.iter().map(|b| text_of(&b["text"]))),
                None => joined(std::iter::once(text_of(content))),
            }
        }
        ApiFormat::OpenaiResponses => text_of(&body["output_text"])
            .filter(|t| !t.trim().is_empty())
            .or_else(|| {
                joined(
                    body["output"]
                        .as_array()?
                        .iter()
                        .filter(|item| item["type"] == "message")
                        .flat_map(|item| item["content"].as_array().into_iter().flatten())
                        .filter(|part| part["type"] == "output_text")
                        .map(|part| text_of(&part["text"])),
                )
            }),
        ApiFormat::Gemini => joined(
            body["candidates"][0]["content"]["parts"]
                .as_array()?
                .iter()
                // 思考过程不算译文
                .filter(|part| part["thought"] != true)
                .map(|part| text_of(&part["text"])),
        ),
        ApiFormat::Claude => joined(
            body["content"]
                .as_array()?
                .iter()
                .filter(|block| block["type"] == "text")
                .map(|block| text_of(&block["text"])),
        ),
    }
}

/// 接口返回的错误说明（四种格式都把它放在 `error.message`，个别网关放在 `message`）。
pub(super) fn error_message(body: &Value) -> Option<String> {
    text_of(&body["error"]["message"])
        .or_else(|| text_of(&body["error"]))
        .or_else(|| text_of(&body["message"]))
}

/// 翻译一段文字。
#[cfg(test)]
pub fn translate(cfg: &TranslateConfig, text: &str) -> Result<String, String> {
    run(cfg, &Job::Translate(text.to_string()))
}

pub(super) fn send_request_with_thinking(
    cfg: &TranslateConfig,
    request: &Request,
    mut is_cancelled: impl FnMut() -> bool,
) -> Result<String, String> {
    let headers: Vec<(&str, &str)> = request.headers.iter().map(|(n, v)| (*n, v.as_str())).collect();
    let variants = thinking_variants(cfg.format, cfg.dialect, cfg.thinking);
    let mut attempt = (0, Vec::new());
    for (idx, patch) in variants.iter().enumerate() {
        if is_cancelled() {
            return Err("已取消".into());
        }
        let mut body = request.body.clone();
        merge(&mut body, patch);
        let body = serde_json::to_vec(&body).map_err(|e| e.to_string())?;
        attempt = crate::update::post::post_json(&request.url, &headers, &body)?;
        if is_cancelled() {
            return Err("已取消".into());
        }
        // 仅在 HTTP 400/422 且错误指向思考/推理参数或未知/不支持字段时才换下一种写法；
        // 上下文超长、图片非法、限流、鉴权等业务错误换写法毫无意义，避免额外消耗配额与延迟。
        if !matches!(attempt.0, 400 | 422) || idx + 1 == variants.len() || !looks_like_thinking_param_error(&attempt.1)
        {
            break;
        }
    }
    let (status, raw) = attempt;
    let parsed: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    if !(200..300).contains(&status) {
        let detail =
            error_message(&parsed).unwrap_or_else(|| String::from_utf8_lossy(&raw).chars().take(200).collect());
        return Err(format!("接口返回 HTTP {status}：{detail}"));
    }
    parse_response(cfg.format, &parsed).ok_or_else(|| match error_message(&parsed) {
        Some(detail) => format!("接口报错：{detail}"),
        None => "接口的回复里没有内容，请检查接口格式是否选对".into(),
    })
}

fn looks_like_thinking_param_error(raw: &[u8]) -> bool {
    let parsed: Value = serde_json::from_slice(raw).unwrap_or(Value::Null);
    let msg = error_message(&parsed)
        .unwrap_or_else(|| String::from_utf8_lossy(raw).into_owned())
        .to_ascii_lowercase();
    if msg.contains("context length")
        || msg.contains("maximum context")
        || msg.contains("invalid image")
        || msg.contains("image_url")
        || msg.contains("quota")
        || msg.contains("billing")
        || msg.contains("rate limit")
    {
        return false;
    }
    msg.is_empty()
        || [
            "thinking",
            "reasoning",
            "budget",
            "effort",
            "output_config",
            "extra_body",
            "unsupported",
            "unknown",
            "unrecognized",
            "unexpected",
            "additional properties",
            "extra inputs",
            "invalid parameter",
            "invalid_request",
            "not allowed",
            "not permitted",
            "invalid field",
        ]
        .iter()
        .any(|kw| msg.contains(kw))
}
