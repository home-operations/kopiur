use super::*;

// --- M7 multi-repository fan-out: golden byte-compat + accessors ---------

/// THE golden byte-compat proof for the `repository: Option` flip: a legacy
/// single-repo spec's wire encoding is pinned as a COMMITTED fixture string
/// (the pre-change encoding), not constructed by round-tripping — so any
/// serialization drift (a leaked `repositories` key above all) fails here.
#[test]
fn legacy_single_repo_spec_wire_is_byte_identical() {
    const LEGACY_WIRE: &str = r#"{"repository":{"kind":"Repository","name":"nas-primary","namespace":"backups"},"sources":[{"pvc":{"name":"pgdata"}}],"copyMethod":"Snapshot","retention":{"keepLatest":3}}"#;
    assert!(
        !LEGACY_WIRE.contains("repositories"),
        "fixture precondition"
    );

    // A legacy YAML parses to the same struct shape it always did…
    let spec: SnapshotPolicySpec = from_yaml(
        "repository: { kind: Repository, name: nas-primary, namespace: backups }\n\
             sources: [ { pvc: { name: pgdata } } ]\n\
             retention: { keepLatest: 3 }\n",
    );
    assert_eq!(spec.repository.as_ref().unwrap().name, "nas-primary");
    assert!(spec.repositories.is_empty());

    // …and re-serializes to the exact pre-change bytes: no `repositories`
    // key (Vec::is_empty skip), `repository` unwrapped exactly as before.
    assert_eq!(serde_json::to_string(&spec).unwrap(), LEGACY_WIRE);

    // The committed wire decodes back to the identical struct.
    let reparsed: SnapshotPolicySpec = serde_json::from_str(LEGACY_WIRE).unwrap();
    assert_eq!(spec, reparsed);
}

#[test]
fn repositories_roundtrip_and_absent_stays_off_the_wire() {
    let spec: SnapshotPolicySpec = from_yaml(
        "repositories:\n\
             - { kind: Repository, name: a }\n\
             - { kind: ClusterRepository, name: b }\n\
             sources: [ { pvc: { name: d } } ]\n",
    );
    assert!(spec.repository.is_none());
    assert_eq!(spec.repositories.len(), 2);
    let json = serde_json::to_value(&spec).unwrap();
    assert!(json.get("repository").is_none());
    assert_eq!(json["repositories"][1]["kind"], "ClusterRepository");
    let reparsed: SnapshotPolicySpec = serde_json::from_value(json).unwrap();
    assert_eq!(spec, reparsed);
}

#[test]
fn policy_repositories_accessors_cover_all_four_shapes() {
    use crate::error::{PolicyError, ValidationError};

    let single: SnapshotPolicySpec =
        from_yaml("repository: { kind: Repository, name: r }\nsources: [ { pvc: { name: d } } ]\n");
    assert!(matches!(
        policy_repositories(&single),
        Ok(PolicyRepositories::Single(r)) if r.name == "r"
    ));
    assert!(!is_multi_repo(&single));
    assert_eq!(repository_refs(&single).count(), 1);
    assert_eq!(single_repository_ref(&single).unwrap().name, "r");

    let multi: SnapshotPolicySpec = from_yaml(
        "repositories: [ { name: a }, { name: b } ]\nsources: [ { pvc: { name: d } } ]\n",
    );
    assert!(matches!(
        policy_repositories(&multi),
        Ok(PolicyRepositories::Multi(refs)) if refs.len() == 2
    ));
    assert!(is_multi_repo(&multi));
    assert_eq!(
        repository_refs(&multi)
            .map(|r| r.name.as_str())
            .collect::<Vec<_>>(),
        vec!["a", "b"]
    );
    // The single-repo-only accessor refuses multi loudly — never a
    // silent repository #1.
    assert_eq!(
        single_repository_ref(&multi).unwrap_err(),
        ValidationError::Policy(PolicyError::PolicySingleRepositoryRequired)
    );

    // Neither / both: named errors, never a panic — a stored CR can be
    // garbage relative to the current CRD schema.
    let neither: SnapshotPolicySpec = from_yaml("sources: [ { pvc: { name: d } } ]\n");
    assert_eq!(
        policy_repositories(&neither).unwrap_err(),
        ValidationError::Policy(PolicyError::PolicyRepositoryExactlyOne { got: "neither" })
    );
    assert_eq!(repository_refs(&neither).count(), 0);

    let both: SnapshotPolicySpec = from_yaml(
        "repository: { name: r }\nrepositories: [ { name: a } ]\n\
             sources: [ { pvc: { name: d } } ]\n",
    );
    assert_eq!(
        policy_repositories(&both).unwrap_err(),
        ValidationError::Policy(PolicyError::PolicyRepositoryExactlyOne { got: "both" })
    );
    // Tolerant iterator yields whatever exists, in repository-then-list order.
    assert_eq!(
        repository_refs(&both)
            .map(|r| r.name.as_str())
            .collect::<Vec<_>>(),
        vec!["r", "a"]
    );
}

