// SPDX-License-Identifier: GPL-3.0-only
//! 本机 OCR、打码和运行环境检查。

use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use rapidocr_core::OcrCancellationToken;
use serde_json::{Value, json};
use tiny_skia::Pixmap;
use windows::Win32::Foundation::FreeLibrary;
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LoadLibraryExW,
};
use windows::core::{PCWSTR, s};

use crate::ocr::{self, OcrDocument, OcrOutcome};

use super::ops::{CapturedImage, capture, finish_capture};
use super::{AgentError, AgentResult, CaptureRequest, ErrorCode, OcrFormat, pipe};

fn read_text(image: &Pixmap) -> Result<OcrDocument, AgentError> {
    match ocr::recognize_text(image, &OcrCancellationToken::new()) {
        OcrOutcome::Ready(doc) => Ok(doc),
        OcrOutcome::MissingModels(dir) => Err(AgentError::new(
            ErrorCode::OcrUnavailable,
            format!("没有找到完整的离线 OCR 模型：{}", dir.display()),
        )),
        OcrOutcome::Failed(error) => Err(AgentError::new(ErrorCode::OcrFailed, error)),
    }
}

fn into_value(doc: &OcrDocument, format: OcrFormat, size: (u32, u32)) -> Value {
    match format {
        OcrFormat::Text => json!({"text": ocr::layout::extract_text(doc, None, true)}),
        OcrFormat::Markdown => json!({"markdown": doc.copy_markdown()}),
        OcrFormat::Json => {
            let sx = size.0 as f32 / doc.img_w as f32;
            let sy = size.1 as f32 / doc.img_h as f32;
            let lines: Vec<_> = doc
                .lines
                .iter()
                .map(|line| {
                    let [x0, y0, x1, y1] = line.bbox;
                    json!({"text": line.text, "box": [x0 * sx, y0 * sy, x1 * sx, y1 * sy], "score": line.score})
                })
                .collect();
            json!({
                "text": ocr::layout::extract_text(doc, None, true),
                "lines": lines,
                "width": size.0,
                "height": size.1,
                "engine": doc.engine,
                "elapsed_ms": doc.elapsed_ms,
            })
        }
    }
}

pub(crate) fn image_file(path: &Path, format: OcrFormat) -> AgentResult {
    let image =
        crate::app::shell_menu::load_image_pixmap(path).map_err(|error| AgentError::new(ErrorCode::Io, error))?;
    let doc = read_text(&image)?;
    Ok(into_value(&doc, format, (image.width(), image.height())))
}

pub(crate) fn screen(request: CaptureRequest) -> AgentResult {
    let image = capture(&request.target)?;
    finish(
        image,
        request.out.as_deref(),
        request.max_side,
        request.ocr,
        request.redact,
    )
}

pub(crate) fn finish(
    mut image: CapturedImage,
    out: Option<&Path>,
    max_side: Option<u32>,
    ocr: bool,
    redact: bool,
) -> AgentResult {
    let document = (ocr || redact).then(|| read_text(&image.pixmap)).transpose()?;
    let categories = if redact {
        let doc = document.as_ref().expect("开启打码时已执行 OCR");
        let hits = ocr::privacy::detect_privacy_hits(doc);
        let mut categories = std::collections::BTreeSet::new();
        for hit in hits {
            let (x0, y0, x1, y1) = hit.rect;
            let (x, y) = (x0.floor() as i32, y0.floor() as i32);
            let (w, h) = (x1.ceil() as i32 - x, y1.ceil() as i32 - y);
            crate::render::blur::mosaic_region(&mut image.pixmap, x, y, w, h, h as f32);
            categories.insert(hit.kind.label());
        }
        Some(categories)
    } else {
        None
    };
    let mut result = finish_capture(image, out, max_side)?;
    if let Some(categories) = categories {
        result["redactions"] = json!(categories);
    } else if let Some(doc) = document {
        let size = (
            result["width"].as_u64().expect("截屏结果含宽度") as u32,
            result["height"].as_u64().expect("截屏结果含高度") as u32,
        );
        result["ocr"] = into_value(&doc, OcrFormat::Json, size);
    }
    Ok(result)
}

pub(crate) fn doctor() -> Value {
    let model_dir = ocr::model_dir();
    let model_set = ocr::rapid::detect_model_set(&model_dir).map(|(spec, _)| spec.name);
    let ort_path = ocr::rapid::find_ort_dylib(&model_dir);
    let ort_loadable = ort_path.as_deref().is_some_and(probe_ort);
    json!({
        "version": env!("CARGO_PKG_VERSION"),
        "model_dir": model_dir,
        "model_set": model_set,
        "ort_path": ort_path,
        "ort_loadable": ort_loadable,
        "resident_running": pipe::running(),
        "config_path": crate::settings::Config::config_path(),
    })
}

fn probe_ort(path: &Path) -> bool {
    let Ok(path) = std::path::absolute(path) else {
        return false;
    };
    let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    unsafe {
        let Ok(dll) = LoadLibraryExW(
            PCWSTR(wide.as_ptr()),
            None,
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
        ) else {
            return false;
        };
        let available = GetProcAddress(dll, s!("OrtGetApiBase")).is_some();
        let _ = FreeLibrary(dll);
        available
    }
}
