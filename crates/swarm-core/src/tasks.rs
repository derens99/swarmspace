//! Data passed between goal slicing, task analysis and contract detection.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlicedTask {
    pub name: String,
    pub depends_on: Vec<String>,
    pub model: Option<String>,
    pub prompt: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskAnalysis {
    pub index: usize,
    pub name: String,
    pub path: String,
    pub depends_on: Vec<String>,
    pub mentioned_files: Vec<String>,
    /// Paths the task only reads or is told not to edit. Shown for context,
    /// they predict no overlap.
    pub referenced_files: Vec<String>,
    /// Non-unique suffixes. They are hints, not claims on every matching file.
    pub ambiguous_paths: Vec<String>,
    /// Files imported by or historically co-changed with the mentioned files,
    /// excluding the latter.
    pub expanded_files: Vec<String>,
    pub mentioned_symbols: Vec<String>,
    /// Whether the task has an `accept:` command. Without one it lands on the
    /// test gate alone.
    pub has_accept: bool,
    /// Deterministic effort tier recommendation (`low`, `medium`, `high`).
    pub recommended_effort: crate::effort::EffortTier,
    /// Reasons behind [`TaskAnalysis::recommended_effort`].
    pub effort_reasons: Vec<String>,
}
