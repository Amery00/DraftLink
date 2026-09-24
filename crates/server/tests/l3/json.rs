//! 用例驱动自带的极简 JSON 解析器（**测试基建**，不进产品依赖图）。
//!
//! # 为什么不引 `serde_json`
//!
//! 本仓库的 `serde_json` 只在各 crate 的 `[dependencies]` 里，加进
//! `[dev-dependencies]` 会让 `cargo test` 的解析结果发生变化（可能引新包），
//! 而当前环境的网络不可靠、构建必须离线可复现。
//!
//! 更重要的理由是**门禁应当只依赖被测物**：用例 JSON 的读取属于验收基建，
//! 写成一份 200 行的确定性解析器，比把"能不能跑门禁"绑在第三方包的版本解析上更稳。
//! 代价是这份解析器只支持用例真正用到的 JSON 子集 —— 这是**刻意的**，
//! 它不支持的东西会明确报错，不会静默解析成错的值。
//!
//! 纪律：解析失败一律返回 `Err(String)`（含位置），**绝不 panic、绝不猜**。

/// JSON 值（只覆盖用例 schema 用到的子集）。
#[derive(Clone, Debug, PartialEq)]
pub enum Json {
    /// `null`
    Null,
    /// `true` / `false`
    Bool(bool),
    /// 整数（用例里的 `num` / `den` / `lamport` / `seq` / `index` 全是整数）
    Int(i64),
    /// 字符串
    Str(String),
    /// 数组
    Array(Vec<Json>),
    /// 对象（保序，便于报错时按原文顺序列出字段）
    Object(Vec<(String, Json)>),
}

impl Json {
    /// 对象取字段。
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Self::Object(fields) => fields.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    /// 数组元素。
    #[must_use]
    pub fn as_array(&self) -> Option<&[Json]> {
        match self {
            Self::Array(items) => Some(items),
            _ => None,
        }
    }

    /// 字符串。
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s),
            _ => None,
        }
    }

    /// 整数。
    #[must_use]
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(v) => Some(*v),
            _ => None,
        }
    }

    /// 可选的 `u64`（负数被拒绝，而不是悄悄取绝对值）。
    #[must_use]
    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Int(v) if *v >= 0 => Some(*v as u64),
            _ => None,
        }
    }

    /// 布尔。
    #[must_use]
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    /// 类型名（报错文案用）。
    #[must_use]
    pub const fn type_name(&self) -> &'static str {
        match self {
            Self::Null => "null",
            Self::Bool(_) => "bool",
            Self::Int(_) => "int",
            Self::Str(_) => "string",
            Self::Array(_) => "array",
            Self::Object(_) => "object",
        }
    }
}

/// 带位置信息的解析。
///
/// 作为参考实现的形状与手写解析器一致：一次扫描、遇到第一个错误即停。
pub fn parse(input: &str) -> Result<Json, String> {
    let mut p = Parser {
        chars: input.chars().collect(),
        pos: 0,
    };
    p.skip_ws();
    let value = p.value()?;
    p.skip_ws();
    if p.pos != p.chars.len() {
        return Err(format!("第 {} 字符处有多余内容", p.pos));
    }
    Ok(value)
}

