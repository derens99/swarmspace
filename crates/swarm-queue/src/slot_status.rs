//! Text shared by the CLI and MCP slot status views.

use swarm_workspace::PoolStatus;

/// Format a pool snapshot as the lines displayed by both clients.
pub fn format_slot_status(st: &PoolStatus) -> Vec<String> {
    let mib = |b: u64| b as f64 / (1024.0 * 1024.0);
    let gib = |b: u64| b as f64 / (1024.0 * 1024.0 * 1024.0);
    let mut lines = vec![format!(
        "repo={} root={} managed={:.1}MiB exclusive={:.1}MiB shared_cow={:.1}MiB free={:.2}GiB",
        st.repo_id,
        st.root.display(),
        mib(st.total_managed_bytes),
        mib(st.total_exclusive_bytes),
        mib(st.total_shared_cow_bytes),
        gib(st.free_disk_bytes),
    )];
    for s in &st.slots {
        lines.push(format!(
            "  {} locked={} tree={:.1}MiB (excl={:.1}MiB shared={:.1}MiB) derived={:.1}MiB (excl={:.1}MiB shared={:.1}MiB) head={} built={} dirty={}",
            s.name,
            s.locked,
            mib(s.tree_bytes),
            mib(s.tree_exclusive_bytes),
            mib(s.tree_shared_bytes),
            mib(s.derived_bytes),
            mib(s.derived_exclusive_bytes),
            mib(s.derived_shared_bytes),
            if s.meta.head_sha.is_empty() {
                "-"
            } else {
                &s.meta.head_sha[..s.meta.head_sha.len().min(12)]
            },
            if s.meta.built_sha.is_empty() {
                "-"
            } else {
                &s.meta.built_sha[..s.meta.built_sha.len().min(12)]
            },
            s.meta.build_dirty,
        ));
    }
    lines
}
