//! One validating + mutating admission handler per CRD (ADR §5.3, §2.2 principle 8).
//!
//! Each handler follows the same shape, so behavior is consistent and every handler
//! is a thin adapter over the shared `kopiur_api::validate` validators — **no forked
//! validation logic** (SKILL hard-rule 4):
//!
//! 1. Decode the typed spec from the incoming `DynamicObject` (`object.data["spec"]`).
//!    A decode failure denies with a clear message (fail closed).
//! 2. Run the corresponding `validate_*` aggregate. A non-empty `Vec<ValidationError>`
//!    denies with **all** messages joined, so a user sees every problem in one apply.
//! 3. Apply mutating defaults as a JSON patch (RFC 6902) on the `AdmissionResponse`
//!    via `AdmissionResponse::with_patch`.
//! 4. For consumer CRs referencing a `ClusterRepository`, enforce the
//!    `allowedNamespaces` tenancy gate (fail closed) — see [`crate::tenancy`].
//!
//! A reference whose target does not exist YET is always **admitted** (with an
//! admission warning), never denied: GitOps apply order and `--dry-run=server`
//! must not be enforced at admission (issue #677). Every referent read goes
//! through [`crate::referent::fetch`] (ratchet-enforced), and checks that need
//! the referent are deferred to the controller, which re-enforces tenancy.

use kopiur_api as api;

use api::cluster_repository::ClusterRepositorySpec;
use api::common::{DeletionPolicy, PolicyRef, RepositoryKind, RepositoryRef};
use api::error::ValidationError;
use api::maintenance::MaintenanceSpec;
use api::repository::RepositorySpec;
use api::repository_replication::RepositoryReplicationSpec;
use api::restore::RestoreSpec;
use api::snapshot::{Origin, SnapshotSpec};
use api::snapshot_policy::SnapshotPolicySpec;
use api::snapshot_replication::{IdentityMatcher, Pruning, SnapshotReplicationSpec};
use api::snapshot_schedule::SnapshotScheduleSpec;

use crate::error::{AdmissionError, AdmissionResult};
use crate::referent::{self, Referent, missing_referent_warning};
use crate::tenancy::{self, TenancyDecision, TenancyDenial};
use json_patch::{AddOperation, Patch, PatchOperation, jsonptr::PointerBuf};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use kube::Api;
use kube::Client;
use kube::core::DynamicObject;
use kube::core::admission::{AdmissionRequest, AdmissionResponse, Operation};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// The finalizer that ties a kopia snapshot's lifecycle to its `Snapshot` CR (ADR §4.5).
/// Single definition shared with the controller via `kopiur-api` so the two can't drift.
pub use api::consts::SNAPSHOT_CLEANUP_FINALIZER;

/// Dispatch a decoded `AdmissionRequest` to the handler for its `kind`.
///
/// Unknown kinds are allowed (the webhook only registers for kopiur.home-operations.com kinds; an
/// unexpected kind reaching us is not a reason to block the cluster). The `client`
/// is used only for `ClusterRepository` tenancy resolution; `None` forces those
/// checks to fail closed.
///
/// This is the **single deny choke point** (ADR §5.5): every handler returns
/// `Result<AdmissionResponse, AdmissionError>`, and only this `match` turns a
/// typed [`AdmissionError`] into `AdmissionResponse::deny` — grep for `.deny(`
/// and this is the one production call. The denial is logged with its stable
/// [`AdmissionError::reason`] label.
pub async fn dispatch(
    req: &AdmissionRequest<DynamicObject>,
    client: Option<&Client>,
) -> AdmissionResponse {
    let base = AdmissionResponse::from(req);
    let result = match req.kind.kind.as_str() {
        "SnapshotPolicy" => handle_snapshot_policy(req, base, client).await,
        "Snapshot" => handle_snapshot(req, base, client).await,
        "SnapshotSchedule" => handle_snapshot_schedule(req, base),
        "Restore" => handle_restore(req, base, client).await,
        "Maintenance" => handle_maintenance(req, base, client).await,
        "RepositoryReplication" => handle_repository_replication(req, base, client).await,
        "SnapshotReplication" => handle_snapshot_replication(req, base, client).await,
        "ClusterRepository" => handle_cluster_repository(req, base, client).await,
        "Repository" => handle_repository(req, base, client).await,
        other => {
            tracing::warn!(
                kind = other,
                "admission request for unregistered kind; allowing"
            );
            Ok(base)
        }
    };
    match result {
        Ok(resp) => resp,
        Err(err) => {
            tracing::info!(
                kind = %req.kind.kind,
                name = %req.name,
                namespace = req.namespace.as_deref().unwrap_or(""),
                reason = err.reason(),
                error = %err,
                "denying admission"
            );
            AdmissionResponse::from(req).deny(err.to_string())
        }
    }
}

// --- decode helpers ---------------------------------------------------------

/// Extract the incoming object from the request, denying if absent.
///
/// Note: a `DynamicObject` splits the wire object into `metadata` (typed
/// [`ObjectMeta`]) and `data` (everything else: `spec`, `status`). `apiVersion`/
/// `kind` land in `types`. So spec lives in `obj.data["spec"]` and labels/finalizers
/// live in `obj.metadata`, NOT in `data`.
fn raw_object(req: &AdmissionRequest<DynamicObject>) -> AdmissionResult<&DynamicObject> {
    match &req.object {
        Some(obj) => Ok(obj),
        None => Err(AdmissionError::MissingObject),
    }
}

/// Deserialize `object.data["spec"]` into a typed spec `T`. A missing `spec`
/// deserializes from `null`/`{}` so specs that are entirely optional (e.g. a
/// discovered `Snapshot`) still decode.
fn decode_spec<T: serde::de::DeserializeOwned>(data: &Value) -> Result<T, serde_json::Error> {
    let spec = data
        .get("spec")
        .cloned()
        .unwrap_or(Value::Object(Default::default()));
    serde_json::from_value(spec)
}

/// Decode the OLD object's typed spec `T` from an UPDATE admission request, if
/// present. `None` for CREATE (no old object) or when the old object carries no
/// decodable spec. Used by the create-time-immutability checks (ADR-0005 §7), which
/// only run on UPDATE.
fn decode_old_spec<T: serde::de::DeserializeOwned>(
    req: &AdmissionRequest<DynamicObject>,
) -> Option<T> {
    let old = req.old_object.as_ref()?;
    decode_spec(&old.data).ok()
}

/// Decode the OLD object's typed `status` `T` from an UPDATE admission request. The
/// status subresource is part of the stored object the API server sends as
/// `oldObject`, so it is present once the controller has written it. A missing
/// `status` decodes from `{}` (every status field is optional), yielding the default —
/// used by the fork-on-edit guard to read the previously-pinned identity + history.
fn decode_old_status<T: serde::de::DeserializeOwned>(
    req: &AdmissionRequest<DynamicObject>,
) -> Option<T> {
    let old = req.old_object.as_ref()?;
    let status = old
        .data
        .get("status")
        .cloned()
        .unwrap_or(Value::Object(Default::default()));
    serde_json::from_value(status).ok()
}

/// Apply a JSON patch to a response; a serialization failure is the typed
/// [`AdmissionError::InternalPatch`] (fail closed at the dispatch choke point).
fn with_patch(resp: AdmissionResponse, ops: Vec<PatchOperation>) -> AdmissionResult {
    if ops.is_empty() {
        return Ok(resp);
    }
    resp.with_patch(Patch(ops))
        .map_err(|source| AdmissionError::InternalPatch { source })
}

fn ptr(path: &str) -> PointerBuf {
    PointerBuf::parse(path).expect("static JSON pointer is valid")
}

/// Attach non-blocking admission warnings to an already-allowed response (e.g. the
/// inline-NFS `fsGroup` footgun). Empty input leaves the response untouched so the
/// API server doesn't surface a spurious empty warning list.
///
/// Exact duplicates are dropped (first occurrence wins): two checks reading the
/// same absent referent each report it, and the user should see it once.
fn with_warnings(mut resp: AdmissionResponse, warnings: Vec<String>) -> AdmissionResponse {
    let mut unique: Vec<String> = Vec::with_capacity(warnings.len());
    for w in warnings {
        if !unique.contains(&w) {
            unique.push(w);
        }
    }
    if !unique.is_empty() {
        resp.warnings = Some(unique);
    }
    resp
}

