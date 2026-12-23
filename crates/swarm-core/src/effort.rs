/// Reasoning effort tier recommended for a task.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum EffortTier {
    Low,
    Medium,
    High,
}

impl EffortTier {
    /// Lowercase CLI/JSON name for this effort tier.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}
