// SPDX-License-Identifier: GPL-3.0-only
//! 把截图历史索引交给本机 Agent 查询。只读，不触发识别。

use serde_json::{Value, json};

use super::AgentResult;
use crate::output::history::{self, HistoryEntry};

pub(crate) const DEFAULT_LIMIT: u32 = 10;
pub(crate) const MAX_LIMIT: u32 = 50;
const EXCERPT_CHARS: usize = 600;

pub(crate) fn search(query: &str, limit: u32) -> AgentResult {
    let entries = history::list_entries();
    let hits = history::search_entries(&entries, query);
    let limit = limit.clamp(1, MAX_LIMIT) as usize;
    let listed: Vec<Value> = hits
        .iter()
        .take(limit)
        .map(|&index| describe(&entries[index], query))
        .collect();
    Ok(json!({"total": hits.len(), "entries": listed}))
}

fn describe(entry: &HistoryEntry, query: &str) -> Value {
    json!({
        "path": history::shot_path(&entry.filename),
        "time": history::local_timestamp(entry.unix_ms),
        "width": entry.width,
        "height": entry.height,
        "process": entry.process,
        "title": entry.title,
        "ocr_indexed": entry.is_ocr_indexed(),
        "text": excerpt(&entry.ocr_text, query, EXCERPT_CHARS),
    })
}

/// 取一段不超过 `max` 个字符的文字，尽量把第一个命中的关键词留在里面。
fn excerpt(text: &str, query: &str, max: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max {
        return text.to_owned();
    }
    let lower = text.to_lowercase();
    let hit = query
        .split_whitespace()
        .filter_map(|token| lower.find(&token.to_lowercase()))
        .min()
        .map_or(0, |byte| lower[..byte].chars().count().min(chars.len()));
    let start = hit.saturating_sub(max / 4).min(chars.len() - max);
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.extend(&chars[start..start + max]);
    if start + max < chars.len() {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excerpt_keeps_short_text_and_centres_long_text_on_the_first_hit() {
        assert_eq!(excerpt("订单 4207", "4207", 20), "订单 4207");

        let long = format!("{}错误码 E4207{}", "前".repeat(100), "后".repeat(100));
        let cut = excerpt(&long, "e4207 不存在", 40);
        assert!(cut.contains("E4207"), "命中的关键词应留在摘录里：{cut}");
        assert!(cut.starts_with('…') && cut.ends_with('…'));
        assert_eq!(cut.chars().count(), 42);

        let head = excerpt(&long, "没有命中", 40);
        assert!(head.starts_with("前前") && head.ends_with('…'));
    }
}
