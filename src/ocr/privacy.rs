// SPDX-License-Identifier: GPL-3.0-only
//! 100% 本地离线隐私与全文打码区域检测（基于 `OcrDocument` 的纯 Rust 字符扫描器）。
//! 检测：大陆手机号、邮箱、18 位身份证、15–19 位银行卡/长数字、IPv4/IPv6/MAC、本机路径用户名、
//! 常见密钥/Token/JWT/Bearer/URL 查询参数密钥、微信/QQ、金额/订单号、大陆车牌、详细地址及二维码。

use super::rapid::quad_bbox;
use super::{OcrDocument, OcrLine};

const TEXT_PAD_X: f32 = 3.0;
const TEXT_PAD_Y: f32 = 2.0;
const QR_PAD: f32 = 4.0;

/// 离线隐私命中类别。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PrivacyKind {
    Phone,
    Email,
    IdCard,
    BankCard,
    IpOrMac,
    UserPath,
    Secret,
    WeChatOrQq,
    MoneyOrOrder,
    LicensePlate,
    Address,
    QrCode,
    Avatar,
    Face,
    Text,
}

impl PrivacyKind {
    /// 简洁中文类别徽标。
    pub fn label(self) -> &'static str {
        match self {
            Self::Phone => "手机号",
            Self::Email => "邮箱",
            Self::IdCard => "身份证",
            Self::BankCard => "卡号",
            Self::IpOrMac => "IP/MAC",
            Self::UserPath => "路径",
            Self::Secret => "密钥",
            Self::WeChatOrQq => "社交号",
            Self::MoneyOrOrder => "金额/单号",
            Self::LicensePlate => "车牌",
            Self::Address => "地址",
            Self::QrCode => "二维码",
            Self::Avatar => "头像",
            Self::Face => "人脸",
            Self::Text => "文本",
        }
    }
}

/// 一条带像素框与类别标签的隐私命中。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PrivacyHit {
    pub rect: (f32, f32, f32, f32),
    pub kind: PrivacyKind,
}

/// 合并重叠命中时的类别优先级（数值越高越优先保留）。
fn kind_priority(kind: PrivacyKind) -> u8 {
    match kind {
        PrivacyKind::IdCard => 15,
        PrivacyKind::Phone => 14,
        PrivacyKind::Email => 13,
        PrivacyKind::LicensePlate => 12,
        PrivacyKind::WeChatOrQq => 11,
        PrivacyKind::MoneyOrOrder => 10,
        PrivacyKind::IpOrMac => 9,
        PrivacyKind::UserPath => 8,
        PrivacyKind::Secret => 7,
        PrivacyKind::Address => 6,
        PrivacyKind::BankCard => 5,
        PrivacyKind::QrCode => 4,
        PrivacyKind::Avatar => 3,
        PrivacyKind::Face => 2,
        PrivacyKind::Text => 1,
    }
}

/// 检测所有敏感隐私命中（局部像素坐标与类别）并合并同行重叠/相邻框。
pub fn detect_privacy_hits(doc: &OcrDocument) -> Vec<PrivacyHit> {
    let mut hits = Vec::new();
    for line in &doc.lines {
        if line.text.trim().is_empty() {
            continue;
        }
        for (b0, b1, kind) in find_sensitive_spans(&line.text) {
            if let Some(rect) = span_to_box(line, b0, b1) {
                hits.push(PrivacyHit { rect, kind });
            }
        }
    }
    push_qr_hits(doc, &mut hits);
    merge_line_hits(hits)
}

/// 返回全部非空文本行与二维码的外扩命中（用于「全文打码」）。
pub fn detect_all_text_hits(doc: &OcrDocument) -> Vec<PrivacyHit> {
    let mut hits = Vec::new();
    for line in &doc.lines {
        if line.text.trim().is_empty() {
            continue;
        }
        let [x0, y0, x1, y1] = line.bbox;
        if x1 > x0 && y1 > y0 {
            hits.push(PrivacyHit {
                rect: (x0 - TEXT_PAD_X, y0 - TEXT_PAD_Y, x1 + TEXT_PAD_X, y1 + TEXT_PAD_Y),
                kind: PrivacyKind::Text,
            });
        }
    }
    push_qr_hits(doc, &mut hits);
    hits
}

/// 检测所有敏感隐私区域（局部像素坐标 `(x0, y0, x1, y1)`）并合并同行重叠/相邻框。
pub fn detect_privacy_boxes(doc: &OcrDocument) -> Vec<(f32, f32, f32, f32)> {
    detect_privacy_hits(doc).into_iter().map(|h| h.rect).collect()
}

/// 返回全部非空文本行与二维码的外扩包围盒（用于「全文打码」）。
pub fn detect_all_text_boxes(doc: &OcrDocument) -> Vec<(f32, f32, f32, f32)> {
    detect_all_text_hits(doc).into_iter().map(|h| h.rect).collect()
}

fn push_qr_hits(doc: &OcrDocument, hits: &mut Vec<PrivacyHit>) {
    for qr in &doc.qrs {
        let [x0, y0, x1, y1] = quad_bbox(&qr.quad);
        if x1 > x0 && y1 > y0 {
            hits.push(PrivacyHit {
                rect: (x0 - QR_PAD, y0 - QR_PAD, x1 + QR_PAD, y1 + QR_PAD),
                kind: PrivacyKind::QrCode,
            });
        }
    }
}

/// 将单行 UTF-8 字节区间 `[b0, b1)` 映射为带外扩的紧凑像素盒（优先 `line.chars`，缺失时按字符线性插值）。
fn span_to_box(line: &OcrLine, b0: usize, b1: usize) -> Option<(f32, f32, f32, f32)> {
    if b0 >= b1 || b1 > line.text.len() {
        return None;
    }
    let (mut x0, mut y0, mut x1, mut y1) = (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
    for cb in &line.chars {
        if cb.byte_start < b1 && cb.byte_end > b0 {
            (x0, y0) = (x0.min(cb.rect[0]), y0.min(cb.rect[1]));
            (x1, y1) = (x1.max(cb.rect[2]), y1.max(cb.rect[3]));
        }
    }
    if x1 <= x0 || y1 <= y0 {
        let total = line.text.chars().count();
        let [lx0, ly0, lx1, ly1] = line.bbox;
        if total == 0 || lx1 <= lx0 || ly1 <= ly0 {
            return None;
        }
        let c0 = line.text[..b0].chars().count();
        let c1 = c0 + line.text[b0..b1].chars().count();
        let w = lx1 - lx0;
        (x0, x1, y0, y1) = (
            lx0 + w * (c0 as f32 / total as f32),
            lx0 + w * (c1 as f32 / total as f32),
            ly0,
            ly1,
        );
    }
    (x1 > x0 && y1 > y0).then_some((x0 - TEXT_PAD_X, y0 - TEXT_PAD_Y, x1 + TEXT_PAD_X, y1 + TEXT_PAD_Y))
}

fn find_sensitive_spans(text: &str) -> Vec<(usize, usize, PrivacyKind)> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    if chars.is_empty() {
        return Vec::new();
    }
    let mut raw: Vec<(usize, usize, PrivacyKind)> = Vec::new();
    scan_phones(&chars, &mut raw);
    scan_emails(&chars, &mut raw);
    scan_id_cards(&chars, &mut raw);
    scan_long_numbers(&chars, &mut raw);
    scan_ipv4(&chars, &mut raw);
    scan_mac_and_ipv6(text, &chars, &mut raw);
    scan_user_paths(text, &chars, &mut raw);
    scan_prefixed_secrets(text, &chars, &mut raw);
    scan_url_query_secrets(text, &chars, &mut raw);
    scan_keyword_secrets(text, &chars, &mut raw);
    scan_wechat_or_qq(text, &chars, &mut raw);
    scan_money_and_orders(text, &chars, &mut raw);
    scan_license_plates(&chars, &mut raw);
    scan_addresses(text, &chars, &mut raw);

    raw.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let mut merged: Vec<(usize, usize, PrivacyKind)> = Vec::with_capacity(raw.len());
    for (s, e, kind) in raw {
        if s >= e {
            continue;
        }
        if let Some(last) = merged.last_mut()
            && s <= last.1
        {
            last.1 = last.1.max(e);
            if kind_priority(kind) > kind_priority(last.2) {
                last.2 = kind;
            }
        } else {
            merged.push((s, e, kind));
        }
    }
    let end_byte = |ci: usize| if ci < chars.len() { chars[ci].0 } else { text.len() };
    merged
        .into_iter()
        .map(|(s, e, kind)| (chars[s].0, end_byte(e), kind))
        .collect()
}

