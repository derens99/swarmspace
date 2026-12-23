//! Lexical helpers for source scanners. Offsets are UTF-8 byte offsets.
//! Interpolated strings are opaque. This is not a parser: regex literals,
//! JSX text and language-specific grammar inside substitutions aren't parsed.

use std::ops::Range;

/// Whether a byte can start an ASCII identifier in the symbol scanners.
pub fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

/// Whether a byte can continue an ASCII identifier in the symbol scanners.
pub fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Take the leading ASCII identifier characters, allowing a leading digit.
pub fn take_ident(s: &str) -> &str {
    let end = s
        .bytes()
        .position(|b| !is_ident_continue(b))
        .unwrap_or(s.len());
    &s[..end]
}

/// Words ignored by the gate dependency scanner across supported languages.
pub fn is_common_keyword(ident: &str) -> bool {
    matches!(
        ident,
        "fn" | "pub"
            | "let"
            | "mut"
            | "if"
            | "else"
            | "for"
            | "while"
            | "loop"
            | "match"
            | "return"
            | "use"
            | "mod"
            | "struct"
            | "enum"
            | "trait"
            | "impl"
            | "type"
            | "const"
            | "static"
            | "async"
            | "await"
            | "where"
            | "self"
            | "Self"
            | "super"
            | "crate"
            | "true"
            | "false"
            | "ref"
            | "move"
            | "as"
            | "in"
            | "break"
            | "continue"
            | "def"
            | "class"
            | "import"
            | "from"
            | "not"
            | "and"
            | "or"
            | "None"
            | "True"
            | "False"
            | "pass"
            | "with"
            | "try"
            | "except"
            | "finally"
            | "raise"
            | "yield"
            | "lambda"
            | "function"
            | "var"
            | "export"
            | "default"
            | "new"
            | "this"
            | "null"
            | "undefined"
            | "void"
            | "typeof"
            | "instanceof"
            | "std"
            | "core"
            | "alloc"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "u128"
            | "usize"
            | "i8"
            | "i16"
            | "i32"
            | "i64"
            | "i128"
            | "isize"
            | "f32"
            | "f64"
            | "bool"
            | "char"
            | "str"
            | "String"
            | "Vec"
            | "Option"
            | "Result"
            | "Ok"
            | "Err"
            | "Some"
            | "Box"
            | "Arc"
            | "Path"
            | "PathBuf"
    )
}

/// The semantic scanner additionally ignores language words, types and common operations.
pub fn is_keyword_or_std_type(ident: &str) -> bool {
    is_common_keyword(ident)
        || matches!(
            ident,
            "is" | "func"
                | "val"
                | "nil"
                | "Void"
                | "guard"
                | "throws"
                | "rethrows"
                | "catch"
                | "switch"
                | "case"
                | "protocol"
                | "extension"
                | "actor"
                | "public"
                | "private"
                | "internal"
                | "fileprivate"
                | "open"
                | "final"
                | "override"
                | "interface"
                | "implements"
                | "extends"
                | "package"
                | "Int"
                | "UInt"
                | "Double"
                | "Float"
                | "Bool"
                | "Any"
                | "AnyObject"
                | "Optional"
                | "Error"
                | "Rc"
                | "Cell"
                | "RefCell"
                | "Mutex"
                | "RwLock"
                | "HashMap"
                | "HashSet"
                | "BTreeMap"
                | "BTreeSet"
                | "Array"
                | "Dictionary"
                | "Set"
                | "Map"
                | "List"
                | "Dict"
                | "Tuple"
                | "Object"
                | "Promise"
                | "Number"
                | "Boolean"
                | "Date"
                | "Duration"
                | "Instant"
                | "assert"
                | "assert_eq"
                | "assert_ne"
                | "format"
                | "println"
                | "eprintln"
                | "vec"
                | "todo"
                | "unimplemented"
                | "panic"
                | "print"
                | "len"
                | "range"
                | "Default"
                | "Clone"
                | "Copy"
                | "Debug"
                | "Display"
                | "PartialEq"
                | "Eq"
                | "Hash"
                | "Ord"
                | "PartialOrd"
                | "Send"
                | "Sync"
                | "From"
                | "Into"
                | "TryFrom"
                | "TryInto"
                | "AsRef"
                | "AsMut"
                | "Deref"
                | "Iterator"
                | "Serialize"
                | "Deserialize"
                | "Codable"
                | "Equatable"
                | "Hashable"
                | "Identifiable"
                | "clone"
                | "into"
                | "as_str"
                | "to_string"
                | "to_owned"
                | "unwrap"
                | "expect"
                | "map"
                | "and_then"
                | "or_else"
                | "ok_or"
                | "is_empty"
                | "iter"
                | "into_iter"
                | "collect"
                | "push"
                | "insert"
                | "get"
                | "contains"
                | "filter"
                | "join"
                | "split"
                | "trim"
                | "to_lowercase"
                | "to_ascii_lowercase"
                | "int"
                | "dict"
                | "list"
                | "set"
                | "tuple"
                | "isinstance"
                | "getattr"
                | "hasattr"
                | "enumerate"
                | "append"
                | "extend"
                | "keys"
                | "values"
                | "items"
                | "console"
                | "stringify"
                | "parse"
                | "Math"
                | "JSON"
        )
}

