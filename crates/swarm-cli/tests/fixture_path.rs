// Preserve the integration sandbox's marker mount in tests that deliberately
// hide user-installed model CLIs. This directory contains only bwrap.
pub fn fixture_path(path: &str) -> String {
    if let Ok(root) = std::env::var("SWARM_FIXTURES") {
        format!("{root}/../bin:{path}")
    } else {
        path.to_owned()
    }
}
