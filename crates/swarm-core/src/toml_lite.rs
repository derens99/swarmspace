//! Lightweight zero-dependency TOML reader and section-preserving serializer.
//!
//! Supports `[section]` and dotted `[cache.env]` tables, basic/literal strings,
//! integers, floats, booleans, string arrays, inline comments, and
//! section-preserving round-trip serialization.

/// One raw `key = value` entry from a TOML document, tagged with its table header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawEntry {
    pub table: String,
    pub key: String,
    pub value: String,
}

/// Net bracket depth of a TOML fragment, ignoring quoted text; also returns the
/// fragment with any trailing `#` comment removed.
pub fn scan_toml_line(line: &str) -> (i32, &str) {
    let mut depth = 0;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (i, c) in line.char_indices() {
        match (quote, c) {
            (Some('"'), '\\') if !escaped => escaped = true,
            (Some('"'), _) if escaped => escaped = false,
            (Some(q), _) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '[' | '{') => depth += 1,
            (None, ']' | '}') => depth -= 1,
            (None, '#') => return (depth, &line[..i]),
            _ => {}
        }
    }
    (depth, line)
}

/// Read a TOML document into its table headers (in order) and raw `key = value`
/// entries, handling multiline strings and multiline arrays/inline tables.
///
/// This reader is lenient: it serves manifests written for other tools
/// (`Cargo.toml`), so constructs it does not model (arrays of tables, dotted
/// keys) are read approximately or skipped. [`TomlDoc::parse`] is strict.
pub fn read_toml(content: &str) -> (Vec<String>, Vec<RawEntry>) {
    read_toml_checked(content, false).unwrap_or_default()
}

/// [`read_toml`]; when `strict`, anything this parser would mis-read is an
/// error naming the line instead of being silently dropped or reshaped.
fn read_toml_checked(content: &str, strict: bool) -> Result<(Vec<String>, Vec<RawEntry>), String> {
    let mut defined = std::collections::BTreeSet::new();
    let mut headers = std::collections::BTreeSet::new();
    let mut tables = Vec::new();
    let mut entries = Vec::new();
    let mut table = String::new();
    let mut lines = content.lines().enumerate();
    while let Some((index, raw)) = lines.next() {
        let number = index + 1;
        if strict && raw.contains(invalid_control) {
            return Err(format!("line {number}: invalid control character"));
        }
        let (_, line) = scan_toml_line(raw);
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            if strict && line.starts_with("[[") {
                return Err(format!(
                    "line {number}: arrays of tables (`{line}`) are not supported"
                ));
            }
            table = if strict {
                let mut parts = Vec::new();
                for part in split_top_level(&line[1..line.len() - 1], '.') {
                    let name = checked_key(part).map_err(|e| format!("line {number}: {e}"))?;
                    if name.is_empty()
                        || (name.contains('.')
                            && !matches!(
                                parts.first().map(String::as_str),
                                Some("pricing" | "sidecars")
                            ))
                    {
                        return Err(format!(
                            "line {number}: unsupported table component {part:?}"
                        ));
                    }
                    parts.push(name);
                }
                let name = parts.join(".");
                if !headers.insert(name.clone()) {
                    return Err(format!("line {number}: duplicate table [{name}]"));
                }
                name
            } else {
                parse_table_header(line)
            };
            tables.push(table.clone());
            continue;
        }
        let Some((key, first)) = split_key_value(line) else {
            if strict {
                return Err(format!(
                    "line {number}: expected `key = value` or `[table]`, found `{line}`"
                ));
            }
            continue;
        };
        let key = if strict {
            let key = key.trim();
            if key.is_empty() {
                return Err(format!("line {number}: missing key before `=`"));
            }
            if split_top_level(key, '.').len() > 1 {
                return Err(format!(
                    "line {number}: dotted keys (`{key}`) are not supported; \
                     use a `[table]` header instead"
                ));
            }
            let name = checked_key(key).map_err(|e| format!("line {number}: {e}"))?;
            if !defined.insert((table.clone(), name.clone())) {
                return Err(format!(
                    "line {number}: duplicate key {name:?} in [{table}]"
                ));
            }
            name
        } else {
            unquote_key(key)
        };
        let mut value = first.trim().to_owned();
        if let Some(delim) = ["\"\"\"", "'''"].iter().find(|d| value.starts_with(**d)) {
            if strict {
                // Start from the original line so hashes and trailing spaces in the body survive.
                let (_, rhs) = split_key_value(raw)
                    .ok_or_else(|| format!("line {number}: missing assignment"))?;
                let body = rhs
                    .trim_start()
                    .strip_prefix(*delim)
                    .ok_or_else(|| format!("line {number}: invalid multiline string"))?;
                value = read_multiline(body, delim, &mut lines)
                    .map_err(|e| format!("line {number}: {e}"))?;
            } else {
                while value.matches(*delim).count() < 2 {
                    let Some((_, next)) = lines.next() else { break };
                    value.push('\n');
                    value.push_str(next);
                }
            }
        } else {
            let mut depth = scan_toml_line(&value).0;
            while depth > 0 {
                let Some((_, next)) = lines.next() else { break };
                let (delta, code) = scan_toml_line(next);
                depth += delta;
                if strict && next.contains(invalid_control) {
                    return Err(format!("line {number}: invalid control character in array"));
                }
                value.push(if strict { '\n' } else { ' ' });
                value.push_str(code.trim());
            }
        }
        entries.push(RawEntry {
            table: table.clone(),
            key,
            value,
        });
    }
    // A scalar cannot also be an explicit or implicit parent table.
    // Dots in a quoted key are literal, so keep those out of path comparisons.
    for (parent, key) in defined {
        if key.contains('.') {
            continue;
        }
        let path = if parent.is_empty() {
            key
        } else {
            format!("{parent}.{key}")
        };
        let prefix = format!("{path}.");
        if headers.contains(&path)
            || headers
                .range(prefix.clone()..)
                .next()
                .is_some_and(|h| h.starts_with(&prefix))
        {
            return Err(format!("duplicate definition of {path:?} as key and table"));
        }
    }
    Ok((tables, entries))
}