/// 1) 大陆手机号：`1[3-9]\d{9}`（支持 3-4-4 / 3-8 / 7-4 的单 `-` 或空格分组）。
fn scan_phones(chars: &[(usize, char)], out: &mut Vec<(usize, usize, PrivacyKind)>) {
    let n = chars.len();
    for i in 0..n {
        if chars[i].1 != '1'
            || (i > 0 && chars[i - 1].1.is_ascii_digit())
            || i + 1 >= n
            || !matches!(chars[i + 1].1, '3'..='9')
        {
            continue;
        }
        let (mut j, mut digits) = (i + 2, 2usize);
        while j < n && digits < 11 {
            let c = chars[j].1;
            if c.is_ascii_digit() {
                digits += 1;
                j += 1;
            } else if matches!(c, '-' | ' ')
                && (digits == 3 || digits == 7)
                && j + 1 < n
                && chars[j + 1].1.is_ascii_digit()
            {
                j += 1;
            } else {
                break;
            }
        }
        if digits == 11 && (j == n || !chars[j].1.is_ascii_digit()) {
            out.push((i, j, PrivacyKind::Phone));
        }
    }
}

/// 2) 电子邮箱：`[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}`。
fn scan_emails(chars: &[(usize, char)], out: &mut Vec<(usize, usize, PrivacyKind)>) {
    let n = chars.len();
    for at in 0..n {
        if chars[at].1 != '@' {
            continue;
        }
        let mut l = at;
        while l > 0 && (chars[l - 1].1.is_ascii_alphanumeric() || matches!(chars[l - 1].1, '.' | '_' | '%' | '+' | '-'))
        {
            l -= 1;
        }
        while l < at && matches!(chars[l].1, '.' | '-') {
            l += 1;
        }
        if l == at || !chars[l..at].iter().any(|(_, c)| c.is_ascii_alphanumeric()) {
            continue;
        }
        let mut r = at + 1;
        while r < n && (chars[r].1.is_ascii_alphanumeric() || matches!(chars[r].1, '.' | '-')) {
            r += 1;
        }
        while r > at + 1 && matches!(chars[r - 1].1, '.' | '-') {
            r -= 1;
        }
        let dom = &chars[at + 1..r];
        if let Some(dot) = dom.iter().rposition(|(_, c)| *c == '.')
            && dot > 0
            && dom.len() - dot > 2
            && dom[dot + 1..].iter().all(|(_, c)| c.is_ascii_alphabetic())
            && !dom.windows(2).any(|w| w[0].1 == '.' && w[1].1 == '.')
        {
            out.push((l, r, PrivacyKind::Email));
        }
    }
}

/// 3) 18 位中国大陆居民身份证号。
fn scan_id_cards(chars: &[(usize, char)], out: &mut Vec<(usize, usize, PrivacyKind)>) {
    let n = chars.len();
    for i in 0..=n.saturating_sub(18) {
        if i + 18 > n
            || (i > 0 && chars[i - 1].1.is_ascii_alphanumeric())
            || (i + 18 < n && chars[i + 18].1.is_ascii_alphanumeric())
        {
            continue;
        }
        let s = &chars[i..i + 18];
        if !matches!(s[0].1, '1'..='9')
            || !s[1..17].iter().all(|(_, c)| c.is_ascii_digit())
            || !(s[17].1.is_ascii_digit() || matches!(s[17].1, 'X' | 'x'))
        {
            continue;
        }
        let century = (s[6].1, s[7].1);
        let month = (s[10].1 as u8 - b'0') * 10 + (s[11].1 as u8 - b'0');
        let day = (s[12].1 as u8 - b'0') * 10 + (s[13].1 as u8 - b'0');
        if (century == ('1', '9') || century == ('2', '0')) && (1..=12).contains(&month) && (1..=31).contains(&day) {
            out.push((i, i + 18, PrivacyKind::IdCard));
        }
    }
}

/// 4) 银行卡号 / 长敏感数字串：15–19 位（允许空格或 `-` 分组，非末组 ≥ 3 位）。
fn scan_long_numbers(chars: &[(usize, char)], out: &mut Vec<(usize, usize, PrivacyKind)>) {
    let (n, mut i) = (chars.len(), 0);
    while i < n {
        if !chars[i].1.is_ascii_digit() || (i > 0 && chars[i - 1].1.is_ascii_digit()) {
            i += 1;
            continue;
        }
        let (mut j, mut digits, mut group, mut ok) = (i, 0usize, 0usize, true);
        while j < n {
            if chars[j].1.is_ascii_digit() {
                digits += 1;
                group += 1;
                j += 1;
            } else if matches!(chars[j].1, ' ' | '-') && j + 1 < n && chars[j + 1].1.is_ascii_digit() {
                if group < 3 {
                    ok = false;
                    break;
                }
                group = 0;
                j += 1;
            } else {
                break;
            }
        }
        if ok && (15..=19).contains(&digits) && (j == n || !chars[j].1.is_ascii_digit()) {
            out.push((i, j, PrivacyKind::BankCard));
        }
        i = j.max(i + 1);
    }
}

/// 5) IPv4 地址：4 段十进制 `0..=255`（前后不紧贴数字、小数点或版本号前缀 `v`/`V`）。
fn scan_ipv4(chars: &[(usize, char)], out: &mut Vec<(usize, usize, PrivacyKind)>) {
    let n = chars.len();
    for i in 0..n {
        if !chars[i].1.is_ascii_digit() || (i > 0 && matches!(chars[i - 1].1, '0'..='9' | '.' | 'v' | 'V')) {
            continue;
        }
        let (mut j, mut ok) = (i, true);
        for part in 0..4 {
            if part > 0 {
                if j >= n || chars[j].1 != '.' {
                    ok = false;
                    break;
                }
                j += 1;
            }
            let (start, mut val) = (j, 0u32);
            while j < n && chars[j].1.is_ascii_digit() && j - start < 4 {
                val = val * 10 + (chars[j].1 as u8 - b'0') as u32;
                j += 1;
            }
            let len = j - start;
            if len == 0 || len > 3 || val > 255 || (len > 1 && chars[start].1 == '0') {
                ok = false;
                break;
            }
        }
        if ok && (j == n || !matches!(chars[j].1, '0'..='9' | '.')) {
            out.push((i, j, PrivacyKind::IpOrMac));
        }
    }
}

