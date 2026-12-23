//! Evaluation and coordinator application of requests to change a run's plan.
pub(crate) mod apply;
pub use apply::{AcceptedProposal, ApplyOutcome, PlanCoordinator, PlanRequester};
mod proposal;
pub use proposal::*;
mod review;
pub use review::*;