fn invalid_control(ch: char) -> bool {
    ch == '\x7f' || (ch < ' ' && ch != '\t')
}

// Return a single quoted value for the ordinary value parser. Only an
// unescaped triple delimiter ends the body, even on the opening line.
fn read_multiline<'a>(
    mut line: &'a str,
    delim: &str,
    lines: &mut impl Iterator<Item = (usize, &'a str)>,
) -> Result<String, String> {
    let basic = delim == "\"\"\"";
    let mut body = String::new();
    loop {
        if line.contains(invalid_control) {
            return Err("invalid control in multiline string".into());
        }
        let mut escaped = false;
        for (i, ch) in line.char_indices() {
            if escaped {
                escaped = false;
                continue;
            }
            if basic && ch == '\\' {
                escaped = true;
                continue;
            }
            if let Some(tail) = line[i..].strip_prefix(delim) {
                let tail = tail.trim_start();
                if !tail.is_empty() && !tail.starts_with('#') {
                    return Err("trailing characters after multiline string".into());
                }
                body.push_str(&line[..i]);
                let text = body.strip_prefix('\n').unwrap_or(&body);
                return if basic {
                    unescape_basic_body(text).map(|v| format_basic_string(&v))
                } else {
                    Ok(format_basic_string(text))
                };
            }
        }
        body.push_str(line);
        body.push('\n');
        line = lines.next().ok_or("unterminated multiline string")?.1;
    }
}

fn checked_key(raw: &str) -> Result<String, String> {
    let key = raw.trim_matches([' ', '\t']);
    if is_bare_key(key) {
        return Ok(key.to_owned());
    }
    let (name, end) = if key.starts_with('"') {
        parse_basic_string(key, 0)?
    } else if key.starts_with('\'') {
        parse_literal_string(key, 0)?
    } else {
        return Err(format!("invalid key {key:?}"));
    };
    if end != key.len() {
        return Err(format!("invalid key {key:?}"));
    }
    Ok(name)
}

/// Extract quoted string literals from a raw TOML value fragment.
pub fn quoted_strings(value: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = value.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                if let Ok((s, next)) = parse_basic_string(value, i) {
                    out.push(s);
                    i = next;
                } else {
                    break;
                }
            }
            b'\'' => {
                if let Ok((s, next)) = parse_literal_string(value, i) {
                    out.push(s);
                    i = next;
                } else {
                    break;
                }
            }
            _ => i += 1,
        }
    }
    out
}

