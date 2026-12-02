//! The R1 point-read kernel behind every `fetch_*` in [`super`]: a store hit
//! only when the store is published and synced, a live `get_opt` otherwise.

use std::fmt::Debug;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use kube::runtime::reflector::{ObjectRef, Store};
use kube::{Api, Resource};
use serde::de::DeserializeOwned;

use crate::error::Result;

/// **Pure.** Whether a point read may consult the reflector store at all:
/// only when the store handle is `present` (published by `spawn_all`) AND its
/// reconcile-driven `synced` flag has flipped. Everything else — and every
/// store MISS even when this returns `true` — goes to the live API (R1: a
/// stale negative must be impossible).
pub fn read_from_store(present: bool, synced: bool) -> bool {
    present && synced
}

/// The R1 point-read kernel for ANY cached kind: a reflector-store hit when
/// the store is published (`store` is `Some`) AND `synced`, otherwise — and on
/// every store miss — a live `get_opt` through `api`. `Ok(None)` therefore
/// always means "confirmed absent live": a stale negative is impossible by
/// construction, for every kind that reads through here.
pub(crate) async fn fetch_cached<K>(
    store: Option<&Store<K>>,
    synced: &AtomicBool,
    oref: ObjectRef<K>,
    api: Api<K>,
) -> Result<Option<Arc<K>>>
where
    K: Resource<DynamicType = ()> + Clone + DeserializeOwned + Debug + 'static,
{
    if read_from_store(store.is_some(), synced.load(Ordering::Acquire))
        && let Some(hit) = store.and_then(|s| s.get(&oref))
    {
        return Ok(Some(hit));
    }
    Ok(api.get_opt(&oref.name).await?.map(Arc::new))
}
