use super::*;
use crate::common::RepositoryKind;
use crate::testutil::from_yaml;
use kube::core::CustomResourceExt;

#[test]
fn snapshot_replication_crd_metadata_is_correct() {
    let crd = SnapshotReplication::crd();
    assert_eq!(crd.spec.group, "kopiur.home-operations.com");
    assert_eq!(crd.spec.names.kind, "SnapshotReplication");
    assert_eq!(crd.spec.names.plural, "snapshotreplications");
    assert_eq!(crd.spec.scope, "Namespaced");
    assert_eq!(crd.spec.versions[0].name, "v1alpha1");
    assert_eq!(
        crd.spec.names.short_names,
        Some(vec!["kopiasrepl".to_string()])
    );
    assert_eq!(crd.spec.names.categories, Some(vec!["kopiur".to_string()]));
}

#[test]
fn snapshot_replication_full_roundtrip() {
    let yaml = r#"
sourceRef:
  kind: Repository
  name: nas-primary
destinationRef:
  kind: ClusterRepository
  name: offsite-shared
schedule:
  cron: "0 6 * * *"
  jitter: 30m
  timezone: America/Chicago
selection:
  identities:
    include:
      - username: pg-*
        hostname: billing.talos
    exclude:
      - sourcePath: "/scratch/*"
  latestOnly: true
migrate:
  parallel: 4
  policies: copyOverwrite
pruning:
  retention:
    keepDaily: 7
    keepWeekly: 4
credentialProjection:
  enabled: true
suspend: false
"#;
    let spec: SnapshotReplicationSpec = from_yaml(yaml);
    assert_eq!(spec.source_ref.kind, RepositoryKind::Repository);
    assert_eq!(spec.source_ref.name, "nas-primary");
    assert_eq!(spec.destination_ref.kind, RepositoryKind::ClusterRepository);
    assert_eq!(spec.destination_ref.name, "offsite-shared");
    assert_eq!(spec.schedule.cron, "0 6 * * *");
    assert_eq!(spec.schedule.jitter.as_deref(), Some("30m"));

    let sel = spec.selection.as_ref().expect("selection set");
    assert!(sel.latest_only);
    let ids = sel.identities.as_ref().expect("identities set");
    assert_eq!(ids.include.len(), 1);
    assert_eq!(ids.include[0].username.as_deref(), Some("pg-*"));
    assert_eq!(ids.include[0].hostname.as_deref(), Some("billing.talos"));
    assert!(ids.include[0].source_path.is_none());
    assert_eq!(ids.exclude[0].source_path.as_deref(), Some("/scratch/*"));

    let migrate = spec.migrate.clone().expect("migrate set");
    assert_eq!(migrate.parallel, Some(4));
    assert_eq!(migrate.policies, PolicyCopyMode::CopyOverwrite);

    // Pruning is exactly one externally-tagged variant.
    match spec.pruning.as_ref().expect("pruning set") {
        Pruning::Retention(r) => {
            assert_eq!(r.keep_daily, Some(7));
            assert_eq!(r.keep_weekly, Some(4));
        }
        other => panic!("expected retention pruning, got {}", other.kind_str()),
    }
    assert!(
        spec.credential_projection
            .as_ref()
            .is_some_and(|c| c.enabled)
    );
    assert!(!spec.suspend);

    let json = serde_json::to_value(&spec).expect("serialize");
    // Externally tagged pruning + camelCase policies string.
    assert_eq!(json["pruning"]["retention"]["keepDaily"], 7);
    assert_eq!(json["migrate"]["policies"], "copyOverwrite");
    let reparsed: SnapshotReplicationSpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(spec, reparsed);
}

#[test]
fn minimal_spec_omits_optionals() {
    let yaml = r#"
sourceRef: { name: nas-primary }
destinationRef: { name: offsite }
schedule: { cron: "0 6 * * 0" }
"#;
    let spec: SnapshotReplicationSpec = from_yaml(yaml);
    assert_eq!(spec.source_ref.kind, RepositoryKind::Repository);
    assert!(spec.selection.is_none());
    assert!(spec.migrate.is_none());
    assert!(spec.pruning.is_none());
    assert!(spec.mover.is_none());
    assert!(spec.credential_projection.is_none());
    assert!(!spec.suspend);
    let json = serde_json::to_value(&spec).unwrap();
    for absent in [
        "selection",
        "migrate",
        "pruning",
        "mover",
        "credentialProjection",
        "suspend",
    ] {
        assert!(json.get(absent).is_none(), "{absent} must not serialize");
    }
}