/// The string assigned to `field` inside an inline table such as `{ path = "x" }`.
pub fn inline_field(value: &str, field: &str) -> Option<String> {
    let inner = value.trim().trim_start_matches('{').trim_end_matches('}');
    split_top_level(inner, ',').into_iter().find_map(|part| {
        let (key, val) = split_key_value(part)?;
        (unquote_key(key) == field).then(|| quoted_strings(val).into_iter().next())?
    })
}

/// Typed TOML scalar or string array value.
#[derive(Clone, Debug, PartialEq)]
pub enum TomlVal {
    Str(String),
    Int(i64),
    Float(f64),
    Bool(bool),
    StrArray(Vec<String>),
}

impl TomlVal {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(n) => Some(*n),
            _ => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Int(n) if *n >= 0 => Some(*n as u64),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Float(f) => Some(*f),
            Self::Int(n) => Some(*n as f64),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_str_array(&self) -> Option<&[String]> {
        match self {
            Self::StrArray(items) => Some(items.as_slice()),
            _ => None,
        }
    }

    /// Format this value as valid TOML.
    pub fn to_toml_string(&self) -> String {
        match self {
            Self::Str(s) => format_basic_string(s),
            Self::Int(n) => n.to_string(),
            Self::Float(f) if f.is_nan() => "nan".into(),
            Self::Float(f) => {
                if f.is_finite() && f.fract() == 0.0 {
                    format!("{f:.1}")
                } else {
                    format!("{f}")
                }
            }
            Self::Bool(b) => b.to_string(),
            Self::StrArray(items) => {
                if items.is_empty() {
                    "[]".to_owned()
                } else {
                    let parts: Vec<String> = items.iter().map(|s| format_basic_string(s)).collect();
                    format!("[{}]", parts.join(", "))
                }
            }
        }
    }
}

/// One section (`""` for top-level keys, `"gate"`, `"cache.env"`, etc.) in a [`TomlDoc`].
#[derive(Clone, Debug, PartialEq)]
pub struct TomlSection {
    pub name: String,
    pub entries: Vec<(String, TomlVal)>,
}

/// Order-preserving, section-preserving TOML document.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TomlDoc {
    sections: Vec<TomlSection>,
}

impl TomlDoc {
    pub fn new() -> Self {
        Self::default()
    }

    /// Parse a TOML document into typed sections and values.
    pub fn parse(content: &str) -> Result<Self, String> {
        let mut doc = Self::new();
        let (tables, entries) = read_toml_checked(content, true)?;
        for table in tables {
            doc.ensure_section(&table);
        }
        for entry in entries {
            let val = parse_value(&entry.value).map_err(|e| {
                if entry.table.is_empty() {
                    format!("key '{}': {e}", entry.key)
                } else {
                    format!("[{}] key '{}': {e}", entry.table, entry.key)
                }
            })?;
            doc.set(entry.table, entry.key, val);
        }
        Ok(doc)
    }

    pub fn sections(&self) -> &[TomlSection] {
        &self.sections
    }

    pub fn table(&self, name: &str) -> Option<&[(String, TomlVal)]> {
        self.sections
            .iter()
            .find(|s| s.name == name)
            .map(|s| s.entries.as_slice())
    }

    pub fn get(&self, table: &str, key: &str) -> Option<&TomlVal> {
        self.sections
            .iter()
            .find(|s| s.name == table)?
            .entries
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }

    pub fn get_str(&self, table: &str, key: &str) -> Option<&str> {
        self.get(table, key).and_then(TomlVal::as_str)
    }

    pub fn get_i64(&self, table: &str, key: &str) -> Option<i64> {
        self.get(table, key).and_then(TomlVal::as_i64)
    }

    pub fn get_u64(&self, table: &str, key: &str) -> Option<u64> {
        self.get(table, key).and_then(TomlVal::as_u64)
    }

    pub fn get_f64(&self, table: &str, key: &str) -> Option<f64> {
        self.get(table, key).and_then(TomlVal::as_f64)
    }

    pub fn get_bool(&self, table: &str, key: &str) -> Option<bool> {
        self.get(table, key).and_then(TomlVal::as_bool)
    }

    pub fn get_str_array(&self, table: &str, key: &str) -> Option<&[String]> {
        self.get(table, key).and_then(TomlVal::as_str_array)
    }

