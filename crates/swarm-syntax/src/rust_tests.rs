use super::mask_non_code;
use std::collections::BTreeSet;

// Match `test` as a complete, top-level argument of `all`.
// A nested any(unix, test), for example, can also match production builds.
fn all_has_test_predicate(args: &str) -> bool {
    let mut depth = 0;
    let mut start = 0;
    for (i, byte) in args.bytes().enumerate() {
        match byte {
            b'(' => depth += 1,
            b',' | b')' if depth == 0 => {
                if &args[start..i] == "test" {
                    return true;
                }
                if byte == b')' {
                    break;
                }
                start = i + 1;
            }
            b')' => depth -= 1,
            _ => {}
        }
    }
    false
}

fn is_rust_test_attr_line(trimmed: &str) -> bool {
    let compact: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    compact.starts_with("#[cfg(test)]")
        || compact.contains("cfg(test)")
        || compact.contains("#[test]")
        || compact.split("#[").skip(1).any(|rest| {
            let attr = rest.split_once(']').map_or(rest, |(attr, _)| attr);
            attr.ends_with("::test")
                || attr.contains("::test(")
                || attr
                    .strip_prefix("cfg(all(")
                    .is_some_and(all_has_test_predicate)
        })
}

/// Compute 1-based line numbers belonging to `#[cfg(test)]` blocks or `#[test]`
/// functions in a full Rust source file.
pub fn rust_test_line_set(source: &str) -> BTreeSet<usize> {
    let mut lines = BTreeSet::new();
    let mut in_test_region = false;
    let mut pending_test_item = false;
    let mut brace_depth = 0i32;

    for (idx, line) in mask_non_code(source, "file.rs").lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = line.trim();
        let opens = line.matches('{').count() as i32;
        let saw_open = opens > 0;
        let delta = opens - line.matches('}').count() as i32;

        if in_test_region {
            lines.insert(line_no);
            brace_depth += delta;
            if brace_depth <= 0 {
                in_test_region = false;
                brace_depth = 0;
            }
            continue;
        }
        if pending_test_item || is_rust_test_attr_line(trimmed) {
            lines.insert(line_no);
            // The attribute and its complete item may share a line.
            pending_test_item = !saw_open && !trimmed.ends_with(';');
            if saw_open {
                brace_depth = delta;
                in_test_region = brace_depth > 0;
            }
        }
    }
    lines
}

#[test]
fn cfg_all_marks_the_whole_module_in_any_predicate_order() {
    for predicates in [
        "test, unix",
        "unix, test",
        "any(unix, windows), test, debug_assertions",
    ] {
        let source = format!(
            "#[cfg(all({predicates}))]
mod checks {{
    fn helper(n: usize) {{
        assert!(n <= 10);
    }}
    #[test]
    fn small() {{ helper(3); }}
}}
fn live() {{}}"
        );
        assert_eq!(
            rust_test_line_set(&source),
            (1..=8).collect(),
            "{predicates}"
        );
    }
}

#[test]
fn cfg_all_ignores_nested_and_similarly_named_predicates() {
    for predicates in [
        "unix, any(windows, test, debug_assertions)",
        "unix, not(test)",
        "unix, test_mode",
    ] {
        let source = format!("#[cfg(all({predicates}))]\nfn live() {{}}");
        assert!(rust_test_line_set(&source).is_empty(), "{predicates}");
    }
}

#[test]
fn qualified_test_calls_do_not_mark_production_branches() {
    for prefix in ["", "#[allow(unused)] "] {
        let source = format!(
            "fn accepts(x: i32) -> bool {{
    {prefix}if Predicate::test(x) {{
        return x > 0;
    }}
    false
}}
#[test]
fn rejects_zero() {{ assert!(!accepts(0)); }}"
        );
        assert_eq!(rust_test_line_set(&source), BTreeSet::from([7, 8]));
    }
}

#[test]
fn bare_test_attribute_can_share_the_function_line() {
    for prefix in ["#[test] ", "#[ignore] #[test] ", "#[test]\n"] {
        let source = format!(
            "{prefix}fn check() {{\n    assert!(live());\n}}\nfn live() -> bool {{ true }}"
        );
        assert_eq!(
            rust_test_line_set(&source),
            (1..source.lines().count()).collect()
        );
    }
}

#[test]
fn qualified_test_attributes_mark_their_items() {
    for attr in ["#[tokio::test]", "#[tokio::test(start_paused = true)]"] {
        let source = format!("{attr}\nasync fn check() {{}}\nfn live() {{}}");
        assert_eq!(rust_test_line_set(&source), BTreeSet::from([1, 2]));
    }
}

#[test]
fn test_only_import_stops_at_its_semicolon() {
    for import in [
        "#[cfg(test)] use std::fs; // files",
        "#[cfg(test)]\nuse std::fs;",
    ] {
        let source = format!("{import}\nfn positive(x: i32) -> bool {{\n    x > 0\n}}");
        assert_eq!(
            rust_test_line_set(&source),
            (1..=import.lines().count()).collect()
        );
    }
}
