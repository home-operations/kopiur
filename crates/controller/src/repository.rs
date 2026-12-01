//! The `Repository` reconciler (ADR §3.1, §5.4).
//!
//! Responsibilities:
//! 1. Defensive re-validation (`api::validate`).
//! 2. Ensure the repo exists: connect, and create it if `create.enabled` — via a
//!    short-lived Job (ADR §5.4) so a controller restart never strands a kopia
//!    process. Set `status.phase`/`uniqueID`/`backend`/`storageStats`.
//! 3. Periodic catalog scan (`snapshot list`) materializing/expiring
//!    `origin: discovered` `Snapshot` CRs, bounded by `catalog.retain`, on the
//!    `catalog.refreshInterval` cadence (ADR §2.1; rules + pure planner in
//!    [`crate::catalog`]). A bare-path filesystem repo re-lists in-process; a
//!    mover-bootstrapped repo (object store / volume-backed filesystem) re-lists
//!    by recycling its finished bootstrap Job for a fresh result.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::ConfigMap;
use kube::runtime::controller::Action;
use kube::{Api, Resource, ResourceExt};

use kopiur_api::backend::Backend;
use kopiur_api::common::{
    CatalogBounds, ForeignSnapshots, PhaseLabel, RepositoryKind, RepositoryRef,
};
use kopiur_api::repository::resolve_index_blob_warn_threshold;
use kopiur_api::{Repository, RepositoryPhase, validate};
use kopiur_kopia::{ConnectSpec, SnapshotListEntry};
use kopiur_mover::bootstrap::{BootstrapResult, RESULT_CONFIGMAP_KEY};
use kopiur_mover::workspec::{
    BootstrapRepositoryOp, MoverOptions, MoverWorkSpec, Operation, ResolvedIdentity, TargetRef,
};

use crate::catalog;
use crate::consts::{API_VERSION, REPOSITORY_BOOTSTRAPPED_CONDITION};
use crate::context::Context;
use crate::error::{Error, Result, TERMINAL_HEARTBEAT, error_policy_for};
use crate::health;
use crate::io;
use crate::jobs::{self, JobLimits, MoverJobInputs};
use crate::repo_seed;
use crate::snapshot::backend_to_repository_connect;

/// Logical bytes under management: the sum, over each distinct snapshot source,
/// of the most-recent snapshot's logical `total_size`. Older snapshots of the
/// same source are not added (they would double-count unchanged data). Pure.
pub fn logical_bytes_under_management(listing: &[SnapshotListEntry]) -> i64 {
    use std::collections::HashMap;
    let mut newest: HashMap<&str, &SnapshotListEntry> = HashMap::new();
    for e in listing {
        let key = e.source.path.as_str();
        match newest.get(key) {
            Some(prev) if prev.end_time >= e.end_time => {}
            _ => {
                newest.insert(key, e);
            }
        }
    }
    newest
        .values()
        .map(|e| i64::try_from(e.stats.total_size).unwrap_or(i64::MAX))
        .sum()
}

/// Reconcile a `Repository`.
#[tracing::instrument(skip(repo, ctx), fields(kind = "Repository", namespace = %repo.namespace().unwrap_or_default(), name = %repo.name_any()))]
pub async fn reconcile(repo: Arc<Repository>, ctx: Arc<Context>) -> Result<Action> {
    // A dispatched reconcile is proof the Repository reflector completed its
    // initial LIST, so the `fetch_repository` point-read kernel may serve from
    // `ctx.repo_store` from here on — see `Context::mark_repo_synced`.
    ctx.mark_repo_synced();
    let start = std::time::Instant::now();
    let result = reconcile_inner(&repo, &ctx).await;
    ctx.metrics
        .record_reconcile("Repository", start.elapsed().as_secs_f64());
    record_repository_status_metrics(&repo, &ctx, result.is_ok()).await;
    result
}

/// Mirror a Repository's catalog gauges. The lifecycle *phase* is no longer written
/// here: `kopiur_resource_phase` is a store-backed observable gauge (see
/// [`crate::metrics::Metrics::register_resource_observers`]), so a deleted
/// Repository's series drops on its own. The freshest status is re-read on success
/// (the passed object is the pre-reconcile cache copy).
async fn record_repository_status_metrics(repo: &Repository, ctx: &Context, ok: bool) {
    let (Some(ns), name) = (repo.namespace(), repo.name_any()) else {
        return;
    };
    if repo.metadata.deletion_timestamp.is_some() || !ok {
        return;
    }
    let api: Api<Repository> = Api::namespaced(ctx.client.clone(), &ns);
    if let Ok(Some(latest)) = api.get_opt(&name).await
        && let Some(status) = latest.status.as_ref()
    {
        let snapshots = status.storage_stats.as_ref().and_then(|s| s.snapshot_count);
        let discovered = status
            .catalog
            .as_ref()
            .and_then(|c| c.discovered_backup_count);
        let foreign = status
            .catalog
            .as_ref()
            .and_then(|c| c.foreign_snapshot_count);
        if snapshots.is_some() || discovered.is_some() || foreign.is_some() {
            ctx.metrics
                .set_repo_catalog(&ns, &name, snapshots, discovered, foreign);
        }
    }
}