#[test]
fn select_restore_repository_covers_every_selection_shape() {
    use super::select_restore_repository;
    use crate::common::{RepositoryKind, RepositoryRef};
    use crate::error::{RestoreError, ValidationError};
    let single: SnapshotPolicySpec =
        from_yaml("repository: { kind: Repository, name: r }\nsources: [ { pvc: { name: d } } ]\n");
    let multi: SnapshotPolicySpec = from_yaml(
        "repositories:\n  - { kind: Repository, name: a }\n  - { kind: ClusterRepository, name: b }\n\
             sources: [ { pvc: { name: d } } ]\n",
    );
    let rref = |kind, name: &str, ns: Option<&str>| RepositoryRef {
        kind,
        name: name.into(),
        namespace: ns.map(str::to_string),
    };

    // No selection, single-repo → the policy's one ref, verbatim.
    let r = select_restore_repository(&single, "pol", "backups", None, "apps").unwrap();
    assert_eq!(r.name, "r");

    // No selection, multi-repo → refusal naming every valid choice.
    match select_restore_repository(&multi, "pol", "backups", None, "apps").unwrap_err() {
        ValidationError::Restore(RestoreError::RestoreRepositorySelectionRequired {
            policy,
            valid,
        }) => {
            assert_eq!(policy, "pol");
            assert_eq!(valid, "Repository/backups/a, ClusterRepository/b");
        }
        other => panic!("expected RestoreRepositorySelectionRequired, got {other:?}"),
    }

    // Explicit member (namespace-qualified to the policy's namespace) → honored.
    let explicit = rref(RepositoryKind::Repository, "a", Some("backups"));
    let r = select_restore_repository(&multi, "pol", "backups", Some(&explicit), "apps").unwrap();
    assert_eq!(r.name, "a");

    // Explicit cluster-scoped member: namespace-free key matches from any
    // restore namespace.
    let cluster = rref(RepositoryKind::ClusterRepository, "b", None);
    assert!(select_restore_repository(&multi, "pol", "backups", Some(&cluster), "apps").is_ok());

    // Explicit NON-member → typed refusal naming what was given and what's
    // valid. (An unqualified Repository ref resolves in the RESTORE's
    // namespace — `apps/a` is not the policy's `backups/a`.)
    let typo = rref(RepositoryKind::Repository, "a", None);
    match select_restore_repository(&multi, "pol", "backups", Some(&typo), "apps").unwrap_err() {
        ValidationError::Restore(RestoreError::RestoreRepositoryNotInPolicy {
            given,
            policy,
            valid,
        }) => {
            assert_eq!(given, "Repository/apps/a");
            assert_eq!(policy, "pol");
            assert_eq!(valid, "Repository/backups/a, ClusterRepository/b");
        }
        other => panic!("expected RestoreRepositoryNotInPolicy, got {other:?}"),
    }

    // Explicit non-member against a SINGLE-repo policy is refused too (the
    // audit-m4 backstop: a typo must not silently read the wrong repo).
    let elsewhere = rref(RepositoryKind::ClusterRepository, "offsite", None);
    assert!(matches!(
        select_restore_repository(&single, "pol", "backups", Some(&elsewhere), "apps").unwrap_err(),
        ValidationError::Restore(RestoreError::RestoreRepositoryNotInPolicy { .. })
    ));
}

#[test]
fn snapshot_policy_spec_carries_exactly_one_of_repository_cel_rule() {
    // The spec-level CEL rule must survive kube's structural-schema
    // rewriter (mirrors restore.rs / snapshot_schedule.rs precedents).
    let crd = SnapshotPolicy::crd();
    let json = serde_json::to_value(&crd).expect("serialize CRD");
    let spec = &json["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"];
    let rules = spec["x-kubernetes-validations"]
        .as_array()
        .expect("spec-level x-kubernetes-validations present");
    assert!(
        rules.iter().any(|r| {
            r["rule"] == "(has(self.repository) ? 1 : 0) + (has(self.repositories) ? 1 : 0) == 1"
                && r["message"] == "exactly one of repository, repositories"
        }),
        "missing the exactly-one-of CEL rule; got {rules:?}"
    );
    // `repository` is no longer structurally required…
    let required = spec["required"].as_array().cloned().unwrap_or_default();
    assert!(
        !required.iter().any(|f| f == "repository"),
        "repository must not be schema-required anymore; got {required:?}"
    );
    // …and `repositories` carries the 1..=8 bounds (minItems 1 makes an
    // explicit `repositories: []` a structural rejection, so the CEL rule
    // never has to reason about a present-but-empty list).
    let repos = &spec["properties"]["repositories"];
    assert_eq!(repos["minItems"], 1, "{repos}");
    assert_eq!(repos["maxItems"], 8, "{repos}");
}
