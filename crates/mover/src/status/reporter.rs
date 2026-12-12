//! The thin, best-effort kube side of status reporting: the log-or-PATCH
//! [`StatusReporter`], the dynamic-API [`KubeStatusReporter`], the shared
//! in-cluster client, and the claim-scoped (#443) `resolved` read/pin helpers.

use std::sync::Arc;

use kopiur_api::restore::ResolvedRestore;
use tokio::sync::Mutex;
use tracing::{info, warn};

use super::StatusUpdate;
use crate::error::{MoverError, Result};
use crate::workspec::{self, MoverWorkSpec};

// Doc-link target only (rustdoc resolves intra-doc links in this scope).
#[cfg(doc)]
use super::FailureBlock;

/// A thin, best-effort wrapper around the kube status PATCH. Kept separate from
/// the pure mapping so `main`'s correctness lives in the unit-tested layers.
/// When no cluster is reachable, status updates are logged instead.
pub struct StatusReporter {
    pub(super) inner: Option<Arc<Mutex<KubeStatusReporter>>>,
    pub(super) target: workspec::TargetRef,
}

impl StatusReporter {
    /// Build a reporter that ALWAYS logs and NEVER PATCHes, regardless of
    /// whether an in-cluster kube client happens to be reachable.
    ///
    /// Unlike [`Self::try_new`]'s best-effort fallback (which only degrades
    /// to logging when a kube client can't be built), this never even
    /// attempts one — for operations whose `targetRef` names no CR the
    /// controller owns and for which the mover is deliberately NOT granted
    /// RBAC to PATCH (e.g. `SnapshotDeleteBatch`, whose `targetRef` names the
    /// Job itself).
    pub fn log_only(target: workspec::TargetRef) -> Self {
        StatusReporter {
            inner: None,
            target,
        }
    }

    /// Build a reporter for the work spec's target, falling back to a
    /// log-only reporter when no kube client is reachable.
    pub async fn try_new(spec: &MoverWorkSpec) -> Self {
        let target = spec.target_ref.clone();
        match KubeStatusReporter::try_new(&target).await {
            Ok(r) => StatusReporter {
                inner: Some(Arc::new(Mutex::new(r))),
                target,
            },
            Err(e) => {
                warn!(
                    error = %e,
                    "no kube client; status updates will be logged, not PATCHed"
                );
                StatusReporter {
                    inner: None,
                    target,
                }
            }
        }
    }

    /// Report a status update — PATCHed to the cluster when a client is
    /// available, otherwise logged (best-effort; PATCH failures are logged).
    pub async fn report(&self, update: &StatusUpdate) {
        match &self.inner {
            Some(r) => {
                let mut guard = r.lock().await;
                if let Err(e) = guard.patch(update).await {
                    warn!(error = %e, target = %self.target.name, "status PATCH failed");
                }
            }
            None => {
                info!(
                    target = %self.target.name,
                    phase = update.phase.as_deref().unwrap_or("progress"),
                    "status update (no cluster): {}",
                    serde_json::to_string(update).unwrap_or_default()
                );
            }
        }
    }

    /// Read the target's currently-pinned `status.resolved`, if any. Used by the
    /// in-Job restore resolver to reuse a snapshot a PRIOR pod attempt already
    /// pinned (deterministic across Job retries) instead of re-resolving "latest".
    /// The read goes through the `/status` subresource, the one resource the
    /// least-privilege mover role grants `get` on (#401 — a base-object GET is
    /// Forbidden under that role). Best-effort: returns `None` when there's no
    /// client or the read fails.
    pub async fn resolved(&self) -> Option<ResolvedRestore> {
        let r = self.inner.as_ref()?;
        let guard = r.lock().await;
        match guard.read_resolved().await {
            Ok(v) => v,
            Err(e) => {
                warn!(error = %e, target = %self.target.name, "status.resolved read failed");
                None
            }
        }
    }

