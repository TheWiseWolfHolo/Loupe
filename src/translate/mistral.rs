// SPDX-License-Identifier: GPL-3.0-only
//! Mistral OCR 接口（`POST {base}/ocr`）与超长 PNG 分片辅助。

use serde_json::{Value, json};

use super::{CloudOcrConfig, Request};

/// 云端识字 / 看图直译单张图片的最大高度（像素）。超过此高度按竖向切片并带重叠发送。
pub const MAX_CHUNK_HEIGHT: u32 = 3200;

/// 相邻竖向切片的重叠高度（像素），防止跨边界的文字行被腰斩。
pub const CHUNK_OVERLAP: u32 = 120;

/// 按 Mistral OCR 协议构造请求体。
/// 注意：`document.image_url` 是纯字符串 `data:image/png;base64,...`，不是嵌套对象。
pub fn build_request(cfg: &CloudOcrConfig, key: &str, png: &[u8]) -> Request {
    let base = cfg.effective_mistral_base_url();
    let model = cfg.effective_mistral_model();
    let b64 = crate::output::encode_base64(png);
    Request {
        url: format!("{base}/ocr"),
        headers: vec![("Authorization", format!("Bearer {key}"))],
        body: json!({
            "model": model,
            "document": {
                "type": "image_url",
                "image_url": format!("data:image/png;base64,{b64}"),
            },
            "include_image_base64": false,
        }),
    }
}

/// 从 Mistral OCR 响应里提取 `pages[].markdown` 并用空行拼接。
pub fn parse_response(body: &Value) -> Option<String> {
    let pages = body["pages"].as_array()?;
    let parts: Vec<&str> = pages
        .iter()
        .filter_map(|p| p["markdown"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

fn error_detail(body: &Value) -> Option<String> {
    body["error"]["message"]
        .as_str()
        .or_else(|| body["error"].as_str())
        .or_else(|| body["message"].as_str())
        .or_else(|| body["detail"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// 调用 Mistral OCR 识别单张 PNG 图像。会阻塞到接口返回，调用方应放在后台线程。
pub fn run(cfg: &CloudOcrConfig, png: &[u8]) -> Result<String, String> {
    run_cancellable(cfg, png, || false)
}

/// 可协作取消的 Mistral OCR 请求（请求前、收到响应后检查取消信号，避免旧代次结果落入缓存）。
pub fn run_cancellable(
    cfg: &CloudOcrConfig,
    png: &[u8],
    mut is_cancelled: impl FnMut() -> bool,
) -> Result<String, String> {
    if is_cancelled() {
        return Err("已取消".into());
    }
    let key = cfg.mistral_key();
    if key.is_empty() {
        return Err("还没有填 Mistral OCR 的密钥（也可设置环境变量 LOUPE_OCR_KEY）".into());
    }
    let cache_key = super::build_cache_key(
        "mistral_ocr",
        "mistral",
        cfg.effective_mistral_model(),
        cfg.effective_mistral_base_url(),
        "",
        "",
        png,
    );
    if let Some(hit) = super::cache_get(&cache_key) {
        return Ok(hit);
    }
    let request = build_request(cfg, &key, png);
    let headers: Vec<(&str, &str)> = request.headers.iter().map(|(n, v)| (*n, v.as_str())).collect();
    let body = serde_json::to_vec(&request.body).map_err(|e| format!("序列化 Mistral OCR 请求失败：{e}"))?;
    if is_cancelled() {
        return Err("已取消".into());
    }
    let (status, raw) = crate::update::post::post_json(&request.url, &headers, &body)?;
    if is_cancelled() {
        return Err("已取消".into());
    }
    let parsed: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    if !(200..300).contains(&status) {
        let detail = error_detail(&parsed).unwrap_or_else(|| String::from_utf8_lossy(&raw).chars().take(200).collect());
        return Err(format!("Mistral OCR 返回 HTTP {status}：{detail}"));
    }
    let text = parse_response(&parsed).ok_or_else(|| match error_detail(&parsed) {
        Some(detail) => format!("Mistral OCR 报错：{detail}"),
        None => "Mistral OCR 没有识别到文字".into(),
    })?;
    super::cache_put(cache_key, text.clone());
    Ok(text)
}

/// 若 PNG 高度超过 `max_chunk_h`，切成带 120px 重叠的竖向 PNG 分片，避免超长截图触发接口尺寸上限。
/// 若图片未超限、参数无效或解码失败，原样返回单片。
pub fn split_tall_png_chunks(png: &[u8], max_chunk_h: u32) -> Vec<Vec<u8>> {
    if max_chunk_h == 0 {
        return vec![png.to_vec()];
    }
    let Ok(pixmap) = tiny_skia::Pixmap::decode_png(png) else {
        return vec![png.to_vec()];
    };
    let (w, h) = (pixmap.width(), pixmap.height());
    if w == 0 || h <= max_chunk_h {
        return vec![png.to_vec()];
    }

    let overlap = CHUNK_OVERLAP.min(max_chunk_h / 2);
    let step = (max_chunk_h - overlap).max(1);
    let row_bytes = (w as usize) * 4;
    let src = pixmap.data();
    let mut chunks = Vec::new();
    let mut y = 0u32;

    loop {
        let chunk_h = (h - y).min(max_chunk_h);
        let Some(mut slice) = tiny_skia::Pixmap::new(w, chunk_h) else {
            return vec![png.to_vec()];
        };
        let start = (y as usize) * row_bytes;
        let end = ((y + chunk_h) as usize) * row_bytes;
        slice.data_mut().copy_from_slice(&src[start..end]);
        let Ok(encoded) = slice.encode_png() else {
            return vec![png.to_vec()];
        };
        chunks.push(encoded);
        if y + chunk_h >= h {
            break;
        }
        y += step;
    }

    if chunks.is_empty() { vec![png.to_vec()] } else { chunks }
}
