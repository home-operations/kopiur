//! `Snapshot` admission: origin resolution, referent-policy checks, and the
//! origin-aware defaults (deletionPolicy, finalizer, config label).

use kopiur_api as api;

use api::common::{DeletionPolicy, PolicyRef};
use api::error::ValidationError;
use api::snapshot::{Origin, SnapshotSpec};

use super::decode::{decode_object_spec, decode_old_spec, object_namespace, raw_object};
use super::response::{ensure_finalizer_ops, set_spec_field, with_patch, with_warnings};
use super::server_access::refuse_foreign_repository;
use crate::error::{AdmissionError, AdmissionResult};
use crate::referent::{self, Referent, missing_referent_warning};
use json_patch::{AddOperation, PatchOperation, jsonptr::PointerBuf};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use kube::Api;
use kube::Client;
use kube::core::DynamicObject;
use kube::core::admission::{AdmissionRequest, AdmissionResponse, Operation};
use serde_json::{Value, json};
use std::collections::BTreeMap;

// --- Snapshot -----------------------------------------------------------------

pub(super) async fn handle_snapshot(
    req: &AdmissionRequest<DynamicObject>,
    resp: AdmissionResponse,
    client: Option<&Client>,
) -> AdmissionResult {
    let obj = raw_object(req)?;
    let spec: SnapshotSpec = decode_object_spec(obj, "Snapshot")?;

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
    // No Job-name-length warning (#887): the controller caps every backup
    // Job name at 57 (`capped_job_name`), whatever the Snapshot is called.
    if req.operation == Operation::Create
        && let Some(client) = client
        && let Some(policy_ref) = spec.policy_ref.as_ref()
    {
        let ns = policy_ref
            .namespace
            .as_deref()
            .unwrap_or(object_namespace(req, obj));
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
            // The mover runs beside this Snapshot and loads the credentials there, which
            // may be another namespace than the policy's.
            let consumer = object_namespace(req, obj);
            let repositories = match &spec.repository {
                Some(pinned) => vec![pinned],
                None => api::repository_refs(&policy.spec).collect(),
            };
            for repository in repositories {
                refuse_foreign_repository(req, repository, Some(ns), Some(consumer), Some(client))
                    .await?;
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
            object_namespace(req, obj),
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
pub(super) fn assessable_sources<'a>(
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
pub(super) fn config_label_stamp(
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

    // The operator selects a policy's children by `label_value(name)` (#887):
    // the name itself when it fits 63 characters, a stable hash past that (a
    // raw over-long value would get the whole Snapshot rejected).
    Some(api::naming::label_value(&policy_ref.name))
}

/// Build the JSON-patch op that stamps `CONFIG_LABEL = value` on a `Snapshot`,
/// mirroring `set_spec_field`'s absent-parent handling: if `metadata.labels` is
/// absent, add the whole map; otherwise add just the key (an RFC 6902 `add` on an
/// existing map sets/creates that one member without clobbering siblings). Only
/// called once `config_label_stamp` has already confirmed the key is absent.
pub(super) fn config_label_op(meta: &ObjectMeta, value: &str) -> PatchOperation {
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
pub(super) fn backup_origin(meta: &ObjectMeta, data: &Value) -> Option<Origin> {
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
