//! The in-process bare-path filesystem arm, once for both repository kinds
//! (WI-26; arbiter verdict CTL-C-2).
//!
//! The controller may run kopia in-process for the FILESYSTEM backend only
//! (ADR §5.4 permits short idempotent ops; a *bare-path* filesystem repo is
//! reachable from the controller's own filesystem via a hostPath/shared mount,
//! or in the e2e harness). A filesystem repo backed by a PVC or an inline NFS
//! export is NOT reachable in-process and bootstraps in a mover Job instead.
//!
//! Both kinds get the whole arm: the maintenance-owner stamp/self-heal
//! ([`owner`]), index-blob health (`IndexBlobHealth`, `storageStats.indexBlobCount`,
//! the transition Warning), and a maintenance projection fed the conditions
//! computed and patched in THIS pass — the cluster copy used to skip the first
//! two and feed the projection the stale cached conditions.

use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use kube::Api;
use kube::runtime::controller::Action;

use kopiur_api::RepositoryPhase;
use kopiur_api::backend::FilesystemBackend;
use kopiur_api::common::CatalogBounds;
use kopiur_kopia::{
    CacheTuning, ConnectSpec, CreateOptions, DirectClient, KopiaClient, KopiaError,
};
use kopiur_mover::bootstrap::{CreateGrant, should_attempt_create};

use super::catalog_scan::run_catalog_scan;
use super::shared::RepoObject;
use super::status;
use crate::catalog;
use crate::context::Context;
use crate::error::{Error, Result, TERMINAL_HEARTBEAT};
use crate::health;
use crate::io;

pub(crate) mod owner;
mod storage;

#[cfg(test)]
mod tests;