#[derive(Clone, Copy, PartialEq)]
enum Lang {
    Rust,
    Python,
    Js,
    Go,
    Swift,
    Unknown,
}

fn language(path: &str) -> Lang {
    match path.rsplit('.').next().unwrap_or("") {
        "rs" => Lang::Rust,
        "py" | "pyi" | "pyw" => Lang::Python,
        "js" | "jsx" | "ts" | "tsx" | "cjs" | "mjs" | "cts" | "mts" => Lang::Js,
        "go" => Lang::Go,
        "swift" => Lang::Swift,
        _ => Lang::Unknown,
    }
}

fn block_end(b: &[u8], nested: bool) -> usize {
    let mut depth = 1;
    let mut i = 2;
    while i + 1 < b.len() {
        if b[i..].starts_with(b"*/") {
            depth -= 1;
            i += 2;
            if depth == 0 {
                return i;
            }
        } else if nested && b[i..].starts_with(b"/*") {
            depth += 1;
            i += 2;
        } else {
            i += 1;
        }
    }
    b.len()
}

// A Rust apostrophe before an identifier may start a lifetime or loop label.
// Only consume a single scalar or escape followed by a closing apostrophe.
fn rust_char(b: &[u8]) -> Option<usize> {
    let end = match *b.get(1)? {
        b'\\' => match *b.get(2)? {
            b'x' => 5,
            b'u' => b.get(3..)?.iter().take(10).position(|&c| c == b'}')? + 4,
            _ => 3,
        },
        b'\n' | b'\r' | b'\'' => return None,
        c => 1 + (c.leading_ones() as usize).max(1),
    };
    (b.get(end) == Some(&b'\'')).then_some(end + 1)
}

fn quoted(b: &[u8], quote: usize, hashes: usize, lang: Lang, raw: bool) -> usize {
    let mark = b[quote];
    let triple = (lang == Lang::Python || (lang == Lang::Swift && mark == b'"'))
        && b[quote..].starts_with(&[mark; 3]);
    let width = if triple { 3 } else { 1 };
    let mut i = quote + width;
    let suffix = &b[quote - hashes..quote];
    while i < b.len() {
        if b[i..].starts_with(&b[quote..quote + width]) && b[i + width..].starts_with(suffix) {
            return i + width + hashes;
        }
        if !raw && b[i] == b'\\' && b[i + 1..].starts_with(suffix) {
            i += 1 + hashes;
            if b[i..].starts_with(b"\r\n") {
                i += 2;
                continue;
            }
        } else if b[i] == b'\n' && !triple && lang != Lang::Rust && mark != b'`' {
            return i;
        }
        i += 1;
    }
    b.len()
}

// Track nested templates iteratively. Each substitution saves the enclosing
// brace depth. A backtick in an expression starts another template.
fn template_end(b: &[u8]) -> usize {
    let mut suspended = Vec::new();
    let mut depth = 0usize;
    let mut i = 1;
    while i < b.len() {
        match (depth, b[i]) {
            (0, b'\\') => i += 1,
            (0, b'`') => match suspended.pop() {
                Some(outer) => depth = outer,
                None => return i + 1,
            },
            (0, b'$') if b.get(i + 1) == Some(&b'{') => {
                depth = 1;
                i += 1;
            }
            (0, _) => {}
            (_, b'`') => {
                suspended.push(depth);
                depth = 0;
            }
            (_, b'{') => depth += 1,
            (_, b'}') => depth -= 1,
            _ => i += token(&b[i..], Lang::Js, false).unwrap_or(1) - 1,
        }
        i += 1;
    }
    b.len()
}