#[test]
fn all_three_pruning_variants_roundtrip_under_their_external_tags() {
    for (yaml, want_kind, want_key) in [
        ("pruning: { none: {} }", "none", "none"),
        (
            "pruning: { mirrorSource: {} }",
            "mirrorSource",
            "mirrorSource",
        ),
        (
            "pruning: { retention: { keepLatest: 5 } }",
            "retention",
            "retention",
        ),
    ] {
        let full = format!(
            "sourceRef: {{ name: a }}\ndestinationRef: {{ name: b }}\nschedule: {{ cron: \"0 6 * * *\" }}\n{yaml}\n"
        );
        let spec: SnapshotReplicationSpec = from_yaml(&full);
        let pruning = spec.pruning.as_ref().expect("pruning set");
        assert_eq!(pruning.kind_str(), want_kind);
        let json = serde_json::to_value(&spec).unwrap();
        assert!(
            json["pruning"].get(want_key).is_some(),
            "pruning must serialize under the {want_key} tag: {json}"
        );
        let reparsed: SnapshotReplicationSpec = serde_json::from_value(json).expect("reparse");
        assert_eq!(spec, reparsed);
    }
}

#[test]
fn unknown_pruning_variant_is_rejected() {
    let value: serde_json::Value =
        serde_saphyr::from_str("keepEverything: {}\n").expect("yaml value");
    assert!(
        serde_json::from_value::<Pruning>(value).is_err(),
        "unknown pruning variant must fail to deserialize"
    );
}

#[test]
fn unknown_policy_copy_mode_is_rejected() {
    assert!(
        serde_json::from_value::<PolicyCopyMode>(serde_json::json!("merge")).is_err(),
        "unknown policies mode must fail to deserialize"
    );
}

#[test]
fn replication_phase_all_covers_every_variant() {
    use crate::common::PhaseLabel;
    let labels: Vec<&str> = SnapshotReplicationPhase::ALL
        .iter()
        .map(|p| p.label())
        .collect();
    assert_eq!(SnapshotReplicationPhase::ALL.len(), 5);
    assert!(labels.iter().all(|l| !l.is_empty()));
}

#[test]
fn status_roundtrips_with_run_stats() {
    let status: SnapshotReplicationStatus = from_yaml(
        "phase: Succeeded\nobservedGeneration: 3\nlastReplicated: 2026-08-01T06:00:00Z\nlastRun:\n  identitiesSelected: 4\n  snapshotsCopied: 12\n  alreadyPresent: 88\n  failed: 0\n  pruned: 2\n  staleCopiesRemoved: 5\n  damagedCopies: 3\n  incompleteSkipped: 1\n",
    );
    assert_eq!(status.phase, Some(SnapshotReplicationPhase::Succeeded));
    let run = status.last_run.expect("lastRun set");
    assert_eq!(run.identities_selected, Some(4));
    assert_eq!(run.snapshots_copied, Some(12));
    assert_eq!(run.stale_copies_removed, Some(5));
    assert_eq!(run.damaged_copies, Some(3));
    assert_eq!(run.incomplete_skipped, Some(1));
    assert_eq!(run.already_present, Some(88));
    assert_eq!(run.failed, Some(0));
    assert_eq!(run.pruned, Some(2));
    let json = serde_json::to_value(&status).unwrap();
    let reparsed: SnapshotReplicationStatus = serde_json::from_value(json).unwrap();
    assert_eq!(status, reparsed);
}

