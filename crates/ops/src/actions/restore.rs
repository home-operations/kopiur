//! Builds the `Restore` CR a restore run applies.
//!
//! The invocation is a [`RestoreRequest`]: exactly one source (snapshot /
//! policy / raw identity) into exactly one target (created PVC / existing PVC /
//! populator), expressed with the CRD's own externally-tagged enums so the
//! exactly-one-of invariant is unrepresentable-if-wrong rather than validated.
//! `kubectl kopiur restore` maps its clap groups onto it; a web UI maps a form.

use chrono::{DateTime, Utc};
use kopiur_api::common::{CredentialProjection, FailurePolicy, RepositoryRef};
use kopiur_api::restore::{PathSelection, RestoreOptions, RestorePolicy, RestoreSpec};
use kopiur_api::{Restore, RestorePhase, RestoreSource, RestoreTarget};
use kube::api::{Api, PostParams};

use crate::ctx::OpsCtx;
use crate::error::{OpsError, classify_kube};
use crate::format::human_bytes;

/// One restore invocation: the exactly-one-of source/target pair plus the
/// optional policy sub-objects, all already in CRD shape.
///
/// `PartialEq` only, never `Eq`: `RestoreTarget::Pvc` reaches k8s-openapi types
/// that are `PartialEq` alone (api-conventions #2).
#[derive(Clone, Debug, PartialEq)]
pub struct RestoreRequest {
    /// Where the data comes from.
    pub source: RestoreSource,
    /// Where it lands.
    pub target: RestoreTarget,
    /// The repository holding the snapshot; required for a raw-identity
    /// source, otherwise derived by the operator from the source.
    pub repository: Option<RepositoryRef>,
    /// kopia restore tuning; `None` leaves the operator's defaults.
    pub options: Option<RestoreOptions>,
    /// Partial restore (#689): only these snapshot-relative paths, each to the
    /// same relative location under the target; `None` restores everything.
    pub selection: Option<PathSelection>,
    /// Missing-snapshot behavior and the source-wait budget; `None` leaves the
    /// operator's defaults.
    pub policy: Option<RestorePolicy>,
    /// Project the repository's credential Secret(s) into the mover Job's
    /// namespace (gated by the owning `ClusterRepository`).
    pub credential_projection: bool,
    /// Mover `Job` failure controls; `None` leaves the operator's defaults.
    pub failure_policy: Option<FailurePolicy>,
    /// Name for the created `Restore`; `None` derives
    /// `restore-<source>-<timestamp>`.
    pub name: Option<String>,
}

/// The short source token used in the default `Restore` name. Exhaustive over
/// [`RestoreSource`] — a new source kind cannot compile until it decides how it
/// names itself.
fn source_token(source: &RestoreSource) -> &str {
    match source {
        RestoreSource::SnapshotRef(snapshot) => &snapshot.name,
        RestoreSource::FromPolicy(policy) => &policy.name,
        RestoreSource::Identity(identity) => &identity.username,
    }
}

/// Build the `Restore` CR from the request. Pure — `now` is injected so names
/// are deterministic under test. Every field of the request lands on the wire
/// (no field may be dropped — the restore-options bug class is regression-
/// tested below).
pub fn build_restore(req: &RestoreRequest, namespace: &str, now: DateTime<Utc>) -> Restore {
    let name = req.name.clone().unwrap_or_else(|| {
        format!(
            "restore-{}-{}",
            source_token(&req.source),
            now.format("%Y%m%d%H%M%S")
        )
    });
    let mut restore = Restore::new(
        &name,
        RestoreSpec {
            repository: req.repository.clone(),
            source: req.source.clone(),
            target: req.target.clone(),
            options: req.options.clone(),
            selection: req.selection.clone(),
            policy: req.policy.clone(),
            credential_projection: req
                .credential_projection
                .then_some(CredentialProjection { enabled: true }),
            mover: None,
            failure_policy: req.failure_policy.clone(),
        },
    );
    restore.metadata.namespace = Some(namespace.to_string());
    restore
}

/// Create the `Restore`, returning what the API server stored.
pub async fn create_restore(
    ctx: &OpsCtx,
    namespace: &str,
    restore: Restore,
) -> Result<Restore, OpsError> {
    let api: Api<Restore> = Api::namespaced(ctx.client.clone(), namespace);
    let name = restore.metadata.name.as_deref().unwrap_or("<unnamed>");
    api.create(&PostParams::default(), &restore)
        .await
        .map_err(|e| {
            classify_kube(
                "create",
                "Restore",
                "restores",
                Some(namespace),
                Some(name),
                e,
            )
        })
}

/// Terminal-phase classification. Exhaustive over [`RestorePhase`].
pub fn terminal(restore: &Restore) -> Option<Result<Box<Restore>, Box<Restore>>> {
    match restore.status.as_ref().and_then(|s| s.phase.as_ref())? {
        RestorePhase::Pending | RestorePhase::Resolving | RestorePhase::Restoring => None,
        RestorePhase::Completed => Some(Ok(Box::new(restore.clone()))),
        RestorePhase::Failed => Some(Err(Box::new(restore.clone()))),
        // Never a terminal answer: `--wait` keeps waiting (bounded by its own
        // timeout) rather than exiting 0 or 1 on a phase it cannot interpret.
        RestorePhase::Unknown(_) => None,
    }
}

/// What one claim's pin says it restored, for the success summary: the kopia
/// snapshot id, or "empty volume" for a pinned deploy-or-restore `NoSnapshot`
/// decision, or `?` when nothing was recorded. Pure.
fn pinned_outcome(resolved: Option<&kopiur_api::restore::ResolvedRestore>) -> String {
    match resolved.and_then(|r| r.resolution) {
        Some(kopiur_api::ResolutionOutcome::NoSnapshot) => "empty volume (no snapshot)".into(),
        Some(kopiur_api::ResolutionOutcome::Snapshot) | None => resolved
            .and_then(|r| r.kopia_snapshot_id.as_deref())
            .map(|id| format!("kopia id {id}"))
            .unwrap_or_else(|| "kopia id ?".into()),
    }
}

