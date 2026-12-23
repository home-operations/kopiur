//! The shared wiring every controller registration draws on ([`Wiring`]) and
//! the small watch-plumbing helpers ([`referent_meta`],
//! [`map_to_cluster_repository`], [`publish_store`]).

use std::sync::Arc;

use futures::{Stream, StreamExt};
use kube::core::PartialObjectMeta;
use kube::runtime::reflector::ObjectRef;
use kube::runtime::watcher::Config as WatcherConfig;
use kube::runtime::{WatchStreamExt, watcher};
use kube::{Api, Client, ResourceExt};

use kopiur_api::ClusterRepository;

use super::watcher_config;
use crate::config;
use crate::context::Context;

/// Everything a controller registration needs, resolved once in
/// [`super::spawn_all`]: the client and shared `Context`, the install scope,
/// and the three configs (primary/referent watches, owned-child watches, and
/// the per-controller runtime config).
pub(super) struct Wiring {
    pub(super) client: Client,
    pub(super) ctx: Arc<Context>,
    pub(super) scope: config::WatchScope,
    /// Cluster-scoped kinds (ClusterRepository primaries + referents,
    /// Namespace referents) are registered ONLY when this is set.
    pub(super) cluster_wide: bool,
    /// The shared watcher config ([`watcher_config`]).
    pub(super) cfg: WatcherConfig,
    /// [`Self::cfg`] scoped to kopiur's managed-by label, for owned children.
    pub(super) owned_cfg: WatcherConfig,
    /// The per-controller runtime config (debounce + reconcile concurrency).
    pub(super) ctrl_cfg: kube::runtime::controller::Config,
}

impl Wiring {
    pub(super) fn new(
        client: Client,
        ctx: Arc<Context>,
        streaming_lists: bool,
        scope: config::WatchScope,
        reconcile_concurrency: Option<std::num::NonZeroU16>,
    ) -> Self {
        // Cluster-scoped kinds (ClusterRepository primaries + referents, Namespace
        // referents) are registered ONLY in cluster scope: a namespaced install
        // has Role-only RBAC, where a cluster-wide LIST/WATCH 403s forever — the
        // failure mode that used to leave namespaced installs Ready-but-inert.
        let cluster_wide = matches!(scope, config::WatchScope::Cluster);
        let cfg = watcher_config(streaming_lists);
        // Owned children (mover Jobs, work-spec ConfigMaps) ALWAYS carry the managed-by
        // label (io::finalizer::child_labels), so scope their watches server-side to
        // ours — the controller then lists/watches only kopiur's Jobs/ConfigMaps, not
        // every one in the cluster. Owner-ref mapping is unaffected by the label filter.
        let owned_cfg = cfg.clone().labels(&format!(
            "{}={}",
            crate::consts::MANAGED_BY_LABEL,
            crate::consts::MANAGED_BY_VALUE
        ));
        // Trailing-edge debounce on every controller: coalesce rapid re-triggers of
        // the same object (own status writes, owned-Job event bursts, referent
        // fan-out) into one reconcile. Belt-and-braces against write-triggered
        // SELF-loops — with order-stable conditions and guarded status writes the
        // steady state emits no events at all, but if a future write churns, the
        // event stream pauses while no reconcile runs, the quiet window always
        // arrives, and the loop is capped at ~1/window per object instead of
        // reconcile speed (~30/s, a pegged core).
        //
        // SIZING — this is a HEAL-LATENCY floor, not just a loop cap. Terminal state
        // is written in two passes: the mover stamps the terminal `phase`, then the
        // controller's follow-up reconcile heals the derived fields (kstatus
        // `Ready=True`, post-hook `hooks.postCompletedAt`, the `kopiur_resource_phase`
        // gauge). The debounce delays that second pass by its full duration, so a
        // consumer that gates on `phase` sees the derived fields lag by ~one window.
        // At 1s this was visible: e2e assertions reading conditions immediately after
        // `phase: Completed`/`Succeeded` raced the heal and read stale values
        // (restore_completed_reports_kstatus_ready, http_request_post_hook…,
        // metrics_reflect_backup_lifecycle). 250ms still coalesces owned-Job event
        // bursts and caps any residual self-loop at ~4/s (nowhere near a hot core),
        // while keeping the heal lag imperceptible to `kubectl wait --for=condition`
        // and Flux/Argo health gates.
        //
        // CAVEAT (trailing edge = deadline RESETS on every event): a sustained
        // EXTERNAL writer churning one object faster than the window would defer its
        // reconcile until the stream quiets, not rate-limit it — no such writer
        // exists today (the controller is the sole steady-state status writer; mover
        // stamps are one-shot), so if a reconciler ever looks starved, look for a new
        // sub-window event source on its primary.
        let mut ctrl_cfg = kube::runtime::controller::Config::default()
            .debounce(std::time::Duration::from_millis(250));
        // Per-controller cap on concurrent reconciles (kube's default is UNBOUNDED).
        // This is the primary fix from the apiserver-outage incident: after every
        // watcher reconnect the re-list re-drives EVERY primary (and the referent
        // mappers fan single events out to whole fleets — one ClusterRepository
        // touch enqueues every SnapshotSchedule cluster-wide). Unbounded, that
        // dispatched hundreds of reconciles at once, each holding sockets against a
        // dead apiserver until the process exhausted its fd table (EMFILE) within
        // seconds; the /healthz listener then couldn't accept, the kubelet killed
        // the pod, and the restart's re-list repeated the storm.
        //
        // SIZING — the cap bounds fds/API-load (8 controllers × N slots, each slot
        // ≤ ~5 SEQUENTIAL API calls), but a slot is held for the reconcile's FULL
        // duration, so the floor is set by the slow holders: Snapshot hooks (block
        // their slot up to the user's hook timeout, default 300s — deliberate:
        // detaching hooks would stretch the app's quiesce window) and in-process
        // kopia ops (bounded by config::KOPIA_SUBPROCESS_TIMEOUT). The default (8,
        // config::DEFAULT_RECONCILE_CONCURRENCY) keeps a few slow holders from
        // starving a controller while clearing a few-hundred-object re-list in
        // seconds. `0`/None = unbounded escape hatch (the pre-fix behavior).
        if let Some(n) = reconcile_concurrency {
            ctrl_cfg = ctrl_cfg.concurrency(n.get());
        }

        Wiring {
            client,
            ctx,
            scope,
            cluster_wide,
            cfg,
            owned_cfg,
            ctrl_cfg,
        }
    }
}

