// SPDX-License-Identifier: GPL-3.0-only
//! 「保存」页路径模板的自绘单行输入框状态。
//!
//! 面板此前没有任何文本输入（的「自绘界面」一路自绘），这里最小化实现：
//! 字符数组 + 光标下标，支持插入 / 退格 / 删除 / 左右 / Home / End / 粘贴 / IME 结果串。
//! **不做选中与鼠标定位光标**（路径模板通常只是改几个变量，输入完就走），
//! 点击输入框 = 光标置于末尾。

use super::Panel;
use super::controls::{RowId, RowKind};
use tiny_skia::Pixmap;
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::Input::Ime::{
    CANDIDATEFORM, CFS_CANDIDATEPOS, CFS_POINT, COMPOSITIONFORM, ImmGetContext, ImmReleaseContext,
    ImmSetCandidateWindow, ImmSetCompositionWindow,
};

/// 输入框内的编辑态（单行输入框与多行提示词编辑器共用）。
pub(crate) struct Editing {
    /// 正在编辑的是哪一行。
    field: RowId,
    /// 是否允许换行与多行编辑。
    multiline: bool,
    /// 多行提示词对应的槽位（切换槽位前提交用）。
    prompt_slot: Option<super::controls::PromptSlot>,
    chars: Vec<char>,
    caret: usize,
    /// 选区的另一端；和光标重合或为 `None` 时没有选区。
    anchor: Option<usize>,
    /// 鼠标按下后正在拖选。
    dragging: bool,
    /// 上一次点击的时间、落点与连击次数（单行双击全选；多行双击选词、三击全选）。
    last_click: Option<(std::time::Instant, usize, u8)>,
    /// 多行上下移动时记住的目标横坐标。
    preferred_x: Option<f32>,
    /// 软折行边界亲和：为 `true` 时将光标显示在上一视觉行尾而非下一视觉行首。
    caret_at_line_end: bool,
}

impl Editing {
    #[cfg(test)]
    pub(super) fn new(text: &str) -> Self {
        Self::for_field(RowId::QuickName, text)
    }

    #[cfg(test)]
    pub(super) fn new_multiline(text: &str) -> Self {
        Self::for_prompt(super::controls::PromptSlot::Translate, text)
    }

    pub(super) fn for_field(field: RowId, text: &str) -> Self {
        let chars: Vec<char> = text.chars().collect();
        Self {
            field,
            multiline: false,
            prompt_slot: None,
            caret: chars.len(),
            chars,
            anchor: None,
            dragging: false,
            last_click: None,
            preferred_x: None,
            caret_at_line_end: false,
        }
    }

    pub(super) fn for_prompt(slot: super::controls::PromptSlot, text: &str) -> Self {
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        let chars: Vec<char> = normalized.chars().collect();
        Self {
            field: RowId::PromptEditor,
            multiline: true,
            prompt_slot: Some(slot),
            caret: chars.len(),
            chars,
            anchor: None,
            dragging: false,
            last_click: None,
            preferred_x: None,
            caret_at_line_end: false,
        }
    }

    pub(super) fn field(&self) -> RowId {
        self.field
    }

    pub(super) fn is_multiline(&self) -> bool {
        self.multiline
    }

    pub(super) fn preferred_x(&self) -> Option<f32> {
        self.preferred_x
    }

    pub(super) fn set_preferred_x(&mut self, x: Option<f32>) {
        self.preferred_x = x;
    }

    pub(super) fn caret_at_line_end(&self) -> bool {
        self.caret_at_line_end
    }

    pub(super) fn set_caret_with_affinity(&mut self, at: usize, at_line_end: bool) {
        self.caret = at.min(self.chars.len());
        self.caret_at_line_end = at_line_end;
    }

    /// 选区 `[start, end)`；没有选中内容时为 `None`。
    pub(super) fn selection(&self) -> Option<(usize, usize)> {
        let anchor = self.anchor?;
        (anchor != self.caret).then(|| (anchor.min(self.caret), anchor.max(self.caret)))
    }

    pub(super) fn selected_text(&self) -> Option<String> {
        self.selection().map(|(a, b)| self.chars[a..b].iter().collect())
    }

    pub(super) fn select_all(&mut self) {
        self.anchor = Some(0);
        self.caret = self.chars.len();
        self.preferred_x = None;
        self.caret_at_line_end = false;
    }

