//! The mover's status-recorded last words: which `logTail`/`failure` pairs a
//! Snapshot or Restore carries, decided once for every front end.
//!
//! The selection rule — "a fanned-out populator Restore records PER CLAIM, else
//! the top-level pair" — used to be written twice (the CLI's `logs` fallback
//! and [`super::restore::failure_detail`]). It lives here; both read the tails
//! it returns and differ only in how they render them.

use kopiur_api::common::FailureBlock;
use kopiur_api::{RestoreStatus, SnapshotStatus};

/// One status-recorded mover tail: the top-level `logTail`/`failure` of a
/// Snapshot or a direct Restore (`scope: None`), or ONE claim's own record of a
/// fanned-out populator Restore (`scope: Some(<pvc>)`, #443).
#[derive(Debug, Clone, PartialEq)]
pub struct RecordedTail {
    /// The claiming PVC this tail belongs to; `None` for the top-level fields.
    pub scope: Option<String>,
    /// `logTail` as recorded.
    pub log_tail: Option<String>,
    /// `failure` as recorded.
    pub failure: Option<FailureBlock>,
}

/// A Snapshot's recorded tail: always the single top-level pair. Pure.
pub fn snapshot_recorded_tails(status: Option<&SnapshotStatus>) -> Vec<RecordedTail> {
    vec![RecordedTail {
        scope: None,
        log_tail: status.and_then(|s| s.log_tail.clone()),
        failure: status.and_then(|s| s.failure.clone()),
    }]
}

/// A Restore's recorded tails (review wave 2, finding 8): PER CLAIM, in claim
/// order, when the populator fanned out (`status.claims` non-empty — each
/// claim's mover writes its own `logTail`/`failure` there, and the top-level
/// pair is a direct restore's), else the top-level pair. Never empty. Pure.
pub fn restore_recorded_tails(status: Option<&RestoreStatus>) -> Vec<RecordedTail> {
    match status.map(|s| &s.claims).filter(|c| !c.is_empty()) {
        Some(claims) => claims
            .iter()
            .map(|(pvc, claim)| RecordedTail {
                scope: Some(pvc.clone()),
                log_tail: claim.log_tail.clone(),
                failure: claim.failure.clone(),
            })
            .collect(),
        None => vec![RecordedTail {
            scope: None,
            log_tail: status.and_then(|s| s.log_tail.clone()),
            failure: status.and_then(|s| s.failure.clone()),
        }],
    }
}

#[cfg(test)]
mod tests;