async fn reconcile_inner(repo: &Repository, ctx: &Context) -> Result<Action> {
    if let Err(e) = validate::validate_repository_no_inline_retention(&repo.spec) {
        return Err(Error::Validation(e.to_string()));
    }
    // #380: defensive re-validation of `spec.seed`, at the TOP so it also
    // covers the in-process bare-path filesystem arm below — which never
    // reaches the seed-arming pass and would otherwise create an EMPTY
    // repository while silently ignoring the seed, the exact failure #380
    // exists to prevent. (Admission refuses `spec.seed` on a bare path for
    // precisely that reason; this is the belt to that brace, for a CR that
    // reached etcd with the webhook disabled or bypassed.) Gated on
    // `spec.seed` being present, so it is a no-op for every repository that
    // predates #380. The ClusterRepository reconciler gets this for free — it
    // already runs the whole `validate_cluster_repository` aggregate.
    if repo.spec.seed.is_some() {
        let errs = validate::validate_repository_seed(
            repo.spec.seed.as_ref(),
            &repo.spec.backend,
            repo.spec.mode,
            repo.spec.create.as_ref(),
            RepositoryKind::Repository,
        );
        if let Some(first) = errs.into_iter().next() {
            return Err(Error::Validation(first.to_string()));
        }
    }

    let namespace = repo
        .namespace()
        .ok_or_else(|| Error::Invariant("Repository has no namespace".into()))?;
    let name = repo.name_any();
    let repo_uid = repo
        .uid()
        .ok_or_else(|| Error::Invariant("Repository has no uid".into()))?;
    let api: Api<Repository> = Api::namespaced(ctx.client.clone(), &namespace);

    // Version skew: a phase written by a NEWER kopiur. This reconciler DRIVES the
    // object — every path below re-derives the phase from the observed connect and
    // overwrites it — which is the right self-heal (a value we cannot read must not
    // park a repository forever), but it must be named before it happens. The
    // read-only classifications that consume this phase (`is_terminal_for_generation`,
    // `breaker_open_since`) all hold instead; see `io::warn_unreadable_phase`.
    if let Some(p @ RepositoryPhase::Unknown(_)) =
        repo.status.as_ref().and_then(|s| s.phase.as_ref())
    {
        io::warn_unreadable_phase("Repository", &namespace, &name, p.label());
    }

    // §14(e): a suspended Repository skips connect/bootstrap AND maintenance
    // projection entirely — a declarative pause. Surface it via a condition and back
    // off long; nothing else runs.
    if repo.spec.suspend {
        let conds = repo
            .status
            .as_ref()
            .map(|s| s.conditions.clone())
            .unwrap_or_default();
        let conditions = io::set_ready(
            &conds,
            repo.meta().generation,
            io::ReadyOutcome::Reconciling,
            "Suspended",
            "Repository is suspended (spec.suspend); skipping connect and maintenance",
        );
        let current = serde_json::to_value(&repo.status).ok();
        io::patch_status_if_changed(
            &api,
            &name,
            current.as_ref(),
            serde_json::json!({ "observedGeneration": repo.meta().generation, "conditions": conditions }),
        )
        .await?;
        return Ok(Action::requeue(Duration::from_secs(300)));
    }

    // #435: say something about an `allow-reinitialize` annotation that will NOT
    // lead to a re-initialize — a mismatched value (ignored, fail-safe) or a valid
    // one on a healthy repository (a deliberate no-op). One call, ahead of the
    // backend match, so the mover path and the in-process bare path share it.
    io::publish_reinitialize_ack_diagnostics(
        ctx,
        repo,
        "Repository",
        &name,
        Some(&namespace),
        repo.status.as_ref().and_then(|s| s.phase.as_ref()) == Some(&RepositoryPhase::Ready),
        repo.status.as_ref().and_then(|s| s.unique_id.as_deref()),
        reinit_ack_raw(repo),
        &health::reinit_ack_arming(
            repo.status
                .as_ref()
                .map(|s| s.conditions.as_slice())
                .unwrap_or_default(),
        ),
    )
    .await;

    // The optional kopia web-UI server runs regardless of backend (the server pod
    // connects to the repository itself), so reconcile it before the backend match
    // below — whose object-store/volume branches return early — to ensure it is
    // applied/migrated/torn down on every (non-suspended) reconcile.
    reconcile_repository_server(ctx, repo, &namespace, &name).await?;

    // The controller may run kopia in-process for the FILESYSTEM backend only
    // (ADR §5.4 permits short idempotent ops; a *bare-path* filesystem repo is
    // reachable from the controller's own filesystem via a hostPath/shared mount,
    // or in the e2e harness). A filesystem repo backed by a PVC or an inline NFS
    // export is NOT reachable in-process, so — like object stores — it bootstraps
    // in a short mover Job that mounts the repo volume.
    match &repo.spec.backend {
        // Volume-backed filesystem repos (PVC / inline NFS) and every object store
        // bootstrap via the mover Job. `filesystem_repo_mount_source` returns the
        // volume to mount (None for object stores → no extra volume).
        Backend::Filesystem(fs) if fs.volume.is_some() => {
            return bootstrap_via_mover(
                ctx,
                repo,
                &namespace,
                &name,
                &repo_uid,
                &api,
                &repo.spec.backend,
            )
            .await;
        }
        Backend::Filesystem(fs) => {
            // Read the password Secret up front (one cheap GET). We need it to connect
            // anyway, and its `resourceVersion` drives the hard-stop below: a credential
            // fix after a terminal failure does NOT bump `metadata.generation`, so the
            // gate must also key on the Secret revision.
            let creds = io::repo_credentials(&repo.spec.encryption);
            let (password, cred_version) =
                io::read_repo_credential(&ctx.client, &namespace, &creds).await?;

            // Hard-stop: if we already terminally failed to connect for THIS spec
            // generation AND the password Secret is unchanged since, don't re-hit the
            // backend. A non-retryable failure (e.g. PermissionDenied on the NFS export,
            // or a wrong password) cannot succeed until an input changes — the CR spec
            // (bumps `generation`) or the password Secret (bumps its `resourceVersion`,
            // re-triggered by the Secret watch in `lib.rs`). The 30 min heartbeat keeps
            // us resilient to a watch desync without spamming the backend or the logs.
            //
            // #435 adds a third opener: a live, VALID `allow-reinitialize` ack on a
            // repository that is not currently `Ready`. Applying an annotation bumps
            // neither input above, so without this the user's deliberate re-initialize
            // would sit behind the 30-minute heartbeat.
            let pinned_unique_id = repo.status.as_ref().and_then(|s| s.unique_id.as_deref());
            let create_gate = health::create_gate(
                kopiur_api::common::create_enabled(repo.spec.create.as_ref()),
                pinned_unique_id,
                reinit_ack_raw(repo),
            );
            // Two locks on the ack (`health::reinit_requested`): the phase — on a
            // healthy repository a standing ack must be a complete no-op, never a
            // nudge that re-opens the backend on every reconcile and (review C1)
            // never a create permission — and the parked VERDICT: the ack acts only
            // once kopiur has itself observed "backend reachable, repository absent"
            // for this pin (wave 2, finding 1a), so an ack left in Git cannot
            // re-initialize over a later unbound mount or a recreated empty path.
            let phase_is_ready = repo.status.as_ref().and_then(|s| s.phase.as_ref())
                == Some(&RepositoryPhase::Ready);
            let arming = health::reinit_ack_arming(
                repo.status
                    .as_ref()
                    .map(|s| s.conditions.as_slice())
                    .unwrap_or_default(),
            );
            let reinit_requested = health::reinit_requested(
                phase_is_ready,
                valid_reinit_ack(create_gate, pinned_unique_id).is_some(),
                &arming,
            );
            // Create permission is the PHASE-GATED decision, never the raw gate.
            let effective_create = health::effective_create(create_gate, reinit_requested);
            if io::terminal_gate_holds(
                repo.status.as_ref().and_then(|s| s.phase.as_ref()),
                repo.status.as_ref().and_then(|s| s.observed_generation),
                repo.metadata.generation,
                repo.status
                    .as_ref()
                    .and_then(|s| s.resolved_credential_version.as_deref()),
                &cred_version,
                reinit_requested,
            ) {
                return Ok(Action::requeue(TERMINAL_HEARTBEAT));
            }

            let client = ctx.kopia.build([("KOPIA_PASSWORD".to_string(), password)]);
            let spec = ConnectSpec::Filesystem {
                path: fs.path.clone().into(),
            };

            // Idempotent connect; create on first use when enabled AND the
            // failure does not indicate an existing repo (auth/locked) — the same
            // safe gate the bootstrap mover applies (never recreate over data).
            // `created` tracks whether THIS reconcile is the one that created the
            // repo (mirrors the mover's own `created` flag, `crates/mover/src/
            // main.rs`) — the maintenance-owner stamp below needs the real
            // distinction, not a hardcoded assumption.
            let mut created = false;
            if let Err(e) = client
                .repository_connect(&spec, kopiur_kopia::CacheTuning::default())
                .await
            {
                // Part A: never auto-create over a once-`Ready` repository (pinned
                // `uniqueId`). A wiped/unreachable backend must surface as a failure,
                // never a silent fresh empty repo — re-create is a deliberate action.
                // Try create-then-connect when enabled and the failure isn't
                // "repo already there" (auth/locked); otherwise the connect error
                // is terminal. A terminal failure (connect OR a failed create)
                // surfaces Failed + an actionable Event (e.g. filesystem "Access
                // Denied") rather than an invisible reconcile error with no status.
                // Create-time-fixed format knobs (encryption/splitter/hash/ECC),
                // resolved from spec.create and honored only on actual create
                // (ADR-0005 §13(a)). Immutable post-create (§7).
                let create_opts = kopiur_mover::workspec::CreateOptionsSpec::from_create(
                    repo.spec.create.as_ref(),
                )
                .to_kopia();
                // The same typed grant + proven-empty check the mover applies
                // (wave 2, finding 1b): an acked create needs kopia's "repository
                // not initialized" on stderr, or a missing mount reported as a
                // plain `NotFound` would be created over and re-pinned.
                let uninitialized = e
                    .stderr_tail()
                    .is_some_and(kopiur_kopia::notfound_is_uninitialized);
                let outcome = if kopiur_mover::bootstrap::should_attempt_create(
                    effective_create.grant(),
                    e.class(),
                    uninitialized,
                ) {
                    match client
                        .repository_create(
                            &spec,
                            kopiur_kopia::CacheTuning::default(),
                            &create_opts,
                        )
                        .await
                    {
                        Ok(_) => {
                            created = true;
                            client
                                .repository_connect(&spec, kopiur_kopia::CacheTuning::default())
                                .await
                        }
                        Err(ce) => Err(ce),
                    }
                } else {
                    Err(e)
                };
                if let Err(e) = outcome {
                    let class = e.class();
                    let retryable = class.is_retryable();
                    // #435: a wiped backend under a pinned `uniqueId` gets the
                    // re-initialize hint, not a bare `NotFound`. Routed through the
                    // SAME `BootstrapFailure` the mover path uses, so the
                    // reason/message/event trio has exactly one producer.
                    let reinit_block = health::inprocess_reinitialize_block(
                        effective_create.block,
                        &e,
                        "Repository",
                        &name,
                        Some(&namespace),
                        pinned_unique_id,
                    );
                    // Reserve `Failed` (terminal, gated) for non-retryable classes;
                    // a retryable backend blip is `Degraded` and keeps retrying on
                    // the 30 s transient cadence. (`NotFound` is never retryable, so
                    // a reinitialize block always lands terminal.)
                    let phase = if retryable { "Degraded" } else { "Failed" };
                    let phase_enum = if retryable {
                        RepositoryPhase::Degraded
                    } else {
                        RepositoryPhase::Failed
                    };
                    let (reason, message) = match reinit_block.as_ref() {
                        Some(failure) => (failure.reason(), failure.condition_message()),
                        None => (class.as_str(), class.summary().to_string()),
                    };
                    // Stable, volatile-free condition message — the full stderr (with
                    // its per-attempt temp filename) goes to the Event only, so the
                    // persisted status is byte-identical across repeated failures and
                    // the guarded write below becomes a true no-op.
                    let conditions = bootstrap_condition(repo, false, reason, &message);
                    // kstatus conditions so Flux sees a retryable connect as
                    // Reconciling and a terminal one as Stalled, never a frozen
                    // Ready/Suspended (issue #245).
                    let conditions = io::set_ready(
                        &conditions,
                        repo.metadata.generation,
                        io::ready_outcome_for_phase(&phase_enum),
                        reason,
                        &message,
                    );
                    let current = serde_json::to_value(&repo.status).ok();
                    let wrote = io::patch_status_if_changed(
                        &api,
                        &name,
                        current.as_ref(),
                        serde_json::json!({
                            "phase": phase,
                            "backend": "Filesystem",
                            "observedGeneration": repo.metadata.generation,
                            // Pin the Secret revision we just failed with, so a later
                            // content fix (same generation) reopens the hard-stop gate.
                            "resolvedCredentialVersion": cred_version,
                            "conditions": conditions,
                        }),
                    )
                    .await?;
                    // Fire the Warning Event only on a real transition (not on every
                    // requeue) — it carries the full stderr for `kubectl describe`.
                    if wrote {
                        match reinit_block.as_ref() {
                            Some(failure) => {
                                failure.publish(ctx, &io::event_ref(repo), &name).await
                            }
                            None => {
                                io::publish_backend_failure(
                                    ctx,
                                    &io::event_ref(repo),
                                    &name,
                                    class,
                                    &e.to_string(),
                                )
                                .await
                            }
                        }
                    }
                    return if retryable {
                        // Transient: surface as an Err so error_policy requeues at
                        // the 30 s cadence and we keep trying.
                        Err(Error::Kopia(e))
                    } else {
                        // Terminal: status is written; stop. The gate above makes
                        // subsequent wakes no-ops until the spec changes.
                        Ok(Action::requeue(TERMINAL_HEARTBEAT))
                    };
                }
            }

            // Status: phase/uniqueId/backend/resolvedCredentialVersion.
            let status = client.repository_status().await?;

            // Stamp/self-heal the maintenance owner on this in-process (bare-path
            // filesystem) path, mirroring the mover's bootstrap stamp/self-heal
            // exactly (`crates/mover/src/main.rs`) — including the create-vs-connect
            // split: a repository THIS reconcile just created stamps the desired
            // owner unconditionally (kopia recorded the controller pod's ephemeral
            // identity as owner, and nothing recognizes it yet, so there is no
            // staleness check to apply); a connect-to-existing repository instead
            // goes through the shared `maintenance_restamp_target` decision against
            // its recorded owner. M6 regression fixed here: this used to hardcode
            // `created: false` into `maintenance_restamp_target` even right after an
            // in-process create, so a freshly-created bare-path Repository with
            // `identityDefaults.cluster` set recorded the ephemeral pod identity as
            // owner and `RestampPolicy::OwnFormatsOnly` (required once `cluster` is
            // set) refused to ever restamp it (not empty, not a recognized alias) —
            // the managed Maintenance's `takeoverPolicy: Never` then yielded
            // forever. `maintenance set --owner` is NOT owner-gated, so re-stamping
            // is always safe once we decide to do it.
            //
            // Gated (via `bootstrap_maintenance_owner_plan` returning `None`)
            // exactly like the mover work specs: never for a ReadOnly repo (a
            // consumer must not clobber the primary's owner), a deliberate
            // `spec.maintenance.enabled: false`, or a repository an
            // externally-authored Maintenance already covers. Best-effort —
            // never fail the reconcile over it.
            {
                let cluster = repo
                    .spec
                    .identity_defaults
                    .as_ref()
                    .and_then(|d| d.cluster.as_deref())
                    .filter(|c| !c.is_empty());
                let maintenance_enabled = repo.spec.maintenance.as_ref().is_none_or(|m| m.enabled);
                let foreign_maintenance = io::maintenance_covered_by_foreign(
                    ctx,
                    RepositoryKind::Repository,
                    "Repository",
                    &name,
                    Some(&namespace),
                );
                let suppress =
                    !repo.spec.mode.allows_writes() || !maintenance_enabled || foreign_maintenance;
                let (desired, policy, aliases) = io::bootstrap_maintenance_owner_plan(
                    RepositoryKind::Repository,
                    &namespace,
                    &name,
                    cluster,
                    suppress,
                );
                if let Some(owner) = io::in_process_create_owner_target(created, desired.as_deref())
                {
                    // Unconditional stamp on a repository THIS reconcile created —
                    // see the block comment above.
                    match client.maintenance_set_owner(owner).await {
                        Ok(()) => {
                            tracing::info!(%owner, "recorded maintenance owner on new filesystem repository")
                        }
                        Err(e) => {
                            tracing::warn!(%owner, class = %e.class(), "could not record maintenance owner on new repository; maintenance may need takeoverPolicy=Force once")
                        }
                    }
                } else if let Some(desired) = desired.as_deref() {
                    match client.maintenance_info().await {
                        Ok(info) => {
                            // `created` is `false` here (the `if` above already
                            // handled the create case) — a genuine connect-to-existing
                            // self-heal pass. `seeded` is `false` too: a bare-path
                            // filesystem repository can never be seeded (admission
                            // refuses `spec.seed` on one — seeding runs in the mover,
                            // and a bare path is controller-only).
                            if let Some(owner) = kopiur_mover::workspec::maintenance_restamp_target(
                                false,
                                false,
                                Some(desired),
                                policy,
                                &aliases,
                                &info.owner,
                            ) {
                                match client.maintenance_set_owner(owner).await {
                                    Ok(()) => {
                                        tracing::info!(%owner, stale = %info.owner, "re-stamped maintenance owner on filesystem repository")
                                    }
                                    Err(e) => {
                                        tracing::warn!(%owner, class = %e.class(), "could not re-stamp maintenance owner; maintenance may need takeoverPolicy=Force once")
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            tracing::warn!(class = %e.class(), "could not read maintenance owner to self-heal; continuing")
                        }
                    }
                }
            }

            // Index-blob health (ADR-0005 §13): count the index blobs (best-effort)
            // and fold the IndexBlobHealth condition into the conditions we pass on
            // to `ensure_maintenance` (a status patch replaces the whole conditions
            // array, so there must be a single source of truth). The Warning event
            // fires only on the transition into unhealthy.
            let index_blob_count = match client.index_blob_count().await {
                Ok(n) => Some(n),
                Err(e) => {
                    tracing::warn!(class = %e.class(), "could not read index blob count; skipping index-blob health");
                    None
                }
            };
            let mut conditions = repo
                .status
                .as_ref()
                .map(|s| s.conditions.clone())
                .unwrap_or_default();
            let mut index_blob_event = None;
            let mut status_patch = serde_json::json!({
                "phase": "Ready",
                "backend": "Filesystem",
                "uniqueId": status.unique_id_hex,
                "observedGeneration": repo.metadata.generation,
                "resolvedCredentialVersion": cred_version,
            });
            if let Some(count) = index_blob_count {
                let threshold = resolve_index_blob_warn_threshold(repo.spec.health.as_ref());
                let upd = health::reconcile_index_blob_health(
                    &conditions,
                    count,
                    threshold,
                    repo.metadata.generation,
                );
                conditions = upd.conditions;
                index_blob_event = upd.event;
                status_patch["conditions"] = serde_json::to_value(&conditions).unwrap_or_default();
                // Stamp WHEN the count was observed, so a post-maintenance
                // recount can be compared against it (#458). Via
                // `index_blob_count_stamp`, because this arm re-counts on every
                // reconcile and minting a fresh `now` each time would make the
                // status always-changed and this reconcile a hot loop.
                let prior = health::prior_index_blob_observation(
                    repo.status.as_ref().and_then(|s| s.storage_stats.as_ref()),
                );
                status_patch["storageStats"] = serde_json::json!({
                    "indexBlobCount": count,
                    "indexBlobCountAt": health::index_blob_count_stamp(
                        prior.map(|(c, _)| c),
                        prior.and_then(|(_, at)| at),
                        count,
                        &chrono::Utc::now().to_rfc3339(),
                    ),
                });
            }
            // Record a `Snapshot`'s reverify nudge as honored. Unlike the mover
            // bootstrap path, this in-process arm re-probes on every reconcile (the
            // connect above) and the annotation patch already retriggered us — so the
            // re-probe is implicit. We only stamp `lastReverifyAt` so the once-honored
            // token is observable in status and consistent with the mover path.
            let reverify_token = repo
                .metadata
                .annotations
                .as_ref()
                .and_then(|a| a.get(crate::consts::REVERIFY_REQUESTED_ANNOTATION))
                .map(String::as_str);
            if let Some(token) = reverify_token
                && repo
                    .status
                    .as_ref()
                    .and_then(|s| s.last_reverify_at.as_deref())
                    != Some(token)
            {
                status_patch["lastReverifyAt"] = serde_json::Value::String(token.to_string());
            }
            // Non-blocking MassDeletionHeld condition from the live Snapshot store
            // (mirrors IndexBlobHealth), folded into the same conditions array.
            let conditions = fold_mass_deletion(ctx, repo, &conditions).await;
            // Always publish the kstatus Ready conditions for the healthy bare-path
            // repo (issue #245), layered on any conditions built above — even when
            // no index-blob count was read, so a resume clears the suspend branch's
            // stale Ready/Reconciling/Suspended entries and Flux `wait: true` passes.
            let conditions = io::set_ready(
                &conditions,
                repo.metadata.generation,
                io::ready_outcome_for_phase(&RepositoryPhase::Ready),
                "Connected",
                "connected to the existing repository",
            );
            status_patch["conditions"] = serde_json::to_value(&conditions).unwrap_or_default();
            let current = serde_json::to_value(&repo.status).ok();
            io::patch_status_if_changed(&api, &name, current.as_ref(), status_patch).await?;
            if let Some(w) = index_blob_event {
                io::publish_warning_event(ctx, repo, w.reason, w.action, &w.message).await;
            }

            // Catalog scan on the `catalog.refreshInterval` cadence — or
            // immediately on a spec change (`scan_due`'s generation arm: a
            // `catalog.retain` edit must expire rows NOW, not at the next timed
            // refresh): a bare-path filesystem repo re-lists in-process (cheap),
            // materializing/expiring discovered Snapshots per `catalog.retain`.
            // Gating the scan also gates the `lastRefreshAt` write, so a Ready
            // repo's status is byte-stable between refreshes (no self-triggered
            // reconcile hot-loop).
            let interval = CatalogBounds::effective_refresh_interval(repo.spec.catalog.as_ref());
            let scan_outcome = if catalog::scan_due(
                repo.metadata.generation,
                repo.status.as_ref().and_then(|s| s.observed_generation),
                last_refresh_at(repo),
                interval,
                CatalogBounds::periodic_refresh_enabled(repo.spec.catalog.as_ref()),
                scan_requested_token(repo),
                scan_requested_honored(repo),
                chrono::Utc::now(),
            ) {
                match client.snapshot_list(None).await {
                    Ok(listing) => {
                        let total = listing.len() as i64;
                        run_catalog_scan(
                            ctx,
                            repo,
                            &namespace,
                            &name,
                            &repo_uid,
                            &listing,
                            total,
                            &catalog::ListingCoverage::Complete,
                            0,
                            None,
                        )
                        .await
                    }
                    Err(e) => {
                        // A failed listing spends the generation arm too; ask
                        // for a retry exactly as a failed scan does.
                        catalog::request_rescan_after_failed_scan(
                            ctx,
                            &repository_ref(repo),
                            scan_requested_token(repo),
                            scan_requested_honored(repo),
                        )
                        .await;
                        Err(e.into())
                    }
                }
            } else {
                Ok(())
            };

            // Now that the repo is Ready, ensure its managed Maintenance exists
            // (default-on) and surface the MaintenanceConfigured condition. Built
            // on the `conditions` we just patched (which include IndexBlobHealth),
            // NOT the stale cached object — both writes replace the whole array, so
            // re-reading would drop the condition we set above. A namespaced
            // Repository's Maintenance lives in the repo's namespace. ADR §3.7.
            // §11: a ReadOnly repository runs no maintenance (it serves restores
            // only). Skip the projection so no managed Maintenance is created.
            ensure_repo_maintenance(ctx, repo, &namespace, &name, &api, &conditions).await;
            // Surfaced only now, so a failed scan (e.g. `CatalogExpiryIncomplete`
            // while reclaiming a large post-#476 backlog) doesn't also block the
            // maintenance projection — the same order as the mover path.
            scan_outcome?;
        }
        other => {
            // Object-store backends run connect/create/status/catalog in a
            // short-lived mover Job (ADR §5.4): the controller cannot reach the
            // store in-process. The Job writes its result into the work-spec
            // ConfigMap; the controller (sole writer of the Repository status)
            // reads it back to set phase/uniqueId and materialize the catalog.
            return bootstrap_via_mover(ctx, repo, &namespace, &name, &repo_uid, &api, other).await;
        }
    }

    Ok(Action::requeue(catalog::reconcile_interval(
        repo.spec.catalog.as_ref(),
    )))
}

/// Apply / migrate / tear down the optional kopia web-UI server for a `Repository`.
/// The server objects live in the Repository's own namespace and are owned by it
/// (owner-ref GC reaps them on deletion).
async fn reconcile_repository_server(
    ctx: &Context,
    repo: &Repository,
    namespace: &str,
    name: &str,
) -> Result<()> {
    use crate::server::{ServerReconcileCtx, reconcile_server, server_status_json};

    let desired_ns = repo.spec.server.as_ref().map(|_| namespace.to_string());
    let observed_ns = repo
        .status
        .as_ref()
        .and_then(|s| s.server.as_ref())
        .and_then(|sv| sv.namespace.clone());
    let owner = Some(io::owner_ref_for(repo, "Repository")?);

    let rc = ServerReconcileCtx {
        client: &ctx.client,
        instance: name,
        backend: &repo.spec.backend,
        encryption: &repo.spec.encryption,
        server: repo.spec.server.as_ref(),
        read_only_mode: !repo.spec.mode.allows_writes(),
        target_namespace: desired_ns,
        observed_namespace: observed_ns,
        owner,
        extra_labels: Default::default(),
        repo_namespace: Some(namespace.to_string()),
        operator_namespace: ctx.operator_namespace.clone(),
        is_cluster: false,
        image: &ctx.mover_image,
        image_pull_policy: ctx.mover_pull_policy(),
        image_pull_secrets: &ctx.mover_image_pull_secrets,
        service_account: ctx.mover_service_account.as_deref(),
    };

    let outcome = reconcile_server(&rc).await?;
    if let Some(status) = server_status_json(&outcome) {
        let api: Api<Repository> = Api::namespaced(ctx.client.clone(), namespace);
        io::patch_status(&api, name, status).await?;
    }
    Ok(())
}

/// `status.catalog.lastRefreshAt` from the cached object (the refresh-due gate).
fn last_refresh_at(repo: &Repository) -> Option<&str> {
    repo.status
        .as_ref()
        .and_then(|s| s.catalog.as_ref())
        .and_then(|c| c.last_refresh_at.as_deref())
}

/// The live `catalog-scan-requested-at` annotation value (opaque token; the
/// writer is the policy reconciler, M6). `None` when never requested.
fn scan_requested_token(repo: &Repository) -> Option<&str> {
    repo.metadata
        .annotations
        .as_ref()
        .and_then(|a| a.get(crate::consts::CATALOG_SCAN_REQUESTED_ANNOTATION))
        .map(String::as_str)
}

/// `status.catalog.scanRequestHonored` from the cached object — the token last
/// retired by a completed scan (equality-compared against the live annotation).
fn scan_requested_honored(repo: &Repository) -> Option<&str> {
    repo.status
        .as_ref()
        .and_then(|s| s.catalog.as_ref())
        .and_then(|c| c.scan_request_honored.as_deref())
}

/// `status.catalog.scanRequestAttemptAt` from the cached object — rate-limits
/// how often a pending token may (re-)launch a bootstrap/scan attempt.
fn scan_requested_attempt_at(repo: &Repository) -> Option<&str> {
    repo.status
        .as_ref()
        .and_then(|s| s.catalog.as_ref())
        .and_then(|c| c.scan_request_attempt_at.as_deref())
}

/// The `Repository`'s currently-observed status conditions (empty when it has no status).
fn repo_conditions(
    repo: &Repository,
) -> Vec<k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition> {
    repo.status
        .as_ref()
        .map(|s| s.conditions.clone())
        .unwrap_or_default()
}

/// Park this `Repository` on a `spec.seed` source that is not usable yet
/// (#380): write `Seeded=False`/`WaitingForSeedSource` and re-check on the
/// structural cadence.
///
/// Built on a FRESH read of the conditions, not the watch-cached object: a
/// condition write replaces the whole array, and the cached copy can predate a
/// patch this same reconcile just made (the launch patch, the maintenance
/// fold). Guarded, so a repository sitting on a down source for a week writes
/// once and then stays byte-silent instead of hot-looping through its own
/// primary watch. The gate row is written FROM the registry
/// (`io::upsert_gate`), so the condition the CLI's doctor looks for and the one
/// stamped here cannot drift.
async fn park_on_seed_source(
    repo: &Repository,
    api: &Api<Repository>,
    name: &str,
    gate: &kopiur_api::gates::StructuralGate,
    message: &str,
) -> Result<Action> {
    let fresh = api.get_opt(name).await?;
    let conditions = fresh.as_ref().map(repo_conditions).unwrap_or_default();
    let conditions = io::upsert_gate(&conditions, gate, message, repo.metadata.generation);
    // kstatus: Reconciling, not Stalled — kopiur keeps re-checking and will seed
    // by itself the moment the source is usable, so a GitOps `wait` should hold
    // rather than fail.
    let conditions = io::set_ready(
        &conditions,
        repo.metadata.generation,
        io::ReadyOutcome::Reconciling,
        gate.reason,
        message,
    );
    let current = fresh
        .as_ref()
        .and_then(|f| serde_json::to_value(&f.status).ok());
    let wrote = io::patch_status_if_changed(
        api,
        name,
        current.as_ref(),
        // `Pending`, deliberately: the repository has been accepted and is
        // waiting on something outside itself. Not `Initializing` (nothing is
        // connecting), not `Degraded`/`Failed` (nothing has failed) — and the
        // phase must say SOMETHING, because the launch patch that would
        // otherwise set it is exactly what this park skips.
        serde_json::json!({ "phase": "Pending", "conditions": conditions }),
    )
    .await?;
    if wrote {
        // The reason, not a fixed sentence: this writer serves every park arm,
        // and only some of them are about the source being unusable.
        tracing::info!(
            repo = %name,
            reason = gate.reason,
            "spec.seed cannot run yet; deferring the bootstrap"
        );
    }
    Ok(Action::requeue(Duration::from_secs(15)))
}

/// Write the `Seeded=False`/`Seeding` progress condition while a seeding
/// bootstrap Job is in flight (#380). Same fresh-read + guarded-write
/// discipline as [`park_on_seed_source`], for the same reasons.
async fn write_seeding_condition(
    repo: &Repository,
    api: &Api<Repository>,
    name: &str,
) -> Result<()> {
    let Some(seed) = repo.spec.seed.as_ref() else {
        return Ok(());
    };
    let message = repo_seed::seeding_message(
        &seed.from.describe(),
        kopiur_api::seed::seed_active_deadline_seconds(seed),
    );
    let fresh = api.get_opt(name).await?;
    let conditions = fresh.as_ref().map(repo_conditions).unwrap_or_default();
    // Leave a RECORDED FAILURE standing rather than overwriting it with
    // `Seeding` on every relaunch. Each retry cycle would otherwise rewrite the
    // condition twice (`<class>` -> `Seeding` -> `<class>`), turning every
    // ~2-minute cycle into a fresh status transition — and the failure Event and
    // the `failed` metric are both gated on exactly that, so a dead seed source
    // would mint ~30 of each an hour instead of one per real change. It also
    // reports better: "the last attempt failed with X, and kopiur is retrying"
    // beats a bare "seeding".
    if repo_seed::seed_failure_recorded(&conditions) {
        return Ok(());
    }
    let conditions = io::upsert_gate(
        &conditions,
        &kopiur_api::gates::SEEDING_GATE,
        &message,
        repo.metadata.generation,
    );
    let current = fresh
        .as_ref()
        .and_then(|f| serde_json::to_value(&f.status).ok());
    io::patch_status_if_changed(
        api,
        name,
        current.as_ref(),
        serde_json::json!({ "conditions": conditions }),
    )
    .await?;
    Ok(())
}

/// This `Repository` as a [`RepositoryRef`], matching how consumers PIN it
/// (`pinned_repository_ref`: own namespace populated), so the mass-deletion
/// condition's `repo_key` lines up with the deletion path's per-repo count.
fn repository_ref(repo: &Repository) -> RepositoryRef {
    RepositoryRef {
        kind: RepositoryKind::Repository,
        name: repo.name_any(),
        namespace: repo.namespace(),
    }
}

/// The raw `allow-mass-deletion` annotation value on this `Repository`, if any.
fn mass_deletion_ack_raw(repo: &Repository) -> Option<&str> {
    repo.metadata
        .annotations
        .as_ref()?
        .get(crate::consts::ALLOW_MASS_DELETION_ANNOTATION)
        .map(String::as_str)
}

/// The raw `allow-reinitialize` annotation value on this `Repository`, if any
/// (issue #435). Validity — it must equal the pinned `status.uniqueId` — is
/// decided by [`health::create_gate`], never here.
pub(crate) fn reinit_ack_raw(repo: &Repository) -> Option<&str> {
    repo.metadata
        .annotations
        .as_ref()?
        .get(crate::consts::ALLOW_REINITIALIZE_ANNOTATION)
        .map(String::as_str)
}

/// Fold the non-blocking `MassDeletionHeld` condition into `conditions` from the
/// live Snapshot store (ADR-0005 §6; delegates to the shared
/// [`crate::snapshot::repo_mass_deletion_conditions`]). Returns `conditions`
/// unchanged when the store is unset/unsynced.
async fn fold_mass_deletion(
    ctx: &Context,
    repo: &Repository,
    conditions: &[k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition],
) -> Vec<k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition> {
    crate::snapshot::repo_mass_deletion_conditions(
        ctx,
        &repository_ref(repo),
        mass_deletion_ack_raw(repo),
        repo.spec.deletion_protection.as_ref(),
        repo.spec.on_namespace_delete,
        conditions,
        repo.metadata.generation,
    )
    .await
}

/// Project this `Repository`'s `spec.maintenance` into its managed `Maintenance` CR and
/// refresh the `MaintenanceConfigured` condition (ADR §3.7; §11: a ReadOnly repository
/// serves restores only and runs no maintenance).
///
/// `conditions` is the set to build on — the freshly patched one on the bootstrap finalize
/// path (a status patch replaces the whole array, so re-reading the cached object there
/// would drop conditions written moments earlier), or the cached status elsewhere.
///
/// The cluster-repo twin (`cluster_repository::ensure_cluster_maintenance`) carries the
/// full rationale for calling this on the steady-state pass as well (#231).
async fn ensure_repo_maintenance(
    ctx: &Context,
    repo: &Repository,
    namespace: &str,
    name: &str,
    api: &Api<Repository>,
    conditions: &[k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition],
) {
    if !repo.spec.mode.allows_writes() {
        return;
    }
    let cluster = repo
        .spec
        .identity_defaults
        .as_ref()
        .and_then(|d| d.cluster.as_deref());
    io::ensure_maintenance(
        ctx,
        api,
        repo,
        &io::event_ref(repo),
        RepositoryKind::Repository,
        "Repository",
        namespace,
        Some(namespace),
        Some(namespace),
        name,
        repo.spec.maintenance.as_ref(),
        cluster,
        conditions,
        repo.metadata.generation,
    )
    .await;
}

/// Drive the mover-Job bootstrap state machine: launch the Job, then on each
/// reconcile reflect its progress (`Initializing` → `Ready`/`Failed`), reading the
/// result the mover wrote into the work-spec ConfigMap. Used for object stores AND
/// for volume-backed filesystem repos (PVC / inline NFS) — neither is reachable
/// from the controller in-process. A filesystem backend's repo volume is mounted
/// read-write so the mover can create/connect the repository.
#[allow(clippy::too_many_arguments)]
async fn bootstrap_via_mover(
    ctx: &Context,
    repo: &Repository,
    namespace: &str,
    name: &str,
    repo_uid: &str,
    api: &Api<Repository>,
    backend: &Backend,
) -> Result<Action> {
    // "discovery" (not "bootstrap"): the FIRST run does bootstrap the
    // repository, but every later run of this Job is a catalog re-scan — the
    // name follows the recurring purpose users actually see. Resolved against a
    // pre-#547 uncapped name still in flight, so an upgrade never double-launches.
    let job_name = io::discovery_job_name_in_use(&ctx.client, namespace, name).await?;
    let job_api: Api<Job> = Api::namespaced(ctx.client.clone(), namespace);

    // Honor a `Snapshot`'s reverify nudge: force a re-probe (ORs into the
    // recycle/create gates below), stamping the token at create time as the loop guard.
    let reverify_token = repo
        .metadata
        .annotations
        .as_ref()
        .and_then(|a| a.get(crate::consts::REVERIFY_REQUESTED_ANNOTATION))
        .map(String::as_str);
    let reverify = catalog::reverify_due(
        reverify_token,
        repo.status
            .as_ref()
            .and_then(|s| s.last_reverify_at.as_deref()),
        repo.status.as_ref().and_then(|s| s.phase.as_ref()) == Some(&RepositoryPhase::Ready),
    );

    // Backend health probe (`spec.health.probe`, default-on). A repo that has
    // reached `Ready` carries a pinned `uniqueId`; a probe re-runs the bootstrap as
    // a pure connect (Part A forces `auto_create=false`), and the result is
    // interpreted as a probe: the outcome surfaces as the `BackendReachable`
    // condition, and what happens to the phase past `failureThreshold` is the
    // `onFailure` policy — `Alert` stays `Ready` (backups keep running); the
    // default `Degrade` opens the circuit breaker to `Degraded`, pausing
    // backups/maintenance/replication until a connect succeeds (see
    // `finalize_probe_failure`).
    let bootstrapped_before = repo
        .status
        .as_ref()
        .and_then(|s| s.unique_id.as_deref())
        .is_some();
    // #380: `spec.seed` is armed ONLY while this repository has never been
    // initialized (`status.uniqueId` unset) — so every routine connect, every
    // health probe and every catalog re-scan of a live repository carries no
    // seed and keeps its 120s deadline. `resume` comes from the durable
    // seed-attempt marker and nothing else: a repository with no marker is an
    // ordinary ADOPTION of a backend somebody else initialized, and must keep
    // the no-clobber `AlreadyInitialized` no-op.
    let prior_phase = repo.status.as_ref().and_then(|s| s.phase.as_ref());
    let already_ready = prior_phase == Some(&RepositoryPhase::Ready);
    // #435, computed once per pass because a re-initialize ack is the THIRD kind
    // of new input (spec edit, credential edit, ack) and, unlike the other two,
    // changes no field the reconciler already watches for staleness: annotating
    // bumps neither `metadata.generation` nor the Secret's `resourceVersion`.
    let pinned_unique_id = repo.status.as_ref().and_then(|s| s.unique_id.as_deref());
    let create_gate = health::create_gate(
        kopiur_api::common::create_enabled(repo.spec.create.as_ref()),
        pinned_unique_id,
        reinit_ack_raw(repo),
    );
    // The VALID ack: stamped on any Job this pass launches, and compared against
    // the stamp on a Job it finds (`stale_bootstrap_job`).
    let launch_reinit_ack = valid_reinit_ack(create_gate, pinned_unique_id);
    // "The human asked for a deliberate re-initialize, and this repository is not
    // currently healthy." The `phase != Ready` half is load-bearing: on a Ready
    // repository a standing ack must be a complete no-op, never a nudge that
    // converts the gentle health probe into a strict bootstrap — which would flip
    // the phase and bypass the "a probe NEVER rebinds identity" guard.
    //
    // Deliberately NOT ANDed into `probe_run`/`probe_style_launch` below: both are
    // already false off-`Ready`, so the ack'd launch is naturally strict
    // (`probe_only = false`), which is what makes `finalize_bootstrap` pin the
    // NEW `result.unique_id` instead of keeping the old one.
    //
    // Wave 2, finding 1a — the second lock: the ack acts only while the parked
    // verdict is the wiped-repository one (`RepositoryReinitializeBlocked`, or
    // the breaker's `RepositoryVanished`). `launch_reinit_ack` itself stays
    // verdict-blind on purpose: it is the Job STAMP `stale_bootstrap_job`
    // compares, and must keep matching a running acked Job after its launch
    // rewrote the conditions.
    let arming = health::reinit_ack_arming(
        repo.status
            .as_ref()
            .map(|s| s.conditions.as_slice())
            .unwrap_or_default(),
    );
    let reinit_requested =
        health::reinit_requested(already_ready, launch_reinit_ack.is_some(), &arming);
    // Create permission is the PHASE-GATED decision, never the raw gate. Reading
    // it off `create_gate` was review C1: a `Ready` repository with a standing
    // valid ack shipped `auto_create: true` on its ordinary probe, and a probe is
    // a full bootstrap in the mover (`probe_only` gates only the catalog listing),
    // so a wipe under that ack was silently re-created — and re-pinned the OLD id,
    // leaving the ack armed forever.
    let effective_create = health::effective_create(create_gate, reinit_requested);
    let create_enabled = effective_create.allowed;
    // #380 + #435: arm / resume / clear, decided together by one pure fn so the
    // ack'd-pass behavior is testable and cannot drift between the two kinds.
    let seed_plan = repo_seed::reinit_seed_plan(
        repo.spec.seed.as_ref(),
        pinned_unique_id,
        repo.status.as_ref().and_then(|s| s.seed.as_ref()),
        reinit_requested,
    );
    let seed_armed = seed_plan.armed;
    let seed_resume = seed_plan.resume;
    let probe_enabled =
        kopiur_api::repository::RepositoryHealthProbeSpec::enabled(repo.spec.health.as_ref());
    let probe_attempt_at = repo
        .status
        .as_ref()
        .and_then(|s| s.health.as_ref())
        .and_then(|h| h.probe_attempt_at.clone());
    // The effective bootstrap-Job deadline under escalation (#414): the spec
    // base, doubled per consecutive DEADLINE-killed attempt (status-derived).
    // Computed once, before the Job fetch, and used for BOTH the Job's
    // `activeDeadlineSeconds` and the probe-attempt window below — the streak
    // only grows between a launch and its poll, so the attempt window only
    // ever widens relative to the running Job's real deadline (never the
    // #273-class undercut).
    let bootstrap_deadline_secs = health::escalated_bootstrap_deadline(
        health::bootstrap_deadline_seconds(
            repo.spec
                .bootstrap
                .as_ref()
                .and_then(|b| b.failure_policy.as_ref())
                .and_then(|fp| fp.active_deadline_seconds),
        ),
        health::timeout_streak(
            repo.status
                .as_ref()
                .map(|s| s.conditions.as_slice())
                .unwrap_or(&[]),
            repo.status
                .as_ref()
                .and_then(|s| s.health.as_ref())
                .and_then(|h| h.consecutive_probe_failures)
                .unwrap_or(0),
        ),
    );
    let probe = health::probe_action(
        already_ready,
        bootstrapped_before,
        probe_enabled,
        repo.status
            .as_ref()
            .and_then(|s| s.health.as_ref())
            .and_then(|h| h.last_probe_at.as_deref()),
        probe_attempt_at.as_deref(),
        kopiur_api::repository::RepositoryHealthProbeSpec::effective_interval(
            repo.spec.health.as_ref(),
        ),
        health::probe_attempt_timeout(bootstrap_deadline_secs),
        chrono::Utc::now(),
    );
    let spec_changed =
        repo.metadata.generation != repo.status.as_ref().and_then(|s| s.observed_generation);
    // This finished Job IS the probe's own result (we launched it and stamped
    // `probeAttemptAt`): interpret it gently (the sensor path — `Ready` under Alert
    // or below the threshold, the breaker's `Degraded` past it) and consume it
    // exactly once (`finalize_bootstrap` deletes it). Keying on `awaits_result()`
    // rather than on `probe_enabled` alone is what stops a Job left behind by a
    // STRICT launch from being re-read as a probe — which used to fabricate
    // `lastHealthyAt` from a connect no probe requested and, worse, route a genuine
    // bootstrap failure into `finalize_probe_failure` (which writes `phase: Ready`
    // in its StayReady arm), silently resurrecting a terminally-`Failed` repository.
    // `!reverify`/`!spec_changed`: those are real re-bootstraps of new config and keep
    // the strict `Failed`-on-error semantics; they are never downgraded to an alert.
    let probe_run = probe.awaits_result() && !spec_changed && !reverify;
    // The LAUNCH-side twin of `probe_run`: this launch is a probe-style re-run, so
    // (a) don't flip the phase to `Initializing` (that would fail the
    // `repository_ready` gate and pause backups) and (b) stamp `probeAttemptAt` so the
    // result is recognised as a probe when it lands.
    let probe_style_launch =
        probe_enabled && bootstrapped_before && already_ready && !reverify && !spec_changed;

    if let Some(job) = job_api.get_opt(&job_name).await? {
        // A terminal Job launched for an OLDER generation is stale evidence:
        // its result describes a spec the user has since edited (e.g. fixing a
        // wrong credential ref on a terminally-`Failed` repository). Recycle it
        // immediately so the next pass launches a fresh bootstrap for the live
        // spec — without this, `bootstrap_recycle_due`'s `!phase_is_ready`
        // short-circuit re-reads the same failed result until the Job's TTL
        // (up to an hour of spurious `Failed`). Comparing the JOB's stamped
        // generation (not `observedGeneration`) is what keeps this
        // livelock-free: the replacement Job carries the current generation,
        // so its own result — success OR failure — is always consumed.
        if crate::snapshot::job_terminal_state(&job).is_some()
            && stale_bootstrap_job(
                job.metadata
                    .annotations
                    .as_ref()
                    .and_then(|a| a.get(crate::consts::BOOTSTRAP_GENERATION_ANNOTATION))
                    .map(String::as_str),
                repo.metadata.generation,
                job.metadata
                    .annotations
                    .as_ref()
                    .and_then(|a| a.get(crate::consts::BOOTSTRAP_REINIT_ACK_ANNOTATION))
                    .map(String::as_str),
                launch_reinit_ack,
            )
        {
            tracing::info!(
                repo = %name,
                stamped_ack = ?job
                    .metadata
                    .annotations
                    .as_ref()
                    .and_then(|a| a.get(crate::consts::BOOTSTRAP_REINIT_ACK_ANNOTATION)),
                live_ack = ?launch_reinit_ack,
                "replacing a stale finished bootstrap Job (older generation or new \
                 allow-reinitialize ack)"
            );
            io::delete_mover_run(&ctx.client, namespace, &job_name).await?;
            return Ok(Action::requeue(Duration::from_secs(5)));
        }
        return match io::mover_job_terminal(&job) {
            // Still running: surface progress and poll. A catalog-refresh
            // re-run of an already-Ready repo keeps its phase — flapping
            // Ready→Initializing every refresh would be pure status churn —
            // and a Degraded repo's strict retry keeps `Degraded` for the same
            // reason (`health::launch_phase`, audit 3d): the breaker retries on
            // a cycle, so Degraded↔Initializing flapping would break any
            // phase-keyed alert or gauge.
            None => {
                if !already_ready {
                    io::patch_status(
                        api,
                        name,
                        serde_json::json!({ "phase": health::launch_phase(prior_phase), "backend": backend.kind_str() }),
                    )
                    .await?;
                }
                // #380: a seeding Job in flight gets the `Seeded=False`/`Seeding`
                // progress condition, so anything reading this repository can say
                // "seeding" rather than "stuck at Pending" — a first seed copies a
                // whole repository and legitimately runs for hours. Its own guarded
                // write on a FRESH read (the patch above replaces nothing, but a
                // conditions write replaces the whole array, and the cached object
                // may predate the launch patch).
                if seed_armed {
                    write_seeding_condition(repo, api, name).await?;
                }
                Ok(Action::requeue(Duration::from_secs(15)))
            }
            // Complete or backoff-exhausted: read the structured result — unless
            // the result is stale (catalog refresh due, the spec changed, or a health
            // probe is due) since it was taken: then recycle the Job so the next
            // reconcile re-runs the bootstrap for a FRESH connect. `probe.launches()`
            // is essential — without it the first probe would re-read the lingering
            // first-bootstrap result and report healthy without ever re-connecting.
            // It is deliberately `launches()`, NOT "a probe is enabled": once we have
            // launched the probe's own Job, `probe_action` returns `AwaitingResult` and
            // this arm stands down so `finalize_bootstrap` can consume it. Recycling
            // then too is the #273 livelock — it destroys the very result that would
            // have stamped `lastProbeAt` and cleared the gate.
            Some(terminal) => {
                let interval =
                    CatalogBounds::effective_refresh_interval(repo.spec.catalog.as_ref());
                if reverify
                    || probe.launches()
                    || catalog::bootstrap_recycle_due(
                        already_ready,
                        repo.metadata.generation,
                        repo.status.as_ref().and_then(|s| s.observed_generation),
                        last_refresh_at(repo),
                        // The Job's completionTime: the timer arm may only
                        // recycle a result finalize has already consumed.
                        job.status
                            .as_ref()
                            .and_then(|s| s.completion_time.as_ref())
                            .map(|t| t.0.to_string())
                            .as_deref(),
                        interval,
                        CatalogBounds::periodic_refresh_enabled(repo.spec.catalog.as_ref()),
                        scan_requested_token(repo),
                        scan_requested_honored(repo),
                        scan_requested_attempt_at(repo),
                        kopiur_api::consts::DEFAULT_CATALOG_REFRESH_INTERVAL,
                        chrono::Utc::now(),
                    )
                {
                    tracing::debug!(repo = %name, "recycling finished bootstrap Job for a catalog refresh");
                    io::delete_mover_run(&ctx.client, namespace, &job_name).await?;
                    return Ok(Action::requeue(Duration::from_secs(5)));
                }
                // The deadline the Job actually ran with (exact even under
                // deadline escalation), for the deadline-kill classification's
                // condition message (#414).
                let job_deadline_secs = job
                    .spec
                    .as_ref()
                    .and_then(|s| s.active_deadline_seconds)
                    .unwrap_or_else(|| {
                        health::bootstrap_deadline_seconds(
                            repo.spec
                                .bootstrap
                                .as_ref()
                                .and_then(|b| b.failure_policy.as_ref())
                                .and_then(|fp| fp.active_deadline_seconds),
                        )
                    });
                // The Job's own completion time is when its index-blob count
                // was observed; fall back to now only if the apiserver recorded
                // none (#458).
                let index_blob_observed_at = job
                    .status
                    .as_ref()
                    .and_then(|s| s.completion_time.as_ref())
                    .map(|t| t.0.to_string())
                    .unwrap_or_else(|| chrono::Utc::now().to_rfc3339());
                finalize_bootstrap(
                    ctx,
                    repo,
                    namespace,
                    name,
                    repo_uid,
                    api,
                    backend,
                    &job_name,
                    terminal,
                    job_deadline_secs,
                    probe_run,
                    seed_armed,
                    &index_blob_observed_at,
                    io::bootstrap_job_credential_version(job.metadata.annotations.as_ref()),
                )
                .await
            }
        };
    }

    // No Job: it either never ran, or the kube TTL controller reaped the finished
    // one (`ttlSecondsAfterFinished`). An already-Ready repo only re-creates it
    // when a re-run is actually warranted (`bootstrap_create_due`: catalog refresh
    // due, or spec changed) — re-creating unconditionally would pin the refresh
    // cadence to the Job TTL instead of `catalog.refreshInterval`. Hoisted into a
    // variable because it also decides `probe_only` below (#414): a launch driven
    // by catalog work must run the full mover, never the cheap probe mode.
    let catalog_create_due = catalog::bootstrap_create_due(
        repo.status.as_ref().and_then(|s| s.phase.as_ref()) == Some(&RepositoryPhase::Ready),
        repo.metadata.generation,
        repo.status.as_ref().and_then(|s| s.observed_generation),
        last_refresh_at(repo),
        CatalogBounds::effective_refresh_interval(repo.spec.catalog.as_ref()),
        CatalogBounds::periodic_refresh_enabled(repo.spec.catalog.as_ref()),
        scan_requested_token(repo),
        scan_requested_honored(repo),
        scan_requested_attempt_at(repo),
        kopiur_api::consts::DEFAULT_CATALOG_REFRESH_INTERVAL,
        chrono::Utc::now(),
    );
    if !(reverify || probe.launches() || catalog_create_due) {
        // The STEADY STATE of a Ready mover-bootstrapped repo (`bootstrap_create_due` is
        // true for any non-Ready phase, so nothing pre-bootstrap reaches here). Re-evaluate
        // maintenance coverage before parking — otherwise this repo's `MaintenanceConfigured`
        // condition is only ever written at the tail of a bootstrap, and a value written
        // during a bootstrap race freezes forever (#231). Cheap + idempotent; the status
        // patch is skipped when nothing changed.
        //
        // Build on a FRESH read of the conditions, not the watch-cached object: a Maintenance
        // event can requeue us moments after the bootstrap finalize patched `Bootstrapped` /
        // `BackendReachable`, while the informer store still holds the pre-patch copy — and
        // the condition write below replaces the whole array, so a stale copy would silently
        // resurrect it and drop those conditions.
        let fresh = api.get_opt(name).await?;
        let conditions = fresh.as_ref().map(repo_conditions).unwrap_or_default();
        // Non-blocking MassDeletionHeld condition on the repo's steady-state
        // cadence (the ack-drain watch also lands here on an annotation edit).
        // Own guarded write, sourced from the FRESH conditions so it carries all
        // of them (no clobber) and is skipped when unchanged; ensure_maintenance
        // then builds on the folded array.
        let conditions = fold_mass_deletion(ctx, repo, &conditions).await;
        // Adopt a post-maintenance index-blob recount when it is fresher than
        // this repository's own bootstrap observation (#458). Without it the
        // `IndexBlobHealth` warning quotes a PRE-compaction count until the next
        // bootstrap Job happens to run — a day later on the catalog cadence — so
        // the repository reads "8000 index blobs, maintenance is not compacting
        // them" long after maintenance compacted it to a few hundred. Folded
        // into the SAME conditions array and the SAME guarded patch, because a
        // conditions write replaces the whole array. The Maintenance watch this
        // reconcile already has is what delivers the recount; nothing new is
        // needed to notice it.
        let fold = health::fold_index_blob_recount(
            conditions,
            fresh
                .as_ref()
                .and_then(|f| f.status.as_ref())
                .and_then(|s| s.storage_stats.as_ref()),
            io::observed_index_blobs(ctx, RepositoryKind::Repository, name, Some(namespace))
                .as_ref()
                .map(|(count, observed_at)| (*count, observed_at.as_str())),
            resolve_index_blob_warn_threshold(repo.spec.health.as_ref()),
            repo.metadata.generation,
        );
        let mut status_patch = fold.status_patch();
        // #798: a repository that became Ready through a mover Job launched
        // before the credential stamp existed records none. Backfill it here,
        // once, with the password Secret's current revision — in the SAME
        // guarded patch, on the FRESH status.
        let fresh_status = fresh.as_ref().and_then(|f| f.status.as_ref());
        if let Some(version) = io::credential_version_backfill(
            &ctx.client,
            io::CredentialRecord {
                phase: fresh_status.and_then(|s| s.phase.as_ref()),
                observed_generation: fresh_status.and_then(|s| s.observed_generation),
                generation: fresh.as_ref().and_then(|f| f.metadata.generation),
                recorded_version: fresh_status
                    .and_then(|s| s.resolved_credential_version.as_deref()),
            },
            namespace,
            &repo.spec.encryption.password_secret_ref.name,
        )
        .await
        {
            status_patch["resolvedCredentialVersion"] = serde_json::Value::String(version);
        }
        let conditions = fold.conditions;
        let current = fresh
            .as_ref()
            .and_then(|f| serde_json::to_value(&f.status).ok());
        io::patch_status_if_changed(api, name, current.as_ref(), status_patch).await?;
        if let Some(w) = fold.event {
            io::publish_warning_event(ctx, repo, w.reason, w.action, &w.message).await;
        }
        ensure_repo_maintenance(ctx, repo, namespace, name, api, &conditions).await;
        return Ok(Action::requeue(probe_aware_reconcile_interval(repo)));
    }

    // Breaker retry backoff (#345 M4): while `Degraded` with a recorded failure
    // streak, hold the strict-retry relaunch until the exponential backoff since
    // the last failed connect has elapsed. The finalize's own backoff requeue
    // cannot bound Job churn alone — its status patch (streak++) re-triggers
    // this reconciler through the primary watch immediately, and
    // `bootstrap_create_due` is unconditionally true for any non-Ready phase —
    // so this launch-side gate is what makes `strict_retry_backoff` real. A
    // spec change bypasses it: the user changed config (e.g. fixed the
    // endpoint) and expects an immediate retry.
    if !spec_changed
        && let Some(remaining) = health::strict_retry_holdoff(
            prior_phase == Some(&RepositoryPhase::Degraded),
            repo.status
                .as_ref()
                .and_then(|s| s.health.as_ref())
                .and_then(|h| h.consecutive_probe_failures)
                .unwrap_or(0),
            repo.status
                .as_ref()
                .and_then(|s| s.health.as_ref())
                .and_then(|h| h.last_probe_at.as_deref()),
            chrono::Utc::now(),
        )
    {
        return Ok(Action::requeue(remaining));
    }

    // Upgrade shim for the `{name}-bootstrap` → `{name}-discovery` rename: the
    // Job name is the lookup key, so a previous operator version's Job is
    // invisible to the match above. Reap it here — reached only when we are
    // about to create the renamed Job — and hold off creating the successor
    // until the legacy Job is fully GONE (foreground delete keeps it visible
    // while its pod terminates), so two movers never run against this
    // repository concurrently mid-upgrade. The scan-request attempt stamp only
    // lands with the successor's creation, so the pending token re-fires this
    // path after the requeue. (A finished old Job is TTL-reaped regardless;
    // this covers the in-flight one. Removable once no supported upgrade path
    // predates the rename.)
    if !io::legacy_bootstrap_cleared(
        &ctx.client,
        namespace,
        name,
        repo.metadata.uid.as_deref().unwrap_or_default(),
    )
    .await?
    {
        return Ok(Action::requeue(Duration::from_secs(5)));
    }

    // Whether we are about to launch a Job BECAUSE OF a pending scan-request
    // token (regardless of whatever else also fired the gate above) — used only
    // to stamp `scanRequestAttemptAt` below, the token arm's own rate limit. It
    // never gates anything else, so recomputing it here (rather than plumbing a
    // bool out of `bootstrap_create_due`) is simplest and stays pure.
    let token_driven_scan_request = catalog::scan_requested_due(
        scan_requested_token(repo),
        scan_requested_honored(repo),
        scan_requested_attempt_at(repo),
        kopiur_api::consts::DEFAULT_CATALOG_REFRESH_INTERVAL,
        chrono::Utc::now(),
    );

    // Build + apply the Job (ConfigMap carries the work spec; the result is
    // written back into the same ConfigMap under `result.json`).
    // Part A: the mover work spec only carries `auto_create` for a never-bootstrapped
    // repo. A once-`Ready` repo (pinned `uniqueId`) re-runs its bootstrap as a pure
    // connect probe — it can never silently recreate over a vanished backend, unless
    // the human acknowledged THIS pinned id (#435).
    let cluster = repo
        .spec
        .identity_defaults
        .as_ref()
        .and_then(|d| d.cluster.as_deref());
    let foreign = CatalogBounds::effective_foreign_snapshots(repo.spec.catalog.as_ref());
    // M6: bootstrap must not stamp/restamp a maintenance owner at all for a
    // ReadOnly repo (the clobber-the-primary's-owner bug this fixes), a
    // deliberate `spec.maintenance.enabled: false` opt-out, or a repository an
    // externally-authored Maintenance already covers (its own ownership.owner
    // has no relation to ours) — see `io::bootstrap_maintenance_owner_plan`.
    let read_only = !repo.spec.mode.allows_writes();
    let maintenance_enabled = repo.spec.maintenance.as_ref().is_none_or(|m| m.enabled);
    let foreign_maintenance = io::maintenance_covered_by_foreign(
        ctx,
        RepositoryKind::Repository,
        "Repository",
        name,
        Some(namespace),
    );
    // A namespaced Repository's `tls.caBundleRef` ConfigMap lives in the
    // repository's own namespace (see `io::resolve_backend_ca`).
    let ca_bundle_pem = io::resolve_backend_ca(
        &ctx.client,
        backend,
        Some(namespace),
        ctx.operator_namespace.as_deref(),
    )
    .await?;
    // #380: the seed-arming pass. Resolves the source (a migrate reference's
    // repository CR, a blob backend's CA bundle), its credentials and its
    // volume — or decides the seed cannot start yet and parks. Never reached
    // for a repository that has already bootstrapped: `seed_armed` is false
    // once `status.uniqueId` is pinned.
    let owner = io::owner_ref_for(repo, "Repository")?;
    let seed_ctx = repo_seed::SeedContext {
        job_ns: namespace,
        // A namespace-less `kind: Repository` seed reference resolves in this
        // repository's own namespace — the same rule its credential
        // `secretRef`s follow.
        source_default_ns: namespace,
        ca_referrer_ns: Some(namespace),
        name,
        owner: owner.clone(),
        kind: RepositoryKind::Repository,
        repo_backend: backend,
        repo_mode: repo.spec.mode,
        repo_create: repo.spec.create.as_ref(),
    };
    let armed = repo_seed::arm_seed(
        ctx,
        repo.spec.seed.as_ref(),
        seed_armed,
        seed_resume,
        &seed_ctx,
    )
    .await?;
    let seed = match armed {
        repo_seed::SeedArming::NotArmed => None,
        repo_seed::SeedArming::Park(park) => {
            return park_on_seed_source(repo, api, name, park.gate, &park.message).await;
        }
        repo_seed::SeedArming::Armed(armed) => Some(armed),
    };
    let mut work_spec = bootstrap_work_spec(
        backend,
        name,
        namespace,
        create_enabled,
        effective_create.block,
        pinned_unique_id.map(str::to_string),
        effective_create.via_reinit_ack,
        true,
        // Probe-only (#414): a probe-style launch with no catalog work due
        // skips the O(snapshots) listing. A scan-token/refresh/spec-driven
        // launch — even one that coincides with a due probe — runs in full.
        probe_style_launch && !catalog_create_due,
        repo.spec.create.as_ref(),
        repo_seed::seed_bootstrap_throttle(
            seed_armed,
            repo.spec.seed.as_ref(),
            repo.spec.mover_defaults.as_ref(),
        ),
        cluster,
        foreign,
        read_only,
        maintenance_enabled,
        foreign_maintenance,
        repo.spec.parameters.as_ref(),
        ca_bundle_pem,
        seed.as_ref().map(|s| s.op.clone()),
    );
    // #476 e2e hook: an internal annotation may SHRINK the catalog window.
    crate::repository::apply_catalog_window_override(&mut work_spec, repo.annotations());
    // Resolve the bootstrap Job's run identity in the Repository's namespace:
    // the user's workload-identity SA (preflighted + bound to the mover role),
    // or the minted mover SA + RoleBinding (ADR §4.12). A SEEDING bootstrap
    // touches TWO backends in one pod, so both are offered: a workload identity
    // on either names the ServiceAccount the pod runs as, and the FIRST backend
    // that names one wins.
    //
    // The pair is guaranteed to AGREE by the time we get here, by two different
    // enforcers. A BLOB seed is rejected at admission
    // (`validate_seed_blob_source` -> `validate_replication_auth`, which sees
    // the seed backend inline). A MIGRATE seed's source backend arrives via a
    // repository REFERENCE that admission cannot follow, so
    // `repo_seed::arm_migrate_seed` re-applies the same validator against the
    // RESOLVED source and parks on `Seeded=False`/`SeedSourceAuthConflict`
    // instead of launching — a disagreeing pair therefore never reaches this
    // line, rather than silently running as this repository's identity (#380).
    let identity_backends: Vec<&Backend> = match seed.as_ref() {
        Some(s) => vec![backend, &s.source_backend],
        None => vec![backend],
    };
    let mover_identity = io::ensure_mover_identity(
        &ctx.client,
        namespace,
        &identity_backends,
        ctx.mover_service_account.as_deref(),
        ctx.mover_role_kind.as_str(),
        &ctx.mover_clusterrole,
    )
    .await?;
    // Resolve the credential Secret(s) the bootstrap mover loads via envFrom:
    // verify the user-managed credential Secret is present. The bootstrap Job runs
    // in the Repository's own namespace, where its Secret already lives — so it
    // never needs projection (projection is a consumer-side opt-in on
    // SnapshotPolicy/Restore/Maintenance, not on the repository).
    let refs = io::mover_creds_secret_refs(backend, &repo.spec.encryption, Some(namespace));
    let creds_names: Vec<String> = refs.iter().map(|r| r.name.clone()).collect();
    // The password Secret's revision, read BEFORE the Job exists so it is never
    // newer than what the Job's pod loads. Stamped on the Job below; a successful
    // result records it as `status.resolvedCredentialVersion` (#798).
    let launch_cred_version = io::secret_resource_version(
        &ctx.client,
        namespace,
        &repo.spec.encryption.password_secret_ref.name,
    )
    .await?;
    let creds = io::resolve_mover_creds(
        &ctx.client,
        namespace,
        &io::CredsPrefix::bootstrap(name),
        &owner,
        &refs,
        false, // consumer opt-in: never project on the bootstrap path
        false, // owner allow: irrelevant on the same-namespace bootstrap path
        &io::CredsContext {
            secret_names: &creds_names,
            repo_kind: "Repository",
            repo_name: name,
            repo_secret_namespace: repo
                .spec
                .encryption
                .password_secret_ref
                .namespace
                .as_deref(),
        },
    )
    .await?;
    // This repository's own Secrets load VERBATIM (kopia reads the plain names
    // at connect and persists them into its config); a seed source's ride under
    // `KOPIUR_SEED_` so its keys cannot collide with the identically-named
    // ambient ones. Appended without deduping, for the same reason replication
    // loads a shared Secret twice: the mover reads the two copies under
    // different env-var names.
    let mut creds_secrets = io::repo_creds(creds.names, &repo.spec.encryption);
    if let Some(s) = seed.as_ref() {
        creds_secrets.extend(s.creds.iter().cloned());
        if s.projected > 0 {
            ctx.metrics.inc_secrets_projected(namespace, s.projected);
        }
    }
    let mut labels = BTreeMap::new();
    labels.insert(
        "kopiur.home-operations.com/repository".to_string(),
        name.to_string(),
    );
    mover_identity.decorate_labels(&mut labels);
    // A filesystem backend mounts its repo volume (PVC / inline NFS) read-write so
    // the mover can create/connect the repository; object stores mount nothing.
    let repo_volume =
        io::filesystem_repo_mount_source(backend).map(|source| jobs::VolumeMountSpec {
            source,
            mount_path: io::filesystem_repo_path(backend).unwrap_or_default(),
            read_only: false,
        });
    // The bootstrap (connect/create) Job has no recipe `mover`, but inherits the
    // repository's `moverDefaults` — the bootstrap-gap fix (ADR-0004 §1): a
    // filesystem repo on a non-65532-owned directory becomes bootstrappable by
    // setting an effective write identity in `moverDefaults` once, with no
    // special-case knob. For a **PVC** (block CSI) that is `podSecurityContext.fsGroup`
    // or `securityContext.runAsUser`; for **inline NFS** `fsGroup` is silently a
    // no-op (the kubelet never recursively chowns an in-tree NFS mount), so use
    // `podSecurityContext.supplementalGroups` against a group-writable export, or
    // `securityContext.runAsUser` matching the export owner, or remap NAS-side
    // (TrueNAS Mapall). Not subject to the privileged-mover namespace gate: it runs
    // in the repo's own namespace and is authored by the repo owner.
    let resolved_mover = kopiur_api::common::resolve_mover(
        repo.spec.mover_defaults.as_ref(),
        None,
        None,
        None,
        None,
        None,
    );
    // spec.bootstrap.failurePolicy lets callers raise the deadline for a slow
    // backend (e.g. an rclone remote whose connect loads metadata through the
    // rclone/WebDAV bridge) or tune the retry budget; unset keeps the built-in
    // bootstrap defaults.
    let bootstrap_fp = repo
        .spec
        .bootstrap
        .as_ref()
        .and_then(|b| b.failure_policy.as_ref());
    let inputs = MoverJobInputs {
        name: &job_name,
        namespace,
        owner,
        work_spec: &work_spec,
        image: &ctx.mover_image,
        image_pull_policy: ctx.mover_pull_policy(),
        image_pull_secrets: &ctx.mover_image_pull_secrets,
        // Bound the bootstrap Job: a pod that never schedules (missing mover SA,
        // image-pull failure) otherwise never reaches a `Failed` condition, so the
        // controller never finalizes and the repository hangs `Initializing` with
        // no Event. The deadline forces it terminal so `finalize_bootstrap` runs.
        // Shared with `health::probe_attempt_timeout`, so the bound on a probe Job's
        // life and the gate that waits for its result can never disagree.
        // A SEEDING bootstrap replaces those limits wholesale (#380): it copies
        // a whole repository once, so its deadline comes from
        // `spec.seed.failurePolicy` and defaults to 24h. Every non-seeding
        // bootstrap keeps the values above byte-for-byte.
        limits: repo_seed::seed_job_limits(
            seed_armed,
            repo.spec.seed.as_ref(),
            JobLimits {
                // The spec base under deadline escalation (#414) — doubled per
                // consecutive deadline-killed attempt, computed once above so
                // the Job limit and the probe-attempt window cannot disagree.
                active_deadline_seconds: Some(bootstrap_deadline_secs),
                backoff_limit: bootstrap_fp
                    .and_then(|fp| fp.backoff_limit)
                    .unwrap_or(JobLimits::default().backoff_limit),
                ttl_seconds_after_finished: resolved_mover.ttl_seconds_after_finished,
            },
        ),
        resources: resolved_mover.resources.clone(),
        security_context: resolved_mover.security_context.clone(),
        pod_security_context: resolved_mover.pod_security_context.clone(),
        node_selector: resolved_mover.node_selector.clone(),
        tolerations: resolved_mover.tolerations.clone(),
        affinity: resolved_mover.affinity.clone(),
        // moverDefaults.podLabels/podAnnotations, applied to EVERY mover pod
        // (podLabels also to the Job; podAnnotations pod-only).
        pod_labels: resolved_mover.pod_labels.clone(),
        pod_annotations: resolved_mover.pod_annotations.clone(),
        labels,
        // Generation + the `allow-reinitialize` ack this launch was made with
        // (#435): an annotation edit bumps no generation, so the ack stamp is what
        // lets `stale_bootstrap_job` recycle a terminal "reinitialize blocked" Job
        // the moment the user acknowledges, instead of at the kube TTL.
        annotations: {
            let mut a = bootstrap_generation_annotation(repo.metadata.generation);
            a.extend(bootstrap_reinit_ack_annotation(launch_reinit_ack));
            a.extend(bootstrap_credential_annotation(
                launch_cred_version.as_deref(),
            ));
            a
        },
        // The bootstrap's own `repo_volume` slot is taken, so a filesystem seed
        // SOURCE rides the spare one; the Job builder just turns it into a pod
        // volume/mount at that backend's path, which admission guarantees
        // differs from this repository's.
        source_volume: seed.as_ref().and_then(|s| s.source_volume.clone()),
        repo_volume,
        creds_secrets,
        result_configmap: Some(&job_name),
        service_account: mover_identity.service_account.as_deref(),
        passthrough_env: ctx.mover_env_passthrough.clone(),
        extra_env: seed
            .as_ref()
            .map(|s| s.extra_env.clone())
            .unwrap_or_default(),
        // Bootstrap is a short connect/create probe: an emptyDir cache suffices.
        cache_volume: Default::default(),
        scratch_volume: None,
        readiness_exec: None,
    };
    let cm = jobs::build_result_config_map(&inputs);
    let job = jobs::build_job(&inputs)?;
    // #380: stamp the durable seed-attempt marker BEFORE the Job exists. The
    // ORDER is the whole point — a seed that dies after initializing the
    // backend must be recognizable as ours on the next pass, and a marker
    // written afterwards would be missing for exactly the crash window it
    // exists to cover. A duplicate stamp is harmless (`startedAt` is preserved,
    // and the patch is skipped when nothing changed); a missing one is not.
    // Conditions-free, deliberately: the launch path never writes conditions,
    // and doing so from the possibly-stale cached object would replace the
    // whole array.
    // #435: an ack'd re-initialize is a first bootstrap by decree, so the OLD
    // repository's `status.seed` must not leak into it. Cleared with an explicit
    // RFC 7386 null (the technique `probe_failure_health_patch` uses) BEFORE the
    // fresh marker, so the marker merges into an absent object instead of
    // inheriting a stale `seededAt`/`snapshotCount` from a copy into storage that
    // no longer exists.
    if seed_plan.clear_status {
        io::patch_status(
            api,
            name,
            serde_json::json!({ "seed": serde_json::Value::Null }),
        )
        .await?;
    }
    if let Some(s) = seed.as_ref()
        && let Some(patch) = repo_seed::seed_marker_patch(
            // The same flag: a marker stamped over a cleared `status.seed` must
            // not inherit the old repository's `seededAt`.
            if seed_plan.clear_status {
                None
            } else {
                repo.status.as_ref().and_then(|st| st.seed.as_ref())
            },
            s.mode,
            &s.source_description,
            &chrono::Utc::now().to_rfc3339(),
        )
    {
        io::patch_status(api, name, patch).await?;
    }
    io::apply_mover_objects(&ctx.client, namespace, &job_name, Some(&cm), &job).await?;
    if let Some(s) = seed.as_ref() {
        tracing::info!(
            repo = %name,
            mode = s.mode.as_str(),
            source = %s.source_description,
            resume = seed_resume,
            "launching a seeding repository bootstrap Job"
        );
    }
    // Stamp the reverify token (loop guard): this request is now honored.
    // A health-probe re-run of an already-`Ready` repo keeps its phase `Ready`
    // (`probe_style_launch`) so backups/replication are never paused while the
    // probe connects; a `Degraded` repo's strict retry keeps `Degraded`
    // (`health::launch_phase` — no Initializing flap while the breaker is
    // open); only a first bootstrap or a spec-change re-bootstrap shows
    // `Initializing`.
    let mut create_status = if probe_style_launch {
        serde_json::json!({ "backend": backend.kind_str() })
    } else {
        serde_json::json!({ "phase": health::launch_phase(prior_phase), "backend": backend.kind_str() })
    };
    if let Some(token) = reverify_token {
        create_status["lastReverifyAt"] = serde_json::Value::String(token.to_string());
    }
    // Launch-side probe stamp (#273) — the loop guard that lets the probe terminate.
    // `lastProbeAt` is only written at FINALIZE, so it cannot bound the launch: gating
    // the recycle on it alone deletes every Job whose completion would have cleared
    // it. Stamping here means the next pass reads `AwaitingResult` and lets the
    // finished Job through to `finalize_bootstrap`.
    //
    // Written as `now` for a probe-style launch and as an explicit `null` otherwise, so
    // a STRICT relaunch actively clears a stale stamp rather than inheriting it — a
    // stamp left over from an abandoned probe would make this strict result read as a
    // probe. Skipped entirely when there is nothing to say, keeping the patch a no-op
    // for repositories that never enable the probe.
    if probe_enabled || probe_attempt_at.is_some() {
        create_status["health"] = health::probe_attempt_health_patch(
            probe_style_launch
                .then(|| chrono::Utc::now().to_rfc3339())
                .as_deref(),
        );
    }
    // Rate-limit backoff for the scan-request token: stamped BEFORE the outcome is
    // known (a probe-style failure never lands in `run_catalog_scan`, so the
    // honored-write there is not a reliable place to bound retries) — see
    // `catalog::scan_requested_due`. Merge-patched under `catalog` so the other
    // `status.catalog` fields (lastRefreshAt, scanRequestHonored, ...) are untouched.
    if token_driven_scan_request {
        create_status["catalog"] = serde_json::json!({
            "scanRequestAttemptAt": chrono::Utc::now().to_rfc3339(),
        });
    }
    io::patch_status(api, name, create_status).await?;
    tracing::info!(repo = %name, backend = backend.kind_str(), "launched repository bootstrap Job");
    Ok(Action::requeue(Duration::from_secs(15)))
}

/// Build the bootstrap work spec for an object-store backend. Identity is a
/// sentinel (bootstrap connects/creates the repo, it does not snapshot under any
/// identity). `scan_catalog` drives whether the mover returns the snapshot list
/// for discovered-Snapshot materialization.
///
/// `cluster`/`foreign` (`identityDefaults.cluster` / the effective
/// `catalog.foreignSnapshots`) drive `catalog_foreign_prefilter_cluster`, mirroring
/// `cluster_repository::cluster_bootstrap_work_spec`: the mover pre-filters
/// `ForeignCluster`-classified entries BEFORE its own materialization cap only when
/// cluster identity is actually on AND the effective policy is `Ignore` — under
/// `Fallback` those entries must still come back so `run_catalog_scan`'s placement
/// pass can count them (a namespaced Repository has no `fallbackNamespace`, so
/// `decide_namespace_placement` always resolves a `Fallback`-classified foreign
/// entry to `ForeignIgnored` too, but the count still needs the entry present).
///
/// `read_only`/`maintenance_enabled`/`foreign_maintenance` (M6) drive the
/// maintenance-owner plan via [`io::bootstrap_maintenance_owner_plan`]: the
/// mover restamps a stale owner on EVERY connect-to-existing, not just create
/// (see `maintenance_restamp_target`), so `maintenance_owner: None` is the only
/// way to mean "never stamp/restamp at all" — used for a ReadOnly repo (fixes
/// the consumer-clobbers-the-primary's-owner bug), a deliberate
/// `spec.maintenance.enabled: false`, or a repository an externally-authored
/// Maintenance already covers.
/// The epoch parameters to send to a bootstrap mover, or an empty set when there is
/// nothing to apply (#258). Pure; shared by both repository kinds, which have separate
/// work-spec builders.
///
/// A `ReadOnly` repository sends NOTHING. `kopia repository set-parameters` rewrites the
/// repository-global format blob and hard-errors outright on a read-only connection
/// (`unable to write blobcfg blob: ... storage is read-only`). It is the same hazard shape
/// as a consumer cluster clobbering the primary's maintenance owner, and gets the same
/// answer: a ReadOnly repository never mutates repository-global state. Admission rejects
/// the pairing as well, so this is defense in depth rather than the only guard.
pub(crate) fn epoch_parameters_for(
    read_only: bool,
    parameters: Option<&kopiur_api::repository::RepositoryParameters>,
) -> kopiur_mover::workspec::EpochParametersSpec {
    if read_only {
        return Default::default();
    }
    parameters
        .and_then(|p| p.epoch.as_ref())
        .map(kopiur_mover::workspec::EpochParametersSpec::from_api)
        .unwrap_or_default()
}

/// The blob retention to send to a bootstrap mover, or `None` when there is nothing to apply
/// (#332). Pure; shared by both repository kinds, exactly like [`epoch_parameters_for`].
///
/// `None` here means "leave the repository's retention alone" — it is NOT "disable". A
/// `ReadOnly` repository always sends `None`, for the same reason it sends no epoch
/// parameters: `set-parameters` hard-errors on a read-only connection.
pub(crate) fn blob_retention_for(
    read_only: bool,
    parameters: Option<&kopiur_api::repository::RepositoryParameters>,
) -> Option<kopiur_mover::workspec::BlobRetentionSpec> {
    if read_only {
        return None;
    }
    parameters
        .and_then(|p| p.blob_retention.as_ref())
        .and_then(kopiur_mover::workspec::BlobRetentionSpec::from_api)
}

/// The [`crate::consts::INTERNAL_CATALOG_WINDOW_ANNOTATION`] override, if it
/// names a window in `1..=MAX_RETURNED_SNAPSHOTS`. Anything else is ignored, so
/// the annotation can only ever shrink the window. Pure.
pub(crate) fn catalog_window_override(
    annotations: &std::collections::BTreeMap<String, String>,
) -> Option<u32> {
    let max = u32::try_from(kopiur_mover::bootstrap::MAX_RETURNED_SNAPSHOTS).unwrap_or(u32::MAX);
    let raw = annotations.get(crate::consts::INTERNAL_CATALOG_WINDOW_ANNOTATION)?;
    let window = raw
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|n| (1..=max).contains(n));
    if window.is_none() {
        // Ignoring is the safe direction (full window), but say so: a typo'd
        // e2e setup would otherwise silently exercise the uncapped path.
        tracing::debug!(
            value = %raw,
            max,
            "ignoring {} (not an integer in 1..=max)",
            crate::consts::INTERNAL_CATALOG_WINDOW_ANNOTATION
        );
    }
    window
}

/// Apply [`catalog_window_override`] to a bootstrap work spec (a no-op for any
/// other operation). Applied at the launch sites rather than threaded through
/// the work-spec builders, which never see the CR's metadata.
pub(crate) fn apply_catalog_window_override(
    spec: &mut MoverWorkSpec,
    annotations: &std::collections::BTreeMap<String, String>,
) {
    let Operation::BootstrapRepository(op) = &mut spec.operation else {
        // The bootstrap work-spec builders only ever produce this variant.
        debug_assert!(
            false,
            "catalog window override applied to a non-bootstrap op"
        );
        return;
    };
    op.max_returned_snapshots = catalog_window_override(annotations);
}

#[allow(clippy::too_many_arguments)]
fn bootstrap_work_spec(
    backend: &Backend,
    name: &str,
    namespace: &str,
    auto_create: bool,
    // #435: WHY `auto_create` is false, when it is, plus the pinned
    // `status.uniqueId` the re-initialize hint has to name. Resolved from
    // `health::CreateGate` so the Job path and the in-process path can never
    // disagree about which decline message a given gate produces.
    create_block: Option<kopiur_mover::workspec::CreateBlock>,
    pinned_unique_id: Option<String>,
    // Wave 2, finding 1b: `auto_create` holds only because of an armed ack, so
    // the mover narrows its create arm to a proven-empty backend.
    create_via_reinit_ack: bool,
    scan_catalog: bool,
    // #414: this launch is a pure health probe (probe-style, no catalog work
    // due) — the mover skips the `kopia snapshot list` catalog step and
    // reports `snapshot_count: None`, decoupling probe cost from catalog size.
    probe_only: bool,
    create: Option<&kopiur_api::common::CreateBehavior>,
    // The cap for every connection this bootstrap opens to THIS repository,
    // resolved by the caller through `repo_seed::seed_bootstrap_throttle`: the
    // repository's own `moverDefaults.throttle`, plus — while a seed is armed —
    // `spec.seed.migrate.throttle.destination` over it, field by field.
    throttle: kopiur_mover::workspec::ThrottleSpec,
    cluster: Option<&str>,
    foreign: ForeignSnapshots,
    read_only: bool,
    maintenance_enabled: bool,
    foreign_maintenance: bool,
    parameters: Option<&kopiur_api::repository::RepositoryParameters>,
    // Resolved by the async caller (`io::resolve_backend_ca`) so this builder
    // stays pure; the backend's `tls.caBundleRef` PEM content, if declared.
    ca_bundle_pem: Option<String>,
    // #380: the seed payload the arming pass resolved, or `None` for every
    // ordinary bootstrap. Resolved by the async caller for the same reason as
    // the CA bundle above — a migrate seed has to read its source repository CR.
    seed: Option<kopiur_mover::workspec::SeedOpSpec>,
) -> MoverWorkSpec {
    let cluster_mode = cluster.is_some_and(|c| !c.is_empty());
    let prefilter_cluster = (cluster_mode && matches!(foreign, ForeignSnapshots::Ignore))
        .then(|| cluster.unwrap_or_default().to_string());
    let cluster_ref = cluster.filter(|c| !c.is_empty());
    let (maintenance_owner, restamp_policy, maintenance_owner_aliases) =
        io::bootstrap_maintenance_owner_plan(
            RepositoryKind::Repository,
            namespace,
            name,
            cluster_ref,
            read_only || !maintenance_enabled || foreign_maintenance,
        );
    MoverWorkSpec {
        version: 1,
        operation: Operation::BootstrapRepository(BootstrapRepositoryOp {
            auto_create,
            create_block,
            pinned_unique_id,
            create_via_reinit_ack,
            scan_catalog,
            probe_only,
            // Create-time format knobs (encryption/splitter/hash/ECC) honored only
            // when the bootstrap creates the repo (ADR-0005 §13(a)).
            create_options: kopiur_mover::workspec::CreateOptionsSpec::from_create(create),
            // MUTABLE parameters (#258) — the opposite of create_options: re-applied on
            // drift on every bootstrap, including a connect-to-existing. Never sent for a
            // ReadOnly repository: `set-parameters` rewrites the format blob and kopia
            // hard-errors on a read-only connection. (Admission rejects that pairing too;
            // this is the belt to its braces, and the same hazard shape as the
            // consumer-clobbers-the-primary's-maintenance-owner bug M6 fixed.)
            epoch_parameters: epoch_parameters_for(read_only, parameters),
            blob_retention: blob_retention_for(read_only, parameters),
            // Stamped on CREATE unconditionally (elsewhere) AND re-stamped on
            // every connect-to-existing when stale (`maintenance_restamp_target`);
            // `None` means neither ever happens — see the doc above.
            maintenance_owner,
            catalog_foreign_prefilter_cluster: prefilter_cluster,
            restamp_policy,
            maintenance_owner_aliases,
            read_only,
            // #380: armed ONLY on a repository that has never been
            // initialized. `None` is every other bootstrap — a connect, or a
            // fallback create when enabled — byte-identical to pre-#380.
            //
            // A ReadOnly repository can never carry one: admission refuses
            // `spec.seed` with `mode: ReadOnly` (a read-only repository refuses
            // every write, so the seed could never complete), and the caller's
            // `seed_armed` is the only source of this value.
            seed,
            max_returned_snapshots: None,
        }),
        identity: ResolvedIdentity {
            username: "kopiur-bootstrap".to_string(),
            hostname: namespace.to_string(),
            source_path: String::new(),
        },
        repository: backend_to_repository_connect(backend, ca_bundle_pem),
        target_ref: TargetRef {
            api_version: API_VERSION.to_string(),
            kind: "Repository".to_string(),
            name: name.to_string(),
            namespace: namespace.to_string(),
            // Bootstrap writes the top-level status, never a claim entry (#443).
            claim_key: None,
        },
        hook_plan: Default::default(),
        options: MoverOptions::default(),
        // Bootstrap is a connect/create probe, not a data run: kopia defaults.
        cache: Default::default(),
        // Apply the repo throttle on the bootstrap connection too (§13(e)) —
        // and, on a seeding bootstrap, on the seed's own local connect, which
        // is the only cap `kopia snapshot migrate` can honor on the write side.
        throttle,
    }
}

/// The metadata annotation stamped on every bootstrap Job: the `Repository`
/// generation the launch was FOR (see
/// [`crate::consts::BOOTSTRAP_GENERATION_ANNOTATION`]).
pub(crate) fn bootstrap_generation_annotation(generation: Option<i64>) -> BTreeMap<String, String> {
    generation
        .map(|g| {
            BTreeMap::from([(
                crate::consts::BOOTSTRAP_GENERATION_ANNOTATION.to_string(),
                g.to_string(),
            )])
        })
        .unwrap_or_default()
}

/// The metadata annotation stamped on a bootstrap Job with the password
/// Secret's `resourceVersion` read just before the launch (see
/// [`crate::consts::BOOTSTRAP_CREDENTIAL_VERSION_ANNOTATION`]). Empty when the
/// Secret had no readable version, so nothing is recorded from that Job.
pub(crate) fn bootstrap_credential_annotation(version: Option<&str>) -> BTreeMap<String, String> {
    version
        .filter(|v| !v.is_empty())
        .map(|v| {
            BTreeMap::from([(
                crate::consts::BOOTSTRAP_CREDENTIAL_VERSION_ANNOTATION.to_string(),
                v.to_string(),
            )])
        })
        .unwrap_or_default()
}

/// Is this terminal bootstrap Job stale evidence — launched for a generation
/// other than the live one, or before a re-initialize ack that is live now?
/// Pure decision for the recycle gate above.
///
/// Generation half:
/// * `None` stamp (a Job from a pre-annotation operator, mid-upgrade) ⇒ NOT
///   stale: fall through to the existing consume path rather than recycling a
///   result whose provenance we can't read.
/// * Unparseable stamp ⇒ stale (the annotation is controller-written; garbage
///   means something rewrote it, and a fresh bootstrap is the safe read).
/// * Stamp != live generation ⇒ stale.
///
/// Ack half (issue #435): applying an annotation does NOT bump
/// `metadata.generation`, so the generation comparison alone leaves a terminal
/// "reinitialize blocked" Job in place until the kube TTL reaps it — minutes of
/// the user staring at a `Failed` repository after doing exactly what the
/// condition told them to. `live_ack` is the VALID ack (`None` when absent or
/// non-matching); `stamped_ack` is what the Job was launched with.
///
/// The predicate is `live_ack.is_some() && live_ack != stamped_ack`, and the
/// `is_some()` guard is the load-bearing half: right after a SUCCESSFUL ack'd
/// re-initialize the new `uniqueId` makes the live valid ack `None` while the
/// good Job is still stamped with the old one — a bare `!=` would recycle that
/// Job and throw away the catalog listing nothing has consumed yet.
pub(crate) fn stale_bootstrap_job(
    stamped: Option<&str>,
    live_generation: Option<i64>,
    stamped_ack: Option<&str>,
    live_ack: Option<&str>,
) -> bool {
    if live_ack.is_some() && live_ack != stamped_ack {
        return true;
    }
    match (stamped, live_generation) {
        (None, _) | (_, None) => false,
        (Some(s), Some(live)) => s.parse::<i64>().map(|g| g != live).unwrap_or(true),
    }
}

/// The VALID `allow-reinitialize` ack on this object, or `None` — the value
/// [`stale_bootstrap_job`] and [`bootstrap_reinit_ack_annotation`] compare, and
/// the one stamped on a launched Job. "Valid" is [`health::create_gate`]'s
/// definition: it equals the pinned `status.uniqueId`.
pub(crate) fn valid_reinit_ack(
    gate: health::CreateGate,
    pinned_unique_id: Option<&str>,
) -> Option<&str> {
    match gate {
        health::CreateGate::Allowed {
            via_reinit_ack: true,
        } => pinned_unique_id,
        health::CreateGate::Allowed {
            via_reinit_ack: false,
        }
        | health::CreateGate::DisabledBySpec { .. }
        | health::CreateGate::PinnedOnceReady => None,
    }
}

/// The `allow-reinitialize` ack annotation stamped on a bootstrap Job, mirroring
/// [`bootstrap_generation_annotation`]. Empty map when the launch carried no
/// valid ack, so an ordinary bootstrap Job is byte-identical to pre-#435.
pub(crate) fn bootstrap_reinit_ack_annotation(ack: Option<&str>) -> BTreeMap<String, String> {
    ack.map(|a| {
        BTreeMap::from([(
            crate::consts::BOOTSTRAP_REINIT_ACK_ANNOTATION.to_string(),
            a.to_string(),
        )])
    })
    .unwrap_or_default()
}

/// Read the [`BootstrapResult`] the mover wrote into the work-spec ConfigMap.
/// `Ok(None)` if the ConfigMap or the result key is not (yet) present.
async fn read_bootstrap_result(
    ctx: &Context,
    namespace: &str,
    cm_name: &str,
) -> Result<Option<BootstrapResult>> {
    let cm_api: Api<ConfigMap> = Api::namespaced(ctx.client.clone(), namespace);
    let Some(cm) = cm_api.get_opt(cm_name).await? else {
        return Ok(None);
    };
    let Some(raw) = cm.data.as_ref().and_then(|d| d.get(RESULT_CONFIGMAP_KEY)) else {
        return Ok(None);
    };
    let result: BootstrapResult = serde_json::from_str(raw)
        .map_err(|e| Error::Invariant(format!("parsing bootstrap result for {cm_name}: {e}")))?;
    Ok(Some(result))
}

/// Reflect a finished bootstrap Job into the Repository status. On success:
/// `Ready` + uniqueId, then materialize discovered Snapshots from the returned
/// snapshots. On failure: `Failed` + an actionable `Bootstrapped=False`
/// condition carrying the kopia error class/message.
#[allow(clippy::too_many_arguments)]
async fn finalize_bootstrap(
    ctx: &Context,
    repo: &Repository,
    namespace: &str,
    name: &str,
    repo_uid: &str,
    api: &Api<Repository>,
    backend: &Backend,
    job_name: &str,
    // The Job's terminal state, WHY included (issue #414): a deadline kill is
    // classified apart from a crashed/never-scheduled mover.
    job_terminal: io::MoverJobTerminal,
    // The `activeDeadlineSeconds` the Job actually ran with, for the
    // deadline-kill condition message.
    job_deadline_secs: i64,
    // True when this is a health-probe re-run of an already-`Ready` repo (same
    // spec): the result is interpreted as a probe (the `BackendReachable`
    // condition carries the outcome; the phase follows `health::breaker_verdict`
    // — `Ready` under Alert/below-threshold, `Degraded` once the breaker opens)
    // and the Job is consumed exactly once (deleted after processing).
    probe_run: bool,
    // #380: whether the launch that produced this result armed a `spec.seed`.
    // Drives the mover-skew guard (a seed-armed success MUST carry a seed
    // outcome) and the `Seeded` condition fold. A Job launched before the seed
    // was added cannot reach here mis-labelled: adding `spec.seed` bumps
    // `metadata.generation`, and `stale_bootstrap_job` recycles a terminal Job
    // stamped with an older one before its result is ever read.
    seed_armed: bool,
    // When the Job that produced this result FINISHED — the instant its
    // index-blob count was actually observed. Stable across the re-runs this
    // arm makes while the finished Job lingers, which is what keeps a stale
    // observation from outranking a fresher post-maintenance recount (#458).
    index_blob_observed_at: &str,
    // The password Secret revision stamped on the Job at launch
    // (`io::bootstrap_job_credential_version`); recorded on success only (#798).
    job_cred_version: Option<&str>,
) -> Result<Action> {
    let result = read_bootstrap_result(ctx, namespace, job_name).await?;

    // Classify the (result, job state) pair as a typed outcome (ADR §5.5): a
    // result-less failed Job and a kopia-rejected connect are distinct,
    // exhaustively-handled modes — never a silent `Failed/Unknown` with no
    // Event — and the success arm *owns* the result, so there is no
    // `.expect()` invariant to get wrong.
    let result = match io::bootstrap_outcome(
        result,
        job_terminal,
        job_name,
        seed_armed,
        job_deadline_secs,
    ) {
        // Result not visible yet (write/propagation race): requeue briefly rather
        // than guessing. A truly result-less Job stays terminal for the next pass.
        io::BootstrapOutcome::ResultPending => {
            tracing::warn!(repo = %name, "bootstrap Job complete but result not readable yet; requeueing");
            return Ok(Action::requeue(Duration::from_secs(5)));
        }
        io::BootstrapOutcome::Failed(failure) => {
            return finalize_bootstrap_failure(
                ctx, repo, namespace, name, api, backend, job_name, failure, probe_run, seed_armed,
            )
            .await;
        }
        io::BootstrapOutcome::Succeeded(result) => result,
    };

    // Success: Ready + uniqueId + a Bootstrapped=True condition.
    let mut conditions = bootstrap_condition(
        repo,
        true,
        "Bootstrapped",
        if result.created {
            "created a new repository"
        } else {
            "connected to the existing repository"
        },
    );
    // Index-blob health (ADR-0005 §13): fold the IndexBlobHealth condition into the
    // SAME conditions array (a status patch replaces the whole array), and stamp
    // the observed count on storageStats. `index_blob_count` is best-effort in the
    // mover — `None` means the count couldn't be read this run, so leave the prior
    // condition/count untouched. The Warning event fires only on the transition.
    let threshold = resolve_index_blob_warn_threshold(repo.spec.health.as_ref());
    let mut index_blob_event = None;
    let mut status_patch = serde_json::json!({
        "phase": "Ready",
        "backend": backend.kind_str(),
        "uniqueId": result.unique_id,
        // Track the generation this result was taken for — the recycle gate
        // compares it so a spec edit re-runs the bootstrap instead of
        // re-reporting the old repository's identity forever.
        "observedGeneration": repo.metadata.generation,
    });
    // The Job connected, so record the password Secret revision it was launched
    // with (#798). Success only: a failed mover connect records nothing, and a
    // Job from before the stamp existed leaves it to the steady-state backfill.
    if let Some(version) = job_cred_version {
        status_patch["resolvedCredentialVersion"] = serde_json::Value::String(version.to_string());
    }
    // Mirror the parameters the repository actually reports (#258 epoch, #332 blob
    // retention). The apply is best-effort in the mover, so this is what keeps it honest: a
    // `spec.parameters` that failed to land stays visible here as drift from spec, rather
    // than as silence.
    //
    // Built as ONE map and assigned once. `status_patch` is a local Value assembled
    // key-by-key before a single patch, so two `status_patch["parameters"] = json!(..)`
    // statements would not merge — the second would drop the first outright, silently.
    {
        let mut params = serde_json::Map::new();
        if let Some(epoch) = &result.epoch {
            params.insert("epoch".into(), serde_json::json!(epoch));
        }
        if let Some(retention) = &result.blob_retention {
            params.insert("blobRetention".into(), serde_json::json!(retention));
        }
        if !params.is_empty() {
            status_patch["parameters"] = serde_json::Value::Object(params);
        }
    }
    // The apply is best-effort (see the mover), so a failure leaves the repository Ready
    // with `status.parameters.epoch` silently disagreeing with `spec`. Say so out loud —
    // the whole point of #258 is that a user set a value expecting it to take effect.
    if let Some(err) = &result.epoch_error {
        tracing::warn!(error = %err, repo = %repo.name_any(), "epoch/blob-retention parameters were not applied");
        io::publish_warning_event(
            ctx,
            repo,
            health::EPOCH_PARAMETERS_NOT_APPLIED_REASON,
            health::FIX_EPOCH_PARAMETERS_ACTION,
            &io::epoch_parameters_not_applied_note(err),
        )
        .await;
    }
    if let Some(count) = result.index_blob_count {
        let upd = health::reconcile_index_blob_health(
            &conditions,
            count,
            threshold,
            repo.metadata.generation,
        );
        conditions = upd.conditions;
        index_blob_event = upd.event;
        // Merge-patch: setting storageStats.indexBlobCount preserves snapshotCount.
        // `indexBlobCountAt` (#458) records WHEN the count was observed, so the
        // steady-state pass can tell whether a maintenance recount superseded
        // it. It is the Job's completion time, NOT `now`: this arm re-runs on
        // every reconcile while the finished Job lingers, and re-stamping the
        // same Job's observation as "just now" would let a stale count outrank
        // a genuinely fresher recount taken after compaction.
        let prior = health::prior_index_blob_observation(
            repo.status.as_ref().and_then(|s| s.storage_stats.as_ref()),
        );
        status_patch["storageStats"] = serde_json::json!({
            "indexBlobCount": count,
            "indexBlobCountAt": health::index_blob_count_stamp(
                prior.map(|(c, _)| c),
                prior.and_then(|(_, at)| at),
                count,
                index_blob_observed_at,
            ),
        });
    }
    // Unified success fold (#345): ANY successful finalize — probe or strict —
    // is a fresh backend verdict, so fold probe-success health (stamp
    // `lastProbeAt`/`lastHealthyAt`, clear the failure debounce, set
    // `BackendReachable=True`) into the patch. CONDITIONALLY: this arm re-runs
    // on every reconcile while the finished strict Job lingers (~1h TTL) and
    // the guarded write below depends on the steady-state pass being a
    // byte-stable no-op, so `health::success_fold` refuses when nothing would
    // change (seeded, healthy, not a probe). The seed case stops
    // `health_probe_due` (which fires on `lastProbeAt == None`) from launching
    // a redundant probe Job fleet-wide right after the default-on upgrade; the
    // heal case is what closes the breaker after a re-connect succeeds.
    let existing_conditions = repo
        .status
        .as_ref()
        .map(|s| s.conditions.as_slice())
        .unwrap_or_default();
    let now = chrono::Utc::now().to_rfc3339();
    if let Some(fold) = health::success_fold(
        probe_run,
        repo.status.as_ref().and_then(|s| s.health.as_ref()),
        health::backend_reachable_true(existing_conditions),
        &now,
    ) {
        let upd = health::reconcile_probe_success(&conditions, &now, repo.metadata.generation);
        conditions = upd.conditions;
        // Explicit-null patch so the merge clears the failure counters (a `None`
        // would be elided and leave the prior streak, re-firing on the next failure).
        status_patch["health"] = fold.health_patch;
    }
    // Part A invariant: a probe NEVER rebinds identity. Keep the pinned
    // `uniqueId` so a backend re-initialized at the old location by another party
    // (same password) can't silently overwrite `status.uniqueId` on connect.
    if probe_run && let Some(pinned) = repo.status.as_ref().and_then(|s| s.unique_id.as_deref()) {
        if result.unique_id.as_deref() != Some(pinned) {
            tracing::warn!(
                repo = %name, pinned, observed = ?result.unique_id,
                "health probe found a different repository at the backend; keeping the recorded uniqueId"
            );
        }
        status_patch["uniqueId"] = serde_json::Value::String(pinned.to_string());
    }
    // Non-blocking MassDeletionHeld condition from the live Snapshot store
    // (mirrors IndexBlobHealth), folded into the same conditions array before the
    // kstatus set_ready so the merge-patch replace carries it too.
    let conditions = fold_mass_deletion(ctx, repo, &conditions).await;
    // #380: fold the seed outcome into the SAME conditions array and status
    // patch. `bootstrap_outcome` has already refused a seed-armed success that
    // carries no outcome (the mover-skew guard), so `result.seed` being present
    // here is proof the running mover understood the request.
    let seed_fold = result.seed.as_ref().map(|outcome| {
        repo_seed::seed_success_fold(
            outcome,
            repo.status.as_ref().and_then(|s| s.seed.as_ref()),
            &now,
        )
    });
    let conditions = match seed_fold.as_ref() {
        Some(fold) => io::upsert_condition(
            &conditions,
            kopiur_api::consts::SEEDED_CONDITION,
            true,
            fold.reason,
            &fold.message,
            repo.metadata.generation,
        ),
        // No seed outcome on a SUCCESSFUL bootstrap means this repository has
        // no `spec.seed` any more (a standing one always produces an outcome,
        // and the skew guard already refused a seed-armed success without one).
        // Any `Seeded=False` left over from a park, or from an in-flight seed
        // the user has since removed, is now a claim about nothing — drop it,
        // or the repository goes Ready carrying a permanent phantom block.
        None => repo_seed::drop_seed_condition(&conditions),
    };
    if let Some(fold) = seed_fold.as_ref() {
        repo_seed::merge_seed_status(&mut status_patch, &fold.status);
    }
    // Publish the standard kstatus Ready/Reconciling/Stalled conditions for the
    // healthy repository (issue #245), layered onto the conditions built above so
    // the merge-patch replace of `conditions` still carries Bootstrapped and
    // IndexBlobHealth. A resume reaches this path and MUST overwrite the stale
    // `Suspended`-reasoned entries left by the suspend branch, else Flux
    // `wait: true` hangs on a repository that is actually Ready.
    let conditions = io::set_ready(
        &conditions,
        repo.metadata.generation,
        io::ready_outcome_for_phase(&RepositoryPhase::Ready),
        "Bootstrapped",
        if result.created {
            "created a new repository"
        } else {
            "connected to the existing repository"
        },
    );
    status_patch["conditions"] = serde_json::to_value(&conditions).unwrap_or_default();
    // Guarded write: this path re-runs on EVERY reconcile while the finished
    // bootstrap Job exists, so the steady-state pass must be a true no-op — a
    // re-write of identical status would bump `resourceVersion` and re-trigger
    // this reconciler through its own primary watch, in a tight loop.
    let current = serde_json::to_value(&repo.status).ok();
    let wrote = io::patch_status_if_changed(api, name, current.as_ref(), status_patch).await?;
    // #380: the seed metric and Event fire on the TRANSITION only. This arm
    // re-runs on every reconcile while the finished bootstrap Job lingers (~1h
    // TTL), so gating on `wrote` is what keeps one seed from minting one
    // counter increment per requeue.
    if let Some(fold) = seed_fold.as_ref()
        && wrote
    {
        ctx.metrics.inc_repository_seed(
            "Repository",
            namespace,
            name,
            repo_seed::seed_mode_of(result.seed.as_ref().expect("seed_fold implies result.seed")),
            fold.outcome,
        );
        if let Some(note) = fold.event.as_deref() {
            io::publish_normal_event(
                ctx,
                repo,
                crate::consts::REPOSITORY_SEEDED_REASON,
                crate::consts::REVIEW_SEEDED_HISTORY_ACTION,
                note,
            )
            .await;
        }
        // The projected copies of a migrate seed's SOURCE credentials can no
        // longer be read by anything: the seeding Job is finished and no later
        // bootstrap arms a seed (`status.uniqueId` is pinned by this very
        // patch). Best-effort; never fails a bootstrap that succeeded.
        repo_seed::reap_seed_projection(
            ctx,
            namespace,
            name,
            &io::owner_ref_for(repo, "Repository")?.uid,
        )
        .await;
    }
    // Fire the Warning Event only on the transition into unhealthy (not on every
    // requeue while it stays unhealthy). Non-blocking: the repo is still Ready.
    if let Some(w) = index_blob_event {
        io::publish_warning_event(ctx, repo, w.reason, w.action, &w.message).await;
    }

    // Materialize/expire discovered Snapshots from the snapshots the Job
    // returned — once per result: after the first scan stamps `lastRefreshAt`,
    // re-reads of the same finished Job skip the (stale) listing, and the next
    // due refresh recycles the Job for a fresh one. `scan_due`'s generation arm
    // covers the spec-change recycle: that fresh result must be scanned NOW
    // (e.g. a tightened `catalog.retain` expires rows), not at the next timed
    // refresh — `repo` is the pre-reconcile cache, so its observedGeneration is
    // still the old one exactly once per spec change.
    let interval = CatalogBounds::effective_refresh_interval(repo.spec.catalog.as_ref());
    // `snapshot_count: None` = the listing DID NOT RUN (a probe-only result,
    // #414) — running the scan over it would expire every discovered Snapshot
    // and zero the stats against an empty list. Skipping leaves any pending
    // scan-request token un-honored, so `bootstrap_recycle_due`'s token arm
    // recycles the Job for a full run — the launch-side `probe_only` gating
    // makes this arm unreachable in practice; this is its belt.
    let scan_outcome = if let Some(snapshot_count) = result.snapshot_count
        && catalog::scan_due(
            repo.metadata.generation,
            repo.status.as_ref().and_then(|s| s.observed_generation),
            last_refresh_at(repo),
            interval,
            CatalogBounds::periodic_refresh_enabled(repo.spec.catalog.as_ref()),
            scan_requested_token(repo),
            scan_requested_honored(repo),
            chrono::Utc::now(),
        ) {
        run_catalog_scan(
            ctx,
            repo,
            namespace,
            name,
            repo_uid,
            &result.snapshots,
            snapshot_count,
            &catalog::coverage_for(&result),
            result.foreign_suffix_dropped,
            result.logical_bytes,
        )
        .await
    } else {
        Ok(())
    };

    // Ensure the managed Maintenance for this repo (ADR §3.7). Build on the
    // conditions we just patched (which include `Bootstrapped`), NOT the stale
    // cached object — otherwise this patch would drop the `Bootstrapped`
    // condition we set above (both writes replace the whole conditions array).
    // §11: a ReadOnly repository runs no maintenance — skip the projection.
    ensure_repo_maintenance(ctx, repo, namespace, name, api, &conditions).await;

    // A failed scan (e.g. `CatalogExpiryIncomplete` while reclaiming a large
    // post-#476 backlog) must not also block the maintenance projection above:
    // surface it only now. It still returns before a probe Job is deleted, so
    // the unconsumed result stays readable for the retry.
    scan_outcome?;

    // A probe consumes its Job exactly once: delete it so the steady state has no
    // lingering finished Job to re-read (no churn) and the next probe is a fresh
    // connect. Requeue on the probe cadence (or the catalog cadence, whichever is
    // sooner) so the next probe fires on time even when `periodicRefresh` is off.
    if probe_run {
        delete_bootstrap_job(ctx, namespace, job_name).await?;
    }
    Ok(Action::requeue(probe_aware_reconcile_interval(repo)))
}

/// Reflect a FAILED bootstrap Job into the `Repository` status — the failed arm
/// of [`finalize_bootstrap`], exhaustive over the four failure routes:
///
/// * a probe run's own failure → [`finalize_probe_failure`] (the breaker's
///   sensor path);
/// * a result-less Job failure (no backend verdict) → recycle and retry as
///   `Degraded` on the flat 120s cadence, untouched by M4;
/// * a `RepositoryUnavailable` verdict on a once-bootstrapped repo → recycle
///   and retry as `Degraded` through the SAME unified sensor
///   ([`recycle_bootstrap_outage`]) — without this, a breaker-opened `Degraded`
///   repository is overwritten to terminal `Failed` one pass later by its own
///   strict retry;
/// * a `spec.seed` failure (#380) → the SAME recycle arm: all four seed
///   sentinels describe a world that can change, and the relaunch RESUMES the
///   copy (the seed-attempt marker is what makes that legitimate), so the
///   repository converges on its own at the ~120s recycle cadence rather than
///   parking `Failed` for a human. The skew guard and the mover's
///   internal-inconsistency class stay terminal;
/// * everything else → terminal `Failed` (kstatus-Stalled), as before.
#[allow(clippy::too_many_arguments)]
async fn finalize_bootstrap_failure(
    ctx: &Context,
    repo: &Repository,
    namespace: &str,
    name: &str,
    api: &Api<Repository>,
    backend: &Backend,
    job_name: &str,
    failure: io::BootstrapFailure,
    probe_run: bool,
    // #380: whether the launch armed a seed — gates the `kopiur_repository_seed_total`
    // `failed` increment, so a plain backend failure on a seed-less bootstrap
    // never lands on the seed counter.
    seed_armed: bool,
) -> Result<Action> {
    // Health-probe failure on an already-`Ready` repo: the probe path folds the
    // unified sensor itself (and applies the breaker verdict), so the strict
    // fold below never double-counts a probe Job's failure.
    if probe_run {
        return finalize_probe_failure(ctx, repo, api, name, job_name, &failure).await;
    }
    let bootstrapped = repo
        .status
        .as_ref()
        .and_then(|s| s.unique_id.as_deref())
        .is_some();
    // Route precedence lives in ONE tested place (`BootstrapFailure::route`,
    // outage sensor first) — not in the ordering of `if` arms two hand-copied
    // reconcilers must keep in sync.
    match failure.route(bootstrapped) {
        // A backend-outage verdict (or deadline kill) on a once-bootstrapped
        // repo (#345 M4): recycle and retry as `Degraded`, feeding the unified
        // backend sensor so the failure streak keeps climbing while the
        // breaker is open.
        io::FailureRoute::OutageSensor => {
            recycle_bootstrap_outage(ctx, repo, namespace, name, api, backend, job_name, &failure)
                .await
        }
        // A result-less Job failure carries no backend verdict (mover crashed /
        // evicted / result write hit a down apiserver — the outage incident):
        // recycle the dead Job and retry as `Degraded` instead of parking
        // `Failed` until the Job's TTL reaps it. #415: the retry stamps the
        // failure streak + `lastProbeAt` anchor so `strict_retry_holdoff`
        // re-arms per failure (cadence 120→240→480→960→1800s, not the flat
        // ~2.5-minute metronome of billed cold-cache connects).
        io::FailureRoute::Recycle => {
            recycle_failed_bootstrap(
                ctx, repo, namespace, name, api, backend, job_name, &failure, seed_armed, true,
            )
            .await
        }
        // A seed failure retries PROMPTLY — flat ~120s cadence, no failure
        // streak, no backoff: the documented DR contract
        // (docs/src/content/docs/scenarios/dr-with-replicated-repository.mdx) keeps seed retries
        // fast because this is the flow you are in on the worst day of the
        // year, and a seeding repository has no probe-health state to pollute.
        io::FailureRoute::SeedRetry => {
            recycle_failed_bootstrap(
                ctx, repo, namespace, name, api, backend, job_name, &failure, seed_armed, false,
            )
            .await
        }
        io::FailureRoute::Terminal => {
            park_terminal_bootstrap(
                ctx, repo, namespace, name, api, backend, &failure, seed_armed,
            )
            .await
        }
    }
}

/// The shared recycle-and-retry-as-`Degraded` write for a failed bootstrap
/// ([`io::FailureRoute::Recycle`] / [`io::FailureRoute::SeedRetry`]).
///
/// `stamp_streak` is the #415 lever: the result-less route folds
/// [`health::failure_streak_health`] into the patch (via the explicit-null
/// builder — every health field is `skip_serializing_if`, so only the builder
/// can clear `probeAttemptAt` through a merge patch, #273) and requeues on the
/// exponential [`health::strict_retry_backoff`]; the seed route keeps its flat
/// prompt 120s with no health stamping. With the streak, every cycle is a real
/// status write, so the Event/metric/warn re-gate on the TRANSITION (into
/// `Degraded`, or an escalation changing the `Bootstrapped=False` reason) —
/// without that, a multi-day crash loop publishes a Warning per cycle.
#[allow(clippy::too_many_arguments)]
async fn recycle_failed_bootstrap(
    ctx: &Context,
    repo: &Repository,
    namespace: &str,
    name: &str,
    api: &Api<Repository>,
    backend: &Backend,
    job_name: &str,
    failure: &io::BootstrapFailure,
    seed_armed: bool,
    stamp_streak: bool,
) -> Result<Action> {
    io::delete_mover_run(&ctx.client, namespace, job_name).await?;
    let reason = failure.reason();
    let conditions = bootstrap_condition(repo, false, reason, &failure.condition_message());
    let conditions = repo_seed::seed_condition_fold(repo.metadata.generation, failure, &conditions);
    let conditions = io::set_ready(
        &conditions,
        repo.metadata.generation,
        io::ready_outcome_for_phase(&RepositoryPhase::Degraded),
        reason,
        &failure.condition_message(),
    );
    let mut patch = serde_json::json!({
        "phase": "Degraded",
        "backend": backend.kind_str(),
        "observedGeneration": repo.metadata.generation,
        "conditions": conditions,
    });
    let mut requeue = Duration::from_secs(120);
    if stamp_streak {
        let now = chrono::Utc::now().to_rfc3339();
        let health = health::failure_streak_health(
            repo.status.as_ref().and_then(|s| s.health.as_ref()),
            &now,
        );
        requeue = health::strict_retry_backoff(
            health
                .consecutive_probe_failures
                .unwrap_or(1)
                .saturating_sub(1),
        );
        patch["health"] = health::probe_failure_health_patch(&health);
    }
    let current = serde_json::to_value(&repo.status).ok();
    let wrote = io::patch_status_if_changed(api, name, current.as_ref(), patch).await?;
    let transition = if stamp_streak {
        let prior_degraded =
            repo.status.as_ref().and_then(|s| s.phase.as_ref()) == Some(&RepositoryPhase::Degraded);
        let prior_reason = repo
            .status
            .as_ref()
            .map(|s| s.conditions.as_slice())
            .unwrap_or(&[])
            .iter()
            .find(|c| c.type_ == REPOSITORY_BOOTSTRAPPED_CONDITION && c.status == "False")
            .map(|c| c.reason.as_str());
        !prior_degraded || prior_reason != Some(reason)
    } else {
        // Without a streak the guarded write itself identifies the transition.
        true
    };
    if wrote && transition {
        failure.publish(ctx, &io::event_ref(repo), name).await;
        repo_seed::record_seed_failure(
            &ctx.metrics,
            repo.spec.seed.as_ref(),
            "Repository",
            namespace,
            name,
            seed_armed,
        );
        tracing::warn!(
            repo = %name,
            reason,
            "bootstrap Job failed; recycled it for retry"
        );
    }
    Ok(Action::requeue(requeue))
}

/// Park a non-retryable bootstrap verdict at terminal `Failed`
/// ([`io::FailureRoute::Terminal`]) — kstatus-Stalled (issue #245) so Flux
/// fails its health check fast instead of hanging until timeout. The guarded
/// write fires the Event + warn only on the real transition (the message is
/// stable, so re-reads are byte-stable no-ops — no hot loop, no Event spam).
#[allow(clippy::too_many_arguments)]
async fn park_terminal_bootstrap(
    ctx: &Context,
    repo: &Repository,
    namespace: &str,
    name: &str,
    api: &Api<Repository>,
    backend: &Backend,
    failure: &io::BootstrapFailure,
    seed_armed: bool,
) -> Result<Action> {
    let reason = failure.reason();
    let conditions = bootstrap_condition(repo, false, reason, &failure.condition_message());
    let conditions = repo_seed::seed_condition_fold(repo.metadata.generation, failure, &conditions);
    let conditions = io::set_ready(
        &conditions,
        repo.metadata.generation,
        io::ready_outcome_for_phase(&RepositoryPhase::Failed),
        reason,
        &failure.condition_message(),
    );
    let current = serde_json::to_value(&repo.status).ok();
    let wrote = io::patch_status_if_changed(
        api,
        name,
        current.as_ref(),
        serde_json::json!({
            "phase": "Failed",
            "backend": backend.kind_str(),
            "observedGeneration": repo.metadata.generation,
            "conditions": conditions,
        }),
    )
    .await?;
    if wrote {
        failure.publish(ctx, &io::event_ref(repo), name).await;
        repo_seed::record_seed_failure(
            &ctx.metrics,
            repo.spec.seed.as_ref(),
            "Repository",
            namespace,
            name,
            seed_armed,
        );
        tracing::warn!(repo = %name, reason, "repository bootstrap failed");
    }
    Ok(Action::requeue(Duration::from_secs(120)))
}

/// The strict-verdict reroute (#345 M4): a failed strict bootstrap whose verdict
/// is a retryable backend outage on a once-bootstrapped `Repository`
/// ([`io::BootstrapFailure::retryable_outage_for_bootstrapped`]) recycles the
/// Job and retries as `Degraded` instead of parking terminal `Failed` — and
/// feeds the SAME unified backend sensor the probe path uses
/// ([`health::reconcile_probe_failure`]), so `consecutiveProbeFailures` keeps
/// climbing across probe AND strict connect failures (the outage-duration
/// counter, and the M6 gauge's source). The streak increments once per real
/// retry completion (Job-completion-driven, ~one per backoff cycle — not a hot
/// loop). Requeues on [`health::strict_retry_backoff`]; the launch-side
/// [`health::strict_retry_holdoff`] in [`bootstrap_via_mover`] is what actually
/// enforces the cadence against watch-triggered reconciles.
#[allow(clippy::too_many_arguments)]
async fn recycle_bootstrap_outage(
    ctx: &Context,
    repo: &Repository,
    namespace: &str,
    name: &str,
    api: &Api<Repository>,
    backend: &Backend,
    job_name: &str,
    failure: &io::BootstrapFailure,
) -> Result<Action> {
    io::delete_mover_run(&ctx.client, namespace, job_name).await?;
    let reason = failure.reason();
    let kind = health::probe_failure_kind(failure);
    let now = chrono::Utc::now().to_rfc3339();
    let existing = repo
        .status
        .as_ref()
        .map(|s| s.conditions.clone())
        .unwrap_or_default();
    let threshold = kopiur_api::repository::RepositoryHealthProbeSpec::effective_failure_threshold(
        repo.spec.health.as_ref(),
    );
    // A strict connect failure is a SENSOR TICK, not an automatic phase flip:
    // the unified sensor folds BackendReachable + the streak, and the SAME
    // `breaker_verdict` as the probe path decides the phase. Below the
    // threshold (or under `onFailure: Alert`) the repository stays `Ready` —
    // hard-coding `Degraded` here bypassed the threshold, broke the Alert
    // contract, and skipped the trip metric/event, since the reverify-nudged
    // strict retry (not the probe timer) is the dominant real-world path into
    // the breaker (found by the repo_breaker e2e: trips_total stayed 0).
    let upd = health::reconcile_probe_failure(
        &existing,
        repo.status.as_ref().and_then(|s| s.health.as_ref()),
        kind,
        threshold,
        &now,
        repo.metadata.generation,
    );
    let verdict = health::breaker_verdict(
        upd.health.consecutive_probe_failures.unwrap_or(0),
        threshold,
        kopiur_api::repository::RepositoryHealthProbeSpec::effective_on_failure(
            repo.spec.health.as_ref(),
        ),
    );
    let p = health::probe_failure_phase(verdict, kind, probe_aware_reconcile_interval(repo));
    // Only an OPEN verdict records the failed re-bootstrap on `Bootstrapped`
    // (the recycle discipline); while the verdict keeps the repository `Ready`,
    // the `BackendReachable` sensor condition alone carries the story — a
    // `Ready` phase with `Bootstrapped=False` would contradict itself.
    let conditions = if p.opened {
        io::upsert_condition(
            &upd.conditions,
            crate::consts::REPOSITORY_BOOTSTRAPPED_CONDITION,
            false,
            reason,
            &failure.condition_message(),
            repo.metadata.generation,
        )
    } else {
        upd.conditions.clone()
    };
    let conditions = io::set_ready(
        &conditions,
        repo.metadata.generation,
        io::ready_outcome_for_phase(&p.phase),
        p.ready_reason,
        p.ready_message,
    );
    let current = serde_json::to_value(&repo.status).ok();
    let wrote = io::patch_status_if_changed(
        api,
        name,
        current.as_ref(),
        serde_json::json!({
            "phase": p.phase_str,
            "backend": backend.kind_str(),
            "observedGeneration": repo.metadata.generation,
            // Explicit-null patch (never `upd.health` directly): the merge must
            // retire `probeAttemptAt` — see `finalize_probe_failure`.
            "health": health::probe_failure_health_patch(&upd.health),
            "conditions": conditions,
        }),
    )
    .await?;
    // The unified sensor's own alert (threshold crossing / reason change) is
    // already once-per-episode by construction.
    if let Some(w) = upd.event {
        ctx.metrics
            .inc_health_probe_failure(namespace, name, "Repository", kind.label());
        if wrote {
            io::publish_warning_event(ctx, repo, w.reason, w.action, &w.message).await;
        }
    }
    // The breaker-trip Event + metric + the class Event (volatile stderr
    // detail) fire on the Open TRANSITION only — the streak++ makes `wrote`
    // true on EVERY retry, so gating on `wrote` alone would publish once per
    // cycle for a multi-day outage.
    if p.opened
        && wrote
        && repo.status.as_ref().and_then(|s| s.phase.as_ref()) != Some(&RepositoryPhase::Degraded)
    {
        failure.publish(ctx, &io::event_ref(repo), name).await;
        ctx.metrics
            .inc_breaker_trip("Repository", namespace, name, kind.label());
        io::publish_warning_event(
            ctx,
            repo,
            health::breaker_reason(kind),
            health::breaker_action(kind),
            &format!(
                "{} Last error: {}",
                health::breaker_open_message(kind),
                failure.condition_message()
            ),
        )
        .await;
        tracing::warn!(
            repo = %name,
            reason,
            "backend outage; repository marked Degraded, bootstrap will retry"
        );
    }
    let streak = upd.health.consecutive_probe_failures.unwrap_or(1);
    // Open: hop straight back into the strict retry loop, whose launch cadence
    // `strict_retry_holdoff` governs. StayReady: the probe timer / reverify
    // nudges drive the next sensor tick on `p.requeue`'s steady cadence; the
    // backoff keeps a floor under a rapid retry storm either way.
    let requeue = if p.opened {
        health::strict_retry_backoff(streak.saturating_sub(1))
    } else {
        p.requeue
    };
    Ok(Action::requeue(requeue))
}

/// Health-probe failure on an already-`Ready` `Repository` — the breaker's
/// sensor path. Folds the debounced `BackendReachable` condition + (on a
/// transition) a Warning event + metric, deletes the consumed Job, and applies
/// [`health::breaker_verdict`] to the post-fold streak:
///
/// * `StayReady` (below the threshold, or `onFailure: Alert`) — the phase stays
///   `Ready` (set explicitly so a stray `Initializing`/`Degraded` from an
///   earlier path self-heals) and backups keep running: alert-only, the
///   pre-#345 contract.
/// * `Open` (threshold crossed under the default `Degrade`) — the phase moves
///   to `Degraded`, pausing backups/maintenance/replication until a connect
///   succeeds; a stray `Degraded` must then NOT self-heal to `Ready` (only a
///   successful connect closes the breaker, via `health::success_fold`).
///
/// NEVER auto-recreates, under either verdict.
async fn finalize_probe_failure(
    ctx: &Context,
    repo: &Repository,
    api: &Api<Repository>,
    name: &str,
    job_name: &str,
    failure: &io::BootstrapFailure,
) -> Result<Action> {
    let namespace = repo
        .metadata
        .namespace
        .as_deref()
        .unwrap_or_default()
        .to_string();
    let kind = health::probe_failure_kind(failure);
    let existing = repo
        .status
        .as_ref()
        .map(|s| s.conditions.clone())
        .unwrap_or_default();
    let now = chrono::Utc::now().to_rfc3339();
    let threshold = kopiur_api::repository::RepositoryHealthProbeSpec::effective_failure_threshold(
        repo.spec.health.as_ref(),
    );
    let upd = health::reconcile_probe_failure(
        &existing,
        repo.status.as_ref().and_then(|s| s.health.as_ref()),
        kind,
        threshold,
        &now,
        repo.metadata.generation,
    );
    let verdict = health::breaker_verdict(
        upd.health.consecutive_probe_failures.unwrap_or(0),
        threshold,
        kopiur_api::repository::RepositoryHealthProbeSpec::effective_on_failure(
            repo.spec.health.as_ref(),
        ),
    );
    // The phase/conditions/requeue the verdict dictates — the pure, tested
    // `health::probe_failure_phase` mapping (StayReady self-heals a stray phase
    // back to Ready; Open writes the byte-stable breaker message and must NOT
    // self-heal — only a successful connect closes the breaker).
    let p = health::probe_failure_phase(verdict, kind, probe_aware_reconcile_interval(repo));
    // Layer the kstatus conditions on top (issue #245) so their
    // observedGeneration stays current; the probe detail rides the
    // `BackendReachable` condition already folded into `upd.conditions`.
    let conditions = io::set_ready(
        &upd.conditions,
        repo.metadata.generation,
        io::ready_outcome_for_phase(&p.phase),
        p.ready_reason,
        p.ready_message,
    );
    let current = serde_json::to_value(&repo.status).ok();
    let wrote = io::patch_status_if_changed(
        api,
        name,
        current.as_ref(),
        serde_json::json!({
            "phase": p.phase_str,
            // NOT `upd.health` directly: every field is `skip_serializing_if =
            // "Option::is_none"`, so the typed `None` for `probeAttemptAt` would be
            // ELIDED from this merge patch and the launch stamp would survive — leaving
            // the repo stuck `AwaitingResult` and making the next finished Job read as a
            // probe. `probe_failure_health_patch` emits the explicit RFC 7386 null.
            "health": health::probe_failure_health_patch(&upd.health),
            "conditions": conditions,
        }),
    )
    .await?;
    if let Some(w) = upd.event {
        ctx.metrics
            .inc_health_probe_failure(&namespace, name, "Repository", kind.label());
        if wrote {
            io::publish_warning_event(ctx, repo, w.reason, w.action, &w.message).await;
            tracing::warn!(repo = %name, reason = w.reason, "repository health probe raised an alert");
        }
    }
    // The breaker-trip Event + metric fire on the Open TRANSITION only (guarded
    // by `wrote` + the prior phase from the pre-reconcile object, matching the
    // event-on-transition discipline — a re-confirmed open never repeats them).
    // The Event carries the volatile last-error detail the byte-stable
    // condition message deliberately omits.
    if p.opened
        && wrote
        && repo.status.as_ref().and_then(|s| s.phase.as_ref()) != Some(&RepositoryPhase::Degraded)
    {
        ctx.metrics
            .inc_breaker_trip("Repository", &namespace, name, kind.label());
        io::publish_warning_event(
            ctx,
            repo,
            health::breaker_reason(kind),
            health::breaker_action(kind),
            &format!(
                "{} Last error: {}",
                health::breaker_open_message(kind),
                failure.condition_message()
            ),
        )
        .await;
        tracing::warn!(repo = %name, probe_kind = kind.label(), "repository marked Degraded: backend failed past failureThreshold");
    }
    // A probe consumes its Job exactly once, under either verdict; the requeue
    // is the steady probe cadence (StayReady) or the short hop into the strict
    // retry loop (Open — `health::strict_retry_holdoff` then governs it).
    delete_bootstrap_job(ctx, &namespace, job_name).await?;
    Ok(Action::requeue(p.requeue))
}

/// Delete a finished bootstrap Job + its result ConfigMap, tolerating a 404 (the
/// kube TTL controller may have reaped it first). Used to consume a probe Job
/// exactly once.
async fn delete_bootstrap_job(ctx: &Context, namespace: &str, job_name: &str) -> Result<()> {
    io::delete_mover_run(&ctx.client, namespace, job_name).await
}

/// The steady-state requeue for a `Repository`, shortened to the health-probe
/// cadence when the probe is enabled (so a sub-5m probe interval actually fires on
/// time, independent of `catalog.periodicRefresh`).
fn probe_aware_reconcile_interval(repo: &Repository) -> Duration {
    let base = catalog::reconcile_interval(repo.spec.catalog.as_ref());
    if kopiur_api::repository::RepositoryHealthProbeSpec::enabled(repo.spec.health.as_ref()) {
        base.min(
            kopiur_api::repository::RepositoryHealthProbeSpec::effective_interval(
                repo.spec.health.as_ref(),
            ),
        )
    } else {
        base
    }
}

/// Upsert the `Bootstrapped` condition onto the repository's existing conditions.
fn bootstrap_condition(
    repo: &Repository,
    status: bool,
    reason: &str,
    message: &str,
) -> Vec<k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition> {
    let existing = repo
        .status
        .as_ref()
        .map(|s| s.conditions.clone())
        .unwrap_or_default();
    io::upsert_condition(
        &existing,
        REPOSITORY_BOOTSTRAPPED_CONDITION,
        status,
        reason,
        message,
        repo.metadata.generation,
    )
}

/// Run the shared catalog scan ([`crate::catalog::scan`]) for a namespaced
/// `Repository` and reflect the outcome: the discovered-row count +
/// `lastRefreshAt` stamp on `status.catalog`, the repository-wide snapshot count
/// on `storageStats`, and the size gauge.
///
/// `listing` is the snapshot set to reconcile against: produced in-process for
/// the bare-path filesystem backend, or carried back from the bootstrap Job for
/// everything else. `total_snapshot_count` is the authoritative repository-wide
/// count (may exceed `listing.len()` when the Job capped the returned entries —
/// `coverage`, see [`catalog::coverage_for`]).
/// `foreign_prefilter_dropped` is the count the mover's foreign-suffix prefilter
/// already dropped before this scan ever saw `listing` (`0` when the repository has
/// no cluster identity, or `catalog.foreignSnapshots` isn't `Ignore` — the prefilter
/// is armed only then, see `bootstrap_work_spec`).
#[allow(clippy::too_many_arguments)]
async fn run_catalog_scan(
    ctx: &Context,
    repo: &Repository,
    namespace: &str,
    repo_name: &str,
    repo_uid: &str,
    listing: &[SnapshotListEntry],
    total_snapshot_count: i64,
    coverage: &catalog::ListingCoverage,
    foreign_prefilter_dropped: i64,
    // Logical bytes over the FULL listing, from the mover (#476): the capped
    // `listing` would under-count sources outside the window. `None` for the
    // in-process path (its listing is already complete) or an older mover.
    logical_bytes: Option<i64>,
) -> Result<()> {
    let owner_ref = io::owner_ref_for(repo, "Repository")?;
    let cluster = repo
        .spec
        .identity_defaults
        .as_ref()
        .and_then(|d| d.cluster.as_deref());
    let outcome = catalog::scan(
        ctx,
        catalog::ScanOwner::Repository {
            name: repo_name,
            namespace,
        },
        owner_ref,
        repo_uid,
        catalog::Placement::Namespace(namespace),
        cluster,
        repo.spec.catalog.as_ref(),
        listing,
        coverage,
    )
    .await;
    let outcome = match outcome {
        Ok(o) => o,
        Err(e) => {
            catalog::request_rescan_after_failed_scan(
                ctx,
                &repository_ref(repo),
                scan_requested_token(repo),
                scan_requested_honored(repo),
            )
            .await;
            return Err(e);
        }
    };
    let foreign_total = outcome.foreign + foreign_prefilter_dropped;

    // Logical bytes under management is recorded directly from kopia's data, both as
    // the metric gauge and as `storageStats.totalSizeBytes` (the integer form of the
    // human `total_size`), which backup preflight reads as `repository.sizeBytes`.
    let size_bytes = logical_bytes.unwrap_or_else(|| logical_bytes_under_management(listing));
    ctx.metrics
        .set_repo_size_bytes(namespace, repo_name, size_bytes);

    let api: Api<Repository> = Api::namespaced(ctx.client.clone(), namespace);
    let mut catalog_patch = serde_json::json!({
        "discoveredBackupCount": outcome.discovered,
        "lastRefreshAt": chrono::Utc::now().to_rfc3339(),
        "foreignSnapshotCount": foreign_total,
        "coverage": outcome.coverage,
    });
    // Retire a pending `catalog-scan-requested-at` token: ANY completed scan (not
    // just one the token itself triggered) honors it, since the request was for
    // "materialize the catalog", not "run a scan for this specific reason".
    // `scanRequestAttemptAt` is deliberately left as-is — equality retirement
    // (`token == honored`) makes it inert from here on regardless of its value.
    if let Some(token) = scan_requested_token(repo) {
        catalog_patch["scanRequestHonored"] = serde_json::Value::String(token.to_string());
    }
    io::patch_status(
        &api,
        repo_name,
        serde_json::json!({
            "catalog": catalog_patch,
            "storageStats": { "snapshotCount": total_snapshot_count, "totalSizeBytes": size_bytes },
        }),
    )
    .await?;
    Ok(())
}

/// `error_policy` for the `Repository` controller.
pub fn error_policy(obj: Arc<Repository>, err: &Error, ctx: Arc<Context>) -> Action {
    error_policy_for("Repository", obj.as_ref(), err, &ctx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use kopiur_kopia::{SnapshotSource, SnapshotStats};

    /// The stale-terminal-Job recycle gate: a spec edit must re-bootstrap even
    /// a terminally-`Failed` repository at once (not after the failed Job's
    /// TTL), while a Job stamped with the LIVE generation — the replacement
    /// launch itself — must always be consumed, success or failure, so a
    /// persistently-broken spec still parks `Failed` instead of livelocking.
    #[test]
    fn stale_bootstrap_job_recycles_only_older_generations() {
        // Old-generation terminal Job + edited spec ⇒ stale, recycle.
        assert!(stale_bootstrap_job(Some("2"), Some(3), None, None));
        // The replacement Job (stamped with the live generation) is never
        // stale — its failure result must reach finalize and park `Failed`.
        assert!(!stale_bootstrap_job(Some("3"), Some(3), None, None));
        // Pre-annotation Job (operator upgrade window): provenance unreadable,
        // fall through to the existing consume path.
        assert!(!stale_bootstrap_job(None, Some(3), None, None));
        // No live generation (never set by the apiserver in practice): inert.
        assert!(!stale_bootstrap_job(Some("2"), None, None, None));
        // Garbage stamp: controller-written annotation was rewritten; a fresh
        // bootstrap is the safe read.
        assert!(stale_bootstrap_job(
            Some("not-a-number"),
            Some(3),
            None,
            None
        ));
    }

    /// #435: an `allow-reinitialize` ack bumps no generation, so the ack stamp
    /// is the only thing that can recycle a terminal "reinitialize blocked" Job
    /// promptly instead of at the kube TTL.
    #[test]
    fn stale_bootstrap_job_recycles_on_a_newly_applied_reinitialize_ack() {
        // The Job that reported the block was launched with no ack; the user has
        // now applied one ⇒ stale, recycle and relaunch as a real create.
        assert!(stale_bootstrap_job(Some("3"), Some(3), None, Some("U1")));
        // The Job launched WITH that ack is the ack'd run itself — never stale,
        // or the run would be recycled before its result could be consumed.
        assert!(!stale_bootstrap_job(
            Some("3"),
            Some(3),
            Some("U1"),
            Some("U1")
        ));
        // A second, different ack (the pin rotated and the user acked again)
        // recycles the Job launched for the previous one.
        assert!(stale_bootstrap_job(
            Some("3"),
            Some(3),
            Some("U1"),
            Some("U2")
        ));

        // THE `is_some()` GUARD. Right after a successful ack'd re-initialize the
        // pin is U2, so the still-applied `U1` annotation is no longer valid and
        // `live_ack` is `None` — while the GOOD Job is still stamped `U1`. A bare
        // `live != stamped` would recycle that Job and throw away the catalog
        // listing nothing has consumed yet.
        assert!(!stale_bootstrap_job(Some("3"), Some(3), Some("U1"), None));
        // ...and the generation half still decides when there is no live ack.
        assert!(stale_bootstrap_job(Some("2"), Some(3), Some("U1"), None));
    }

    /// #435: only an `Allowed { via_reinit_ack: true }` gate yields a stampable
    /// ack — everything else, including an ordinary first bootstrap, must stamp
    /// nothing so ordinary Jobs stay byte-identical to pre-#435.
    #[test]
    fn valid_reinit_ack_is_only_the_acked_gate() {
        use health::CreateGate::*;
        assert_eq!(
            valid_reinit_ack(
                Allowed {
                    via_reinit_ack: true
                },
                Some("U1")
            ),
            Some("U1")
        );
        assert_eq!(
            valid_reinit_ack(
                Allowed {
                    via_reinit_ack: false
                },
                Some("U1")
            ),
            None
        );
        assert_eq!(valid_reinit_ack(PinnedOnceReady, Some("U1")), None);
        assert_eq!(
            valid_reinit_ack(DisabledBySpec { also_pinned: true }, Some("U1")),
            None
        );

        let stamped = bootstrap_reinit_ack_annotation(Some("U1"));
        assert_eq!(
            stamped.get(crate::consts::BOOTSTRAP_REINIT_ACK_ANNOTATION),
            Some(&"U1".to_string())
        );
        assert!(bootstrap_reinit_ack_annotation(None).is_empty());
    }

    /// #414: `probe_only` rides the bootstrap op verbatim, so a probe-style
    /// launch with no catalog work due skips the O(snapshots) listing in the
    /// mover — and any other launch keeps the full run.
    #[test]
    fn the_bootstrap_work_spec_threads_probe_only() {
        use kopiur_api::backend::FilesystemBackend;
        let backend = Backend::Filesystem(FilesystemBackend {
            path: "/repo".into(),
            volume: None,
        });
        let build = |probe_only: bool| {
            let spec = bootstrap_work_spec(
                &backend,
                "nas",
                "billing",
                true,
                None,
                None,
                false,
                true,
                probe_only,
                None,
                Default::default(),
                None,
                ForeignSnapshots::Fallback,
                false,
                true,
                false,
                None,
                None,
                None,
            );
            match spec.operation {
                Operation::BootstrapRepository(op) => op,
                other => panic!("expected BootstrapRepository, got {other:?}"),
            }
        };
        assert!(build(true).probe_only);
        assert!(!build(false).probe_only);
    }

    /// #380: the seed payload rides the bootstrap op, and only when armed.
    #[test]
    fn the_bootstrap_work_spec_carries_the_seed_payload_only_when_one_is_armed() {
        use kopiur_api::backend::FilesystemBackend;
        use kopiur_mover::workspec::{SeedConnectSource, SeedModeSpec, SeedOpSpec};
        let backend = Backend::Filesystem(FilesystemBackend {
            path: "/repo".into(),
            volume: None,
        });
        let build = |read_only: bool, seed: Option<SeedOpSpec>| {
            let spec = bootstrap_work_spec(
                &backend,
                "nas",
                "billing",
                true,
                None,
                None,
                false,
                true,
                false,
                None,
                Default::default(),
                None,
                ForeignSnapshots::Fallback,
                read_only,
                true,
                false,
                None,
                None,
                seed,
            );
            match spec.operation {
                Operation::BootstrapRepository(op) => op,
                other => panic!("expected BootstrapRepository, got {other:?}"),
            }
        };
        // No seed armed: the wire shape is byte-identical to pre-#380 — the key
        // is absent entirely, so an older mover parses what we write.
        let plain = build(false, None);
        assert!(plain.seed.is_none());
        let json = serde_json::to_value(&plain).expect("serialize");
        assert!(
            json.as_object().expect("object").get("seed").is_none(),
            "an unarmed bootstrap must not put `seed` on the wire at all"
        );

        // Armed: the payload rides verbatim, resume included.
        let op = SeedOpSpec {
            from: SeedConnectSource::Backend(Box::new(
                kopiur_mover::workspec::RepositoryConnect::Filesystem {
                    path: "/mirror".into(),
                },
            )),
            source_description: "Filesystem".into(),
            sync: None,
            migrate: None,
            allow_empty_source: false,
            resume: true,
            replica_throttle: Default::default(),
        };
        let armed = build(false, Some(op.clone()));
        let carried = armed.seed.expect("the seed rides the op");
        assert_eq!(carried.mode(), SeedModeSpec::Blob);
        assert!(carried.resume);
        assert_eq!(carried.source_description, "Filesystem");

        // A ReadOnly repository never carries one. Admission refuses
        // `spec.seed` with `mode: ReadOnly` outright (a read-only repository
        // refuses every write, so the seed could never complete), and the
        // caller's `seed_armed` is the only source of this value — so the two
        // are never both set. Pinned here as the belt to that brace.
        let read_only = build(true, None);
        assert!(read_only.read_only);
        assert!(read_only.seed.is_none());
    }

    /// #380: a `spec.seed` edit while a seeding Job is in flight. The running
    /// Job is NOT killed — it finishes, and its result is discarded as stale by
    /// the existing generation machinery, so the next pass launches a fresh
    /// seed for the live spec. The seed-attempt marker survives, so that fresh
    /// launch RESUMES rather than reporting the AlreadyInitialized no-op over
    /// whatever the interrupted attempt left at the backend.
    #[test]
    fn editing_spec_seed_mid_flight_discards_the_in_flight_result_as_stale() {
        // The Job was stamped with the pre-edit generation; the edit bumped it.
        assert!(stale_bootstrap_job(Some("4"), Some(5), None, None));
        // Its replacement (stamped with the live generation) is consumed
        // normally — success or failure — so a persistently-broken seed spec
        // still surfaces instead of livelocking.
        assert!(!stale_bootstrap_job(Some("5"), Some(5), None, None));
        // And the marker is what makes the relaunch a RESUME.
        let marker = kopiur_api::seed::SeedStatus {
            started_at: Some("2026-08-17T00:00:00Z".into()),
            ..Default::default()
        };
        assert!(kopiur_api::seed::seed_resume(true, Some(&marker)));
    }

    #[test]
    fn bootstrap_generation_annotation_stamps_the_launch_generation() {
        let a = bootstrap_generation_annotation(Some(7));
        assert_eq!(
            a.get(crate::consts::BOOTSTRAP_GENERATION_ANNOTATION)
                .map(String::as_str),
            Some("7")
        );
        assert!(bootstrap_generation_annotation(None).is_empty());
    }

    /// #798: the launch stamps the password Secret revision on the Job, and a
    /// finished Job gives exactly that revision back — nothing when the launch
    /// had none, or when the Job predates the stamp.
    #[test]
    fn the_credential_version_round_trips_through_the_bootstrap_job() {
        let stamped = bootstrap_credential_annotation(Some("8841"));
        assert_eq!(
            stamped
                .get(crate::consts::BOOTSTRAP_CREDENTIAL_VERSION_ANNOTATION)
                .map(String::as_str),
            Some("8841")
        );
        assert_eq!(
            io::bootstrap_job_credential_version(Some(&stamped)),
            Some("8841")
        );

        assert!(bootstrap_credential_annotation(None).is_empty());
        assert!(bootstrap_credential_annotation(Some("")).is_empty());

        // A Job launched before the stamp existed carries only the others.
        let old_job = bootstrap_generation_annotation(Some(7));
        assert_eq!(io::bootstrap_job_credential_version(Some(&old_job)), None);
        assert_eq!(io::bootstrap_job_credential_version(None), None);
        let empty = BTreeMap::from([(
            crate::consts::BOOTSTRAP_CREDENTIAL_VERSION_ANNOTATION.to_string(),
            String::new(),
        )]);
        assert_eq!(io::bootstrap_job_credential_version(Some(&empty)), None);
    }

    fn entry(id: &str) -> SnapshotListEntry {
        SnapshotListEntry {
            id: id.into(),
            source: SnapshotSource {
                host: "h".into(),
                user_name: "u".into(),
                path: "/p".into(),
            },
            description: String::new(),
            start_time: Utc::now(),
            end_time: Utc::now(),
            stats: SnapshotStats::default(),
            root_entry: None,
            retention_reason: vec![],
            tags: Default::default(),
            incomplete: None,
        }
    }

    fn entry_sized(
        id: &str,
        path: &str,
        end: chrono::DateTime<Utc>,
        size: u64,
    ) -> SnapshotListEntry {
        let mut e = entry(id);
        e.source.path = path.into();
        e.end_time = end;
        e.stats.total_size = size;
        e
    }

    #[test]
    fn logical_bytes_sums_newest_snapshot_per_source() {
        let t0 = Utc::now();
        let t1 = t0 + chrono::Duration::seconds(10);
        let listing = vec![
            // Source /a: older 100, newer 150 → counts 150 (not 250).
            entry_sized("a-old", "/a", t0, 100),
            entry_sized("a-new", "/a", t1, 150),
            // Source /b: single snapshot 40.
            entry_sized("b", "/b", t0, 40),
        ];
        assert_eq!(logical_bytes_under_management(&listing), 190);
        assert_eq!(logical_bytes_under_management(&[]), 0);
    }

    #[test]
    fn catalog_window_override_only_ever_shrinks_the_window() {
        let ann = |v: &str| {
            std::collections::BTreeMap::from([(
                crate::consts::INTERNAL_CATALOG_WINDOW_ANNOTATION.to_string(),
                v.to_string(),
            )])
        };
        assert_eq!(catalog_window_override(&ann("2")), Some(2));
        assert_eq!(catalog_window_override(&ann(" 7 ")), Some(7));
        let max = kopiur_mover::bootstrap::MAX_RETURNED_SNAPSHOTS.to_string();
        assert_eq!(catalog_window_override(&ann(&max)), Some(1000));
        for bad in ["0", "1001", "99999999", "-3", "two", ""] {
            assert_eq!(catalog_window_override(&ann(bad)), None, "{bad:?}");
        }
        assert_eq!(catalog_window_override(&Default::default()), None);
    }

    #[test]
    fn bootstrap_work_spec_arms_the_prefilter_only_under_cluster_mode_and_ignore() {
        // M5: mirrors `cluster_repository`'s identical rule — the mover's
        // foreign-suffix prefilter is armed only when there IS a cluster identity
        // AND the effective policy is `Ignore` (never under `Fallback`, which needs
        // the entries back so the scan can count them).
        use kopiur_api::backend::FilesystemBackend;
        let backend = Backend::Filesystem(FilesystemBackend {
            path: "/repo".into(),
            volume: None,
        });
        let prefilter = |cluster: Option<&str>, foreign: ForeignSnapshots| {
            let spec = bootstrap_work_spec(
                &backend,
                "nas",
                "billing",
                true,
                None,
                None,
                false,
                true,
                false,
                None,
                Default::default(),
                cluster,
                foreign,
                false,
                true,
                false,
                None,
                None,
                None,
            );
            match spec.operation {
                Operation::BootstrapRepository(op) => op.catalog_foreign_prefilter_cluster,
                other => panic!("expected BootstrapRepository, got {other:?}"),
            }
        };

        // No cluster identity: never armed, regardless of the foreign policy.
        assert_eq!(prefilter(None, ForeignSnapshots::Ignore), None);
        assert_eq!(prefilter(None, ForeignSnapshots::Fallback), None);
        // Cluster identity + Fallback: must not prefilter.
        assert_eq!(prefilter(Some("east"), ForeignSnapshots::Fallback), None);
        // Cluster identity + Ignore: armed with the cluster suffix.
        assert_eq!(
            prefilter(Some("east"), ForeignSnapshots::Ignore),
            Some("east".to_string())
        );
        // Empty-string cluster behaves like unset (matches classify_hostname's rule).
        assert_eq!(prefilter(Some(""), ForeignSnapshots::Ignore), None);
    }

    /// M6: the bootstrap work spec's maintenance-owner gating matrix. Column
    /// legend: (read_only, maintenance_enabled, foreign_maintenance, cluster).
    #[test]
    fn bootstrap_work_spec_maintenance_owner_gating_matrix() {
        use kopiur_api::backend::FilesystemBackend;
        use kopiur_mover::workspec::RestampPolicy;
        let backend = Backend::Filesystem(FilesystemBackend {
            path: "/repo".into(),
            volume: None,
        });
        let build = |read_only: bool, enabled: bool, foreign_m: bool, cluster: Option<&str>| {
            let spec = bootstrap_work_spec(
                &backend,
                "nas",
                "billing",
                true,
                None,
                None,
                false,
                true,
                false,
                None,
                Default::default(),
                cluster,
                ForeignSnapshots::Fallback,
                read_only,
                enabled,
                foreign_m,
                None,
                None,
                None,
            );
            match spec.operation {
                Operation::BootstrapRepository(op) => op,
                other => panic!("expected BootstrapRepository, got {other:?}"),
            }
        };

        // Default (writable, enabled, no foreign, no cluster): stamp exactly
        // as before M6 — AnyStale, the legacy lease's owner, no aliases,
        // read-write connect.
        let op = build(false, true, false, None);
        assert_eq!(
            op.maintenance_owner.as_deref(),
            Some("kopiur@kopiur-billing-nas")
        );
        assert_eq!(op.restamp_policy, RestampPolicy::AnyStale);
        assert!(op.maintenance_owner_aliases.is_empty());
        assert!(!op.read_only);

        // Cluster set: cluster-qualified owner, OwnFormatsOnly, legacy alias.
        let op = build(false, true, false, Some("east"));
        assert_eq!(
            op.maintenance_owner.as_deref(),
            Some("kopiur@kopiur.east.billing.nas")
        );
        assert_eq!(op.restamp_policy, RestampPolicy::OwnFormatsOnly);
        assert_eq!(
            op.maintenance_owner_aliases,
            vec!["kopiur@kopiur-billing-nas".to_string()]
        );
        assert!(!op.read_only);

        // ReadOnly: NO owner stamp at all (the consumer-clobbers-owner fix)
        // AND a --readonly connect, with or without cluster.
        for cluster in [None, Some("east")] {
            let op = build(true, true, false, cluster);
            assert_eq!(op.maintenance_owner, None, "cluster={cluster:?}");
            assert!(op.read_only, "cluster={cluster:?}");
            assert!(
                op.maintenance_owner_aliases.is_empty(),
                "cluster={cluster:?}"
            );
        }

        // Maintenance disabled: no stamp, but still a read-write connect
        // (the repo itself is writable; only owner-stamping is opted out).
        let op = build(false, false, false, Some("east"));
        assert_eq!(op.maintenance_owner, None);
        assert!(!op.read_only);

        // Foreign (externally-authored) Maintenance covers the repo: its
        // ownership.owner has no relation to ours — never stamp.
        let op = build(false, true, true, None);
        assert_eq!(op.maintenance_owner, None);
        assert!(!op.read_only);
    }
}