    /// 删掉选中的内容，返回是否删了东西。
    pub(super) fn delete_selection(&mut self) -> bool {
        let Some((a, b)) = self.selection() else {
            self.anchor = None;
            return false;
        };
        self.chars.drain(a..b);
        self.caret = a;
        self.anchor = None;
        self.preferred_x = None;
        self.caret_at_line_end = false;
        true
    }

    /// 移动光标前调用：按住 Shift 时从当前位置起选，否则收起选区。
    pub(super) fn before_move(&mut self, extend: bool) {
        if !extend {
            self.anchor = None;
        } else if self.anchor.is_none() {
            self.anchor = Some(self.caret);
        }
    }

    /// 单行鼠标按下：光标落到 `at`，并从这里起选；短时间内在同一处再按一次算双击，全选。
    pub(super) fn press(&mut self, at: usize) {
        let now = std::time::Instant::now();
        let clamped = at.min(self.chars.len());
        let double = self
            .last_click
            .is_some_and(|(t, pos, _)| pos == clamped && now.duration_since(t).as_millis() < 500);
        self.set_caret(clamped);
        if double {
            self.select_all();
            self.dragging = false;
            self.last_click = None;
        } else {
            self.anchor = Some(self.caret);
            self.dragging = true;
            self.last_click = Some((now, self.caret, 1));
        }
    }

    /// 多行鼠标按下：单击落光标起拖选；双击选中所在词/词段；三击全选。
    pub(super) fn press_multiline(&mut self, at: usize, at_line_end: bool) {
        let now = std::time::Instant::now();
        let clamped = at.min(self.chars.len());
        let clicks = match self.last_click {
            Some((t, pos, c)) if pos == clamped && now.duration_since(t).as_millis() < 500 => c.saturating_add(1),
            _ => 1,
        };
        self.set_caret_with_affinity(clamped, at_line_end);
        self.preferred_x = None;
        if clicks >= 3 {
            self.select_all();
            self.dragging = false;
            self.last_click = None;
        } else if clicks == 2 {
            let (a, b) = word_bounds(&self.chars, clamped);
            self.anchor = Some(a);
            self.caret = b;
            self.caret_at_line_end = false;
            self.dragging = false;
            self.last_click = Some((now, clamped, 2));
        } else {
            self.anchor = Some(self.caret);
            self.dragging = true;
            self.last_click = Some((now, clamped, 1));
        }
    }

    pub(super) fn dragging(&self) -> bool {
        self.dragging
    }

    pub(super) fn stop_drag(&mut self) {
        self.dragging = false;
    }

    pub(super) fn value(&self) -> String {
        self.chars.iter().collect()
    }

    pub(super) fn chars(&self) -> &[char] {
        &self.chars
    }

    pub(super) fn caret(&self) -> usize {
        self.caret
    }

    /// 插入一段文本（粘贴 / IME 结果串）：单行拒收控制字符，多行规范化 `\r\n` 为 `\n` 并保留换行。
    pub(super) fn insert_str(&mut self, s: &str) {
        let add: Vec<char> = if self.multiline {
            s.replace("\r\n", "\n")
                .replace('\r', "\n")
                .chars()
                .filter(|c| *c == '\n' || !c.is_control())
                .collect()
        } else {
            s.chars().filter(|c| !c.is_control()).collect()
        };
        if add.is_empty() {
            return;
        }
        self.delete_selection();
        let tail = self.chars.split_off(self.caret);
        self.chars.extend(add);
        self.caret = self.chars.len();
        self.chars.extend(tail);
        self.preferred_x = None;
        self.caret_at_line_end = false;
    }

    /// 在光标处插入换行符（多行模式 Enter 键用）。
    pub(super) fn insert_newline(&mut self) {
        self.delete_selection();
        self.chars.insert(self.caret, '\n');
        self.caret += 1;
        self.preferred_x = None;
        self.caret_at_line_end = false;
    }

    pub(super) fn backspace(&mut self) {
        if self.delete_selection() {
            return;
        }
        if self.caret > 0 {
            self.caret -= 1;
            self.chars.remove(self.caret);
            self.preferred_x = None;
            self.caret_at_line_end = false;
        }
    }

    pub(super) fn delete(&mut self) {
        if self.delete_selection() {
            return;
        }
        if self.caret < self.chars.len() {
            self.chars.remove(self.caret);
            self.preferred_x = None;
            self.caret_at_line_end = false;
        }
    }

    pub(super) fn left(&mut self) {
        self.caret = self.caret.saturating_sub(1);
        self.preferred_x = None;
        self.caret_at_line_end = false;
    }