// Length of a comment or literal starting here. Prefixes belong to the token.
fn token(b: &[u8], lang: Lang, boundary: bool) -> Option<usize> {
    use Lang::*;
    if (lang == Python && b[0] == b'#') || (lang != Python && b.starts_with(b"//")) {
        return Some(b.iter().position(|&c| c == b'\n').unwrap_or(b.len()));
    }
    if lang != Python && b.starts_with(b"/*") {
        return Some(block_end(b, matches!(lang, Rust | Swift)));
    }
    let mut q = 0;
    let mut hashes = 0;
    let mut raw = false;
    match lang {
        Rust if boundary => {
            q = usize::from(matches!(b[0], b'b' | b'c'));
            if b.get(q) == Some(&b'r') {
                raw = true;
                q += 1;
                hashes = b[q..].iter().take_while(|&&c| c == b'#').count();
                q += hashes;
            }
        }
        Swift if b[0] == b'#' && boundary => {
            hashes = b.iter().take_while(|&&c| c == b'#').count();
            q = hashes;
        }
        Python if boundary => {
            // Even raw Python strings escape their quote delimiter.
            q = b
                .iter()
                .take(2)
                .take_while(|c| b"rRbBuUfFtT".contains(c))
                .count();
        }
        _ => {}
    }
    match *b.get(q)? {
        b'\'' if lang == Rust && !raw => return rust_char(&b[q..]).map(|n| q + n),
        b'\'' if matches!(lang, Python | Js | Go) => {}
        b'`' if lang == Js => return Some(template_end(b)),
        b'`' if lang == Go => raw = true,
        b'"' => {}
        _ => return None,
    }
    Some(quoted(b, q, hashes, lang, raw))
}

/// Non-overlapping ranges of comments and literals, including delimiters.
/// Unknown extensions leave the source untouched.
pub fn non_code_spans<'a>(source: &'a str, path: &str) -> impl Iterator<Item = Range<usize>> + 'a {
    let lang = language(path);
    let b = source.as_bytes();
    let mut i = 0;
    std::iter::from_fn(move || {
        while lang != Lang::Unknown && i < b.len() {
            let boundary = i == 0
                || !(b[i - 1].is_ascii_alphanumeric()
                    || b[i - 1] == b'_'
                    || b[i - 1] >= 128
                    || (lang == Lang::Swift && b[i - 1] == b'#'));
            let start = i;
            if let Some(len) = token(&b[i..], lang, boundary) {
                i += len;
                return Some(start..i);
            }
            i += 1;
        }
        None
    })
}

/// Replace each non-code byte with an ASCII space, preserving CR and LF.
pub fn mask_non_code(source: &str, path: &str) -> String {
    let mut out = source.as_bytes().to_vec();
    for span in non_code_spans(source, path) {
        for c in &mut out[span] {
            if !matches!(*c, b'\r' | b'\n') {
                *c = b' ';
            }
        }
    }
    String::from_utf8(out).expect("tokens end on UTF-8 boundaries")
}

fn update(stack: &mut Vec<u8>, c: u8) -> bool {
    match c {
        b'(' => stack.push(b')'),
        b'[' => stack.push(b']'),
        b'{' => stack.push(b'}'),
        b')' | b']' | b'}' => return stack.pop() == Some(c),
        _ => {}
    }
    true
}

/// Check all three delimiter pairs in already masked code, including nesting order.
pub fn balanced(masked: &str) -> bool {
    let mut stack = Vec::new();
    masked.bytes().all(|c| update(&mut stack, c)) && stack.is_empty()
}

/// Find the closing byte for an opening delimiter in already masked code.
/// Returns None for a non-opener, mismatched nesting or an incomplete group.
pub fn matching_delimiter(masked: &str, open: usize) -> Option<usize> {
    let bytes = masked.as_bytes().get(open..)?;
    if !matches!(bytes.first()?, b'(' | b'[' | b'{') {
        return None;
    }
    let mut stack = Vec::new();
    for (i, &c) in bytes.iter().enumerate() {
        if !update(&mut stack, c) {
            return None;
        }
        if stack.is_empty() {
            return Some(open + i);
        }
    }
    None
}

/// Partition the original source at LF (included), joining lines inside
/// literals, block comments, delimiter groups and Python backslash continuations.
/// Braced bodies count as one group. An unfinished group extends to EOF.
pub fn logical_spans(source: &str, path: &str) -> Vec<Range<usize>> {
    let mut spans = Vec::new();
    let mut stack = Vec::new();
    let mut tokens = non_code_spans(source, path).peekable();
    let python = language(path) == Lang::Python;
    let mut continued = false;
    let mut start = 0;
    let mut i = 0;
    while i < source.len() {
        if let Some(span) = tokens.next_if(|s| s.start == i) {
            continued = false;
            i = span.end;
            continue;
        }
        let c = source.as_bytes()[i];
        if !update(&mut stack, c) {
            stack.clear();
        }
        if c == b'\n' && stack.is_empty() && !continued {
            spans.push(start..i + 1);
            start = i + 1;
        }
        if c != b'\r' {
            continued = python && c == b'\\';
        }
        i += 1;
    }
    if start < source.len() {
        spans.push(start..source.len());
    }
    spans
}