/// Connect (and, when permitted, create) a bare-path filesystem repository
/// in-process, then reflect it: phase/uniqueId, the maintenance owner,
/// index-blob health, the catalog scan and the managed Maintenance.
pub(crate) async fn reconcile_filesystem<R: RepoObject>(
    ctx: &Context,
    repo: &R,
    name: &str,
    api: &Api<R>,
    fs: &FilesystemBackend,
) -> Result<Action> {
    // The credential Secret's namespace: the repository's own, or — cluster-
    // scoped — the reference's explicit one, else the operator's.
    let secret_ns = repo.job_namespace(ctx)?;
    // Read the password Secret up front (one cheap GET). We need it to connect
    // anyway, and its `resourceVersion` drives the hard-stop below: a credential
    // fix after a terminal failure does NOT bump `metadata.generation`, so the
    // gate must also key on the Secret revision.
    let route = repo.any().route()?;
    let creds = io::repo_credentials(storage::opened_in_process(&route)?.encryption());
    let (password, cred_version) =
        io::read_repo_credential(&ctx.client, &secret_ns, &creds).await?;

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
    let pinned_unique_id = repo.pinned_unique_id();
    let pinned_unique_id = pinned_unique_id.as_deref();
    let create_gate = health::create_gate_for(
        &route,
        repo.any().create_enabled(),
        pinned_unique_id,
        repo.reinit_ack_raw(),
    );
    // Two locks on the ack (`health::reinit_requested`): the phase — on a
    // healthy repository a standing ack must be a complete no-op, never a
    // nudge that re-opens the backend on every reconcile and (review C1)
    // never a create permission — and the parked VERDICT: the ack acts only
    // once kopiur has itself observed "backend reachable, repository absent"
    // for this pin (wave 2, finding 1a), so an ack left in Git cannot
    // re-initialize over a later unbound mount or a recreated empty path.
    let phase_is_ready = repo.any().phase() == Some(&RepositoryPhase::Ready);
    let arming = health::reinit_ack_arming(repo.any().conditions());
    let reinit_requested = health::reinit_requested(
        phase_is_ready,
        super::bootstrap::valid_reinit_ack(create_gate, pinned_unique_id).is_some(),
        &arming,
    );
    // Create permission is the PHASE-GATED decision, never the raw gate.
    let effective_create = health::effective_create(create_gate, reinit_requested);
    // #830: a fresh reverify token on a terminally-`Failed` repository is the
    // human's retry button (see `catalog::reverify_request`).
    let retry_requested = catalog::reverify_request(
        repo.reverify_token(),
        repo.status_last_reverify_at(),
        repo.any().phase(),
        catalog::stalled_since(repo.any().conditions()).as_deref(),
    ) == catalog::ReverifyRequest::RetryTerminal;
    if io::terminal_gate_holds(
        repo.any().phase(),
        repo.any().observed_generation(),
        repo.meta().generation,
        repo.any().resolved_credential_version(),
        &cred_version,
        reinit_requested,
        retry_requested,
    ) {
        return Ok(Action::requeue(TERMINAL_HEARTBEAT));
    }

    let client = ctx
        .kopia
        .build([(kopiur_api::creds::KOPIA_PASSWORD_ENV.to_string(), password)]);
    let spec = ConnectSpec::Filesystem {
        path: fs.path.clone().into(),
    };

    // Create-time-fixed format knobs (encryption/splitter/hash/ECC), resolved from
    // spec.create and honored only on actual create (ADR-0005 §13(a)). Immutable
    // post-create (§7).
    let create_opts =
        kopiur_mover::workspec::CreateOptionsSpec::from_create(repo.spec_create()).to_kopia();
    let opened = connect_or_create(&client, &spec, effective_create.grant(), &create_opts).await;
    let Opened { session, created } = match opened {
        Ok(opened) => opened,
        Err(e) => {
            return write_connect_failure(
                ctx,
                repo,
                name,
                api,
                &cred_version,
                effective_create.block,
                e,
            )
            .await;
        }
    };

    // Status: phase/uniqueId/backend/resolvedCredentialVersion.
    let status = session.repository_status().await?;
    owner::stamp_maintenance_owner(ctx, repo, name, &secret_ns, &session, created).await;

    // Index-blob health (ADR-0005 §13): count the index blobs (best-effort) and
    // fold the IndexBlobHealth condition into the conditions we pass on to
    // `ensure_maintenance` (a status patch replaces the whole conditions array,
    // so there must be a single source of truth). The Warning event fires only
    // on the transition into unhealthy.
    let index_blob_count = match session.index_blob_count().await {
        Ok(n) => Some(n),
        Err(e) => {
            tracing::warn!(class = %e.class(), "could not read index blob count; skipping index-blob health");
            None
        }
    };
    let ReadyPatch {
        mut status_patch,
        conditions,
        index_blob_event,
    } = ready_patch(
        repo,
        &status.unique_id_hex,
        &cred_version,
        index_blob_count,
        &chrono::Utc::now().to_rfc3339(),
    );
    // Non-blocking MassDeletionHeld condition from the live Snapshot store
    // (mirrors IndexBlobHealth), folded into the same conditions array.
    let conditions = status::fold_mass_deletion(ctx, repo, &conditions).await;
    let conditions = ready_conditions(&conditions, repo.meta().generation);
    status_patch["conditions"] = serde_json::to_value(&conditions).unwrap_or_default();
    let current = repo.status_json();
    io::patch_status_if_changed(api, name, current.as_ref(), status_patch).await?;
    if let Some(w) = index_blob_event {
        io::publish_warning_event(ctx, repo, w.reason, w.action, &w.message).await;
    }

    // Catalog scan on the `catalog.refreshInterval` cadence — or immediately on
    // a spec change (`scan_due`'s generation arm: a `catalog.retain` edit must
    // expire rows NOW, not at the next timed refresh): a bare-path filesystem
    // repo re-lists in-process (cheap), materializing/expiring discovered
    // Snapshots per `catalog.retain` (placed per the kind's
    // [`RepoObject::placement`]). Gating the scan also gates the `lastRefreshAt`
    // write, so a Ready repo's status is byte-stable between refreshes (no
    // self-triggered reconcile hot-loop).
    let interval = CatalogBounds::effective_refresh_interval(repo.spec_catalog());
    let scan_outcome = if catalog::scan_due(
        repo.meta().generation,
        repo.any().observed_generation(),
        repo.last_refresh_at(),
        interval,
        CatalogBounds::periodic_refresh_enabled(repo.spec_catalog()),
        repo.scan_requested_token(),
        repo.scan_requested_honored(),
        chrono::Utc::now(),
    ) {
        match session.snapshot_list(None).await {
            Ok(listing) => {
                let total = listing.len() as i64;
                run_catalog_scan(
                    ctx,
                    repo,
                    name,
                    &listing,
                    total,
                    &catalog::ListingCoverage::Complete,
                    0,
                    None,
                )
                .await
            }
            Err(e) => {
                // A failed listing spends the generation arm too; ask for a
                // retry exactly as a failed scan does.
                catalog::request_rescan_after_failed_scan(
                    ctx,
                    &repo.repository_ref(),
                    repo.scan_requested_token(),
                    repo.scan_requested_honored(),
                )
                .await;
                Err(e.into())
            }
        }
    } else {
        Ok(())
    };

    // Now that the repo is Ready, ensure its managed Maintenance exists
    // (default-on) and surface the MaintenanceConfigured condition. Built on the
    // `conditions` we just patched (Ready/Connected, IndexBlobHealth), NOT the
    // stale cached object — both writes replace the whole array, so the cached
    // copy would drop what this pass wrote. §11: a ReadOnly repository runs no
    // maintenance (it serves restores only); the projection skips it.
    status::ensure_repo_maintenance(ctx, repo, name, api, &conditions).await;
    // Surfaced only now, so a failed scan (e.g. `CatalogExpiryIncomplete` while
    // reclaiming a large post-#476 backlog) doesn't also block the maintenance
    // projection — the same order as the mover path.
    scan_outcome?;
    Ok(Action::requeue(catalog::reconcile_interval(
        repo.spec_catalog(),
    )))
}

