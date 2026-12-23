use swarm_queue::runner::claude_allowed_tools;

#[test]
fn enabled_helpers_are_usable() {
    let tools = claude_allowed_tools(&[]);
    for helper in ["spawn", "blocked-on", "note", "notes"] {
        assert!(tools
            .iter()
            .any(|tool| tool == &format!("Bash(sh .swarm/{helper}*)")));
    }
    assert!(tools.iter().all(|tool| tool != "Bash(*)"));
}

#[test]
fn disabled_helpers_are_absent() {
    // Never expose an unrestricted shell while enabling the helpers.
    let tools = claude_allowed_tools(&[]);
    assert!(tools.iter().all(|tool| tool != "Bash(*)"));
    assert!(tools.iter().all(|tool| tool != "Bash(sh *)"));
}