    /// Pin `resolved` to the target's `status.resolved` via a resolved-only merge
    /// PATCH (no `phase`, so it never trips the Restore phase enum). The in-Job
    /// resolver calls this BEFORE restoring so the chosen snapshot is durably
    /// recorded — a retry reuses it, the controller adopts it (pin-once), and the
    /// outcome survives a later failure of the terminal status PATCH. Best-effort.
    pub async fn pin_resolved(&self, resolved: &ResolvedRestore) {
        match &self.inner {
            Some(r) => {
                let mut guard = r.lock().await;
                if let Err(e) = guard.pin_resolved(resolved).await {
                    warn!(error = %e, target = %self.target.name, "status.resolved pin failed");
                }
            }
            None => info!(
                target = %self.target.name,
                "status.resolved pin (no cluster): {}",
                serde_json::to_string(resolved).unwrap_or_default()
            ),
        }
    }
}

/// The in-cluster kube client every mover API call goes through, as a typed
/// [`MoverError::KubeClient`] when none can be built.
pub async fn kube_client() -> Result<kube::Client> {
    kube::Client::try_default()
        .await
        .map_err(|source| MoverError::KubeClient {
            source: Box::new(source),
        })
}

/// PATCH a raw `{ "status": ... }` merge body onto `target`'s `.status`
/// (best-effort: a failure is logged as a warning naming the kind, never
/// returned — the flow's own outcome is authoritative, like [`StatusReporter`]).
pub async fn patch_target_status(target: &workspec::TargetRef, body: &serde_json::Value) {
    let attempt = async {
        KubeStatusReporter::try_new(target)
            .await?
            .patch_raw(body)
            .await
    };
    if let Err(e) = attempt.await {
        warn!(error = %e, kind = %target.kind, target = %target.name, "{} status PATCH failed", target.kind);
    }
}

/// The real kube PATCH path. Uses a dynamic API so the mover does not need to
/// depend on the typed CRD structs (it PATCHes a merge body under `.status`).
pub struct KubeStatusReporter {
    api: kube::Api<kube::api::DynamicObject>,
    kind: String,
    namespace: String,
    name: String,
    /// `TargetRef::claim_key` — when set, every read and write this reporter
    /// makes is scoped to `status.claims.<key>` instead of the top level (#443).
    claim_key: Option<String>,
}

impl KubeStatusReporter {
    /// Build the dynamic-API reporter for `target`, erroring when no kube
    /// client can be constructed.
    pub async fn try_new(target: &workspec::TargetRef) -> Result<Self> {
        Ok(Self::from_client(kube_client().await?, target))
    }

    /// Build the reporter around an existing client. The seam the unit tests
    /// inject a mock service through ([`kube::Client::new`]); production goes
    /// via [`Self::try_new`].
    pub(super) fn from_client(client: kube::Client, target: &workspec::TargetRef) -> Self {
        use kube::core::{ApiResource, GroupVersionKind};

        let (group, version) = split_api_version(&target.api_version);
        let gvk = GroupVersionKind::gvk(&group, &version, &target.kind);
        let ar = ApiResource::from_gvk(&gvk);
        // ClusterRepository is the one cluster-scoped mover target kind: a
        // namespaced API would build `/namespaces/<ns>/clusterrepositories/...`,
        // a path that does not exist, so every status call would 404 into the
        // best-effort warn. No operation reaches this today (the only
        // ClusterRepository targetRef is the bootstrap work-spec, and the
        // bootstrap flow reports via its result ConfigMap, never a
        // StatusReporter) — this keeps the trap from going live with a future op.
        let api = if target.kind == "ClusterRepository" {
            kube::Api::<kube::api::DynamicObject>::all_with(client, &ar)
        } else {
            kube::Api::<kube::api::DynamicObject>::namespaced_with(client, &target.namespace, &ar)
        };
        KubeStatusReporter {
            api,
            kind: target.kind.clone(),
            namespace: target.namespace.clone(),
            name: target.name.clone(),
            claim_key: target.claim_key.clone(),
        }
    }

