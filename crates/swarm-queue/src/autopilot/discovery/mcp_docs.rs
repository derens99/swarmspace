//! The running server is the inventory. Presence and availability are separate
//! checks: a guide can list a tool only to say that it does not exist.
use super::*;
use std::collections::BTreeSet;

pub(super) fn evidence(content: &str) -> io::Result<Option<String>> {
    let inventory = parse_json(crate::tools_list_json()).map_err(io::Error::other)?;
    let tools = inventory
        .get("tools")
        .and_then(J::as_arr)
        .ok_or_else(|| io::Error::other("missing MCP tool inventory"))?;
    let names: BTreeSet<_> = content
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .collect();
    let missing = tools
        .iter()
        .map(|tool| field(tool, "name"))
        .filter(|name| name.starts_with("swarm_") && !names.contains(name))
        .collect::<Vec<_>>();
    let mut issues = Vec::new();
    if !missing.is_empty() {
        issues.push(format!("This guide omits {}.", missing.join(", ")));
    }
    // App-only tools can contradict the inventory too, but guides need not list them.
    let known = tools.iter().map(|tool| field(tool, "name")).collect();
    let denied = contradictions(content, &known);
    if !denied.is_empty() {
        issues.push(format!(
            "This guide describes available tools as unavailable: {}.",
            denied.join(", ")
        ));
    }
    Ok((!issues.is_empty()).then(|| issues.join(" ")))
}

// Match only explicit availability claims. "swarm_goal does not launch workers"
// and "no swarm_start argument is required" are not denials of the tool.
fn denied(before: &[&str], after: &[&str]) -> bool {
    if matches!(
        before,
        [.., "there", "is", "no"]
            | [.., "there's", "no"]
            | [.., "does", "not", "expose" | "provide"]
            | ["no"]
    ) && !after.iter().any(|s| matches!(*s, "required" | "needed"))
    {
        return true;
    }
    let subject = match after {
        ["these", "mcp", "tools", rest @ ..]
        | ["mcp", "tool" | "tools", rest @ ..]
        | ["tool" | "tools", rest @ ..] => rest,
        rest => rest,
    };
    let predicate = match subject {
        ["is" | "are", "currently" | "still", rest @ ..] | ["is" | "are", rest @ ..] => rest,
        rest => rest,
    };
    matches!(
        predicate,
        [
            "not",
            "available" | "implemented" | "supported" | "exposed",
            ..
        ] | ["not", "yet", "available" | "implemented" | "supported", ..]
            | [
                "isn't" | "aren't",
                "available" | "implemented" | "supported",
                ..
            ]
            | ["not", "wired", "in", ..]
            | ["unavailable" | "unsupported", ..]
            | ["does" | "do", "not", "exist", ..]
            | ["doesn't" | "don't", "exist", ..]
            | ["library", "code", "only", ..]
            | ["library", "only", ..]
    )
}

fn contradictions<'a>(content: &str, known: &BTreeSet<&'a str>) -> Vec<&'a str> {
    let mut found = BTreeSet::new();
    let mut unavailable_section = None;
    let mut fence = None;
    // Join soft-wrapped prose, but keep headings, table rows and fenced examples separate.
    let mut paragraph = String::new();
    for line in content.lines().map(str::trim).chain([""]) {
        let boundary = line.is_empty()
            || line.starts_with(['#', '|'])
            || line.starts_with("- ")
            || line.starts_with("```")
            || line.starts_with("~~~");
        if boundary && !paragraph.is_empty() {
            check_claims(&paragraph, known, unavailable_section.is_some(), &mut found);
            paragraph.clear();
        }
        if let Some(marker) = ["```", "~~~"].into_iter().find(|m| line.starts_with(m)) {
            if fence.is_none() {
                fence = Some(marker);
            } else if fence == Some(marker) {
                fence = None;
            }
            continue;
        }
        if fence.is_some() || line.is_empty() {
            continue;
        }
        let plain = line.to_ascii_lowercase();
        let depth = plain.bytes().take_while(|&b| b == b'#').count();
        if depth > 0 {
            if unavailable_section.is_some_and(|level| depth <= level) {
                unavailable_section = None;
            }
            if plain.contains("not available")
                || plain.contains("not yet available")
                || plain.contains("unavailable tools")
                || plain.contains("unsupported tools")
            {
                unavailable_section.get_or_insert(depth);
            }
        }
        if depth > 0 || line.starts_with('|') {
            check_claims(&plain, known, unavailable_section.is_some(), &mut found);
        } else {
            paragraph.push_str(&plain);
            paragraph.push(' ');
        }
    }
    found.into_iter().collect()
}

fn check_claims<'a>(
    plain: &str,
    known: &BTreeSet<&'a str>,
    unavailable: bool,
    found: &mut BTreeSet<&'a str>,
) {
    for part in plain.split(['.', ';', '!', '?']) {
        let words: Vec<_> = part
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '\'')
            .filter(|s| !s.is_empty())
            .collect();
        for (i, word) in words.iter().enumerate() {
            if let Some(name) = known.get(*word) {
                if unavailable || denied(&words[..i], &words[i + 1..]) {
                    found.insert(*name);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shipped_guides_cover_the_current_server() {
        for guide in [
            include_str!("../../../../../README.md"),
            include_str!("../../../../../plugins/claude-code/README.md"),
            include_str!("../../../../../plugins/codex/README.md"),
            include_str!("../../../../../plugins/antigravity/README.md"),
        ] {
            assert_eq!(evidence(guide).unwrap(), None);
        }
    }

    #[test]
    fn complete_inventory_cannot_hide_a_contradiction() {
        let guide = include_str!("../../../../../plugins/codex/README.md");
        for (claim, expected) in [
            ("There is no `swarm_goal` tool or command.", "swarm_goal"),
            ("The `swarm_goal` tool is\nnot supported.", "swarm_goal"),
            ("**swarm_slots** is NOT yet available.", "swarm_slots"),
            (
                "## Not available yet\n| `swarm_plan` | Planned |\n## Tools\nswarm_merge",
                "swarm_plan",
            ),
            ("| `app_kill_worker` | Does not exist. |", "app_kill_worker"),
        ] {
            let issue = evidence(&format!("{guide}\n{claim}")).unwrap().unwrap();
            assert!(issue.ends_with(&format!("{expected}.")), "{issue}");
        }
        let mixed = evidence("swarm_goal is not supported.").unwrap().unwrap();
        assert!(mixed.contains("omits") && mixed.contains("unavailable: swarm_goal."));
    }

    #[test]
    fn scope_negation_to_actual_inventory_and_availability() {
        let text = "No swarm_start argument is required. swarm_goal does not launch agents.
            swarm_plan is available. Other features are not available yet.
            There is no swarm_fake tool. No swarm_goal_extra.
            ```text
            swarm_plan is unavailable
            ```";
        assert!(contradictions(
            text,
            &BTreeSet::from(["swarm_goal", "swarm_plan", "swarm_start"])
        )
        .is_empty());
    }
}
