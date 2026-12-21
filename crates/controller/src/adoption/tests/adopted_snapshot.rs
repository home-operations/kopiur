use super::*;

#[test]
fn adopted_cr_name_matches_build_adopted_snapshot() {
    // Refactor pin: the gate's candidate views and the builder must mint
    // the SAME name, or tie-breaks diverge between planning and reality.
    let policy = policy_fixture(None);
    let cand = candidate(
        "0123456789abcdef0123",
        identity("app", "billing", Some("/data")),
        false,
    );
    let (snap, _) = build_adopted_snapshot(
        &policy,
        "repo-uid-1",
        &cand,
        kopiur_api::single_repository_ref(&policy.spec).unwrap(),
    );
    assert_eq!(
        snap.name_any(),
        adopted_cr_name("app", "0123456789abcdef0123")
    );
}

// -- build_adopted_snapshot ----------------------------------------------

fn policy_fixture(deletion: Option<DeletionPolicy>) -> SnapshotPolicy {
    let spec: SnapshotPolicySpec = serde_json::from_value(serde_json::json!({
        "repository": { "kind": "Repository", "name": "nas" },
        "sources": [{ "pvc": { "name": "data" } }],
    }))
    .unwrap();
    let mut p = SnapshotPolicy::new("app", spec);
    p.spec.default_deletion_policy = deletion;
    p.metadata.namespace = Some("billing".into());
    p
}

#[test]
fn build_adopted_snapshot_field_by_field() {
    let policy = policy_fixture(None);
    let cand = AdoptionCandidate {
        namespace: "disc-ns".into(),
        name: "row-aaa".into(),
        snapshot_id: "0123456789abcdef0123".into(),
        identity: identity("app", "billing", Some("/data")),
        timing: Some(SnapshotTiming {
            start_time: Some("2026-01-01T00:00:00Z".into()),
            end_time: Some("2026-01-01T00:01:00Z".into()),
            duration_seconds: Some(60),
        }),
        stats: Some(SnapshotStats {
            size_bytes: Some(4096),
            ..Default::default()
        }),
        pinned: true,
        recorded: Some(kopiur_api::RecordedSnapshotMeta {
            schema: kopiur_api::KOPIUR_META_SCHEMA_V1,
            src: kopiur_api::RecordedSrc::Explicit,
            uid: Some(3001),
            gid: None,
            fs_group: Some(65532),
        }),
        description: Some("kept description".into()),
    };
    let (snap, status) = build_adopted_snapshot(
        &policy,
        "repo-uid-1",
        &cand,
        kopiur_api::single_repository_ref(&policy.spec).unwrap(),
    );

    // Name: <policy>-adopted-<first16(id)>-<hash8(full id)>, in the policy's
    // namespace. The trailing hash is over the FULL id (not just the
    // first-16 prefix), so it stays distinct for ids sharing that prefix.
    assert_eq!(snap.name_any(), "app-adopted-0123456789abcdef-f9c550c9");
    assert_eq!(snap.namespace().as_deref(), Some("billing"));

    // Labels mirror the discovered set + CONFIG_LABEL.
    let labels = snap.labels();
    assert_eq!(
        labels.get(ORIGIN_LABEL).map(String::as_str),
        Some("adopted")
    );
    assert_eq!(labels.get(CONFIG_LABEL).map(String::as_str), Some("app"));
    assert_eq!(
        labels.get(SNAPSHOT_ID_LABEL).map(String::as_str),
        Some("0123456789abcdef0123")
    );
    assert_eq!(
        labels.get(REPOSITORY_UID_LABEL).map(String::as_str),
        Some("repo-uid-1")
    );

    // Spec: policyRef, deletionPolicy default = Delete, pin carried, no onScheduleDelete.
    // A SINGLE-repo policy's adopted row carries NO spec.repository pin —
    // byte-identical to the pre-multi-repo wire (#368).
    assert!(snap.spec.repository.is_none());
    assert_eq!(snap.spec.policy_ref.as_ref().unwrap().name, "app");
    assert_eq!(snap.spec.deletion_policy, Some(DeletionPolicy::Delete));
    assert!(snap.spec.pin, "candidate.pinned is carried");
    assert!(snap.spec.on_schedule_delete.is_none());

    // Meta: NO ownerReferences (inv. 5).
    assert!(
        snap.metadata.owner_references.is_none(),
        "adopted rows carry NO ownerReference"
    );

    // Status: phase/origin, id+identity, timing+stats verbatim, resolved-repo pin.
    assert_eq!(status.phase, Some(SnapshotPhase::Succeeded));
    assert_eq!(status.origin, Some(Origin::Adopted));
    let info = status.snapshot.as_ref().unwrap();
    assert_eq!(info.kopia_snapshot_id, "0123456789abcdef0123");
    assert_eq!(info.identity, cand.identity);
    assert_eq!(status.timing, cand.timing);
    assert_eq!(status.stats, cand.stats);
    // Recorded identity + description survive adoption verbatim.
    assert_eq!(status.recorded, cand.recorded);
    assert_eq!(info.description, cand.description);
    let pinned = status
        .resolved
        .as_ref()
        .unwrap()
        .repository
        .as_ref()
        .unwrap();
    assert_eq!(pinned.kind, RepositoryKind::Repository);
    assert_eq!(pinned.name, "nas");
    // A namespaced Repository ref pins the namespace it resolved against.
    assert_eq!(pinned.namespace.as_deref(), Some("billing"));
}