#[test]
fn component_glob_matches_covers_the_matrix() {
    // (pattern, value, matches)
    for (p, v, want) in [
        ("*", "", true),
        ("*", "anything", true),
        ("pg-*", "pg-main", true),
        ("pg-*", "pg-", true),
        ("pg-*", "mysql", false),
        ("pg", "pg-main", false), // anchored: must cover the whole component
        ("?", "a", true),
        ("?", "", false),
        ("data-?", "data-1", true),
        ("data-?", "data-12", false),
        ("*-main", "pg-main", true),
        ("*-main", "pg-main-old", false),
        ("a*b*c", "aXXbYYc", true),
        ("a*b*c", "aXXcYYb", false),
        // Backtracking: the first `*` must not greedily eat the only `b`.
        ("*b", "abab", true),
        ("*.internal", "billing.svc.internal", true),
        // Literal dots are literal, not regex.
        ("a.b", "aXb", false),
        ("", "", true),
        ("", "x", false),
    ] {
        assert_eq!(
            component_glob_matches(p, v),
            want,
            "glob {p:?} vs {v:?} must be {want}"
        );
    }
}

#[test]
fn manual_run_status_roundtrips_the_apiserver_way() {
    use crate::common::ReplicationManualRunPhase;
    // Parsed the cluster's way (YAML -> serde_json::Value -> typed).
    let status: SnapshotReplicationStatus = from_yaml(
        "phase: Succeeded\nmanualRun:\n  requestedAt: 2026-06-11T12:00:00Z\n  phase: Running\n",
    );
    let manual = status.manual_run.as_ref().expect("manualRun decodes");
    assert_eq!(manual.requested_at.as_deref(), Some("2026-06-11T12:00:00Z"));
    assert_eq!(manual.phase, Some(ReplicationManualRunPhase::Running));
    assert!(
        !manual.answers("2026-06-11T12:00:00Z"),
        "an in-flight run does not answer its request"
    );
    let reparsed: SnapshotReplicationStatus =
        serde_json::from_value(serde_json::to_value(&status).unwrap()).unwrap();
    assert_eq!(status, reparsed);

    // A suspended replication records the request as Pending — visible,
    // not silently queued.
    let pending: SnapshotReplicationStatus =
        from_yaml("manualRun:\n  requestedAt: 2026-06-11T12:00:00Z\n  phase: Pending\n");
    assert_eq!(
        pending.manual_run.and_then(|m| m.phase),
        Some(ReplicationManualRunPhase::Pending)
    );
}

#[test]
fn manual_run_is_absent_from_a_status_that_never_requested_one() {
    let status: SnapshotReplicationStatus = from_yaml("phase: Succeeded\n");
    assert!(status.manual_run.is_none());
    let json = serde_json::to_value(&status).unwrap();
    assert!(json.get("manualRun").is_none(), "{json}");
}

#[test]
fn validate_component_glob_rejects_unsupported_syntax() {
    assert!(validate_component_glob("pg-*").is_ok());
    assert!(validate_component_glob("?").is_ok());
    assert!(validate_component_glob("/data/pg").is_ok());
    for bad in ["", "data[0-9]", "a]b", "a{b,c}", "a}b", "a\tb", "a\nb"] {
        assert!(
            validate_component_glob(bad).is_err(),
            "{bad:?} must be rejected"
        );
    }
}

// --- selection_matchers / mirrors_source (shared by webhook + controller) ----

fn srepl_spec(extra: &str) -> SnapshotReplicationSpec {
    from_yaml(&format!(
        "sourceRef: {{ name: src }}\ndestinationRef: {{ kind: ClusterRepository, name: dst }}\n\
         schedule: {{ cron: '0 5 * * *' }}\n{extra}"
    ))
}

#[test]
fn selection_matchers_default_to_every_identity() {
    let spec = srepl_spec("");
    let (include, exclude) = spec.selection_matchers();
    assert!(include.is_empty() && exclude.is_empty());

    let spec = srepl_spec(
        "selection:\n  identities:\n    include: [ { username: 'pg-*' } ]\n    exclude: [ { hostname: cache } ]\n",
    );
    let (include, exclude) = spec.selection_matchers();
    assert_eq!(include[0].username.as_deref(), Some("pg-*"));
    assert_eq!(exclude[0].hostname.as_deref(), Some("cache"));
}

#[test]
fn only_mirror_source_pruning_mirrors_the_source() {
    assert!(!srepl_spec("").mirrors_source(), "no pruning");
    assert!(srepl_spec("pruning: { mirrorSource: {} }\n").mirrors_source());
    assert!(!srepl_spec("pruning: { none: {} }\n").mirrors_source());
}