/// `metadata.finalizers` may be absent. Build a patch op that appends the snapshot
/// finalizer without clobbering existing finalizers.
///
/// Never (re-)add the finalizer to an object already being deleted
/// (`deletionTimestamp` set): the controller's deletion path PATCHes the object to
/// REMOVE this finalizer, and that PATCH is itself an UPDATE admission — re-adding
/// here would immediately undo the removal, so the snapshot-cleanup finalizer
/// could never clear and the `Snapshot` CR would never be garbage-collected.
fn ensure_finalizer_ops(meta: &ObjectMeta, ops: &mut Vec<PatchOperation>) {
    if meta.deletion_timestamp.is_some() {
        return;
    }
    match &meta.finalizers {
        None => {
            // No finalizers array at all: create it with our finalizer.
            ops.push(PatchOperation::Add(AddOperation {
                path: ptr("/metadata/finalizers"),
                value: json!([SNAPSHOT_CLEANUP_FINALIZER]),
            }));
        }
        Some(existing) => {
            if !existing.iter().any(|f| f == SNAPSHOT_CLEANUP_FINALIZER) {
                // Append to the end of the existing array (RFC 6902 "-" token).
                ops.push(PatchOperation::Add(AddOperation {
                    path: ptr("/metadata/finalizers/-"),
                    value: json!(SNAPSHOT_CLEANUP_FINALIZER),
                }));
            }
        }
    }
}

// --- SnapshotPolicy -----------------------------------------------------------

async fn handle_snapshot_policy(
    req: &AdmissionRequest<DynamicObject>,
    resp: AdmissionResponse,
    client: Option<&Client>,
) -> AdmissionResult {
    let obj = raw_object(req)?;
    let spec: SnapshotPolicySpec =
        decode_spec(&obj.data).map_err(|source| AdmissionError::SpecDecode {
            kind: "SnapshotPolicy",
            source,
        })?;

    let mut errs = api::validate::validate_backup_config(&spec);
    // Admission-ONLY extras (see `api::validate::admission`): rules that tighten a
    // pre-existing field, kept out of the shared aggregate the reconciler re-runs
    // so they refuse the next bad edit without bricking a stored CR.
    errs.extend(api::validate::validate_backup_config_admission_extras(
        &spec,
    ));
    let old_spec = decode_old_spec::<SnapshotPolicySpec>(req);
    errs.extend(api::validate::validate_cache_legacy_budgets_for(
        &spec,
        old_spec.as_ref(),
    ));
    // #708: the legacy `extraArgs` predates the kopia flag table, so it is only
    // checked when this apply changes it (stored objects keep running).
    errs.extend(api::validate::validate_legacy_extra_args(
        &spec,
        old_spec.as_ref(),
    ));
    if !errs.is_empty() {
        return Err(AdmissionError::Invalid(errs));
    }

    // ClusterRepository tenancy (fail closed). namespace comes from the request.
    // Looped over every referenced repository: for the single-repo shape this
    // is exactly the old one-ref check; the multi-repo shape gets
    // any-denies-fails semantics — one non-permitted ClusterRepository member
    // refuses the whole policy.
    let mut warnings = Vec::new();
    let repo_field = if api::is_multi_repo(&spec) {
        "spec.repositories"
    } else {
        "spec.repository"
    };
    for rref in api::repository_refs(&spec) {
        apply_tenancy(
            tenancy_for(rref, req.namespace.as_deref(), client).await,
            rref,
            repo_field,
            DenialPrefix::Bare,
            &mut warnings,
        )?;
    }

    // Identity-collision detection (ADR-0005 §6): reject a SnapshotPolicy whose
    // resolved `username@hostname[:path]` identity collides with an already-admitted
    // policy's identity in the same repository — two recipes must not interleave
    // snapshots into one kopia identity. The IO is best-effort (fails open), so a
    // transient list/get error never wedges an apply.
    if let Some(ns) = req.namespace.as_deref() {
        let name = obj.metadata.name.as_deref().unwrap_or(req.name.as_str());
        if let Some(collision) = crate::identity_collision::check_identity_collision(
            client,
            name,
            ns,
            &spec,
            obj.metadata.labels.as_ref(),
            obj.metadata.annotations.as_ref(),
        )
        .await
        {
            return Err(AdmissionError::Invalid(vec![
                ValidationError::IdentityCollision {
                    identity: collision.identity,
                    conflict: collision.conflict,
                    repo: collision.repo_key,
                },
            ]));
        }
    }

    // Fork-on-edit guard: on UPDATE, reject a change that would re-identify a policy
    // with existing snapshot history (orphaning the old kopia source) unless it is
    // acknowledged with the allow-identity-change annotation. Reads the old object's
    // pinned identity/per-repo baselines + history; degrades to allow when it can't
    // decide confidently. Non-blocking warnings (e.g. a repository removed from a
    // policy with history) ride the allowed response.
    if req.operation == Operation::Update
        && let (Some(old_spec), Some(old_status)) = (
            decode_old_spec::<SnapshotPolicySpec>(req),
            decode_old_status::<api::snapshot_policy::SnapshotPolicyStatus>(req),
        )
    {
        let name = obj.metadata.name.as_deref().unwrap_or(req.name.as_str());
        let ns = req.namespace.as_deref().unwrap_or_default();
        let old_meta = req.old_object.as_ref().map(|o| &o.metadata);
        let outcome = crate::identity_fork::check_identity_fork(
            client,
            name,
            ns,
            &spec,
            obj.metadata.labels.as_ref(),
            obj.metadata.annotations.as_ref(),
            &old_spec,
            &old_status,
            old_meta.and_then(|m| m.labels.as_ref()),
            old_meta.and_then(|m| m.annotations.as_ref()),
        )
        .await;
        if let Some(err) = outcome.error {
            return Err(AdmissionError::Invalid(vec![err]));
        }
        warnings.extend(outcome.warnings);
    }

    warnings.extend(
        spec.mover
            .as_ref()
            .and_then(|m| m.privileged_mode_warning(api::common::MoverOperation::Backup)),
    );
    // Best-effort, non-blocking securityContext-compatibility warning (the earliest surface).
    warnings.extend(
        crate::secctx::backup_warnings(
            client,
            req.namespace.as_deref(),
            spec.mover.as_ref(),
            &spec.sources,
        )
        .await,
    );
    Ok(with_warnings(resp, warnings))
}

// --- Snapshot -----------------------------------------------------------------