/// 5a) MAC 地址（6 组 2 位十六进制，统一 `:` 或 `-` 分隔）与 IPv6 地址（完整 8 组或 `::` 压缩形式）。
fn scan_mac_and_ipv6(text: &str, chars: &[(usize, char)], out: &mut Vec<(usize, usize, PrivacyKind)>) {
    let n = chars.len();
    // 1) MAC 地址：HH:HH:HH:HH:HH:HH 或 HH-HH-HH-HH-HH-HH（总长 17）
    for i in 0..=n.saturating_sub(17) {
        if i + 17 > n {
            break;
        }
        let sep = chars[i + 2].1;
        if !matches!(sep, ':' | '-') {
            continue;
        }
        if i > 0 && (chars[i - 1].1.is_ascii_hexdigit() || chars[i - 1].1 == sep) {
            continue;
        }
        if i + 17 < n && (chars[i + 17].1.is_ascii_hexdigit() || chars[i + 17].1 == sep) {
            continue;
        }
        let mut ok = true;
        for g in 0..6 {
            let base = i + g * 3;
            if !chars[base].1.is_ascii_hexdigit() || !chars[base + 1].1.is_ascii_hexdigit() {
                ok = false;
                break;
            }
            if g < 5 && chars[base + 2].1 != sep {
                ok = false;
                break;
            }
        }
        if ok {
            out.push((i, i + 17, PrivacyKind::IpOrMac));
        }
    }

    // 2) IPv6 地址：提取连续 `[0-9A-Fa-f:]` 词元，严格校验 RFC 4291 组数并排除 Rust 路径 `std::fmt` 与裸 `::`
    let mut i = 0;
    while i < n {
        if !(chars[i].1.is_ascii_hexdigit() || chars[i].1 == ':') {
            i += 1;
            continue;
        }
        let start = i;
        while i < n && (chars[i].1.is_ascii_hexdigit() || chars[i].1 == ':') {
            i += 1;
        }
        let end = i;
        if end - start < 3 {
            continue;
        }
        // 左右不能紧贴字母/数字/下划线，避免从 `std::fmt`、`foo2001::1` 中切片误报
        if start > 0 && (chars[start - 1].1.is_ascii_alphanumeric() || chars[start - 1].1 == '_') {
            continue;
        }
        if end < n && (chars[end].1.is_ascii_alphanumeric() || chars[end].1 == '_') {
            continue;
        }
        let end_byte = if end < n { chars[end].0 } else { text.len() };
        let token = &text[chars[start].0..end_byte];
        if is_valid_ipv6_token(token) {
            out.push((start, end, PrivacyKind::IpOrMac));
        }
    }
}

fn is_valid_ipv6_token(s: &str) -> bool {
    if !s.contains(':') || s.contains(":::") {
        return false;
    }
    if (s.starts_with(':') && !s.starts_with("::")) || (s.ends_with(':') && !s.ends_with("::")) {
        return false;
    }
    let valid_group = |g: &str| !g.is_empty() && g.len() <= 4 && g.bytes().all(|b| b.is_ascii_hexdigit());
    if let Some((left, right)) = s.split_once("::") {
        // 压缩形式最多只允许一处 `::`
        if right.contains("::") {
            return false;
        }
        let lg: Vec<&str> = if left.is_empty() {
            Vec::new()
        } else {
            left.split(':').collect()
        };
        let rg: Vec<&str> = if right.is_empty() {
            Vec::new()
        } else {
            right.split(':').collect()
        };
        let total = lg.len() + rg.len();
        if total == 0 || total > 7 {
            return false;
        }
        if !lg.iter().all(|g| valid_group(g)) || !rg.iter().all(|g| valid_group(g)) {
            return false;
        }
        // 排除无数字的短双段（如 C++/Rust 命名空间 `dead::beef`、`::abc`）
        let has_digit = s.bytes().any(|b| b.is_ascii_digit());
        !(total <= 2 && !has_digit)
    } else {
        let groups: Vec<&str> = s.split(':').collect();
        groups.len() == 8 && groups.iter().all(|g| valid_group(g))
    }
}

/// 5b) 本机用户目录用户名：`C:\Users\<name>\`、`C:/Users/<name>/`、`/home/<name>/`、`/Users/<name>/`（仅遮挡用户名段）。
fn scan_user_paths(text: &str, chars: &[(usize, char)], out: &mut Vec<(usize, usize, PrivacyKind)>) {
    const MARKERS: [&str; 4] = ["\\users\\", "/users/", "/home/", "\\home\\"];
    let n = chars.len();
    for i in 0..n {
        let rest = &text[chars[i].0..];
        let matched = MARKERS
            .iter()
            .find(|m| rest.len() >= m.len() && rest.as_bytes()[..m.len()].eq_ignore_ascii_case(m.as_bytes()));
        let Some(marker) = matched else {
            continue;
        };
        let start = i + marker.len();
        if start >= n {
            continue;
        }
        let mut end = start;
        while end < n
            && !matches!(
                chars[end].1,
                '\\' | '/' | ' ' | '\t' | '"' | '\'' | '`' | ':' | ';' | ',' | ')' | ']' | '}'
            )
        {
            end += 1;
        }
        if end > start + 1 {
            let name = &text[chars[start].0..if end < n { chars[end].0 } else { text.len() }];
            // 跳过公共系统目录名（Public / Default / Shared），避免误遮挡
            if !matches!(
                name.to_ascii_lowercase().as_str(),
                "public" | "default" | "shared" | "all"
            ) {
                out.push((start, end, PrivacyKind::UserPath));
            }
        }
    }
}

/// 6a) 固定前缀 API Key / Token / JWT / Bearer（总长 ≥ 14）。
fn scan_prefixed_secrets(text: &str, chars: &[(usize, char)], out: &mut Vec<(usize, usize, PrivacyKind)>) {
    const PREFIXES: [&str; 6] = ["sk-", "ghp_", "gho_", "ghu_", "AIza", "AKIA"];
    let n = chars.len();
    for i in 0..n {
        if i > 0 && (chars[i - 1].1.is_ascii_alphanumeric() || chars[i - 1].1 == '_') {
            continue;
        }
        let rest = &text[chars[i].0..];
        if PREFIXES.iter().any(|p| rest.starts_with(p)) {
            let mut j = i;
            while j < n && is_secret_char(chars[j].1) {
                j += 1;
            }
            if j - i >= 14 {
                out.push((i, j, PrivacyKind::Secret));
            }
        } else if rest.starts_with("eyJ") {
            let (mut j, mut has_dot) = (i, false);
            while j < n && is_secret_char(chars[j].1) {
                has_dot |= chars[j].1 == '.';
                j += 1;
            }
            if has_dot && j - i >= 14 {
                out.push((i, j, PrivacyKind::Secret));
            }
        } else if rest.len() >= 7
            && rest.as_bytes()[..6].eq_ignore_ascii_case(b"bearer")
            && matches!(rest.as_bytes()[6], b' ' | b'\t')
        {
            let mut j = i + 6;
            while j < n && matches!(chars[j].1, ' ' | '\t') {
                j += 1;
            }
            let val = j;
            while j < n && !chars[j].1.is_whitespace() && !is_token_stop(chars[j].1) {
                j += 1;
            }
            if j - i >= 14 && j - val >= 6 {
                out.push((i, j, PrivacyKind::Secret));
            }
        }
    }
}

