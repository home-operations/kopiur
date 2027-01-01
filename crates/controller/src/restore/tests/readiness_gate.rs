use super::*;
use kopiur_api::repository::CatalogVisibility;

// The repository-derivation tests moved to `kopiur_api::snapshot` with the
// pure fn (`repository_ref_for`); the browse data-plane shares it.

fn job_with_times(start: Option<&str>, end: Option<&str>) -> k8s_openapi::api::batch::v1::Job {
    use k8s_openapi::api::batch::v1::{Job, JobStatus};
    let parse = |s: &str| serde_json::from_value(serde_json::json!(s)).unwrap();
    Job {
        status: Some(JobStatus {
            start_time: start.map(parse),
            completion_time: end.map(parse),
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[test]
fn restore_duration_is_completion_minus_start() {
    let job = job_with_times(Some("2024-01-01T00:00:00Z"), Some("2024-01-01T00:01:30Z"));
    assert_eq!(restore_job_duration_seconds(&job), Some(90));
    // Missing completion → None (still running).
    assert_eq!(
        restore_job_duration_seconds(&job_with_times(Some("2024-01-01T00:00:00Z"), None)),
        None
    );
    // Negative interval (clock skew) → None.
    let skew = job_with_times(Some("2024-01-01T00:01:00Z"), Some("2024-01-01T00:00:00Z"));
    assert_eq!(restore_job_duration_seconds(&skew), None);
}

fn snapshot_ref() -> RestoreSource {
    RestoreSource::SnapshotRef(ObjectRef {
        name: "b".into(),
        namespace: None,
    })
}
fn from_config() -> RestoreSource {
    RestoreSource::FromPolicy(FromPolicy {
        name: "cfg".into(),
        namespace: None,
        as_of: None,
        offset: 0,
        source_path: None,
    })
}

#[test]
fn from_config_defaults_to_continue_others_fail() {
    let full = CatalogVisibility::Full;
    assert_eq!(
        default_on_missing(&from_config(), full),
        OnMissingSnapshot::Continue
    );
    assert_eq!(
        default_on_missing(&snapshot_ref(), full),
        OnMissingSnapshot::Fail
    );
    assert_eq!(
        default_on_missing(&identity(), full),
        OnMissingSnapshot::Fail
    );
}

/// "None found" on a kopia server may mean "you may not see it", and an empty volume
/// reported as `Completed` over a hidden backup is data loss.
#[test]
fn nothing_defaults_to_an_empty_volume_where_snapshots_can_be_hidden() {
    let scoped = CatalogVisibility::AclScoped;
    for source in [from_config(), snapshot_ref(), identity()] {
        assert_eq!(default_on_missing(&source, scoped), OnMissingSnapshot::Fail);
        // Whoever wants deploy-or-restore says so.
        assert_eq!(
            effective_on_missing(Some(OnMissingSnapshot::Continue), &source, scoped),
            OnMissingSnapshot::Continue
        );
    }
}

#[test]
fn explicit_on_missing_overrides_default() {
    let full = CatalogVisibility::Full;
    // fromPolicy would default Continue, but an explicit Fail wins.
    assert_eq!(
        effective_on_missing(Some(OnMissingSnapshot::Fail), &from_config(), full),
        OnMissingSnapshot::Fail
    );
    // snapshotRef defaults Fail, explicit Continue wins.
    assert_eq!(
        effective_on_missing(Some(OnMissingSnapshot::Continue), &snapshot_ref(), full),
        OnMissingSnapshot::Continue
    );
}

#[test]
fn source_mode_strings_match_each_variant() {
    assert_eq!(source_mode(&snapshot_ref()), "SnapshotRef");
    assert_eq!(source_mode(&from_config()), "FromPolicy");
    assert_eq!(source_mode(&identity()), "Identity");
}

// `filter_as_of` / `pick_offset` (snapshot selection) moved to
// `kopiur_kopia::selection` with their unit tests — both binaries share them and
// only the mover resolves by-identity now.

#[test]
fn wait_remaining_counts_down_from_the_anchor_and_closes() {
    // 5m window, 60s elapsed → 240s left.
    assert_eq!(wait_remaining_secs(1000, Some("5m"), 1060), Some(240));
    // Window exactly elapsed → closed (None), onMissingSnapshot applies.
    assert_eq!(wait_remaining_secs(1000, Some("5m"), 1300), None);
    assert_eq!(wait_remaining_secs(1000, Some("5m"), 1301), None);
    // No waitTimeout configured → no window at all.
    assert_eq!(wait_remaining_secs(1000, None, 1000), None);
    // Unparseable timeout → treated as no window (webhook rejects it at
    // admission; this is the defensive path).
    assert_eq!(wait_remaining_secs(1000, Some("bogus"), 1000), None);
}

#[test]
fn readiness_gate_holds_only_pre_launch_phases() {
    use RestorePhase::{Completed, Failed, Pending, Resolving, Restoring};
    // Not yet launched (no status, Pending, or resolved-but-undispatched): the
    // repository-readiness gate may hold these.
    assert!(restore_awaiting_launch(None));
    assert!(restore_awaiting_launch(Some(&Pending)));
    assert!(restore_awaiting_launch(Some(&Resolving)));
    // A live (or just-terminal) mover Job must be observed, never re-gated —
    // and a populator's non-terminal `Completed` heartbeat must not be flipped
    // back to `Pending`.
    assert!(!restore_awaiting_launch(Some(&Restoring)));
    assert!(!restore_awaiting_launch(Some(&Completed)));
    assert!(!restore_awaiting_launch(Some(&Failed)));
    // A phase written by a NEWER operator: never re-gate it back to `Pending`,
    // which would fight a mover the newer operator may already have launched.
    assert!(!restore_awaiting_launch(Some(&RestorePhase::Unknown(
        "Staging".into()
    ))));
}

#[test]
fn repository_not_ready_restore_message_says_what_why_how() {
    let msg = repository_not_ready_restore_message("nas");
    // What is being waited on, why, and that it self-resolves.
    assert!(msg.contains("`nas`"));
    assert!(msg.contains("`Ready`"));
    assert!(msg.contains("restore"));
    assert!(msg.contains("reconnect"));
    // Mirrors the Snapshot gate's reason constant.
    assert_eq!(
        crate::consts::REPOSITORY_NOT_READY_REASON,
        "RepositoryNotReady"
    );
}

// --- #393: the readiness gate's tri-state repository lookup ---------------

/// A `Snapshot` fixture, parsed the cluster's way. `pin` is the
/// `spec.repository` mint-time pin (`None` ⇒ nothing derivable at all).
fn snapshot_fixture(pin: Option<&str>) -> kopiur_api::Snapshot {
    let mut spec = serde_json::json!({ "sources": [ { "pvc": { "name": "data" } } ] });
    if let Some(name) = pin {
        spec["repository"] = serde_json::json!({ "kind": "Repository", "name": name });
    }
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": { "name": "b", "namespace": "apps" },
        "spec": spec,
    }))
    .expect("Snapshot fixture")
}

/// A `SnapshotPolicy` fixture: one repository (`repository`) or a
/// multi-repository fan-out (`repositories`), which has no single ref.
fn policy_fixture(repositories: &[&str]) -> kopiur_api::SnapshotPolicy {
    let mut spec = serde_json::json!({ "sources": [ { "pvc": { "name": "data" } } ] });
    match repositories {
        [one] => spec["repository"] = serde_json::json!({ "kind": "Repository", "name": one }),
        many => {
            spec["repositories"] = serde_json::json!(
                many.iter()
                    .map(|n| serde_json::json!({ "kind": "Repository", "name": n }))
                    .collect::<Vec<_>>()
            )
        }
    }
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "cfg", "namespace": "apps" },
        "spec": spec,
    }))
    .expect("SnapshotPolicy fixture")
}

