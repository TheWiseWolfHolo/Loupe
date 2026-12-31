// SPDX-License-Identifier: GPL-3.0-only
//! 纯 Rust `LaTeX -> MathML / OMML` 数学公式转换器（零外部依赖）：
//! 1) 剥离外层 `$ ... $`、`$$ ... $$`、`\[ ... \]`、`\( ... \)` 与 Markdown 代码围栏；
//! 2) 递归下降解析核心 LaTeX 数学语法（分式、根式、上下标、巨算符、伸缩定界符、矩阵/分段函数、重音/上划线、样式、希腊字母与常用符号）；
//! 3) 生成标准 MathML 与 Microsoft Word / WPS 原生可编辑的 Office Math Markup Language (OMML) XML；
//! 4) 未知宏或残缺括号优雅降级为纯文本，绝不 panic。

/// Office Math 命名空间 URI（Microsoft Word / WPS 原生公式粘贴必需）。
pub const OMML_NAMESPACE: &str = "http://schemas.openxmlformats.org/officeDocument/2006/math";

const MAX_PARSE_DEPTH: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RunStyle {
    Math,
    Normal,
    Bold,
    DoubleStruck,
    Script,
    Fraktur,
    Operator,
}

#[derive(Clone, Debug)]
enum MathNode {
    Run {
        text: String,
        style: RunStyle,
    },
    Frac {
        num: Vec<MathNode>,
        den: Vec<MathNode>,
        no_bar: bool,
    },
    Rad {
        deg: Option<Vec<MathNode>>,
        body: Vec<MathNode>,
    },
    Script {
        base: Box<MathNode>,
        sub: Option<Vec<MathNode>>,
        sup: Option<Vec<MathNode>>,
    },
    Nary {
        op: String,
        is_integral: bool,
        sub: Option<Vec<MathNode>>,
        sup: Option<Vec<MathNode>>,
        body: Vec<MathNode>,
    },
    LimLow {
        base: Vec<MathNode>,
        lim: Vec<MathNode>,
    },
    LimUpp {
        base: Vec<MathNode>,
        lim: Vec<MathNode>,
    },
    Delim {
        open: String,
        close: String,
        body: Vec<MathNode>,
    },
    Matrix {
        rows: Vec<Vec<Vec<MathNode>>>,
    },
    Accent {
        ch: String,
        body: Vec<MathNode>,
    },
    Bar {
        top: bool,
        body: Vec<MathNode>,
    },
    Group(Vec<MathNode>),
}

/// 将 LaTeX 数学公式转换为标准 MathML 字符串（`<math xmlns="...">...</math>`）。
pub fn latex_to_mathml(latex: &str) -> String {
    let cleaned = strip_math_delimiters(latex);
    let nodes = parse_latex(cleaned);
    let mut out = String::from("<math xmlns=\"http://www.w3.org/1998/Math/MathML\" display=\"block\">");
    emit_mathml_seq(&nodes, &mut out);
    out.push_str("</math>");
    out
}

/// 将 LaTeX 数学公式转换为可直接粘贴进 Microsoft Word / WPS 的净化 OMML XML。
pub fn latex_to_omml(latex: &str) -> String {
    let cleaned = strip_math_delimiters(latex);
    let nodes = parse_latex(cleaned);
    let mut out = format!("<m:oMathPara xmlns:m=\"{OMML_NAMESPACE}\"><m:oMath>");
    emit_omml_seq(&nodes, &mut out);
    out.push_str("</m:oMath></m:oMathPara>");
    sanitize_omml_for_word(&out)
}

/// 净化 OMML XML 供 Word / WPS 剪贴板粘贴：
/// - 去除 UTF-8 BOM 与所有 `<?xml ...?>` 处理指令；
/// - 去除首尾空白；
/// - 确保根节点 `<m:oMathPara>` / `<m:oMath>` 显式声明 `xmlns:m`；
/// - 确保 `<m:t>` 文本节点内容完成 XML 转义。
pub fn sanitize_omml_for_word(omml: &str) -> String {
    fn strip_bom_ws(input: &str) -> &str {
        input.trim().trim_start_matches('\u{FEFF}').trim()
    }
    let mut s = strip_bom_ws(omml).to_string();

    // 剥离所有前导或内嵌 `<?xml ...?>` 声明（Word 粘贴含 XML 头时常退化成纯文本）
    loop {
        let lower = s.to_ascii_lowercase();
        let Some(start) = lower.find("<?xml") else {
            break;
        };
        if let Some(rel_end) = s[start..].find("?>") {
            let end = start + rel_end + 2;
            s.replace_range(start..end, "");
            s = strip_bom_ws(&s).to_string();
        } else {
            // 残缺未闭合的 <?xml 声明：安全剥离到首个 '<' 或末尾
            if let Some(next_lt) = s[start + 5..].find('<') {
                s.replace_range(start..start + 5 + next_lt, "");
            } else {
                s.truncate(start);
            }
            s = strip_bom_ws(&s).to_string();
            break;
        }
    }

    let trimmed = strip_bom_ws(&s);
    if trimmed.is_empty() {
        return format!("<m:oMathPara xmlns:m=\"{OMML_NAMESPACE}\"><m:oMath/></m:oMathPara>");
    }

    let root_tag = if trimmed.starts_with("<m:oMathPara") {
        Some("<m:oMathPara")
    } else if trimmed.starts_with("<m:oMath") {
        Some("<m:oMath")
    } else {
        None
    };

    let ensured = match root_tag {
        Some(tag) => {
            if let Some(gt) = trimmed.find('>') {
                let open_tag = &trimmed[..gt];
                if open_tag.contains("xmlns:m=") {
                    trimmed.to_string()
                } else if open_tag.ends_with('/') {
                    let prefix = &trimmed[..gt - 1];
                    let suffix = &trimmed[gt - 1..];
                    format!("{prefix} xmlns:m=\"{OMML_NAMESPACE}\"{suffix}")
                } else {
                    let prefix = &trimmed[..gt];
                    let suffix = &trimmed[gt..];
                    let _ = tag;
                    format!("{prefix} xmlns:m=\"{OMML_NAMESPACE}\"{suffix}")
                }
            } else {
                let escaped = xml_escape(trimmed);
                format!(
                    "<m:oMathPara xmlns:m=\"{OMML_NAMESPACE}\"><m:oMath><m:r><m:t>{escaped}</m:t></m:r></m:oMath></m:oMathPara>"
                )
            }
        }
        None => {
            let escaped = xml_escape(trimmed);
            format!(
                "<m:oMathPara xmlns:m=\"{OMML_NAMESPACE}\"><m:oMath><m:r><m:t>{escaped}</m:t></m:r></m:oMath></m:oMathPara>"
            )
        }
    };

    escape_mt_text_runs(&ensured).trim().to_string()
}

/// 将 LaTeX 公式转换为净化后的 OMML XML 并写入系统剪贴板，返回写入的 OMML 字符串。
pub fn copy_latex_as_omml(latex: &str) -> Result<String, String> {
    let omml = latex_to_omml(latex);
    crate::output::copy_text_to_clipboard(&omml)?;
    Ok(omml)
}

/// 剥离外层 Markdown 代码围栏以及 `$ ... $`、`$$ ... $$`、`\[ ... \]`、`\( ... \)` 定界符。
pub fn strip_math_delimiters(input: &str) -> &str {
    let mut s = input.trim();

    // 剥离外层 ```latex / ```tex / ```math / ``` 代码围栏
    if let Some(rest) = s.strip_prefix("```")
        && let Some(nl) = rest.find('\n')
    {
        let inner = rest[nl + 1..].trim();
        if let Some(stripped) = inner.strip_suffix("```") {
            s = stripped.trim();
        }
    }

    loop {
        let prev = s;
        let is_two_char_delim = ((s.starts_with("$$") && s.ends_with("$$"))
            || (s.starts_with("\\[") && s.ends_with("\\]"))
            || (s.starts_with("\\(") && s.ends_with("\\)")))
            && s.len() >= 4;
        if is_two_char_delim {
            s = s[2..s.len() - 2].trim();
        } else if s.starts_with('$') && s.ends_with('$') && s.len() >= 2 && !s[1..s.len() - 1].contains('$') {
            s = s[1..s.len() - 1].trim();
        }
        if s == prev {
            break;
        }
    }
    s
}

