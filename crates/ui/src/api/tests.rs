use super::*;
use axum::Router;

use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;

use kopiur_api::common::{RepositoryKind, RepositoryRef};
use kopiur_api::gates::GateScope;
use kopiur_api::repository_replication::RepositoryReplicationPhase;
use kopiur_api::snapshot_replication::SnapshotReplicationPhase;
use kopiur_api::{Origin, RepositoryPhase, RestorePhase, SnapshotPhase};
use kopiur_ui_model::graph::GateSeverityView;
use kopiur_ui_model::views::{
    OriginView, ReplicationPhaseView, RepositoryPhaseView, RestorePhaseView, SnapshotPhaseView,
};

use crate::AppState;

/// A condition, spelled as compactly as the fixtures need it.
fn cond(type_: &str, status: &str, reason: &str, message: &str) -> Condition {
    Condition {
        type_: type_.to_string(),
        status: status.to_string(),
        reason: reason.to_string(),
        message: message.to_string(),
        observed_generation: None,
        // Built by deserialization rather than from a `jiff::Timestamp`
        // literal: `Time`'s inner type is k8s-openapi's choice, not this
        // crate's dependency.
        last_transition_time: serde_json::from_value(serde_json::json!("2026-09-08T10:00:00Z"))
            .expect("an RFC3339 instant parses as a Time"),
    }
}

#[test]
fn every_repository_phase_has_a_view_including_unknown() {
    use kopiur_api::common::PhaseLabel as _;
    for phase in RepositoryPhase::ALL {
        // A canonical phase never renders as the fallback chip.
        assert!(
            !matches!(repo_phase_view(phase), RepositoryPhaseView::Unknown { .. }),
            "{} must have a canonical view",
            phase.label()
        );
    }
    assert_eq!(
        repo_phase_view(&RepositoryPhase::Unknown("Weird".into())),
        RepositoryPhaseView::Unknown {
            raw: "Weird".into()
        },
        "an unrecognized phase carries the operator's string verbatim"
    );
    assert_eq!(
        repo_phase_view(&RepositoryPhase::Ready),
        RepositoryPhaseView::Ready
    );
    assert_eq!(
        repo_phase_view(&RepositoryPhase::Initializing),
        RepositoryPhaseView::Initializing
    );
}

#[test]
fn every_snapshot_phase_has_a_view_including_unchanged_and_unknown() {
    use kopiur_api::common::PhaseLabel as _;
    for phase in SnapshotPhase::ALL {
        assert!(
            !matches!(
                snapshot_phase_view(phase),
                SnapshotPhaseView::Unknown { .. }
            ),
            "{} must have a canonical view",
            phase.label()
        );
    }
    // #351's variant, the one two `_ =>` arms swallowed: it is a distinct
    // chip, not folded into Succeeded.
    assert_eq!(
        snapshot_phase_view(&SnapshotPhase::Unchanged),
        SnapshotPhaseView::Unchanged
    );
    assert_eq!(
        snapshot_phase_view(&SnapshotPhase::Unknown("Quiescing".into())),
        SnapshotPhaseView::Unknown {
            raw: "Quiescing".into()
        }
    );
}

#[test]
fn every_restore_and_replication_phase_has_a_view() {
    use kopiur_api::common::PhaseLabel as _;
    for phase in RestorePhase::ALL {
        assert!(
            !matches!(restore_phase_view(phase), RestorePhaseView::Unknown { .. }),
            "{} must have a canonical view",
            phase.label()
        );
    }
    for phase in RepositoryReplicationPhase::ALL {
        assert!(
            !matches!(
                repository_replication_phase_view(phase),
                ReplicationPhaseView::Unknown { .. }
            ),
            "{} must have a canonical view",
            phase.label()
        );
    }
    for phase in SnapshotReplicationPhase::ALL {
        assert!(
            !matches!(
                snapshot_replication_phase_view(phase),
                ReplicationPhaseView::Unknown { .. }
            ),
            "{} must have a canonical view",
            phase.label()
        );
    }
    assert_eq!(
        restore_phase_view(&RestorePhase::Unknown("Staging".into())),
        RestorePhaseView::Unknown {
            raw: "Staging".into()
        }
    );
    // The two replication enums are distinct types that must project onto
    // the ONE wire enum, so a divergence would be a compile error here.
    assert_eq!(
        repository_replication_phase_view(&RepositoryReplicationPhase::Suspended),
        snapshot_replication_phase_view(&SnapshotReplicationPhase::Suspended)
    );
}