/// Multi-repo fan-out (#368): an adopted row of a multi-repo policy stamps
/// `spec.repository` = the repository it was DISCOVERED in (normalized) —
/// the pin the (source, repo) retention buckets and deletion batching key
/// on. Spec constructed directly — the same shape admission accepts now
/// that the M7 feature gate is lifted.
#[test]
fn build_adopted_snapshot_pins_the_discovered_repository_for_multi_repo() {
    let spec: SnapshotPolicySpec = serde_json::from_value(serde_json::json!({
        "repositories": [
            { "kind": "Repository", "name": "nas" },
            { "kind": "ClusterRepository", "name": "offsite" },
        ],
        "sources": [{ "pvc": { "name": "data" } }],
    }))
    .unwrap();
    let mut policy = SnapshotPolicy::new("app", spec);
    policy.metadata.namespace = Some("billing".into());
    let cand = candidate("aaa", identity("app", "billing", Some("/data")), false);

    // Discovered in the second member (the cluster-scoped repo).
    let (snap, status) = build_adopted_snapshot(
        &policy,
        "repo-uid-2",
        &cand,
        &kopiur_api::common::RepositoryRef {
            kind: RepositoryKind::ClusterRepository,
            name: "offsite".into(),
            namespace: None,
        },
    );
    let pin = snap.spec.repository.as_ref().expect("spec pin stamped");
    assert_eq!(pin.kind, RepositoryKind::ClusterRepository);
    assert_eq!(pin.name, "offsite");
    assert_eq!(pin.namespace, None, "cluster refs normalize namespace-free");
    // Spec pin and status pin agree (one normalization).
    assert_eq!(
        Some(pin),
        status.resolved.as_ref().unwrap().repository.as_ref()
    );

    // Discovered in the namespaced member: the pin carries the EFFECTIVE
    // namespace explicitly.
    let (snap, _) = build_adopted_snapshot(
        &policy,
        "repo-uid-1",
        &cand,
        &kopiur_api::common::RepositoryRef {
            kind: RepositoryKind::Repository,
            name: "nas".into(),
            namespace: None,
        },
    );
    let pin = snap.spec.repository.as_ref().expect("spec pin stamped");
    assert_eq!(pin.namespace.as_deref(), Some("billing"));
}

#[test]
fn build_adopted_snapshot_honors_default_deletion_policy() {
    let policy = policy_fixture(Some(DeletionPolicy::Orphan));
    let cand = candidate("aaa", identity("app", "billing", Some("/data")), false);
    let (snap, _) = build_adopted_snapshot(
        &policy,
        "repo-uid-1",
        &cand,
        kopiur_api::single_repository_ref(&policy.spec).unwrap(),
    );
    assert_eq!(snap.spec.deletion_policy, Some(DeletionPolicy::Orphan));
}

/// The P1 regression test: two kopia snapshot ids that share a ≥16-char
/// prefix but differ afterward previously minted the SAME adopted-row
/// name (`<policy>-adopted-<first16>`), which drove the second adoption
/// into the create-409 branch in `snapshot_policy::adopt_one` — either
/// clobbering the first row's status (pre-91093e7) or, post-91093e7,
/// permanently wedging the second candidate behind the
/// `adopted_row_matches_candidate` stranger guard (skipped + re-warned
/// every pass, its discovered row never cleaned up). Appending a hash of
/// the FULL id makes the two names distinct.
#[test]
fn build_adopted_snapshot_names_differ_for_ids_sharing_a_16char_prefix() {
    let policy = policy_fixture(None);
    let ident = identity("app", "billing", Some("/data"));
    let id_a = "0123456789abcdef-AAAA-tail-one";
    let id_b = "0123456789abcdef-BBBB-tail-two";
    assert_eq!(
        &id_a[..16],
        &id_b[..16],
        "fixture precondition: shared 16-char prefix"
    );
    let cand_a = candidate(id_a, ident.clone(), false);
    let cand_b = candidate(id_b, ident, false);
    let repo_ref = kopiur_api::single_repository_ref(&policy.spec).unwrap();
    let (snap_a, _) = build_adopted_snapshot(&policy, "repo-uid-1", &cand_a, repo_ref);
    let (snap_b, _) = build_adopted_snapshot(&policy, "repo-uid-1", &cand_b, repo_ref);
    assert_ne!(
        snap_a.name_any(),
        snap_b.name_any(),
        "distinct full ids must never collide on their first-16 prefix alone"
    );
}