/// What [`connect_or_create`] opened.
struct Opened {
    session: DirectClient,
    /// Whether THIS call created the repository (mirrors the mover's own `created`
    /// flag, `crates/mover/src/flow/bootstrap.rs`): the maintenance-owner stamp needs
    /// the real distinction, not a hardcoded assumption.
    created: bool,
}

/// Idempotent connect; create on first use when enabled AND the failure does
/// not indicate an existing repo (auth/locked) — the same safe gate the
/// bootstrap mover applies (never recreate over data).
async fn connect_or_create(
    client: &KopiaClient,
    spec: &ConnectSpec,
    grant: CreateGrant,
    create_opts: &CreateOptions,
) -> Result<Opened, KopiaError> {
    let cache = CacheTuning::default();
    let err = match client.repository_connect(spec, cache).await {
        Ok(session) => {
            return Ok(Opened {
                session,
                created: false,
            });
        }
        Err(e) => e,
    };
    // Part A: never auto-create over a once-`Ready` repository (pinned
    // `uniqueId`). A wiped/unreachable backend must surface as a failure,
    // never a silent fresh empty repo — re-create is a deliberate action.
    //
    // The same typed grant + proven-empty check the mover applies (wave 2,
    // finding 1b): an acked create needs kopia's "repository not
    // initialized" on stderr, or a missing mount reported as a plain
    // `NotFound` would be created over and re-pinned.
    let uninitialized = err
        .stderr_tail()
        .is_some_and(kopiur_kopia::notfound_is_uninitialized);
    if !should_attempt_create(grant, err.class(), uninitialized) {
        return Err(err);
    }
    client.repository_create(spec, cache, create_opts).await?;
    let session = client.repository_connect(spec, cache).await?;
    Ok(Opened {
        session,
        created: true,
    })
}

/// A failed in-process connect/create: `Degraded` (retryable) or terminal
/// `Failed`, a stable condition message, and the Warning Event on the real
/// transition only.
async fn write_connect_failure<R: RepoObject>(
    ctx: &Context,
    repo: &R,
    name: &str,
    api: &Api<R>,
    cred_version: &str,
    create_block: Option<kopiur_mover::workspec::CreateBlock>,
    e: KopiaError,
) -> Result<Action> {
    let class = e.class();
    let retryable = class.is_retryable();
    // #435: a wiped backend under a pinned `uniqueId` gets the re-initialize
    // hint, not a bare `NotFound`. Routed through the SAME `BootstrapFailure`
    // the mover path uses, so the reason/message/event trio has exactly one
    // producer. A cluster-scoped repository passes no namespace, so its
    // `kubectl annotate` command carries no `-n`.
    let reinit_block = health::inprocess_reinitialize_block(
        create_block,
        &e,
        R::KIND_STR,
        name,
        repo.referrer_ns(),
        repo.pinned_unique_id().as_deref(),
    );
    // Reserve `Failed` (terminal, gated) for non-retryable classes; a retryable
    // backend blip is `Degraded` and keeps retrying on the 30 s transient
    // cadence. (`NotFound` is never retryable, so a reinitialize block always
    // lands terminal.)
    let (phase, phase_enum) = if retryable {
        ("Degraded", RepositoryPhase::Degraded)
    } else {
        ("Failed", RepositoryPhase::Failed)
    };
    let (reason, message) = match reinit_block.as_ref() {
        Some(failure) => (failure.reason(), failure.condition_message()),
        None => (class.as_str(), class.summary().to_string()),
    };
    // Stable, volatile-free condition message — the full stderr (with its
    // per-attempt temp filename) goes to the Event only, so the persisted status
    // is byte-identical across repeated failures and the guarded write below
    // becomes a true no-op.
    let conditions = status::bootstrap_condition(repo, false, reason, &message);
    // kstatus conditions so Flux sees a retryable connect as Reconciling and a
    // terminal one as Stalled, never a frozen Ready/Suspended (issue #245).
    let conditions = io::set_ready(
        &conditions,
        repo.meta().generation,
        io::ready_outcome_for_phase(&phase_enum),
        reason,
        &message,
    );
    let current = repo.status_json();
    let mut failure_patch = serde_json::json!({
        "phase": phase,
        "backend": "Filesystem",
        "observedGeneration": repo.meta().generation,
        // Pin the Secret revision we just failed with, so a later content
        // fix (same generation) reopens the hard-stop gate.
        "resolvedCredentialVersion": cred_version,
        "conditions": conditions,
    });
    // Retire a reverify token this connect consumed (#830): a failed retry is
    // still an honored request, or the reopened gate would retry every pass.
    if let Some(token) = repo.reverify_token() {
        failure_patch["lastReverifyAt"] = serde_json::Value::String(token.to_string());
    }
    let wrote = io::patch_status_if_changed(api, name, current.as_ref(), failure_patch).await?;
    // Fire the Warning Event only on a real transition (not on every requeue) —
    // it carries the full stderr for `kubectl describe`.
    if wrote {
        match reinit_block.as_ref() {
            Some(failure) => failure.publish(ctx, &io::event_ref(repo), name).await,
            None => {
                io::publish_backend_failure(ctx, &io::event_ref(repo), name, class, &e.to_string())
                    .await
            }
        }
    }
    if retryable {
        // Transient: surface as an Err so error_policy requeues at the 30 s
        // cadence and we keep trying.
        Err(Error::Kopia(e))
    } else {
        // Terminal: status is written; stop. The gate above makes subsequent
        // wakes no-ops until the spec changes.
        Ok(Action::requeue(TERMINAL_HEARTBEAT))
    }
}

