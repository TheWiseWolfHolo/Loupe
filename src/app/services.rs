// SPDX-License-Identifier: GPL-3.0-only
//! 用户从托盘选择协议。复制模板、导入模板和启用服务是独立动作。
use super::{
    App,
    popmenu::{self, Item},
};
use crate::output::{clipboard::CopyTicket, read_text_from_clipboard};
use crate::translate::adapters::catalog::{self, Task};
use windows::Win32::UI::WindowsAndMessaging::{
    IDYES, MB_DEFBUTTON2, MB_ICONERROR, MB_ICONQUESTION, MB_OK, MB_YESNO, MessageBoxW,
};
use windows::core::{HSTRING, w};

const SAMPLES: [(&str, &str); 3] = [
    (
        "复制云端识字模板",
        r#"{"version":1,"name":"按行识字","task":"ocr","request":{"path":"/ocr","auth":"bearer","body":{"model":"$model","image":"$image"},"result":"/data/lines","lines":{"text":"/text","bounds":"/bbox","score":"/score"}}}"#,
    ),
    (
        "复制文字翻译模板",
        r#"{"version":1,"name":"文本接口","task":"translate","request":{"path":"/translate","auth":"x_api_key","body":{"text":"$text","target":"$target","model":"$model"},"result":"/data/translation"}}"#,
    ),
    (
        "复制离线清理模板",
        r#"{"version":1,"name":"清理空白与重复行","task":"local_text","steps":["trim_lines","drop_empty","normalize_spaces","unique_lines"]}"#,
    ),
];

fn builtin_text(text: &str, join: bool) -> Result<String, String> {
    let value = if join {
        text.lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    } else {
        let mut seen = std::collections::HashSet::new();
        text.lines()
            .filter(|&line| seen.insert(line))
            .collect::<Vec<_>>()
            .join("\n")
    };
    if value.is_empty() {
        return Err("处理后没有文字，已保留剪贴板".into());
    }
    Ok(value)
}

/// OCR 选区可直接走本地处理，跳过复制原文再切到托盘的步骤。
pub(crate) fn local_text(
    owner: windows::Win32::Foundation::HWND,
    palette: &'static crate::theme::Palette,
    text: &str,
) -> Result<Option<String>, String> {
    let profiles: Vec<_> = catalog::entries()?
        .into_iter()
        .filter(|e| e.spec.task == Task::LocalText)
        .collect();
    let mut page = 0usize;
    loop {
        let mut options = vec![Item::new(1, "合并换行并复制"), Item::new(2, "去掉重复行并复制")];
        if page > 0 {
            options.push(Item::new(3, "上一页"));
        }
        for (i, e) in profiles.iter().enumerate().skip(page * 10).take(10) {
            options.push(Item::owned(100 + i, format!("{}并复制", e.spec.name)));
        }
        if profiles.len() > (page + 1) * 10 {
            options.push(Item::new(4, "下一页"));
        }
        match popmenu::popup(owner, options, palette) {
            Some(i @ 1..=2) => return builtin_text(text, i == 1).map(Some),
            Some(3) => page = page.saturating_sub(1),
            Some(4) => page += 1,
            Some(i) if i >= 100 && i - 100 < profiles.len() => return profiles[i - 100].spec.local(text).map(Some),
            _ => return Ok(None),
        }
    }
}

impl App {
    pub(super) fn show_services(&self) {
        if let Err(e) = self.service_menu() {
            super::message_box(Some(self.hwnd), &e, MB_OK | MB_ICONERROR);
        }
    }