#[test]
fn build_adopted_snapshot_name_is_deterministic_for_the_same_full_id() {
    let policy = policy_fixture(None);
    let ident = identity("app", "billing", Some("/data"));
    let cand = candidate("0123456789abcdef0123", ident, false);
    let (snap_1, _) = build_adopted_snapshot(
        &policy,
        "repo-uid-1",
        &cand,
        kopiur_api::single_repository_ref(&policy.spec).unwrap(),
    );
    let (snap_2, _) = build_adopted_snapshot(
        &policy,
        "repo-uid-1",
        &cand,
        kopiur_api::single_repository_ref(&policy.spec).unwrap(),
    );
    assert_eq!(
        snap_1.name_any(),
        snap_2.name_any(),
        "same (policy, full id) must always name the same, so idempotent \
             re-adoption (already-carried-id skip; 409 -> ensure-status) converges"
    );
}

#[test]
fn build_adopted_snapshot_name_stays_capped_for_long_policy_and_id() {
    let mut policy = policy_fixture(None);
    policy.metadata.name = Some("n".repeat(80));
    let ident = identity("app", "billing", Some("/data"));
    let long_id = "9".repeat(200);
    let cand = candidate(&long_id, ident, false);
    let (snap, _) = build_adopted_snapshot(
        &policy,
        "repo-uid-1",
        &cand,
        kopiur_api::single_repository_ref(&policy.spec).unwrap(),
    );
    let name = snap.name_any();
    assert!(
        name.len() <= 63,
        "capped_name must still cap a long policy name + long id: {} chars ({name})",
        name.len()
    );
}

// -- event message -------------------------------------------------------

#[test]
fn adoption_event_message_states_count_identity_governance_and_both_opt_outs() {
    let msg = adoption_event_message(3, "app@billing:/data");
    assert!(msg.contains('3'), "count");
    assert!(msg.contains("app@billing:/data"), "identity");
    assert!(msg.contains("spec.retention"), "GFS governance / pruning");
    assert!(msg.contains("pruned"), "states rows WILL be pruned");
    assert!(msg.contains("spec.adoption: Ignore"), "policy opt-out");
    assert!(
        msg.contains("spec.catalog.adoption: Ignore"),
        "repository opt-out"
    );
}

#[test]
fn adoption_skipped_event_message_states_count_identity_and_all_levers() {
    let msg = adoption_skipped_event_message(2, "app@billing:/data");
    assert!(msg.contains('2'), "count");
    assert!(msg.contains("app@billing:/data"), "identity");
    assert!(msg.contains("spec.retention"), "lever: widen retention");
    assert!(
        msg.contains("spec.defaultDeletionPolicy: Delete"),
        "lever: switch to real pruning"
    );
    assert!(msg.contains("spec.pin"), "lever: pin a snapshot");
    assert!(msg.contains("spec.adoption: Ignore"), "lever: opt out");
    assert!(msg.contains("discovered"), "states where the rows remain");
}

#[test]
fn an_adopted_row_of_a_100_char_policy_carries_the_bounded_config_label() {
    // #887: the adopted CR joins its policy's retention population, which is
    // selected by `label_value(policy)`; the raw 100-char name is not a valid
    // label value at all.
    let mut policy = policy_fixture(None);
    let long = "p".repeat(100);
    policy.metadata.name = Some(long.clone());
    let cand = AdoptionCandidate {
        namespace: "disc-ns".into(),
        name: "row-aaa".into(),
        snapshot_id: "0123456789abcdef0123".into(),
        identity: identity("app", "billing", Some("/data")),
        timing: None,
        stats: None,
        pinned: false,
        recorded: None,
        description: None,
    };
    let (snap, _) = build_adopted_snapshot(
        &policy,
        "repo-uid-1",
        &cand,
        kopiur_api::single_repository_ref(&policy.spec).unwrap(),
    );
    for (k, v) in snap.labels() {
        assert!(v.len() <= 63, "{k}={v} is {} chars", v.len());
    }
    assert_eq!(
        snap.labels().get(CONFIG_LABEL),
        Some(&kopiur_api::naming::label_value(&long))
    );
}
