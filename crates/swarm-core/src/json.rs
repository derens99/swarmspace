//! Zero-dependency pure-`std` JSON value representation and recursive-descent parser.

use std::collections::BTreeMap;

/// Escape a string for safe inclusion inside a JSON string literal.
pub fn json_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 8);
    for ch in raw.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(&mut out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

/// Minimal pure-`std` JSON value.
#[derive(Clone, Debug, PartialEq)]
pub enum JsonVal {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<JsonVal>),
    Obj(BTreeMap<String, JsonVal>),
}

impl JsonVal {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Num(n) if *n >= 0.0 && *n < u64::MAX as f64 && n.fract() == 0.0 => {
                Some(*n as u64)
            }
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Num(n) if *n >= i64::MIN as f64 && *n < i64::MAX as f64 && n.fract() == 0.0 => {
                Some(*n as i64)
            }
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Num(n) if n.is_finite() => Some(*n),
            _ => None,
        }
    }

    pub fn as_arr(&self) -> Option<&[JsonVal]> {
        match self {
            Self::Arr(a) => Some(a.as_slice()),
            _ => None,
        }
    }

    pub fn as_obj(&self) -> Option<&BTreeMap<String, JsonVal>> {
        match self {
            Self::Obj(m) => Some(m),
            _ => None,
        }
    }

    pub fn get(&self, key: &str) -> Option<&JsonVal> {
        self.as_obj()?.get(key)
    }

    pub fn to_json_string(&self) -> String {
        match self {
            Self::Null => "null".to_owned(),
            Self::Bool(b) => b.to_string(),
            Self::Num(n) if !n.is_finite() => "null".to_owned(),
            Self::Num(n) => {
                if n.fract() == 0.0 && n.abs() < (i64::MAX as f64) {
                    format!("{}", *n as i64)
                } else {
                    format!("{n}")
                }
            }
            Self::Str(s) => format!("\"{}\"", json_escape(s)),
            Self::Arr(items) => {
                let parts: Vec<String> = items.iter().map(Self::to_json_string).collect();
                format!("[{}]", parts.join(","))
            }
            Self::Obj(map) => {
                let parts: Vec<String> = map
                    .iter()
                    .map(|(k, v)| format!("\"{}\":{}", json_escape(k), v.to_json_string()))
                    .collect();
                format!("{{{}}}", parts.join(","))
            }
        }
    }
}

/// Deepest nesting of arrays and objects [`parse_json`] accepts. The parser
/// recurses once per level, and its input is often written by a worker.
pub const MAX_JSON_DEPTH: usize = 128;

/// Parse a JSON document into [`JsonVal`].
///
/// Never panics and never recurses deeper than [`MAX_JSON_DEPTH`]; runs in
/// time linear in the input.
pub fn parse_json(input: &str) -> Result<JsonVal, String> {
    let mut p = JsonParser {
        src: input,
        bytes: input.as_bytes(),
        pos: 0,
        depth: 0,
    };
    let val = p.parse_value()?;
    p.skip_ws();
    if p.pos != p.bytes.len() {
        return Err(format!("trailing bytes at offset {}", p.pos));
    }
    Ok(val)
}

struct JsonParser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    depth: usize,
}