    /// Insert or update `(table, key)`, preserving section order and key order.
    pub fn set(&mut self, table: impl Into<String>, key: impl Into<String>, value: TomlVal) {
        let table = table.into();
        let key = key.into();
        let idx = self.ensure_section(&table);
        let section = &mut self.sections[idx];
        if let Some((_, slot)) = section.entries.iter_mut().find(|(k, _)| *k == key) {
            *slot = value;
        } else {
            section.entries.push((key, value));
        }
    }

    /// Remove a key if present, preserving the section and remaining key order.
    pub fn remove(&mut self, table: &str, key: &str) {
        if let Some(section) = self.sections.iter_mut().find(|s| s.name == table) {
            section.entries.retain(|(k, _)| k != key);
        }
    }

    /// Merge all sections and keys from `overlay` into `self` (overlay wins).
    pub fn merge_from(&mut self, overlay: &TomlDoc) {
        for section in &overlay.sections {
            self.ensure_section(&section.name);
            for (k, v) in &section.entries {
                self.set(section.name.clone(), k.clone(), v.clone());
            }
        }
    }

    /// Serialize the document preserving section ordering and key ordering.
    pub fn to_toml_string(&self) -> String {
        let mut out = String::new();
        let mut wrote_any = false;

        // Emit top-level (unnamed) entries first if present.
        if let Some(root) = self.sections.iter().find(|s| s.name.is_empty()) {
            for (k, v) in &root.entries {
                out.push_str(&format!("{} = {}\n", format_key(k), v.to_toml_string()));
                wrote_any = true;
            }
        }

        for section in &self.sections {
            if section.name.is_empty() {
                continue;
            }
            if wrote_any {
                out.push('\n');
            }
            out.push_str(&format!("[{}]\n", format_table_name(&section.name)));
            for (k, v) in &section.entries {
                out.push_str(&format!("{} = {}\n", format_key(k), v.to_toml_string()));
            }
            wrote_any = true;
        }

        out
    }

    fn ensure_section(&mut self, name: &str) -> usize {
        if let Some(pos) = self.sections.iter().position(|s| s.name == name) {
            return pos;
        }
        if name.is_empty() {
            self.sections.insert(
                0,
                TomlSection {
                    name: String::new(),
                    entries: Vec::new(),
                },
            );
            return 0;
        }
        self.sections.push(TomlSection {
            name: name.to_owned(),
            entries: Vec::new(),
        });
        self.sections.len() - 1
    }
}

fn parse_table_header(line: &str) -> String {
    let inner = line.trim_matches(['[', ']']).trim();
    split_top_level(inner, '.')
        .into_iter()
        .map(unquote_key)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(".")
}

fn split_key_value(line: &str) -> Option<(&str, &str)> {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (i, c) in line.char_indices() {
        match (quote, c) {
            (Some('"'), '\\') if !escaped => escaped = true,
            (Some('"'), _) if escaped => escaped = false,
            (Some(q), _) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '=') => return Some((&line[..i], &line[i + 1..])),
            _ => {}
        }
    }
    None
}

