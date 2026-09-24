//! 极简 JSON 读写（**协议边界的适配器**）。
//!
//! # 为什么这一层必须存在（而且自己写）
//!
//! 落盘与传输路径上最怕的三件事是：
//!
//! 1. **静默的错数据** —— 写出去的 JSON 读回来不是同一份东西；
//! 2. **一个字段的缺失导致整份工程打不开**；
//! 3. **同一份数据在两边被解析成不同的东西** —— 客户端写的服务端读不出。
//!
//! 因此这里的原则是：**自己写、只支持需要的子集、遇到不认识的东西一律显式报错**。
//! 不用第三方 JSON 库的理由见 `Cargo.toml` 的注释（依赖树越短越可复现）；
//! 但更重要的是：**边界格式的解析器必须是"小而可测"的**，因为它是数据安全的最后一道门。
//!
//! 它是**协议层**的实现，因此住在 `draftlink-sync` 而不是某个上层：
//! `apps/desktop`（工程文件、恢复日志）与 `crates/server`（审计流）都要用它，
//! 而它们之间不能互相依赖 —— 共同的东西只能落在两者共同的下游。
//!
//! # 支持的子集（刻意有限）
//!
//! | 支持 | 不支持（显式报错） |
//! |---|---|
//! | `null` / `true` / `false` | 浮点数（时间量一律 `{num,den}` 有理数，ADR-0006） |
//! | 64 位整数 | 科学计数法 |
//! | 字符串（含 `\"` `\\` `\/` `\b` `\f` `\n` `\r` `\t` `\uXXXX`） | 代理对之外的码点组合（够用即可，超范围显式报错） |
//! | 数组、对象（**保序**） | 尾随逗号、注释 |
//!
//! # 纪律
//!
//! - 写：**字段顺序固定**（结构体字段序），因此同一份状态写两次是**逐字节相同**的
//!   —— "这份文件和上次那份一样吗"变成可机械判定的事；
//! - 读：解析失败返回 `Err(JsonError)` 并带上**字符位置**，不含糊、不猜。

use std::collections::BTreeMap;
use std::fmt::Write as _;

/// JSON 值。
#[derive(Clone, Debug, PartialEq)]
pub enum Json {
    /// `null`
    Null,
    /// 布尔。
    Bool(bool),
    /// 64 位有符号整数。
    Int(i64),
    /// 字符串。
    Str(String),
    /// 数组。
    Array(Vec<Json>),
    /// 对象（**保序**：写入顺序即序列化顺序，让"逐字节可复现"成立）。
    Object(Vec<(String, Json)>),
}

impl Json {
    /// 构造对象。
    #[must_use]
    pub fn object(fields: Vec<(&str, Json)>) -> Self {
        Self::Object(
            fields
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect(),
        )
    }

    /// 构造字符串。
    #[must_use]
    pub fn str(value: impl Into<String>) -> Self {
        Self::Str(value.into())
    }

    /// 取对象字段。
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