/// Classify one source statement by its leading keywords. Includes Rust
/// module declarations and JS re-exports. This does not validate syntax or
/// establish that a statement is safe to reorder.
pub fn is_import(source: &str, path: &str) -> bool {
    let code = mask_non_code(source, path);
    let s = code.trim();
    let mut words = s.split_whitespace();
    match language(path) {
        Lang::Rust => {
            let mut rest = s;
            if let Some(vis) = s.strip_prefix("pub") {
                if vis.trim_start().starts_with('(') {
                    rest = vis
                        .split_once(')')
                        .map_or("", |(_, tail)| tail.trim_start());
                } else if vis.starts_with(char::is_whitespace) {
                    rest = vis.trim_start();
                }
            }
            let mut parts = rest.split_whitespace();
            match parts.next() {
                Some("use") => true,
                Some("extern") => parts.next() == Some("crate"),
                Some("mod") => rest.ends_with(';') && !rest.contains('{'),
                _ => false,
            }
        }
        Lang::Python => match words.next() {
            Some("import") => true,
            Some("from") => words.any(|w| w == "import" || w.starts_with("import(")),
            _ => false,
        },
        Lang::Js => {
            if let Some(tail) = s.strip_prefix("import") {
                return (tail.is_empty()
                    || tail.starts_with(['{', '*'])
                    || tail.starts_with(char::is_whitespace))
                    && !tail.trim_start().starts_with(['(', '.']);
            }
            s.strip_prefix("export").is_some_and(|tail| {
                let tail = tail.trim_start();
                let tail = tail.strip_prefix("type").unwrap_or(tail).trim_start();
                tail.starts_with(['{', '*'])
                    && tail.split(['}', ' ', '\t', '\n', ';']).any(|w| w == "from")
            })
        }
        Lang::Go => words.next() == Some("import") || s.starts_with("import("),
        Lang::Swift => {
            words.find(|w| {
                !w.starts_with('@')
                    && !matches!(
                        *w,
                        "public" | "internal" | "private" | "package" | "fileprivate"
                    )
            }) == Some("import")
        }
        Lang::Unknown => false,
    }
}