/// A metadata-only trigger stream for an external referent `K`
/// (`Secret`/`ConfigMap`/`ServiceAccount`/`Namespace`). The referent mappers in
/// [`crate::watch`] need only the changed object's name/namespace — never its
/// `.data`/`.spec`/`.status` — so watching `Api<PartialObjectMeta<K>>` (which
/// kube serves via metadata-only requests) keeps those payloads off the wire
/// entirely (no `Secret` plaintext ever reaches the controller, a memory AND
/// security win) and we additionally drop `managedFields` + `annotations` (the
/// largest remaining `ObjectMeta` bytes, unused by every mapper) before the events
/// fan in. Fed to [`Controller::watches_stream`] in place of a full-object
/// `.watches(..)`; `touched_objects` is the decode `watches_stream` expects.
///
/// Takes the `Api` (rather than building `Api::all` itself) so the caller
/// scopes it to the install scope — a namespaced install must not register a
/// cluster-wide (Role-RBAC-forbidden) referent watch.
///
/// Watch errors are counted (`kopiur_watcher_restarts_total{kind}`) and warned
/// before the stream hands them to the `Controller`'s fan-in, which otherwise
/// swallows them silently (issue #382: watch churn had to be attributed from
/// the apiserver side). These self-driven referent streams and the standalone
/// Maintenance informer are the only interceptable ones — the `Controller`'s
/// internal trigger streams expose no error hook.
pub(super) fn referent_meta<K>(
    api: Api<PartialObjectMeta<K>>,
    cfg: &WatcherConfig,
    metrics: &crate::metrics::Metrics,
) -> impl Stream<Item = Result<PartialObjectMeta<K>, watcher::Error>> + Send + use<K>
where
    K: kube::Resource<DynamicType = ()>
        + Clone
        + serde::de::DeserializeOwned
        + std::fmt::Debug
        + Send
        + 'static,
{
    let kind = K::kind(&()).into_owned();
    let metrics = metrics.clone();
    watcher(api, cfg.clone())
        .modify(|m| {
            m.metadata.managed_fields = None;
            m.metadata.annotations = None;
        })
        .touched_objects()
        .inspect(move |ev| {
            if let Err(e) = ev {
                metrics.inc_watcher_restart(&kind);
                tracing::warn!(
                    error = %e,
                    kind = %kind,
                    "watch on a referenced object failed; restarting it after a backoff"
                );
            }
        })
}

/// Map a kopia web-UI server child (Deployment/Service) to its owning
/// `ClusterRepository` via the back-reference label, resolved through the
/// `ClusterRepository` store so a name over 63 characters (hashed in the label,
/// #887) still maps back — see [`crate::watch::server_child_to_cluster_repository`].
pub(super) fn map_to_cluster_repository<K: kube::Resource>(
    store: &kube::runtime::reflector::Store<ClusterRepository>,
    obj: K,
) -> Option<ObjectRef<ClusterRepository>> {
    crate::watch::server_child_to_cluster_repository(store, obj.labels())
}

/// Publish a controller's own reflector `Store` handle into the shared
/// `Context` cell, and spawn a task that flips the paired `synced` flag once
/// the reflector reports its first sync — the `OnceLock` analog of the shared
/// Maintenance informer's `maintenance_synced` precedent (`startup::run`).
/// Unlike that standalone reflector, THIS store's underlying watch is driven
/// by the owning `Controller`'s own `run()` future (joined at the bottom of
/// `spawn_all`), so this only *observes* readiness — it never drives the
/// stream itself. Consumers (M4/M5) MUST treat an unset cell, or one whose
/// `synced` flag hasn't flipped, as fail-safe: requeue, never fire destructive
/// work off a possibly-cold cache.
pub(super) fn publish_store<K>(
    cell: &Arc<std::sync::OnceLock<kube::runtime::reflector::Store<K>>>,
    store: kube::runtime::reflector::Store<K>,
) where
    K: kube::runtime::reflector::Lookup + Clone + Send + Sync + 'static,
    K::DynamicType: Eq + std::hash::Hash + Clone + Send + Sync,
{
    // Only PUBLISH the handle so cross-controller reads (the mass-deletion breaker)
    // can reach it — readiness is tracked SEPARATELY. We deliberately do NOT spawn a
    // `store.wait_until_ready()` here: that is a second getter on the very
    // `DelayedInit` the Controller's own applier already awaits
    // (`delay_tasks_until(store.wait_until_ready())`), and kube-rs's `DelayedInit`
    // multiplexes a single-waker oneshot behind a Mutex — the two getters race, the
    // loser's waker is overwritten and it hangs FOREVER. When our getter lost, the
    // `*_synced` flag never flipped and every external destructive deletion deferred
    // (`StoresNotSynced`) indefinitely. Each controller now flips its own
    // `*_synced` from its reconcile (`Context::mark_*_synced`) — a running reconcile
    // is proof the reflector synced, with no getter contention.
    // Best-effort: a second call (there is only ever one per kind) keeps the first
    // handle.
    let _ = cell.set(store);
}