async fn handle_snapshot(
    req: &AdmissionRequest<DynamicObject>,
    resp: AdmissionResponse,
    client: Option<&Client>,
) -> AdmissionResult {
    let obj = raw_object(req)?;
    let spec: SnapshotSpec =
        decode_spec(&obj.data).map_err(|source| AdmissionError::SpecDecode {
            kind: "Snapshot",
            source,
        })?;

    let origin = backup_origin(&obj.metadata, &obj.data);

    // Unrecognized origin marker (`None`): ADMIT with a loud warning, mutate
    // nothing, and let the origin-gated validators skip (see `validate_backup`).
    // Refusing would wedge metadata-only writes — finalizer removal above all —
    // on rows carrying an origin a NEWER operator wrote during version skew,
    // while admitting is safe because the controller's own conservative
    // resolution makes such a row inert (forced Retain, never run, never
    // retention-counted). What it must NOT get is the old `Manual` treatment:
    // a `Delete` default and the policy config label.
    let resp = match origin {
        Some(_) => resp,
        None => with_warnings(
            resp,
            vec![format!(
                "unrecognized {} value on this Snapshot, so kopiur will leave it alone (never \
                 run or delete it). Fix: correct or remove the label/status value, or upgrade \
                 the operator",
                api::consts::ORIGIN_LABEL
            )],
        ),
    };

    let mut errs = api::validate::validate_backup(&spec, origin);
    errs.extend(api::validate::validate_cache_legacy_budgets_for(
        &spec,
        decode_old_spec::<SnapshotSpec>(req).as_ref(),
    ));
    if !errs.is_empty() {
        return Err(AdmissionError::Invalid(errs));
    }

    // Manual backups carrying a policyRef to a ClusterRepository are not expressible
    // here (Snapshot.spec has no repository field — it derives from the policyRef), so
    // there is no inline ClusterRepository ref to gate on a Snapshot. Tenancy for the
    // recipe is enforced on the SnapshotPolicy. We still default deletionPolicy and the
    // finalizer.

    // Referent-policy checks at CREATE. Both are best-effort by design: no
    // client (unit tests, a webhook running without one) or an unreadable/
    // absent policy means the controller's own defensive check is the backstop.
    // Failing admission on a transient GET would take out every Snapshot
    // CREATE in the cluster, which is a far worse outcome than a late,
    // actionable reconcile error. Both are gated on `policyRef` being present,
    // so rows that carry none — `SnapshotReplication` copy CRs above all —
    // never enter this branch.
    // Seeded from whatever is already on the response (the unrecognized-origin
    // warning above), because `with_warnings` REPLACES the list rather than appending —
    // building a fresh Vec here would silently drop that warning.
    let mut warnings: Vec<String> = resp.warnings.clone().unwrap_or_default();
    // #547: the backup Job takes this Snapshot's name.
    if req.operation == Operation::Create
        && let Some(name) = obj.metadata.name.as_deref()
    {
        warnings.extend(api::validate::job_name_length_warning("Snapshot", name));
    }
    if req.operation == Operation::Create
        && let Some(client) = client
        && let Some(policy_ref) = spec.policy_ref.as_ref()
    {
        let ns = policy_ref
            .namespace
            .as_deref()
            .or(obj.metadata.namespace.as_deref())
            .or(req.namespace.as_deref())
            .unwrap_or_default();
        let api: Api<kopiur_api::SnapshotPolicy> = Api::namespaced(client.clone(), ns);
        let policy = referent::fetch(&api, &policy_ref.name).await;
        if policy.is_missing() {
            warnings.push(missing_referent_warning(
                "spec.policyRef",
                &format!("SnapshotPolicy \"{ns}/{}\"", policy_ref.name),
            ));
        }
        if let Referent::Found(policy) = policy {
            // A `pvcSelector` recipe expands to one Snapshot per matched PVC,
            // so a Snapshot against one MUST say which PVC it covers. Refuse at
            // apply time rather than letting it fail at reconcile: the operator
            // will not pick a volume on the user's behalf, and silently backing
            // up one of N looks exactly like success (#346).
            if spec.source.is_none() && policy.spec.sources.iter().any(|s| s.pvc_selector.is_some())
            {
                return Err(AdmissionError::Invalid(vec![
                    ValidationError::InvalidFieldValue {
                        field: "spec.source".to_string(),
                        reason: format!(
                            "SnapshotPolicy `{}` uses a pvcSelector, so a Snapshot for it needs \
                             `spec.source` naming its PVC. Fix: run `kubectl kopiur snapshot now \
                             --policy {}`, or let a SnapshotSchedule create it",
                            policy_ref.name, policy_ref.name,
                        ),
                    },
                ]));
            }
            // Multi-repo pin refusals (#368, mirrors the rule above): a child
            // of a MULTI-repository policy must pin exactly one member
            // (`spec.repository`), and any pin — multi or single — must be a
            // member of the policy's current repository set. Decided by the
            // shared `effective_repository_ref` kernel, so this refusal and
            // the controller's backstop can never disagree. Legacy unpinned
            // single-repo children skip the call entirely — byte-identical
            // admission for everything that exists today.
            if api::is_multi_repo(&policy.spec) || spec.repository.is_some() {
                let snap = api::Snapshot {
                    metadata: obj.metadata.clone(),
                    spec: spec.clone(),
                    status: None,
                };
                if let Err(e) = api::snapshot::effective_repository_ref(&snap, &policy.spec, ns) {
                    return Err(AdmissionError::Invalid(vec![e]));
                }
            }
            // Best-effort securityContext-compatibility warning for THIS run's
            // effective mover — `spec.mover` merged over the policy's (#464). Judging
            // it from the policy's mover alone would warn (or stay silent) about a
            // context this Snapshot has overridden. Same fail-open contract as the
            // SnapshotPolicy surface: the policy GET above already happened, so this
            // costs one Pod LIST and nothing else.
            let effective_mover = api::snapshot::effective_backup_mover(&spec, &policy.spec);
            warnings.extend(
                effective_mover
                    .as_ref()
                    .and_then(|m| m.privileged_mode_warning(api::common::MoverOperation::Backup)),
            );
            warnings.extend(
                crate::secctx::backup_warnings(
                    Some(client),
                    Some(ns),
                    effective_mover.as_ref(),
                    assessable_sources(&spec, &policy.spec),
                )
                .await,
            );
        }
    }

    let mut ops = Vec::new();

    // Origin-aware default deletionPolicy when absent (ADR §4.5):
    //   discovered → forced Retain; produced (scheduled/manual) → Delete.
    // (SnapshotPolicy.defaultDeletionPolicy inheritance is the controller's job once it
    // resolves the policyRef; the webhook only sets the safe origin-aware default.)
    // Unrecognized origin (`None`): stamp NOTHING — the controller's
    // conservative resolution treats an absent deletionPolicy on such a row as
    // forced Retain, and materializing any value here would claim a
    // classification this build doesn't have.
    if spec.deletion_policy.is_none()
        && let Some(origin) = origin
    {
        let default = match origin {
            Origin::Discovered => DeletionPolicy::Retain,
            // Replicated copy CRs are minted WITH `deletionPolicy: Delete`, so
            // this default only fires for a hand-made replicated-labeled row —
            // where the produced-row default is still the right answer (the
            // controller manages the dest-side manifest lifecycle).
            Origin::Scheduled | Origin::Manual | Origin::Adopted | Origin::Replicated => {
                DeletionPolicy::Delete
            }
        };
        ops.push(set_spec_field(
            &obj.data,
            "deletionPolicy",
            serde_json::to_value(default).expect("DeletionPolicy serializes"),
        ));
    }

    // Every Snapshot carries the snapshot-cleanup finalizer (ADR §4.5).
    ensure_finalizer_ops(&obj.metadata, &mut ops);

    // Stamp CONFIG_LABEL on CREATE only. Today the label is stamped by the schedule
    // controller and by the CLI's `snapshot now` — but a raw-`kubectl apply`'d manual
    // Snapshot with `spec.policyRef` never gets it, making it invisible to GFS
    // retention, the policy fan-out watch, and the SnapshotPolicy deletion cascade
    // (all of which select a policy's children by this label). Deliberately no
    // controller-side backfill of pre-existing CRs: retro-labeling would make a
    // previously-immortal raw-applied manual Snapshot GFS-prunable — silent data loss.
    if req.operation == Operation::Create
        && let Some(origin) = origin
        && let Some(value) = config_label_stamp(
            origin,
            spec.policy_ref.as_ref(),
            obj.metadata
                .namespace
                .as_deref()
                .or(req.namespace.as_deref())
                .unwrap_or_default(),
            obj.metadata.labels.as_ref(),
        )
    {
        ops.push(config_label_op(&obj.metadata, &value));
    }

    with_patch(with_warnings(resp, warnings), ops)
}

/// Which of the policy's `sources[]` this `Snapshot`'s admission warning may judge.
///
/// A `Snapshot` is a NARROWER object than the policy it runs: when it carries
/// `spec.source`, that pin names the ONE source this run covers, and the field exists
/// precisely so nothing has to guess (never a silent fallback to `sources[0]`). Warning
/// about the policy's other sources would name PVCs this run does not touch — up to
/// `N-1` spurious warnings per fanned-out child, repeated every schedule slot.
///
/// An out-of-range index yields an EMPTY slice, so admission stays silent rather than
/// warning about whichever source happens to sit at another position: the policy shrank
/// out from under the pin, and that is the reconciler's named terminal failure to
/// report, not something to guess at here.
///
/// With no pin (the ordinary single-source case, and pre-pin rows) the whole list is
/// assessable, exactly as on the `SnapshotPolicy` surface. Pure, so it unit-tests
/// without a cluster.
fn assessable_sources<'a>(
    spec: &SnapshotSpec,
    policy: &'a api::snapshot_policy::SnapshotPolicySpec,
) -> &'a [api::snapshot_policy::Source] {
    match spec.source.as_ref() {
        Some(pin) => policy
            .sources
            .get(pin.source_index as usize)
            .map(std::slice::from_ref)
            .unwrap_or_default(),
        None => &policy.sources,
    }
}