    fn service_menu(&self) -> Result<(), String> {
        let palette = crate::theme::palette(crate::theme::resolve(self.config.theme));
        let entries = catalog::entries()?;
        let mut page = 0;
        let index = loop {
            let mut items = vec![
                Item::new(1, "从剪贴板导入 JSON 模板…"),
                Item::new(2, "协议格式与示例…"),
                Item::new(3, "合并剪贴板文字的换行"),
                Item::new(4, "去掉剪贴板文字的重复行"),
            ];
            for (i, e) in entries.iter().enumerate().skip(page * 8).take(8) {
                items.push(
                    Item::owned(100 + i, format!("{} · {}…", e.spec.task.label(), e.spec.name))
                        .with_checked(e.enabled()),
                );
            }
            if page > 0 {
                items.push(Item::new(5, "上一页"));
            }
            if (page + 1) * 8 < entries.len() {
                items.push(Item::new(6, "下一页"));
            }
            match popmenu::popup(self.hwnd, items, palette) {
                Some(1) => {
                    let raw = read_text_from_clipboard().ok_or("剪贴板里没有 JSON 模板")?;
                    catalog::import(&raw)?;
                    super::message_box(
                        Some(self.hwnd),
                        "模板已导入。请在服务协议菜单里选择模板启用，密钥只在模型设置里填写。",
                        MB_OK,
                    );
                    return Ok(());
                }
                Some(2) => {
                    let mut options = SAMPLES
                        .iter()
                        .enumerate()
                        .map(|(n, (title, _))| Item::new(n + 1, title))
                        .collect::<Vec<_>>();
                    options.push(Item::new(4, "查看模板字段…"));
                    match popmenu::popup(self.hwnd, options, palette) {
                        Some(i @ 1..=3) => return CopyTicket::begin(false).text(SAMPLES[i - 1].1),
                        Some(4) => super::message_box(Some(self.hwnd), HELP, MB_OK),
                        _ => {}
                    }
                    return Ok(());
                }
                Some(i @ 3..=4) => {
                    let ticket = CopyTicket::begin(crate::output::clipboard::private_content());
                    let text = read_text_from_clipboard().ok_or("剪贴板没有文字")?;
                    return ticket.text(&builtin_text(&text, i == 3)?);
                }
                Some(5) => page = page.saturating_sub(1),
                Some(6) => page += 1,
                Some(id) if id >= 100 => break id - 100,
                _ => return Ok(()),
            }
        };
        let entry = entries.get(index).ok_or("模板不存在")?;
        let spec = &entry.spec;
        let local = spec.task == Task::LocalText;
        let title = if local {
            "处理剪贴板文字"
        } else if entry.enabled() {
            "停用并恢复内置协议"
        } else {
            "设为此任务的协议…"
        };
        let items = vec![
            Item::new(1, title),
            Item::new(2, "复制模板 JSON"),
            Item::new(3, "删除模板…"),
        ];
        match popmenu::popup(self.hwnd, items, palette) {
            Some(1) if local => {
                let ticket = CopyTicket::begin(crate::output::clipboard::private_content());
                ticket.text(&spec.local(&read_text_from_clipboard().ok_or("剪贴板没有文字")?)?)
            }
            Some(1) => {
                if !entry.enabled() {
                    let url = catalog::endpoint(spec, &self.config.translate)?;
                    let content = if matches!(spec.task, Task::Translate | Task::Paragraphs) {
                        "文字"
                    } else {
                        "选区图片"
                    };
                    let question = format!(
                        "启用「{}」处理{}？\n\n仅在调用此功能时将{}发往\n{}\n\n使用模型设置中的连接。请只启用可信模板。",
                        spec.name,
                        spec.task.label(),
                        content,
                        url
                    );
                    if !self.confirm_service(&question) {
                        return Ok(());
                    }
                }
                catalog::toggle(index, &self.config.translate)
            }
            Some(2) => CopyTicket::begin(false).text(&serde_json::to_string_pretty(spec).map_err(|e| e.to_string())?),
            Some(3) if self.confirm_service(&format!("删除模板「{}」？", spec.name)) => catalog::remove(index),
            _ => Ok(()),
        }
    }

    fn confirm_service(&self, question: &str) -> bool {
        unsafe {
            MessageBoxW(
                Some(self.hwnd),
                &HSTRING::from(question),
                w!("Loupe"),
                MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
            ) == IDYES
        }
    }
}

const HELP: &str = "复制示例后编辑 JSON，再从剪贴板导入。模板请勿包含任何密钥。\n\ntask 可选 ocr、translate、translate_image、document、formula、paragraphs、local_text。\n请求使用设置中模型连接的地址加 path。auth 可选 bearer、api_key、x_api_key、google、none，model 留空时用原设置。\nbody 中整个字符串值可写 $model、$system、$text、$target、$image（PNG Base64）、$data_uri。\nresult 用 JSON Pointer 指向文本或行数组，行内用 lines.text、bounds 和 score 取值。坐标格式为 [左, 上, 右, 下]，无坐标时省略 bounds。\n选字时按 Ctrl+J 可直接使用本地模板。\n本地 steps 可用 trim_lines、normalize_spaces、drop_empty、unique_lines、join_lines、remove_line_breaks。";