impl<'a> JsonParser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\n' | b'\r')
        {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self) -> Result<JsonVal, String> {
        self.skip_ws();
        let Some(b) = self.peek() else {
            return Err("unexpected EOF".to_owned());
        };
        match b {
            b'"' => self.parse_string().map(JsonVal::Str),
            b'{' | b'[' => {
                if self.depth >= MAX_JSON_DEPTH {
                    return Err(format!(
                        "nesting deeper than {MAX_JSON_DEPTH} levels at {}",
                        self.pos
                    ));
                }
                self.depth += 1;
                let value = if b == b'{' {
                    self.parse_object()
                } else {
                    self.parse_array()
                };
                self.depth -= 1;
                value
            }
            b't' => self.expect_lit(b"true", JsonVal::Bool(true)),
            b'f' => self.expect_lit(b"false", JsonVal::Bool(false)),
            b'n' => self.expect_lit(b"null", JsonVal::Null),
            b'-' | b'0'..=b'9' => self.parse_number(),
            _ => Err(format!("unexpected byte '{}' at {}", b as char, self.pos)),
        }
    }

    fn expect_lit(&mut self, lit: &[u8], val: JsonVal) -> Result<JsonVal, String> {
        if self
            .bytes
            .get(self.pos..)
            .unwrap_or_default()
            .starts_with(lit)
        {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err(format!("invalid literal at {}", self.pos))
        }
    }

    fn parse_string(&mut self) -> Result<String, String> {
        if self.peek() != Some(b'"') {
            return Err("expected '\"'".to_owned());
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            match b {
                b'"' => return Ok(out),
                b'\\' => {
                    if self.pos >= self.bytes.len() {
                        return Err("unterminated escape".to_owned());
                    }
                    let esc = self.bytes[self.pos];
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000C}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let code = self.parse_hex4()?;
                            if (0xD800..=0xDBFF).contains(&code)
                                && self
                                    .bytes
                                    .get(self.pos..)
                                    .unwrap_or_default()
                                    .starts_with(b"\\u")
                            {
                                self.pos += 2;
                                let low = self.parse_hex4()?;
                                if (0xDC00..=0xDFFF).contains(&low) {
                                    let cp = 0x10000
                                        + (((code as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                                    if let Some(ch) = char::from_u32(cp) {
                                        out.push(ch);
                                    }
                                } else {
                                    return Err(format!(
                                        "invalid low surrogate at {}",
                                        self.pos - 4
                                    ));
                                }
                            } else {
                                out.push(char::from_u32(code as u32).ok_or_else(|| {
                                    format!("unpaired surrogate at {}", self.pos - 4)
                                })?);
                            }
                        }
                        _ => return Err(format!("unknown escape \\{}", esc as char)),
                    }
                }
                _ => {
                    // Copy the whole run up to the next quote or backslash at
                    // once. Both are ASCII, so the run ends on a character
                    // boundary of the (already valid UTF-8) input.
                    let start = self.pos - 1;
                    while self.pos < self.bytes.len()
                        && !matches!(self.bytes[self.pos], b'"' | b'\\')
                    {
                        self.pos += 1;
                    }
                    let run = self
                        .src
                        .get(start..self.pos)
                        .ok_or("invalid utf-8 in string")?;
                    if run.bytes().any(|b| b < 0x20) {
                        return Err(format!("unescaped control character in string at {start}"));
                    }
                    out.push_str(run);
                }
            }
        }
        Err("unterminated string".to_owned())
    }

    fn parse_hex4(&mut self) -> Result<u16, String> {
        if self.pos + 4 > self.bytes.len() {
            return Err("short \\u escape".to_owned());
        }
        let hex = &self.bytes[self.pos..self.pos + 4];
        if !hex.iter().all(u8::is_ascii_hexdigit) {
            return Err(format!("invalid \\u escape at {}", self.pos));
        }
        self.pos += 4;
        // Four ASCII hex digits always fit in a `u16`.
        Ok(hex.iter().fold(0u16, |acc, b| {
            (acc << 4) | (*b as char).to_digit(16).unwrap_or(0) as u16
        }))
    }

    fn digits(&mut self) -> Result<(), String> {
        let start = self.pos;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        if self.pos == start {
            return Err(format!("expected digit at {start}"));
        }
        Ok(())
    }

    fn parse_number(&mut self) -> Result<JsonVal, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        if self.peek() == Some(b'0') {
            self.pos += 1;
        } else {
            self.digits()?;
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            self.digits()?;
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            self.digits()?;
        }
        self.src[start..self.pos]
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite())
            .map(JsonVal::Num)
            .ok_or_else(|| format!("invalid or overflowing number at {start}"))
    }

    fn parse_array(&mut self) -> Result<JsonVal, String> {
        self.pos += 1; // '['
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonVal::Arr(items));
        }
        loop {
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonVal::Arr(items));
                }
                _ => return Err(format!("expected ',' or ']' at {}", self.pos)),
            }
        }
    }

    fn parse_object(&mut self) -> Result<JsonVal, String> {
        self.pos += 1; // '{'
        let mut map = BTreeMap::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonVal::Obj(map));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(format!("expected ':' at {}", self.pos));
            }
            self.pos += 1;
            match map.entry(key) {
                std::collections::btree_map::Entry::Occupied(entry) => {
                    return Err(format!("duplicate JSON key {:?}", entry.key()));
                }
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(self.parse_value()?);
                }
            }
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonVal::Obj(map));
                }
                _ => return Err(format!("expected ',' or '}}' at {}", self.pos)),
            }
        }
    }
}