/// 6b) URL 查询参数密钥：`?param=value` / `&param=value`（仅遮挡 `value` 部分，长度 ≥ 6）。
fn scan_url_query_secrets(text: &str, chars: &[(usize, char)], out: &mut Vec<(usize, usize, PrivacyKind)>) {
    const PARAMS: [&str; 18] = [
        "token",
        "access_token",
        "refresh_token",
        "auth",
        "key",
        "api_key",
        "apikey",
        "secret",
        "sig",
        "signature",
        "sign",
        "password",
        "pwd",
        "session",
        "sid",
        "ticket",
        "cookie",
        "credential",
    ];
    let n = chars.len();
    for i in 0..n {
        if !matches!(chars[i].1, '?' | '&') {
            continue;
        }
        let p_start = i + 1;
        let mut j = p_start;
        while j < n && (chars[j].1.is_ascii_alphanumeric() || matches!(chars[j].1, '_' | '-')) {
            j += 1;
        }
        if j == p_start || j >= n || chars[j].1 != '=' {
            continue;
        }
        let param = &text[chars[p_start].0..chars[j].0];
        if !PARAMS.iter().any(|p| param.eq_ignore_ascii_case(p)) {
            continue;
        }
        let val_start = j + 1;
        let mut val_end = val_start;
        while val_end < n
            && !chars[val_end].1.is_whitespace()
            && !matches!(
                chars[val_end].1,
                '&' | '#' | '"' | '\'' | '`' | ')' | ']' | '}' | '>' | '<' | ',' | ';' | '，' | '。' | '；'
            )
        {
            val_end += 1;
        }
        if val_end - val_start >= 6 {
            out.push((val_start, val_end, PrivacyKind::Secret));
        }
    }
}

/// 6c) 敏感关键词（大小写不敏感 ASCII / 中文）后紧跟 `:`/`：`/`=`/空白的值（长度 ≥ 8）。
fn scan_keyword_secrets(text: &str, chars: &[(usize, char)], out: &mut Vec<(usize, usize, PrivacyKind)>) {
    const ASCII_KW: [&str; 10] = [
        "password",
        "passwd",
        "pwd",
        "secret",
        "token",
        "apikey",
        "api_key",
        "api-key",
        "cookie",
        "authorization",
    ];
    const CJK_KW: [(&str, PrivacyKind); 6] = [
        ("密码", PrivacyKind::Secret),
        ("密钥", PrivacyKind::Secret),
        ("口令", PrivacyKind::Secret),
        ("身份证", PrivacyKind::IdCard),
        ("手机号", PrivacyKind::Phone),
        ("银行卡", PrivacyKind::BankCard),
    ];
    let n = chars.len();
    for i in 0..n {
        let rest = &text[chars[i].0..];
        let mut kw_hit: Option<(usize, PrivacyKind, bool)> =
            if i == 0 || !(chars[i - 1].1.is_ascii_alphanumeric() || matches!(chars[i - 1].1, '_' | '?' | '&')) {
                ASCII_KW.iter().find_map(|kw| {
                    let b = kw.len();
                    (rest.len() >= b
                        && rest.as_bytes()[..b].eq_ignore_ascii_case(kw.as_bytes())
                        && (i + b == n || !(chars[i + b].1.is_ascii_alphanumeric() || chars[i + b].1 == '_')))
                        .then_some((i + b, PrivacyKind::Secret, false))
                })
            } else {
                None
            };
        if kw_hit.is_none() {
            kw_hit = CJK_KW
                .iter()
                .find_map(|&(kw, kind)| rest.starts_with(kw).then(|| (i + kw.chars().count(), kind, true)));
        }
        let Some((mut j, kind, is_cjk_kw)) = kw_hit else {
            continue;
        };
        if j < n && matches!(chars[j].1, '号' | '码') {
            j += 1;
        }
        let mut saw_delim = false;
        let mut saw_explicit_delim = false;
        while j < n && matches!(chars[j].1, ' ' | '\t' | ':' | '：' | '=') {
            saw_delim = true;
            if matches!(chars[j].1, ':' | '：' | '=') {
                saw_explicit_delim = true;
            }
            j += 1;
        }
        if !saw_delim || j >= n {
            continue;
        }
        if matches!(chars[j].1, '"' | '\'' | '`') {
            j += 1;
        }
        if j >= n {
            continue;
        }
        let val = j;
        while j < n && !chars[j].1.is_whitespace() && !is_token_stop(chars[j].1) {
            j += 1;
        }
        if j >= val + 8 {
            // 仅空白分隔时：英文关键词过滤普通英文说明句（如 "password policy" / "token expired"），
            // 高置信中文字段名（如 OCR 漏掉冒号的「密码 abcdefghijkl」「密钥 测试口令示例文字」）保留遮盖。
            if !saw_explicit_delim && !is_cjk_kw {
                let slice = &chars[val..j];
                let all_ascii = slice.iter().all(|(_, c)| c.is_ascii());
                let has_digit = slice.iter().any(|(_, c)| c.is_ascii_digit());
                let has_upper = slice.iter().any(|(_, c)| c.is_ascii_uppercase());
                let has_lower = slice.iter().any(|(_, c)| c.is_ascii_lowercase());
                let has_sym = slice.iter().any(|(_, c)| {
                    matches!(
                        c,
                        '_' | '-' | '.' | '+' | '/' | '=' | '!' | '@' | '#' | '$' | '%' | '^' | '&' | '*'
                    )
                });
                if !all_ascii || !(has_digit || has_sym || (has_upper && has_lower)) {
                    continue;
                }
            }
            out.push((val, j, kind));
        }
    }
}

/// 7) 微信号 / QQ 号：独立 `wxid_[A-Za-z0-9_-]{6,32}`，或关键词引导的微信号/QQ 号（仅遮挡值段）。
fn scan_wechat_or_qq(text: &str, chars: &[(usize, char)], out: &mut Vec<(usize, usize, PrivacyKind)>) {
    let n = chars.len();
    // 7a) 独立 wxid_...
    for i in 0..n {
        if i > 0 && (chars[i - 1].1.is_ascii_alphanumeric() || chars[i - 1].1 == '_') {
            continue;
        }
        let rest = &text[chars[i].0..];
        if rest.starts_with("wxid_") {
            let mut j = i + 5;
            while j < n && (chars[j].1.is_ascii_alphanumeric() || matches!(chars[j].1, '_' | '-')) {
                j += 1;
            }
            let suffix_len = j - (i + 5);
            if (6..=32).contains(&suffix_len) {
                out.push((i, j, PrivacyKind::WeChatOrQq));
            }
        }
    }

    // 7b) 关键词引导的微信号 / QQ 号
    #[derive(Clone, Copy)]
    enum SocialKw {
        WeChatExplicit,
        WeChatLoose,
        Qq,
    }
    const CJK_KWS: [(&str, SocialKw); 4] = [
        ("微信号", SocialKw::WeChatExplicit),
        ("微信", SocialKw::WeChatLoose),
        ("企鹅号", SocialKw::Qq),
        ("qq号", SocialKw::Qq),
    ];
    const ASCII_KWS: [(&str, SocialKw); 3] = [
        ("wechat", SocialKw::WeChatLoose),
        ("wx", SocialKw::WeChatLoose),
        ("qq", SocialKw::Qq),
    ];

    for i in 0..n {
        let rest = &text[chars[i].0..];
        let mut hit: Option<(usize, SocialKw)> = None;
        // CJK（含大小写不敏感 `QQ号`）
        for &(kw, kind) in &CJK_KWS {
            let kw_chars = kw.chars().count();
            if i + kw_chars > n {
                continue;
            }
            if kw == "qq号" {
                if i > 0 && (chars[i - 1].1.is_ascii_alphanumeric() || chars[i - 1].1 == '_') {
                    continue;
                }
                if chars[i].1.eq_ignore_ascii_case(&'q')
                    && chars[i + 1].1.eq_ignore_ascii_case(&'q')
                    && chars[i + 2].1 == '号'
                {
                    hit = Some((i + 3, kind));
                    break;
                }
            } else if rest.starts_with(kw) {
                hit = Some((i + kw_chars, kind));
                break;
            }
        }
        // ASCII（wechat / wx / qq）
        if hit.is_none() && (i == 0 || !(chars[i - 1].1.is_ascii_alphanumeric() || chars[i - 1].1 == '_')) {
            for &(kw, kind) in &ASCII_KWS {
                let b = kw.len();
                if rest.len() >= b
                    && rest.as_bytes()[..b].eq_ignore_ascii_case(kw.as_bytes())
                    && (i + b == n || !(chars[i + b].1.is_ascii_alphanumeric() || chars[i + b].1 == '_'))
                {
                    hit = Some((i + b, kind));
                    break;
                }
            }
        }
        let Some((mut j, kw_kind)) = hit else { continue };
        let mut saw_delim = false;
        let mut saw_explicit_delim = false;
        while j < n && matches!(chars[j].1, ' ' | '\t' | ':' | '：' | '=') {
            saw_delim = true;
            if matches!(chars[j].1, ':' | '：' | '=') {
                saw_explicit_delim = true;
            }
            j += 1;
        }
        if !saw_delim || j >= n {
            continue;
        }
        if matches!(chars[j].1, '"' | '\'' | '`') {
            j += 1;
        }
        if j >= n {
            continue;
        }
        let val_start = j;
        match kw_kind {
            SocialKw::Qq => {
                if !matches!(chars[j].1, '1'..='9') {
                    continue;
                }
                while j < n && chars[j].1.is_ascii_digit() {
                    j += 1;
                }
                let len = j - val_start;
                if (5..=11).contains(&len) && (j == n || !chars[j].1.is_ascii_alphanumeric()) {
                    out.push((val_start, j, PrivacyKind::WeChatOrQq));
                }
            }
            SocialKw::WeChatExplicit | SocialKw::WeChatLoose => {
                // 允许微信 ID（[A-Za-z][A-Za-z0-9_-]{5,19}）或 QQ 样式 5..=11 位数字
                if chars[j].1.is_ascii_alphabetic() {
                    while j < n && (chars[j].1.is_ascii_alphanumeric() || matches!(chars[j].1, '_' | '-')) {
                        j += 1;
                    }
                    let len = j - val_start;
                    // 避开 URL / 邮箱（如 wechat: foo@bar.com 或 http://...）
                    if j < n && matches!(chars[j].1, ':' | '/' | '@') {
                        continue;
                    }
                    if (6..=20).contains(&len) {
                        // 无显式冒号/等号且非「微信号」时，要求含数字/下划线/短横线，避免 "wechat settings" 误报
                        let has_id_cue = chars[val_start..j]
                            .iter()
                            .any(|(_, c)| c.is_ascii_digit() || matches!(c, '_' | '-'));
                        if saw_explicit_delim || matches!(kw_kind, SocialKw::WeChatExplicit) || has_id_cue {
                            out.push((val_start, j, PrivacyKind::WeChatOrQq));
                        }
                    }
                } else if matches!(chars[j].1, '1'..='9') {
                    while j < n && chars[j].1.is_ascii_digit() {
                        j += 1;
                    }
                    let len = j - val_start;
                    if (5..=11).contains(&len) && (j == n || !chars[j].1.is_ascii_alphanumeric()) {
                        out.push((val_start, j, PrivacyKind::WeChatOrQq));
                    }
                }
            }
        }
    }
}