    /// PATCH the update's `.status` merge body onto the target object — nested
    /// under `status.claims.<claimKey>` for one claim of a fanned-out populator
    /// restore (#443).
    pub async fn patch(&mut self, update: &StatusUpdate) -> Result<()> {
        use kube::api::{Patch, PatchParams};
        let body = update.as_patch_body_for(self.claim_key.as_deref());
        self.api
            .patch_status(&self.name, &PatchParams::default(), &Patch::Merge(&body))
            .await
            .map_err(|e| self.status_patch_err(e))?;
        Ok(())
    }

    /// PATCH a raw, already-built `{ "status": ... }` merge body onto the
    /// target's `/status` subresource — the flows whose targets carry their own
    /// body shape (`Maintenance`, the verify `SnapshotPolicy`,
    /// `RepositoryReplication`, `SnapshotReplication`). No claim-key nesting:
    /// those targets never carry one.
    ///
    /// A body that carries `status.conditions` is NOT sent verbatim (#871): a
    /// merge patch replaces arrays, so it would wipe the controller's own
    /// conditions. It is a read-modify-write instead — GET the live status,
    /// upsert only this body's condition types
    /// ([`conditions_patch_body`](super::conditions_patch_body)), PATCH under a
    /// `resourceVersion` precondition, and retry a 409 (another writer landed
    /// in between) up to `CONDITIONS_WRITE_ATTEMPTS` (5) times with jitter.
    pub async fn patch_raw(&self, body: &serde_json::Value) -> Result<()> {
        use kube::api::{Patch, PatchParams};
        if super::conditions_patch_body(body, None, None).is_none() {
            self.api
                .patch_status(&self.name, &PatchParams::default(), &Patch::Merge(body))
                .await
                .map_err(|e| self.status_patch_err(e))?;
            return Ok(());
        }
        let mut attempt = 0;
        loop {
            attempt += 1;
            let live = self
                .api
                .get_status(&self.name)
                .await
                .map_err(|e| self.status_read_err(e))?;
            let merged = super::conditions_patch_body(
                body,
                live.data.get("status"),
                live.metadata.resource_version.as_deref(),
            )
            .unwrap_or_else(|| body.clone());
            match self
                .api
                .patch_status(&self.name, &PatchParams::default(), &Patch::Merge(&merged))
                .await
            {
                Ok(_) => return Ok(()),
                Err(kube::Error::Api(s))
                    if s.code == 409 && attempt < CONDITIONS_WRITE_ATTEMPTS =>
                {
                    tokio::time::sleep(conflict_backoff(attempt)).await;
                }
                Err(e) => return Err(self.status_patch_err(e)),
            }
        }
    }

    /// The typed error for a rejected status GET on this target.
    fn status_read_err(&self, source: kube::Error) -> MoverError {
        MoverError::StatusRead {
            kind: self.kind.clone(),
            namespace: self.namespace.clone(),
            name: self.name.clone(),
            source: Box::new(source),
        }
    }

    /// The typed error for a rejected status PATCH on this target.
    fn status_patch_err(&self, source: kube::Error) -> MoverError {
        MoverError::StatusPatch {
            kind: self.kind.clone(),
            namespace: self.namespace.clone(),
            name: self.name.clone(),
            source: Box::new(source),
        }
    }

