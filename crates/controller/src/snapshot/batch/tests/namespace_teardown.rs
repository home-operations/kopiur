use super::*;

/// Overwrite a fixture's `pruned-by` stamp with `policy-cascade` (the
/// `member_fixture` `pruned` flag only stamps `retention`).
fn stamp_policy_cascade(backup: &mut Snapshot) {
    use kopiur_api::consts::PRUNED_BY_ANNOTATION;
    use kopiur_api::snapshot::PrunedBy;
    backup
        .metadata
        .annotations
        .get_or_insert_with(BTreeMap::new)
        .insert(
            PRUNED_BY_ANNOTATION.to_string(),
            PrunedBy::PolicyCascade.annotation_value().to_string(),
        );
}

fn terminating_media() -> HashSet<String> {
    HashSet::from(["media".to_string()])
}

#[test]
fn pending_members_includes_policy_cascade_child_under_ns_teardown_delete() {
    // The PR #272 gap: a `policy-cascade`-stamped child in a TERMINATING
    // namespace under `onNamespaceDelete: Delete` is an external destructive
    // delete (plan_ns_delete → plan_external), so the counting set MUST include
    // it — both so the breaker counts it AND so `fire_batch`'s self-uid bypass
    // can fire it. On HEAD (`ns_terminating: false` hardcoded) its plan was
    // RetainSnapshotOnPolicyDelete → EXCLUDED → never counted, never deleted.
    let mut backup = member_fixture(
        "pc",
        true,
        true,
        Some(DeletionPolicy::Delete),
        false,
        false,
        true,
        Some(repo_ref()),
    );
    stamp_policy_cascade(&mut backup);
    let s = Arc::new(backup);

    let members = pending_members(
        &[Arc::clone(&s)],
        KEY,
        alive,
        &terminating_media(),
        NamespaceDeletePolicy::Delete,
    );
    assert_eq!(members.len(), 1, "counted under ns-teardown Delete");
    assert!(
        members[0].external,
        "a policy-cascade teardown delete is breaker-RELEVANT (external), so \
             unacked_breaker_count/fire_breaker_ok can hold it like any external child"
    );

    // Live namespace → quiet retain → excluded (steady-state behavior kept).
    assert!(
        pending_members(
            &[Arc::clone(&s)],
            KEY,
            alive,
            &HashSet::new(),
            NamespaceDeletePolicy::Delete
        )
        .is_empty(),
        "a policy-cascade child in a live namespace stays quiet-retained, not counted"
    );

    // Terminating but ns policy Orphan → OrphanSnapshot → excluded.
    assert!(
        pending_members(
            &[s],
            KEY,
            alive,
            &terminating_media(),
            NamespaceDeletePolicy::Orphan
        )
        .is_empty(),
        "under Orphan the terminating child is orphaned, never a destructive delete"
    );
}

#[test]
fn pending_members_unreadable_namespace_keeps_retain_cascade_child_quiet() {
    // C1 (plan half): a namespace whose terminating-ness could NOT be read is
    // resolved into the `unreadable` set — NOT `confirmed` — and `pending_members`
    // is fed ONLY the confirmed set. So a `policy-cascade` retain child in an
    // unreadable namespace is evaluated in NON-terminating form and stays quiet-
    // retained (never a counted/fireable destructive delete), exactly as the
    // finalizer's self-CR path resolves the same unreadable read
    // (`unwrap_or(false)`). On HEAD (Err→terminating merged into ONE set) it would
    // have been counted AND become fireable under `onNamespaceDelete: Delete`.
    let mut backup = member_fixture(
        "pc",
        true,
        true,
        Some(DeletionPolicy::Delete),
        false,
        false,
        true,
        Some(repo_ref()),
    );
    stamp_policy_cascade(&mut backup);
    let s = Arc::new(backup);
    // The child's namespace ("media") is UNREADABLE → absent from the confirmed
    // set fed to pending_members.
    let confirmed = HashSet::new();
    assert!(
        pending_members(&[s], KEY, alive, &confirmed, NamespaceDeletePolicy::Delete).is_empty(),
        "a policy-cascade child in an unreadable namespace stays retain (not counted, not fireable)"
    );
}

#[test]
fn pending_members_retention_prune_stays_non_external_under_ns_teardown_delete() {
    // A genuine operator prune keeps `external: false` even in a terminating
    // namespace under Delete — it rides the batch Job but must never trip the
    // breaker (retention keeps working during an incident).
    let s = Arc::new(member_fixture(
        "ret",
        true,
        true,
        Some(DeletionPolicy::Delete),
        false,
        true, // pruned → retention stamp
        true,
        Some(repo_ref()),
    ));
    let members = pending_members(
        &[s],
        KEY,
        alive,
        &terminating_media(),
        NamespaceDeletePolicy::Delete,
    );
    assert_eq!(members.len(), 1);
    assert!(!members[0].external, "retention prune is breaker-exempt");
}

#[test]
fn pending_candidate_namespaces_covers_would_flip_retain_cascade_members() {
    // The candidate set must include the namespace of a `policy-cascade` child
    // whose live-form plan is a RETAIN (dropped by the plan filter) — otherwise
    // its namespace's terminating-ness is never resolved and it can never flip
    // to a counted/fireable delete. A candidate needs only a deletionTimestamp +
    // finalizer + repo match + snapshot id, NOT a destructive plan.
    let mut cascade = member_fixture(
        "pc",
        true,
        true,
        Some(DeletionPolicy::Delete),
        false,
        false,
        true,
        Some(repo_ref()),
    );
    stamp_policy_cascade(&mut cascade);
    // A non-deleting CR is NOT a candidate (bounds the namespace reads).
    let live = member_fixture(
        "live",
        false,
        true,
        Some(DeletionPolicy::Delete),
        false,
        false,
        true,
        Some(repo_ref()),
    );
    let nss = pending_candidate_namespaces(&[Arc::new(cascade), Arc::new(live)], KEY);
    assert_eq!(nss, BTreeSet::from(["media".to_string()]));
}