    /// 对象字段（保序迭代）。
    #[must_use]
    pub fn as_object(&self) -> Option<&[(String, Json)]> {
        match self {
            Self::Object(fields) => Some(fields),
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

    /// 非负整数（负数显式拒绝，不取绝对值 —— 那会把错误值变成合法值）。
    #[must_use]
    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Int(v) if *v >= 0 => u64::try_from(*v).ok(),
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

/// 解析错误（带字符位置，便于定位）。
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("JSON 解析失败（第 {pos} 字符）：{message}")]
pub struct JsonError {
    /// 出错位置（字符下标，从 0 起）。
    pub pos: usize,
    /// 说明。
    pub message: String,
}

impl JsonError {
    fn new(pos: usize, message: impl Into<String>) -> Self {
        Self {
            pos,
            message: message.into(),
        }
    }
}

/// 解析 JSON。
pub fn parse(input: &str) -> Result<Json, JsonError> {
    let mut parser = Parser {
        chars: input.chars().collect(),
        pos: 0,
    };
    parser.skip_ws();
    let value = parser.value()?;
    parser.skip_ws();
    if parser.pos != parser.chars.len() {
        return Err(JsonError::new(parser.pos, "文件末尾有多余内容"));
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

    fn expect(&mut self, expected: char) -> Result<(), JsonError> {
        match self.bump() {
            Some(c) if c == expected => Ok(()),
            Some(c) => Err(JsonError::new(
                self.pos,
                format!("期望 {expected:?}，实际 {c:?}"),
            )),
            None => Err(JsonError::new(self.pos, "内容意外结束")),
        }
    }

    fn literal(&mut self, word: &str) -> Result<(), JsonError> {
        for expected in word.chars() {
            self.expect(expected)?;
        }
        Ok(())
    }

    fn value(&mut self) -> Result<Json, JsonError> {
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
            Some(c) => Err(JsonError::new(
                self.pos,
                format!("非法的起始字符 {c:?}（不支持注释与尾随逗号）"),
            )),
            None => Err(JsonError::new(self.pos, "内容意外结束")),
        }
    }

    fn object(&mut self) -> Result<Json, JsonError> {
        self.expect('{')?;
        let mut fields: Vec<(String, Json)> = Vec::new();
        self.skip_ws();
        if self.peek() == Some('}') {
            self.pos += 1;
            return Ok(Json::Object(fields));
        }
        loop {
            self.skip_ws();
            let key = self.string()?;
            if fields.iter().any(|(k, _)| k == &key) {
                // 重复键会让"读到的值"取决于解析器实现细节 —— 对落盘格式来说不可接受。
                return Err(JsonError::new(
                    self.pos,
                    format!("对象里出现重复键 {key:?}"),
                ));
            }
            self.skip_ws();
            self.expect(':')?;
            let value = self.value()?;
            fields.push((key, value));
            self.skip_ws();
            match self.bump() {
                Some(',') => {}
                Some('}') => break,
                Some(c) => {
                    return Err(JsonError::new(
                        self.pos,
                        format!("期望 ',' 或 '}}'，实际 {c:?}"),
                    ))
                }
                None => return Err(JsonError::new(self.pos, "对象未闭合")),
            }
        }
        Ok(Json::Object(fields))
    }

    fn array(&mut self) -> Result<Json, JsonError> {
        self.expect('[')?;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(']') {
            self.pos += 1;
            return Ok(Json::Array(items));
        }
        loop {
            items.push(self.value()?);
            self.skip_ws();
            match self.bump() {
                Some(',') => {}
                Some(']') => break,
                Some(c) => {
                    return Err(JsonError::new(
                        self.pos,
                        format!("期望 ',' 或 ']'，实际 {c:?}"),
                    ))
                }
                None => return Err(JsonError::new(self.pos, "数组未闭合")),
            }
        }
        Ok(Json::Array(items))
    }

    fn string(&mut self) -> Result<String, JsonError> {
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
                    Some('u') => out.push(self.unicode_escape()?),
                    Some(other) => {
                        return Err(JsonError::new(self.pos, format!("未知转义 \\{other:?}")))
                    }
                    None => return Err(JsonError::new(self.pos, "转义不完整")),
                },
                Some(c) => out.push(c),
                None => return Err(JsonError::new(self.pos, "字符串未闭合")),
            }
        }
        Ok(out)
    }

    fn unicode_escape(&mut self) -> Result<char, JsonError> {
        let mut code = 0u32;
        for _ in 0..4 {
            let c = self
                .bump()
                .ok_or_else(|| JsonError::new(self.pos, "\\u 转义不完整"))?;
            let digit = c.to_digit(16).ok_or_else(|| {
                JsonError::new(self.pos, format!("\\u 里出现非十六进制字符 {c:?}"))
            })?;
            code = code * 16 + digit;
        }
        char::from_u32(code)
            .ok_or_else(|| JsonError::new(self.pos, format!("\\u{code:04X} 不是合法码点")))
    }

    fn number(&mut self) -> Result<Json, JsonError> {
        let start = self.pos;
        if self.peek() == Some('-') {
            self.pos += 1;
        }
        while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
            self.pos += 1;
        }
        if matches!(self.peek(), Some('.' | 'e' | 'E')) {
            // 落盘格式里**禁止浮点**：时间量一律 `{num,den}`（ADR-0006）。
            // 出现小数说明有人想用浮点表达时间 —— 必须在读的时候拦下，
            // 而不是解析成近似值继续跑（那会让时间码悄悄漂移）。
            return Err(JsonError::new(
                self.pos,
                "出现小数/指数：工程文件禁止浮点（时间量一律 {num,den} 有理数，ADR-0006）",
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
            .map_err(|e| JsonError::new(start, format!("整数 {text:?} 解析失败：{e}")))
    }
}

/// 序列化 JSON（**单行紧凑**，无末尾换行）。
///
/// # 为什么必须有"紧凑"这一档（而不是复用 pretty）
///
/// 取证包的事件日志是 **NDJSON**：一行一条 op（`docs/process/evidence-pack.md` §4）。
/// 若用 [`to_string_pretty`] 写，每条 op 会摊成几十行 —— 那产出的**不是 NDJSON**，
/// 而是"看起来像 NDJSON 的一堆 JSON"，任何按行读取的回放工具都会立刻错位。
///
/// 更危险的是：这种错误在**人眼查看时看不出来**（文件确实包含所有数据），
/// 只在回放时炸。因此这里把它做成一个**类型级可区分**的操作：
/// 想要一行就是 `to_string_compact`，想要给人看就是 `to_string_pretty`，没有中间态。
///
/// 无末尾换行是刻意的：NDJSON 的调用方负责补 `\n`，
/// 这样"漏了换行"和"多了一个空行"都由调用方一处负责，不在这里隐身。
#[must_use]
pub fn to_string_compact(value: &Json) -> String {
    let mut out = String::new();
    write_compact(&mut out, value);
    out
}

fn write_compact(out: &mut String, value: &Json) {
    match value {
        Json::Null => out.push_str("null"),
        Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Json::Int(v) => {
            let _ = write!(out, "{v}");
        }
        // 转义与 pretty 共用 `write_string`：**两条通路必须逐字节一致**，
        // 否则"同一份 op 在取证包里和在工程文件里长得不一样"就会成立。
        Json::Str(s) => write_string(out, s),
        Json::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_compact(out, item);
            }
            out.push(']');
        }
        Json::Object(fields) => {
            out.push('{');
            for (index, (key, item)) in fields.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_string(out, key);
                out.push(':');
                write_compact(out, item);
            }
            out.push('}');
        }
    }
}