/// Common test directories and filenames. Benchmarks and docs are separate
/// policy decisions for callers.
pub fn is_test_path(path: &str) -> bool {
    let mut parts = path.rsplit(['/', '\\']);
    let file = parts.next().unwrap_or("");
    if parts.any(|p| {
        matches!(p, "tests" | "test" | "__tests__" | "spec" | "specs")
            || p.ends_with("Tests")
            || p.ends_with("Test")
    }) {
        return true;
    }
    file.rsplit_once('.').is_some_and(|(stem, _)| {
        matches!(stem, "test" | "tests")
            || stem.starts_with("test_")
            || ["_test", "_tests", ".test", ".spec", "Test", "Tests", "Spec"]
                .iter()
                .any(|suffix| stem.ends_with(suffix))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifier_rules_are_ascii_and_prefix_can_start_with_digit() {
        for b in u8::MIN..=u8::MAX {
            assert_eq!(is_ident_start(b), b.is_ascii_alphabetic() || b == b'_');
            assert_eq!(is_ident_continue(b), b.is_ascii_alphanumeric() || b == b'_');
        }
        for (input, prefix) in [
            ("abc_123::rest", "abc_123"),
            ("42name.end", "42name"),
            ("nameé", "name"),
            ("éname", ""),
            ("", ""),
        ] {
            assert_eq!(take_ident(input), prefix);
        }
    }

    #[test]
    fn keyword_filters_keep_scanner_specific_language_and_type_rules() {
        for word in ["fn", "def", "function", "String", "Vec", "PathBuf"] {
            assert!(is_common_keyword(word), "{word}");
            assert!(is_keyword_or_std_type(word), "{word}");
        }
        for word in [
            "is",
            "func",
            "val",
            "nil",
            "guard",
            "protocol",
            "Void",
            "Int",
            "Optional",
            "Rc",
            "HashMap",
            "Promise",
            "assert_eq",
            "clone",
            "append",
            "JSON",
        ] {
            assert!(!is_common_keyword(word), "{word}");
            assert!(is_keyword_or_std_type(word), "{word}");
        }
        for word in ["my_function", "CustomType", "string", "FN", ""] {
            assert!(!is_common_keyword(word), "{word}");
            assert!(!is_keyword_or_std_type(word), "{word}");
        }
    }

    #[test]
    fn p2_syntax_rust_offsets_lifetimes_and_raw() {
        let s = "fn é<'a>(x: &'a str) { 'outer: loop { let c = '🦀';\r\nlet b = b'\\''; let r = br##\"x\"# /*}\n\"##; break 'outer; } }";
        let m = mask_non_code(s, "a.rs");
        assert_eq!(m.len(), s.len());
        assert!(m.starts_with("fn é<'a>(x: &'a str) { 'outer:"));
        assert_eq!(m.find("break"), s.find("break"));
        assert!(m.contains("\r\n"));
        assert!(balanced(&m));
        let tokens: Vec<_> = non_code_spans(s, "a.rs").map(|r| &s[r]).collect();
        assert_eq!(tokens, ["'🦀'", "b'\\''", "br##\"x\"# /*}\n\"##"]);
    }

    #[test]
    fn p2_syntax_comment_nesting_depends_on_language() {
        let s = "/* a /* b */ c */ d // e";
        for path in ["a.rs", "a.swift"] {
            assert_eq!(mask_non_code(s, path).trim(), "d");
        }
        for path in ["a.ts", "a.js", "a.go"] {
            assert_eq!(mask_non_code(s, path).trim(), "c */ d");
        }
        assert_eq!(mask_non_code("x // 2 # y", "a.py").trim(), "x // 2");
    }

    #[test]
    fn p2_syntax_multiline_literals_and_escapes() {
        for (path, literal) in [
            ("a.swift", "##\"\"\"one \"\"\"#\ntwo\"\"\"##"),
            ("a.go", "`one\\\n// two\\`"),
            ("a.tsx", "`one\\`\n${two}`"),
            ("a.ts", "`a ${call(`b ${'}'}`)} c`"),
            ("a.js", "'it\\'s'"),
            ("a.py", "rf'''one\n# two'''"),
            ("a.rs", "c\"x\\\"}\""),
        ] {
            let s = format!("{literal} + next");
            assert_eq!(mask_non_code(&s, path).trim(), "+ next", "{path}");
            let spans = logical_spans(&s, path);
            assert_eq!(spans.len(), 1);
            assert_eq!(spans[0], 0..s.len());
        }
    }

    #[test]
    fn p2_syntax_groups_and_continuations() {
        assert_eq!(logical_spans("# \\\nnext", "a.py").len(), 2);
        let s = "f(\n [')'], # }\n x)\ny = 1 + \\\r\n 2\nz";
        let spans: Vec<_> = logical_spans(s, "a.py")
            .into_iter()
            .map(|r| &s[r])
            .collect();
        assert_eq!(spans, ["f(\n [')'], # }\n x)\n", "y = 1 + \\\r\n 2\n", "z"]);
        let m = mask_non_code(s, "a.py");
        assert_eq!(matching_delimiter(&m, 1), s.rfind(')'));
        assert_eq!(matching_delimiter(&m, 0), None);
        for bad in ["([)]", "}", "{("] {
            assert!(!balanced(bad));
            assert_eq!(matching_delimiter(bad, 0), None);
        }
    }

    #[test]
    fn p2_syntax_classification() {
        for (path, stmt) in [
            ("x.rs", "pub(in crate::m) use a::{b, c};"),
            ("x.py", "from .x import (\n y,\n)"),
            ("x.ts", "export type {X} from './x';"),
            ("x.js", "import 'x';"),
            ("x.go", "import (\n\"fmt\"\n)"),
            ("x.swift", "@testable import App"),
        ] {
            assert!(is_import(stmt, path), "{stmt}");
        }
        assert!(!is_import("import ('x')", "x.ts"));
        assert!(!is_import("// use a;", "x.rs"));
        assert!(!is_import("mod m {}", "x.rs"));
        for path in [
            "tests/a.rs",
            "test_a.py",
            "x\\__tests__\\a.js",
            "x.spec.ts",
            "a_test.go",
            "AppTests.swift",
        ] {
            assert!(is_test_path(path), "{path}");
        }
        assert!(!is_test_path("src/contest/latest.ts"));
    }
}

mod rust_tests;
pub use rust_tests::rust_test_line_set;