/// The healthy in-process pass's status body before the mass-deletion fold
/// and the kstatus Ready layer. Pure.
pub(crate) struct ReadyPatch {
    /// `phase: Ready`, `uniqueId`, the credential pin, index-blob
    /// `storageStats`, the reverify stamp, and the kind's
    /// [`RepoObject::extra_status`].
    pub status_patch: serde_json::Value,
    /// The existing conditions with `IndexBlobHealth` folded in.
    pub conditions: Vec<Condition>,
    /// The too-many-index-blobs Warning, on the transition into unhealthy only.
    pub index_blob_event: Option<health::IndexBlobWarning>,
}

/// Build the [`ReadyPatch`] for a successful in-process connect. Pure.
///
/// `index_blob_count` is best-effort: `None` (the count could not be read)
/// leaves the prior condition and count untouched. When present it stamps
/// `storageStats.indexBlobCount` plus WHEN it was observed (#458), via
/// `index_blob_count_stamp`, because this arm re-counts on every reconcile and
/// minting a fresh `now` each time would make the status always-changed and
/// this reconcile a hot loop.
pub(crate) fn ready_patch<R: RepoObject>(
    repo: &R,
    unique_id: &str,
    cred_version: &str,
    index_blob_count: Option<i64>,
    now: &str,
) -> ReadyPatch {
    let mut conditions = repo.conditions();
    let mut index_blob_event = None;
    let mut status_patch = serde_json::json!({
        "phase": "Ready",
        "backend": "Filesystem",
        "uniqueId": unique_id,
        "observedGeneration": repo.meta().generation,
        "resolvedCredentialVersion": cred_version,
    });
    // Kind-only fields (`ClusterRepository.status.allowedNamespaceCount`).
    for (key, value) in repo.extra_status() {
        status_patch[key] = value;
    }
    if let Some(count) = index_blob_count {
        let threshold = repo.any().index_blob_warn_threshold();
        let upd = health::reconcile_index_blob_health(
            &conditions,
            count,
            threshold,
            repo.meta().generation,
        );
        conditions = upd.conditions;
        index_blob_event = upd.event;
        let prior = health::prior_index_blob_observation(repo.any().storage_stats());
        status_patch["storageStats"] = serde_json::json!({
            "indexBlobCount": count,
            "indexBlobCountAt": health::index_blob_count_stamp(
                prior.map(|(c, _)| c),
                prior.and_then(|(_, at)| at),
                count,
                now,
            ),
        });
    }
    // Record a `Snapshot`'s reverify nudge as honored. Unlike the mover
    // bootstrap path, this in-process arm re-probes on every reconcile (the
    // connect above) and the annotation patch already retriggered us — so the
    // re-probe is implicit. We only stamp `lastReverifyAt` so the once-honored
    // token is observable in status and consistent with the mover path.
    if let Some(token) = repo.reverify_token()
        && repo.status_last_reverify_at() != Some(token)
    {
        status_patch["lastReverifyAt"] = serde_json::Value::String(token.to_string());
    }
    ReadyPatch {
        status_patch,
        conditions,
        index_blob_event,
    }
}

/// Layer the kstatus Ready conditions for the healthy bare-path repo (issue
/// #245) onto `conditions` — even when no index-blob count was read, so a
/// resume clears the suspend branch's stale Ready/Reconciling/Suspended entries
/// and Flux `wait: true` passes. The result is BOTH what this pass patches and
/// what the maintenance projection builds on. Pure.
pub(crate) fn ready_conditions(
    conditions: &[Condition],
    generation: Option<i64>,
) -> Vec<Condition> {
    io::set_ready(
        conditions,
        generation,
        io::ready_outcome_for_phase(&RepositoryPhase::Ready),
        "Connected",
        "connected to the existing repository",
    )
}