/// Decide whether a `Snapshot` referencing a `SnapshotPolicy` should have
/// `CONFIG_LABEL` stamped on it, and the value to stamp. Pure (no IO), so it
/// unit-tests without a cluster.
///
/// Fires only when ALL hold:
/// - `origin` is `Manual`, `Scheduled`, or `Adopted` — never `Discovered`: a
///   catalog-materialized Snapshot never ran through a policy, so a `policyRef`
///   on one (if any) doesn't earn the label. `Adopted` is the managed-row
///   exception: it was deliberately re-attached to a `SnapshotPolicy`, so it
///   earns the label exactly like a produced Snapshot. Never `Replicated`
///   either: a copy CR carries no `policyRef` by contract, and the config
///   label is what enrolls a row in a policy's GFS retention/cascade — a
///   replication copy must never be selected by any policy.
/// - `policy_ref` is present with a nonempty name.
/// - The ref targets the Snapshot's OWN namespace (absent/empty `namespace`, or equal
///   to `cr_namespace`). The stamped label value is a bare policy name with no
///   namespace component, so a cross-namespace ref must not mint a label that
///   collides with a same-named LOCAL policy.
/// - The label isn't already present, regardless of its value (idempotent: never
///   overwrite an existing value).
fn config_label_stamp(
    origin: Origin,
    policy_ref: Option<&PolicyRef>,
    cr_namespace: &str,
    existing_labels: Option<&BTreeMap<String, String>>,
) -> Option<String> {
    match origin {
        Origin::Discovered | Origin::Replicated => return None,
        Origin::Manual | Origin::Scheduled | Origin::Adopted => {}
    }

    let policy_ref = policy_ref?;
    if policy_ref.name.is_empty() {
        return None;
    }

    if let Some(ns) = policy_ref.namespace.as_deref()
        && !ns.is_empty()
        && ns != cr_namespace
    {
        return None;
    }

    if existing_labels.is_some_and(|labels| labels.contains_key(api::consts::CONFIG_LABEL)) {
        return None;
    }

    Some(policy_ref.name.clone())
}

/// Build the JSON-patch op that stamps `CONFIG_LABEL = value` on a `Snapshot`,
/// mirroring `set_spec_field`'s absent-parent handling: if `metadata.labels` is
/// absent, add the whole map; otherwise add just the key (an RFC 6902 `add` on an
/// existing map sets/creates that one member without clobbering siblings). Only
/// called once `config_label_stamp` has already confirmed the key is absent.
fn config_label_op(meta: &ObjectMeta, value: &str) -> PatchOperation {
    match &meta.labels {
        None => PatchOperation::Add(AddOperation {
            path: PointerBuf::from_tokens(["metadata", "labels"]),
            value: json!({ api::consts::CONFIG_LABEL: value }),
        }),
        Some(_) => PatchOperation::Add(AddOperation {
            path: PointerBuf::from_tokens(["metadata", "labels", api::consts::CONFIG_LABEL]),
            value: json!(value),
        }),
    }
}

/// Resolve a `Snapshot`'s origin from `status.origin` (canonical) or the
/// `kopiur.home-operations.com/origin` label (CREATE-time fallback, before any
/// status has ever been written), defaulting to `manual` for user-created
/// backups with no marker. Mirrors the controller's `resolve_origin`
/// (`crates/controller/src/snapshot/plan.rs`) — status-first, NOT label-first.
///
/// This ordering is load-bearing with adoption in play (M1+): the label lives on
/// `metadata`, which a user can edit freely, while `status` is a subresource only
/// the controller can write. A label-first resolution would let a user flip a
/// `discovered` row's label to `adopted` and unlock `deletionPolicy: Delete` at
/// admission while the controller still treats the row as `discovered` (forced
/// `Retain`) — an admitted spec the controller's own reconcile invariants
/// disagree with. Status-first closes that gap.
///
/// Audit-verified safe for the cases that predate this flip: at CREATE,
/// `status.origin` is always absent (a brand-new object has no status yet), so
/// the label fallback preserves every existing admission default exactly.
/// Already-`discovered` rows carry `status.origin` (stamped by the catalog scan),
/// so they were never depending on the label winning. `produced` (scheduled/
/// manual) rows get `status.origin` written shortly after creation and their
/// admission-time defaulting never depended on which arm won either.
///
/// Parsing is the total `Origin::parse` — a marker that does not parse yields
/// **`None`**, never `Manual` (the pre-parse default, which would have granted
/// an unknown-origin row the full produced-row admission surface: a `Delete`
/// deletionPolicy default and the policy config label). The caller treats
/// `None` as warn-and-inert; only "no marker at all" is `Manual`.
fn backup_origin(meta: &ObjectMeta, data: &Value) -> Option<Origin> {
    let from_label = meta
        .labels
        .as_ref()
        .and_then(|l| l.get(api::consts::ORIGIN_LABEL))
        .map(|s| s.as_str());
    let from_status = data
        .get("status")
        .and_then(|s| s.get("origin"))
        .and_then(|v| v.as_str());
    match from_status.or(from_label) {
        // A user `kubectl create`-ing a Snapshot with no origin marker is manual.
        None => Some(Origin::Manual),
        Some(marker) => Origin::parse(marker),
    }
}

// --- SnapshotSchedule ---------------------------------------------------------

fn handle_snapshot_schedule(
    req: &AdmissionRequest<DynamicObject>,
    resp: AdmissionResponse,
) -> AdmissionResult {
    let obj = raw_object(req)?;
    let data = &obj.data;
    let spec: SnapshotScheduleSpec =
        decode_spec(data).map_err(|source| AdmissionError::SpecDecode {
            kind: "SnapshotSchedule",
            source,
        })?;

    let mut errs = api::validate::validate_backup_schedule(&spec);
    // Admission-only: the jitter 24h cap and the non-negative
    // `startingDeadlineSeconds` rule, both tightenings over stored fields.
    errs.extend(api::validate::validate_backup_schedule_admission_extras(
        &spec,
    ));
    if !errs.is_empty() {
        return Err(AdmissionError::Invalid(errs));
    }

    // No spec-mutating defaulting here: `schedule.runOnCreate` (false) and
    // `schedule.concurrencyPolicy` (Forbid) now carry real OpenAPI `default:`s in the
    // CRD schema (ADR-0005 §1), so the apiserver materializes them. The webhook writes
    // no user spec (the status-only-write invariant, ADR-0005 §14(d)) — a write-back
    // into spec makes Argo/Flux perpetually `OutOfSync`.

    // Non-blocking footgun warning for a sub-hourly cadence (issue #249): per-run
    // Snapshot CRs accumulate up to the retention window and each re-reconciles for
    // its whole life, so a sub-hourly schedule with a wide retention can pile up
    // thousands of CRs. A warning, not a rejection — sub-hourly is legitimate.
    let mut warnings: Vec<String> = api::validate::schedule_cr_growth_warning(&spec.schedule.cron)
        .into_iter()
        .collect();
    // #547: each run's Snapshot (and backup Job) is `<schedule>-<14 digits>`.
    if req.operation == Operation::Create
        && let Some(name) = obj.metadata.name.as_deref()
    {
        warnings.extend(api::validate::scheduled_job_name_length_warning(name));
    }
    Ok(with_warnings(resp, warnings))
}

// --- Restore ----------------------------------------------------------------