/// 解析 `\d[\d,]*(?:\.\d{1,2})?`，返回结束字符索引。
fn parse_money_number(chars: &[(usize, char)], start: usize) -> Option<usize> {
    let n = chars.len();
    if start >= n || !chars[start].1.is_ascii_digit() {
        return None;
    }
    let mut j = start;
    while j < n && (chars[j].1.is_ascii_digit() || chars[j].1 == ',') {
        if chars[j].1 == ',' && (j + 1 >= n || !chars[j + 1].1.is_ascii_digit()) {
            break;
        }
        j += 1;
    }
    if j < n && chars[j].1 == '.' && j + 1 < n && chars[j + 1].1.is_ascii_digit() {
        let dot = j;
        j += 1;
        let dec_start = j;
        while j < n && chars[j].1.is_ascii_digit() {
            j += 1;
        }
        let dec_len = j - dec_start;
        // 超过 2 位小数或后面还跟小数点（如版本号 1.2.3）则不是金额
        if dec_len > 2 || (j < n && chars[j].1 == '.') {
            return None;
        }
        let _ = dot;
    }
    // 排除紧接字母、下划线、小数点、日期斜杠/短横线或时间冒号（避免误报 2026-11-22 / 15:40 / v1.2）
    if j < n && (chars[j].1.is_ascii_alphanumeric() || matches!(chars[j].1, '_' | '.' | '-' | '/' | ':')) {
        return None;
    }
    Some(j)
}

/// 8) 金额（货币符号 / 中文金额关键词）与订单/运单/流水号。
fn scan_money_and_orders(text: &str, chars: &[(usize, char)], out: &mut Vec<(usize, usize, PrivacyKind)>) {
    let n = chars.len();

    // 8a) 货币符号：¥ / ￥ / $ / € / £ + 数字
    for i in 0..n {
        let c = chars[i].1;
        if !matches!(c, '¥' | '￥' | '$' | '€' | '£') {
            continue;
        }
        if c == '$' && i > 0 && (chars[i - 1].1.is_ascii_alphanumeric() || matches!(chars[i - 1].1, '_' | '\\' | '$')) {
            continue;
        }
        let mut j = i + 1;
        // 非 `$` 货币符号允许 OCR 插入的单空格（如 `¥ 128.50`）
        if c != '$' && j < n && chars[j].1 == ' ' {
            j += 1;
        }
        if let Some(end) = parse_money_number(chars, j) {
            // 排除 Shell 位置参数（$0 / $1 / ... / $9），仅对带小数或两位以上数字的 `$` 金额放行
            if c == '$' && end == j + 1 {
                continue;
            }
            out.push((i, end, PrivacyKind::MoneyOrOrder));
        }
    }

    // 8b) 中文金额关键词 + 可选分隔符 + 数字（+ 可选 `元`）
    const AMOUNT_KW: [&str; 10] = [
        "实付", "合计", "余额", "金额", "总价", "应付", "转账", "收款", "支出", "收入",
    ];
    for i in 0..n {
        let rest = &text[chars[i].0..];
        let Some(kw) = AMOUNT_KW.iter().find(|kw| rest.starts_with(**kw)) else {
            continue;
        };
        let mut j = i + kw.chars().count();
        while j < n && matches!(chars[j].1, ' ' | '\t' | ':' | '：' | '=') {
            j += 1;
        }
        if j >= n {
            continue;
        }
        let val_start = j;
        if matches!(chars[j].1, '+' | '-') {
            j += 1;
        }
        if j < n && matches!(chars[j].1, '¥' | '￥' | '$' | '€' | '£') {
            j += 1;
            if j < n && chars[j].1 == ' ' {
                j += 1;
            }
        }
        if let Some(mut end) = parse_money_number(chars, j) {
            if end < n && chars[end].1 == '元' {
                end += 1;
            }
            out.push((val_start, end, PrivacyKind::MoneyOrOrder));
        }
    }

    // 8c) 订单号 / 运单号 / 流水号关键词 + 分隔符 -> 长度 ≥ 8 且至少含 4 位数字的字母数字串（仅遮挡值段）
    const CJK_ORDER_KW: [&str; 8] = [
        "快递单号",
        "商户单号",
        "订单号",
        "流水号",
        "交易号",
        "运单号",
        "订单",
        "单号",
    ];
    const ASCII_ORDER_KW: [&str; 6] = ["tracking_no", "tracking", "trade_no", "order_id", "order_no", "order"];

    for i in 0..n {
        let rest = &text[chars[i].0..];
        let mut kw_end = CJK_ORDER_KW
            .iter()
            .find_map(|kw| rest.starts_with(kw).then(|| i + kw.chars().count()));
        if kw_end.is_none() && (i == 0 || !(chars[i - 1].1.is_ascii_alphanumeric() || chars[i - 1].1 == '_')) {
            kw_end = ASCII_ORDER_KW.iter().find_map(|kw| {
                let b = kw.len();
                (rest.len() >= b
                    && rest.as_bytes()[..b].eq_ignore_ascii_case(kw.as_bytes())
                    && (i + b == n || !(chars[i + b].1.is_ascii_alphanumeric() || chars[i + b].1 == '_')))
                    .then_some(i + b)
            });
        }
        let Some(mut j) = kw_end else { continue };
        let mut saw_delim = false;
        while j < n && matches!(chars[j].1, ' ' | '\t' | ':' | '：' | '=' | '#') {
            saw_delim = true;
            j += 1;
        }
        if !saw_delim || j >= n {
            continue;
        }
        if matches!(chars[j].1, '"' | '\'' | '`') {
            j += 1;
        }
        let val_start = j;
        while j < n && (chars[j].1.is_ascii_alphanumeric() || matches!(chars[j].1, '-' | '_')) {
            j += 1;
        }
        while j > val_start && matches!(chars[j - 1].1, '-' | '_') {
            j -= 1;
        }
        let slice = &chars[val_start..j];
        let alnum = slice.iter().filter(|(_, c)| c.is_ascii_alphanumeric()).count();
        let digits = slice.iter().filter(|(_, c)| c.is_ascii_digit()).count();
        // 排除纯日期 YYYY-MM-DD（如 `订单 2026-11-22`）
        let is_date = slice.len() == 10
            && slice[4].1 == '-'
            && slice[7].1 == '-'
            && slice
                .iter()
                .enumerate()
                .all(|(k, (_, c))| k == 4 || k == 7 || c.is_ascii_digit());
        if !is_date && alnum >= 8 && digits >= 4 {
            out.push((val_start, j, PrivacyKind::MoneyOrOrder));
        }
    }
}