    pub(super) fn right(&mut self) {
        self.caret = (self.caret + 1).min(self.chars.len());
        self.preferred_x = None;
        self.caret_at_line_end = false;
    }

    pub(super) fn set_caret(&mut self, at: usize) {
        self.caret = at.min(self.chars.len());
        self.preferred_x = None;
        self.caret_at_line_end = false;
    }

    pub(super) fn home(&mut self) {
        self.caret = 0;
        self.preferred_x = None;
        self.caret_at_line_end = false;
    }

    pub(super) fn end(&mut self) {
        self.caret = self.chars.len();
        self.preferred_x = None;
        self.caret_at_line_end = false;
    }
}

/// 字符词类（用于多行双击选词）。
fn word_class(c: char) -> u8 {
    if c == '\n' {
        0
    } else if c.is_whitespace() {
        1
    } else if c.is_ascii_alphanumeric() || c == '_' {
        2
    } else if c.is_ascii_punctuation()
        || matches!(
            c,
            '，' | '。' | '；' | '：' | '、' | '！' | '？' | '（' | '）' | '「' | '」' | '《' | '》' | '·'
        )
    {
        3
    } else {
        4
    }
}

/// 返回多行文本中 `at` 所在词段的 `[start, end)`。
fn word_bounds(chars: &[char], at: usize) -> (usize, usize) {
    if chars.is_empty() {
        return (0, 0);
    }
    let idx = if at < chars.len() && chars[at] != '\n' {
        at
    } else {
        at.saturating_sub(1)
    };
    let cls = word_class(chars[idx]);
    if cls == 0 {
        return (0, chars.len());
    }
    let mut a = idx;
    while a > 0 && word_class(chars[a - 1]) == cls {
        a -= 1;
    }
    let mut b = idx + 1;
    while b < chars.len() && word_class(chars[b]) == cls {
        b += 1;
    }
    (a, b)
}

/// 开始编辑：取当前生效模板作为初值（未配置时就是遗留命名模板推导出来的那个）。
pub(super) fn begin(panel: &mut Panel) {
    begin_field(panel, RowId::QuickName);
}

/// 是否密钥类字段（未编辑时掩码为圆点）。
fn is_secret(id: RowId) -> bool {
    matches!(id, RowId::TranslateKey | RowId::MistralKey)
}

/// 某个输入框当前的值。
fn field_value(panel: &Panel, id: RowId) -> String {
    let t = &panel.config.translate;
    let c = &panel.config.cloud_ocr;
    match id {
        RowId::TranslateBase => t.base_url.clone(),
        RowId::TranslateModel => t.model.clone(),
        RowId::TranslateKey => t.api_key.clone(),
        RowId::TranslateTarget => t.target.clone(),
        RowId::TranslateFallback => t.fallback_target_lang.clone(),
        RowId::MistralBase => c.mistral_base_url.clone(),
        RowId::MistralModel => c.mistral_model.clone(),
        RowId::MistralKey => c.mistral_api_key.clone(),
        RowId::PromptEditor => panel.prompt_slot.effective_text(t),
        _ => super::savepage::file_name(panel),
    }
}

pub(super) fn begin_field(panel: &mut Panel, id: RowId) {
    commit(panel);
    let text = field_value(panel, id);
    panel.editing = Some(if id == RowId::PromptEditor {
        Editing::for_prompt(panel.prompt_slot, &text)
    } else {
        Editing::for_field(id, &text)
    });
    sync_ime_pos(panel);
}

/// 结束编辑并写回工作副本：清空模板 = 回到「未配置」（按遗留命名模板推导），
/// 提示词留空或与内置默认一致则写空串，否则原样保留多行文本。
pub(super) fn commit(panel: &mut Panel) {
    let Some(e) = panel.editing.take() else {
        return;
    };
    let text = e.value();
    let trimmed = text.trim().to_string();
    let changed = match e.field {
        RowId::TranslateBase => set_if_changed(&mut panel.config.translate.base_url, trimmed),
        RowId::TranslateModel => set_if_changed(&mut panel.config.translate.model, trimmed),
        RowId::TranslateKey => set_if_changed(&mut panel.config.translate.api_key, trimmed),
        RowId::TranslateTarget => set_if_changed(&mut panel.config.translate.target, trimmed),
        RowId::TranslateFallback => set_if_changed(&mut panel.config.translate.fallback_target_lang, trimmed),
        RowId::MistralBase => set_if_changed(&mut panel.config.cloud_ocr.mistral_base_url, trimmed),
        RowId::MistralModel => set_if_changed(&mut panel.config.cloud_ocr.mistral_model, trimmed),
        RowId::MistralKey => set_if_changed(&mut panel.config.cloud_ocr.mistral_api_key, trimmed),
        RowId::PromptEditor => {
            let slot = e.prompt_slot.unwrap_or(panel.prompt_slot);
            let next = slot.normalize_for_save(&text);
            set_if_changed(slot.stored_mut(&mut panel.config.translate), next)
        }
        _ => {
            let next = if text.trim().is_empty() { None } else { Some(text) };
            if panel.config.quick_save.name != next {
                panel.config.quick_save.name = next;
                panel.config_dirty = true;
            }
            return;
        }
    };
    if changed {
        panel.config_dirty = true;
        panel.sync_ai_config();
    }
}

