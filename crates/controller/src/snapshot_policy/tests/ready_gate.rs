use super::*;

// --- M10: the RepositoriesReady gate conditions ------------------------

/// #708: a stored policy whose legacy `extraArgs` carries a refused flag keeps
/// running and says so; clearing the list clears the condition; a policy that
/// was never flagged never grows it.
#[test]
fn kopia_args_state_flags_refused_legacy_extra_args_and_clears() {
    let mut spec: kopiur_api::SnapshotPolicySpec = serde_json::from_value(serde_json::json!({
        "repository": { "kind": "Repository", "name": "r" },
        "sources": [ { "pvc": { "name": "data" } } ],
        "extraArgs": ["--keep-latest=3", "--one-file-system=true"]
    }))
    .expect("spec");
    let (refused, msg) = kopia_args_state(&spec, &[]).expect("flagged");
    assert!(refused);
    assert!(msg.contains("--keep-latest=3"), "{msg}");
    assert!(msg.contains("spec.retention"), "{msg}");
    assert!(!msg.contains("one-file-system"), "{msg}");

    let flagged = io::upsert_condition(
        &[],
        crate::consts::UNSUPPORTED_KOPIA_ARGS_CONDITION,
        true,
        crate::consts::UNSUPPORTED_KOPIA_ARGS_REASON,
        &msg,
        Some(1),
    );
    spec.extra_args = vec!["--one-file-system=true".into()];
    let (refused, _) = kopia_args_state(&spec, &flagged).expect("clears");
    assert!(!refused);
    assert_eq!(
        kopia_args_state(&spec, &[]),
        None,
        "never grows when healthy"
    );
}

#[test]
fn policy_ready_conditions_write_and_clear_the_registered_gate() {
    use kopiur_api::gates::POLICY_REPOSITORY_NOT_READY_GATE;
    let generation = Some(3);
    // Not ready: the gate is written FROM the registry row (blocked
    // polarity False, reason RepositoryNotReady) and Ready=False/
    // Reconciling=True carry the same reason — one truth.
    let held = HeldRepositories {
        not_ready: vec!["Repository/apps/repo-b".to_string()],
        ..HeldRepositories::default()
    };
    let msg = policy_repo_gate_message(&held);
    let blocked = policy_ready_conditions(
        &[],
        generation,
        false,
        held.ready_reason(),
        &msg,
        &reconciled_runs(),
    );
    let gate = blocked
        .iter()
        .find(|c| c.type_ == crate::consts::REPOSITORIES_READY_CONDITION)
        .expect("gate condition written");
    assert!(POLICY_REPOSITORY_NOT_READY_GATE.matches(&gate.type_, &gate.status, &gate.reason));
    assert!(gate.message.contains("Repository/apps/repo-b"));
    let ready_cond = blocked
        .iter()
        .find(|c| c.type_ == crate::consts::READY_CONDITION)
        .unwrap();
    assert_eq!(ready_cond.status, "False");
    assert_eq!(
        ready_cond.reason,
        crate::consts::REPOSITORY_NOT_READY_REASON
    );

    // Recovery: the gate self-clears to True (because it exists) and Ready
    // returns.
    let healed = policy_ready_conditions(&blocked, generation, true, "", "", &reconciled_runs());
    let gate = healed
        .iter()
        .find(|c| c.type_ == crate::consts::REPOSITORIES_READY_CONDITION)
        .expect("gate cleared, not dropped");
    assert_eq!(gate.status, "True");
    assert!(
        !POLICY_REPOSITORY_NOT_READY_GATE.trips(&gate.type_, &gate.status),
        "a cleared gate must not read as blocked"
    );

    // A never-gated policy never grows the condition: the healthy
    // single-repo status wire stays byte-identical.
    let never_gated = policy_ready_conditions(&[], generation, true, "", "", &reconciled_runs());
    assert!(
        !never_gated
            .iter()
            .any(|c| c.type_ == crate::consts::REPOSITORIES_READY_CONDITION),
        "healthy-always policies must not grow the gate condition"
    );
}

// --- #689: a suspended repository leaves the policy's ready subset -------

#[test]
fn held_repositories_split_not_ready_from_suspended() {
    use crate::io::RepositoryAvailability as A;
    let mut held = HeldRepositories::default();
    assert!(held.record(A::Available, "Repository/apps/a".into()));
    assert!(held.is_empty());
    assert!(!held.record(A::Suspended, "ClusterRepository/shared".into()));
    assert!(!held.is_empty());
    // Only suspended repositories held: a pause, not a fault.
    assert_eq!(
        held.ready_reason(),
        crate::consts::REPOSITORY_SUSPENDED_REASON
    );
    let msg = policy_repo_gate_message(&held);
    assert!(msg.contains("suspended"), "{msg}");
    assert!(msg.contains("ClusterRepository/shared"), "{msg}");
    assert!(msg.contains("spec.suspend: false"), "{msg}");
    assert!(!msg.contains("not Ready"), "{msg}");
    // Any not-Ready repository keeps the fault reason.
    assert!(!held.record(A::NotReady, "Repository/apps/b".into()));
    assert_eq!(
        held.ready_reason(),
        crate::consts::REPOSITORY_NOT_READY_REASON
    );
    let msg = policy_repo_gate_message(&held);
    assert!(msg.contains("not Ready: Repository/apps/b"), "{msg}");
    assert!(
        msg.contains("suspended (spec.suspend: true): ClusterRepository/shared"),
        "{msg}"
    );
    // The registered gate is still the one written, whichever the cause.
    let conds = policy_ready_conditions(
        &[],
        Some(1),
        false,
        held.ready_reason(),
        &msg,
        &reconciled_runs(),
    );
    let gate = conds
        .iter()
        .find(|c| c.type_ == crate::consts::REPOSITORIES_READY_CONDITION)
        .expect("gate written");
    assert!(kopiur_api::gates::POLICY_REPOSITORY_NOT_READY_GATE.matches(
        &gate.type_,
        &gate.status,
        &gate.reason
    ));
}