/// 9) 中国大陆机动车号牌：省简称 + `[A-Z]` + 可选 `·`/`•`/`-`/空格 + 5 或 6 位 `[A-Z0-9]`（至少 2 位数字）。
fn scan_license_plates(chars: &[(usize, char)], out: &mut Vec<(usize, usize, PrivacyKind)>) {
    const PROVINCES: &str = "京津沪渝冀豫云辽黑湘皖鲁新苏浙赣鄂桂甘晋蒙陕吉闽贵粤青藏川宁琼";
    let n = chars.len();
    for i in 0..n {
        if !PROVINCES.contains(chars[i].1) {
            continue;
        }
        if i + 1 >= n || !chars[i + 1].1.is_ascii_uppercase() {
            continue;
        }
        let mut j = i + 2;
        if j < n && matches!(chars[j].1, '·' | '•' | '-' | ' ') {
            j += 1;
        }
        let tail_start = j;
        let mut digits = 0usize;
        while j < n && (chars[j].1.is_ascii_uppercase() || chars[j].1.is_ascii_digit()) {
            if chars[j].1.is_ascii_digit() {
                digits += 1;
            }
            j += 1;
        }
        let tail_len = j - tail_start;
        if (5..=6).contains(&tail_len) && digits >= 2 && (j == n || !chars[j].1.is_ascii_alphanumeric()) {
            out.push((i, j, PrivacyKind::LicensePlate));
        }
    }
}

fn is_cjk(c: char) -> bool {
    ('\u{4E00}'..='\u{9FFF}').contains(&c)
}

/// 10) 详细街道地址：关键词引导（仅遮挡值段，长度 ≥ 6）或「行政区划词 + 街道/楼栋词 + 门牌数字」独立模式。
fn scan_addresses(text: &str, chars: &[(usize, char)], out: &mut Vec<(usize, usize, PrivacyKind)>) {
    let n = chars.len();

    // 10a) 关键词引导
    const EXPLICIT_ADDR_KW: [&str; 5] = ["收货地址", "联系地址", "寄件地址", "收件地址", "住址"];
    const TECH_ADDR_PREFIX: [&str; 31] = [
        "ip",
        "mac",
        "url",
        "邮箱",
        "邮件",
        "网址",
        "网页",
        "链接",
        "仓库",
        "项目",
        "服务器",
        "服务",
        "接口",
        "请求",
        "回调",
        "访问",
        "内存",
        "物理",
        "虚拟",
        "目标",
        "跳转",
        "下载",
        "播放",
        "订阅",
        "节点",
        "代理",
        "镜像",
        "主机",
        "域名",
        "本地",
        "远程",
    ];
    for i in 0..n {
        let rest = &text[chars[i].0..];
        let mut explicit = false;
        let mut kw_end = EXPLICIT_ADDR_KW.iter().find_map(|kw| {
            rest.starts_with(kw).then(|| {
                explicit = true;
                i + kw.chars().count()
            })
        });
        if kw_end.is_none() && rest.starts_with("地址") {
            let prefix = &text[..chars[i].0];
            let lower_prefix = prefix.to_ascii_lowercase();
            let is_tech = TECH_ADDR_PREFIX.iter().any(|p| lower_prefix.ends_with(p));
            if !is_tech {
                kw_end = Some(i + 2);
            }
        }
        let Some(mut j) = kw_end else { continue };
        let mut saw_delim = false;
        while j < n && matches!(chars[j].1, ' ' | '\t' | ':' | '：' | '=') {
            saw_delim = true;
            j += 1;
        }
        if !saw_delim || j >= n {
            continue;
        }
        if matches!(chars[j].1, '"' | '“' | '\'' | '`') {
            j += 1;
        }
        if j >= n {
            continue;
        }
        let val_start = j;
        let val_rest = &text[chars[val_start].0..];
        // 排除 URL、文件路径与十六进制内存地址
        if val_rest.starts_with("http://")
            || val_rest.starts_with("https://")
            || val_rest.starts_with("ftp://")
            || val_rest.starts_with("ws://")
            || val_rest.starts_with("wss://")
            || val_rest.starts_with("0x")
            || val_rest.starts_with("0X")
            || val_rest.starts_with('/')
            || val_rest.starts_with('\\')
        {
            continue;
        }
        while j < n
            && !matches!(
                chars[j].1,
                '\n' | '\r' | '。' | '；' | ';' | '！' | '!' | '？' | '?' | '"' | '”' | '\'' | '`'
            )
        {
            // 双空格或 Tab 往往是同行下一字段的边界
            if chars[j].1 == '\t' || (chars[j].1 == ' ' && j + 1 < n && chars[j + 1].1 == ' ') {
                break;
            }
            j += 1;
        }
        while j > val_start && matches!(chars[j - 1].1, ' ' | ',' | '，' | ')' | '）' | ']' | '】' | '}') {
            j -= 1;
        }
        let val_len = j - val_start;
        let cjk_cnt = chars[val_start..j].iter().filter(|(_, c)| is_cjk(*c)).count();
        if val_len >= 6 && (explicit || cjk_cnt >= 2) {
            out.push((val_start, j, PrivacyKind::Address));
        }
    }

    // 10b) 独立街道地址：行政区划（省/市/区/县）+ 后续街道/楼栋词 + 门牌数字
    const STREET_MULTI: [&str; 3] = ["大道", "单元", "号楼"];
    const STREET_SINGLE: [char; 6] = ['路', '街', '巷', '弄', '栋', '室'];
    const STOP_BACK: [char; 16] = [
        '在', '于', '到', '往', '从', '去', '来', '是', '的', '有', '为', '住', '寄', '收', '址', '发',
    ];

    let mut i = 0;
    while i < n {
        if !matches!(chars[i].1, '省' | '市' | '区' | '县') {
            i += 1;
            continue;
        }
        // 行政词前必须有 2..=6 个连续汉字作为地名
        let mut s = i;
        while s > 0 && i - s < 6 && is_cjk(chars[s - 1].1) && !STOP_BACK.contains(&chars[s - 1].1) {
            s -= 1;
        }
        if i - s < 2 {
            i += 1;
            continue;
        }
        // 向后扫描同句内容，寻找街道/楼栋词与数字门牌
        let mut j = i + 1;
        let limit = (i + 56).min(n);
        let mut saw_street_cue = false;
        let mut saw_digit = false;
        let mut best_end = 0usize;
        while j < limit {
            let c = chars[j].1;
            if matches!(
                c,
                '\n' | '\r'
                    | '，'
                    | ','
                    | '。'
                    | '；'
                    | ';'
                    | '！'
                    | '!'
                    | '？'
                    | '?'
                    | '"'
                    | '”'
                    | '\''
                    | ')'
                    | '）'
                    | ']'
                    | '】'
                    | '}'
            ) {
                break;
            }
            if c == '\t' || (c == ' ' && j + 1 < limit && chars[j + 1].1 == ' ') {
                break;
            }
            if c.is_ascii_digit() {
                saw_digit = true;
            }
            let tail = &text[chars[j].0..];
            if let Some(m) = STREET_MULTI.iter().find(|m| tail.starts_with(**m)) {
                saw_street_cue = true;
                j += m.chars().count();
                best_end = j;
                continue;
            }
            if STREET_SINGLE.contains(&c) {
                let prefix_str = &text[..chars[j].0];
                let non_addr_word = (c == '路'
                    && [
                        "电", "公", "铁", "思", "套", "线", "链", "回", "出", "前", "一", "半", "迷", "网", "水", "陆",
                        "无",
                    ]
                    .iter()
                    .any(|p| prefix_str.ends_with(p)))
                    || (c == '室'
                        && [
                            "实验", "办公", "会议", "教", "寝", "卧", "浴", "休息", "阅览", "值班", "医务", "工作",
                            "放映", "诊",
                        ]
                        .iter()
                        .any(|p| prefix_str.ends_with(p)));
                if !non_addr_word {
                    saw_street_cue = true;
                    j += 1;
                    best_end = j;
                    continue;
                }
            }
            // 街道词之后继续吸收门牌号（如 `88号`、`3单元501室`、`A座1203`、`附2号`）
            if saw_street_cue
                && (c.is_ascii_alphanumeric() || matches!(c, '号' | '楼' | '层' | '座' | '幢' | '附' | '-' | '#'))
            {
                j += 1;
                if matches!(c, '号' | '室' | '栋' | '楼' | '层' | '座' | '幢') || c.is_ascii_digit() {
                    best_end = j;
                }
                continue;
            }
            j += 1;
        }
        if saw_street_cue && saw_digit && best_end > i + 2 {
            out.push((s, best_end, PrivacyKind::Address));
            i = best_end;
        } else {
            i += 1;
        }
    }
}