#[test]
fn every_origin_has_a_view() {
    let views: Vec<OriginView> = Origin::ALL.iter().map(|o| origin_view(*o)).collect();
    assert_eq!(views.len(), 5, "a new origin needs a wire view");
    assert_eq!(origin_view(Origin::Replicated), OriginView::Replicated);
    assert_eq!(origin_view(Origin::Adopted), OriginView::Adopted);
}

#[test]
fn a_condition_view_omits_empty_reason_and_message() {
    let full = condition_view(&cond("Ready", "False", "NotConnected", "cannot reach s3"));
    assert_eq!(full.r#type, "Ready");
    assert_eq!(full.status, "False");
    assert_eq!(full.reason.as_deref(), Some("NotConnected"));
    assert_eq!(full.message.as_deref(), Some("cannot reach s3"));
    assert!(
        full.last_transition_time.is_some(),
        "a transition time always renders"
    );

    let bare = condition_view(&cond("Ready", "True", "", ""));
    assert_eq!(bare.reason, None, "an empty reason is absent, not empty");
    assert_eq!(bare.message, None);
}

#[test]
fn repo_ref_display_is_the_repo_key() {
    let namespaced = RepositoryRef {
        kind: RepositoryKind::Repository,
        name: "nas".into(),
        namespace: None,
    };
    assert_eq!(
        repo_ref_display(&namespaced, Some("media")),
        "Repository/media/nas",
        "an absent ref namespace resolves against the owner's"
    );
    let explicit = RepositoryRef {
        kind: RepositoryKind::Repository,
        name: "nas".into(),
        namespace: Some("storage".into()),
    };
    assert_eq!(
        repo_ref_display(&explicit, Some("media")),
        "Repository/storage/nas"
    );
    let cluster = RepositoryRef {
        kind: RepositoryKind::ClusterRepository,
        name: "shared".into(),
        namespace: None,
    };
    assert_eq!(
        repo_ref_display(&cluster, Some("media")),
        "ClusterRepository/shared",
        "a cluster repository is namespace-free"
    );
}

#[test]
fn gate_hits_reports_one_row_per_tripped_condition() {
    let conditions = vec![
        cond("Ready", "True", "Connected", "connected"),
        cond(
            "MassDeletionHeld",
            "True",
            "ThresholdExceeded",
            "42 deletions exceed the threshold of 10",
        ),
    ];
    let hits = gate_hits(&conditions, GateScope::covers_repository);
    assert_eq!(hits.len(), 1, "only the blocked condition is a hit");
    assert_eq!(hits[0].condition, "MassDeletionHeld");
    assert_eq!(hits[0].reason, "ThresholdExceeded");
    assert_eq!(hits[0].message, "42 deletions exceed the threshold of 10");
    // The mass-deletion breaker is a hard block, so the SPA must be told to
    // style it as an error. The previous version of this assertion accepted
    // either of the registry's OWN labels ("Fail"/"Warn"), which is how a hit
    // shipping a vocabulary the wire type forbids passed review green.
    assert_eq!(hits[0].severity, GateSeverityView::Error);
}

#[test]
fn gate_hits_still_fires_for_a_reason_this_build_never_registered() {
    // The #359 shape one version on: the operator kept the gate's condition
    // and polarity but invented a new reason. Going silent here is the bug.
    let conditions = vec![cond(
        "MassDeletionHeld",
        "True",
        "BudgetExhausted",
        "a reason from a newer operator",
    )];
    let hits = gate_hits(&conditions, GateScope::covers_repository);
    assert_eq!(
        hits.len(),
        1,
        "an unregistered reason must not go unreported"
    );
    assert_eq!(
        hits[0].reason, "BudgetExhausted",
        "the operator's own reason is surfaced, not the registry's"
    );
    // X-15: it takes the tripping row's severity — MassDeletionHeld is a Fail
    // row, so the unregistered trip is an error too.
    assert_eq!(hits[0].severity, GateSeverityView::Error);
}

#[test]
fn gate_hits_respects_scope() {
    // `MoverPermitted=False` is a Snapshot/Restore gate; a Repository must
    // not report it even if the condition somehow appears on one.
    let conditions = vec![cond(
        "MoverPermitted",
        "False",
        "PrivilegedMoverNotPermitted",
        "namespace has not opted in",
    )];
    assert!(gate_hits(&conditions, GateScope::covers_repository).is_empty());
    assert_eq!(gate_hits(&conditions, GateScope::covers_snapshot).len(), 1);
}

#[test]
fn paginate_windows_and_keeps_the_total() {
    let page = paginate((0..10).collect::<Vec<i32>>(), 4, 3);
    assert_eq!(page.items, vec![4, 5, 6]);
    assert_eq!(page.total, 10);
    assert_eq!(page.offset, 4);
    assert_eq!(page.limit, 3);
}

#[test]
fn paginate_past_the_end_is_an_empty_page_not_an_error() {
    let page = paginate((0..3).collect::<Vec<i32>>(), 100, 20);
    assert!(page.items.is_empty());
    assert_eq!(
        page.total, 3,
        "the total still describes the whole result set"
    );
}

#[test]
fn list_too_large_names_the_cap_and_a_remedy() {
    let err = list_too_large("snapshots", 9001, 5000);
    assert_eq!(err.0.status, 422);
    assert_eq!(err.0.r#type, "urn:kopiur:problem:list-too-large");
    assert!(
        err.0.what.contains("9001"),
        "the problem states what matched"
    );
    assert!(err.0.what.contains("5000"), "and the cap it exceeded");
    assert!(
        err.0.fix.contains("repository") && err.0.fix.contains("policy"),
        "the remedy names the filters that would work: {}",
        err.0.fix
    );
}

#[test]
fn the_whole_read_api_composes_into_one_router() {
    // `Router::merge` panics on a path two modules both claim, and a route
    // that never composes is a route Task 8 mounts and nobody can call. The
    // construction IS the assertion; there is nothing to compare it against
    // that would not just restate the thirteen `route(..)` calls.
    let _router: Router<AppState> = router();
}

/// The whole point of item 3: every spelling a caller could plausibly send —
/// the canonical kebab segment, the CRD kind `RepositorySummary.kind` hands
/// them, and the hyphen-less form the browse route used to insist on —
/// resolves to the same kind, through one parser.
#[test]
fn every_accepted_repository_kind_spelling_resolves_to_the_same_kind() {
    for spelling in [
        "cluster-repository",
        "clusterrepository",
        "ClusterRepository",
        "Cluster-Repository",
        "CLUSTERREPOSITORY",
    ] {
        assert_eq!(
            RepositoryKindPath::parse(spelling).map(RepositoryKindPath::kind),
            Some(RepositoryKind::ClusterRepository),
            "{spelling} must name the cluster-scoped CRD"
        );
    }
    for spelling in ["repository", "Repository", "REPOSITORY"] {
        assert_eq!(
            RepositoryKindPath::parse(spelling).map(RepositoryKindPath::kind),
            Some(RepositoryKind::Repository),
            "{spelling} must name the namespaced CRD"
        );
    }
    assert_eq!(
        RepositoryKindPath::parse("secret"),
        None,
        "an unknown segment is a refusal, never a default"
    );
}

/// The extractor reads a query/path value through the same parser, so a
/// `?repositoryKind=ClusterRepository` is not a 400 the way it used to be.
#[test]
fn the_deserializer_is_the_shared_parser_and_its_error_names_every_spelling() {
    let cluster: RepositoryKindPath =
        serde_json::from_value(serde_json::json!("ClusterRepository")).unwrap();
    assert_eq!(cluster.kind(), RepositoryKind::ClusterRepository);
    let error = serde_json::from_value::<RepositoryKindPath>(serde_json::json!("Secret"))
        .expect_err("not a repository kind");
    for spelling in ["repository", "cluster-repository", "clusterrepository"] {
        assert!(
            error.to_string().contains(spelling),
            "the refusal must list {spelling}: {error}"
        );
    }
}

/// The canonical segment is what the API *mints*, and it round-trips.
#[test]
fn the_canonical_path_segment_round_trips_through_the_parser() {
    for kind in [
        RepositoryKind::Repository,
        RepositoryKind::ClusterRepository,
    ] {
        let path = RepositoryKindPath::from_kind(kind);
        assert_eq!(path.kind(), kind, "from_kind and kind must be inverses");
        assert_eq!(
            RepositoryKindPath::parse(path.as_path()),
            Some(path),
            "the segment the API hands the SPA must be one the API accepts"
        );
    }
    assert_eq!(
        RepositoryKindPath::from_kind(RepositoryKind::ClusterRepository).as_path(),
        "cluster-repository",
        "kebab is canonical; the other spellings are tolerated, not produced"
    );
}

/// A Maintenance in `maint_ns` targeting `Repository nas`, with an optional
/// explicit ref namespace.
fn nas_maintenance(name: &str, maint_ns: &str, ref_ns: Option<&str>) -> kopiur_api::Maintenance {
    let mut repository = serde_json::json!({ "kind": "Repository", "name": "nas" });
    if let Some(ns) = ref_ns {
        repository["namespace"] = ns.into();
    }
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Maintenance",
        "metadata": { "name": name, "namespace": maint_ns },
        "spec": {
            "repository": repository,
            "schedule": { "quick": { "cron": "0 * * * *" }, "full": { "cron": "0 4 * * 0" } },
            "ownership": { "owner": "kopiur" }
        }
    }))
    .expect("a Maintenance fixture parses")
}

