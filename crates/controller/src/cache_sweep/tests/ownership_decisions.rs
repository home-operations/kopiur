use super::*;

const MIN_AGE: i64 = 0;

const OLD: Option<i64> = Some(24 * 60 * 60);

#[test]
fn the_owner_is_read_off_the_claims_marks() {
    let policys = claim(
        serde_json::json!({ CENTRAL_POLICY_UID_LABEL: "uid-pg" }),
        serde_json::json!({ CENTRAL_POLICY_ANNOTATION: "billing/pg" }),
    );
    assert_eq!(
        claim_owner(&policys),
        Some(ClaimOwner {
            kind: ClaimOwnerKind::SnapshotPolicy,
            namespace: "billing".into(),
            name: "pg".into(),
            uid: "uid-pg".into(),
        })
    );
    let restores = claim(
        serde_json::json!({ CENTRAL_RESTORE_UID_LABEL: "uid-r" }),
        serde_json::json!({ CENTRAL_RESTORE_ANNOTATION: "billing/pg-restore" }),
    );
    assert_eq!(
        claim_owner(&restores).map(|o| (o.kind, o.name)),
        Some((ClaimOwnerKind::Restore, "pg-restore".to_string()))
    );
    // An owner-referenced cache of a ClusterRepository lives in the operator
    // namespace too. It is not a central claim, and the sweep never touches it.
    assert_eq!(
        claim_owner(&claim(serde_json::json!({}), serde_json::json!({}))),
        None
    );
    // Incomplete marks: never guess an owner.
    assert_eq!(
        claim_owner(&claim(
            serde_json::json!({ CENTRAL_POLICY_UID_LABEL: "uid-pg" }),
            serde_json::json!({})
        )),
        None
    );
    assert_eq!(
        claim_owner(&claim(
            serde_json::json!({ CENTRAL_POLICY_UID_LABEL: "uid-pg" }),
            serde_json::json!({ CENTRAL_POLICY_ANNOTATION: "no-slash" })
        )),
        None
    );
}

/// The whole decision table. A claim is deleted only on positive evidence that
/// nothing will mount it again.
#[test]
fn a_claim_is_deleted_only_on_positive_evidence() {
    use OwnerState::*;
    for (state, delete) in [
        (Gone, true),
        (Terminating, false),
        (LiveRestore, false),
        (LivePolicy(PolicyUse::InUse), false),
        (LivePolicy(PolicyUse::Unknown), false),
        (LivePolicy(PolicyUse::RepositoryDropped), true),
        (LivePolicy(PolicyUse::NotCentral), true),
        (LivePolicy(PolicyUse::NotPersistent), true),
        (LivePolicy(PolicyUse::SourceNotSelected), true),
    ] {
        let verdict = claim_verdict(OLD, MIN_AGE, state);
        assert_eq!(
            matches!(verdict, Verdict::Delete(_)),
            delete,
            "{state:?} -> {verdict:?}"
        );
    }
}

/// The configured minimum age damps the pass against a spec that is still
/// being edited. A claim with no creation timestamp is a partial read: keep it.
#[test]
fn a_claim_younger_than_the_minimum_age_is_not_judged() {
    assert_eq!(claim_verdict(Some(29), 30, OwnerState::Gone), Verdict::Keep);
    assert!(matches!(
        claim_verdict(Some(30), 30, OwnerState::Gone),
        Verdict::Delete(_)
    ));
    assert_eq!(claim_verdict(None, 0, OwnerState::Gone), Verdict::Keep);
    assert!(matches!(
        claim_verdict(Some(0), 0, OwnerState::Gone),
        Verdict::Delete(_)
    ));
}

#[test]
fn a_policy_uses_its_claim_while_the_repository_is_central_and_the_cache_persistent() {
    let central = central_repo();
    assert_eq!(
        policy_use(&persistent_policy(), Some("shared"), Some(&central), None),
        PolicyUse::InUse
    );
    // The repository's moverDefaults supply the cache.
    let from_defaults = cluster_repo(serde_json::json!({
        "execution": { "mode": "Central" },
        "moverDefaults": { "cache": { "capacity": "5Gi", "mode": "Persistent" } },
    }));
    let bare = policy(serde_json::json!({
        "repository": { "kind": "ClusterRepository", "name": "shared" },
        "sources": [ { "pvc": { "name": "data" } } ],
    }));
    assert_eq!(
        policy_use(&bare, Some("shared"), Some(&from_defaults), None),
        PolicyUse::InUse
    );
    // A per-source claim whose source PVC exists.
    assert_eq!(
        policy_use(
            &persistent_policy(),
            Some("shared"),
            Some(&central),
            Some(true)
        ),
        PolicyUse::InUse
    );
}