/// 序列化 JSON（**字段顺序固定**，缩进 2 空格，末尾一个换行）。
///
/// 缩进是刻意的：工程文件与取证包都会被人打开看（现场排查、代码评审），
/// 一行到底的 JSON 让"哪里不对"变成需要工具才能回答的问题。
#[must_use]
pub fn to_string_pretty(value: &Json) -> String {
    let mut out = String::new();
    write_value(&mut out, value, 0);
    out.push('\n');
    out
}

fn write_value(out: &mut String, value: &Json, depth: usize) {
    let pad = "  ".repeat(depth);
    let inner_pad = "  ".repeat(depth + 1);
    match value {
        Json::Null => out.push_str("null"),
        Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Json::Int(v) => {
            let _ = write!(out, "{v}");
        }
        Json::Str(s) => write_string(out, s),
        Json::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push_str("[\n");
            for (index, item) in items.iter().enumerate() {
                out.push_str(&inner_pad);
                write_value(out, item, depth + 1);
                if index + 1 < items.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            out.push_str(&pad);
            out.push(']');
        }
        Json::Object(fields) => {
            if fields.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push_str("{\n");
            for (index, (key, item)) in fields.iter().enumerate() {
                out.push_str(&inner_pad);
                write_string(out, key);
                out.push_str(": ");
                write_value(out, item, depth + 1);
                if index + 1 < fields.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            out.push_str(&pad);
            out.push('}');
        }
    }
}

fn write_string(out: &mut String, value: &str) {
    out.push('"');
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            // 控制字符必须转义，否则产出的不是合法 JSON。
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04X}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// 从浮点数的**禁止**这件事反推：本模块不提供任何 `f64` 通路。
///
/// 这个空类型存在只是为了让"我们不处理浮点"成为一个可被引用的类型级事实。
#[derive(Clone, Copy, Debug)]
pub enum NoFloats {}

/// 便捷读取：从对象里取一个字符串字段，缺失时报错（而不是给默认值）。
pub fn require_str(value: &Json, key: &str, ctx: &str) -> Result<String, JsonError> {
    value
        .get(key)
        .and_then(Json::as_str)
        .map(str::to_string)
        .ok_or_else(|| JsonError::new(0, format!("{ctx} 缺少字符串字段 `{key}`")))
}

/// 便捷读取：从对象里取一个非负整数字段，缺失时报错。
pub fn require_u64(value: &Json, key: &str, ctx: &str) -> Result<u64, JsonError> {
    value
        .get(key)
        .and_then(Json::as_u64)
        .ok_or_else(|| JsonError::new(0, format!("{ctx} 缺少非负整数字段 `{key}`")))
}

/// 便捷读取：把对象字段转成 `BTreeMap`（用于"顺序无关"的查表场景）。
#[must_use]
pub fn as_map(value: &Json) -> Option<BTreeMap<String, Json>> {
    value
        .as_object()
        .map(|fields| fields.iter().cloned().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_nested_structures_byte_for_byte() {
        let value = Json::object(vec![
            ("schema", Json::Int(1)),
            ("name", Json::str("工程 \"x\"\n第二行")),
            (
                "items",
                Json::Array(vec![
                    Json::Bool(true),
                    Json::Null,
                    Json::object(vec![("n", Json::Int(-3))]),
                ]),
            ),
            ("empty_array", Json::Array(Vec::new())),
            ("empty_object", Json::object(Vec::new())),
        ]);
        let text = to_string_pretty(&value);
        let parsed = parse(&text);
        assert!(parsed.is_ok(), "自己写的东西必须能自己读回来：{parsed:?}");
        assert_eq!(parsed.unwrap_or(Json::Null), value);
        // 再序列化一次必须逐字节相同（"这份文件和上次那份一样吗"要可机械判定）。
        assert_eq!(to_string_pretty(&value), text);
    }

    /// 紧凑序列化：**必须是一行**，且与 pretty 是同一份数据。
    ///
    /// 这条测试守的是 NDJSON 的命门：事件日志按行读取，
    /// 一行里出现 `\n` 就会让"第 3 条 op"变成"第 3 行的半条 op"。
    #[test]
    fn compact_serialization_is_single_line_and_lossless() {
        let value = Json::object(vec![
            ("schema", Json::Int(1)),
            ("name", Json::str("工程 \"x\"\n第二行\t制表")),
            (
                "items",
                Json::Array(vec![
                    Json::Bool(true),
                    Json::Null,
                    Json::object(vec![("n", Json::Int(-3))]),
                ]),
            ),
            ("empty_array", Json::Array(Vec::new())),
            ("empty_object", Json::object(Vec::new())),
        ]);

        let compact = to_string_compact(&value);

        // 1) 字面量换行**一个都不许有**（`\n` 转义序列不算：它是两个字符 `\` `n`）。
        assert!(
            !compact.contains('\n'),
            "紧凑输出里出现了真实换行，NDJSON 会错位：{compact}"
        );
        assert!(
            !compact.contains('\r'),
            "紧凑输出里出现了回车，NDJSON 会错位：{compact}"
        );

        // 2) 无末尾换行（调用方负责补 `\n`）。
        assert!(!compact.ends_with('\n'));

        // 3) 必须能读回来，且与原文相等 —— 紧凑与 pretty 是同一份数据。
        let parsed = parse(&compact);
        assert!(parsed.is_ok(), "紧凑输出必须能读回：{parsed:?}");
        assert_eq!(parsed.unwrap_or(Json::Null), value);

        // 4) 两条通路的信息量必须一致：把紧凑输出重新 pretty 一遍，
        //    必须逐字节等于直接 pretty —— 否则"同一份 op 在取证包里和
        //    在工程文件里长得不一样"就会成立。
        assert_eq!(
            to_string_pretty(&parse(&compact).unwrap_or(Json::Null)),
            to_string_pretty(&value)
        );
    }

    /// 转义实现**只有一份**（`write_string`），两条序列化通路共用它。
    ///
    /// 这条测试不比对两条输出（那太脆），而是直接钉住 `write_string` 对
    /// 每个必须转义的字符的**具体产物** —— 这就是共用契约本身。
    /// 谁要是为了"紧凑"另写一份转义，就必然先违反这里钉住的产物。
    #[test]
    fn string_escaping_contract() {
        // (输入, 紧凑序列化的期望产物)
        let cases: [(&str, &str); 9] = [
            ("plain", "\"plain\""),
            ("say \"hi\"", "\"say \\\"hi\\\"\""),
            ("back\\slash", "\"back\\\\slash\""),
            ("tab\there", "\"tab\\there\""),
            ("lf\ncr\r", "\"lf\\ncr\\r\""),
            ("bs\u{0008}ff\u{000C}", "\"bs\\bff\\f\""),
            // 其余控制字符走 `\uXXXX` 大写十六进制。
            ("nul\u{0000}us\u{001F}", "\"nul\\u0000us\\u001F\""),
            // 非 ASCII **不转义**（保持可读，也让 diff 有意义）。
            ("中文 ✓", "\"中文 ✓\""),
            // 正斜杠不转义（JSON 允许，且转义它会让路径变难读）。
            ("a/b", "\"a/b\""),
        ];

        for (input, expected) in cases {
            assert_eq!(
                to_string_compact(&Json::str(input)),
                expected,
                "转义产物不符：输入 {input:?}"
            );
            // 转义必须是可逆的 —— 否则"写出去的读不回来"。
            assert_eq!(
                parse(expected).unwrap_or(Json::Null),
                Json::str(input),
                "转义产物读不回原值：输入 {input:?}"
            );
        }
    }

    /// 控制字符（`< 0x20`）**一个都不能裸写** —— 那会让产出不是合法 JSON。
    #[test]
    fn no_raw_control_characters_in_output() {
        let all_controls: String = (0u32..0x20).filter_map(char::from_u32).collect();
        let text = to_string_compact(&Json::str(all_controls));
        assert!(
            text.chars().all(|c| c >= '\u{20}'),
            "输出里出现裸控制字符：{text:?}"
        );
        assert!(
            !text.contains('\n') && !text.contains('\r'),
            "NDJSON 会错位"
        );
    }

    #[test]
    fn rejects_floats_because_time_must_stay_rational() {
        let err = parse("{\"t\": 1.5}");
        assert!(err.is_err(), "小数必须被拒绝");
        let message = err.err().map(|e| e.message).unwrap_or_default();
        assert!(
            message.contains("浮点"),
            "报错要点名浮点纪律，实际：{message}"
        );
    }

    #[test]
    fn rejects_duplicate_keys_because_they_make_reads_implementation_defined() {
        let err = parse("{\"a\": 1, \"a\": 2}");
        assert!(err.is_err(), "重复键必须被拒绝");
    }

    #[test]
    fn rejects_trailing_content_and_unterminated_structures() {
        assert!(parse("{} {}").is_err());
        assert!(parse("{\"a\": \"b").is_err());
        assert!(parse("[1, 2").is_err());
        assert!(parse("[1, 2,]").is_err(), "尾随逗号必须被拒绝");
    }

    #[test]
    fn negative_numbers_are_parsed_but_never_silently_cast_to_u64() {
        let value = parse("-3").unwrap_or(Json::Null);
        assert_eq!(value.as_i64(), Some(-3));
        assert_eq!(
            value.as_u64(),
            None,
            "负数不得被当成 u64（否则会变成天文数字）"
        );
    }

    #[test]
    fn escapes_are_written_and_read_back_identically() {
        let tricky = "引号\" 反斜杠\\ 换行\n 制表\t 控制\u{0001}";
        let text = to_string_pretty(&Json::str(tricky));
        assert_eq!(
            parse(&text)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string)),
            Some(tricky.to_string())
        );
        // 控制字符必须以 \u 形式出现（否则产出的不是合法 JSON）。
        assert!(text.contains("\\u0001"), "控制字符必须转义，实际：{text}");
    }

    #[test]
    fn unicode_escapes_round_trip() {
        let text = "{\"s\": \"\\u4e2d\\u6587\"}";
        assert_eq!(
            parse(text)
                .ok()
                .and_then(|v| v.get("s").and_then(Json::as_str).map(str::to_string)),
            Some("中文".to_string())
        );
    }

    #[test]
    fn require_helpers_report_missing_fields_instead_of_defaulting() {
        let value = parse("{\"a\": \"x\"}").unwrap_or(Json::Null);
        assert_eq!(require_str(&value, "a", "t"), Ok("x".to_string()));
        assert!(
            require_str(&value, "missing", "t").is_err(),
            "缺字段必须报错，绝不回落默认值"
        );
        assert!(require_u64(&value, "a", "t").is_err(), "类型不符也必须报错");
    }
}
