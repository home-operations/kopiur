use super::*;

// --- projection_decision: the §8 fail-closed authorization gate ----------

#[test]
fn projection_allowed_only_when_consumer_and_owner_both_agree() {
    assert_eq!(projection_decision(true, true), ProjectionDecision::Project);
}

#[test]
fn projection_denied_when_owner_disallows_even_if_consumer_enabled() {
    // The headline §8 fix: a tenant opting in cannot copy the shared repo password
    // unless the ClusterRepository owner allows it.
    assert_eq!(
        projection_decision(true, false),
        ProjectionDecision::Deny(ProjectionDenyReason::OwnerNotAllowed)
    );
}

#[test]
fn projection_denied_when_consumer_not_opted_in() {
    assert_eq!(
        projection_decision(false, true),
        ProjectionDecision::Deny(ProjectionDenyReason::ConsumerNotOptedIn)
    );
    assert_eq!(
        projection_decision(false, false),
        ProjectionDecision::Deny(ProjectionDenyReason::ConsumerNotOptedIn)
    );
}

#[test]
fn projection_denied_message_names_the_owner_gate_and_both_fixes() {
    let msg = projection_denied_message("repo-pw", "kopiur-system", "team-a", &ctx());
    assert!(msg.contains("owner has not allowed"), "{msg}");
    assert!(msg.contains("credentialProjection.allowed: true"), "{msg}");
    assert!(msg.contains("`repo-pw`"), "{msg}");
    assert!(msg.contains("from `kopiur-system`"), "{msg}");
    assert!(msg.contains("mover namespace `team-a`"), "{msg}");
    // The other way out: stop asking for the copy and place the Secret.
    assert!(
        msg.contains("turn `spec.credentialProjection.enabled` off"),
        "{msg}"
    );
    assert!(
        msg.contains("create the Secret in the mover namespace yourself"),
        "{msg}"
    );
}

#[test]
fn creds_prefix_names_are_stable_and_kind_distinct() {
    // Stable: constructors take only the CR name — no slot, mode, or
    // timestamp can reach the Secret name, so recurring runs converge on
    // one object per (CR, idx) instead of accumulating (#231).
    let all = [
        CredsPrefix::snapshot_backup("app").secret_name(0),
        CredsPrefix::restore("app").secret_name(0),
        CredsPrefix::snapshot_pin("app").secret_name(0),
        CredsPrefix::snapshot_delete_batch("app-batch").secret_name(0),
        CredsPrefix::maintenance("app").secret_name(0),
        CredsPrefix::verification("app").secret_name(0),
        CredsPrefix::replication("app").secret_name(0),
        CredsPrefix::bootstrap("app").secret_name(0),
        CredsPrefix::snapshot_replication_src("app").secret_name(0),
        CredsPrefix::snapshot_replication_dst("app").secret_name(0),
    ];
    for (i, a) in all.iter().enumerate() {
        for b in &all[i + 1..] {
            assert_ne!(a, b, "kind slugs must be pairwise distinct");
        }
    }
    // The common backup path keeps its pre-fix on-cluster name.
    assert_eq!(
        CredsPrefix::snapshot_backup("app").secret_name(0),
        "app-creds-0"
    );
    assert_eq!(
        CredsPrefix::maintenance("app").secret_name(0),
        "app-maint-creds-0"
    );
    assert_eq!(
        CredsPrefix::verification("nightly").secret_name(1),
        "nightly-vfy-creds-1"
    );
    assert_eq!(
        CredsPrefix::restore("app").secret_name(0),
        "app-restore-creds-0"
    );
    // The two snapshot-replication sides must never share a copy name.
    assert_eq!(
        CredsPrefix::snapshot_replication_src("offsite").secret_name(0),
        "offsite-srepl-src-creds-0"
    );
    assert_eq!(
        CredsPrefix::snapshot_replication_dst("offsite").secret_name(0),
        "offsite-srepl-dst-creds-0"
    );
}

#[test]
fn creds_prefix_caps_long_names_deterministically() {
    let long = "n".repeat(80);
    let a = CredsPrefix::maintenance(&long).secret_name(0);
    assert!(a.len() <= 63, "{} chars", a.len());
    assert_eq!(a, CredsPrefix::maintenance(&long).secret_name(0));
    assert_ne!(a, CredsPrefix::maintenance(&long).secret_name(1));
}