fn set_if_changed(slot: &mut String, next: String) -> bool {
    if *slot != next {
        *slot = next;
        true
    } else {
        false
    }
}

/// 把输入法候选框锚到自绘光标处（坐标为客户区，面板无边框时与窗口坐标同源）。
/// 与覆盖层文本输入（`overlay::ime`）同一套做法：`CFS_CANDIDATEPOS` + `CFS_POINT`。
pub(super) fn sync_ime_pos(panel: &Panel) {
    let Some(e) = panel.editing.as_ref() else {
        return;
    };
    let Some(row) = field_row(panel, e.field) else {
        return;
    };
    let (x, y) = if row.kind == RowKind::MultiLineText {
        super::multiline::ime_anchor(panel, &row, e)
    } else {
        let s = panel.scale;
        let spec = field_font(s);
        let pad = (10.0 * s) as i32;
        let inner_w = (row.control.w as f32 - pad as f32 * 2.0).max(16.0);
        let (_, _, caret_x) = visible_range(e, inner_w, &|t| crate::render::text::measure(t, &spec).0);
        let clamped_x = (row.control.x + pad + caret_x.round() as i32).clamp(
            row.control.x + pad,
            (row.control.x + row.control.w - pad).max(row.control.x + pad),
        );
        (clamped_x, row.control.y + row.control.h)
    };
    unsafe {
        let ctx = ImmGetContext(panel.hwnd);
        if ctx.0.is_null() {
            return;
        }
        let candidate = CANDIDATEFORM {
            dwIndex: 0,
            dwStyle: CFS_CANDIDATEPOS,
            ptCurrentPos: POINT { x, y },
            rcArea: Default::default(),
        };
        let composition = COMPOSITIONFORM {
            dwStyle: CFS_POINT,
            ptCurrentPos: POINT { x, y },
            rcArea: Default::default(),
        };
        let _ = ImmSetCandidateWindow(ctx, &candidate);
        let _ = ImmSetCompositionWindow(ctx, &composition);
        let _ = ImmReleaseContext(panel.hwnd, ctx);
    }
}

/// 当前布局里某个输入框所在的行（IME 锚点与命中都用它）。
fn field_row(panel: &Panel, id: RowId) -> Option<super::controls::Row> {
    let layout = panel.layout();
    layout.items.into_iter().find_map(|it| match it {
        super::controls::Item::Row(r)
            if r.id == id && matches!(r.kind, RowKind::TextInput | RowKind::MultiLineText) =>
        {
            Some(r)
        }
        _ => None,
    })
}

/// 当前页上被点中的输入框。
fn input_at(panel: &Panel, x: i32, y: i32) -> Option<super::controls::Row> {
    let layout = panel.layout();
    layout.items.into_iter().find_map(|it| match it {
        super::controls::Item::Row(r)
            if matches!(r.kind, RowKind::TextInput | RowKind::MultiLineText)
                && crate::overlay::geometry::in_rect(r.control, x, y) =>
        {
            Some(r)
        }
        _ => None,
    })
}

/// 输入框里的等宽字体。
fn field_font(s: f32) -> crate::render::text::FontSpec {
    crate::render::text::FontSpec::mono(13.0 * s)
}