fn split_top_level(input: &str, sep: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut depth = 0i32;
    let mut start = 0;
    for (i, c) in input.char_indices() {
        match (quote, c) {
            (Some('"'), '\\') if !escaped => escaped = true,
            (Some('"'), _) if escaped => escaped = false,
            (Some(q), _) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '[' | '{') => depth += 1,
            (None, ']' | '}') => depth -= 1,
            (None, ch) if ch == sep && depth == 0 => {
                parts.push(&input[start..i]);
                start = i + ch.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(&input[start..]);
    parts
}

fn unquote_key(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with('"') {
        if let Ok((s, end)) = parse_basic_string(trimmed, 0) {
            if trimmed[end..].trim().is_empty() {
                return s;
            }
        }
    } else if trimmed.starts_with('\'') {
        if let Ok((s, end)) = parse_literal_string(trimmed, 0) {
            if trimmed[end..].trim().is_empty() {
                return s;
            }
        }
    }
    trimmed.replace(['"', '\''], "")
}

/// Deepest array nesting `parse_value` descends into before giving up.
const MAX_TOML_DEPTH: usize = 32;

fn parse_value(raw: &str) -> Result<TomlVal, String> {
    parse_value_at(raw, 0)
}

fn parse_value_at(raw: &str, depth: usize) -> Result<TomlVal, String> {
    if depth > MAX_TOML_DEPTH {
        return Err(format!("value nested deeper than {MAX_TOML_DEPTH} levels"));
    }
    let s = raw.trim();
    if s.is_empty() {
        return Err("empty value".to_owned());
    }
    if s == "true" {
        return Ok(TomlVal::Bool(true));
    }
    if s == "false" {
        return Ok(TomlVal::Bool(false));
    }
    if s.starts_with('"') {
        let (val, end) = parse_basic_string(s, 0)?;
        if !s[end..].trim().is_empty() {
            return Err(format!("trailing characters after string: {s}"));
        }
        return Ok(TomlVal::Str(val));
    }
    if s.starts_with('\'') {
        let (val, end) = parse_literal_string(s, 0)?;
        if !s[end..].trim().is_empty() {
            return Err(format!("trailing characters after string: {s}"));
        }
        return Ok(TomlVal::Str(val));
    }
    if s.starts_with('[') {
        if !s.ends_with(']') {
            return Err("unterminated array".to_owned());
        }
        let inner = s[1..s.len() - 1].trim();
        if inner.is_empty() {
            return Ok(TomlVal::StrArray(Vec::new()));
        }
        let mut items = Vec::new();
        let mut elems = split_top_level(inner, ',').into_iter().peekable();
        while let Some(elem) = elems.next() {
            let elem = elem.trim();
            if elem.is_empty() {
                if elems.peek().is_some() {
                    return Err("missing array element".into());
                }
                break;
            }
            match parse_value_at(elem, depth + 1)? {
                TomlVal::Str(item) => items.push(item),
                other => {
                    return Err(format!(
                        "expected string array element, got {}",
                        other.to_toml_string()
                    ))
                }
            }
        }
        return Ok(TomlVal::StrArray(items));
    }

    let bytes = s.as_bytes();
    for (i, b) in bytes.iter().enumerate() {
        if matches!(*b, b'_' | b'.')
            && (i == 0
                || !bytes[i - 1].is_ascii_digit()
                || !bytes.get(i + 1).is_some_and(u8::is_ascii_digit))
        {
            return Err(format!("invalid TOML number: {s}"));
        }
    }
    let cleaned = s.replace('_', "");
    let unsigned = cleaned.strip_prefix(['+', '-']).unwrap_or(&cleaned);
    if unsigned.starts_with('0') && unsigned.as_bytes().get(1).is_some_and(u8::is_ascii_digit) {
        return Err(format!("leading zero in TOML number: {s}"));
    }
    if let Ok(n) = cleaned.parse::<i64>() {
        return Ok(TomlVal::Int(n));
    }
    if (cleaned.contains('.') || cleaned.contains('e') || cleaned.contains('E'))
        && !cleaned.contains(char::is_whitespace)
    {
        if let Ok(f) = cleaned.parse::<f64>() {
            if f.is_finite() {
                return Ok(TomlVal::Float(f));
            }
        }
    }
    Err(format!("unsupported TOML value: {s}"))
}

fn parse_basic_string(input: &str, start: usize) -> Result<(String, usize), String> {
    let bytes = input.as_bytes();
    if bytes.get(start) != Some(&b'"') {
        return Err("expected '\"'".to_owned());
    }
    let mut i = start + 1;
    let mut raw = String::new();
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' {
            if i + 1 >= bytes.len() {
                return Err("unterminated escape".to_owned());
            }
            raw.push('\\');
            let ch = input[i + 1..].chars().next().ok_or("unterminated escape")?;
            raw.push(ch);
            i += 1 + ch.len_utf8();
        } else if b == b'"' {
            if raw.contains(invalid_control) {
                return Err("invalid control in string".into());
            }
            let decoded = unescape_basic_body(&raw)?;
            return Ok((decoded, i + 1));
        } else {
            let ch = input[i..].chars().next().ok_or("unterminated string")?;
            raw.push(ch);
            i += ch.len_utf8();
        }
    }
    Err("unterminated string".to_owned())
}