async fn handle_restore(
    req: &AdmissionRequest<DynamicObject>,
    resp: AdmissionResponse,
    client: Option<&Client>,
) -> AdmissionResult {
    let obj = raw_object(req)?;
    let spec: RestoreSpec =
        decode_spec(&obj.data).map_err(|source| AdmissionError::SpecDecode {
            kind: "Restore",
            source,
        })?;

    let mut errs = api::validate::validate_restore_spec(&spec);
    errs.extend(api::validate::validate_cache_legacy_budgets_for(
        &spec,
        decode_old_spec::<RestoreSpec>(req).as_ref(),
    ));
    if !errs.is_empty() {
        return Err(AdmissionError::Invalid(errs));
    }

    let mut warnings: Vec<String> = Vec::new();
    if let Some(repo) = &spec.repository {
        apply_tenancy(
            tenancy_for(repo, req.namespace.as_deref(), client).await,
            repo,
            "spec.repository",
            DenialPrefix::Bare,
            &mut warnings,
        )?;
    }

    // `fromPolicy` repository selection (#368): decided by the shared
    // `select_restore_repository` kernel — the resolver backstop uses the same
    // function, so the webhook and the controller can never disagree. Refuses:
    // a multi-repository policy with no `spec.repository` selection (the N
    // members are independent captures; repository #1 is never guessed), and
    // an explicit `spec.repository` that is not a member of the policy's set
    // (a typo must not silently read a repository the recipe never wrote to —
    // this check applies to the single-repo shape too). Best-effort referent
    // read: no client or an unreadable/absent policy degrades to admit (the
    // controller's resolver is the backstop), same posture as the Snapshot
    // referent checks above.
    if req.operation == Operation::Create
        && let api::restore::RestoreSource::FromPolicy(fp) = &spec.source
        && let Some(client) = client
    {
        let restore_ns = obj
            .metadata
            .namespace
            .as_deref()
            .or(req.namespace.as_deref())
            .unwrap_or_default();
        let policy_ns = fp.namespace.as_deref().unwrap_or(restore_ns);
        let policies: Api<kopiur_api::SnapshotPolicy> = Api::namespaced(client.clone(), policy_ns);
        let policy = referent::fetch(&policies, &fp.name).await;
        if policy.is_missing() {
            warnings.push(missing_referent_warning(
                "spec.source.fromPolicy",
                &format!("SnapshotPolicy \"{policy_ns}/{}\"", fp.name),
            ));
        }
        if let Referent::Found(policy) = policy
            && let Err(e) = api::snapshot_policy::select_restore_repository(
                &policy.spec,
                &fp.name,
                policy_ns,
                spec.repository.as_ref(),
                restore_ns,
            )
        {
            return Err(AdmissionError::Invalid(vec![e]));
        }
    }

    // Best-effort, non-blocking restore-direction securityContext warning.
    let target_pvc = match &spec.target {
        api::restore::RestoreTarget::PvcRef(r) => Some(r.name.as_str()),
        api::restore::RestoreTarget::Pvc(t) => Some(t.name.as_str()),
        // Neither writes a PVC, so there is no destination ownership to warn about.
        api::restore::RestoreTarget::Populator(_) | api::restore::RestoreTarget::StreamExec(_) => {
            None
        }
    };
    warnings.extend(
        spec.mover
            .as_ref()
            .and_then(|m| m.privileged_mode_warning(api::common::MoverOperation::Restore)),
    );
    warnings.extend(
        crate::secctx::restore_warnings(
            client,
            req.namespace.as_deref(),
            spec.mover.as_ref(),
            target_pvc,
        )
        .await,
    );
    // #547: the restore Job takes this Restore's name.
    if req.operation == Operation::Create
        && let Some(name) = obj.metadata.name.as_deref()
    {
        warnings.extend(api::validate::job_name_length_warning("Restore", name));
    }
    Ok(with_warnings(resp, warnings))
}

// --- Maintenance ------------------------------------------------------------

async fn handle_maintenance(
    req: &AdmissionRequest<DynamicObject>,
    resp: AdmissionResponse,
    client: Option<&Client>,
) -> AdmissionResult {
    let obj = raw_object(req)?;
    let spec: MaintenanceSpec =
        decode_spec(&obj.data).map_err(|source| AdmissionError::SpecDecode {
            kind: "Maintenance",
            source,
        })?;

    let mut errs = api::validate::validate_maintenance(&spec);
    // Admission-only: the quick/full jitter windows, which the shared aggregate has
    // never validated at all — so PARSE and bound are both new rejections here.
    errs.extend(api::validate::validate_maintenance_admission_extras(&spec));
    // Skipped for a VERIFIED projection of a repository (#707/#714 review): the
    // controller-owner repository is fetched, its uid matched, and its own
    // `spec.maintenance.mover.cache` must equal this object's.
    let parent_cache = verified_parent_maintenance_cache(req, &obj.metadata, client).await;
    errs.extend(api::validate::validate_maintenance_cache_legacy_budgets(
        &spec,
        decode_old_spec::<MaintenanceSpec>(req).as_ref(),
        parent_cache.as_ref().map(Option::as_ref),
    ));
    if !errs.is_empty() {
        return Err(AdmissionError::Invalid(errs));
    }

    // The run-now annotations are user input too: refuse garbage at admission
    // (same shared parser the controller uses) so a typo'd timestamp can't
    // reach the reconciler. Objects annotated while the webhook was down are
    // still degraded gracefully controller-side.
    if let Err(message) = api::maintenance::parse_run_annotations(obj.metadata.annotations.as_ref())
    {
        return Err(AdmissionError::Invalid(vec![
            ValidationError::InvalidRunAnnotation { message },
        ]));
    }

    let mut warnings = Vec::new();
    apply_tenancy(
        tenancy_for(&spec.repository, req.namespace.as_deref(), client).await,
        &spec.repository,
        "spec.repository",
        DenialPrefix::Bare,
        &mut warnings,
    )?;

    Ok(with_warnings(resp, warnings))
}

// --- replication run-now annotation -----------------------------------------

/// The `kubectl kopiur` invocation that stamps a `RepositoryReplication` run
/// request, quoted verbatim in the fix hint.
const REPOSITORY_REPLICATION_RUN_COMMAND: &str = "kubectl kopiur replication run --kind repository";
/// The `SnapshotReplication` counterpart.
const SNAPSHOT_REPLICATION_RUN_COMMAND: &str = "kubectl kopiur replication run --kind snapshot";

/// The `spec.maintenance.mover.cache` of the repository this `Maintenance` claims
/// as its controller owner — `Some` only when that repository exists and its uid
/// matches the owner reference, so a user-written owner reference alone proves
/// nothing (#714 review). `None` (no exemption, fail closed) without a client, on
/// any lookup error, or on a uid mismatch.
///
/// The owner is read through [`crate::referent::fetch`] like every other
/// point-read, but with the OPPOSITE polarity to a reference check: only a
/// verified [`crate::referent::Referent::Found`] grants the exemption; a
/// `Missing` owner and an `Unreadable` one both deny it.
async fn verified_parent_maintenance_cache(
    req: &AdmissionRequest<DynamicObject>,
    meta: &ObjectMeta,
    client: Option<&Client>,
) -> Option<Option<api::common::CacheDefaults>> {
    let owner = api::validate::repository_controller_ref(
        meta.owner_references.as_deref().unwrap_or_default(),
    )?;
    let client = client?;
    let cache_of = |m: Option<api::maintenance::RepositoryMaintenanceSpec>| {
        m.and_then(|m| m.mover).and_then(|m| m.cache)
    };
    let (uid, cache) = if owner.kind == "ClusterRepository" {
        let api: Api<api::ClusterRepository> = Api::all(client.clone());
        let r = verified_owner(crate::referent::fetch(&api, &owner.name).await)?;
        (r.metadata.uid, cache_of(r.spec.maintenance))
    } else {
        let api: Api<api::Repository> = Api::namespaced(client.clone(), req.namespace.as_deref()?);
        let r = verified_owner(crate::referent::fetch(&api, &owner.name).await)?;
        (r.metadata.uid, cache_of(r.spec.maintenance))
    };
    (uid.as_deref() == Some(owner.uid.as_str())).then_some(cache)
}

/// **Pure.** The owner repository for the managed-Maintenance cache exemption,
/// only when it was verifiably read. Exhaustive so a new [`crate::referent::Referent`]
/// state cannot silently grant the exemption: NotFound and any read error are
/// "no exemption" (fail closed), the opposite of a reference check's "admit on
/// NotFound".
fn verified_owner<T>(read: crate::referent::Referent<T>) -> Option<T> {
    use crate::referent::Referent;
    match read {
        Referent::Found(owner) => Some(owner),
        Referent::Missing | Referent::Unreadable(_) => None,
    }
}

/// Refuse a malformed `run-requested` annotation at admission (issue #380).
///
/// The annotation is user input on both replication kinds exactly as it is on
/// `Maintenance`, and it flows into a scheduling decision — so a typo'd
/// timestamp is refused here rather than reaching a reconciler that can only
/// surface it as a condition. Same shared parser the controller uses (one
/// validator, two callers); objects annotated while the webhook was down are
/// still degraded gracefully controller-side.
fn refuse_malformed_run_annotation(
    obj: &DynamicObject,
    run_command: &str,
) -> Result<(), AdmissionError> {
    api::common::parse_run_requested_at(obj.metadata.annotations.as_ref(), run_command).map_err(
        |message| AdmissionError::Invalid(vec![ValidationError::InvalidRunAnnotation { message }]),
    )?;
    Ok(())
}

// --- RepositoryReplication --------------------------------------------------