/// OPS-1 / X-4: a Maintenance in `ops` naming `{Repository, namespace: media,
/// name: nas}` governs `media/nas`, as the controller already decides.
#[test]
fn covering_maintenances_includes_cross_namespace_explicit_ref() {
    let maintenances = vec![std::sync::Arc::new(nas_maintenance(
        "ops-nas",
        "ops",
        Some("media"),
    ))];
    let names = |ns| {
        covering_maintenances(&maintenances, RepositoryKind::Repository, "nas", Some(ns))
            .map(|m| m.metadata.name.clone().unwrap_or_default())
            .collect::<Vec<_>>()
    };
    assert_eq!(names("media"), ["ops-nas"]);
    assert!(names("ops").is_empty(), "the ref names media, not ops");
}

/// B-I1: a no-namespace ref in `backup` never covers `media/nas`.
#[test]
fn covering_maintenances_excludes_other_namespace_same_name() {
    let maintenances = vec![
        std::sync::Arc::new(nas_maintenance("backup-nas", "backup", None)),
        std::sync::Arc::new(nas_maintenance("media-nas", "media", None)),
    ];
    let names: Vec<_> = covering_maintenances(
        &maintenances,
        RepositoryKind::Repository,
        "nas",
        Some("media"),
    )
    .map(|m| m.metadata.name.clone().unwrap_or_default())
    .collect();
    assert_eq!(names, ["media-nas"]);
}