#[test]
fn a_policy_stops_using_its_claim_for_each_of_four_reasons() {
    let central = central_repo();
    // 1. The policy points at another repository now.
    assert_eq!(
        policy_use(&persistent_policy(), Some("old-repo"), Some(&central), None),
        PolicyUse::RepositoryDropped
    );
    // A namespaced Repository of the same name is not the ClusterRepository.
    let namespaced = policy(serde_json::json!({
        "repository": { "kind": "Repository", "name": "shared" },
        "sources": [ { "pvc": { "name": "data" } } ],
        "mover": { "cache": { "capacity": "5Gi", "mode": "Persistent" } },
    }));
    assert_eq!(
        policy_use(&namespaced, Some("shared"), Some(&central), None),
        PolicyUse::RepositoryDropped
    );
    // 2. The repository runs movers in the workload namespace again.
    for spec in [
        serde_json::json!({}),
        serde_json::json!({ "execution": { "mode": "InNamespace" } }),
    ] {
        assert_eq!(
            policy_use(
                &persistent_policy(),
                Some("shared"),
                Some(&cluster_repo(spec)),
                None
            ),
            PolicyUse::NotCentral
        );
    }
    // 3. The cache is no longer a sized persistent one.
    for mover in [
        serde_json::json!({ "cache": { "capacity": "5Gi", "mode": "Ephemeral" } }),
        serde_json::json!({ "cache": { "capacity": "5Gi" } }),
        serde_json::json!({ "cache": { "mode": "Persistent" } }),
        serde_json::json!({}),
    ] {
        let changed = policy(serde_json::json!({
            "repository": { "kind": "ClusterRepository", "name": "shared" },
            "sources": [ { "pvc": { "name": "data" } } ],
            "mover": mover,
        }));
        assert_eq!(
            policy_use(&changed, Some("shared"), Some(&central), None),
            PolicyUse::NotPersistent,
            "{:?}",
            changed.spec.mover
        );
    }
    // 4. The source PVC of a per-source claim is gone, or not selected any more.
    assert_eq!(
        policy_use(
            &persistent_policy(),
            Some("shared"),
            Some(&central),
            Some(false)
        ),
        PolicyUse::SourceNotSelected
    );
}

/// What cannot be read is never taken as "unused".
#[test]
fn an_unreadable_claim_or_repository_is_unknown() {
    let central = central_repo();
    assert_eq!(
        policy_use(&persistent_policy(), None, Some(&central), None),
        PolicyUse::Unknown
    );
    // The repository does not exist right now (deleted and about to be
    // re-created by GitOps, say). Its cache is still valid when it returns.
    assert_eq!(
        policy_use(&persistent_policy(), Some("shared"), None, None),
        PolicyUse::Unknown
    );
}

#[test]
fn the_in_namespace_predecessor_is_the_claim_the_policy_used_beside_itself() {
    assert_eq!(
        in_namespace_predecessor(&persistent_policy(), "shared").as_deref(),
        Some("kopiur-cache-pg")
    );
    assert_eq!(
        in_namespace_predecessor(&persistent_policy(), "other"),
        None
    );
    // A multi-repository policy had one claim for each repository.
    let multi = policy(serde_json::json!({
        "repositories": [
            { "kind": "ClusterRepository", "name": "shared" },
            { "kind": "ClusterRepository", "name": "offsite" },
        ],
        "sources": [ { "pvc": { "name": "data" } } ],
    }));
    let shared = in_namespace_predecessor(&multi, "shared").expect("a name");
    assert_eq!(
        shared,
        kopiur_api::expand::cache_pvc_name(
            "pg",
            "billing",
            Some(&kopiur_api::common::RepositoryRef {
                kind: RepositoryKind::ClusterRepository,
                name: "shared".into(),
                namespace: None,
            })
        )
    );
    assert_ne!(Some(shared), in_namespace_predecessor(&multi, "offsite"));
}

/// The predecessor is deleted by name, and a cache reset deletes every claim
/// this selects, so it must select this policy's own cache and nothing else:
/// never a source PVC, a staged PVC, or another owner's cache.
#[test]
fn only_this_policys_owner_referenced_cache_is_a_predecessor() {
    let pvc = |labels: serde_json::Value, kind: &str, uid: &str| {
        serde_json::from_value::<PersistentVolumeClaim>(serde_json::json!({
            "apiVersion": "v1", "kind": "PersistentVolumeClaim",
            "metadata": {
                "name": "kopiur-cache-pg", "labels": labels,
                "ownerReferences": [{
                    "apiVersion": crate::consts::API_VERSION, "kind": kind,
                    "name": "pg", "uid": uid,
                }],
            },
        }))
        .expect("PVC")
    };
    let cache = serde_json::json!({ CACHE_PVC_COMPONENT_LABEL: CACHE_PVC_COMPONENT });
    assert!(is_in_namespace_cache_of(
        &pvc(cache.clone(), "SnapshotPolicy", "uid-pg"),
        "uid-pg"
    ));
    // A user's own PVC that happens to carry the name, another policy's cache,
    // and a Maintenance cache (`kopiur-cache-<maintenance>`).
    assert!(!is_in_namespace_cache_of(
        &pvc(serde_json::json!({}), "SnapshotPolicy", "uid-pg"),
        "uid-pg"
    ));
    assert!(!is_in_namespace_cache_of(
        &pvc(cache.clone(), "SnapshotPolicy", "uid-other"),
        "uid-pg"
    ));
    assert!(!is_in_namespace_cache_of(
        &pvc(cache, "Maintenance", "uid-pg"),
        "uid-pg"
    ));
}