async fn handle_repository_replication(
    req: &AdmissionRequest<DynamicObject>,
    resp: AdmissionResponse,
    client: Option<&Client>,
) -> AdmissionResult {
    let obj = raw_object(req)?;
    let spec: RepositoryReplicationSpec =
        decode_spec(&obj.data).map_err(|source| AdmissionError::SpecDecode {
            kind: "RepositoryReplication",
            source,
        })?;

    let mut errs = api::validate::validate_repository_replication(&spec);
    // Admission-only: the schedule jitter, never validated by the shared aggregate.
    errs.extend(api::validate::validate_repository_replication_admission_extras(&spec));
    errs.extend(api::validate::validate_cache_legacy_budgets_for(
        &spec,
        decode_old_spec::<RepositoryReplicationSpec>(req).as_ref(),
    ));
    if !errs.is_empty() {
        return Err(AdmissionError::Invalid(errs));
    }

    refuse_malformed_run_annotation(obj, REPOSITORY_REPLICATION_RUN_COMMAND)?;

    // Tenancy: a ClusterRepository sourceRef is gated against allowedNamespaces.
    // A sourceRef that does not exist yet is admitted with a warning (#677).
    let mut warnings = Vec::new();
    apply_tenancy(
        tenancy_for(&spec.source_ref, req.namespace.as_deref(), client).await,
        &spec.source_ref,
        "spec.sourceRef",
        DenialPrefix::Bare,
        &mut warnings,
    )?;

    // §13(d): the destination must differ from the source's backend (no self-mirror),
    // and the source/destination auth pair must be safe in one mover pod (a same-kind
    // static/workload-identity mix leaks the static env into the ambient chain).
    // Resolve the source backend via the client and compare. Best-effort — a missing
    // client / unresolvable source skips these checks (the structural validations
    // above already ran); a source that does not exist yet is admitted with a
    // warning and the controller/mover re-validate once it does (#677).
    if let Some(client) = client {
        let source =
            resolve_source_backend(client, &spec.source_ref, req.namespace.as_deref()).await;
        note_missing(
            &source,
            "spec.sourceRef",
            &spec.source_ref,
            req.namespace.as_deref(),
            &mut warnings,
        );
        if let Referent::Found(source_backend) = source {
            check_replication_pair(&source_backend, &spec.destination)?;
        }
    }

    Ok(with_warnings(resp, warnings))
}

/// The §13(d) source/destination pair rules for a `RepositoryReplication`, once
/// the source's backend is known: no self-mirror, no shared in-pod filesystem
/// mount path, and a safe auth pair for one mover pod.
fn check_replication_pair(
    source_backend: &api::backend::Backend,
    destination: &api::backend::Backend,
) -> Result<(), AdmissionError> {
    if !api::validate::replication_destination_differs(source_backend, destination) {
        return Err(AdmissionError::Invalid(vec![
            ValidationError::ReplicationDestinationSameAsSource {
                backend: destination.kind_str().to_string(),
            },
        ]));
    }
    if let Some(path) =
        api::validate::replication_filesystem_mount_collision(source_backend, destination)
    {
        return Err(AdmissionError::Invalid(vec![
            ValidationError::ReplicationMountPathCollision { path },
        ]));
    }
    api::validate::validate_replication_auth(
        source_backend,
        destination,
        api::validate::AuthPairKind::Replication,
    )
    .map_err(|e| AdmissionError::Invalid(vec![e]))
}

// --- SnapshotReplication ----------------------------------------------------

async fn handle_snapshot_replication(
    req: &AdmissionRequest<DynamicObject>,
    resp: AdmissionResponse,
    client: Option<&Client>,
) -> AdmissionResult {
    let obj = raw_object(req)?;
    let spec: SnapshotReplicationSpec =
        decode_spec(&obj.data).map_err(|source| AdmissionError::SpecDecode {
            kind: "SnapshotReplication",
            source,
        })?;

    let mut errs = api::validate::validate_snapshot_replication(&spec);
    // Admission-only: the jitter 24h cap (the parse half is already shared).
    errs.extend(api::validate::validate_snapshot_replication_admission_extras(&spec));
    let old_srepl = decode_old_spec::<SnapshotReplicationSpec>(req);
    errs.extend(api::validate::validate_cache_legacy_budgets_for(
        &spec,
        old_srepl.as_ref(),
    ));
    // Two kopia caches share its volume (#714 review).
    errs.extend(api::validate::validate_snapshot_replication_cache_minimum(
        &spec,
        old_srepl.as_ref(),
    ));
    if !errs.is_empty() {
        return Err(AdmissionError::Invalid(errs));
    }

    refuse_malformed_run_annotation(obj, SNAPSHOT_REPLICATION_RUN_COMMAND)?;

    // Tenancy on BOTH refs (fail closed, per the shared `tenancy_for` semantics):
    // the mover opens the source read-only AND writes the destination, so a
    // ClusterRepository on EITHER side must permit this namespace. The denial
    // names which ref failed — with two ClusterRepository refs a bare repo name
    // would not say which one to fix. A ref whose repository does not exist yet
    // is admitted with a warning (#677).
    let mut warnings = Vec::new();
    for (field, rref) in [
        ("spec.sourceRef", &spec.source_ref),
        ("spec.destinationRef", &spec.destination_ref),
    ] {
        apply_tenancy(
            tenancy_for(rref, req.namespace.as_deref(), client).await,
            rref,
            field,
            DenialPrefix::Field,
            &mut warnings,
        )?;
    }

    // Client-dependent checks are best-effort — no client (unit tests, a webhook
    // running without one) or an unresolvable repo skips them rather than
    // guessing (the structural validations above already ran, and the
    // controller/mover re-validate at run time), mirroring
    // `handle_repository_replication`'s degrade posture.
    let Some(client) = client else {
        return Ok(with_warnings(resp, warnings));
    };
    let ns = req.namespace.as_deref();
    let source_backend = resolve_source_backend(client, &spec.source_ref, ns).await;
    let dest_backend = resolve_source_backend(client, &spec.destination_ref, ns).await;
    note_missing(
        &source_backend,
        "spec.sourceRef",
        &spec.source_ref,
        ns,
        &mut warnings,
    );
    note_missing(
        &dest_backend,
        "spec.destinationRef",
        &spec.destination_ref,
        ns,
        &mut warnings,
    );
    if let (Referent::Found(src), Referent::Found(dst)) = (&source_backend, &dest_backend) {
        // §13(d) analogue: two DIFFERENT refs must not resolve to one storage
        // target — the "copy" would read and write a single repository. The pure
        // validator already rejected the literal same-ref case; this is the
        // resolved-backend backstop.
        if !api::validate::replication_destination_differs(src, dst) {
            return Err(AdmissionError::Invalid(vec![
                ValidationError::SnapshotReplicationSameStorage {
                    source_ref: repository_ref_label(&spec.source_ref),
                    destination_ref: repository_ref_label(&spec.destination_ref),
                    backend: dst.kind_str().to_string(),
                },
            ]));
        }
        // Two distinct fs repos sharing one in-pod path would put two
        // volumeMounts at a single mountPath in the mover pod — refuse here
        // rather than fail at Job-create time.
        if let Some(path) = api::validate::replication_filesystem_mount_collision(src, dst) {
            return Err(AdmissionError::Invalid(vec![
                ValidationError::ReplicationMountPathCollision { path },
            ]));
        }
        // One mover pod carries both credential sets, so the same
        // static/workload-identity mixing rules apply verbatim.
        if let Err(e) = api::validate::validate_replication_auth(
            src,
            dst,
            api::validate::AuthPairKind::Replication,
        ) {
            return Err(AdmissionError::Invalid(vec![e]));
        }
    }

    // Identity overlap vs the DESTINATION's own SnapshotPolicies: deny the
    // data-loss combination (overlap + `pruning: mirrorSource`), warn otherwise.
    // Best-effort like everything above — an empty identity list (failed LIST,
    // nothing resolvable) skips it; the runtime condition is the backstop.
    let identities = crate::replication_overlap::dest_policy_identities(
        client,
        &spec.destination_ref,
        ns.unwrap_or_default(),
    )
    .await;
    let (include, exclude) = selection_matchers(&spec);
    let overlapping = api::validate::replication_identity_overlap(include, exclude, &identities);
    if overlapping.is_empty() {
        return Ok(with_warnings(resp, warnings));
    }
    // Exhaustive over Pruning so a new mode must decide its overlap rule here.
    let mirror_source = match &spec.pruning {
        Some(Pruning::MirrorSource(_)) => true,
        Some(Pruning::None(_) | Pruning::Retention(_)) | None => false,
    };
    if mirror_source {
        return Err(AdmissionError::Invalid(vec![
            ValidationError::SnapshotReplicationOverlapMirrorSource {
                identities: overlapping,
            },
        ]));
    }
    warnings.push(format!(
        "spec.selection overlaps {} that the destination also writes directly, so \
         replicated copies will mix with them. If unintended, exclude them via \
         spec.selection.identities.exclude",
        api::error::describe_overlapping_identities(&overlapping)
    ));
    Ok(with_warnings(resp, warnings))
}