fn unescape_basic_body(raw: &str) -> Result<String, String> {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        let Some(esc) = chars.next() else {
            return Err("unterminated escape".to_owned());
        };
        match esc {
            '"' => out.push('"'),
            '\\' => out.push('\\'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'b' => out.push('\u{0008}'),
            'f' => out.push('\u{000C}'),
            'u' | 'U' => {
                let width = if esc == 'u' { 4 } else { 8 };
                let hex: String = chars.by_ref().take(width).collect();
                if hex.len() != width || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err("short \\u escape".to_owned());
                }
                let cp = u32::from_str_radix(&hex, 16)
                    .map_err(|_| format!("invalid hex escape \\u{hex}"))?;
                let c =
                    char::from_u32(cp).ok_or_else(|| format!("invalid unicode scalar \\u{hex}"))?;
                out.push(c);
            }
            other => return Err(format!("unknown escape \\{other}")),
        }
    }
    Ok(out)
}

fn parse_literal_string(input: &str, start: usize) -> Result<(String, usize), String> {
    if input.as_bytes().get(start) != Some(&b'\'') {
        return Err("expected '\''".to_owned());
    }
    let tail = &input[start + 1..];
    let end = tail
        .find('\'')
        .ok_or_else(|| "unterminated literal string".to_owned())?;
    if tail[..end].contains(invalid_control) {
        return Err("invalid control in literal string".into());
    }
    Ok((tail[..end].to_owned(), start + 1 + end + 1))
}

