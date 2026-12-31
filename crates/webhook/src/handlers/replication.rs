//! `RepositoryReplication` / `SnapshotReplication` admission: run-now annotation,
//! tenancy on every ref, resolved-backend pair rules, destination identity overlap.

use kopiur_api as api;

use api::common::{RepositoryKind, RepositoryRef};
use api::error::{ReplicationError, ScheduleError, StorageOnlyConsumer};
use api::repository_replication::RepositoryReplicationSpec;
use api::snapshot_replication::SnapshotReplicationSpec;

use super::decode::{decode_object_spec, decode_old_spec, raw_object};
use super::response::with_warnings;
use super::server_access::refuse_server_repositories;
use super::tenancy_gate::{DenialPrefix, apply_tenancy, note_missing, tenancy_for};
use crate::error::{AdmissionError, AdmissionResult};
use crate::referent::{self, Referent};
use kube::Api;
use kube::Client;
use kube::core::DynamicObject;
use kube::core::admission::{AdmissionRequest, AdmissionResponse};

// --- replication run-now annotation -----------------------------------------

/// The `kubectl kopiur` invocation that stamps a `RepositoryReplication` run
/// request, quoted verbatim in the fix hint.
pub(super) const REPOSITORY_REPLICATION_RUN_COMMAND: &str =
    "kubectl kopiur replication run --kind repository";
/// The `SnapshotReplication` counterpart.
pub(super) const SNAPSHOT_REPLICATION_RUN_COMMAND: &str =
    "kubectl kopiur replication run --kind snapshot";

/// Refuse a malformed `run-requested` annotation at admission (issue #380).
///
/// The annotation is user input on both replication kinds exactly as it is on
/// `Maintenance`, and it flows into a scheduling decision — so a typo'd
/// timestamp is refused here rather than reaching a reconciler that can only
/// surface it as a condition. Same shared parser the controller uses (one
/// validator, two callers); objects annotated while the webhook was down are
/// still degraded gracefully controller-side.
pub(super) fn refuse_malformed_run_annotation(
    obj: &DynamicObject,
    run_command: &str,
) -> Result<(), AdmissionError> {
    api::common::parse_run_requested_at(obj.metadata.annotations.as_ref(), run_command).map_err(
        |message| {
            AdmissionError::Invalid(vec![ScheduleError::InvalidRunAnnotation { message }.into()])
        },
    )?;
    Ok(())
}

// --- RepositoryReplication --------------------------------------------------

pub(super) async fn handle_repository_replication(
    req: &AdmissionRequest<DynamicObject>,
    resp: AdmissionResponse,
    client: Option<&Client>,
) -> AdmissionResult {
    let obj = raw_object(req)?;
    let spec: RepositoryReplicationSpec = decode_object_spec(obj, "RepositoryReplication")?;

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
    let reference = (
        StorageOnlyConsumer::RepositoryReplicationSource,
        &spec.source_ref,
    );
    refuse_server_repositories(req, &[reference], client).await?;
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
            // Every failing pair rule is reported in one denial (API-3).
            let errs = api::validate::backend_pair(
                &source_backend,
                &spec.destination.clone().into(),
                api::validate::PairKind::RepositoryReplication,
            );
            if !errs.is_empty() {
                return Err(AdmissionError::Invalid(errs));
            }
        }
    }

    Ok(with_warnings(resp, warnings))
}

// --- SnapshotReplication ----------------------------------------------------

pub(super) async fn handle_snapshot_replication(
    req: &AdmissionRequest<DynamicObject>,
    resp: AdmissionResponse,
    client: Option<&Client>,
) -> AdmissionResult {
    let obj = raw_object(req)?;
    let spec: SnapshotReplicationSpec = decode_object_spec(obj, "SnapshotReplication")?;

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

    let references = [
        (
            StorageOnlyConsumer::SnapshotReplicationSource,
            &spec.source_ref,
        ),
        (
            StorageOnlyConsumer::SnapshotReplicationDestination,
            &spec.destination_ref,
        ),
    ];
    refuse_server_repositories(req, &references, client).await?;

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
        // §13(d) analogue, the shared pair rules over the two resolved
        // backends: two DIFFERENT refs must not resolve to one storage target
        // (the pure validator already rejected the literal same-ref case; this
        // is the resolved-backend backstop), two distinct fs repos must not
        // share one in-pod mountPath, and the one mover pod carrying both
        // credential sets must not mix static/workload identity. Every failing
        // rule is reported in one denial (API-3).
        let errs = api::validate::backend_pair(
            src,
            dst,
            api::validate::PairKind::SnapshotReplication {
                source_ref: repository_ref_label(&spec.source_ref),
                destination_ref: repository_ref_label(&spec.destination_ref),
            },
        );
        if !errs.is_empty() {
            return Err(AdmissionError::Invalid(errs));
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
    let (include, exclude) = spec.selection_matchers();
    let overlapping = api::validate::replication_identity_overlap(include, exclude, &identities);
    if overlapping.is_empty() {
        return Ok(with_warnings(resp, warnings));
    }
    // `mirrors_source` is exhaustive over Pruning (a new mode decides its rule there).
    if spec.mirrors_source() {
        return Err(AdmissionError::Invalid(vec![
            ReplicationError::SnapshotReplicationOverlapMirrorSource {
                identities: overlapping,
            }
            .into(),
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

/// Render a `RepositoryRef` for an error message: `Repository billing/nas` /
/// `ClusterRepository offsite` (namespace only when the ref pins one).
pub(super) fn repository_ref_label(r: &RepositoryRef) -> String {
    let kind = r.kind.kind_str();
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
pub(super) async fn resolve_source_backend(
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