/// The distinction the pre-#393 chained `get_opt(..).and_then(..)` erased: a
/// `Snapshot` ROW that does not exist is a supported, waited-for shape; a row
/// that exists but names no repository is a spec problem.
#[test]
fn snapshot_lookup_separates_a_missing_row_from_an_underivable_one() {
    // Missing row: the shape the `waitTimeout` window is FOR. The gate must not
    // engage, or `onMissingSnapshot: Fail` could never fire for a typo'd ref.
    assert_eq!(
        classify_snapshot_lookup(None, "apps"),
        RepoRefLookup::SnapshotRowMissing
    );
    // Row present WITH a pin: derived, relative to the snapshot's namespace.
    let pinned = snapshot_fixture(Some("nas"));
    match classify_snapshot_lookup(Some(&pinned), "apps") {
        RepoRefLookup::Derived(rref, ns) => {
            assert_eq!(rref.name, "nas");
            assert_eq!(ns, "apps");
        }
        other => panic!("a pinned Snapshot must derive its repository: {other:?}"),
    }
    // Row present WITHOUT a pin (no status, no spec.repository, no repository
    // owner): the object is there, so nothing will appear later to fix it —
    // falls through to downstream validation rather than parking forever.
    assert_eq!(
        classify_snapshot_lookup(Some(&snapshot_fixture(None)), "apps"),
        RepoRefLookup::NotDerivable
    );
}

