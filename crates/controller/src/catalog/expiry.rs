//! Bounded-concurrency expiry of discovered rows, tallied rather than aborted
//! on the first failure.

use kube::api::{Api, DeleteParams};

use kopiur_api::Snapshot;

use crate::context::Context;
use crate::error::{Error, Result};

/// How many expiry deletes may be in flight at once. Bounded so the first scan
/// after an upgrade (which may reclaim tens of thousands of stale rows, #476)
/// is fast without flooding the apiserver.
const EXPIRY_CONCURRENCY: usize = 16;

/// Delete every planned expiry with bounded concurrency. Never aborts on the
/// first error: every delete is attempted and the failures are counted.
pub(super) async fn expire_rows(ctx: &Context, expire: &[(String, String)]) -> ExpiryTally {
    use futures::StreamExt;
    // Materialize owned futures first: a lazy `map` closure held across the
    // `.await` below trips rustc's higher-ranked `Send` inference for the
    // reconciler future ("FnOnce is not general enough").
    let deletes: Vec<_> = expire
        .iter()
        .map(|(ns, name)| {
            let api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), ns);
            let name = name.clone();
            async move {
                let params = DeleteParams::default();
                classify_expiry_delete(api.delete(&name, &params).await)
            }
        })
        .collect();
    let results: Vec<ExpiryDelete> = futures::stream::iter(deletes)
        .buffer_unordered(EXPIRY_CONCURRENCY)
        .collect()
        .await;
    let mut tally = ExpiryTally::default();
    for r in results {
        tally.record(r);
    }
    tally
}

/// What one expiry delete amounted to.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum ExpiryDelete {
    /// The CR was deleted.
    Deleted,
    /// 404: already gone — the goal state, not a failure.
    AlreadyGone,
    /// Anything else; carries the error for the aggregated message.
    Failed(String),
}

/// Classify one expiry delete's result. Pure.
pub(super) fn classify_expiry_delete<T>(res: std::result::Result<T, kube::Error>) -> ExpiryDelete {
    match res {
        Ok(_) => ExpiryDelete::Deleted,
        Err(kube::Error::Api(ae)) if ae.code == 404 => ExpiryDelete::AlreadyGone,
        Err(e) => ExpiryDelete::Failed(e.to_string()),
    }
}

/// Aggregate of one scan's expiry deletes.
#[derive(Debug, Default)]
pub(super) struct ExpiryTally {
    pub(super) expired: i64,
    pub(super) failed: i64,
    first_error: Option<String>,
}

impl ExpiryTally {
    pub(super) fn record(&mut self, d: ExpiryDelete) {
        match d {
            ExpiryDelete::Deleted => self.expired += 1,
            ExpiryDelete::AlreadyGone => {}
            ExpiryDelete::Failed(e) => {
                self.failed += 1;
                self.first_error.get_or_insert(e);
            }
        }
    }

    /// `Err` when any delete failed (after all were attempted), so the caller
    /// does not mark the scan refreshed and the retry finishes the reclaim.
    pub(super) fn check(self, attempted: i64) -> Result<()> {
        if self.failed == 0 {
            return Ok(());
        }
        Err(Error::CatalogExpiryIncomplete {
            failed: self.failed,
            attempted,
            first_error: self.first_error.unwrap_or_default(),
        })
    }
}
