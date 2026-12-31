// SPDX-License-Identifier: GPL-3.0-only
//! 受限 JSON 协议。模板只有数据和 JSON Pointer，不能执行代码、读取文件或决定连接主机。
use super::*;
use crate::ocr::{OcrDocument, OcrLine};
use tiny_skia::Pixmap;

pub(crate) mod catalog;
use catalog::{Spec, Task};

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Auth {
    Bearer,
    ApiKey,
    XApiKey,
    Google,
    None,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Http {
    path: String,
    auth: Auth,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    model: String,
    body: Value,
    result: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lines: Option<LineFields>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LineFields {
    text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bounds: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    score: Option<String>,
}

pub(super) struct Answer {
    pub text: String,
    pub layout: Option<(Pixmap, OcrDocument)>,
}
impl From<String> for Answer {
    fn from(text: String) -> Self {
        Self { text, layout: None }
    }
}

impl Http {
    fn validate(&self, task: Task) -> Result<(), String> {
        if !self.path.starts_with('/')
            || self.path.starts_with("//")
            || self.path.contains("..")
            || !self
                .path
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/-._:".contains(&b))
        {
            return Err("需要同一服务内的固定路径，例如 /ocr".into());
        }
        if !self.body.is_object() || !self.result.starts_with('/') {
            return Err("请求需为 JSON 对象，结果路径使用 / 开头的 JSON Pointer".into());
        }
        if self.lines.is_some() && task != Task::Ocr {
            return Err("行坐标仅适用于识字任务".into());
        }
        let mut image = 0;
        let mut text = 0;
        let mut system = 0;
        let mut template = self.body.clone();
        visit(&mut template, &mut |s| {
            match s.as_str() {
                "$image" | "$data_uri" => image += 1,
                "$text" => text += 1,
                "$system" => system += 1,
                "$model" | "$target" => {}
                _ if s.starts_with('$') => return Err("模板中有未知变量".into()),
                _ => {}
            }
            Ok(())
        })?;
        let text_only = matches!(task, Task::Translate | Task::Paragraphs);
        if image != usize::from(!text_only) || (text_only && text != 1) || (task == Task::Paragraphs && system != 1) {
            return Err("图片任务需要一个 $image 或 $data_uri，文字任务需要一个 $text，原位翻译还需要 $system".into());
        }
        Ok(())
    }

    fn send(
        &self,
        spec: &Spec,
        cfg: &TranslateConfig,
        inputs: Inputs<'_>,
        cancel: impl Fn() -> bool,
    ) -> Result<Value, String> {
        let url = catalog::endpoint(spec, cfg)?;
        let mut body = self.body.clone();
        let model = if self.model.is_empty() {
            cfg.model.trim()
        } else {
            &self.model
        };
        visit(&mut body, &mut |s| {
            *s = match s.as_str() {
                "$text" => inputs.text.to_owned(),
                "$model" => model.to_owned(),
                "$system" => inputs.system.to_owned(),
                "$target" => inputs.target.to_owned(),
                "$image" => crate::output::encode_base64(inputs.png.ok_or("需要图片")?),
                "$data_uri" => format!(
                    "data:image/png;base64,{}",
                    crate::output::encode_base64(inputs.png.ok_or("需要图片")?)
                ),
                _ => return Ok(()),
            };
            Ok(())
        })?;
        let key = cfg.key();
        if key.is_empty() && !matches!(self.auth, Auth::None) {
            return Err("请先在模型设置里填写密钥".into());
        }
        let bearer;
        let headers = match self.auth {
            Auth::Bearer => {
                bearer = format!("Bearer {key}");
                vec![("Authorization", bearer.as_str())]
            }
            Auth::ApiKey => vec![("api-key", key.as_str())],
            Auth::XApiKey => vec![("x-api-key", key.as_str())],
            Auth::Google => vec![("x-goog-api-key", key.as_str())],
            Auth::None => vec![],
        };
        let bytes = serde_json::to_vec(&body).map_err(|e| e.to_string())?;
        drop(body);
        if cancel() {
            return Err("已取消".into());
        }
        let (status, raw) = crate::update::post::post_json(&url, &headers, &bytes)?;
        if cancel() {
            return Err("已取消".into());
        }
        if !(200..300).contains(&status) {
            let parsed: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
            let detail = super::error_message(&parsed)
                .unwrap_or_else(|| String::from_utf8_lossy(&raw).chars().take(200).collect());
            if detail.trim().is_empty() {
                return Err(format!("{} 返回 HTTP {status}", spec.name));
            }
            return Err(format!("{} 返回 HTTP {status}：{}", spec.name, detail.trim()));
        }
        let mut reply: Value = serde_json::from_slice(&raw).map_err(|_| "服务没有返回有效 JSON")?;
        reply
            .pointer_mut(&self.result)
            .map(Value::take)
            .ok_or_else(|| format!("{} 找不到配置的响应字段", spec.name))
    }
}

fn visit(value: &mut Value, f: &mut impl FnMut(&mut String) -> Result<(), String>) -> Result<(), String> {
    match value {
        Value::String(s) => f(s)?,
        Value::Array(items) => {
            for item in items {
                visit(item, f)?;
            }
        }
        Value::Object(map) => {
            for (key, item) in map {
                if matches!(
                    key.to_ascii_lowercase().as_str(),
                    "authorization"
                        | "api_key"
                        | "apikey"
                        | "access_token"
                        | "password"
                        | "secret"
                        | "api-key"
                        | "x-api-key"
                ) {
                    return Err("模板中不能包含凭据，请在模型设置中管理密钥".into());
                }
                visit(item, f)?;
            }
        }
        _ => {}
    }
    Ok(())
}

struct Inputs<'a> {
    text: &'a str,
    system: &'a str,
    target: &'a str,
    png: Option<&'a [u8]>,
}

fn plain(value: Value) -> Result<String, String> {
    match value {
        Value::String(s) if !s.trim().is_empty() => Ok(s),
        _ => Err("响应字段不是有效文字".into()),
    }
}

pub(super) fn batch(
    cfg: &TranslateConfig,
    text: &str,
    system: &str,
    target: &str,
    cancel: &AtomicBool,
) -> Result<Option<String>, String> {
    let Some(spec) = catalog::selected(Task::Paragraphs, Some(cfg))? else {
        return Ok(None);
    };
    let req = spec.request.as_ref().ok_or("缺少请求模板")?;
    let reply = req.send(
        &spec,
        cfg,
        Inputs {
            text,
            system,
            target,
            png: None,
        },
        || cancel.load(Ordering::Acquire),
    )?;
    match reply {
        Value::Array(_) | Value::Object(_) => Ok(Some(reply.to_string())),
        other => plain(other).map(Some),
    }
}

pub(super) fn execute(job: &Job, cfg: Option<&TranslateConfig>, generation: u64) -> Result<Option<Answer>, String> {
    let Some(spec) = catalog::selected(Task::job(job.kind()), cfg)? else {
        return Ok(None);
    };
    let cfg = cfg.ok_or("未配置模型连接")?;
    let http = spec.request.as_ref().ok_or("缺少请求模板")?;
    let target = match job {
        Job::Translate(text) => resolve_effective_target_lang(text, cfg),
        _ => cfg.effective_target().to_owned(),
    };
    let png = (!matches!(job, Job::Translate(_))).then(|| job.payload_bytes());
    let inputs = Inputs {
        text: job.prompt(),
        system: &cfg.effective_system(job),
        target: &target,
        png,
    };
    let result = http.send(&spec, cfg, inputs, || !is_active(generation))?;
    if let Some(fields) = &http.lines {
        return lines(result, fields, png.ok_or("缺少原图")?, spec.name).map(Some);
    }
    let text = plain(result)?;
    let text = if matches!(job, Job::FormulaOmml(_)) {
        crate::ocr::omml::latex_to_omml(&text)
    } else {
        text
    };
    Ok(Some(text.into()))
}

fn lines(reply: Value, fields: &LineFields, png: &[u8], engine: String) -> Result<Answer, String> {
    let rows = reply.as_array().ok_or("行字段应是 JSON 数组")?;
    if rows.len() > 20000 {
        return Err("响应行数超限".into());
    }
    let mut source = if fields.bounds.is_some() {
        let mut pm = Pixmap::decode_png(png).map_err(|_| "原图解码失败")?;
        crate::overlay::irregular::unpremultiply_in_place(&mut pm);
        Some(pm)
    } else {
        None
    };
    let mut lines = Vec::new();
    let mut parts = Vec::new();
    for row in rows {
        let text = row
            .pointer(&fields.text)
            .and_then(Value::as_str)
            .ok_or("找不到文字字段")?;
        if text.trim().is_empty() {
            continue;
        }
        parts.push(text);
        if let (Some(path), Some(pm)) = (&fields.bounds, &source) {
            let bbox = row
                .pointer(path)
                .and_then(|v| serde_json::from_value::<[f32; 4]>(v.clone()).ok())
                .ok_or("坐标应为原图像素 [左, 上, 右, 下]")?;
            let [l, t, r, b] = bbox;
            let (pw, ph) = (pm.width() as f32, pm.height() as f32);
            if !(l.is_finite()
                && t.is_finite()
                && r.is_finite()
                && b.is_finite()
                && l >= -2.0
                && t >= -2.0
                && r <= pw + 2.0
                && b <= ph + 2.0)
            {
                return Err("文字坐标超出原图范围".into());
            }
            let l = l.clamp(0.0, pw);
            let t = t.clamp(0.0, ph);
            let r = r.clamp(0.0, pw);
            let b = b.clamp(0.0, ph);
            if !(l < r && t < b) {
                return Err("文字坐标超出原图范围".into());
            }
            let score = fields
                .score
                .as_ref()
                .and_then(|p| row.pointer(p))
                .and_then(Value::as_f64)
                .unwrap_or(0.0)
                .clamp(0.0, 1.0) as f32;
            lines.push(OcrLine {
                text: text.to_owned(),
                quad: [[l, t], [r, t], [r, b], [l, b]],
                bbox,
                chars: crate::ocr::rapid::build_char_boxes_weighted(text, bbox),
                score,
                same_row_as_prev: false,
                row_gap_px: 0.0,
                paragraph: 0,
            });
        }
    }
    if parts.is_empty() {
        return Err("没有识别到文字".into());
    }
    let layout = source.take().map(|pm| {
        let doc = crate::ocr::layout::reconstruct(lines, Vec::new(), engine, 0, pm.width(), pm.height());
        (pm, doc)
    });
    Ok(Answer {
        text: parts.join("\n"),
        layout,
    })
}
