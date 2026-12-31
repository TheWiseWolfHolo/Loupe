// SPDX-License-Identifier: GPL-3.0-only
use super::*;

pub(super) static ACTIVE: Mutex<Option<TranslateConfig>> = Mutex::new(None);
pub(super) static ACTIVE_CLOUD_OCR: Mutex<CloudOcrConfig> = Mutex::new(CloudOcrConfig::const_default());
pub(super) static ACTIVE_GEN: AtomicU64 = AtomicU64::new(0);
pub(super) static STARTED: Mutex<Option<JobMeta>> = Mutex::new(None);
pub(super) static RESULTS: Mutex<Vec<JobOutput>> = Mutex::new(Vec::new());

/// 云端任务类型（用于进度胶囊文案与完成提示）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobKind {
    Translate,
    TranslateImage,
    Ocr,
    Formula,
    FormulaOmml,
    Document,
}

impl JobKind {
    /// 后台请求进行中时显示的胶囊提示文案。
    pub const fn progress_label(self) -> &'static str {
        match self {
            Self::Ocr => "云端 OCR 识别中…",
            Self::TranslateImage => "正在看图直译…",
            Self::Translate => "正在翻译…",
            Self::Formula => "正在识别公式…",
            Self::FormulaOmml => "正在识别 Word 公式…",
            Self::Document => "正在识别文档…",
        }
    }

    /// 请求完成后的简短状态提示前缀。
    pub const fn done_label(self) -> &'static str {
        match self {
            Self::Ocr => "云端 OCR 完成",
            Self::TranslateImage => "看图直译完成",
            Self::Translate => "翻译完成",
            Self::Formula => "公式识别完成",
            Self::FormulaOmml => "Word 公式 (OMML) 识别完成",
            Self::Document => "文档识别完成",
        }
    }
}

/// 已启动的云端任务元数据（在发起 HTTP 请求前投递给主窗口显示进度胶囊）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobMeta {
    pub generation: u64,
    pub kind: JobKind,
    pub label: &'static str,
}

/// 后台云端任务完成结果（携带任务代次 `generation`，已取消或被新任务覆盖的旧结果自动丢弃）。
#[derive(Debug)]
pub struct JobOutput {
    pub generation: u64,
    pub kind: JobKind,
    pub result: Result<String, String>,
    pub(crate) ticket: crate::output::clipboard::CopyTicket,
    pub(crate) layout: Option<(tiny_skia::Pixmap, crate::ocr::OcrDocument)>,
}

/// 递增并返回新的活跃云端任务代次（永不为 0）。
pub fn next_gen() -> u64 {
    ACTIVE_GEN.fetch_add(1, Ordering::AcqRel) + 1
}

/// 当前活跃云端任务代次。
pub fn active_gen() -> u64 {
    ACTIVE_GEN.load(Ordering::Acquire)
}

/// 判断给定任务代次是否仍是当前最新且未被取消的任务。
pub fn is_active(generation: u64) -> bool {
    generation != 0 && ACTIVE_GEN.load(Ordering::Acquire) == generation
}

/// 取消当前在途云端任务：推进任务代次并清空旧排队状态与结果，返回新代次。
pub fn cancel_current() -> u64 {
    let next = next_gen();
    if let Ok(mut started) = STARTED.lock() {
        *started = None;
    }
    if let Ok(mut results) = RESULTS.lock() {
        results.retain(|item| item.generation == next);
    }
    next
}

/// 启动和改设置后同步当前翻译配置，供识别操作条判断要不要显示「翻译」。
pub fn set_config(cfg: &TranslateConfig) {
    if let Ok(mut active) = ACTIVE.lock() {
        *active = cfg.enabled().then(|| cfg.clone());
    }
}

/// 启动和改设置后同步当前云端 OCR 配置。
pub fn set_cloud_ocr_config(cfg: &CloudOcrConfig) {
    if let Ok(mut active) = ACTIVE_CLOUD_OCR.lock() {
        *active = cfg.clone();
    }
}

/// 读取当前已同步的云端 OCR 配置快照。
pub fn cloud_ocr_config() -> CloudOcrConfig {
    ACTIVE_CLOUD_OCR.lock().map(|active| active.clone()).unwrap_or_default()
}

/// 当前选择的识字引擎。
pub fn cloud_ocr_engine() -> CloudOcrEngine {
    cloud_ocr_config().engine
}

/// 翻译接口是否已配置。
pub fn available() -> bool {
    ACTIVE.lock().is_ok_and(|active| active.is_some())
}

/// 读取当前已同步的翻译配置快照（未配置返回 `None`）。
pub fn active_config() -> Option<TranslateConfig> {
    ACTIVE.lock().ok().and_then(|active| active.clone())
}

/// Mistral OCR 是否已配置密钥与有效模型名。
pub fn mistral_ocr_configured() -> bool {
    cloud_ocr_config().mistral_configured()
}

/// 指定识字引擎对应的云端通道是否就绪: `MistralOcr` 检查 Mistral 密钥, `VisionLlm` 检查视觉模型接口, `Local` 返回 `false`。
pub fn cloud_ocr_ready_for_engine(engine: CloudOcrEngine) -> bool {
    match engine {
        CloudOcrEngine::Local => false,
        CloudOcrEngine::MistralOcr => cloud_ocr_config().mistral_configured(),
        CloudOcrEngine::VisionLlm => available(),
    }
}

