use super::*;

// --- deletion-path credential helpers ------------------------------------
//
// The per-CR `delete_projection_enabled` gate is retired with the per-CR delete
// Job (M5a): the per-repository batch delete runs at the repository's home
// namespace, where its canonical Secret already lives, so it NEVER projects
// (projection is hardcoded off). `stuck_finalizer_hint` survives — it enriches
// the batch path's credential-resolution error with the escape hatch.

fn projection(enabled: bool) -> kopiur_api::common::CredentialProjection {
    kopiur_api::common::CredentialProjection { enabled }
}

#[test]
fn stuck_finalizer_hint_names_the_escape_hatch_and_keeps_the_original_message() {
    // The shared creds messages cannot mention a Snapshot-only remedy, so the delete
    // path adds it. This is the ONLY way out when the repository owner revokes
    // `credentialProjection.allowed` — the live gate no pin can (or should) reopen.
    let msg = super::stuck_finalizer_hint(
        "credentials Secret `repo-pw` does not exist in namespace `team-a`.",
        "team-a",
        "nightly-1",
    );
    assert!(
        msg.starts_with("credentials Secret `repo-pw` does not exist in namespace `team-a`."),
        "the underlying cause must survive verbatim: {msg}"
    );
    assert!(msg.contains(crate::consts::SKIP_SNAPSHOT_CLEANUP_ANNOTATION));
    assert!(msg.contains("team-a/nightly-1"));
    // The user must know the kopia snapshot survives the escape hatch.
    assert!(msg.contains("without deleting the kopia snapshot"));
}

/// A repository nobody can use as it is stored blocks the cleanup for as long as nobody
/// edits it, so these need the way out as well. Their cause stays typed.
#[test]
fn an_unusable_repository_carries_the_stuck_finalizer_hint_too() {
    use crate::error::Error;
    use kopiur_api::RouteError;
    let parked: kopiur_api::ValidationError =
        kopiur_api::error::ServerAccessError::UrlChangeNotAcknowledged {
            url: "https://kopia:51515".into(),
        }
        .into();
    let missing = RouteError::MissingEncryption { backend: "S3" };
    for cause in [
        Error::Route(missing),
        Error::RepositoryParked(parked.clone()),
        Error::ServerRepositoryRefused(parked),
    ] {
        let (class, text) = (cause.class(), cause.to_string());
        let reason = cause.repository_unusable().expect("unusable").0;
        let hinted = super::hint_deletion_blocker(cause, "team-a", "nightly-1");
        let message = hinted.to_string();
        assert!(message.starts_with(&text), "{message}");
        for part in [
            crate::consts::SKIP_SNAPSHOT_CLEANUP_ANNOTATION,
            "team-a/nightly-1",
        ] {
            assert!(message.contains(part), "{part}: {message}");
        }
        assert_eq!(hinted.class(), class);
        let condition = hinted.repository_unusable().expect("still unusable");
        assert_eq!(condition, (reason, message.clone()));
        let event = crate::io::reconcile_failure_event(&hinted, 0);
        assert!(
            event
                .note
                .contains(crate::consts::SKIP_SNAPSHOT_CLEANUP_ANNOTATION)
        );
    }
}

#[test]
fn deletion_blockers_carry_the_stuck_finalizer_hint_including_a_missing_ca_bundle() {
    use crate::error::Error;
    // Regression: deleting the `tls.caBundleRef` ConfigMap during namespace
    // teardown used to surface as a bare `missing CA bundle` error while the
    // finalizer silently held the Snapshot terminating forever. The deletion
    // path must enrich it with the escape hatch exactly like the deleted
    // credential Secret (#255) — variant (and retry class) preserved.
    let ca = super::hint_deletion_blocker(
        Error::MissingCaBundle("tls.caBundleRef ConfigMap team-a/private-ca not found".into()),
        "team-a",
        "nightly-1",
    );
    match &ca {
        Error::MissingCaBundle(msg) => {
            assert!(
                msg.starts_with("tls.caBundleRef ConfigMap team-a/private-ca"),
                "{msg}"
            );
            assert!(
                msg.contains(crate::consts::SKIP_SNAPSHOT_CLEANUP_ANNOTATION),
                "{msg}"
            );
            assert!(msg.contains("team-a/nightly-1"), "{msg}");
        }
        other => panic!("variant must be preserved, got {other:?}"),
    }
    assert_eq!(ca.class(), crate::error::ErrorClass::Transient);

    // The original #255 shape still maps.
    let dep = super::hint_deletion_blocker(
        Error::MissingDependency("credentials Secret `repo-pw` missing".into()),
        "team-a",
        "nightly-1",
    );
    match &dep {
        Error::MissingDependency(msg) => {
            assert!(
                msg.contains(crate::consts::SKIP_SNAPSHOT_CLEANUP_ANNOTATION),
                "{msg}"
            );
        }
        other => panic!("variant must be preserved, got {other:?}"),
    }

    // Anything else passes through untouched — the hint is only for the two
    // deletable-dependency shapes.
    let other = super::hint_deletion_blocker(Error::Validation("bad".into()), "team-a", "n");
    match other {
        Error::Validation(msg) => assert_eq!(msg, "bad"),
        other => panic!("must pass through, got {other:?}"),
    }
}

