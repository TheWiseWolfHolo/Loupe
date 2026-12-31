// SPDX-License-Identifier: GPL-3.0-only
use super::*;

fn cfg(format: ApiFormat, base: &str) -> TranslateConfig {
    TranslateConfig {
        format,
        base_url: base.into(),
        model: "m-1".into(),
        api_key: String::new(),
        target: "English".into(),
        thinking: Thinking::Auto,
        dialect: Dialect::Auto,
        ..Default::default()
    }
}

fn hello() -> Job {
    Job::Translate("你好".into())
}

#[test]
fn image_jobs_attach_the_picture_in_each_dialect() {
    let job = Job::Formula(vec![1, 2, 3]);
    let b64 = crate::output::encode_base64(&[1, 2, 3]);
    let url = format!("data:image/png;base64,{b64}");

    let r = build_request(&cfg(ApiFormat::OpenaiChat, ""), "k", &job);
    assert_eq!(r.body["messages"][1]["content"][1]["image_url"]["url"], url);
    assert!(r.body["messages"][0]["content"].as_str().unwrap().contains("LaTeX"));

    let r = build_request(&cfg(ApiFormat::OpenaiResponses, ""), "k", &job);
    assert_eq!(r.body["input"][0]["content"][1]["image_url"], url);

    let r = build_request(&cfg(ApiFormat::Gemini, ""), "k", &job);
    let part = &r.body["contents"][0]["parts"][1]["inlineData"];
    assert_eq!(
        (part["mimeType"].as_str(), part["data"].as_str()),
        (Some("image/png"), Some(b64.as_str()))
    );

    let r = build_request(&cfg(ApiFormat::Claude, ""), "k", &job);
    let source = &r.body["messages"][0]["content"][0]["source"];
    assert_eq!(
        (source["type"].as_str(), source["data"].as_str()),
        (Some("base64"), Some(b64.as_str()))
    );

    let doc = build_request(&cfg(ApiFormat::Claude, ""), "k", &Job::Document(vec![9]));
    assert!(doc.body["system"].as_str().unwrap().contains("Markdown"));
    // 翻译不带图片
    let plain = build_request(&cfg(ApiFormat::OpenaiChat, ""), "k", &hello());
    assert!(plain.body["messages"][1]["content"].is_string());
}

#[test]
fn each_format_builds_its_own_url_auth_and_body() {
    let r = build_request(&cfg(ApiFormat::OpenaiChat, "http://127.0.0.1:3000/v1/"), "k", &hello());
    assert_eq!(r.url, "http://127.0.0.1:3000/v1/chat/completions");
    assert_eq!(r.headers, [("Authorization", "Bearer k".to_string())]);
    assert_eq!(r.body["model"], "m-1");
    assert_eq!(r.body["messages"][1]["content"], "你好");
    assert!(r.body["messages"][0]["content"].as_str().unwrap().contains("English"));

    let r = build_request(&cfg(ApiFormat::OpenaiResponses, ""), "k", &hello());
    assert_eq!(r.url, "https://api.openai.com/v1/responses");
    assert_eq!(r.body["input"], "你好");
    assert!(r.body["instructions"].as_str().unwrap().contains("English"));

    let r = build_request(&cfg(ApiFormat::Gemini, ""), "k", &hello());
    assert_eq!(
        r.url,
        "https://generativelanguage.googleapis.com/v1beta/models/m-1:generateContent"
    );
    assert_eq!(r.headers, [("x-goog-api-key", "k".to_string())]);
    assert_eq!(r.body["contents"][0]["parts"][0]["text"], "你好");

    let r = build_request(&cfg(ApiFormat::Claude, ""), "k", &hello());
    assert_eq!(r.url, "https://api.anthropic.com/v1/messages");
    assert_eq!(r.headers[0], ("x-api-key", "k".to_string()));
    assert_eq!(r.headers[1].0, "anthropic-version");
    assert!(r.body["max_tokens"].as_u64().unwrap() > 0);
    assert_eq!(r.body["messages"][0]["content"], "你好");
}

#[test]
fn each_format_parses_its_own_reply_shape() {
    let chat = json!({"choices": [{"message": {"role": "assistant", "content": " Hello \n"}}]});
    assert_eq!(parse_response(ApiFormat::OpenaiChat, &chat).as_deref(), Some("Hello"));
    let blocks = json!({"choices": [{"message": {"content": [
        {"type": "text", "text": "He"}, {"type": "text", "text": "llo"},
    ]}}]});
    assert_eq!(parse_response(ApiFormat::OpenaiChat, &blocks).as_deref(), Some("Hello"));

    let responses = json!({"output": [
        {"type": "reasoning", "summary": []},
        {"type": "message", "content": [{"type": "output_text", "text": "Hello"}]},
    ]});
    assert_eq!(
        parse_response(ApiFormat::OpenaiResponses, &responses).as_deref(),
        Some("Hello")
    );
    assert_eq!(
        parse_response(ApiFormat::OpenaiResponses, &json!({"output_text": "Hi"})).as_deref(),
        Some("Hi")
    );

    let gemini = json!({"candidates": [{"content": {"parts": [
        {"text": "想一想", "thought": true},
        {"text": "Hel"}, {"text": "lo"},
    ]}}]});
    assert_eq!(parse_response(ApiFormat::Gemini, &gemini).as_deref(), Some("Hello"));

    let claude = json!({"content": [
        {"type": "thinking", "thinking": "…"},
        {"type": "text", "text": "Hello"},
    ]});
    assert_eq!(parse_response(ApiFormat::Claude, &claude).as_deref(), Some("Hello"));

    for format in ApiFormat::ALL {
        let failed = json!({"error": {"message": "bad key"}});
        assert_eq!(parse_response(format, &failed), None, "{format:?}");
        assert_eq!(parse_response(format, &Value::Null), None);
    }
    assert_eq!(
        error_message(&json!({"error": {"message": "bad key"}})).as_deref(),
        Some("bad key")
    );
}

