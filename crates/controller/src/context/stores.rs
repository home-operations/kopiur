//! The synced-reflector-store accessors: `Some(store)` only when the shared
//! store is published AND its reconcile-driven synced flag has flipped — the
//! one gate every store-or-fallback / store-or-bail caller reads through.
//! (The `Repository`/`ClusterRepository`/`SnapshotPolicy` point reads go
//! through `io::cached::fetch_cached`, which applies the same
//! `read_from_store` decision to its cell + flag.)

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use kopiur_api::{Snapshot, SnapshotPolicy, SnapshotSchedule};
use kube::runtime::reflector::Store;

use super::Context;

/// The store in `cell`, but only when it may be trusted this reconcile.
/// **Fail-safe:** a reflector store that is unset (the `OnceLock` not yet
/// populated at startup) OR not yet synced (`flag` still `false`, the initial
/// LIST in flight) yields `None` — and the two behave IDENTICALLY: an absent
/// store and an unsynced store are both "we can't read the cache yet", never
/// "the cache is empty". A caller must then fall back to the live API (R1/R2)
/// or defer non-destructively (the mass-deletion breaker's pending count must
/// never read a cold store as "nothing pending"). The decision itself is the
/// pure [`crate::io::read_from_store`]; the `Acquire` load pairs with
/// `mark_synced`'s `Release`.
pub(super) fn synced<'a, K>(cell: &'a OnceLock<Store<K>>, flag: &AtomicBool) -> Option<&'a Store<K>>
where
    K: kube::Resource<DynamicType = ()> + 'static,
{
    let store = cell.get();
    crate::io::read_from_store(store.is_some(), flag.load(Ordering::Acquire))
        .then_some(store)
        .flatten()
}

impl Context {
    /// The shared `Snapshot` reflector store when published AND synced (see [`synced`]).
    pub fn synced_snapshot_store(&self) -> Option<&Store<Snapshot>> {
        synced(&self.snapshot_store, &self.snapshot_synced)
    }

    /// The shared `SnapshotSchedule` reflector store when published AND synced.
    pub fn synced_schedule_store(&self) -> Option<&Store<SnapshotSchedule>> {
        synced(&self.schedule_store, &self.schedule_synced)
    }

    /// The shared `SnapshotPolicy` reflector store when published AND synced.
    pub fn synced_config_store(&self) -> Option<&Store<SnapshotPolicy>> {
        synced(&self.config_store, &self.config_synced)
    }
}