pub fn obj<const N: usize>(items: [(&str, JsonVal); N]) -> JsonVal {
    JsonVal::Obj(items.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

pub fn string(s: impl ToString) -> JsonVal {
    JsonVal::Str(s.to_string())
}
pub fn strings(values: &[String]) -> JsonVal {
    JsonVal::Arr(values.iter().map(string).collect())
}
pub fn field<'a>(v: &'a JsonVal, key: &str) -> &'a str {
    v.get(key).and_then(JsonVal::as_str).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_nested_json_values() {
        let raw = r#"{"ok":true,"count":42,"ratio":1.5,"empty":null,"items":["a\nb","\"q\""]}"#;
        let parsed = parse_json(raw).unwrap();
        assert_eq!(parsed.get("ok").and_then(JsonVal::as_bool), Some(true));
        assert_eq!(parsed.get("count").and_then(JsonVal::as_u64), Some(42));
        assert_eq!(parsed.get("count").and_then(JsonVal::as_i64), Some(42));
        assert_eq!(parsed.get("ratio").and_then(JsonVal::as_f64), Some(1.5));
        assert_eq!(parsed.get("empty"), Some(&JsonVal::Null));
        let re = parse_json(&parsed.to_json_string()).unwrap();
        assert_eq!(re, parsed);
    }

    #[test]
    fn p2_parsers_deep_nesting_is_an_error_not_a_stack_overflow() {
        for open in ["[", "{\"a\":"] {
            let deep = open.repeat(200_000);
            let err = parse_json(&deep).unwrap_err();
            assert!(err.contains("nesting deeper"), "{err}");
        }
        // The limit itself is accepted, one more level is not.
        let ok = format!(
            "{}{}",
            "[".repeat(MAX_JSON_DEPTH),
            "]".repeat(MAX_JSON_DEPTH)
        );
        assert!(parse_json(&ok).is_ok());
        let over = format!(
            "{}{}",
            "[".repeat(MAX_JSON_DEPTH + 1),
            "]".repeat(MAX_JSON_DEPTH + 1)
        );
        assert!(parse_json(&over).is_err());
        // Depth is released on the way out: siblings do not accumulate.
        let wide = format!("[{}[]]", "[[]],".repeat(10_000));
        assert!(parse_json(&wide).is_ok());
    }

    #[test]
    fn long_strings_parse_in_linear_time() {
        // Quadratic scanning of 4 MiB would take minutes, not milliseconds.
        let body = "aé\\n".repeat(1 << 20);
        let doc = format!("\"{body}\"");
        let started = std::time::Instant::now();
        let parsed = parse_json(&doc).unwrap();
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(parsed.as_str().map(str::len), Some((1 << 20) * 4));
    }

    #[test]
    fn p2_parsers_escapes_and_surrogate_pairs_round_trip() {
        let raw = r#""q\" b\\ s\/ \b\f\n\r\t \u00e9 \u20ac \ud83d\ude00 é€😀""#;
        let parsed = parse_json(raw).unwrap();
        let text = parsed.as_str().unwrap();
        assert_eq!(
            text,
            "q\" b\\ s/ \u{8}\u{c}\n\r\t \u{e9} \u{20ac} \u{1f600} é€😀"
        );
        assert_eq!(parse_json(&parsed.to_json_string()).unwrap(), parsed);
        // Unpaired surrogates never panic.
        for lone in [
            r#""\ud83d""#,
            r#""\ude00""#,
            r#""\ud83d\u0041""#,
            r#""\ud83d\u""#,
        ] {
            assert!(parse_json(lone).is_err());
        }
    }

    #[test]
    fn p2_parsers_json_grammar() {
        for bad in [
            r#"{"a":0,"\u0061":1}"#,
            "01",
            "-01",
            "-.5",
            "0.",
            "1.e2",
            "1e+",
            "1e9999",
        ] {
            assert!(parse_json(bad).is_err(), "{bad}");
        }
        for byte in 0u8..32 {
            let body = format!("é{}z", char::from(byte));
            assert!(parse_json(&format!("\"{body}\"")).is_err());
            assert_eq!(
                parse_json(&format!("\"{}\"", crate::json::json_escape(&body))).unwrap(),
                JsonVal::Str(body)
            );
        }
        assert_eq!(parse_json("-0.25E+2").unwrap().as_i64(), Some(-25));
        assert_eq!(parse_json("0.5").unwrap().as_u64(), None);
        assert_eq!(parse_json("1e99").unwrap().as_i64(), None);
    }

    #[test]
    fn malformed_documents_are_errors_and_never_panic() {
        for bad in [
            "",
            " ",
            "{",
            "}",
            "[",
            "]",
            "[1,",
            "[1,]",
            "[1 2]",
            "{\"a\"}",
            "{\"a\":}",
            "{\"a\":1,}",
            "{a:1}",
            "{\"a\":1 \"b\":2}",
            "\"",
            "\"abc",
            "\"\\",
            "\"\\x\"",
            "\"\\u12\"",
            "\"\\u12g4\"",
            "\"\\u+123\"",
            "t",
            "tru",
            "nul",
            "fals",
            "truex",
            "-",
            "1e",
            "--1",
            "1.2.3",
            "+1",
            "1 2",
            "null null",
            "\u{0}",
            "@",
        ] {
            assert!(parse_json(bad).is_err(), "{bad:?}");
        }
    }
}