    /// GET the target THROUGH THE `/status` SUBRESOURCE (which returns the full
    /// object) and deserialize its `status.resolved`, if present.
    ///
    /// The subresource route is load-bearing, not a style choice (#401): the
    /// least-privilege mover role grants `get` only on `{crd}/status`, never on
    /// the base resource, so a base-object GET is Forbidden in every real
    /// install and the retry-determinism this read exists for silently never
    /// works. A NotFound (CR deleted mid-run) is "no pin", matching the old
    /// `get_opt` semantics; any other failure is a [`MoverError::StatusRead`]
    /// so the log names the rejected GET rather than a PATCH.
    pub(super) async fn read_resolved(&self) -> Result<Option<ResolvedRestore>> {
        let obj = match self.api.get_status(&self.name).await {
            Ok(obj) => Some(obj),
            // `is_not_found()` (reason == "NotFound"), not a bare 404 check:
            // a non-NotFound 404 (e.g. the CRD or API path absent) is a real
            // misconfiguration and must surface, not read as "no pin yet".
            Err(kube::Error::Api(status)) if status.is_not_found() => None,
            Err(source) => {
                return Err(MoverError::StatusRead {
                    kind: self.kind.clone(),
                    namespace: self.namespace.clone(),
                    name: self.name.clone(),
                    source: Box::new(source),
                });
            }
        };
        Ok(obj
            .and_then(|o| resolved_at(o.data.get("status"), self.claim_key.as_deref()))
            .and_then(|v| serde_json::from_value(v).ok()))
    }

    /// Resolved-only `.status` merge PATCH (no `phase`), pinning `status.resolved`
    /// — or `status.claims.<claimKey>.resolved` for a claim-scoped run (#443),
    /// so one claim's pin can never be read as another's.
    async fn pin_resolved(&mut self, resolved: &ResolvedRestore) -> Result<()> {
        use kube::api::{Patch, PatchParams};
        let body = pin_resolved_body(resolved, self.claim_key.as_deref());
        self.api
            .patch_status(&self.name, &PatchParams::default(), &Patch::Merge(&body))
            .await
            .map_err(|e| self.status_patch_err(e))?;
        Ok(())
    }
}

/// The `resolved` value inside a fetched `.status`, from the top level or from
/// this run's own claim entry (#443). Pure, so the nesting is unit-asserted
/// without a cluster.
///
/// A claim-scoped run must NOT fall back to the top-level `resolved`: on a
/// fanned-out populator that value belongs to no claim in particular (it is the
/// legacy single-claim pin, or a sibling's), and reading it would hand this
/// claim another PVC's snapshot — the exact #443 hazard, one layer up.
pub(super) fn resolved_at(
    status: Option<&serde_json::Value>,
    claim_key: Option<&str>,
) -> Option<serde_json::Value> {
    let status = status?;
    match claim_key {
        None => status.get("resolved").cloned(),
        Some(key) => status
            .get("claims")
            .and_then(|c| c.get(key))
            .and_then(|c| c.get("resolved"))
            .cloned(),
    }
}

/// The resolved-only merge-patch body, top-level or claim-scoped (#443). Pure.
pub(super) fn pin_resolved_body(
    resolved: &ResolvedRestore,
    claim_key: Option<&str>,
) -> serde_json::Value {
    match claim_key {
        None => serde_json::json!({ "status": { "resolved": resolved } }),
        Some(key) => {
            serde_json::json!({ "status": { "claims": { key: { "resolved": resolved } } } })
        }
    }
}

/// How many read-modify-write rounds a conditions-touching [`KubeStatusReporter::patch_raw`]
/// makes before surfacing the 409 (another writer kept landing first).
pub const CONDITIONS_WRITE_ATTEMPTS: u32 = 5;

/// Linear backoff plus up to 50ms of jitter between conflict retries. The
/// jitter is drawn from the clock's sub-second nanos (no RNG dependency): it
/// only has to de-synchronise two movers that conflicted on the same object.
fn conflict_backoff(attempt: u32) -> std::time::Duration {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or_default();
    std::time::Duration::from_millis(u64::from(attempt) * 25 + u64::from(nanos % 50))
}

/// Split `group/version` (or bare `version`) into `(group, version)`.
pub fn split_api_version(api_version: &str) -> (String, String) {
    match api_version.split_once('/') {
        Some((g, v)) => (g.to_string(), v.to_string()),
        None => (String::new(), api_version.to_string()),
    }
}