/// The replication's identity matchers, or empty slices when no selection is
/// set (absent selection = every identity, which is exactly what empty
/// `include`/`exclude` lists mean to the shared matcher).
fn selection_matchers(spec: &SnapshotReplicationSpec) -> (&[IdentityMatcher], &[IdentityMatcher]) {
    match spec.selection.as_ref().and_then(|s| s.identities.as_ref()) {
        Some(ids) => (&ids.include, &ids.exclude),
        None => (&[], &[]),
    }
}

/// Render a `RepositoryRef` for an error message: `Repository billing/nas` /
/// `ClusterRepository offsite` (namespace only when the ref pins one).
fn repository_ref_label(r: &RepositoryRef) -> String {
    let kind = match r.kind {
        RepositoryKind::Repository => "Repository",
        RepositoryKind::ClusterRepository => "ClusterRepository",
    };
    match r.namespace.as_deref() {
        Some(ns) if !ns.is_empty() => format!("{kind} {ns}/{}", r.name),
        _ => format!("{kind} {}", r.name),
    }
}

/// Resolve a replication source's backend from its `RepositoryRef` (a namespaced
/// `Repository` or a cluster-scoped `ClusterRepository`), through the shared
/// [`referent::fetch`]: `Missing` admits with a warning (#677) and `Unreadable`
/// skips the backend checks rather than guessing. A namespaced ref with no
/// resolvable namespace cannot be read at all and is treated as unreadable-skip.
async fn resolve_source_backend(
    client: &Client,
    source: &RepositoryRef,
    consumer_namespace: Option<&str>,
) -> Referent<api::backend::Backend> {
    match source.kind {
        RepositoryKind::Repository => {
            let Some(ns) = source.namespace.as_deref().or(consumer_namespace) else {
                return Referent::Unreadable(kube::Error::Api(
                    kube::core::Status::failure(
                        "a namespaced Repository reference with no resolvable namespace",
                        "BadRequest",
                    )
                    .with_code(400)
                    .boxed(),
                ));
            };
            let api: Api<api::Repository> = Api::namespaced(client.clone(), ns);
            referent::fetch(&api, &source.name)
                .await
                .map(|r| r.spec.backend)
        }
        RepositoryKind::ClusterRepository => {
            let api: Api<api::ClusterRepository> = Api::all(client.clone());
            referent::fetch(&api, &source.name)
                .await
                .map(|r| r.spec.backend)
        }
    }
}

/// How a tenancy DENIAL is worded: bare (the CR has one repository ref, so the
/// repository name alone is unambiguous) or prefixed with the spec field (two
/// refs, or a ref not at `spec.repository`).
#[derive(Clone, Copy)]
enum DenialPrefix {
    /// [`AdmissionError::Tenancy`] — the historical single-ref wording.
    Bare,
    /// [`AdmissionError::RefTenancy`] — `"<field>: <denial>"`.
    Field,
}

/// Fold one ref's [`TenancyDecision`] into the handler outcome. Exhaustive, so a
/// new decision cannot be silently treated as allow or deny:
///
/// - `Allow` → continue.
/// - `RepoMissing` → **admit** with a missing-referent warning (issue #677); the
///   controller enforces the gate once the repository exists.
/// - `Deny` → the typed denial, worded per [`DenialPrefix`].
fn apply_tenancy(
    decision: TenancyDecision,
    rref: &RepositoryRef,
    field: &'static str,
    prefix: DenialPrefix,
    warnings: &mut Vec<String>,
) -> Result<(), AdmissionError> {
    match decision {
        TenancyDecision::Allow => Ok(()),
        TenancyDecision::RepoMissing { .. } => {
            warnings.push(missing_referent_warning(field, &referent_label(rref, None)));
            Ok(())
        }
        TenancyDecision::Deny(denial) => Err(match prefix {
            DenialPrefix::Bare => denial.into(),
            DenialPrefix::Field => AdmissionError::RefTenancy {
                field,
                source: denial,
            },
        }),
    }
}

/// Push a missing-referent warning when `referent` is [`Referent::Missing`].
fn note_missing<T>(
    referent: &Referent<T>,
    field: &str,
    rref: &RepositoryRef,
    consumer_namespace: Option<&str>,
    warnings: &mut Vec<String>,
) {
    if referent.is_missing() {
        warnings.push(missing_referent_warning(
            field,
            &referent_label(rref, consumer_namespace),
        ));
    }
}

/// `ClusterRepository "offsite"` / `Repository "billing/nas"` — the quoted target
/// of a missing-referent warning. A namespaced ref shows its effective namespace
/// when one is known. Kept identical across call sites so [`with_warnings`]'s
/// de-duplication collapses two checks reporting the same absent repository.
fn referent_label(rref: &RepositoryRef, consumer_namespace: Option<&str>) -> String {
    match rref.kind {
        RepositoryKind::ClusterRepository => format!("ClusterRepository {:?}", rref.name),
        RepositoryKind::Repository => match rref.namespace.as_deref().or(consumer_namespace) {
            Some(ns) if !ns.is_empty() => format!("Repository {:?}", format!("{ns}/{}", rref.name)),
            _ => format!("Repository {:?}", rref.name),
        },
    }
}

// --- ClusterRepository ------------------------------------------------------

async fn handle_cluster_repository(
    req: &AdmissionRequest<DynamicObject>,
    resp: AdmissionResponse,
    client: Option<&Client>,
) -> AdmissionResult {
    let obj = raw_object(req)?;
    let spec: ClusterRepositorySpec =
        decode_spec(&obj.data).map_err(|source| AdmissionError::SpecDecode {
            kind: "ClusterRepository",
            source,
        })?;

    // Decode the old spec once (UPDATE only) — reused by both the create-time
    // immutability check and the identityDefaults edit guard below.
    let old_spec = (req.operation == Operation::Update)
        .then(|| decode_old_spec::<ClusterRepositorySpec>(req))
        .flatten();

    let mut errs = api::validate::validate_cluster_repository(&spec);
    errs.extend(api::validate::validate_cache_legacy_budgets_for(
        &spec,
        old_spec.as_ref(),
    ));
    // Create-time immutability (ADR-0005 §7): on UPDATE, reject changes to
    // `create.{splitter,hash,encryption,ecc}` — kopia bakes them into the repository
    // format. The password Secret reference is intentionally NOT locked (a rename with
    // identical content must pass). CREATE has no old object, so the check is UPDATE-only.
    if let Some(old) = &old_spec {
        errs.extend(api::validate::validate_cluster_repository_immutability(
            old, &spec,
        ));
    }
    // #380: a migrate-mode seed must not name the ClusterRepository being
    // defined. Needs the object's own name, which the spec does not carry.
    //
    // Deliberately NO `tenancy_for` here, unlike `handle_repository` below: the
    // gate answers "may THIS namespace use that ClusterRepository", and a
    // cluster-scoped author has no consumer namespace — `tenancy_for` would
    // return `NoConsumerNamespace` and deny every cluster-to-cluster seed. The
    // author of a `ClusterRepository` is already the privileged party the gate
    // exists to protect namespaces FROM.
    if let Err(e) = api::validate::validate_seed_not_self(
        spec.seed.as_ref(),
        RepositoryKind::ClusterRepository,
        obj.metadata.name.as_deref().unwrap_or(req.name.as_str()),
        "",
    ) {
        errs.push(e);
    }
    if !errs.is_empty() {
        return Err(AdmissionError::Invalid(errs));
    }

    let mut warnings =
        api::validate::repository_warnings(&spec.backend, spec.mover_defaults.as_ref());

    // identityDefaults edit guard (silent fleet-wide re-identification): editing
    // identityDefaults on a live ClusterRepository re-resolves every consumer
    // SnapshotPolicy's identity on its next backup with no per-policy edit to
    // acknowledge it — reject unless the repository carries the
    // allow-identity-change annotation. UPDATE-only (see
    // `identity_repo_edit`'s module doc for the accepted CREATE residual gap:
    // a delete + re-apply has no oldObject to diff, so it bypasses this guard by
    // design). Degrades to allow when there is no client or the consumer LIST
    // fails (fail-open, same posture as the fork/collision guards).
    if let Some(old) = &old_spec {
        let name = obj.metadata.name.as_deref().unwrap_or(req.name.as_str());
        let self_key = crate::identity_collision::repo_key(
            &RepositoryRef {
                kind: RepositoryKind::ClusterRepository,
                name: name.to_string(),
                namespace: None,
            },
            "",
        );
        let outcome = crate::identity_repo_edit::check_repository_identity_change(
            client,
            &self_key,
            old.identity_defaults.as_ref(),
            spec.identity_defaults.as_ref(),
            obj.metadata.annotations.as_ref(),
        )
        .await;
        if let Some(err) = outcome.error {
            return Err(AdmissionError::Invalid(vec![err]));
        }
        if !outcome.consumers.is_empty() {
            // Allowed only because it was acknowledged (see
            // `check_repository_identity_change`): non-empty consumers with no
            // error implies the ack annotation was present.
            warnings.push(format!(
                "identityDefaults change acknowledged: this re-identifies {}",
                api::error::describe_identity_change_consumers(&outcome.consumers)
            ));
        }
    }

    Ok(with_warnings(resp, warnings))
}