#[test]
fn disabled_until_a_model_is_set_and_partial_configs_load() {
    let off = TranslateConfig::default();
    assert!(!off.enabled());
    assert!(translate(&off, "x").is_err());
    let loaded: TranslateConfig = toml::from_str("format = \"claude\"\nmodel = \"c\"").unwrap();
    assert_eq!(loaded.format, ApiFormat::Claude);
    assert!(loaded.enabled());
    assert_eq!(loaded.target, "简体中文");
}

/// 起一个本机 HTTP 服务，按顺序应答 `replies` 里的（状态行, 响应体），返回（地址, 收到的各次请求原文）。
fn serve(replies: Vec<(&'static str, &'static str)>) -> (String, std::sync::mpsc::Receiver<String>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://127.0.0.1:{}/v1", listener.local_addr().unwrap().port());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for (status, reply) in replies {
            let (mut stream, _) = listener.accept().unwrap();
            let mut raw: Vec<u8> = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let n = stream.read(&mut buf).unwrap();
                raw.extend_from_slice(&buf[..n]);
                if let Some(at) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&raw[..at]).to_ascii_lowercase();
                    let want = head
                        .lines()
                        .find_map(|l| {
                            l.strip_prefix("content-length:")
                                .map(|v| v.trim().parse::<usize>().unwrap())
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
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                reply.len()
            );
            let _ = tx.send(String::from_utf8_lossy(&raw).to_string());
        }
    });
    (base, rx)
}

fn serve_once(status: &'static str, reply: &'static str) -> (String, std::sync::mpsc::Receiver<String>) {
    serve(vec![(status, reply)])
}

