//! Run-local communication records and coordinator journal.

pub mod agreement;
pub(crate) mod delivery;
pub mod journal;
/// Task-scoped mailbox state will be implemented independently.
pub mod mailbox;
/// Bounded worker transport will be implemented independently.
pub mod transport;

pub use agreement::{Agreement, AgreementRegistry, Revision, MAX_AGREEMENT_FIELDS};
pub use journal::{
    AttemptId, CommunicationEvent, CommunicationJournal, EventPayload, RequestKey, StableTaskId,
};

#[cfg(test)]
mod tests;
