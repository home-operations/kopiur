use super::*;

#[test]
fn renders_lead_only() {
    assert_eq!(
        Diagnostic::new("source PVC data/db does not exist").to_string(),
        "source PVC data/db does not exist"
    );
}

#[test]
fn renders_lead_why_fix_in_order() {
    let msg = Diagnostic::new("the storage backend denied access")
        .because("the credentials Secret may lack permission, or the bucket does not exist")
        .fix("verify the credentials Secret and that the bucket exists")
        .to_string();
    assert_eq!(
        msg,
        "the storage backend denied access — the credentials Secret may lack permission, \
             or the bucket does not exist. Fix: verify the credentials Secret and that the \
             bucket exists"
    );
    // The lead — the specific problem — is first, so it survives truncation.
    assert!(msg.starts_with("the storage backend denied access"));
}

#[test]
fn fix_without_because() {
    assert_eq!(
        Diagnostic::new("a repository lock is held by another writer")
            .fix("it usually clears on its own; retry")
            .to_string(),
        "a repository lock is held by another writer. Fix: it usually clears on its own; retry"
    );
}

#[test]
fn trims_trailing_punctuation_so_connectors_do_not_double() {
    // Callers may pass clauses with their own trailing period; the renderer
    // must not produce `foo. — bar` or `bar.. Fix:`.
    let msg = Diagnostic::new("the mover pod is stuck.")
        .because("the securityContext is invalid for the namespace's Pod Security policy.")
        .fix("fix mover.securityContext, then re-run.")
        .to_string();
    assert_eq!(
        msg,
        "the mover pod is stuck — the securityContext is invalid for the namespace's Pod \
             Security policy. Fix: fix mover.securityContext, then re-run"
    );
    assert!(!msg.contains(". —"));
    assert!(!msg.contains(".."));
}

#[test]
fn empty_optional_clauses_are_dropped() {
    assert_eq!(
        Diagnostic::new("nothing to do")
            .because("   ")
            .fix("")
            .to_string(),
        "nothing to do"
    );
}

#[test]
fn accepts_static_and_owned() {
    let name = "db";
    let _owned = Diagnostic::new(format!("source PVC {name} missing"));
    let _static = Diagnostic::new("source PVC missing");
}

#[test]
fn diagnostic_output_is_well_formed() {
    let msg = Diagnostic::new("the repository backend is unreachable")
        .because("the endpoint did not answer within the connect deadline")
        .fix("check the endpoint/network and retry")
        .to_string();
    assert_eq!(message_shape_issue(&msg), None, "{msg}");
}

#[test]
fn shape_checker_flags_empty() {
    assert!(message_shape_issue("").is_some());
    assert!(message_shape_issue("   ").is_some());
}

#[test]
fn shape_checker_flags_doubled_space_and_gap() {
    assert!(message_shape_issue("two  spaces").is_some());
    assert!(message_shape_issue("a gap . . here").is_some());
}

#[test]
fn shape_checker_flags_generic_filler_lead() {
    assert!(message_shape_issue("error: something went wrong").is_some());
    assert!(message_shape_issue("failed: could not connect").is_some());
    assert!(message_shape_issue("an error occurred while reconciling").is_some());
    // A specific lead that merely contains those words later is fine.
    assert_eq!(
        message_shape_issue("spec.retention keeps nothing; every keep* bucket is 0"),
        None
    );
    // The InvalidFieldValue prefix names the field, so it is specific enough.
    assert_eq!(
        message_shape_issue("invalid value for spec.sources[0].nfs.path: must be absolute"),
        None
    );
}

#[test]
fn shape_checker_flags_volatile_temp_fragments() {
    assert!(
        message_shape_issue("unable to create /repo/.shards.tmp.9f3ac1: permission denied")
            .is_some()
    );
    assert!(message_shape_issue("wrote /cache/.tmp.a1b2 then failed").is_some());
    // A plain path with no hex temp suffix is fine.
    assert_eq!(
        message_shape_issue("repository path /repo is not writable by the operator's UID"),
        None
    );
}

#[test]
fn shape_checker_flags_rambles() {
    let ramble = "x".repeat(950);
    assert!(message_shape_issue(&ramble).is_some());
}

#[test]
fn shape_checker_passes_representative_real_messages() {
    // A sample of the existing house-style strings must pass unchanged — the
    // checker enforces the failure modes we remove, not stylistic taste.
    let samples = [
        "repository.namespace must not be set when repository.kind is ClusterRepository \
             (got \"prod\"). Fix: remove repository.namespace",
        "the storage backend denied access; check the credentials Secret and that the \
             bucket/container/path exists and is reachable",
        "spec.server.auth.insecure requires acknowledgeInsecure: true — a no-auth kopia \
             server exposes full read/write/delete of every backup with no login",
        "invalid value for spec.sync.parallel: must be >= 1 (got 0)",
    ];
    for s in samples {
        assert_eq!(message_shape_issue(s), None, "unexpected issue for: {s}");
    }
}