/// 保证 `<m:t ...>...</m:t>` 中的文本内容不存在裸 `&` / `<` / `>`。
fn escape_mt_text_runs(xml: &str) -> String {
    let mut out = String::with_capacity(xml.len());
    let mut rest = xml;
    while let Some(open_idx) = rest.find("<m:t") {
        out.push_str(&rest[..open_idx]);
        let after_tag = &rest[open_idx..];
        let Some(gt_rel) = after_tag.find('>') else {
            out.push_str(after_tag);
            return out;
        };
        let open_slice = &after_tag[..=gt_rel];
        out.push_str(open_slice);
        // 自闭合 <m:t/>
        if open_slice.ends_with("/>") {
            rest = &after_tag[gt_rel + 1..];
            continue;
        }
        let body_start = &after_tag[gt_rel + 1..];
        let Some(close_rel) = body_start.find("</m:t>") else {
            out.push_str(&escape_preserving_entities(body_start));
            return out;
        };
        let raw_text = &body_start[..close_rel];
        out.push_str(&escape_preserving_entities(raw_text));
        out.push_str("</m:t>");
        rest = &body_start[close_rel + "</m:t>".len()..];
    }
    out.push_str(rest);
    out
}

fn escape_preserving_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < text.len() {
        let ch = text[i..].chars().next().unwrap();
        match ch {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => {
                if is_xml_entity_at(&text[i..]) {
                    out.push('&');
                } else {
                    out.push_str("&amp;");
                }
            }
            _ => out.push(ch),
        }
        i += ch.len_utf8();
        let _ = bytes;
    }
    out
}

fn is_xml_entity_at(s: &str) -> bool {
    if !s.starts_with('&') {
        return false;
    }
    for named in ["&amp;", "&lt;", "&gt;", "&quot;", "&apos;"] {
        if s.starts_with(named) {
            return true;
        }
    }
    if let Some(after) = s.strip_prefix("&#") {
        let semi = after.find(';');
        if let Some(pos) = semi
            && pos > 0
            && pos <= 8
        {
            let digits = &after[..pos];
            if let Some(hex) = digits.strip_prefix(['x', 'X']) {
                return !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit());
            }
            return digits.bytes().all(|b| b.is_ascii_digit());
        }
    }
    false
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

fn xml_escape_attr(s: &str) -> String {
    xml_escape(s)
}

// ============================================================================
// 递归下降 LaTeX 解析器
// ============================================================================

struct Parser<'a> {
    src: &'a str,
    pos: usize,
    depth: usize,
}