/// The other half: a `SnapshotPolicy` that does not exist parks the gate; one
/// that exists but fans out over several repositories does not (the gate must
/// never guess repository #1).
#[test]
fn policy_lookup_separates_a_missing_policy_from_a_multi_repo_one() {
    assert_eq!(
        classify_policy_lookup(None, "apps", "cfg"),
        RepoRefLookup::ReferentMissing {
            kind: "SnapshotPolicy",
            namespace: Some("apps".into()),
            name: "cfg".into(),
        }
    );
    let single = policy_fixture(&["nas"]);
    match classify_policy_lookup(Some(&single), "apps", "cfg") {
        RepoRefLookup::Derived(rref, ns) => {
            assert_eq!(rref.name, "nas");
            assert_eq!(ns, "apps");
        }
        other => panic!("a single-repository policy must derive its repository: {other:?}"),
    }
    // Multi-repo with no explicit selection: `resolve_restore_repository` fails
    // closed downstream listing the valid choices — parking would hide that.
    assert_eq!(
        classify_policy_lookup(Some(&policy_fixture(&["a", "b"])), "apps", "cfg"),
        RepoRefLookup::NotDerivable
    );
}

#[test]
fn referent_missing_message_says_what_why_and_how() {
    let msg = referent_missing_restore_message("SnapshotPolicy", Some("apps"), "cfg");
    // WHAT is missing, namespaced.
    assert!(msg.contains("SnapshotPolicy `apps/cfg`"), "{msg}");
    // WHY it blocks: the repository is derived from it and cannot be verified.
    assert!(msg.contains("derived from it"), "{msg}");
    // The #393 promise itself: the window is NOT running meanwhile.
    assert!(msg.contains("waitTimeout"), "{msg}");
    assert!(msg.contains("status.waitStartedAt"), "{msg}");
    // HOW to clear it.
    assert!(msg.contains("create the SnapshotPolicy"), "{msg}");
    // A cluster-scoped referent must not be given an invented namespace.
    let cluster = referent_missing_restore_message("ClusterRepository", None, "offsite");
    assert!(cluster.contains("ClusterRepository `offsite`"), "{cluster}");
    assert!(!cluster.contains('/'), "{cluster}");
    // The reason is distinct from the not-Ready one: a SnapshotPolicy that was
    // never applied is not an unreachable backend.
    assert_ne!(
        crate::consts::RESTORE_REFERENT_MISSING_REASON,
        crate::consts::REPOSITORY_NOT_READY_REASON
    );
    assert_eq!(
        crate::consts::RESTORE_REFERENT_MISSING_REASON,
        "RestoreReferentMissing"
    );
}

/// The park's gate condition must not outlive the park: the registry row is
/// age-independent, so a stale `ReferentAvailable=False` would keep `kubectl
/// kopiur doctor` reporting a restore that proceeded hours ago as blocked.
#[test]
fn the_referent_gate_condition_clears_only_when_it_is_stale() {
    use crate::consts::RESTORE_REFERENT_AVAILABLE_CONDITION;
    // Never parked: nothing to clear, and the healthy wire must not GROW the
    // condition (a write per pass would be pure churn).
    assert!(cleared_referent_conditions(&restore_with_condition("Resolved", "True")).is_none());
    // Parked: flipped back to True in place, keeping the array a single row.
    let parked = restore_with_condition(RESTORE_REFERENT_AVAILABLE_CONDITION, "False");
    let cleared = cleared_referent_conditions(&parked).expect("a stale park must clear");
    let row = cleared
        .iter()
        .find(|c| c.type_ == RESTORE_REFERENT_AVAILABLE_CONDITION)
        .expect("the condition survives, flipped");
    assert_eq!(row.status, "True");
    assert_eq!(row.reason, crate::consts::RESTORE_REFERENT_FOUND_REASON);
    // Already cleared: idempotent, so the clear cannot flip-flop with the
    // condition writers that rebuild from the reconcile-start copy.
    let healthy = restore_with_condition(RESTORE_REFERENT_AVAILABLE_CONDITION, "True");
    assert!(cleared_referent_conditions(&healthy).is_none());
}