#[test]
fn projection_to_pin_records_an_absent_opt_in_as_an_explicit_off() {
    // `None` on the pin means "this Snapshot predates the pin", which the delete path
    // resolves by falling back to the live recipe. A recipe that simply never opted in
    // must therefore pin `enabled: false` rather than `None` — otherwise the backfill
    // guard never goes false and re-reads the recipe on every steady-state pass.
    let mut policy = sample_policy();
    policy.spec.credential_projection = None;
    assert_eq!(super::plan::projection_to_pin(&policy), projection(false));
    policy.spec.credential_projection = Some(projection(true));
    assert_eq!(super::plan::projection_to_pin(&policy), projection(true));
}

// --- repository-ref backfill (mass-deletion breaker per-repo counting) ----

/// A produced `Snapshot` (has `policyRef`), optionally already carrying a
/// `status.resolved.repository` pin.
fn backup_with_policy_ref(pinned_repo: Option<kopiur_api::common::RepositoryRef>) -> Snapshot {
    let mut backup = Snapshot::new(
        "b1",
        kopiur_api::snapshot::SnapshotSpec {
            repository: None,
            source: None,
            policy_ref: Some(kopiur_api::common::PolicyRef {
                name: "pg".into(),
                namespace: None,
            }),
            tags: None,
            failure_policy: None,
            deletion_policy: None,
            on_schedule_delete: None,
            pin: false,
            mover: None,
            description: None,
        },
    );
    if let Some(repository) = pinned_repo {
        backup.status = Some(kopiur_api::snapshot::SnapshotStatus {
            resolved: Some(kopiur_api::snapshot::ResolvedSnapshot {
                repository: Some(repository),
                ..Default::default()
            }),
            ..Default::default()
        });
    }
    backup
}

#[test]
fn needs_repository_backfill_when_pin_absent_but_recipe_reachable() {
    use kopiur_api::common::{RepositoryKind, RepositoryRef};

    assert!(super::plan::needs_repository_backfill(
        &backup_with_policy_ref(None)
    ));
    let already_pinned = backup_with_policy_ref(Some(RepositoryRef {
        kind: RepositoryKind::Repository,
        name: "r".into(),
        namespace: Some("ns".into()),
    }));
    assert!(!super::plan::needs_repository_backfill(&already_pinned));
}

#[test]
fn needs_repository_backfill_is_false_without_a_policy_ref() {
    // Discovered/manual Snapshots have no recipe to pin from; they stay in the
    // conservative unpinned bucket forever, by design — not a bug.
    assert!(!super::plan::needs_repository_backfill(&dummy_backup()));
}

#[test]
fn backfill_patch_body_is_none_when_neither_pin_needs_backfilling() {
    let policy = sample_policy();
    let repo_ref = kopiur_api::single_repository_ref(&policy.spec).unwrap();
    assert_eq!(
        super::plan::backfill_patch_body(&policy, "ns", false, false, Some(repo_ref)),
        None
    );
}

#[test]
fn backfill_patch_body_includes_only_the_keys_that_need_backfilling() {
    let policy = sample_policy();
    let repo_ref = kopiur_api::single_repository_ref(&policy.spec).unwrap();

    // Only the repository pin needs backfilling: the body carries just that key.
    let repo_only = super::plan::backfill_patch_body(&policy, "ns", false, true, Some(repo_ref))
        .expect("repository backfill needed");
    let resolved = repo_only["resolved"].as_object().expect("object");
    assert!(!resolved.contains_key("credentialProjection"));
    assert_eq!(resolved["repository"]["name"], "r");
    // The pinned ref carries the fallback namespace ("ns") since the recipe's
    // own repository ref and metadata both leave the namespace unset.
    assert_eq!(resolved["repository"]["namespace"], "ns");

    // Only the projection pin needs backfilling: the body carries just that key.
    let projection_only =
        super::plan::backfill_patch_body(&policy, "ns", true, false, Some(repo_ref))
            .expect("projection backfill needed");
    let resolved = projection_only["resolved"].as_object().expect("object");
    assert!(!resolved.contains_key("repository"));
    assert_eq!(resolved["credentialProjection"]["enabled"], false);

    // Both needed: both keys present.
    let both = super::plan::backfill_patch_body(&policy, "ns", true, true, Some(repo_ref))
        .expect("both needed");
    let resolved = both["resolved"].as_object().expect("object");
    assert!(resolved.contains_key("credentialProjection"));
    assert!(resolved.contains_key("repository"));
}

#[test]
fn backfill_patch_body_skips_the_repository_when_it_is_unknowable() {
    // A pre-feature (unpinned) child of a now-multi-repo policy: the effective
    // repository is unknowable (`effective_repository_ref` refuses), so the
    // caller passes `None` — the repository half must be SKIPPED (never
    // guessed), while the projection half still backfills.
    let policy = sample_policy();
    assert_eq!(
        super::plan::backfill_patch_body(&policy, "ns", false, true, None),
        None,
        "repository-only backfill with an unknowable repo must be a no-op"
    );
    let projection_only = super::plan::backfill_patch_body(&policy, "ns", true, true, None)
        .expect("projection backfill still applies");
    let resolved = projection_only["resolved"].as_object().expect("object");
    assert!(resolved.contains_key("credentialProjection"));
    assert!(
        !resolved.contains_key("repository"),
        "an unknowable repository must never be guessed into the pin"
    );
}