fn parse_latex(input: &str) -> Vec<MathNode> {
    let mut p = Parser {
        src: input,
        pos: 0,
        depth: 0,
    };
    p.parse_seq(None)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StopCond {
    CloseBrace,
    RightDelim,
    EndEnv,
}

impl<'a> Parser<'a> {
    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.src.len()
    }

    fn peek_char(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn next_char(&mut self) -> Option<char> {
        let ch = self.peek_char()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    fn skip_ws_and_comments(&mut self) {
        loop {
            while let Some(c) = self.peek_char() {
                if c.is_whitespace() {
                    self.next_char();
                } else {
                    break;
                }
            }
            if self.peek_char() == Some('%') {
                while let Some(c) = self.next_char() {
                    if c == '\n' {
                        break;
                    }
                }
            } else {
                break;
            }
        }
    }

    fn starts_with_macro(&self, name: &str) -> bool {
        let r = self.rest();
        let Some(after_bs) = r.strip_prefix('\\') else {
            return false;
        };
        let Some(after_name) = after_bs.strip_prefix(name) else {
            return false;
        };
        after_name.chars().next().is_none_or(|c| !c.is_ascii_alphabetic())
    }

    fn read_macro_name(&mut self) -> String {
        // 调用方已确认当前字符是 '\\'
        self.next_char();
        let Some(first) = self.peek_char() else {
            return String::new();
        };
        if !first.is_ascii_alphabetic() {
            self.next_char();
            return first.to_string();
        }
        let start = self.pos;
        while let Some(c) = self.peek_char() {
            if c.is_ascii_alphabetic() {
                self.next_char();
            } else {
                break;
            }
        }
        self.src[start..self.pos].to_string()
    }

    fn parse_seq(&mut self, stop: Option<StopCond>) -> Vec<MathNode> {
        if self.depth >= MAX_PARSE_DEPTH {
            return Vec::new();
        }
        self.depth += 1;
        let mut nodes = Vec::new();
        while !self.is_eof() {
            self.skip_ws_and_comments();
            if self.is_eof() {
                break;
            }
            match stop {
                Some(StopCond::CloseBrace) if self.peek_char() == Some('}') => {
                    self.next_char();
                    break;
                }
                Some(StopCond::RightDelim) if self.starts_with_macro("right") => {
                    break;
                }
                Some(StopCond::EndEnv) if self.starts_with_macro("end") => {
                    break;
                }
                _ => {}
            }
            // 矩阵或对齐环境内的单元格/行分隔符在顶层直接停下或由外层消费
            if stop == Some(StopCond::EndEnv) && (self.peek_char() == Some('&') || self.rest().starts_with("\\\\")) {
                break;
            }
            if let Some(node) = self.parse_item_with_scripts(stop) {
                nodes.push(node);
            }
        }
        self.depth -= 1;
        nodes
    }

    fn parse_item_with_scripts(&mut self, stop: Option<StopCond>) -> Option<MathNode> {
        let base = self.parse_atom()?;

        // 处理巨算符或限值算符（如 \sum, \int, \lim）后挂的上下限与主项
        if let MathNode::Run { ref text, style } = base {
            if let Some(is_integral) = classify_nary_symbol(text) {
                self.skip_limits_modifiers();
                let (sub, sup) = self.parse_optional_scripts();
                let body = self.parse_nary_body(stop);
                return Some(MathNode::Nary {
                    op: text.clone(),
                    is_integral,
                    sub,
                    sup,
                    body,
                });
            }
            if style == RunStyle::Normal && is_limit_operator(text) {
                self.skip_limits_modifiers();
                let (sub, sup) = self.parse_optional_scripts();
                let mut cur = vec![base];
                if let Some(lim) = sub {
                    cur = vec![MathNode::LimLow { base: cur, lim }];
                }
                if let Some(lim) = sup {
                    cur = vec![MathNode::LimUpp { base: cur, lim }];
                }
                return if cur.len() == 1 {
                    cur.into_iter().next()
                } else {
                    Some(MathNode::Group(cur))
                };
            }
        }

        // 普通原子支持任意顺序的 `_` 与 `^`
        let (sub, sup) = self.parse_optional_scripts();
        if sub.is_some() || sup.is_some() {
            Some(MathNode::Script {
                base: Box::new(base),
                sub,
                sup,
            })
        } else {
            Some(base)
        }
    }

    fn skip_limits_modifiers(&mut self) {
        loop {
            self.skip_ws_and_comments();
            if self.starts_with_macro("limits") || self.starts_with_macro("nolimits") {
                let _ = self.read_macro_name();
            } else {
                break;
            }
        }
    }

    fn parse_optional_scripts(&mut self) -> (Option<Vec<MathNode>>, Option<Vec<MathNode>>) {
        let mut sub: Option<Vec<MathNode>> = None;
        let mut sup: Option<Vec<MathNode>> = None;
        loop {
            self.skip_ws_and_comments();
            match self.peek_char() {
                Some('_') if sub.is_none() => {
                    self.next_char();
                    sub = Some(self.parse_arg_nodes());
                }
                Some('^') if sup.is_none() => {
                    self.next_char();
                    sup = Some(self.parse_arg_nodes());
                }
                _ => break,
            }
        }
        (sub, sup)
    }

    /// 解析巨算符右侧的主表达式，直到遇到同层关系符、分隔符或块结束。
    fn parse_nary_body(&mut self, stop: Option<StopCond>) -> Vec<MathNode> {
        if self.depth >= MAX_PARSE_DEPTH {
            return Vec::new();
        }
        self.depth += 1;
        let mut body = Vec::new();
        while !self.is_eof() {
            self.skip_ws_and_comments();
            if self.is_eof() {
                break;
            }
            match stop {
                Some(StopCond::CloseBrace) if self.peek_char() == Some('}') => break,
                Some(StopCond::RightDelim) if self.starts_with_macro("right") => break,
                Some(StopCond::EndEnv)
                    if self.starts_with_macro("end")
                        || self.peek_char() == Some('&')
                        || self.rest().starts_with("\\\\") =>
                {
                    break;
                }
                _ => {}
            }
            if !body.is_empty() && self.at_nary_boundary() {
                break;
            }
            if let Some(node) = self.parse_item_with_scripts(stop) {
                body.push(node);
            } else {
                break;
            }
        }
        self.depth -= 1;
        body
    }

    fn at_nary_boundary(&self) -> bool {
        matches!(self.peek_char(), Some('=' | '<' | '>' | ',' | ';' | '}'))
            || self.starts_with_macro("leq")
            || self.starts_with_macro("le")
            || self.starts_with_macro("geq")
            || self.starts_with_macro("ge")
            || self.starts_with_macro("neq")
            || self.starts_with_macro("ne")
            || self.starts_with_macro("approx")
            || self.starts_with_macro("equiv")
            || self.starts_with_macro("Rightarrow")
            || self.starts_with_macro("Leftrightarrow")
    }

    /// 解析单个 LaTeX 参数：若以 `{` 开头则解析整个花括号组，否则解析单个原子。
    fn parse_arg_nodes(&mut self) -> Vec<MathNode> {
        self.skip_ws_and_comments();
        if self.peek_char() == Some('{') {
            self.next_char();
            return self.parse_seq(Some(StopCond::CloseBrace));
        }
        match self.parse_atom() {
            Some(node) => vec![node],
            None => Vec::new(),
        }
    }

    /// 解析可选方括号参数 `[...]`。
    fn parse_optional_bracket_arg(&mut self) -> Option<Vec<MathNode>> {
        self.skip_ws_and_comments();
        if self.peek_char() != Some('[') {
            return None;
        }
        self.next_char();
        let start = self.pos;
        let mut brace_depth = 0usize;
        while let Some(c) = self.peek_char() {
            match c {
                '{' => {
                    brace_depth += 1;
                    self.next_char();
                }
                '}' => {
                    brace_depth = brace_depth.saturating_sub(1);
                    self.next_char();
                }
                ']' if brace_depth == 0 => {
                    let inner = &self.src[start..self.pos];
                    self.next_char();
                    return Some(parse_latex(inner));
                }
                _ => {
                    self.next_char();
                }
            }
        }
        // 未闭合 `[` 优雅恢复
        let inner = &self.src[start..self.pos];
        Some(parse_latex(inner))
    }

    /// 读取 `{...}` 中的原始文本内容（用于 `\text{...}`、`\begin{...}` 等）。
    fn read_braced_raw(&mut self) -> String {
        self.skip_ws_and_comments();
        if self.peek_char() != Some('{') {
            return self.next_char().map(|c| c.to_string()).unwrap_or_default();
        }
        self.next_char();
        let start = self.pos;
        let mut depth = 1usize;
        while let Some(c) = self.peek_char() {
            if c == '\\' {
                self.next_char();
                let _ = self.next_char();
                continue;
            }
            if c == '{' {
                depth += 1;
                self.next_char();
            } else if c == '}' {
                depth -= 1;
                if depth == 0 {
                    let out = self.src[start..self.pos].to_string();
                    self.next_char();
                    return out;
                }
                self.next_char();
            } else {
                self.next_char();
            }
        }
        self.src[start..self.pos].to_string()
    }

    fn read_delimiter_token(&mut self) -> String {
        self.skip_ws_and_comments();
        match self.peek_char() {
            Some('.') => {
                self.next_char();
                String::new()
            }
            Some('\\') => {
                let name = self.read_macro_name();
                match name.as_str() {
                    "{" => "{".into(),
                    "}" => "}".into(),
                    "|" => "‖".into(),
                    "langle" => "⟨".into(),
                    "rangle" => "⟩".into(),
                    "lfloor" => "⌊".into(),
                    "rfloor" => "⌋".into(),
                    "lceil" => "⌈".into(),
                    "rceil" => "⌉".into(),
                    "lvert" | "rvert" | "vert" => "|".into(),
                    "lVert" | "rVert" | "Vert" => "‖".into(),
                    "backslash" => "\\".into(),
                    other => other.to_string(),
                }
            }
            Some(c) => {
                self.next_char();
                c.to_string()
            }
            None => String::new(),
        }
    }

    fn parse_atom(&mut self) -> Option<MathNode> {
        self.skip_ws_and_comments();
        let ch = self.peek_char()?;
        match ch {
            '{' => {
                self.next_char();
                let inner = self.parse_seq(Some(StopCond::CloseBrace));
                Some(MathNode::Group(inner))
            }
            '}' => {
                // 多余的闭括号：吞掉并忽略，避免死循环
                self.next_char();
                None
            }
            '_' | '^' => {
                // 孤立的前导上下标：以空底承载，避免卡死
                Some(MathNode::Run {
                    text: String::new(),
                    style: RunStyle::Math,
                })
            }
            '\\' => self.parse_macro(),
            c if c.is_ascii_digit() => {
                let start = self.pos;
                while let Some(d) = self.peek_char() {
                    if d.is_ascii_digit() || d == '.' {
                        self.next_char();
                    } else {
                        break;
                    }
                }
                Some(MathNode::Run {
                    text: self.src[start..self.pos].to_string(),
                    style: RunStyle::Normal,
                })
            }
            '+' | '-' | '=' | '<' | '>' | '/' | '*' | ',' | ';' | ':' | '!' | '|' => {
                self.next_char();
                let text = if ch == '-' { "−".into() } else { ch.to_string() };
                Some(MathNode::Run {
                    text,
                    style: RunStyle::Operator,
                })
            }
            '\'' => {
                let mut primes = String::new();
                while self.peek_char() == Some('\'') {
                    self.next_char();
                    primes.push('′');
                }
                Some(MathNode::Run {
                    text: primes,
                    style: RunStyle::Operator,
                })
            }
            _ => {
                self.next_char();
                Some(MathNode::Run {
                    text: ch.to_string(),
                    style: RunStyle::Math,
                })
            }
        }
    }

    fn parse_macro(&mut self) -> Option<MathNode> {
        let name = self.read_macro_name();
        if name.is_empty() {
            return Some(MathNode::Run {
                text: "\\".into(),
                style: RunStyle::Normal,
            });
        }
        match name.as_str() {
            // 分式与组合数
            "frac" | "dfrac" | "tfrac" | "cfrac" => {
                let num = self.parse_arg_nodes();
                let den = self.parse_arg_nodes();
                Some(MathNode::Frac {
                    num,
                    den,
                    no_bar: false,
                })
            }
            "binom" | "dbinom" | "tbinom" => {
                let num = self.parse_arg_nodes();
                let den = self.parse_arg_nodes();
                Some(MathNode::Delim {
                    open: "(".into(),
                    close: ")".into(),
                    body: vec![MathNode::Frac { num, den, no_bar: true }],
                })
            }
            // 根式
            "sqrt" => {
                let deg = self.parse_optional_bracket_arg();
                let body = self.parse_arg_nodes();
                Some(MathNode::Rad { deg, body })
            }
            // 伸缩定界符
            "left" => {
                let open = self.read_delimiter_token();
                let body = self.parse_seq(Some(StopCond::RightDelim));
                let close = if self.starts_with_macro("right") {
                    let _ = self.read_macro_name();
                    self.read_delimiter_token()
                } else {
                    String::new()
                };
                Some(MathNode::Delim { open, close, body })
            }
            "right" => {
                // 孤立 \right：吞掉定界符并降级输出
                let d = self.read_delimiter_token();
                (!d.is_empty()).then_some(MathNode::Run {
                    text: d,
                    style: RunStyle::Operator,
                })
            }
            // 尺寸修饰符（透明透传下一个定界符）
            "big" | "Big" | "bigg" | "Bigg" | "bigl" | "bigr" | "Bigl" | "Bigr" | "biggl" | "biggr" | "Biggl"
            | "Biggr" => {
                let d = self.read_delimiter_token();
                (!d.is_empty()).then_some(MathNode::Run {
                    text: d,
                    style: RunStyle::Operator,
                })
            }
            // 环境（矩阵 / 分段函数 / 对齐）
            "begin" => self.parse_environment(),
            "end" => {
                // 孤立 \end{...}：跳过环境名避免死循环
                let _ = self.read_braced_raw();
                None
            }
            // 上下划线与重音
            "overline" => {
                let body = self.parse_arg_nodes();
                Some(MathNode::Bar { top: true, body })
            }
            "underline" => {
                let body = self.parse_arg_nodes();
                Some(MathNode::Bar { top: false, body })
            }
            "hat" | "widehat" => Some(MathNode::Accent {
                ch: "\u{0302}".into(),
                body: self.parse_arg_nodes(),
            }),
            "bar" => Some(MathNode::Accent {
                ch: "\u{0304}".into(),
                body: self.parse_arg_nodes(),
            }),
            "vec" => Some(MathNode::Accent {
                ch: "\u{20D7}".into(),
                body: self.parse_arg_nodes(),
            }),
            "tilde" | "widetilde" => Some(MathNode::Accent {
                ch: "\u{0303}".into(),
                body: self.parse_arg_nodes(),
            }),
            "dot" => Some(MathNode::Accent {
                ch: "\u{0307}".into(),
                body: self.parse_arg_nodes(),
            }),
            "ddot" => Some(MathNode::Accent {
                ch: "\u{0308}".into(),
                body: self.parse_arg_nodes(),
            }),
            "acute" => Some(MathNode::Accent {
                ch: "\u{0301}".into(),
                body: self.parse_arg_nodes(),
            }),
            "grave" => Some(MathNode::Accent {
                ch: "\u{0300}".into(),
                body: self.parse_arg_nodes(),
            }),
            "breve" => Some(MathNode::Accent {
                ch: "\u{0306}".into(),
                body: self.parse_arg_nodes(),
            }),
            "check" => Some(MathNode::Accent {
                ch: "\u{030C}".into(),
                body: self.parse_arg_nodes(),
            }),
            "overset" => {
                let lim = self.parse_arg_nodes();
                let base = self.parse_arg_nodes();
                Some(MathNode::LimUpp { base, lim })
            }
            "underset" => {
                let lim = self.parse_arg_nodes();
                let base = self.parse_arg_nodes();
                Some(MathNode::LimLow { base, lim })
            }
            // 文本与字体样式
            "text" | "textrm" | "textup" | "mbox" | "hbox" | "operatorname" => {
                let raw = self.read_braced_raw();
                Some(MathNode::Run {
                    text: raw,
                    style: RunStyle::Normal,
                })
            }
            "mathrm" | "mathsf" | "mathtt" => {
                let raw = self.read_braced_raw();
                Some(MathNode::Run {
                    text: raw,
                    style: RunStyle::Normal,
                })
            }
            "mathbf" | "boldsymbol" | "bm" => {
                let raw = self.read_braced_raw();
                Some(MathNode::Run {
                    text: raw,
                    style: RunStyle::Bold,
                })
            }
            "mathbb" => {
                let raw = self.read_braced_raw();
                Some(MathNode::Run {
                    text: raw,
                    style: RunStyle::DoubleStruck,
                })
            }
            "mathcal" => {
                let raw = self.read_braced_raw();
                Some(MathNode::Run {
                    text: raw,
                    style: RunStyle::Script,
                })
            }
            "mathfrak" => {
                let raw = self.read_braced_raw();
                Some(MathNode::Run {
                    text: raw,
                    style: RunStyle::Fraktur,
                })
            }
            "mathit" => {
                let raw = self.read_braced_raw();
                Some(MathNode::Run {
                    text: raw,
                    style: RunStyle::Math,
                })
            }
            // 排版样式开关（忽略本身）
            "displaystyle" | "textstyle" | "scriptstyle" | "scriptscriptstyle" | "limits" | "nolimits" | "notag"
            | "nonumber" => None,
            // 间距宏
            "quad" => Some(MathNode::Run {
                text: "\u{2001}".into(),
                style: RunStyle::Normal,
            }),
            "qquad" => Some(MathNode::Run {
                text: "\u{2001}\u{2001}".into(),
                style: RunStyle::Normal,
            }),
            "," | ";" | ":" | " " => Some(MathNode::Run {
                text: " ".into(),
                style: RunStyle::Normal,
            }),
            "!" => None,
            // 转义标点
            "{" | "}" | "%" | "_" | "&" | "$" | "#" => Some(MathNode::Run {
                text: name,
                style: RunStyle::Operator,
            }),
            "|" => Some(MathNode::Run {
                text: "‖".into(),
                style: RunStyle::Operator,
            }),
            "\\" => {
                // 独立换行 `\\`：跳过可选 `[4pt]`
                let _ = self.parse_optional_bracket_arg();
                Some(MathNode::Run {
                    text: " ".into(),
                    style: RunStyle::Normal,
                })
            }
            other => {
                if let Some((sym, style)) = lookup_latex_symbol(other) {
                    Some(MathNode::Run {
                        text: sym.to_string(),
                        style,
                    })
                } else if is_named_function(other) {
                    Some(MathNode::Run {
                        text: other.to_string(),
                        style: RunStyle::Normal,
                    })
                } else {
                    // 未知宏优雅降级为纯文本（不丢内容、不 panic）
                    Some(MathNode::Run {
                        text: format!("\\{other}"),
                        style: RunStyle::Normal,
                    })
                }
            }
        }
    }

    fn parse_environment(&mut self) -> Option<MathNode> {
        let env = self.read_braced_raw();
        let env_name = env.trim();
        if env_name == "array" {
            // 跳过列对齐参数如 `{cc}`
            let _ = self.read_braced_raw();
        }
        let mut rows: Vec<Vec<Vec<MathNode>>> = Vec::new();
        let mut cur_row: Vec<Vec<MathNode>> = Vec::new();
        while !self.is_eof() {
            let cell = self.parse_seq(Some(StopCond::EndEnv));
            cur_row.push(cell);
            self.skip_ws_and_comments();
            if self.peek_char() == Some('&') {
                self.next_char();
                continue;
            }
            if self.rest().starts_with("\\\\") {
                self.pos += 2;
                let _ = self.parse_optional_bracket_arg();
                rows.push(std::mem::take(&mut cur_row));
                continue;
            }
            if self.starts_with_macro("end") {
                let _ = self.read_macro_name();
                let _ = self.read_braced_raw();
                break;
            }
            // 未预期字符或 EOF 保护，避免死循环
            break;
        }
        if !cur_row.is_empty() && !(cur_row.len() == 1 && cur_row[0].is_empty() && !rows.is_empty()) {
            rows.push(cur_row);
        }
        if rows.is_empty() {
            rows.push(vec![Vec::new()]);
        }
        let matrix = MathNode::Matrix { rows };
        let delim = match env_name {
            "pmatrix" => Some(("(", ")")),
            "bmatrix" => Some(("[", "]")),
            "Bmatrix" => Some(("{", "}")),
            "vmatrix" => Some(("|", "|")),
            "Vmatrix" => Some(("‖", "‖")),
            "cases" | "dcases" | "rcases" => Some(("{", "")),
            _ => None,
        };
        match delim {
            Some((open, close)) => Some(MathNode::Delim {
                open: open.into(),
                close: close.into(),
                body: vec![matrix],
            }),
            None => Some(matrix),
        }
    }
}

fn classify_nary_symbol(sym: &str) -> Option<bool> {
    match sym {
        "∫" | "∬" | "∭" | "∮" => Some(true),
        "∑" | "∏" | "∐" | "⋃" | "⋂" | "⋁" | "⋀" | "⨁" | "⨂" => Some(false),
        _ => None,
    }
}

fn is_limit_operator(name: &str) -> bool {
    matches!(name, "lim" | "limsup" | "liminf" | "max" | "min" | "sup" | "inf")
}

fn is_named_function(name: &str) -> bool {
    matches!(
        name,
        "sin"
            | "cos"
            | "tan"
            | "cot"
            | "sec"
            | "csc"
            | "arcsin"
            | "arccos"
            | "arctan"
            | "sinh"
            | "cosh"
            | "tanh"
            | "coth"
            | "log"
            | "ln"
            | "lg"
            | "exp"
            | "det"
            | "dim"
            | "ker"
            | "hom"
            | "deg"
            | "gcd"
            | "Pr"
            | "arg"
            | "max"
            | "min"
            | "sup"
            | "inf"
            | "lim"
            | "limsup"
            | "liminf"
            | "mod"
            | "bmod"
    )
}

fn lookup_latex_symbol(name: &str) -> Option<(&'static str, RunStyle)> {
    let pair = match name {
        // 小写希腊字母
        "alpha" => ("α", RunStyle::Math),
        "beta" => ("β", RunStyle::Math),
        "gamma" => ("γ", RunStyle::Math),
        "delta" => ("δ", RunStyle::Math),
        "epsilon" => ("ϵ", RunStyle::Math),
        "varepsilon" => ("ε", RunStyle::Math),
        "zeta" => ("ζ", RunStyle::Math),
        "eta" => ("η", RunStyle::Math),
        "theta" => ("θ", RunStyle::Math),
        "vartheta" => ("ϑ", RunStyle::Math),
        "iota" => ("ι", RunStyle::Math),
        "kappa" => ("κ", RunStyle::Math),
        "lambda" => ("λ", RunStyle::Math),
        "mu" => ("μ", RunStyle::Math),
        "nu" => ("ν", RunStyle::Math),
        "xi" => ("ξ", RunStyle::Math),
        "omicron" => ("ο", RunStyle::Math),
        "pi" => ("π", RunStyle::Math),
        "varpi" => ("ϖ", RunStyle::Math),
        "rho" => ("ρ", RunStyle::Math),
        "varrho" => ("ϱ", RunStyle::Math),
        "sigma" => ("σ", RunStyle::Math),
        "varsigma" => ("ς", RunStyle::Math),
        "tau" => ("τ", RunStyle::Math),
        "upsilon" => ("υ", RunStyle::Math),
        "phi" => ("ϕ", RunStyle::Math),
        "varphi" => ("φ", RunStyle::Math),
        "chi" => ("χ", RunStyle::Math),
        "psi" => ("ψ", RunStyle::Math),
        "omega" => ("ω", RunStyle::Math),
        // 大写希腊字母
        "Gamma" => ("Γ", RunStyle::Normal),
        "Delta" => ("Δ", RunStyle::Normal),
        "Theta" => ("Θ", RunStyle::Normal),
        "Lambda" => ("Λ", RunStyle::Normal),
        "Xi" => ("Ξ", RunStyle::Normal),
        "Pi" => ("Π", RunStyle::Normal),
        "Sigma" => ("Σ", RunStyle::Normal),
        "Upsilon" => ("Υ", RunStyle::Normal),
        "Phi" => ("Φ", RunStyle::Normal),
        "Psi" => ("Ψ", RunStyle::Normal),
        "Omega" => ("Ω", RunStyle::Normal),
        // 巨算符
        "sum" => ("∑", RunStyle::Operator),
        "prod" => ("∏", RunStyle::Operator),
        "coprod" => ("∐", RunStyle::Operator),
        "int" => ("∫", RunStyle::Operator),
        "iint" => ("∬", RunStyle::Operator),
        "iiint" => ("∭", RunStyle::Operator),
        "oint" => ("∮", RunStyle::Operator),
        "bigcup" => ("⋃", RunStyle::Operator),
        "bigcap" => ("⋂", RunStyle::Operator),
        "bigvee" => ("⋁", RunStyle::Operator),
        "bigwedge" => ("⋀", RunStyle::Operator),
        "bigoplus" => ("⨁", RunStyle::Operator),
        "bigotimes" => ("⨂", RunStyle::Operator),
        // 二元运算与关系符
        "pm" => ("±", RunStyle::Operator),
        "mp" => ("∓", RunStyle::Operator),
        "times" => ("×", RunStyle::Operator),
        "div" => ("÷", RunStyle::Operator),
        "cdot" => ("·", RunStyle::Operator),
        "cdots" => ("⋯", RunStyle::Operator),
        "ldots" | "dots" => ("…", RunStyle::Operator),
        "vdots" => ("⋮", RunStyle::Operator),
        "ddots" => ("⋱", RunStyle::Operator),
        "leq" | "le" => ("≤", RunStyle::Operator),
        "geq" | "ge" => ("≥", RunStyle::Operator),
        "neq" | "ne" => ("≠", RunStyle::Operator),
        "approx" => ("≈", RunStyle::Operator),
        "equiv" => ("≡", RunStyle::Operator),
        "sim" => ("∼", RunStyle::Operator),
        "simeq" => ("≃", RunStyle::Operator),
        "cong" => ("≅", RunStyle::Operator),
        "propto" => ("∝", RunStyle::Operator),
        "ll" => ("≪", RunStyle::Operator),
        "gg" => ("≫", RunStyle::Operator),
        "infty" => ("∞", RunStyle::Normal),
        "partial" => ("∂", RunStyle::Operator),
        "nabla" => ("∇", RunStyle::Operator),
        "in" => ("∈", RunStyle::Operator),
        "notin" => ("∉", RunStyle::Operator),
        "ni" => ("∋", RunStyle::Operator),
        "subset" => ("⊂", RunStyle::Operator),
        "supset" => ("⊃", RunStyle::Operator),
        "subseteq" => ("⊆", RunStyle::Operator),
        "supseteq" => ("⊇", RunStyle::Operator),
        "cup" => ("∪", RunStyle::Operator),
        "cap" => ("∩", RunStyle::Operator),
        "setminus" => ("∖", RunStyle::Operator),
        "emptyset" => ("∅", RunStyle::Normal),
        "varnothing" => ("∅", RunStyle::Normal),
        "forall" => ("∀", RunStyle::Operator),
        "exists" => ("∃", RunStyle::Operator),
        "nexists" => ("∄", RunStyle::Operator),
        "neg" | "lnot" => ("¬", RunStyle::Operator),
        "land" | "wedge" => ("∧", RunStyle::Operator),
        "lor" | "vee" => ("∨", RunStyle::Operator),
        "to" | "rightarrow" => ("→", RunStyle::Operator),
        "leftarrow" | "gets" => ("←", RunStyle::Operator),
        "leftrightarrow" => ("↔", RunStyle::Operator),
        "Rightarrow" | "implies" => ("⇒", RunStyle::Operator),
        "Leftarrow" => ("⇐", RunStyle::Operator),
        "Leftrightarrow" | "iff" => ("⇔", RunStyle::Operator),
        "mapsto" => ("↦", RunStyle::Operator),
        "uparrow" => ("↑", RunStyle::Operator),
        "downarrow" => ("↓", RunStyle::Operator),
        "circ" => ("∘", RunStyle::Operator),
        "bullet" => ("•", RunStyle::Operator),
        "star" => ("⋆", RunStyle::Operator),
        "ast" => ("∗", RunStyle::Operator),
        "oplus" => ("⊕", RunStyle::Operator),
        "otimes" => ("⊗", RunStyle::Operator),
        "perp" => ("⊥", RunStyle::Operator),
        "parallel" => ("∥", RunStyle::Operator),
        "angle" => ("∠", RunStyle::Operator),
        "triangle" => ("△", RunStyle::Operator),
        "degree" => ("°", RunStyle::Normal),
        "prime" => ("′", RunStyle::Operator),
        "hbar" => ("ℏ", RunStyle::Math),
        "ell" => ("ℓ", RunStyle::Math),
        "Re" => ("ℜ", RunStyle::Normal),
        "Im" => ("ℑ", RunStyle::Normal),
        "aleph" => ("ℵ", RunStyle::Normal),
        "wp" => ("℘", RunStyle::Math),
        "therefore" => ("∴", RunStyle::Operator),
        "because" => ("∵", RunStyle::Operator),
        "mid" => ("∣", RunStyle::Operator),
        "nmid" => ("∤", RunStyle::Operator),
        "langle" => ("⟨", RunStyle::Operator),
        "rangle" => ("⟩", RunStyle::Operator),
        "lfloor" => ("⌊", RunStyle::Operator),
        "rfloor" => ("⌋", RunStyle::Operator),
        "lceil" => ("⌈", RunStyle::Operator),
        "rceil" => ("⌉", RunStyle::Operator),
        _ => return None,
    };
    Some(pair)
}

// ============================================================================
// MathML 序列化
// ============================================================================

fn emit_mathml_seq(nodes: &[MathNode], out: &mut String) {
    for node in nodes {
        emit_mathml_node(node, out);
    }
}

fn emit_mathml_group(nodes: &[MathNode], out: &mut String) {
    if nodes.len() == 1 {
        emit_mathml_node(&nodes[0], out);
    } else {
        out.push_str("<mrow>");
        emit_mathml_seq(nodes, out);
        out.push_str("</mrow>");
    }
}

fn emit_mathml_node(node: &MathNode, out: &mut String) {
    match node {
        MathNode::Run { text, style } => {
            let escaped = xml_escape(text);
            match style {
                RunStyle::Operator => {
                    out.push_str("<mo>");
                    out.push_str(&escaped);
                    out.push_str("</mo>");
                }
                RunStyle::Normal => {
                    if !text.is_empty() && text.chars().all(|c| c.is_ascii_digit() || c == '.') {
                        out.push_str("<mn>");
                        out.push_str(&escaped);
                        out.push_str("</mn>");
                    } else if text.contains(' ') {
                        out.push_str("<mtext>");
                        out.push_str(&escaped);
                        out.push_str("</mtext>");
                    } else {
                        out.push_str("<mi mathvariant=\"normal\">");
                        out.push_str(&escaped);
                        out.push_str("</mi>");
                    }
                }
                RunStyle::Bold => {
                    out.push_str("<mi mathvariant=\"bold\">");
                    out.push_str(&escaped);
                    out.push_str("</mi>");
                }
                RunStyle::DoubleStruck => {
                    out.push_str("<mi mathvariant=\"double-struck\">");
                    out.push_str(&escaped);
                    out.push_str("</mi>");
                }
                RunStyle::Script => {
                    out.push_str("<mi mathvariant=\"script\">");
                    out.push_str(&escaped);
                    out.push_str("</mi>");
                }
                RunStyle::Fraktur => {
                    out.push_str("<mi mathvariant=\"fraktur\">");
                    out.push_str(&escaped);
                    out.push_str("</mi>");
                }
                RunStyle::Math => {
                    out.push_str("<mi>");
                    out.push_str(&escaped);
                    out.push_str("</mi>");
                }
            }
        }
        MathNode::Frac { num, den, no_bar } => {
            if *no_bar {
                out.push_str("<mfrac linethickness=\"0\">");
            } else {
                out.push_str("<mfrac>");
            }
            emit_mathml_group(num, out);
            emit_mathml_group(den, out);
            out.push_str("</mfrac>");
        }
        MathNode::Rad { deg, body } => match deg {
            Some(d) => {
                out.push_str("<mroot>");
                emit_mathml_group(body, out);
                emit_mathml_group(d, out);
                out.push_str("</mroot>");
            }
            None => {
                out.push_str("<msqrt>");
                emit_mathml_seq(body, out);
                out.push_str("</msqrt>");
            }
        },
        MathNode::Script { base, sub, sup } => match (sub, sup) {
            (Some(sb), Some(sp)) => {
                out.push_str("<msubsup>");
                emit_mathml_node(base, out);
                emit_mathml_group(sb, out);
                emit_mathml_group(sp, out);
                out.push_str("</msubsup>");
            }
            (Some(sb), None) => {
                out.push_str("<msub>");
                emit_mathml_node(base, out);
                emit_mathml_group(sb, out);
                out.push_str("</msub>");
            }
            (None, Some(sp)) => {
                out.push_str("<msup>");
                emit_mathml_node(base, out);
                emit_mathml_group(sp, out);
                out.push_str("</msup>");
            }
            (None, None) => emit_mathml_node(base, out),
        },
        MathNode::Nary {
            op,
            is_integral,
            sub,
            sup,
            body,
        } => {
            out.push_str("<mrow>");
            let op_xml = format!("<mo>{}</mo>", xml_escape(op));
            match (sub, sup, *is_integral) {
                (Some(sb), Some(sp), true) => {
                    out.push_str("<msubsup>");
                    out.push_str(&op_xml);
                    emit_mathml_group(sb, out);
                    emit_mathml_group(sp, out);
                    out.push_str("</msubsup>");
                }
                (Some(sb), Some(sp), false) => {
                    out.push_str("<munderover>");
                    out.push_str(&op_xml);
                    emit_mathml_group(sb, out);
                    emit_mathml_group(sp, out);
                    out.push_str("</munderover>");
                }
                (Some(sb), None, true) => {
                    out.push_str("<msub>");
                    out.push_str(&op_xml);
                    emit_mathml_group(sb, out);
                    out.push_str("</msub>");
                }
                (Some(sb), None, false) => {
                    out.push_str("<munder>");
                    out.push_str(&op_xml);
                    emit_mathml_group(sb, out);
                    out.push_str("</munder>");
                }
                (None, Some(sp), true) => {
                    out.push_str("<msup>");
                    out.push_str(&op_xml);
                    emit_mathml_group(sp, out);
                    out.push_str("</msup>");
                }
                (None, Some(sp), false) => {
                    out.push_str("<mover>");
                    out.push_str(&op_xml);
                    emit_mathml_group(sp, out);
                    out.push_str("</mover>");
                }
                (None, None, _) => out.push_str(&op_xml),
            }
            emit_mathml_seq(body, out);
            out.push_str("</mrow>");
        }
        MathNode::LimLow { base, lim } => {
            out.push_str("<munder>");
            emit_mathml_group(base, out);
            emit_mathml_group(lim, out);
            out.push_str("</munder>");
        }
        MathNode::LimUpp { base, lim } => {
            out.push_str("<mover>");
            emit_mathml_group(base, out);
            emit_mathml_group(lim, out);
            out.push_str("</mover>");
        }
        MathNode::Delim { open, close, body } => {
            out.push_str("<mrow>");
            if !open.is_empty() {
                out.push_str("<mo stretchy=\"true\">");
                out.push_str(&xml_escape(open));
                out.push_str("</mo>");
            }
            emit_mathml_seq(body, out);
            if !close.is_empty() {
                out.push_str("<mo stretchy=\"true\">");
                out.push_str(&xml_escape(close));
                out.push_str("</mo>");
            }
            out.push_str("</mrow>");
        }
        MathNode::Matrix { rows } => {
            out.push_str("<mtable>");
            for row in rows {
                out.push_str("<mtr>");
                for cell in row {
                    out.push_str("<mtd>");
                    emit_mathml_seq(cell, out);
                    out.push_str("</mtd>");
                }
                out.push_str("</mtr>");
            }
            out.push_str("</mtable>");
        }
        MathNode::Accent { ch, body } => {
            out.push_str("<mover accent=\"true\">");
            emit_mathml_group(body, out);
            out.push_str("<mo>");
            out.push_str(&xml_escape(ch));
            out.push_str("</mo></mover>");
        }
        MathNode::Bar { top, body } => {
            if *top {
                out.push_str("<mover>");
                emit_mathml_group(body, out);
                out.push_str("<mo>‾</mo></mover>");
            } else {
                out.push_str("<munder>");
                emit_mathml_group(body, out);
                out.push_str("<mo>_</mo></munder>");
            }
        }
        MathNode::Group(inner) => emit_mathml_group(inner, out),
    }
}

// ============================================================================
// OMML 序列化（Microsoft Word / WPS 原生公式 XML）
// ============================================================================

fn emit_omml_seq(nodes: &[MathNode], out: &mut String) {
    for node in nodes {
        emit_omml_node(node, out);
    }
}

fn emit_omml_run(text: &str, style: RunStyle, out: &mut String) {
    out.push_str("<m:r>");
    match style {
        RunStyle::Math | RunStyle::Operator => {}
        RunStyle::Normal => out.push_str("<m:rPr><m:nor/></m:rPr>"),
        RunStyle::Bold => out.push_str("<m:rPr><m:sty m:val=\"b\"/></m:rPr>"),
        RunStyle::DoubleStruck => {
            out.push_str("<m:rPr><m:scr m:val=\"double-struck\"/><m:sty m:val=\"p\"/></m:rPr>");
        }
        RunStyle::Script => {
            out.push_str("<m:rPr><m:scr m:val=\"script\"/><m:sty m:val=\"p\"/></m:rPr>");
        }
        RunStyle::Fraktur => {
            out.push_str("<m:rPr><m:scr m:val=\"fraktur\"/><m:sty m:val=\"p\"/></m:rPr>");
        }
    }
    let preserve = text.starts_with(' ') || text.ends_with(' ');
    if preserve {
        out.push_str("<m:t xml:space=\"preserve\">");
    } else {
        out.push_str("<m:t>");
    }
    out.push_str(&xml_escape(text));
    out.push_str("</m:t></m:r>");
}

fn emit_omml_node(node: &MathNode, out: &mut String) {
    match node {
        MathNode::Run { text, style } => emit_omml_run(text, *style, out),
        MathNode::Frac { num, den, no_bar } => {
            out.push_str("<m:f>");
            if *no_bar {
                out.push_str("<m:fPr><m:type m:val=\"noBar\"/></m:fPr>");
            }
            out.push_str("<m:num>");
            emit_omml_seq(num, out);
            out.push_str("</m:num><m:den>");
            emit_omml_seq(den, out);
            out.push_str("</m:den></m:f>");
        }
        MathNode::Rad { deg, body } => {
            out.push_str("<m:rad>");
            match deg {
                Some(d) => {
                    out.push_str("<m:deg>");
                    emit_omml_seq(d, out);
                    out.push_str("</m:deg>");
                }
                None => {
                    out.push_str("<m:radPr><m:degHide m:val=\"1\"/></m:radPr><m:deg/>");
                }
            }
            out.push_str("<m:e>");
            emit_omml_seq(body, out);
            out.push_str("</m:e></m:rad>");
        }
        MathNode::Script { base, sub, sup } => match (sub, sup) {
            (Some(sb), Some(sp)) => {
                out.push_str("<m:sSubSup><m:e>");
                emit_omml_node(base, out);
                out.push_str("</m:e><m:sub>");
                emit_omml_seq(sb, out);
                out.push_str("</m:sub><m:sup>");
                emit_omml_seq(sp, out);
                out.push_str("</m:sup></m:sSubSup>");
            }
            (Some(sb), None) => {
                out.push_str("<m:sSub><m:e>");
                emit_omml_node(base, out);
                out.push_str("</m:e><m:sub>");
                emit_omml_seq(sb, out);
                out.push_str("</m:sub></m:sSub>");
            }
            (None, Some(sp)) => {
                out.push_str("<m:sSup><m:e>");
                emit_omml_node(base, out);
                out.push_str("</m:e><m:sup>");
                emit_omml_seq(sp, out);
                out.push_str("</m:sup></m:sSup>");
            }
            (None, None) => emit_omml_node(base, out),
        },
        MathNode::Nary {
            op,
            is_integral,
            sub,
            sup,
            body,
        } => {
            out.push_str("<m:nary><m:naryPr><m:chr m:val=\"");
            out.push_str(&xml_escape_attr(op));
            out.push_str("\"/><m:limLoc m:val=\"");
            out.push_str(if *is_integral { "subSup" } else { "undOvr" });
            out.push_str("\"/>");
            if sub.is_none() {
                out.push_str("<m:subHide m:val=\"1\"/>");
            }
            if sup.is_none() {
                out.push_str("<m:supHide m:val=\"1\"/>");
            }
            out.push_str("</m:naryPr>");
            match sub {
                Some(sb) => {
                    out.push_str("<m:sub>");
                    emit_omml_seq(sb, out);
                    out.push_str("</m:sub>");
                }
                None => out.push_str("<m:sub/>"),
            }
            match sup {
                Some(sp) => {
                    out.push_str("<m:sup>");
                    emit_omml_seq(sp, out);
                    out.push_str("</m:sup>");
                }
                None => out.push_str("<m:sup/>"),
            }
            if body.is_empty() {
                out.push_str("<m:e/>");
            } else {
                out.push_str("<m:e>");
                emit_omml_seq(body, out);
                out.push_str("</m:e>");
            }
            out.push_str("</m:nary>");
        }
        MathNode::LimLow { base, lim } => {
            out.push_str("<m:limLow><m:e>");
            emit_omml_seq(base, out);
            out.push_str("</m:e><m:lim>");
            emit_omml_seq(lim, out);
            out.push_str("</m:lim></m:limLow>");
        }
        MathNode::LimUpp { base, lim } => {
            out.push_str("<m:limUpp><m:e>");
            emit_omml_seq(base, out);
            out.push_str("</m:e><m:lim>");
            emit_omml_seq(lim, out);
            out.push_str("</m:lim></m:limUpp>");
        }
        MathNode::Delim { open, close, body } => {
            out.push_str("<m:d><m:dPr><m:begChr m:val=\"");
            out.push_str(&xml_escape_attr(open));
            out.push_str("\"/><m:endChr m:val=\"");
            out.push_str(&xml_escape_attr(close));
            out.push_str("\"/></m:dPr><m:e>");
            emit_omml_seq(body, out);
            out.push_str("</m:e></m:d>");
        }
        MathNode::Matrix { rows } => {
            let max_cols = rows.iter().map(Vec::len).max().unwrap_or(1).max(1);
            out.push_str(&format!(
                "<m:m><m:mPr><m:mcs><m:mc><m:mcPr><m:count m:val=\"{max_cols}\"/><m:mcJc m:val=\"center\"/></m:mcPr></m:mc></m:mcs></m:mPr>"
            ));
            for row in rows {
                out.push_str("<m:mr>");
                for col_idx in 0..max_cols {
                    out.push_str("<m:e>");
                    if let Some(cell) = row.get(col_idx) {
                        emit_omml_seq(cell, out);
                    }
                    out.push_str("</m:e>");
                }
                out.push_str("</m:mr>");
            }
            out.push_str("</m:m>");
        }
        MathNode::Accent { ch, body } => {
            out.push_str("<m:acc><m:accPr><m:chr m:val=\"");
            out.push_str(&xml_escape_attr(ch));
            out.push_str("\"/></m:accPr><m:e>");
            emit_omml_seq(body, out);
            out.push_str("</m:e></m:acc>");
        }
        MathNode::Bar { top, body } => {
            let pos = if *top { "top" } else { "bot" };
            out.push_str(&format!("<m:bar><m:barPr><m:pos m:val=\"{pos}\"/></m:barPr><m:e>"));
            emit_omml_seq(body, out);
            out.push_str("</m:e></m:bar>");
        }
        MathNode::Group(inner) => emit_omml_seq(inner, out),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_fractions_nested_roots_and_strips_delimiters() {
        let latex = "$$\\frac{-b \\pm \\sqrt{b^2 - 4ac}}{2a}$$";
        let mathml = latex_to_mathml(latex);
        assert!(mathml.contains("<mfrac>"), "{mathml}");
        assert!(mathml.contains("<msqrt>"), "{mathml}");
        assert!(mathml.contains("<msup>"), "{mathml}");
        assert!(mathml.contains("±"), "{mathml}");

        let omml = latex_to_omml(latex);
        assert!(
            omml.starts_with("<m:oMathPara xmlns:m=\"http://schemas.openxmlformats.org/officeDocument/2006/math\">")
        );
        assert!(omml.ends_with("</m:oMathPara>"));
        assert!(omml.contains("<m:f><m:num>"), "{omml}");
        assert!(
            omml.contains("<m:rad><m:radPr><m:degHide m:val=\"1\"/></m:radPr>"),
            "{omml}"
        );
        assert!(omml.contains("<m:sSup>"), "{omml}");
        assert!(omml.contains("±"), "{omml}");

        // 嵌套高次根式 \sqrt[3]{\sqrt{x} + 1}
        let nested = latex_to_omml("\\[\\sqrt[3]{\\sqrt{x} + 1}\\]");
        assert!(
            nested.contains("<m:rad><m:deg><m:r><m:rPr><m:nor/></m:rPr><m:t>3</m:t></m:r></m:deg>"),
            "{nested}"
        );
        assert!(nested.contains("<m:degHide m:val=\"1\"/>"), "{nested}");
    }

    #[test]
    fn converts_sub_sup_combined_and_big_operators_with_limits() {
        let scripts = latex_to_omml("x_i + y^2 + a_{n+1}^{2k}");
        assert!(scripts.contains("<m:sSub>"), "{scripts}");
        assert!(scripts.contains("<m:sSup>"), "{scripts}");
        assert!(scripts.contains("<m:sSubSup>"), "{scripts}");

        let sum = latex_to_omml("\\sum_{i=1}^{n} \\frac{1}{i^2} = \\frac{\\pi^2}{6}");
        assert!(sum.contains("<m:nary>"), "{sum}");
        assert!(sum.contains("<m:chr m:val=\"∑\"/>"), "{sum}");
        assert!(sum.contains("<m:limLoc m:val=\"undOvr\"/>"), "{sum}");
        assert!(sum.contains("π"), "{sum}");

        let integral = latex_to_omml("\\int_0^{\\infty} e^{-x} dx");
        assert!(integral.contains("<m:chr m:val=\"∫\"/>"), "{integral}");
        assert!(integral.contains("<m:limLoc m:val=\"subSup\"/>"), "{integral}");
        assert!(integral.contains("∞"), "{integral}");

        let lim = latex_to_omml("\\lim_{x \\to 0} \\frac{\\sin x}{x} = 1");
        assert!(lim.contains("<m:limLow>"), "{lim}");
        assert!(lim.contains("→"), "{lim}");
        assert!(lim.contains("<m:t>sin</m:t>"), "{lim}");
    }

    #[test]
    fn converts_delimiters_matrices_accents_styles_and_greek_symbols() {
        let mat =
            latex_to_omml("\\left( \\begin{pmatrix} \\alpha & \\beta \\\\ \\Gamma & \\Omega \\end{pmatrix} \\right)");
        assert!(
            mat.contains("<m:d><m:dPr><m:begChr m:val=\"(\"/><m:endChr m:val=\")\"/></m:dPr>"),
            "{mat}"
        );
        assert!(mat.contains("<m:m>"), "{mat}");
        assert!(mat.contains("<m:mr>"), "{mat}");
        assert!(
            mat.contains("α") && mat.contains("β") && mat.contains("Γ") && mat.contains("Ω"),
            "{mat}"
        );

        let cases = latex_to_omml("f(x) = \\begin{cases} x^2 & x \\geq 0 \\\\ -x & x < 0 \\end{cases}");
        assert!(
            cases.contains("<m:begChr m:val=\"{\"/><m:endChr m:val=\"\"/>"),
            "{cases}"
        );
        assert!(cases.contains("≥") && cases.contains("&lt;"), "{cases}");

        let styled =
            latex_to_omml("\\hat{x} + \\overline{y} + \\vec{v} + \\mathbf{A} + \\mathbb{R} + \\text{if } a \\neq b");
        assert!(styled.contains("<m:acc>"), "{styled}");
        assert!(
            styled.contains("<m:bar><m:barPr><m:pos m:val=\"top\"/></m:barPr>"),
            "{styled}"
        );
        assert!(styled.contains("<m:sty m:val=\"b\"/>"), "{styled}");
        assert!(styled.contains("<m:scr m:val=\"double-struck\"/>"), "{styled}");
        assert!(styled.contains("≠"), "{styled}");
    }

    #[test]
    fn sanitizes_omml_for_word_stripping_xml_decl_and_ensuring_namespace() {
        let dirty = "  \u{FEFF}<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n  <m:oMathPara><m:oMath><m:r><m:t>a < b & c</m:t></m:r></m:oMath></m:oMathPara>  \r\n";
        let clean = sanitize_omml_for_word(dirty);
        assert!(!clean.contains("<?xml"), "不得含 XML 声明：{clean}");
        assert!(clean.starts_with("<m:oMathPara "), "应去除前导空白：{clean}");
        assert!(clean.ends_with("</m:oMathPara>"), "应去除尾部空白：{clean}");
        assert!(
            clean.contains(&format!("xmlns:m=\"{OMML_NAMESPACE}\"")),
            "根节点必须包含 xmlns:m：{clean}"
        );
        assert!(
            clean.contains("<m:t>a &lt; b &amp; c</m:t>"),
            "文本节点应正确转义：{clean}"
        );

        // 单个 <m:oMath> 根节点也补齐 xmlns:m
        let single = sanitize_omml_for_word("<?xml version=\"1.0\"?><m:oMath><m:r><m:t>x</m:t></m:r></m:oMath>");
        assert!(!single.contains("<?xml"));
        assert!(single.starts_with(&format!("<m:oMath xmlns:m=\"{OMML_NAMESPACE}\">")));
    }

    #[test]
    fn malformed_and_unknown_macros_never_panic() {
        let nasty_cases = [
            "",
            "   ",
            "\\",
            "\\frac{a}{",
            "\\frac{a",
            "\\sqrt[3{x",
            "\\left( x + y",
            "\\right)",
            "\\begin{pmatrix} 1 & 2 \\\\ 3",
            "\\end{matrix}",
            "{{{a_b^c",
            "}}}}}",
            "\\unknownmacro{123} + \\anotherfoo",
            "a < b & c > d",
            "```latex\n\\frac{1}{2}\n```",
        ];
        for case in nasty_cases {
            let omml = latex_to_omml(case);
            assert!(omml.contains("xmlns:m="), "case={case:?} -> {omml}");
            assert!(!omml.contains("<?xml"), "case={case:?} -> {omml}");
            let mml = latex_to_mathml(case);
            assert!(mml.starts_with("<math "), "case={case:?} -> {mml}");
        }
        // 未知宏作为纯文本降级保留
        let unk = latex_to_omml("\\mycustomop x");
        assert!(unk.contains("\\mycustomop"), "{unk}");
    }
}