/// The write-loop guard: a pass that clears the referent gate must carry the
/// cleared conditions forward, or the UNCONDITIONAL gate parks downstream
/// (`run_restore_mover`'s `MissingCaBundle`/`MissingServiceAccount`/
/// `PrivilegedMover`/`MissingCredentials` writes) rebuild the array from the
/// reconcile-start copy and put `ReferentAvailable=False` straight back.
///
/// That alternation is not cosmetic: both writes bump `resourceVersion`, each
/// wakes the watch and re-enqueues immediately, so the pair repeats forever (two
/// writes + an Event per iteration) for as long as the Secret/SA/ConfigMap is
/// missing — precisely the GitOps bring-up this feature serves. Those parks are
/// byte-identical no-ops today only because nothing writes conditions ahead of
/// them; this test pins the property that keeps that true.
///
/// The CALLER half of the contract is enforced by the compiler rather than here:
/// `RepositoryGate::Proceed` carries the `CarriedRestore` to continue with, so
/// `reconcile_inner` cannot get a `&Restore` for the rest of the pass without
/// taking the carried one. This test pins the mechanism that carrying provides.
#[test]
fn a_cleared_referent_condition_survives_a_downstream_gate_park() {
    use crate::consts::RESTORE_REFERENT_AVAILABLE_CONDITION;
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
    let status_of = |conds: &[Condition]| {
        conds
            .iter()
            .find(|c| c.type_ == RESTORE_REFERENT_AVAILABLE_CONDITION)
            .map(|c| c.status.clone())
    };

    let parked = restore_with_condition(RESTORE_REFERENT_AVAILABLE_CONDITION, "False");
    let cleared = cleared_referent_conditions(&parked).expect("a stale park clears");
    // Built through the one construction site the gate uses, so this exercises
    // the real seam rather than a re-implementation of it.
    let carrier = CarriedRestore::Unchanged(&parked).with_conditions(Some(&cleared));
    assert!(
        matches!(carrier, CarriedRestore::Cleared(_)),
        "a cleared pass must carry an OWNED copy, never the stale borrow"
    );
    let carried = carrier.get().clone();

    // What a downstream gate park computes from the CARRIED copy: the clear holds.
    let after_park = io::upsert_gate(
        &existing_conditions(&carried),
        &kopiur_api::gates::MISSING_CREDENTIALS_GATE,
        "the credentials Secret is not in the mover namespace",
        carried.metadata.generation,
    );
    assert_eq!(
        status_of(&after_park).as_deref(),
        Some("True"),
        "carrying the cleared conditions forward must survive an unconditional \
         downstream gate park: {after_park:?}"
    );
    // ...and the same park computed from the reconcile-start copy is the write
    // that used to alternate with the clear. Asserted so this test fails loudly
    // if the clobber ever stops being reproducible (i.e. the guard goes vacuous).
    let clobbered = io::upsert_gate(
        &existing_conditions(&parked),
        &kopiur_api::gates::MISSING_CREDENTIALS_GATE,
        "the credentials Secret is not in the mover namespace",
        parked.metadata.generation,
    );
    assert_eq!(
        status_of(&clobbered).as_deref(),
        Some("False"),
        "the reconcile-start copy still carries the stale park — that is the write \
         the carried copy exists to prevent"
    );

    // The carried copy is also a fixed point: a second pass over it clears
    // nothing, so the loop cannot restart from the other side.
    assert!(cleared_referent_conditions(&carried).is_none());
    // Carrying preserves everything else about the object (only conditions move).
    assert_eq!(carried.metadata.generation, parked.metadata.generation);
    assert_eq!(carried.spec, parked.spec);

    // Both arms of the construction site: nothing cleared ⇒ the original is
    // BORROWED (the common path pays no clone and changes nothing).
    let untouched = restore_with_condition("Resolved", "True");
    let same = CarriedRestore::Unchanged(&untouched)
        .with_conditions(cleared_referent_conditions(&untouched).as_deref());
    assert!(
        matches!(same, CarriedRestore::Unchanged(_)),
        "the common path must borrow: no clone, no allocation, nothing changed"
    );
    assert_eq!(same.get().status, untouched.status);
}
