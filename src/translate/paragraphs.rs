// SPDX-License-Identifier: GPL-3.0-only
use super::*;

/// 批量原位段落翻译：在单次请求中通过 JSON 数组翻译多个 OCR 段落并缓存结果。
/// 支持自动目标语言回退与 `cancel` 协作取消；解析优先走 JSON 数组提取，失败时安全回退按行号拆解。
pub fn translate_paragraphs(
    paragraphs: &[(usize, String)],
    cfg: &TranslateConfig,
    cancel: &AtomicBool,
) -> Result<Vec<(usize, String)>, String> {
    if paragraphs.is_empty() {
        return Ok(Vec::new());
    }
    if cancel.load(Ordering::Acquire) {
        return Err("已取消".into());
    }
    if !cfg.enabled() {
        return Err("还没有配置翻译接口：在设置的「模型」里填上模型".into());
    }
    let combined: String = paragraphs
        .iter()
        .map(|(_, t)| t.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let effective_target = resolve_effective_target_lang(&combined, cfg);
    let mut system = format!(
        "你是文档原位翻译引擎。输入是一个 JSON 数组 [{{\"id\":0,\"text\":\"...\"}}]，请把每一项的 text 翻译成{effective_target}，严格按原 id 返回等价的 JSON 数组 [{{\"id\":0,\"text\":\"译文\"}}]。只输出合法 JSON 数组，不要 Markdown 代码块，不要解释；保留专有名词、代码与数字。"
    );
    let custom = cfg.translate_prompt.trim();
    if !custom.is_empty() {
        system.push('\n');
        system.push_str(&custom.replace("{target}", &effective_target));
    }

    let payload_items: Vec<Value> = paragraphs
        .iter()
        .map(|(id, text)| json!({ "id": *id, "text": text }))
        .collect();
    let payload_json = serde_json::to_string(&payload_items).map_err(|e| format!("序列化段落失败：{e}"))?;

    if let Some(reply) = adapters::batch(cfg, &payload_json, &system, &effective_target, cancel)? {
        return parse_batch_paragraph_translations(&reply, paragraphs);
    }
    let key = cfg.key();
    if key.is_empty() {
        return Err("还没有填翻译接口的密钥".into());
    }

    let cache_key = build_cache_key(
        "batch_paragraphs",
        cfg.format.label(),
        cfg.model.trim(),
        cfg.effective_base_url(),
        &effective_target,
        &system,
        payload_json.as_bytes(),
    );
    if let Some(hit) = cache_get(&cache_key)
        && let Ok(parsed) = parse_batch_paragraph_translations(&hit, paragraphs)
    {
        return Ok(parsed);
    }

    if cancel.load(Ordering::Acquire) {
        return Err("已取消".into());
    }
    let request = build_request_parts(cfg, &key, &system, &payload_json, None);
    let raw_reply = send_request_with_thinking(cfg, &request, || cancel.load(Ordering::Acquire))?;
    if cancel.load(Ordering::Acquire) {
        return Err("已取消".into());
    }

    let translated = parse_batch_paragraph_translations(&raw_reply, paragraphs)?;
    if let Ok(normalized) = serde_json::to_string(
        &translated
            .iter()
            .map(|(id, text)| json!({ "id": *id, "text": text }))
            .collect::<Vec<_>>(),
    ) {
        cache_put(cache_key, normalized);
    }
    Ok(translated)
}

/// 健壮解析批量段落翻译响应：
/// 1) 剥离外层 Markdown 代码围栏后优先解析 `[{"id":0,"text":"..."}]`（含容错截取首尾 `[...]`）；
/// 2) 兼容 `{"items":[...]}` / `{"translations":[...]}` / `{"0":"..."}` 对象包装；
/// 3) JSON 彻底无效时优雅回退为按索引行或逐行拆分。
pub(crate) fn parse_batch_paragraph_translations(
    raw: &str,
    expected: &[(usize, String)],
) -> Result<Vec<(usize, String)>, String> {
    if expected.is_empty() {
        return Ok(Vec::new());
    }
    let cleaned = strip_code_fence(raw.trim());
    if let Some(mapped) = try_parse_json_paragraphs(cleaned, expected) {
        return Ok(mapped);
    }
    // 尝试从混杂说明文字的回复中按括号平衡提取 JSON 数组 `[...]`（正确忽略字符串内的括号与转义）
    if let Some(slice) = extract_balanced_json_array(cleaned)
        && let Some(mapped) = try_parse_json_paragraphs(slice, expected)
    {
        return Ok(mapped);
    }
    // 明显是截断或语法损坏的 JSON 输出时直接报错，禁止退回逐行映射导致花括号/字段名污染画面与缓存
    if looks_like_broken_json(cleaned) {
        return Err("批量翻译返回 JSON 格式异常，请重试".into());
    }
    // 回退：按索引前缀（`[0] ...` / `0: ...` / `0. ...`）或非空行 1:1 映射
    let lines: Vec<&str> = cleaned.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    if lines.is_empty() {
        return Err("批量翻译返回为空".into());
    }

    let mut by_id: std::collections::HashMap<usize, String> = std::collections::HashMap::new();
    let mut indexed_hits = 0usize;
    for line in &lines {
        if let Some((id, text)) = parse_indexed_line(line)
            && !text.is_empty()
        {
            by_id.insert(id, text.to_string());
            indexed_hits += 1;
        }
    }
    if indexed_hits > 0 {
        return Ok(expected
            .iter()
            .map(|(id, orig)| (*id, by_id.remove(id).unwrap_or_else(|| orig.clone())))
            .collect());
    }

    let mut out = Vec::with_capacity(expected.len());
    for (idx, (id, orig)) in expected.iter().enumerate() {
        let text = lines
            .get(idx)
            .copied()
            .filter(|s| !s.is_empty())
            .unwrap_or(orig.as_str());
        out.push((*id, text.to_string()));
    }
    Ok(out)
}

pub(super) fn strip_code_fence(s: &str) -> &str {
    if let Some(rest) = s.strip_prefix("```")
        && let Some(nl) = rest.find('\n')
    {
        let inner = rest[nl + 1..].trim();
        if let Some(stripped) = inner.strip_suffix("```") {
            return stripped.trim();
        }
    }
    s
}

/// 从可能包含前后说明文字或额外方括号的文本中提取第一个括号平衡的 JSON 数组片段。
fn extract_balanced_json_array(s: &str) -> Option<&str> {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'[' {
            let start = i;
            let mut depth = 0usize;
            let mut in_str = false;
            let mut escaped = false;
            let mut j = i;
            while j < bytes.len() {
                let b = bytes[j];
                if in_str {
                    if escaped {
                        escaped = false;
                    } else if b == b'\\' {
                        escaped = true;
                    } else if b == b'"' {
                        in_str = false;
                    }
                } else {
                    match b {
                        b'"' => in_str = true,
                        b'[' => depth += 1,
                        b']' => {
                            depth = depth.saturating_sub(1);
                            if depth == 0 {
                                let candidate = &s[start..=j];
                                if serde_json::from_str::<Value>(candidate).is_ok() {
                                    return Some(candidate);
                                }
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                j += 1;
            }
        }
        i += 1;
    }
    None
}

fn looks_like_broken_json(s: &str) -> bool {
    let t = s.trim_start();
    if t.starts_with('{') || t.starts_with("[{") || (t.starts_with('[') && t.contains("\"id\"")) {
        return true;
    }
    t.contains("\"id\":") && t.contains("\"text\":")
}

pub(super) fn try_parse_json_paragraphs(s: &str, expected: &[(usize, String)]) -> Option<Vec<(usize, String)>> {
    let val: Value = serde_json::from_str(s).ok()?;
    let mut by_id: std::collections::HashMap<usize, String> = std::collections::HashMap::new();

    if let Some(arr) = val.as_array() {
        collect_array_items(arr, expected, &mut by_id);
    } else if let Some(obj) = val.as_object() {
        if let Some(arr) = obj
            .get("items")
            .or_else(|| obj.get("translations"))
            .or_else(|| obj.get("paragraphs"))
            .and_then(Value::as_array)
        {
            collect_array_items(arr, expected, &mut by_id);
        } else {
            for (k, v) in obj {
                if let (Ok(id), Some(text)) = (k.parse::<usize>(), v.as_str()) {
                    by_id.insert(id, text.trim().to_string());
                }
            }
        }
    }

    if by_id.is_empty() {
        return None;
    }
    Some(
        expected
            .iter()
            .map(|(id, orig)| {
                let text = by_id
                    .remove(id)
                    .filter(|t| !t.is_empty())
                    .unwrap_or_else(|| orig.clone());
                (*id, text)
            })
            .collect(),
    )
}

pub(super) fn collect_array_items(
    arr: &[Value],
    expected: &[(usize, String)],
    by_id: &mut std::collections::HashMap<usize, String>,
) {
    for (idx, item) in arr.iter().enumerate() {
        if let Some(obj) = item.as_object() {
            let id = obj
                .get("id")
                .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
                .map(|n| n as usize)
                .or_else(|| expected.get(idx).map(|(eid, _)| *eid));
            let text = obj
                .get("text")
                .or_else(|| obj.get("translation"))
                .or_else(|| obj.get("translated"))
                .and_then(Value::as_str);
            if let (Some(id), Some(text)) = (id, text) {
                by_id.insert(id, text.trim().to_string());
            }
        } else if let (Some(text), Some((eid, _))) = (item.as_str(), expected.get(idx)) {
            by_id.insert(*eid, text.trim().to_string());
        }
    }
}

pub(super) fn parse_indexed_line(line: &str) -> Option<(usize, &str)> {
    if let Some(rest) = line.strip_prefix('[')
        && let Some(close) = rest.find(']')
        && let Ok(id) = rest[..close].trim().parse::<usize>()
    {
        return Some((id, rest[close + 1..].trim_start_matches([':', '：', ' ', '\t'])));
    }
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0 && digits <= 5 {
        let rest = &line[digits..];
        for sep in [": ", "：", ". ", ") "] {
            if let Some(body) = rest.strip_prefix(sep)
                && let Ok(id) = line[..digits].parse::<usize>()
            {
                return Some((id, body.trim()));
            }
        }
    }
    None
}