/// 任意云端识字通道是否已配置：已填 Mistral OCR 密钥，或已配置视觉模型接口。
pub fn cloud_ocr_configured() -> bool {
    cloud_ocr_config().mistral_configured() || available()
}

/// 云端识字是否可用（与 `cloud_ocr_configured` 一致）。
pub fn cloud_ocr_available() -> bool {
    cloud_ocr_configured()
}

/// 是否启用了「直接识图翻译」（要求视觉模型接口已配置且开关打开）。
pub fn vision_translate_enabled() -> bool {
    ACTIVE
        .lock()
        .is_ok_and(|active| active.as_ref().is_some_and(|cfg| cfg.vision_translate))
}

pub(super) fn post_started(target: usize, meta: JobMeta) {
    if let Ok(mut started) = STARTED.lock() {
        *started = Some(meta.clone());
    }
    if let Ok(mut results) = RESULTS.lock() {
        results.retain(|item| item.generation == meta.generation);
    }
    if target == 0 {
        return;
    }
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
            Some(windows::Win32::Foundation::HWND(target as *mut _)),
            crate::app::WM_TRANSLATE_STARTED,
            windows::Win32::Foundation::WPARAM(meta.generation as usize),
            windows::Win32::Foundation::LPARAM(0),
        );
    }
}

#[cfg(test)]
pub(super) fn record_done(generation: u64, kind: JobKind, result: Result<String, String>) -> bool {
    store_answer(
        generation,
        kind,
        crate::output::clipboard::CopyTicket::observe(false),
        result.map(Into::into),
    )
}

fn store_answer(
    generation: u64,
    kind: JobKind,
    ticket: crate::output::clipboard::CopyTicket,
    answer: Result<adapters::Answer, String>,
) -> bool {
    if !is_active(generation) {
        return false;
    }
    if let Ok(mut results) = RESULTS.lock() {
        if !is_active(generation) {
            return false;
        }
        results.retain(|item| item.generation == generation);
        let (result, layout) = match answer {
            Ok(reply) => (Ok(reply.text), reply.layout),
            Err(e) => (Err(e), None),
        };
        results.push(JobOutput {
            ticket,
            layout,
            generation,
            kind,
            result,
        });
        return true;
    }
    false
}

fn post_done(
    target: usize,
    msg: u32,
    generation: u64,
    kind: JobKind,
    ticket: crate::output::clipboard::CopyTicket,
    result: Result<adapters::Answer, String>,
) {
    if !store_answer(generation, kind, ticket, result) || target == 0 {
        return;
    }
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
            Some(windows::Win32::Foundation::HWND(target as *mut _)),
            msg,
            windows::Win32::Foundation::WPARAM(generation as usize),
            windows::Win32::Foundation::LPARAM(0),
        );
    }
}

/// 在后台执行 `job`：发起请求前先向 `notify` 投递 `WM_TRANSLATE_STARTED` 显示实时进度胶囊，
/// 完成后投递 `msg`，由主窗口调 [`take_output`] 取结果。
/// `Job::Ocr` 在选择 Mistral OCR 时不依赖 `[translate]` 是否配置。
pub fn spawn(job: Job, notify: windows::Win32::Foundation::HWND, msg: u32) {
    spawn_with_ticket(job, notify, msg, crate::output::clipboard::CopyTicket::begin(false));
}

pub(crate) fn spawn_with_ticket(
    job: Job,
    notify: windows::Win32::Foundation::HWND,
    msg: u32,
    ticket: crate::output::clipboard::CopyTicket,
) {
    let target = notify.0 as usize;
    let kind = job.kind();
    let cfg = active_config();
    let cloud = cloud_ocr_config();
    let generation = next_gen();
    post_started(
        target,
        JobMeta {
            generation,
            kind,
            label: kind.progress_label(),
        },
    );
    std::thread::spawn(move || {
        let result = (|| {
            if !is_active(generation) {
                return Err("已取消".to_string());
            }
            // 明确选中 Mistral 时严格使用它的独立连接。
            if !(matches!(job, Job::Ocr(_)) && cloud.engine == CloudOcrEngine::MistralOcr)
                && let Some(reply) = adapters::execute(&job, cfg.as_ref(), generation)?
            {
                return Ok(reply);
            }
            let text = match &job {
                Job::Ocr(png) => run_ocr_for_gen(&cloud, cfg.as_ref(), png, Some(generation)),
                _ => run_for_gen(cfg.as_ref().ok_or("请先在设置中配置模型")?, &job, Some(generation)),
            }?;
            Ok(text.into())
        })();
        post_done(target, msg, generation, kind, ticket, result);
    });
}

/// 取出当前最新的已启动云端任务信息（若任务已被取消或被新任务覆盖则返回 `None`）。
pub fn take_started() -> Option<JobMeta> {
    let cur = active_gen();
    let mut started = STARTED.lock().ok()?;
    let meta = started.take()?;
    (meta.generation == cur).then_some(meta)
}

/// 取出当前活跃任务代次的完成输出，自动丢弃已取消或过期的旧结果。
pub fn take_output() -> Option<JobOutput> {
    let cur = active_gen();
    let mut results = RESULTS.lock().ok()?;
    while !results.is_empty() {
        let item = results.remove(0);
        if item.generation == cur {
            return Some(item);
        }
    }
    None
}

#[allow(dead_code)]
pub fn take_result() -> Option<Result<String, String>> {
    take_output().map(|item| item.result)
}