fn is_secret_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+' | '/' | '=')
}

fn is_token_stop(c: char) -> bool {
    matches!(c, '"' | '\'' | '`' | ',' | ';' | ')' | ']' | '}' | '，' | '。' | '；')
}

/// 合并同行重叠或水平相邻（≤ 2px）的隐私命中框，保留优先级更高的类别。
fn merge_line_hits(mut hits: Vec<PrivacyHit>) -> Vec<PrivacyHit> {
    hits.sort_by(|a, b| {
        a.rect
            .1
            .total_cmp(&b.rect.1)
            .then_with(|| a.rect.0.total_cmp(&b.rect.0))
    });
    let mut out: Vec<PrivacyHit> = Vec::with_capacity(hits.len());
    for h in hits {
        let b = h.rect;
        if let Some(m) = out.iter_mut().find(|existing| {
            let a = existing.rect;
            let ov_y = a.3.min(b.3) - a.1.max(b.1);
            let min_h = (a.3 - a.1).min(b.3 - b.1).max(1.0);
            ov_y >= min_h * 0.5 && a.0 <= b.2 + 2.0 && b.0 <= a.2 + 2.0
        }) {
            m.rect = (
                m.rect.0.min(b.0),
                m.rect.1.min(b.1),
                m.rect.2.max(b.2),
                m.rect.3.max(b.3),
            );
            if kind_priority(h.kind) > kind_priority(m.kind) {
                m.kind = h.kind;
            }
        } else {
            out.push(h);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ocr::{OcrParagraph, QrResult};

    fn mk_line(text: &str, bbox: [f32; 4]) -> OcrLine {
        OcrLine {
            text: text.to_string(),
            quad: [
                [bbox[0], bbox[1]],
                [bbox[2], bbox[1]],
                [bbox[2], bbox[3]],
                [bbox[0], bbox[3]],
            ],
            bbox,
            chars: crate::ocr::rapid::build_char_boxes_weighted(text, bbox),
            score: 0.99,
            same_row_as_prev: false,
            row_gap_px: 0.0,
            paragraph: 0,
        }
    }

    fn mk_doc(lines: Vec<OcrLine>, qrs: Vec<QrResult>) -> OcrDocument {
        OcrDocument {
            lines,
            paragraphs: Vec::<OcrParagraph>::new(),
            qrs,
            barcodes: Vec::new(),
            engine: "test".into(),
            elapsed_ms: 1,
            img_w: 800,
            img_h: 600,
        }
    }

    #[test]
    fn detects_prc_phones_plain_and_grouped() {
        let doc = mk_doc(
            vec![
                mk_line("联系电话 13812345678 请查收", [20.0, 20.0, 320.0, 40.0]),
                mk_line("备用 186-9876-5432 和 199 0000 1111", [20.0, 50.0, 420.0, 70.0]),
            ],
            vec![],
        );
        let boxes = detect_privacy_boxes(&doc);
        assert_eq!(boxes.len(), 3, "应检出 3 个手机号：{boxes:?}");
        assert!(
            boxes[0].0 > 50.0 && boxes[0].2 < 290.0,
            "子框应精准包住手机号：{:?}",
            boxes[0]
        );
    }

    #[test]
    fn detects_email_id_bank_ipv4_secrets_and_qr() {
        let doc = mk_doc(
            vec![
                mk_line("邮箱 alice.wu+dev@example.co.uk.", [10.0, 10.0, 360.0, 30.0]),
                mk_line("证件 11010119900307123X", [10.0, 40.0, 300.0, 60.0]),
                mk_line("卡号 6222 0212 3456 7890", [10.0, 70.0, 300.0, 90.0]),
                mk_line("服务器 192.168.10.42:8080", [10.0, 100.0, 280.0, 120.0]),
                mk_line("KEY sk-proj-abc1234567890xyz", [10.0, 130.0, 340.0, 150.0]),
                mk_line("密码: MySecret2026!", [10.0, 160.0, 260.0, 180.0]),
                mk_line("Auth Bearer eyJhbGciOiJIUzI1NiJ9.abcdef", [10.0, 190.0, 420.0, 210.0]),
            ],
            vec![QrResult {
                text: "https://example.com/pay".into(),
                quad: [[500.0, 100.0], [600.0, 100.0], [600.0, 200.0], [500.0, 200.0]],
                is_url: true,
            }],
        );
        let boxes = detect_privacy_boxes(&doc);
        assert_eq!(boxes.len(), 8, "7 条敏感文本 + 1 个二维码应全部检出：{boxes:?}");
        let pwd_box = boxes.iter().find(|b| (b.1 - 158.0).abs() < 2.0).expect("应有密码框");
        assert!(pwd_box.0 > 55.0, "应仅切出密码值而非整行：{pwd_box:?}");
        let qr_box = boxes.iter().find(|b| b.0 >= 490.0).expect("应有二维码框");
        assert!((qr_box.0 - 496.0).abs() < 0.1 && (qr_box.2 - 604.0).abs() < 0.1);
    }

    #[test]
    fn ordinary_chinese_and_english_prose_produces_zero_boxes() {
        let doc = mk_doc(
            vec![
                mk_line(
                    "这是一段普通的中文说明文字，不包含任何隐私信息。",
                    [20.0, 20.0, 500.0, 40.0],
                ),
                mk_line(
                    "Loupe v1.2.3.4 builds cleanly on Windows 11.",
                    [20.0, 50.0, 480.0, 70.0],
                ),
                mk_line(
                    "发布日期 2026-11-22 15:40:00，共计 12345 条记录。",
                    [20.0, 80.0, 500.0, 100.0],
                ),
                mk_line("Please check your password policy today.", [20.0, 110.0, 440.0, 130.0]),
                mk_line(
                    "impl std::fmt::Display for Foo { fn fmt(&self) {} }",
                    [20.0, 140.0, 520.0, 160.0],
                ),
                mk_line("北京市天气不错，适合出门散步。", [20.0, 170.0, 420.0, 190.0]),
                mk_line("Please check your wechat settings first.", [20.0, 200.0, 440.0, 220.0]),
                mk_line(
                    "项目地址: https://github.com/example/loupe",
                    [20.0, 230.0, 460.0, 250.0],
                ),
                mk_line(
                    "订单 2026-11-22 已归档，保留 :: 符号测试。",
                    [20.0, 260.0, 460.0, 280.0],
                ),
            ],
            vec![],
        );
        let hits = detect_privacy_hits(&doc);
        assert!(hits.is_empty(), "普通文案、版本号、日期与 Rust 路径不应误报：{hits:?}");
    }

    #[test]
    fn detects_user_paths_and_auth_headers_without_masking_public() {
        let doc = mk_doc(
            vec![
                mk_line(r"PS C:\Users\Alice\Documents> ls", [10.0, 10.0, 360.0, 30.0]),
                mk_line("/home/alice/.ssh/config", [10.0, 40.0, 300.0, 60.0]),
                mk_line("Cookie: session_id=abcdef1234567890", [10.0, 70.0, 400.0, 90.0]),
                mk_line(r"C:\Users\Public\Desktop", [10.0, 100.0, 300.0, 120.0]),
            ],
            vec![],
        );
        let boxes = detect_privacy_boxes(&doc);
        assert_eq!(
            boxes.len(),
            3,
            "应仅检出 Alice、alice 与 Cookie 值，不误报 Public：{boxes:?}"
        );
        assert!(boxes[0].0 > 80.0 && boxes[0].2 < 220.0, "仅遮挡路径中的用户名段");
    }

    #[test]
    fn detects_all_text_and_falls_back_without_char_boxes() {
        let mut line = mk_line("token=ghp_1234567890abcdef", [100.0, 20.0, 360.0, 44.0]);
        line.chars.clear();
        let doc = mk_doc(
            vec![line, mk_line("普通正文行", [100.0, 60.0, 220.0, 84.0])],
            vec![QrResult {
                text: "qr".into(),
                quad: [[10.0, 10.0], [50.0, 10.0], [50.0, 50.0], [10.0, 50.0]],
                is_url: false,
            }],
        );
        assert_eq!(detect_privacy_boxes(&doc).len(), 2);
        assert_eq!(detect_all_text_boxes(&doc).len(), 3);
    }

    #[test]
    fn detects_wechat_qq_money_order_plate_address_query_mac_ipv6() {
        let doc = mk_doc(
            vec![
                mk_line("联系 wxid_abc12345678 备注来意", [10.0, 10.0, 360.0, 30.0]),
                mk_line("微信号: alice_dev99", [10.0, 40.0, 260.0, 60.0]),
                mk_line("QQ号：987654321", [10.0, 70.0, 220.0, 90.0]),
                mk_line("实付 ¥128.50 余额 3,456.78元", [10.0, 100.0, 340.0, 120.0]),
                mk_line("快递单号：SF1234567890123", [10.0, 130.0, 320.0, 150.0]),
                mk_line("车牌 京A·88888 与新能源 粤BD12345", [10.0, 160.0, 400.0, 180.0]),
                mk_line(
                    "收货地址：广东省深圳市南山区深南大道9988号3栋2单元501室",
                    [10.0, 190.0, 540.0, 210.0],
                ),
                mk_line("我住在北京市朝阳区建国路88号，请查收", [10.0, 220.0, 440.0, 240.0]),
                mk_line(
                    "https://api.example.com/v1?user=bob&access_token=tok_abcdef12345&sig=9988776655",
                    [10.0, 250.0, 680.0, 270.0],
                ),
                mk_line(
                    "MAC AA:BB:CC:DD:EE:FF IPv6 fe80::1 和 2001:db8::8a2e:370:7334",
                    [10.0, 280.0, 640.0, 300.0],
                ),
                mk_line(
                    "Full 2001:0db8:85a3:0000:0000:8a2e:0370:7334",
                    [10.0, 310.0, 520.0, 330.0],
                ),
            ],
            vec![],
        );

        let hits = detect_privacy_hits(&doc);
        let count_kind = |k: PrivacyKind| hits.iter().filter(|h| h.kind == k).count();
        assert_eq!(count_kind(PrivacyKind::WeChatOrQq), 3, "微信/QQ 应检出 3 条：{hits:?}");
        assert_eq!(
            count_kind(PrivacyKind::MoneyOrOrder),
            3,
            "金额/单号应检出 3 条：{hits:?}"
        );
        assert_eq!(count_kind(PrivacyKind::LicensePlate), 2, "车牌应检出 2 条：{hits:?}");
        assert_eq!(count_kind(PrivacyKind::Address), 2, "地址应检出 2 条：{hits:?}");
        assert_eq!(
            count_kind(PrivacyKind::Secret),
            2,
            "URL 查询参数密钥应检出 2 条：{hits:?}"
        );
        assert_eq!(
            count_kind(PrivacyKind::IpOrMac),
            4,
            "MAC + 3 条 IPv6 应检出 4 条：{hits:?}"
        );

        // 验证微信号 / QQ / 地址 / URL 参数仅遮挡值段而非整行
        let wx_hit = hits
            .iter()
            .find(|h| h.kind == PrivacyKind::WeChatOrQq && (h.rect.1 - 38.0).abs() < 2.0)
            .expect("应有微信号命中");
        assert!(wx_hit.rect.0 > 70.0, "微信号应仅遮挡值段：{wx_hit:?}");

        let addr_hit = hits
            .iter()
            .find(|h| h.kind == PrivacyKind::Address && (h.rect.1 - 188.0).abs() < 2.0)
            .expect("应有收货地址命中");
        assert!(addr_hit.rect.0 > 80.0, "收货地址应仅遮挡值段：{addr_hit:?}");

        let token_hit = hits
            .iter()
            .find(|h| h.kind == PrivacyKind::Secret && (h.rect.1 - 248.0).abs() < 2.0)
            .expect("应有 URL token 命中");
        assert!(token_hit.rect.0 > 350.0, "URL 查询参数应仅遮挡 value 段：{token_hit:?}");

        // 确认所有类别标签均非空
        for kind in [
            PrivacyKind::Phone,
            PrivacyKind::Email,
            PrivacyKind::IdCard,
            PrivacyKind::BankCard,
            PrivacyKind::IpOrMac,
            PrivacyKind::UserPath,
            PrivacyKind::Secret,
            PrivacyKind::WeChatOrQq,
            PrivacyKind::MoneyOrOrder,
            PrivacyKind::LicensePlate,
            PrivacyKind::Address,
            PrivacyKind::QrCode,
            PrivacyKind::Avatar,
            PrivacyKind::Face,
            PrivacyKind::Text,
        ] {
            assert!(!kind.label().is_empty());
        }
    }
}