#[test]
fn translates_through_a_real_http_round_trip() {
    let (base, seen) = serve_once("200 OK", r#"{"choices":[{"message":{"content":"Hello"}}]}"#);
    let mut c = cfg(ApiFormat::OpenaiChat, &base);
    c.api_key = "sk-test".into();
    assert_eq!(translate(&c, "你好").as_deref(), Ok("Hello"));
    let request = seen.recv().unwrap();
    assert!(request.starts_with("POST /v1/chat/completions "), "{request}");
    assert!(request.contains("Authorization: Bearer sk-test"));
    assert!(request.contains("你好"));

    let (base, _seen) = serve_once("401 Unauthorized", r#"{"error":{"message":"invalid key"}}"#);
    let mut c = cfg(ApiFormat::Claude, &base);
    c.api_key = "bad".into();
    let error = translate(&c, "你好").unwrap_err();
    assert!(error.contains("401") && error.contains("invalid key"), "{error}");
}

#[test]
fn thinking_defaults_to_off_and_each_dialect_has_its_own_spelling() {
    let d = TranslateConfig::default();
    assert_eq!((d.thinking, d.dialect), (Thinking::Off, Dialect::Auto));
    for format in ApiFormat::ALL {
        for dialect in Dialect::ALL {
            assert_eq!(
                thinking_variants(format, dialect, Thinking::Auto),
                [json!({})],
                "模型默认：什么都不加"
            );
            for level in Thinking::ALL {
                let v = thinking_variants(format, dialect, level);
                assert_eq!(v.last(), Some(&json!({})), "最后总能退到不带参数");
                assert_eq!(v.iter().filter(|p| **p == json!({})).count(), 1);
            }
        }
        assert_eq!(thinking_variants(format, Dialect::None, Thinking::High), [json!({})]);
    }
    let all = |format, dialect, level| thinking_variants(format, dialect, level);

    // 自动：关闭时从 none 往上退到模型支持的最低一档
    assert_eq!(
        all(ApiFormat::OpenaiChat, Dialect::Auto, Thinking::Off),
        [
            json!({"reasoning_effort": "none"}),
            json!({"reasoning_effort": "minimal"}),
            json!({"reasoning_effort": "low"}),
            json!({}),
        ]
    );
    assert_eq!(
        all(ApiFormat::OpenaiChat, Dialect::Auto, Thinking::Minimal)[0],
        json!({"reasoning_effort": "minimal"})
    );
    assert_eq!(
        all(ApiFormat::OpenaiResponses, Dialect::Auto, Thinking::High)[0],
        json!({"reasoning": {"effort": "high"}})
    );
    let gemini_off = all(ApiFormat::Gemini, Dialect::Auto, Thinking::Off);
    assert_eq!(gemini_off[0]["generationConfig"]["thinkingConfig"]["thinkingBudget"], 0);
    assert_eq!(
        gemini_off[2]["generationConfig"]["thinkingConfig"]["thinkingLevel"],
        "minimal"
    );
    assert_eq!(
        all(ApiFormat::Gemini, Dialect::Auto, Thinking::Low)[0]["generationConfig"]["thinkingConfig"]["thinkingLevel"],
        "low"
    );
    assert_eq!(
        all(ApiFormat::Claude, Dialect::Auto, Thinking::Off)[0]["thinking"]["type"],
        "disabled"
    );
    let claude = &all(ApiFormat::Claude, Dialect::Auto, Thinking::Medium)[0];
    assert!(claude["max_tokens"].as_u64() > claude["thinking"]["budget_tokens"].as_u64());

    // 手动指定写法：不管接口格式，只用这一种
    assert_eq!(
        all(ApiFormat::Claude, Dialect::OpenaiEffort, Thinking::Low),
        [json!({"reasoning_effort": "low"}), json!({})]
    );
    assert_eq!(
        all(ApiFormat::OpenaiChat, Dialect::Openrouter, Thinking::Off)[1],
        json!({"reasoning": {"enabled": false}})
    );
    assert_eq!(
        all(ApiFormat::OpenaiChat, Dialect::AnthropicAdaptive, Thinking::Minimal)[0]["output_config"]["effort"],
        "low"
    );
    // Gemini 模型挂在 OpenAI 兼容接口后面时，字段放进 extra_body
    assert_eq!(
        all(ApiFormat::OpenaiChat, Dialect::GeminiLevel, Thinking::Off)[0],
        json!({"extra_body": {"google": {"thinking_config": {"thinking_level": "minimal"}}}})
    );

    // 合并进请求体时不冲掉已有字段
    let mut body = json!({"model": "m", "generationConfig": {"temperature": 0}});
    thinking::merge(&mut body, &gemini_off[0]);
    assert_eq!(body["model"], "m");
    assert_eq!(body["generationConfig"]["temperature"], 0);
    assert_eq!(body["generationConfig"]["thinkingConfig"]["thinkingBudget"], 0);

    let loaded: TranslateConfig =
        toml::from_str("model = \"m\"\nthinking = \"minimal\"\ndialect = \"gemini_level\"").unwrap();
    assert_eq!(
        (loaded.thinking, loaded.dialect),
        (Thinking::Minimal, Dialect::GeminiLevel)
    );
}

#[test]
fn falls_back_to_the_next_spelling_when_the_api_rejects_the_parameter() {
    let rejected = r#"{"error":{"message":"Unsupported value: 'none'"}}"#;
    let (base, seen) = serve(vec![
        ("400 Bad Request", rejected),
        ("400 Bad Request", rejected),
        ("200 OK", r#"{"choices":[{"message":{"content":"Hello"}}]}"#),
    ]);
    let mut c = cfg(ApiFormat::OpenaiChat, &base);
    c.api_key = "k".into();
    c.thinking = Thinking::Off;
    assert_eq!(translate(&c, "你好").as_deref(), Ok("Hello"));
    let (first, second, third) = (seen.recv().unwrap(), seen.recv().unwrap(), seen.recv().unwrap());
    assert!(first.contains(r#""reasoning_effort":"none""#), "{first}");
    assert!(second.contains(r#""reasoning_effort":"minimal""#));
    assert!(third.contains(r#""reasoning_effort":"low""#), "退到 low 被接受");

    // 鉴权失败不重试
    let (base, seen) = serve(vec![("401 Unauthorized", r#"{"error":{"message":"invalid key"}}"#)]);
    let mut c = cfg(ApiFormat::OpenaiChat, &base);
    c.api_key = "bad".into();
    c.thinking = Thinking::Off;
    assert!(translate(&c, "你好").unwrap_err().contains("401"));
    assert!(seen.recv().is_ok());
    assert!(seen.recv().is_err(), "只发了一次");
}

/// 用真实配置连一次接口（默认忽略，会联网）：
/// `$env:LOUPE_REAL_CONFIG="$env:APPDATA\loupe\config.toml"; cargo test -- --ignored real_endpoint --nocapture`
/// 只打印结果，不打印密钥。
#[test]
#[ignore = "需要网络和真实密钥"]
fn real_endpoint_translates_and_reads_images() {
    let path = std::env::var("LOUPE_REAL_CONFIG").expect("设置 LOUPE_REAL_CONFIG");
    let text = std::fs::read_to_string(path).unwrap();
    let whole: toml::Value = toml::from_str(&text).unwrap();
    let c: TranslateConfig = whole["translate"].clone().try_into().unwrap();
    eprintln!(
        "格式 {:?}，模型 {}，思考 {:?}，写法 {:?}",
        c.format, c.model, c.thinking, c.dialect
    );

    let t = std::time::Instant::now();
    let md = "# Release notes\n\n- Fixed a crash when the selection is empty.\n- Recording no longer has a frame limit.\n\n| Key | Action |\n| --- | --- |\n| Ctrl+1 | Screenshot |";
    let out = run(&c, &Job::Translate(md.into()));
    eprintln!("翻译用时 {:.1} 秒：\n{out:?}", t.elapsed().as_secs_f64());
    let out = out.expect("翻译应成功");
    assert!(out.contains('#') && out.contains('|'), "译文应保留标题和表格");

    if let Ok(png) = std::env::var("LOUPE_REAL_PNG") {
        let png = std::fs::read(png).unwrap();
        let t = std::time::Instant::now();
        let out = run(&c, &Job::Document(png));
        eprintln!("文档识别用时 {:.1} 秒：\n{out:?}", t.elapsed().as_secs_f64());
    }
}

fn make_striped_png(w: u32, h: u32) -> Vec<u8> {
    let mut pm = tiny_skia::Pixmap::new(w, h).unwrap();
    let data = pm.data_mut();
    for y in 0..h {
        let r = (y & 0xFF) as u8;
        let g = ((y >> 8) & 0xFF) as u8;
        let b = ((y * 7) & 0xFF) as u8;
        for x in 0..w {
            let idx = ((y * w + x) * 4) as usize;
            data[idx] = r;
            data[idx + 1] = g;
            data[idx + 2] = b;
            data[idx + 3] = 255;
        }
    }
    pm.encode_png().unwrap()
}

#[test]
fn mistral_request_and_response_json_parsing() {
    let png = [1u8, 2, 3, 4];
    let b64 = crate::output::encode_base64(&png);
    let expected_url = format!("data:image/png;base64,{b64}");

    // 默认地址与默认模型
    let defaults = CloudOcrConfig::default();
    let req = mistral::build_request(&defaults, "mk-1", &png);
    assert_eq!(req.url, "https://api.mistral.ai/v1/ocr");
    assert_eq!(req.headers, [("Authorization", "Bearer mk-1".to_string())]);
    assert_eq!(req.body["model"], "mistral-ocr-latest");
    assert_eq!(req.body["document"]["type"], "image_url");
    assert!(
        req.body["document"]["image_url"].is_string(),
        "Mistral image_url 必须是纯字符串"
    );
    assert_eq!(req.body["document"]["image_url"], expected_url);
    assert_eq!(req.body["include_image_base64"], false);

    // 自定义地址去掉末尾斜杠 + 自定义模型
    let custom = CloudOcrConfig {
        engine: CloudOcrEngine::MistralOcr,
        mistral_base_url: "https://gateway.example.com/mistral/v1/".into(),
        mistral_model: "mistral-ocr-2505".into(),
        mistral_api_key: "mk-2".into(),
    };
    let req = mistral::build_request(&custom, "mk-2", &png);
    assert_eq!(req.url, "https://gateway.example.com/mistral/v1/ocr");
    assert_eq!(req.body["model"], "mistral-ocr-2505");

    // 响应解析：多页拼接、空白页过滤、空结果返回 None
    let multi = json!({
        "pages": [
            {"index": 0, "markdown": "  # Page 1\nHello  "},
            {"index": 1, "markdown": "   "},
            {"index": 2, "markdown": "Page 2\nWorld"},
        ]
    });
    assert_eq!(
        mistral::parse_response(&multi).as_deref(),
        Some("# Page 1\nHello\n\nPage 2\nWorld")
    );
    assert_eq!(mistral::parse_response(&json!({"pages": []})), None);
    assert_eq!(mistral::parse_response(&json!({"pages": [{"markdown": "  \n"}]})), None);
    assert_eq!(mistral::parse_response(&json!({"detail": "bad request"})), None);
}

#[test]
fn mistral_http_roundtrip_and_error_messages() {
    // 缺密钥不发网络，直接返回中文提示
    let no_key = CloudOcrConfig {
        engine: CloudOcrEngine::MistralOcr,
        mistral_base_url: "http://127.0.0.1:1/v1".into(),
        mistral_model: String::new(),
        mistral_api_key: String::new(),
    };
    if std::env::var("LOUPE_OCR_KEY").unwrap_or_default().trim().is_empty() {
        let err = mistral::run(&no_key, &[1, 2, 3]).unwrap_err();
        assert!(err.contains("密钥"), "{err}");
    }

    // 正常 200 往返
    let (base, seen) = serve_once(
        "200 OK",
        r#"{"pages":[{"index":0,"markdown":"第一段"},{"index":1,"markdown":"第二段"}]}"#,
    );
    let cloud = CloudOcrConfig {
        engine: CloudOcrEngine::MistralOcr,
        mistral_base_url: base,
        mistral_model: String::new(),
        mistral_api_key: "mk-live".into(),
    };
    assert_eq!(mistral::run(&cloud, &[9, 8, 7]).as_deref(), Ok("第一段\n\n第二段"));
    let raw = seen.recv().unwrap();
    assert!(raw.starts_with("POST /v1/ocr "), "{raw}");
    assert!(raw.contains("Authorization: Bearer mk-live"), "{raw}");
    assert!(raw.contains(r#""model":"mistral-ocr-latest""#), "{raw}");
    assert!(raw.contains(r#""include_image_base64":false"#), "{raw}");

    // HTTP 错误返回中文提示与接口详情
    let (base, _) = serve_once("401 Unauthorized", r#"{"detail":"Invalid Mistral API key"}"#);
    let bad = CloudOcrConfig {
        mistral_base_url: base,
        ..cloud.clone()
    };
    let err = mistral::run(&bad, &[1]).unwrap_err();
    assert!(err.contains("401") && err.contains("Invalid Mistral API key"), "{err}");

    // 200 但结果为空
    let (base, _) = serve_once("200 OK", r#"{"pages":[{"index":0,"markdown":"  "}]}"#);
    let empty = CloudOcrConfig {
        mistral_base_url: base,
        ..cloud
    };
    let err = mistral::run(&empty, &[1]).unwrap_err();
    assert!(err.contains("没有识别到文字"), "{err}");
}

#[test]
fn custom_prompts_support_target_placeholder_and_default_fallback() {
    let mut c = cfg(ApiFormat::OpenaiChat, "");
    c.target = "日本語".into();

    // 默认留空回退内置提示词，并替换 {target}
    assert_eq!(
        c.effective_system(&Job::Translate("hi".into())),
        DEFAULT_TRANSLATE_PROMPT.replace("{target}", "日本語")
    );
    assert_eq!(
        c.effective_system(&Job::TranslateImage(vec![1])),
        DEFAULT_VISION_TRANSLATE_PROMPT.replace("{target}", "日本語")
    );
    assert_eq!(c.effective_system(&Job::Ocr(vec![1])), DEFAULT_OCR_PROMPT);
    assert_eq!(c.effective_system(&Job::Formula(vec![1])), DEFAULT_FORMULA_PROMPT);

    // 仅含空白的自定义提示词同样回退默认
    c.translate_prompt = "   \n\t ".into();
    c.ocr_prompt = " ".into();
    assert_eq!(
        c.effective_system(&Job::Translate("hi".into())),
        DEFAULT_TRANSLATE_PROMPT.replace("{target}", "日本語")
    );
    assert_eq!(c.effective_system(&Job::Ocr(vec![1])), DEFAULT_OCR_PROMPT);

    // 自定义提示词生效并支持 {target} 占位符
    c.translate_prompt = "Translate accurately into {target}, plain text only.".into();
    c.vision_translate_prompt = "Read image and translate into {target}.".into();
    c.ocr_prompt = "Extract exact lines only.".into();
    c.formula_prompt = "Convert math to pure LaTeX.".into();

    assert_eq!(
        c.effective_system(&Job::Translate("x".into())),
        "Translate accurately into 日本語, plain text only."
    );
    assert_eq!(
        c.effective_system(&Job::TranslateImage(vec![1])),
        "Read image and translate into 日本語."
    );
    assert_eq!(c.effective_system(&Job::Ocr(vec![1])), "Extract exact lines only.");
    assert_eq!(
        c.effective_system(&Job::Formula(vec![1])),
        "Convert math to pure LaTeX."
    );

    // build_request 使用自定义系统提示词且给图像任务附带 PNG
    let r_ocr = build_request(&c, "k", &Job::Ocr(vec![7, 8]));
    assert_eq!(r_ocr.body["messages"][0]["content"], "Extract exact lines only.");
    assert!(r_ocr.body["messages"][1]["content"][1]["image_url"]["url"].is_string());

    let r_vis = build_request(&c, "k", &Job::TranslateImage(vec![7, 8]));
    assert_eq!(
        r_vis.body["messages"][0]["content"],
        "Read image and translate into 日本語."
    );
    assert!(r_vis.body["messages"][1]["content"][1]["image_url"]["url"].is_string());

    // target 留空时默认回退「简体中文」
    c.target = "  ".into();
    assert_eq!(
        c.effective_system(&Job::Translate("x".into())),
        "Translate accurately into 简体中文, plain text only."
    );
}

#[test]
fn run_ocr_and_translate_image_route_and_chunk_tall_images() {
    // 1. MistralOcr 即使未配置 TranslateConfig（None）也能独立完成分片识别
    let tall_png = make_striped_png(8, 7000);
    let (base, seen) = serve(vec![
        ("200 OK", r#"{"pages":[{"markdown":"Chunk A"}]}"#),
        ("200 OK", r#"{"pages":[{"markdown":"Chunk B"}]}"#),
        ("200 OK", r#"{"pages":[{"markdown":"Chunk C"}]}"#),
    ]);
    let cloud = CloudOcrConfig {
        engine: CloudOcrEngine::MistralOcr,
        mistral_base_url: base,
        mistral_model: String::new(),
        mistral_api_key: "mk-tall".into(),
    };
    let out = run_ocr(&cloud, None, &tall_png).expect("Mistral 分片应成功");
    assert_eq!(out, "Chunk A\n\nChunk B\n\nChunk C");
    for _ in 0..3 {
        assert!(seen.recv().unwrap().starts_with("POST /v1/ocr "));
    }
    assert!(seen.recv().is_err());

    // 2. VisionLlm 引擎走 TranslateConfig + ocr_prompt，且支持分片
    let (base, seen) = serve(vec![
        ("200 OK", r#"{"choices":[{"message":{"content":"Vis 1"}}]}"#),
        ("200 OK", r#"{"choices":[{"message":{"content":"Vis 2"}}]}"#),
        ("200 OK", r#"{"choices":[{"message":{"content":"Vis 3"}}]}"#),
    ]);
    let mut llm = cfg(ApiFormat::OpenaiChat, &base);
    llm.api_key = "sk-vis".into();
    llm.ocr_prompt = "CUSTOM_OCR_SYS".into();
    let vis_cloud = CloudOcrConfig {
        engine: CloudOcrEngine::VisionLlm,
        ..Default::default()
    };
    let out = run_ocr(&vis_cloud, Some(&llm), &tall_png).expect("视觉模型分片识字应成功");
    assert_eq!(out, "Vis 1\n\nVis 2\n\nVis 3");
    let req1 = seen.recv().unwrap();
    assert!(req1.contains("CUSTOM_OCR_SYS"), "{req1}");

    // 3. Job::TranslateImage 对超长图同样分片调用视觉模型并拼接
    let (base, seen) = serve(vec![
        ("200 OK", r#"{"choices":[{"message":{"content":"Trans 1"}}]}"#),
        ("200 OK", r#"{"choices":[{"message":{"content":"Trans 2"}}]}"#),
        ("200 OK", r#"{"choices":[{"message":{"content":"Trans 3"}}]}"#),
    ]);
    let mut llm = cfg(ApiFormat::OpenaiChat, &base);
    llm.api_key = "sk-vt".into();
    llm.vision_translate_prompt = "CUSTOM_VT_{target}".into();
    let out = run(&llm, &Job::TranslateImage(tall_png)).expect("看图直译分片应成功");
    assert_eq!(out, "Trans 1\n\nTrans 2\n\nTrans 3");
    let req1 = seen.recv().unwrap();
    assert!(req1.contains("CUSTOM_VT_English"), "{req1}");

    // 4. Local 引擎下显式触发云端 OCR: 已配 Mistral 时优先走 Mistral; 未配 Mistral 时回退视觉模型
    let small_png = make_striped_png(8, 24);
    let (m_base, m_seen) = serve(vec![("200 OK", r#"{"pages":[{"markdown":"From Mistral"}]}"#)]);
    let local_mistral = CloudOcrConfig {
        engine: CloudOcrEngine::Local,
        mistral_base_url: m_base,
        mistral_model: String::new(),
        mistral_api_key: "mk-local".into(),
    };
    let out = run_ocr(&local_mistral, None, &small_png).expect("Local 下有 Mistral 密钥应走 Mistral");
    assert_eq!(out, "From Mistral");
    assert!(m_seen.recv().unwrap().starts_with("POST /v1/ocr "));

    let (v_base, v_seen) = serve(vec![(
        "200 OK",
        r#"{"choices":[{"message":{"content":"From Vision"}}]}"#,
    )]);
    let mut v_llm = cfg(ApiFormat::OpenaiChat, &v_base);
    v_llm.api_key = "sk-local".into();
    let local_vision = CloudOcrConfig {
        engine: CloudOcrEngine::Local,
        ..Default::default()
    };
    let out = run_ocr(&local_vision, Some(&v_llm), &small_png).expect("Local 下无 Mistral 时应回退视觉模型");
    assert_eq!(out, "From Vision");
    assert!(v_seen.recv().unwrap().starts_with("POST /v1/chat/completions "));

    // 5. 显式选择 MistralOcr / VisionLlm 时严格校验所选引擎自身配置, 不跨引擎乱跳
    let mistral_unconfigured = CloudOcrConfig {
        engine: CloudOcrEngine::MistralOcr,
        ..Default::default()
    };
    assert!(run_ocr(&mistral_unconfigured, Some(&v_llm), &small_png).is_err());
    let vision_unconfigured = CloudOcrConfig {
        engine: CloudOcrEngine::VisionLlm,
        mistral_api_key: "mk-only".into(),
        ..Default::default()
    };
    assert!(run_ocr(&vision_unconfigured, None, &small_png).is_err());
}

#[test]
fn split_tall_png_chunks_preserves_rows_and_handles_edge_cases() {
    // 非法 PNG 或 max_chunk_h == 0 原样返回
    assert_eq!(split_tall_png_chunks(b"not-a-png", 3200), vec![b"not-a-png".to_vec()]);
    let short_png = make_striped_png(12, 400);
    assert_eq!(split_tall_png_chunks(&short_png, 0), vec![short_png.clone()]);
    assert_eq!(split_tall_png_chunks(&short_png, 3200), vec![short_png.clone()]);
    assert_eq!(split_tall_png_chunks(&short_png, 400), vec![short_png.clone()]);

    // 7000px 竖图按 3200px 切片（步长 3080，重叠 120）-> 3 片：3200、3200、840
    let tall_png = make_striped_png(16, 7000);
    let chunks = split_tall_png_chunks(&tall_png, 3200);
    assert_eq!(chunks.len(), 3);
    let expected_ranges = [(0u32, 3200u32), (3080, 3200), (6160, 840)];
    for (chunk_bytes, (y0, expected_h)) in chunks.iter().zip(expected_ranges) {
        let pm = tiny_skia::Pixmap::decode_png(chunk_bytes).expect("分片应为有效 PNG");
        assert_eq!((pm.width(), pm.height()), (16, expected_h));
        // 校验首行和末行像素与原图对应行完全一致
        for local_y in [0u32, expected_h - 1] {
            let src_y = y0 + local_y;
            let idx = (local_y * 16 * 4) as usize;
            assert_eq!(
                &pm.data()[idx..idx + 4],
                &[
                    (src_y & 0xFF) as u8,
                    ((src_y >> 8) & 0xFF) as u8,
                    ((src_y * 7) & 0xFF) as u8,
                    255
                ]
            );
        }
    }

    // 15000px 超长截图 -> 5 片，每片不超过 3200px
    let super_tall = make_striped_png(4, 15_000);
    let chunks = split_tall_png_chunks(&super_tall, 3200);
    assert_eq!(chunks.len(), 5);
    for chunk_bytes in &chunks {
        let pm = tiny_skia::Pixmap::decode_png(chunk_bytes).unwrap();
        assert!(pm.height() <= 3200 && pm.height() > 0);
    }

    // 小 max_chunk_h（小于 120）也不会死循环
    let small = make_striped_png(4, 250);
    let chunks = split_tall_png_chunks(&small, 100);
    assert_eq!(chunks.len(), 4);
}

#[test]
fn static_cloud_ocr_and_vision_translate_helpers_track_synced_config() {
    let _guard = crate::ocr::select::OCR_GLOBAL_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());

    // 默认全部关闭
    set_config(&TranslateConfig::default());
    set_cloud_ocr_config(&CloudOcrConfig::default());
    assert_eq!(cloud_ocr_engine(), CloudOcrEngine::Local);
    assert!(!available());
    assert!(!cloud_ocr_configured());
    assert!(!cloud_ocr_available());
    assert!(!vision_translate_enabled());

    // 仅配置 Mistral OCR（不配置 TranslateConfig）-> 云端识字可用、翻译仍不可用
    let mistral_only = CloudOcrConfig {
        engine: CloudOcrEngine::MistralOcr,
        mistral_api_key: "mk-only".into(),
        ..Default::default()
    };
    set_cloud_ocr_config(&mistral_only);
    assert_eq!(cloud_ocr_engine(), CloudOcrEngine::MistralOcr);
    assert_eq!(cloud_ocr_config(), mistral_only);
    assert!(!available());
    assert!(cloud_ocr_configured());
    assert!(cloud_ocr_available());
    assert!(cloud_ocr_ready_for_engine(CloudOcrEngine::MistralOcr));
    assert!(!cloud_ocr_ready_for_engine(CloudOcrEngine::VisionLlm));
    assert!(!vision_translate_enabled());

    // 切回 Local 但仍保留 Mistral 密钥 (无 [translate]) -> cloud_ocr_configured() 仍为 true
    let local_with_mistral = CloudOcrConfig {
        engine: CloudOcrEngine::Local,
        mistral_api_key: "mk-only".into(),
        ..Default::default()
    };
    set_cloud_ocr_config(&local_with_mistral);
    assert_eq!(cloud_ocr_engine(), CloudOcrEngine::Local);
    assert!(mistral_ocr_configured());
    assert!(cloud_ocr_configured());
    assert!(cloud_ocr_ready_for_engine(CloudOcrEngine::MistralOcr));
    assert!(!cloud_ocr_ready_for_engine(CloudOcrEngine::Local));
    assert!(!cloud_ocr_ready_for_engine(CloudOcrEngine::VisionLlm));

    // 切回 Local + 配置视觉模型（vision_translate = false）
    set_cloud_ocr_config(&CloudOcrConfig::default());
    let mut t = TranslateConfig {
        model: "gpt-4o".into(),
        vision_translate: false,
        ..Default::default()
    };
    set_config(&t);
    assert!(available());
    assert!(cloud_ocr_configured());
    assert!(!vision_translate_enabled());

    // 打开 vision_translate = true
    t.vision_translate = true;
    set_config(&t);
    assert!(vision_translate_enabled());

    // 清空 model 后 vision_translate_enabled 必须回落为 false
    t.model.clear();
    set_config(&t);
    assert!(!available());
    assert!(!vision_translate_enabled());
    assert!(!cloud_ocr_configured());

    // 还原干净默认态
    set_config(&TranslateConfig::default());
    set_cloud_ocr_config(&CloudOcrConfig::default());
}

#[test]
fn job_labels_and_generation_cancel_drop_stale_results() {
    let _guard = crate::ocr::select::OCR_GLOBAL_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());

    assert_eq!(Job::Ocr(vec![]).progress_label(), "云端 OCR 识别中…");
    assert_eq!(Job::TranslateImage(vec![]).progress_label(), "正在看图直译…");
    assert_eq!(Job::Translate("hi".into()).progress_label(), "正在翻译…");
    assert_eq!(Job::Formula(vec![]).progress_label(), "正在识别公式…");
    assert_eq!(Job::Document(vec![]).progress_label(), "正在识别文档…");
    assert_eq!(JobKind::Ocr.done_label(), "云端 OCR 完成");
    assert_eq!(JobKind::Formula.done_label(), "公式识别完成");

    // 1. 新代次启动后，老代次结果在入队和取出阶段均被丢弃
    let g1 = next_gen();
    assert!(is_active(g1));
    post_started(
        0,
        JobMeta {
            generation: g1,
            kind: JobKind::Ocr,
            label: JobKind::Ocr.progress_label(),
        },
    );
    let g2 = next_gen();
    assert!(!is_active(g1));
    assert!(is_active(g2));
    assert!(take_started().is_none(), "被新代次覆盖的旧启动元数据应丢弃");
    assert!(!record_done(g1, JobKind::Ocr, Ok("stale".into())), "旧代次不应入队");
    assert!(take_output().is_none());

    // 2. 活跃代次结果正常取出
    post_started(
        0,
        JobMeta {
            generation: g2,
            kind: JobKind::TranslateImage,
            label: JobKind::TranslateImage.progress_label(),
        },
    );
    let meta = take_started().expect("当前代次启动元数据应可读");
    assert_eq!(meta.generation, g2);
    assert_eq!(meta.label, "正在看图直译…");
    assert!(record_done(g2, JobKind::TranslateImage, Ok("fresh".into())));
    let out = take_output().expect("当前代次结果应正常返回");
    assert_eq!(out.generation, g2);
    assert_eq!(out.kind, JobKind::TranslateImage);
    assert_eq!(out.result.as_deref(), Ok("fresh"));

    // 3. cancel_current 推进代次并丢弃已排队结果及后续晚到回包
    let g3 = next_gen();
    assert!(record_done(g3, JobKind::Formula, Ok("late".into())));
    let canceled_gen = cancel_current();
    assert!(canceled_gen > g3);
    assert!(!is_active(g3));
    assert!(take_output().is_none(), "取消后已入队的旧结果必须清空");
    assert!(
        !record_done(g3, JobKind::Formula, Ok("after-cancel".into())),
        "取消后晚到的后台线程回包必须丢弃"
    );
    assert!(take_output().is_none());
}

#[test]
fn fallback_target_lang_switches_on_same_language_and_respects_none_and_explicit() {
    let mut c = TranslateConfig::default(); // target = "简体中文", fallback_target_lang = ""
    // 1) 主目标中文：中文原文自动回退到 "en"；英文原文仍翻成 "简体中文"
    assert_eq!(resolve_effective_target_lang("你好世界，今天天气不错。", &c), "en");
    assert_eq!(resolve_effective_target_lang("Hello world from Loupe.", &c), "简体中文");
    // 日文含假名不应误判为中文
    assert_eq!(resolve_effective_target_lang("今日はいい天気ですね", &c), "简体中文");
    // 韩文含谚文不应误判为中文
    assert_eq!(resolve_effective_target_lang("안녕하세요 반갑습니다", &c), "简体中文");

    // 2) 主目标英文：纯英文自动回退 "zh-CN"；中文保持 "English"
    c.target = "English".into();
    assert_eq!(resolve_effective_target_lang("The quick brown fox jumps.", &c), "zh-CN");
    assert_eq!(resolve_effective_target_lang("这是中文内容", &c), "English");

    // 3) 显式指定 fallback_target_lang
    c.target = "zh-CN".into();
    c.fallback_target_lang = "Japanese".into();
    assert_eq!(resolve_effective_target_lang("人工智能与系统设计", &c), "Japanese");

    // 4) fallback_target_lang = "none"（大小写不敏感）完全关闭回退
    c.fallback_target_lang = "NONE".into();
    assert_eq!(resolve_effective_target_lang("中文原文不回退", &c), "zh-CN");

    // 5) effective_system 自动把回退后的语种注入系统提示词
    c.target = "简体中文".into();
    c.fallback_target_lang.clear();
    let sys = c.effective_system(&Job::Translate("你好世界，请帮我润色这段中文".into()));
    assert!(sys.contains("翻译成en"), "中文文本应自动切到 en 提示词：{sys}");
}

#[test]
fn lru_cache_evicts_oldest_isolates_keys_and_avoids_duplicate_http_calls() {
    clear_translate_cache();
    // 1) 单元测试 LRU 命中、提升与容量淘汰
    let mut lru = TranslationLruCache::new(2);
    let k1 = build_cache_key("translate", "OpenAI Chat", "m1", "https://a", "en", "sys", b"hi");
    let k2 = build_cache_key("translate", "OpenAI Chat", "m1", "https://a", "zh-CN", "sys", b"hi");
    let k3 = build_cache_key("translate", "OpenAI Chat", "m2", "https://a", "en", "sys", b"hi");
    assert_ne!(k1, k2, "目标语种不同必须隔离键");
    assert_ne!(k1, k3, "模型不同必须隔离键");

    lru.put(k1, "v1".into());
    lru.put(k2, "v2".into());
    assert_eq!(lru.len(), 2);
    // 访问 k1 使其成为 MRU，插入 k3 应淘汰 k2 而保留 k1
    assert_eq!(lru.get(&k1).as_deref(), Some("v1"));
    lru.put(k3, "v3".into());
    assert_eq!(lru.len(), 2);
    assert_eq!(lru.get(&k2), None);
    assert_eq!(lru.get(&k1).as_deref(), Some("v1"));
    assert_eq!(lru.get(&k3).as_deref(), Some("v3"));

    // 2) 真实 HTTP 往返验证：serve_once 只接 1 次连接，第二次相同调用必须零请求命中缓存
    let (base, seen) = serve_once("200 OK", r#"{"choices":[{"message":{"content":"Cached Hello"}}]}"#);
    let mut c = cfg(ApiFormat::OpenaiChat, &base);
    c.api_key = "sk-cache".into();
    assert_eq!(translate(&c, "缓存测试文本").as_deref(), Ok("Cached Hello"));
    assert_eq!(translate(&c, "缓存测试文本").as_deref(), Ok("Cached Hello"));
    assert!(seen.recv().is_ok(), "首次应走网络请求");
    assert!(seen.recv().is_err(), "第二次相同输入应直接命中进程内 LRU 缓存");
}

#[test]
fn batch_paragraph_translation_parses_json_fallbacks_and_caches_in_one_request() {
    let expected = vec![
        (0usize, "Hello world".to_string()),
        (1usize, "Second paragraph".to_string()),
    ];

    // 1) 标准 JSON 数组
    let parsed =
        parse_batch_paragraph_translations(r#"[{"id":0,"text":"你好世界"},{"id":1,"text":"第二段"}]"#, &expected)
            .unwrap();
    assert_eq!(parsed, vec![(0, "你好世界".into()), (1, "第二段".into())]);

    // 2) 含 Markdown 围栏与前后废话的 JSON 数组
    let fenced = "结果如下：\n```json\n[{\"id\":1,\"text\":\"次段\"},{\"id\":0,\"text\":\"首段\"}]\n```";
    let parsed = parse_batch_paragraph_translations(fenced, &expected).unwrap();
    assert_eq!(parsed, vec![(0, "首段".into()), (1, "次段".into())]);

    // 3) 非 JSON 时回退按索引行拆解
    let fallback = "[0] 译文一\n[1] 译文二";
    let parsed = parse_batch_paragraph_translations(fallback, &expected).unwrap();
    assert_eq!(parsed, vec![(0, "译文一".into()), (1, "译文二".into())]);

    // 4) 单次 HTTP 批量翻译 + 二次命中缓存 + 取消令牌
    let (base, seen) = serve_once(
        "200 OK",
        r#"{"choices":[{"message":{"content":"[{\"id\":0,\"text\":\"你好世界\"},{\"id\":1,\"text\":\"第二段\"}]"}}]}"#,
    );
    let mut c = cfg(ApiFormat::OpenaiChat, &base);
    c.api_key = "sk-batch".into();
    c.target = "简体中文".into();
    let cancel = AtomicBool::new(false);
    let r1 = translate_paragraphs(&expected, &c, &cancel).unwrap();
    let r2 = translate_paragraphs(&expected, &c, &cancel).unwrap();
    assert_eq!(r1, vec![(0, "你好世界".into()), (1, "第二段".into())]);
    assert_eq!(r2, r1);
    assert!(seen.recv().is_ok(), "批量翻译只应发 1 次请求");
    assert!(seen.recv().is_err(), "二次相同批量翻译应命中缓存");

    // 取消令牌生效
    cancel.store(true, Ordering::Release);
    assert!(translate_paragraphs(&expected, &c, &cancel).is_err());

    // FormulaOmml 端到端链路：视觉模型返回 LaTeX 后自动转为净化 OMML XML
    let (fbase, _) = serve_once("200 OK", r#"{"choices":[{"message":{"content":"\\frac{a}{b}"}}]}"#);
    let mut fc = cfg(ApiFormat::OpenaiChat, &fbase);
    fc.api_key = "sk-omml".into();
    let omml = run(&fc, &Job::FormulaOmml(vec![1, 2, 3, 4])).unwrap();
    assert!(omml.contains("xmlns:m=\"http://schemas.openxmlformats.org/officeDocument/2006/math\""));
    assert!(omml.contains("<m:f><m:num>"));
    assert!(!omml.contains("<?xml"));
}