struct Parser {
    chars: Vec<char>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek();
        if c.is_some() {
            self.pos += 1;
        }
        c
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(' ' | '\t' | '\n' | '\r')) {
            self.pos += 1;
        }
    }

    fn expect(&mut self, expected: char) -> Result<(), String> {
        match self.bump() {
            Some(c) if c == expected => Ok(()),
            Some(c) => Err(format!(
                "第 {} 字符处期望 {expected:?}，实际 {c:?}",
                self.pos
            )),
            None => Err(format!("输入在第 {} 字符处意外结束", self.pos)),
        }
    }

    fn literal(&mut self, word: &str) -> Result<(), String> {
        for expected in word.chars() {
            self.expect(expected)?;
        }
        Ok(())
    }

    fn value(&mut self) -> Result<Json, String> {
        self.skip_ws();
        match self.peek() {
            Some('{') => self.object(),
            Some('[') => self.array(),
            Some('"') => Ok(Json::Str(self.string()?)),
            Some('t') => {
                self.literal("true")?;
                Ok(Json::Bool(true))
            }
            Some('f') => {
                self.literal("false")?;
                Ok(Json::Bool(false))
            }
            Some('n') => {
                self.literal("null")?;
                Ok(Json::Null)
            }
            Some(c) if c == '-' || c.is_ascii_digit() => self.number(),
            Some(c) => Err(format!("第 {} 字符处出现非法起始字符 {c:?}", self.pos)),
            None => Err("输入意外结束".to_string()),
        }
    }

    fn object(&mut self) -> Result<Json, String> {
        self.expect('{')?;
        let mut fields = Vec::new();
        self.skip_ws();
        if self.peek() == Some('}') {
            self.pos += 1;
            return Ok(Json::Object(fields));
        }
        loop {
            self.skip_ws();
            let key = self.string()?;
            self.skip_ws();
            self.expect(':')?;
            let value = self.value()?;
            fields.push((key, value));
            self.skip_ws();
            match self.bump() {
                Some(',') => {}
                Some('}') => break,
                Some(c) => {
                    return Err(format!(
                        "第 {} 字符处期望 ',' 或 '}}'，实际 {c:?}",
                        self.pos
                    ))
                }
                None => return Err("对象未闭合".to_string()),
            }
        }
        Ok(Json::Object(fields))
    }

    fn array(&mut self) -> Result<Json, String> {
        self.expect('[')?;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(']') {
            self.pos += 1;
            return Ok(Json::Array(items));
        }
        loop {
            let value = self.value()?;
            items.push(value);
            self.skip_ws();
            match self.bump() {
                Some(',') => {}
                Some(']') => break,
                Some(c) => {
                    return Err(format!("第 {} 字符处期望 ',' 或 ']'，实际 {c:?}", self.pos))
                }
                None => return Err("数组未闭合".to_string()),
            }
        }
        Ok(Json::Array(items))
    }

    fn string(&mut self) -> Result<String, String> {
        self.expect('"')?;
        let mut out = String::new();
        loop {
            match self.bump() {
                Some('"') => break,
                Some('\\') => match self.bump() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('/') => out.push('/'),
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('r') => out.push('\r'),
                    Some('b') => out.push('\u{0008}'),
                    Some('f') => out.push('\u{000C}'),
                    Some('u') => {
                        let mut code = 0u32;
                        for _ in 0..4 {
                            let c = self.bump().ok_or_else(|| "\\u 转义不完整".to_string())?;
                            let digit = c
                                .to_digit(16)
                                .ok_or_else(|| format!("\\u 转义里出现非十六进制字符 {c:?}"))?;
                            code = code * 16 + digit;
                        }
                        let ch = char::from_u32(code)
                            .ok_or_else(|| format!("\\u{code:04X} 不是合法码点"))?;
                        out.push(ch);
                    }
                    other => return Err(format!("未知转义 \\{other:?}")),
                },
                Some(c) => out.push(c),
                None => return Err("字符串未闭合".to_string()),
            }
        }
        Ok(out)
    }

    fn number(&mut self) -> Result<Json, String> {
        let start = self.pos;
        if self.peek() == Some('-') {
            self.pos += 1;
        }
        while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
            self.pos += 1;
        }
        if matches!(self.peek(), Some('.' | 'e' | 'E')) {
            // 用例 schema 里没有小数：时间量一律走 {num, den} 有理数，帧率同理。
            // 出现小数说明有人想偷偷用浮点表达时间 —— 那是契约违规（ADR-0006），
            // 必须在这里就拦下来，而不是解析成一个近似值继续跑。
            return Err(format!(
                "第 {} 字符处出现小数/指数：用例禁止浮点（时间量一律 {{num,den}} 有理数，ADR-0006）",
                self.pos
            ));
        }
        let text: String = self
            .chars
            .get(start..self.pos)
            .unwrap_or(&[])
            .iter()
            .collect();
        text.parse::<i64>()
            .map(Json::Int)
            .map_err(|e| format!("整数 {text:?} 解析失败：{e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nested_objects_arrays_and_escapes() {
        let text = r#"{"a": [1, -2, true, null], "b": {"c": "x\"y\n"}, "d": ""}"#;
        let parsed = parse(text);
        assert!(parsed.is_ok(), "解析应成功：{parsed:?}");
        let some = parsed.unwrap_or(Json::Null);
        assert_eq!(
            some.get("a").and_then(Json::as_array).map(<[Json]>::len),
            Some(4)
        );
        assert_eq!(
            some.get("b")
                .and_then(|b| b.get("c"))
                .and_then(Json::as_str),
            Some("x\"y\n")
        );
        assert_eq!(some.get("d").and_then(Json::as_str), Some(""));
    }

    #[test]
    fn rejects_floats_because_time_must_be_rational() {
        let parsed = parse("{\"n\": 1.5}");
        assert!(parsed.is_err(), "小数必须被拒绝");
        let message = parsed.err().unwrap_or_default();
        assert!(message.contains("浮点"), "报错必须点名浮点纪律：{message}");
    }

    #[test]
    fn rejects_trailing_content_and_unclosed_strings() {
        assert!(parse("{} {}").is_err());
        assert!(parse("{\"a\": \"b").is_err());
        assert!(parse("[1, 2").is_err());
    }

    #[test]
    fn negative_numbers_are_parsed_but_not_silently_cast_to_u64() {
        let parsed = parse("-3").unwrap_or(Json::Null);
        assert_eq!(parsed.as_i64(), Some(-3));
        assert_eq!(
            parsed.as_u64(),
            None,
            "负数不得被当成 u64（否则会变成天文数字）"
        );
    }
}