/// 可见区的起点：光标始终留在框内，所以先保证「起点到光标」这一段放得下。
/// 宽度随起点右移单调递减，用二分找最小的可行起点。
fn visible_start(e: &Editing, inner_w: f32, measure: &dyn Fn(&str) -> f32) -> usize {
    let (chars, caret) = (e.chars(), e.caret());
    let budget = inner_w - 8.0;
    let (mut lo, mut hi) = (0usize, caret);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let prefix: String = chars[mid..caret].iter().collect();
        if measure(&prefix) <= budget {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    lo
}

/// 可见区 `[起点, 终点)` 与光标相对起点的横向偏移（纯函数，便于单测）。
pub(super) fn visible_range(e: &Editing, inner_w: f32, measure: &dyn Fn(&str) -> f32) -> (usize, usize, f32) {
    let (chars, caret) = (e.chars(), e.caret());
    let start = visible_start(e, inner_w, measure);
    let mut out: String = chars[start..caret].iter().collect();
    let caret_x = measure(&out);
    let mut end = caret;
    while end < chars.len() {
        out.push(chars[end]);
        if measure(&out) > inner_w {
            break;
        }
        end += 1;
    }
    (start, end, caret_x)
}

/// 输入框里「看得见的那一段」与光标偏移。
#[cfg(test)]
pub(super) fn visible_slice(e: &Editing, inner_w: f32, measure: &dyn Fn(&str) -> f32) -> (String, f32) {
    let (start, end, caret_x) = visible_range(e, inner_w, measure);
    (e.chars()[start..end].iter().collect(), caret_x)
}

/// 横向偏移 `target`（相对可见区起点）最接近的光标位置。
pub(super) fn caret_at(e: &Editing, inner_w: f32, target: f32, measure: &dyn Fn(&str) -> f32) -> usize {
    let chars = e.chars();
    let start = visible_start(e, inner_w, measure);
    let (mut best, mut best_d) = (start, f32::MAX);
    let mut run = String::new();
    for i in start..=chars.len() {
        let w = measure(&run);
        let d = (w - target).abs();
        if d < best_d {
            (best, best_d) = (i, d);
        } else if w > target {
            break;
        }
        if let Some(c) = chars.get(i) {
            run.push(*c);
        }
    }
    best
}

/// 把模板切成片段 `(起点, 终点, 是否变量)`。变量是一对 `$` 夹着字母数字，片段含两侧的 `$`。
pub(super) fn segments(chars: &[char]) -> Vec<(usize, usize, bool)> {
    let n = chars.len();
    let (mut out, mut lit, mut i) = (Vec::new(), 0usize, 0usize);
    while i < n {
        if chars[i] == '$'
            && let Some(j) = (i + 1..n).find(|&j| chars[j] == '$')
            && j > i + 1
            && chars[i + 1..j].iter().all(char::is_ascii_alphanumeric)
        {
            if lit < i {
                out.push((lit, i, false));
            }
            out.push((i, j + 1, true));
            i = j + 1;
            lit = i;
            continue;
        }
        i += 1;
    }
    if lit < n {
        out.push((lit, n, false));
    }
    out
}

/// 点在输入框里：还没在编辑就进入编辑，然后把光标放到点击处。返回是否命中输入框。
pub(super) fn click(panel: &mut Panel, x: i32, y: i32) -> bool {
    let Some(row) = input_at(panel, x, y) else {
        return false;
    };
    panel.focused = Some(row.id);
    if row.kind == RowKind::MultiLineText {
        super::multiline::click(panel, &row, x, y);
        return true;
    }
    let s = panel.scale;
    let spec = field_font(s);
    let pad = (10.0 * s) as i32;
    let inner_w = (row.control.w - pad * 2) as f32;
    let measure = |t: &str| crate::render::text::measure(t, &spec).0;
    if panel.editing.as_ref().is_none_or(|e| e.field != row.id) {
        let target = (x - row.control.x - pad) as f32;
        let at = if row.id == RowId::QuickName {
            // 还没在编辑时框里画的是变量标签：按标签排版换算出点中的是原文第几个字符
            let chars: Vec<char> = super::savepage::file_name(panel).chars().collect();
            Some(token_caret(&chars, target, s, &measure))
        } else if is_secret(row.id) {
            // 密钥未编辑时显示的是圆点，点击位置对不上原文：光标放末尾
            None
        } else {
            let mut e = Editing::for_field(row.id, &field_value(panel, row.id));
            e.home();
            Some(caret_at(&e, inner_w, target, &measure))
        };
        begin_field(panel, row.id);
        if let Some(e) = panel.editing.as_mut() {
            let at = at.unwrap_or(e.chars().len());
            e.home();
            e.press(at);
        }
        sync_ime_pos(panel);
        return true;
    }
    if let Some(e) = panel.editing.as_mut() {
        let at = caret_at(e, inner_w, (x - row.control.x - pad) as f32, &measure);
        e.press(at);
    }
    sync_ime_pos(panel);
    true
}

/// 按着鼠标移动：把选区拖到 `(x, y)` 处。返回是否需要重绘。
pub(super) fn drag(panel: &mut Panel, x: i32, y: i32, button_down: bool) -> bool {
    let Some(field) = panel.editing.as_ref().filter(|e| e.dragging()).map(|e| e.field) else {
        return false;
    };
    if !button_down {
        if let Some(e) = panel.editing.as_mut() {
            e.stop_drag();
        }
        return false;
    }
    let Some(row) = field_row(panel, field) else {
        return false;
    };
    if row.kind == RowKind::MultiLineText {
        return super::multiline::drag(panel, &row, x, y);
    }
    let s = panel.scale;
    let spec = field_font(s);
    let pad = (10.0 * s) as i32;
    let inner_w = (row.control.w - pad * 2) as f32;
    let measure = |t: &str| crate::render::text::measure(t, &spec).0;
    let Some(e) = panel.editing.as_mut() else {
        return false;
    };
    let at = caret_at(e, inner_w, (x - row.control.x - pad) as f32, &measure);
    let moved = at != e.caret();
    e.set_caret(at);
    moved
}

/// 画输入框（供 `savepage::draw` 调用）：液态玻璃内凹槽 + 聚焦光学蓝高光棱边 + 文本 + 光标。
pub(super) fn draw(pixmap: &mut Pixmap, panel: &Panel, row: &super::controls::Row) {
    let p = panel.palette;
    let s = panel.scale;
    let dark = p.bg[0] < 128;
    let active = panel.editing.as_ref().filter(|e| e.field == row.id);
    let editing = active.is_some();
    crate::render::glass::render_glass_lens(
        pixmap,
        row.control,
        (row.control.h as f32 * 0.36).min(10.0 * s),
        dark,
        s,
        crate::render::glass::LensStyle::Field { focused: editing },
    );
    let spec = field_font(s);
    let pad = (10.0 * s) as i32;
    let inner_w = (row.control.w - pad * 2) as f32;
    let x = (row.control.x + pad) as f32;
    let measure = |t: &str| crate::render::text::measure(t, &spec).0;
    let mut caret_w = 0.0;
    match active {
        // 编辑中显示原文：变量连同两侧的 `$` 用强调色，和普通字符分开
        Some(e) => {
            let (start, end, cx) = visible_range(e, inner_w, &measure);
            caret_w = cx;
            let chars = e.chars();
            if let Some((a, b)) = e.selection() {
                let (a, b) = (a.clamp(start, end), b.clamp(start, end));
                let lead: String = chars[start..a].iter().collect();
                let picked: String = chars[a..b].iter().collect();
                let top = row.control.y as f32 + 5.0 * s;
                let h = row.control.h as f32 - 10.0 * s;
                if let Some(band) = tiny_skia::Rect::from_xywh(x + measure(&lead), top, measure(&picked), h) {
                    pixmap.fill_rect(
                        band,
                        &crate::overlay::shape::paint_of(p.accent_soft),
                        tiny_skia::Transform::identity(),
                        None,
                    );
                }
            }
            for (a, b, is_var) in segments(chars) {
                let (a, b) = (a.max(start), b.min(end));
                if a >= b {
                    continue;
                }
                let lead: String = chars[start..a].iter().collect();
                let run: String = chars[a..b].iter().collect();
                let ink = if is_var { p.accent_text } else { p.text };
                let (rx, ry, rh) = (x + measure(&lead), row.control.y, row.control.h);
                super::draw::draw_spec_vcenter(pixmap, rx, ry, rh, &run, &spec, ink);
            }
        }
        None if row.id == RowId::QuickName => draw_tokens(pixmap, panel, row, x, inner_w, &spec),
        None => {
            let value = field_value(panel, row.id);
            let (shown, ink) = if value.is_empty() {
                (placeholder(panel, row.id), p.text_dim)
            } else if is_secret(row.id) {
                // 密钥不明文显示，只露末四位方便核对
                let tail: String = value
                    .chars()
                    .rev()
                    .take(4)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                (format!("••••••••{tail}"), p.text)
            } else {
                (value, p.text)
            };
            let shown = super::savepage::fit_tail(&shown, inner_w, &spec);
            super::draw::draw_spec_vcenter(pixmap, x, row.control.y, row.control.h, &shown, &spec, ink);
        }
    }
    if editing {
        // 光标：细竖条，随文字颜色
        let caret_x = x + caret_w;
        let top = row.control.y as f32 + 6.0 * s;
        let h = row.control.h as f32 - 12.0 * s;
        if let Some(bar) = tiny_skia::Rect::from_xywh(caret_x, top, 1.5 * s, h) {
            pixmap.fill_rect(
                bar,
                &crate::overlay::shape::paint_of(p.text),
                tiny_skia::Transform::identity(),
                None,
            );
        }
    }
}

/// 输入框为空时的灰色提示。
fn placeholder(panel: &Panel, id: RowId) -> String {
    match id {
        RowId::TranslateBase => panel.config.translate.format.default_base().to_string(),
        RowId::TranslateModel => "填了模型才启用翻译".into(),
        RowId::TranslateKey => "留空则读环境变量 LOUPE_TRANSLATE_KEY".into(),
        RowId::TranslateTarget => "简体中文".into(),
        RowId::TranslateFallback => "自动（填 none 关闭）".into(),
        RowId::MistralBase => crate::translate::DEFAULT_MISTRAL_BASE_URL.to_string(),
        RowId::MistralModel => crate::translate::DEFAULT_MISTRAL_MODEL.to_string(),
        RowId::MistralKey => "留空读取 LOUPE_OCR_KEY".into(),
        _ => String::new(),
    }
}

/// 变量标签的宽度（含两侧间隙），绘制与点击换算共用。
fn chip_width(name: &str, s: f32) -> f32 {
    let font = crate::render::text::FontSpec::ui_medium(12.0 * s);
    crate::render::text::measure(name, &font).0 + 18.0 * s
}

/// 标签排版下横向偏移 `target` 对应的原文光标位置：点在标签左半落到变量前，右半落到变量后。
fn token_caret(chars: &[char], target: f32, s: f32, measure: &dyn Fn(&str) -> f32) -> usize {
    let mut x = 0.0;
    for (a, b, is_var) in segments(chars) {
        let run: String = chars[a..b].iter().collect();
        let w = if is_var {
            chip_width(&run[1..run.len() - 1], s)
        } else {
            measure(&run)
        };
        if target < x + w {
            if is_var {
                return if target < x + w / 2.0 { a } else { b };
            }
            let mut lead = String::new();
            for (i, c) in chars[a..b].iter().enumerate() {
                let before = measure(&lead);
                lead.push(*c);
                if target < x + (before + measure(&lead)) / 2.0 {
                    return a + i;
                }
            }
            return b;
        }
        x += w;
    }
    chars.len()
}

/// 未编辑时的显示：普通字符照写，变量画成小标签（不带 `$`），一眼分得清哪段会被替换。
/// 放不下时退回显示原文的尾部。
fn draw_tokens(
    pixmap: &mut Pixmap,
    panel: &Panel,
    row: &super::controls::Row,
    x: f32,
    inner_w: f32,
    spec: &crate::render::text::FontSpec,
) {
    use crate::overlay::shape::rounded_rect;
    use crate::render::text::{FontSpec, measure};
    let (p, s) = (panel.palette, panel.scale);
    let text = super::savepage::file_name(panel);
    let chars: Vec<char> = text.chars().collect();
    let chip_font = FontSpec::ui_medium(12.0 * s);
    let gap = 3.0 * s;
    let parts: Vec<(String, bool, f32)> = segments(&chars)
        .into_iter()
        .map(|(a, b, is_var)| {
            if is_var {
                let name: String = chars[a + 1..b - 1].iter().collect();
                let w = chip_width(&name, s);
                (name, true, w)
            } else {
                let run: String = chars[a..b].iter().collect();
                let w = measure(&run, spec).0;
                (run, false, w)
            }
        })
        .collect();
    let (ry, rh) = (row.control.y, row.control.h);
    if parts.iter().map(|part| part.2).sum::<f32>() > inner_w {
        let tail = super::savepage::fit_tail(&text, inner_w, spec);
        super::draw::draw_spec_vcenter(pixmap, x, ry, rh, &tail, spec, p.text);
        return;
    }
    let chip_h = (20.0 * s) as i32;
    let mut cx = x;
    for (label, is_var, w) in parts {
        if is_var {
            let chip = crate::overlay::geometry::SelRect {
                x: (cx + gap) as i32,
                y: ry + (rh - chip_h) / 2,
                w: (w - gap * 2.0) as i32,
                h: chip_h,
            };
            rounded_rect(pixmap, chip, 5.0 * s, p.accent_soft, None);
            super::draw::draw_spec_centered(pixmap, chip, &label, &chip_font, p.accent_text);
        } else {
            super::draw::draw_spec_vcenter(pixmap, cx, ry, rh, &label, spec, p.text);
        }
        cx += w;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn measure(s: &str) -> f32 {
        s.chars().count() as f32 * 8.0
    }

    #[test]
    fn editing_moves_and_deletes_by_char() {
        let mut e = Editing::new("a中文");
        assert_eq!(e.caret(), 3, "光标应在末尾");
        e.left(); // 光标落在「中」「文」之间
        e.backspace(); // 删掉「中」
        assert_eq!(e.value(), "a文");
        assert_eq!(e.caret(), 1);
        e.delete(); // 删掉「文」
        assert_eq!(e.value(), "a");
        e.home();
        e.insert_str("x");
        assert_eq!(e.value(), "xa");
        e.end();
        assert_eq!(e.caret(), 2);
    }

    /// 粘贴 / IME 结果串里的换行与控制字符被拒收（单行输入框）。
    #[test]
    fn insert_str_drops_control_chars() {
        let mut e = Editing::new("");
        e.insert_str("D:\\shots\r\nx\u{7}");
        assert_eq!(e.value(), "D:\\shotsx");
    }

    /// 光标始终留在可见区内：长文本靠后编辑时，显式切出的是靠光标那一段。
    #[test]
    fn visible_slice_keeps_caret_in_view() {
        let mut e = Editing::new("D:\\a\\b\\c\\d\\e\\f\\g\\h\\i\\j\\k\\l\\m\\n\\o\\p");
        e.end();
        // 80px 只放得下 10 个字符
        let (shown, caret_x) = visible_slice(&e, 80.0, &measure);
        assert!(shown.chars().count() <= 10, "超出宽度：{shown:?}");
        assert!(caret_x <= 80.0, "光标应在框内：{caret_x}");
        // 光标在开头时从头显示
        e.home();
        let (head, caret_x) = visible_slice(&e, 80.0, &measure);
        assert!(head.starts_with("D:\\a"), "{head:?}");
        assert_eq!(caret_x, 0.0);
    }

    #[test]
    fn click_offset_maps_to_nearest_caret() {
        let mut e = Editing::new("abcdef");
        e.home();
        let w = measure("a");
        assert_eq!(caret_at(&e, 400.0, w * 2.0 + 1.0, &measure), 2);
        assert_eq!(caret_at(&e, 400.0, -5.0, &measure), 0);
        assert_eq!(caret_at(&e, 400.0, 9999.0, &measure), 6);
        e.set_caret(4);
        assert_eq!(e.caret(), 4);
        e.set_caret(99);
        assert_eq!(e.caret(), 6);
    }

    #[test]
    fn segments_split_variables_from_literals() {
        let chars: Vec<char> = "loupe_$yyyy$-$MM$".chars().collect();
        assert_eq!(
            segments(&chars),
            vec![(0, 6, false), (6, 12, true), (12, 13, false), (13, 17, true)]
        );
        let chars: Vec<char> = "a$b".chars().collect();
        assert_eq!(segments(&chars), vec![(0, 3, false)]);
    }

    #[test]
    fn selection_replaces_deletes_and_follows_shift_moves() {
        let mut e = Editing::new("hello world");
        assert_eq!(e.selection(), None);
        e.select_all();
        assert_eq!(e.selected_text().as_deref(), Some("hello world"));
        e.insert_str("abc");
        assert_eq!(
            (e.value().as_str(), e.caret(), e.selection()),
            ("abc", 3, None),
            "输入替换选区"
        );

        // Shift+← 两次选中末两个字符，退格只删选区
        e.before_move(true);
        e.left();
        e.before_move(true);
        e.left();
        assert_eq!(e.selection(), Some((1, 3)));
        e.backspace();
        assert_eq!((e.value().as_str(), e.caret()), ("a", 1));

        // 不按 Shift 移动：选区收起
        e.insert_str("bcd");
        e.select_all();
        e.before_move(false);
        e.home();
        assert_eq!(e.selection(), None);

        // 鼠标：按下起选，拖到别处形成选区，原地再按一次全选
        e.press(1);
        assert_eq!(e.selection(), None, "只点一下没有选区");
        assert!(e.dragging());
        e.set_caret(3);
        assert_eq!(e.selected_text().as_deref(), Some("bc"));
        assert!(e.delete_selection());
        assert_eq!(e.value(), "ad");
        e.press(2);
        e.press(2);
        assert_eq!(e.selected_text().as_deref(), Some("ad"), "双击全选");
    }
}