/// One-line success summary from the terminal object's status.
///
/// A populator's state lives PER CLAIM under `status.claims.<pvc>` (#443), so
/// a fanned-out restore lists each claim's own kopia id and target rather than
/// the top-level mirror — which is absent with several claims and would read
/// `kopia id ?` (review wave 2, finding 8). A direct restore (no claims) keeps
/// the classic top-level shape.
pub fn success_summary(restore: &Restore) -> String {
    let status = restore.status.as_ref();
    let name = restore.metadata.name.as_deref().unwrap_or("?");
    let claims = status.map(|s| &s.claims).filter(|c| !c.is_empty());
    if let Some(claims) = claims {
        let per_claim: Vec<String> = claims
            .iter()
            .map(|(pvc, claim)| format!("pvc/{pvc}: {}", pinned_outcome(claim.resolved.as_ref())))
            .collect();
        let n = claims.len();
        return format!(
            "restore {name} completed{}: {n} claim{} — {}\n",
            selection_note(restore),
            if n == 1 { "" } else { "s" },
            per_claim.join("; ")
        );
    }
    let id = pinned_outcome(status.and_then(|s| s.resolved.as_ref()));
    let bytes = status
        .and_then(|s| s.progress.as_ref())
        .and_then(|p| p.bytes_restored)
        .map(human_bytes)
        .unwrap_or_else(|| "?".into());
    let files = status
        .and_then(|s| s.progress.as_ref())
        .and_then(|p| p.files_restored)
        .map(|f| f.to_string())
        .unwrap_or_else(|| "?".into());
    let target = status
        .and_then(|s| s.target.as_ref())
        .and_then(|t| t.pvc_ref.as_ref())
        .map(|p| format!("pvc/{}", p.name))
        .unwrap_or_else(|| "target".into());
    format!(
        "restore {name} completed{}: {id}, {bytes} / {files} files into {target}\n",
        selection_note(restore)
    )
}

/// ` (partial: a, b)` for a restore with `spec.selection` (#689), so a summary
/// never reads like a whole-volume restore when only some paths were written;
/// empty otherwise. Lists up to three paths, then counts. Pure.
pub fn selection_note(restore: &Restore) -> String {
    const LISTED: usize = 3;
    let Some(sel) = restore
        .spec
        .selection
        .as_ref()
        .filter(|s| !s.paths.is_empty())
    else {
        return String::new();
    };
    if sel.paths.len() <= LISTED {
        format!(" (partial: {})", sel.paths.join(", "))
    } else {
        format!(
            " (partial: {}, and {} more)",
            sel.paths[..LISTED].join(", "),
            sel.paths.len() - LISTED
        )
    }
}

/// Render one failure block + log tail pair (the mover's last words), shared by
/// the direct and per-claim shapes. Pure.
fn push_failure_and_tail(
    out: &mut String,
    failure: Option<&kopiur_api::common::FailureBlock>,
    log_tail: Option<&str>,
) {
    if let Some(f) = failure {
        out.push_str(&format!(" ({}): {}", f.kopia_error_class, f.message));
        if let Some(stderr) = &f.stderr_tail {
            out.push_str(&format!("\n--- kopia stderr tail ---\n{stderr}"));
        }
    }
    if let Some(tail) = log_tail {
        out.push_str(&format!("\n--- log tail ---\n{tail}"));
    }
}

/// Failure detail from the terminal object's status, for stderr.
///
/// Per claim for a populator (#443, review wave 2 finding 8): with ONE claim
/// the detail is that claim's own `failure`/`logTail`; with several, a
/// per-claim list ("claim <pvc>: <reason> — <message>") with each failed
/// claim's failure block and tail beneath it, so the user sees WHICH claim
/// stalled the restore. A direct restore reads the top-level fields.
pub fn failure_detail(restore: &Restore) -> String {
    let name = restore.metadata.name.as_deref().unwrap_or("?");
    let status = restore.status.as_ref();
    let mut out = format!("restore {name} failed");
    let claims = status.map(|s| &s.claims).filter(|c| !c.is_empty());
    match claims {
        None => push_failure_and_tail(
            &mut out,
            status.and_then(|s| s.failure.as_ref()),
            status.and_then(|s| s.log_tail.as_deref()),
        ),
        Some(claims) if claims.len() == 1 => {
            let (pvc, claim) = claims.iter().next().expect("one claim");
            out.push_str(&format!(" (claim {pvc})"));
            push_failure_and_tail(&mut out, claim.failure.as_ref(), claim.log_tail.as_deref());
        }
        Some(claims) => {
            for (pvc, claim) in claims {
                let phase = claim
                    .phase
                    .as_ref()
                    .map(|p| serde_json::to_value(p).ok())
                    .and_then(|v| v.and_then(|v| v.as_str().map(str::to_string)))
                    .unwrap_or_else(|| "?".into());
                out.push_str(&format!(
                    "\nclaim {pvc}: {phase}/{} — {}",
                    claim.reason.as_deref().unwrap_or("?"),
                    claim.message.as_deref().unwrap_or("")
                ));
                let mut detail = String::new();
                push_failure_and_tail(
                    &mut detail,
                    claim.failure.as_ref(),
                    claim.log_tail.as_deref(),
                );
                if !detail.is_empty() {
                    out.push_str(&format!("\n  claim {pvc} detail{detail}"));
                }
            }
        }
    }
    out.push('\n');
    out
}

#[cfg(test)]
mod tests;