// --- Repository -------------------------------------------------------------

async fn handle_repository(
    req: &AdmissionRequest<DynamicObject>,
    resp: AdmissionResponse,
    client: Option<&Client>,
) -> AdmissionResult {
    let obj = raw_object(req)?;
    let spec: RepositorySpec =
        decode_spec(&obj.data).map_err(|source| AdmissionError::SpecDecode {
            kind: "Repository",
            source,
        })?;

    // Decode the old spec once (UPDATE only) — reused by both the create-time
    // immutability check and the identityDefaults edit guard below.
    let old_spec = (req.operation == Operation::Update)
        .then(|| decode_old_spec::<RepositorySpec>(req))
        .flatten();

    let mut errs = api::validate::validate_repository(&spec);
    errs.extend(api::validate::validate_cache_legacy_budgets_for(
        &spec,
        old_spec.as_ref(),
    ));
    // Create-time immutability (ADR-0005 §7), UPDATE-only: `create.*` algorithms only;
    // the password Secret reference is mutable (a rename with identical content passes).
    if let Some(old) = &old_spec {
        errs.extend(api::validate::validate_repository_immutability(old, &spec));
    }
    // #380: the two `spec.seed` rules that need this request's own identity —
    // the seeding Job runs in this namespace and reads its blob-source Secret
    // via namespace-local `envFrom`, and a migrate seed must not name this very
    // Repository. Everything else about `spec.seed` is already covered by
    // `validate_repository` above.
    let repo_namespace = obj
        .metadata
        .namespace
        .as_deref()
        .or(req.namespace.as_deref())
        .unwrap_or_default();
    if let Err(e) =
        api::validate::validate_seed_secret_namespace(spec.seed.as_ref(), repo_namespace)
    {
        errs.push(e);
    }
    if let Err(e) = api::validate::validate_seed_not_self(
        spec.seed.as_ref(),
        RepositoryKind::Repository,
        obj.metadata.name.as_deref().unwrap_or(req.name.as_str()),
        repo_namespace,
    ) {
        errs.push(e);
    }
    if !errs.is_empty() {
        return Err(AdmissionError::Invalid(errs));
    }

    // Tenancy: a namespaced Repository seeding from a cluster-scoped
    // `ClusterRepository` is a CONSUMER of it — the seed mover reads that
    // repository's snapshots into this namespace — so it goes through the same
    // fail-closed `allowedNamespaces` gate as any other consumer ref (mirroring
    // the `SnapshotReplication` gates above). A `Repository` seed source is not
    // gated here, exactly as elsewhere.
    let mut warnings =
        api::validate::repository_warnings(&spec.backend, spec.mover_defaults.as_ref());
    if let Some(seed) = &spec.seed
        && let Some(source) = api::seed::seed_repository_ref(seed)
    {
        apply_tenancy(
            tenancy_for(source, req.namespace.as_deref(), client).await,
            source,
            "spec.seed.from.repository",
            DenialPrefix::Field,
            &mut warnings,
        )?;
    }

    // identityDefaults edit guard (silent re-identification): same rule as
    // `handle_cluster_repository` above. The consumer SnapshotPolicy LIST is
    // cluster-wide, not scoped to this Repository's own namespace —
    // `RepositoryRef.namespace` is a documented, supported cross-namespace
    // reference (see `api::common::RepositoryRef`), so a namespaced
    // Repository's consumers are NOT confined to its own namespace. This
    // mirrors the pre-existing collision guard
    // (`identity_collision::check_identity_collision` uses `Api::all`
    // unconditionally). Degrades to allow (fail-open) when there is no client
    // or the LIST fails — including a 403 under a namespaced Role install —
    // same posture as the fork/collision guards (see
    // `identity_repo_edit::affected_consumers`'s doc).
    if let Some(old) = &old_spec {
        let name = obj.metadata.name.as_deref().unwrap_or(req.name.as_str());
        let namespace = obj
            .metadata
            .namespace
            .as_deref()
            .or(req.namespace.as_deref())
            .unwrap_or_default();
        let self_key = crate::identity_collision::repo_key(
            &RepositoryRef {
                kind: RepositoryKind::Repository,
                name: name.to_string(),
                namespace: None,
            },
            namespace,
        );
        let outcome = crate::identity_repo_edit::check_repository_identity_change(
            client,
            &self_key,
            old.identity_defaults.as_ref(),
            spec.identity_defaults.as_ref(),
            obj.metadata.annotations.as_ref(),
        )
        .await;
        if let Some(err) = outcome.error {
            return Err(AdmissionError::Invalid(vec![err]));
        }
        if !outcome.consumers.is_empty() {
            warnings.push(format!(
                "identityDefaults change acknowledged: this re-identifies {}",
                api::error::describe_identity_change_consumers(&outcome.consumers)
            ));
        }
    }

    Ok(with_warnings(resp, warnings))
}

// --- shared tenancy adapter -------------------------------------------------

/// Gate a consumer's `RepositoryRef` against `ClusterRepository` tenancy.
///
/// - `Repository` refs are not gated here (cross-namespace `Repository` references
///   are allowed and RBAC-gated elsewhere).
/// - `ClusterRepository` refs go through the **fail-closed** resolver
///   ([`tenancy::resolve_tenancy_inputs`]): it fetches the `ClusterRepository` + the
///   consumer namespace's labels and evaluates the gate. No client / unresolvable
///   inputs → deny.
async fn tenancy_for(
    repo: &RepositoryRef,
    consumer_namespace: Option<&str>,
    client: Option<&Client>,
) -> TenancyDecision {
    match repo.kind {
        RepositoryKind::Repository => TenancyDecision::Allow,
        RepositoryKind::ClusterRepository => {
            // validate_repository_ref already rejected a set namespace; the consumer's
            // own namespace is what the gate is evaluated against.
            let Some(ns) = consumer_namespace else {
                return TenancyDecision::Deny(TenancyDenial::NoConsumerNamespace);
            };
            tenancy::resolve_tenancy_inputs(client, ns, &repo.name).await
        }
    }
}

/// Build a JSON-patch op that sets `spec.<field>`, creating `/spec` first if the raw
/// object had no spec object at all (an empty discovered `Snapshot`). We use a `test`
/// guard only when `/spec` is known present to keep patches minimal.
fn set_spec_field(data: &Value, field: &str, value: Value) -> PatchOperation {
    if data.get("spec").and_then(|s| s.as_object()).is_some() {
        PatchOperation::Add(AddOperation {
            path: ptr(&format!("/spec/{field}")),
            value,
        })
    } else {
        // No spec object: add the whole spec with just this field.
        PatchOperation::Add(AddOperation {
            path: ptr("/spec"),
            value: json!({ field: value }),
        })
    }
}

#[cfg(test)]
mod tests;