fn is_bare_key(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn format_key(key: &str) -> String {
    if is_bare_key(key) {
        key.to_owned()
    } else {
        format_basic_string(key)
    }
}

fn format_table_name(name: &str) -> String {
    if let Some((prefix, suffix)) = name.split_once('.') {
        if matches!(prefix, "pricing" | "sidecars") {
            return format!("{prefix}.{}", format_key(suffix));
        }
    }
    name.split('.')
        .map(format_key)
        .collect::<Vec<_>>()
        .join(".")
}

fn format_basic_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 || c == '\x7f' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn p2_parsers_toml_rejects_ambiguous_or_truncated_input() {
        for bad in [
            "a=1\n\"\\u0061\"=2",
            "[x]\na=1\n['x']",
            "[a..b]",
            "[a]]",
            "[a] [b]",
            "bad key=1",
            "x=1\n[x.y]",
            "[x.y]\n[x]\ny=2",
            "x=[,'a']",
            "x=['a',,]",
            "x=['a'",
            "x=['a\nb']",
            "x=01",
            "x=1__2",
            "x=.1",
            "x=1.",
            "x=1e9999",
            "x=1_",
            "x=\"\\u+123\"",
            "x=\"\\U00110000\"",
            "x='a\x7f'",
            "x=\"\"\"abc",
            "x=\"\"\"abc\"\"\" garbage",
            "x=\"\"\"abc\\\"\"\"",
        ] {
            assert!(TomlDoc::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn p2_parsers_toml_roundtrip() {
        let mut doc=TomlDoc::parse("a = \"\"\"#first  \nnext # x\"\"\" # comment\nb = [\"\\U0001F600\", 'a,#]',]\nc = -1_000.5e+1").unwrap();
        assert_eq!(doc.get_str("", "a"), Some("#first  \nnext # x"));
        assert_eq!(doc.get_str_array("", "b").unwrap(), ["😀", "a,#]"]);
        assert_eq!(doc.get_f64("", "c"), Some(-10005.0));
        let controls: String = (0u8..=127).map(char::from).collect();
        doc.set(
            "a strange section",
            &controls,
            TomlVal::Str(controls.clone()),
        );
        let rendered = doc.to_toml_string();
        assert!(!rendered.contains('\x7f'));
        assert_eq!(TomlDoc::parse(&rendered).unwrap(), doc);
    }

    #[test]
    fn parses_tables_dotted_tables_types_comments_and_round_trips() {
        let src = r#"
# Top-level comment
schema_version = 1

[gate]
full_cmd = "scripts/verify full" # full gate
fast_cmd = 'scripts/verify fast'
timeout_s = 600
disk_floor_gb = 8.5
exclusive = true
always_full = [
  "Package.swift", # swift manifest
  "*.xcodeproj/project.pbxproj",
]

[cache.env]
SWIFT_DETERMINISTIC_HASHING = "1"
CUSTOM_QUOTED = "a\"b\\c\nd"
"#;

        let doc = TomlDoc::parse(src).unwrap();
        assert_eq!(doc.get_i64("", "schema_version"), Some(1));
        assert_eq!(doc.get_str("gate", "full_cmd"), Some("scripts/verify full"));
        assert_eq!(doc.get_str("gate", "fast_cmd"), Some("scripts/verify fast"));
        assert_eq!(doc.get_u64("gate", "timeout_s"), Some(600));
        assert_eq!(doc.get_f64("gate", "disk_floor_gb"), Some(8.5));
        assert_eq!(doc.get_bool("gate", "exclusive"), Some(true));
        assert_eq!(
            doc.get_str_array("gate", "always_full"),
            Some(
                &[
                    "Package.swift".to_owned(),
                    "*.xcodeproj/project.pbxproj".to_owned(),
                ][..]
            )
        );
        assert_eq!(
            doc.get_str("cache.env", "SWIFT_DETERMINISTIC_HASHING"),
            Some("1")
        );
        assert_eq!(
            doc.get_str("cache.env", "CUSTOM_QUOTED"),
            Some("a\"b\\c\nd")
        );

        let serialized = doc.to_toml_string();
        let reparsed = TomlDoc::parse(&serialized).unwrap();
        assert_eq!(reparsed, doc);

        // Verify section ordering is preserved.
        let names: Vec<&str> = reparsed
            .sections()
            .iter()
            .map(|s| s.name.as_str())
            .collect();
        assert_eq!(names, vec!["", "gate", "cache.env"]);
    }

    #[test]
    fn unsupported_constructs_fail_loudly_with_the_line() {
        let err =
            TomlDoc::parse("[repo]\nid = \"x\"\n\n[[tasks.item]]\nname = \"a\"\n").unwrap_err();
        assert!(
            err.contains("line 4") && err.contains("arrays of tables"),
            "{err}"
        );
        let err = TomlDoc::parse("[repo]\nslots.worker = 3\n").unwrap_err();
        assert!(
            err.contains("line 2") && err.contains("dotted keys"),
            "{err}"
        );
        let err = TomlDoc::parse("[repo]\nid = \"x\"\njust some words\n").unwrap_err();
        assert!(
            err.contains("line 3") && err.contains("key = value"),
            "{err}"
        );
        let err = TomlDoc::parse(" = 3\n").unwrap_err();
        assert!(err.contains("line 1"), "{err}");
        // Quoted keys may contain dots, and dotted table headers still work.
        let doc = TomlDoc::parse("[cache.env]\n\"a.b\" = \"c\"\n").unwrap();
        assert_eq!(doc.get_str("cache.env", "a.b"), Some("c"));
        // The lenient reader used for other tools' manifests is unchanged.
        let (tables, entries) = read_toml("[[bin]]\nname = \"x\"\nserde.workspace = true\nnoise\n");
        assert_eq!(tables, vec!["bin".to_owned()]);
        assert_eq!(entries.len(), 2);
    }

    #[test]
    fn deeply_nested_values_are_errors_not_stack_overflows() {
        let deep = format!("k = {}{}\n", "[".repeat(100_000), "]".repeat(100_000));
        let err = TomlDoc::parse(&deep).unwrap_err();
        assert!(err.contains("nested deeper"), "{err}");
        for bad in ["k = [", "k = \"abc", "k = [\"a\", 3]", "k = 1.2.3", "k = "] {
            assert!(TomlDoc::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn preserves_section_order_on_update_and_merge() {
        let mut base =
            TomlDoc::parse("[gate]\nfull_cmd = \"a\"\n[slots]\nbuild_slots = 1\n").unwrap();
        let overlay = TomlDoc::parse(
            "[slots]\nbuild_slots = 2\nworker_slots = 4\n[broker]\nself_check = \"shed\"\n",
        )
        .unwrap();
        base.merge_from(&overlay);

        let names: Vec<&str> = base.sections().iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["gate", "slots", "broker"]);
        assert_eq!(base.get_u64("slots", "build_slots"), Some(2));
        assert_eq!(base.get_u64("slots", "worker_slots"), Some(4));
        assert_eq!(base.get_str("broker", "self_check"), Some("shed"));
    }

    #[test]
    fn float_whole_number_round_trips_as_float() {
        let mut doc = TomlDoc::new();
        doc.set("profile", "disk_floor_gb", TomlVal::Float(8.0));
        let rendered = doc.to_toml_string();
        assert!(rendered.contains("disk_floor_gb = 8.0"), "{rendered}");
        let parsed = TomlDoc::parse(&rendered).unwrap();
        assert_eq!(
            parsed.get("profile", "disk_floor_gb"),
            Some(&TomlVal::Float(8.0))
        );
    }
}
