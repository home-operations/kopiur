use super::*;

#[path = "capture_tests.rs"]
mod capture_tests;

use crate::consts::SKIP_SNAPSHOT_CLEANUP_ANNOTATION;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference;
use kopiur_api::common::NamespaceDeletePolicy;

#[test]
fn terminal_steady_requeue_is_bounded_reconcile_qps_relief() {
    // Issue #249: terminal Snapshots re-reconcile on this interval for their whole
    // retention window, so it must stay well above the old 600s (QPS relief) but
    // under an hour (a terminal CR still self-checks a couple of times per hour).
    let secs = TERMINAL_SNAPSHOT_STEADY_REQUEUE.as_secs();
    assert!(
        (30 * 60..=60 * 60).contains(&secs),
        "terminal requeue {secs}s must be 30–60 min (was 600s before #249)"
    );
}

fn ann(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

// --- §11 ReadOnly gate: ReadOnly refuses backups; restores allowed elsewhere ---

#[test]
fn readonly_repository_refuses_backup_writes() {
    use kopiur_api::common::RepositoryMode;
    // The pure gate the reconciler branches on.
    assert!(!RepositoryMode::ReadOnly.allows_writes());
    assert!(RepositoryMode::ReadWrite.allows_writes());
    // The refusal message names the repo, the mode, and how to fix.
    let msg = readonly_backup_message("nas");
    assert!(msg.contains("nas"));
    assert!(msg.contains("ReadOnly"));
    assert!(msg.contains("ReadWrite"));
}

// --- Readiness gate: a not-Ready repository holds the backup in Pending ---

#[test]
fn not_ready_repository_holds_backup_pending() {
    use crate::consts::REPOSITORY_NOT_READY_REASON;
    use kopiur_api::common::PhaseLabel;
    use kopiur_api::snapshot::SnapshotPhase;

    // Pending is Reconciling (not Stalled), so the backup resumes on reconnect.
    assert_eq!(
        snapshot_ready_outcome(&SnapshotPhase::Pending),
        io::ReadyOutcome::Reconciling
    );
    assert_eq!(SnapshotPhase::Pending.label(), "Pending");
    // The hold message names the repo; it's a wait, not a refusal.
    let msg = repository_not_ready_message("nas");
    assert!(msg.contains("nas"));
    assert!(msg.contains("Ready"));
    assert!(!msg.contains("refusing"));
    assert_eq!(REPOSITORY_NOT_READY_REASON, "RepositoryNotReady");
}

// --- §13(c) pin decision (pure: spec.pin vs observed → pin/unpin/noop) ---

#[test]
fn pin_decision_covers_every_case() {
    // Desired pinned, never reconciled → apply the pin.
    assert_eq!(pin_decision(true, None), PinAction::Pin);
    // Desired pinned, observed unpinned → apply.
    assert_eq!(pin_decision(true, Some(false)), PinAction::Pin);
    // Desired pinned, already pinned → no-op (never issue a redundant pin).
    assert_eq!(pin_decision(true, Some(true)), PinAction::NoOp);
    // Desired unpinned, currently pinned → remove.
    assert_eq!(pin_decision(false, Some(true)), PinAction::Unpin);
    // Desired unpinned, never pinned / observed unpinned → no-op.
    assert_eq!(pin_decision(false, None), PinAction::NoOp);
    assert_eq!(pin_decision(false, Some(false)), PinAction::NoOp);
}

// --- one-shot run decision: terminal phases never mint another mover Job ---
// Regression guard for the TTL-reap loop: every Snapshot in a live cluster
// re-ran its backup each `ttlSecondsAfterFinished` because the reconciler
// keyed "work is done" on the (self-reaping) Job's existence, not the phase.

#[test]
fn run_decision_covers_every_phase() {
    use kopiur_api::snapshot::SnapshotPhase;
    // Not started / in flight → drive the Job.
    assert_eq!(run_decision(None), RunDecision::Run);
    assert_eq!(
        run_decision(Some(&SnapshotPhase::Pending)),
        RunDecision::Run
    );
    assert_eq!(
        run_decision(Some(&SnapshotPhase::Running)),
        RunDecision::Run
    );
    // Succeeded → steady state (pin/staged only); NEVER a new mover Job.
    assert_eq!(
        run_decision(Some(&SnapshotPhase::Succeeded)),
        RunDecision::SucceededSteadyState
    );
    // Failed → terminal until the spec changes; no TTL-driven retry loop.
    assert_eq!(
        run_decision(Some(&SnapshotPhase::Failed)),
        RunDecision::TerminalFailed
    );
    // Phases owned by earlier gates → wait, don't act on a desynced view.
    assert_eq!(
        run_decision(Some(&SnapshotPhase::Deleting)),
        RunDecision::Wait
    );
    assert_eq!(
        run_decision(Some(&SnapshotPhase::Discovered)),
        RunDecision::Wait
    );
    // Unchanged → terminal steady state, same as Succeeded: the mover ran and
    // no further Job may launch. The two differ in what they OWN, which the
    // steady-state arm decides — not here. Crucially it must NOT be `Run`, or a
    // deduped Snapshot would mint a fresh mover Job on every reconcile.
    assert_eq!(
        run_decision(Some(&SnapshotPhase::Unchanged)),
        RunDecision::SucceededSteadyState
    );
    // A phase written by a NEWER operator: hold. Launching a Job could duplicate
    // work that phase already represents; calling it terminal would strand a run
    // this build simply cannot read.
    assert_eq!(
        run_decision(Some(&SnapshotPhase::Unknown("Quiescing".into()))),
        RunDecision::Wait
    );
}

#[test]
fn unchanged_is_ready_not_stalled() {
    use crate::io::ReadyOutcome;
    use crate::snapshot::plan::snapshot_ready_outcome;
    use kopiur_api::snapshot::SnapshotPhase;
    // The source IS protected — by the previous snapshot. Anything but Ready
    // would fail `kubectl wait --for=condition=Ready` and every Flux/Argo health
    // check on a perfectly healthy dedupe (#351).
    assert_eq!(
        snapshot_ready_outcome(&SnapshotPhase::Unchanged),
        ReadyOutcome::Ready
    );
}

#[test]
fn should_run_preflight_only_at_first_launch() {
    use kopiur_api::snapshot::SnapshotPhase;
    // First launch: gate runs.
    assert!(should_run_preflight(None));
    assert!(should_run_preflight(Some(&SnapshotPhase::Pending)));
    // A Running snapshot whose Job vanished resumes — preflight must NOT re-gate it.
    assert!(!should_run_preflight(Some(&SnapshotPhase::Running)));
    // Terminal/other phases never reach the gate, but be explicit.
    assert!(!should_run_preflight(Some(&SnapshotPhase::Succeeded)));
    assert!(!should_run_preflight(Some(&SnapshotPhase::Failed)));
    // Not knowably "at first launch": never re-open the gate on a phase this
    // build cannot place in the lifecycle.
    assert!(!should_run_preflight(Some(&SnapshotPhase::Unknown(
        "Quiescing".into()
    ))));
}

#[test]
fn preflight_expired_anchors_on_since_and_honors_indefinite() {
    use chrono::{DateTime, Duration as ChronoDuration};
    use std::time::Duration;
    let t0 = DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let since = t0.to_rfc3339();
    let timeout = Some(Duration::from_secs(600));
    // Not yet elapsed.
    assert!(!preflight_expired(
        Some(&since),
        timeout,
        t0 + ChronoDuration::seconds(300)
    ));
    // Exactly/over the deadline → expired.
    assert!(preflight_expired(
        Some(&since),
        timeout,
        t0 + ChronoDuration::seconds(600)
    ));
    assert!(preflight_expired(
        Some(&since),
        timeout,
        t0 + ChronoDuration::seconds(9000)
    ));
    // No anchor yet (failure just started) → never expired.
    assert!(!preflight_expired(
        None,
        timeout,
        t0 + ChronoDuration::seconds(9000)
    ));
    // Indefinite (timeout None, e.g. spec `timeout: 0`) → never expired.
    assert!(!preflight_expired(
        Some(&since),
        None,
        t0 + ChronoDuration::seconds(9_000_000)
    ));
}

// --- §2 phase → Ready mapping ---

#[test]
fn snapshot_ready_outcome_maps_every_phase() {
    use kopiur_api::snapshot::SnapshotPhase;
    assert_eq!(
        snapshot_ready_outcome(&SnapshotPhase::Succeeded),
        io::ReadyOutcome::Ready
    );
    assert_eq!(
        snapshot_ready_outcome(&SnapshotPhase::Discovered),
        io::ReadyOutcome::Ready
    );
    assert_eq!(
        snapshot_ready_outcome(&SnapshotPhase::Failed),
        io::ReadyOutcome::Stalled
    );
    for p in [
        SnapshotPhase::Pending,
        SnapshotPhase::Running,
        SnapshotPhase::Deleting,
        // Never Ready, never Stalled — `kubectl wait` keeps waiting.
        SnapshotPhase::Unknown("Quiescing".into()),
    ] {
        assert_eq!(snapshot_ready_outcome(&p), io::ReadyOutcome::Reconciling);
    }
}

#[test]
fn policy_args_for_threads_flattened_knobs() {
    // §13(b)/§13(f) end-to-end at the controller seam: the SnapshotPolicy policy
    // knobs become non-empty work-spec policy args.
    use kopiur_api::snapshot_policy::{Compression, ErrorHandling};
    let mut sp = sample_policy();
    sp.spec.compression = Some(Compression {
        compressor: Some("zstd".into()),
        never_compress: vec![],
    });
    sp.spec.error_handling = Some(ErrorHandling {
        ignore_file_errors: true,
        ..Default::default()
    });
    let p = policy_args_for(&sp);
    assert!(!p.is_empty());
    assert_eq!(p.compression.as_deref(), Some("zstd"));
    assert_eq!(p.ignore_file_errors, Some(true));
}

fn sample_policy() -> kopiur_api::SnapshotPolicy {
    kopiur_api::SnapshotPolicy::new(
        "pg",
        kopiur_api::SnapshotPolicySpec {
            repository: Some(kopiur_api::common::RepositoryRef {
                kind: Default::default(),
                name: "r".into(),
                namespace: None,
            }),
            repositories: vec![],
            identity: None,
            sources: vec![],
            copy_method: Default::default(),
            volume_snapshot_class_name: None,
            staging: None,
            group_by: None,
            retention: None,
            default_deletion_policy: None,
            compression: None,
            files: None,
            extra_args: vec![],
            kopia_args: None,
            error_handling: None,
            upload: None,
            verification: None,
            preflight: None,
            suspend: false,
            hooks: None,
            mover: None,
            credential_projection: None,
            deletion: None,
            adoption: None,
        },
    )
}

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

// backend_to_repository_connect's exhaustive every-variant test moved with
// the fn to `kopiur_mover::repo_meta`.

// --- build_backup_run: the source volume (PVC vs inline NFS) glue ----------

fn resolved_s3_repo() -> io::ResolvedRepository {
    use kopiur_api::backend::S3Backend;
    use kopiur_api::common::{Encryption, SecretKeyRef};
    io::ResolvedRepository {
        // An object-store repo so there is no repo volume to mount — isolates
        // the SOURCE-volume assertion.
        backend: Backend::S3(S3Backend {
            bucket: "b".into(),
            prefix: None,
            endpoint: None,
            region: None,
            auth: None,
            tls: None,
        }),
        encryption: Encryption {
            password_secret_ref: SecretKeyRef {
                name: "creds".into(),
                namespace: None,
                key: Some("KOPIA_PASSWORD".into()),
            },
        },
        kind: kopiur_api::common::RepositoryKind::Repository,
        repo_namespace: Some("media-ns".into()),
        mover_defaults: None,
        identity_defaults: None,
        schedule_defaults: None,
        on_namespace_delete: Default::default(),
        mode: Default::default(),
        credential_projection_allowed: false,
        owner_ref: Default::default(),
        deletion_protection: None,
        concurrency: None,
        execution: kopiur_api::ExecutionMode::InNamespace,
        mass_deletion_ack: None,
        catalog: None,
        ca_bundle_pem: None,
    }
}

fn config_with_source(name: &str, source: kopiur_api::snapshot_policy::Source) -> SnapshotPolicy {
    use kopiur_api::common::{RepositoryKind, RepositoryRef};
    use kopiur_api::snapshot_policy::SnapshotPolicySpec;
    SnapshotPolicy::new(
        name,
        SnapshotPolicySpec {
            repository: Some(RepositoryRef {
                kind: RepositoryKind::Repository,
                name: "repo".into(),
                namespace: None,
            }),
            repositories: vec![],
            identity: None,
            sources: vec![source],
            copy_method: Default::default(),
            volume_snapshot_class_name: None,
            staging: None,
            group_by: None,
            retention: None,
            default_deletion_policy: None,
            compression: None,
            files: None,
            extra_args: vec![],
            kopia_args: None,
            error_handling: None,
            upload: None,
            verification: None,
            preflight: None,
            suspend: false,
            hooks: None,
            mover: None,
            credential_projection: None,
            deletion: None,
            adoption: None,
        },
    )
}

fn dummy_backup() -> Snapshot {
    Snapshot::new(
        "b1",
        kopiur_api::snapshot::SnapshotSpec {
            repository: None,
            source: None,
            policy_ref: None,
            tags: None,
            failure_policy: None,
            deletion_policy: None,
            on_schedule_delete: None,
            pin: false,
            mover: None,
            description: None,
        },
    )
}

#[test]
fn build_backup_run_maps_nfs_source_to_inline_nfs_mount() {
    use crate::jobs::MountSource;
    use kopiur_api::backend::NfsVolume;
    use kopiur_api::snapshot_policy::Source;
    let cfg = config_with_source(
        "media",
        Source {
            pvc: None,
            pvc_selector: None,
            nfs: Some(NfsVolume {
                server: "expanse.internal".into(),
                path: "/mnt/eros/Media".into(),
            }),
            source_path_override: None,
            source_path_strategy: None,
            ..Default::default()
        },
    );
    let repo = resolved_s3_repo();
    let (ws, source_volume, repo_volume, _creds) =
        build_backup_run(&dummy_backup(), &cfg, &repo, "media-ns", "media").unwrap();

    // The NFS export becomes an inline-NFS source mount (read-only), mounted at
    // and snapshotted under the export path (no override → defaults to it).
    let src = source_volume.expect("an NFS source mount");
    assert_eq!(
        src.source,
        MountSource::Nfs {
            server: "expanse.internal".into(),
            path: "/mnt/eros/Media".into(),
        }
    );
    assert_eq!(src.mount_path, "/mnt/eros/Media");
    assert!(
        src.read_only,
        "a backup source is mounted read-only unless the recipe opts out"
    );
    // kopia records the export path as the snapshot source path.
    match ws.operation {
        Operation::Snapshot(op) => assert_eq!(op.source_path, "/mnt/eros/Media"),
        other => panic!("expected a Snapshot operation, got {other:?}"),
    }
    // Object-store repo → no repo volume to mount.
    assert!(repo_volume.is_none());
}

#[test]
fn build_backup_run_honors_source_path_override_for_nfs() {
    use kopiur_api::backend::NfsVolume;
    use kopiur_api::snapshot_policy::Source;
    let cfg = config_with_source(
        "media",
        Source {
            pvc: None,
            pvc_selector: None,
            nfs: Some(NfsVolume {
                server: "nas.lan".into(),
                path: "/export/media".into(),
            }),
            source_path_override: Some("/data".into()),
            source_path_strategy: None,
            ..Default::default()
        },
    );
    let repo = resolved_s3_repo();
    let (ws, source_volume, _repo, _creds) =
        build_backup_run(&dummy_backup(), &cfg, &repo, "ns", "media").unwrap();
    // The override drives both the mount path and the recorded source path.
    assert_eq!(source_volume.unwrap().mount_path, "/data");
    match ws.operation {
        Operation::Snapshot(op) => assert_eq!(op.source_path, "/data"),
        other => panic!("expected a Snapshot operation, got {other:?}"),
    }
}

/// A central mover pod holds the shared repository credentials, so a tenant's
/// `sourcePathOverride` must not choose where the volume is mounted in it. It
/// still chooses what kopia RECORDS: that travels in the identity, which a
/// central run leaves untouched.
#[test]
fn a_central_run_mounts_at_a_fixed_path_and_records_the_same_path_as_in_namespace() {
    use kopiur_api::snapshot_policy::{PvcSource, Source};
    let overridden = Source {
        pvc: Some(PvcSource {
            name: "app-data".into(),
        }),
        // Mounted here, the volume would cover the mover's own binaries.
        source_path_override: Some("/usr/local/bin".into()),
        ..Default::default()
    };
    let plain = Source {
        pvc: Some(PvcSource {
            name: "app-data".into(),
        }),
        ..Default::default()
    };
    for (source, recorded) in [(overridden, "/usr/local/bin"), (plain, "/pvc/app-data")] {
        let cfg = config_with_source("media", source);
        let repo = resolved_s3_repo();
        let (in_ns, in_ns_volume, ..) =
            build_backup_run(&dummy_backup(), &cfg, &repo, "ns", "media").unwrap();
        assert_eq!(in_ns_volume.unwrap().mount_path, recorded);
        assert_eq!(in_ns.identity.source_path, recorded);

        let (mut central, mut volume, ..) =
            build_backup_run(&dummy_backup(), &cfg, &repo, "ns", "media").unwrap();
        mount_source_centrally(&mut central, volume.as_mut());
        assert_eq!(volume.unwrap().mount_path, io::CENTRAL_SOURCE_MOUNT_PATH);
        match &central.operation {
            // kopia walks the directory the volume is mounted at...
            Operation::Snapshot(op) => assert_eq!(op.source_path, io::CENTRAL_SOURCE_MOUNT_PATH),
            other => panic!("expected a Snapshot operation, got {other:?}"),
        }
        // ...and records the snapshot under the same identity as in-namespace.
        assert_eq!(central.identity, in_ns.identity);
        assert_eq!(central.identity.source_path, recorded);
    }
}

#[test]
fn build_backup_run_honors_source_read_only_false() {
    // #254: kopia only reads the source, so read-only is the default — but the kubelet
    // skips its recursive fsGroup chgrp on a read-only mount, which makes a mover's
    // fsGroup/fsGroupChangePolicy silently inert. `readOnly: false` re-enables it.
    use crate::jobs::MountSource;
    use kopiur_api::snapshot_policy::{PvcSource, Source};
    let cfg = config_with_source(
        "data",
        Source {
            pvc: Some(PvcSource {
                name: "app-data".into(),
            }),
            read_only: Some(false),
            ..Default::default()
        },
    );
    let repo = resolved_s3_repo();
    let (_ws, source_volume, _repo, _creds) =
        build_backup_run(&dummy_backup(), &cfg, &repo, "ns", "data").unwrap();
    let src = source_volume.expect("a PVC source mount");
    assert_eq!(
        src.source,
        MountSource::Pvc {
            claim_name: "app-data".into()
        }
    );
    assert!(
        !src.read_only,
        "readOnly: false must reach the mount — one VolumeMountSpec.read_only drives BOTH \
         the PVC volume source's readOnly and the container volumeMount's readOnly, and \
         fsGroup needs both"
    );
}

#[test]
fn build_backup_run_defaults_an_unset_source_read_only_to_true() {
    // The CRD advertises `default: true` for sources[].readOnly. That schema default is
    // only honest because this resolver maps absent to exactly the same value — the
    // apiserver does not default a field whose parent object the user omitted.
    use kopiur_api::snapshot_policy::{PvcSource, Source};
    let cfg = config_with_source(
        "data",
        Source {
            pvc: Some(PvcSource {
                name: "app-data".into(),
            }),
            read_only: None,
            ..Default::default()
        },
    );
    let repo = resolved_s3_repo();
    let (_ws, source_volume, _repo, _creds) =
        build_backup_run(&dummy_backup(), &cfg, &repo, "ns", "data").unwrap();
    assert!(source_volume.expect("a PVC source mount").read_only);
}

#[test]
fn build_backup_run_remaps_nfs_pseudo_root_source_off_container_rootfs() {
    // Regression: an NFSv4 pseudo-root export (`path: "/"`) was mounted at
    // the container "/" — the mover pod then failed to start with
    // `error mounting ... to rootfs at "/": mountpoint ... is on the top of
    // rootfs`. The server-side export path stays "/", but the in-container
    // mount path (and kopia source path) must be a safe non-root path.
    use crate::jobs::MountSource;
    use kopiur_api::backend::NfsVolume;
    use kopiur_api::snapshot_policy::Source;
    let cfg = config_with_source(
        "media",
        Source {
            pvc: None,
            pvc_selector: None,
            nfs: Some(NfsVolume {
                server: "10.0.0.5".into(),
                path: "/".into(),
            }),
            source_path_override: None,
            source_path_strategy: None,
            ..Default::default()
        },
    );
    let repo = resolved_s3_repo();
    let (ws, source_volume, _repo, _creds) =
        build_backup_run(&dummy_backup(), &cfg, &repo, "ns", "media").unwrap();
    let src = source_volume.expect("an NFS source mount");
    // The NFS volume still exports the server-side pseudo-root.
    assert_eq!(
        src.source,
        MountSource::Nfs {
            server: "10.0.0.5".into(),
            path: "/".into(),
        }
    );
    // ...but it is NOT mounted at the container rootfs.
    assert_ne!(
        src.mount_path, "/",
        "must not mount over the container rootfs"
    );
    assert_eq!(src.mount_path, crate::consts::NFS_SOURCE_MOUNT_PATH);
    match ws.operation {
        Operation::Snapshot(op) => {
            assert_eq!(op.source_path, crate::consts::NFS_SOURCE_MOUNT_PATH)
        }
        other => panic!("expected a Snapshot operation, got {other:?}"),
    }
}

#[test]
fn build_backup_run_maps_pvc_source_to_pvc_mount() {
    use crate::jobs::MountSource;
    use kopiur_api::snapshot_policy::{PvcSource, Source};
    let cfg = config_with_source(
        "pg",
        Source {
            pvc: Some(PvcSource {
                name: "pg-data".into(),
            }),
            pvc_selector: None,
            nfs: None,
            source_path_override: None,
            source_path_strategy: None,
            ..Default::default()
        },
    );
    let repo = resolved_s3_repo();
    let (_ws, source_volume, _repo, _creds) =
        build_backup_run(&dummy_backup(), &cfg, &repo, "ns", "pg").unwrap();
    let src = source_volume.expect("a PVC source mount");
    assert_eq!(
        src.source,
        MountSource::Pvc {
            claim_name: "pg-data".into()
        }
    );
    assert_eq!(src.mount_path, "/pvc/pg-data");
}

#[test]
fn build_backup_run_renders_ns_dot_cluster_hostname_for_a_namespaced_repo_with_cluster_identity() {
    // M5: a namespaced Repository's `identityDefaults.cluster` now flows through
    // `io::ResolvedRepository` (previously always `None`) with ZERO further glue
    // changes — `resolve_identity_for`/`build_backup_run` were already kind-agnostic.
    use kopiur_api::common::IdentityDefaults;
    use kopiur_api::snapshot_policy::{PvcSource, Source};
    let mut repo = resolved_s3_repo();
    repo.identity_defaults = Some(IdentityDefaults {
        cluster: Some("east".into()),
        hostname_expr: None,
        username_expr: None,
    });
    let cfg = config_with_source(
        "pg",
        Source {
            pvc: Some(PvcSource {
                name: "pg-data".into(),
            }),
            pvc_selector: None,
            nfs: None,
            source_path_override: None,
            source_path_strategy: None,
            ..Default::default()
        },
    );
    let (ws, ..) = build_backup_run(&dummy_backup(), &cfg, &repo, "billing", "pg").unwrap();
    assert_eq!(ws.identity.hostname, "billing.east");
}

#[test]
fn build_backup_run_maps_snapshot_create_knobs_and_keeps_them_off_policy_args() {
    // M4 flag sweep (issue #216 category sweep): `failFast`/`limitMb` (the
    // recipe's `SnapshotPolicy.spec.{errorHandling,upload}`) and `description`
    // (this run's `Snapshot.spec`) all land on `SnapshotOp` — they are
    // `snapshot create` argv flags, not `policy set` knobs, so they must NOT
    // appear on `op.policy` (`PolicyArgsSpec`).
    use kopiur_api::snapshot_policy::{ErrorHandling, PvcSource, Source, Upload};
    let mut cfg = config_with_source(
        "pg",
        Source {
            pvc: Some(PvcSource {
                name: "pg-data".into(),
            }),
            pvc_selector: None,
            nfs: None,
            source_path_override: None,
            source_path_strategy: None,
            ..Default::default()
        },
    );
    cfg.spec.error_handling = Some(ErrorHandling {
        fail_fast: true,
        ..Default::default()
    });
    cfg.spec.upload = Some(Upload {
        limit_mb: Some(250),
        ..Default::default()
    });
    let mut backup = dummy_backup();
    backup.spec.description = Some("pre-upgrade snapshot".into());
    let repo = resolved_s3_repo();
    let (ws, _source_volume, _repo, _creds) =
        build_backup_run(&backup, &cfg, &repo, "ns", "pg").unwrap();
    let op = match &ws.operation {
        Operation::Snapshot(op) => op,
        other => panic!("expected a Snapshot op, got {}", other.kind_str()),
    };
    assert_eq!(op.fail_fast, Some(true));
    assert_eq!(op.upload_limit_mb, Some(250));
    assert_eq!(op.description.as_deref(), Some("pre-upgrade snapshot"));

    // The non-leak guard: `PolicyArgsSpec` structurally has no failFast/limitMb
    // fields, and this proves it at the JSON boundary too.
    let policy_json = serde_json::to_value(&op.policy).unwrap();
    assert!(policy_json.get("failFast").is_none());
    assert!(policy_json.get("limitMb").is_none());

    // Absent errorHandling/upload/description ⇒ None on SnapshotOp (kopia's
    // own defaults, today's argv).
    let (ws2, ..) = build_backup_run(
        &dummy_backup(),
        &config_with_source(
            "pg2",
            Source {
                pvc: Some(PvcSource {
                    name: "pg-data".into(),
                }),
                pvc_selector: None,
                nfs: None,
                source_path_override: None,
                source_path_strategy: None,
                ..Default::default()
            },
        ),
        &repo,
        "ns",
        "pg2",
    )
    .unwrap();
    match &ws2.operation {
        Operation::Snapshot(op2) => {
            assert_eq!(op2.fail_fast, None);
            assert_eq!(op2.upload_limit_mb, None);
            assert_eq!(op2.description, None);
        }
        other => panic!("expected a Snapshot op, got {}", other.kind_str()),
    }
}

#[test]
fn build_backup_run_rejects_a_source_with_neither_pvc_nor_nfs() {
    use kopiur_api::snapshot_policy::Source;
    // A genuinely empty source: admission rejects this, and the controller
    // defends against it rather than building a bogus Job.
    let cfg = config_with_source(
        "x",
        Source {
            pvc: None,
            pvc_selector: None,
            nfs: None,
            source_path_override: None,
            source_path_strategy: None,
            ..Default::default()
        },
    );
    let repo = resolved_s3_repo();
    assert!(build_backup_run(&dummy_backup(), &cfg, &repo, "ns", "x").is_err());
}

#[test]
fn an_unpinned_snapshot_against_a_selector_policy_names_the_fix_not_a_bug_report() {
    use kopiur_api::snapshot_policy::{PvcSelector, Source};
    // #346 as users actually hit it. The old code matched `(&source.pvc,
    // &source.nfs)`, so a pvcSelector fell into the `_` arm and produced
    // "invariant violated ... This is likely a bug in kopiur — please report
    // it". The previous version of THIS test asserted only `is_err()`, and its
    // comment claimed the webhook rejected selectors earlier, which was false —
    // `validate_source` accepted them. So the whole bug sat behind a green test.
    let cfg = config_with_source(
        "x",
        Source {
            pvc: None,
            pvc_selector: Some(PvcSelector {
                namespace_selector: None,
                label_selector: None,
            }),
            nfs: None,
            source_path_override: None,
            source_path_strategy: None,
            ..Default::default()
        },
    );
    let repo = resolved_s3_repo();
    let err = build_backup_run(&dummy_backup(), &cfg, &repo, "ns", "x")
        .expect_err("an unpinned Snapshot against a selector policy cannot run");
    let msg = err.to_string();
    assert!(
        !msg.contains("invariant violated"),
        "this is a user configuration problem, not a kopiur bug: {msg}"
    );
    assert!(msg.contains("pvcSelector"), "must name the cause: {msg}");
    assert!(msg.contains("snapshot now"), "must name the fix: {msg}");
}

#[test]
fn a_pinned_snapshot_against_a_selector_policy_builds_its_own_pvc_mount() {
    use kopiur_api::snapshot_policy::{PvcSelector, Source, SourcePathStrategy};
    // The other half: with `spec.source` naming the PVC, a selector policy
    // builds an ordinary single-PVC run — which is the whole design.
    let cfg = config_with_source(
        "x",
        Source {
            pvc: None,
            pvc_selector: Some(PvcSelector {
                namespace_selector: None,
                label_selector: None,
            }),
            nfs: None,
            source_path_override: None,
            source_path_strategy: Some(SourcePathStrategy::PvcNamespacedName),
            ..Default::default()
        },
    );
    let mut backup = dummy_backup();
    backup.spec.source = Some(kopiur_api::SnapshotSourceRef {
        source_index: 0,
        target: kopiur_api::SnapshotSourceTarget::Pvc(kopiur_api::PvcTargetRef {
            namespace: "web".into(),
            name: "assets".into(),
        }),
        group: None,
    });
    let repo = resolved_s3_repo();
    let (ws, mount, _repo_vol, _creds) =
        build_backup_run(&backup, &cfg, &repo, "ns", "x").expect("builds");
    let mount = mount.expect("a PVC source always mounts something");
    assert_eq!(mount.mount_path, "/pvc/web/assets");
    match &ws.operation {
        Operation::Snapshot(op) => assert_eq!(op.source_path, "/pvc/web/assets"),
        other => panic!("expected a Snapshot op, got {}", other.kind_str()),
    }
}

// --- matches_snapshot_identity: the resolve_succeeded_snapshot predicate ---
// (M0a: same path alone must never cross-match a different source's snapshot)

fn list_entry(
    id: &str,
    path: &str,
    user_name: &str,
    host: &str,
) -> kopiur_kopia::SnapshotListEntry {
    let now = chrono::Utc::now();
    kopiur_kopia::SnapshotListEntry {
        id: id.to_string(),
        source: kopiur_kopia::SnapshotSource {
            host: host.into(),
            user_name: user_name.into(),
            path: path.to_string(),
        },
        description: String::new(),
        start_time: now,
        end_time: now,
        stats: Default::default(),
        root_entry: None,
        retention_reason: vec![],
        tags: Default::default(),
        incomplete: None,
    }
}

fn identity_of(
    username: &str,
    hostname: &str,
    source_path: &str,
) -> kopiur_mover::workspec::ResolvedIdentity {
    kopiur_mover::workspec::ResolvedIdentity {
        username: username.into(),
        hostname: hostname.into(),
        source_path: source_path.into(),
    }
}

#[test]
fn matches_snapshot_identity_excludes_same_path_different_identity() {
    // The exact hazard this predicate exists to close: two sources (e.g.
    // different namespaces, or different clusters sharing a repository)
    // wrote to the SAME path. Path alone must not match.
    let identity = identity_of("app", "cluster-a", "/pvc/data");
    let entry = list_entry("theirs", "/pvc/data", "someone-else", "cluster-b");
    assert!(!matches_snapshot_identity(&entry, &identity));
}

#[test]
fn matches_snapshot_identity_accepts_same_path_same_identity() {
    let identity = identity_of("app", "cluster-a", "/pvc/data");
    let entry = list_entry("mine", "/pvc/data", "app", "cluster-a");
    assert!(matches_snapshot_identity(&entry, &identity));
}

#[test]
fn matches_snapshot_identity_excludes_different_path_same_identity() {
    // Identity alone isn't sufficient either — path still has to match.
    let identity = identity_of("app", "cluster-a", "/pvc/data");
    let entry = list_entry("elsewhere", "/pvc/other", "app", "cluster-a");
    assert!(!matches_snapshot_identity(&entry, &identity));
}

// --- plan_deletion: the mass-deletion-protection decision table (M2) ----
//
// Decision order under test (see `plan_deletion`'s doc comment for the full
// table): (1) skip-cleanup annotation, absolute; (2) namespace-terminating
// cascade; (3) schedule cascade guard; (4) operator prune; (5)/(6) external
// destructive/non-destructive with the mass-deletion breaker.

use kopiur_api::common::ScheduleDeletePolicy;
use kopiur_api::consts::PRUNED_BY_ANNOTATION;
use kopiur_api::snapshot::PrunedBy;

/// Base facts: external (live owner), live namespace, breaker allowed, policy
/// Delete. Each test overrides only the fields it's exercising — keeps every
/// call site legible, matching `DeletionFacts`'s own rationale.
fn base_facts(annotations: &BTreeMap<String, String>) -> DeletionFacts<'_> {
    DeletionFacts {
        policy: DeletionPolicy::Delete,
        annotations,
        owner: OwnerState::Alive,
        cascade: ScheduleDeletePolicy::Retain,
        ns_terminating: false,
        ns_policy: None,
        breaker: BreakerState::Allowed,
    }
}

/// Annotations carrying a `pruned-by: <kind>` stamp.
fn pruned(kind: PrunedBy) -> BTreeMap<String, String> {
    ann(&[(PRUNED_BY_ANNOTATION, kind.annotation_value())])
}

// -- ported: the pre-M2 plan_deletion(policy, annotations) tests ---------

#[test]
fn delete_policy_plans_snapshot_delete() {
    let a = BTreeMap::new();
    assert_eq!(
        plan_deletion(DeletionFacts {
            policy: DeletionPolicy::Delete,
            ..base_facts(&a)
        }),
        DeletionPlan::DeleteSnapshot
    );
}

#[test]
fn retain_policy_plans_retain() {
    let a = BTreeMap::new();
    assert_eq!(
        plan_deletion(DeletionFacts {
            policy: DeletionPolicy::Retain,
            ..base_facts(&a)
        }),
        DeletionPlan::RetainSnapshot
    );
}

#[test]
fn orphan_policy_plans_orphan() {
    let a = BTreeMap::new();
    assert_eq!(
        plan_deletion(DeletionFacts {
            policy: DeletionPolicy::Orphan,
            ..base_facts(&a)
        }),
        DeletionPlan::OrphanSnapshot
    );
}

#[test]
fn skip_annotation_overrides_delete_to_orphan() {
    // The repo-offline escape hatch: even Delete becomes Orphan so we never
    // contact a dead repository.
    let a = ann(&[(SKIP_SNAPSHOT_CLEANUP_ANNOTATION, "true")]);
    assert_eq!(
        plan_deletion(DeletionFacts {
            policy: DeletionPolicy::Delete,
            ..base_facts(&a)
        }),
        DeletionPlan::OrphanSnapshot
    );
}

#[test]
fn skip_annotation_overrides_every_policy() {
    let a = ann(&[(SKIP_SNAPSHOT_CLEANUP_ANNOTATION, "")]);
    for policy in [
        DeletionPolicy::Delete,
        DeletionPolicy::Retain,
        DeletionPolicy::Orphan,
    ] {
        assert_eq!(
            plan_deletion(DeletionFacts {
                policy,
                ..base_facts(&a)
            }),
            DeletionPlan::OrphanSnapshot,
            "{policy:?}"
        );
    }
}

#[test]
fn unrelated_annotations_do_not_trigger_skip() {
    let a = ann(&[("kopiur.home-operations.com/other", "x")]);
    assert_eq!(
        plan_deletion(DeletionFacts {
            policy: DeletionPolicy::Delete,
            ..base_facts(&a)
        }),
        DeletionPlan::DeleteSnapshot
    );
}

// -- ported: the pre-M2 namespace_delete_plan tests ----------------------

#[test]
fn non_terminating_namespace_keeps_the_per_snapshot_plan() {
    // A lone `kubectl delete snapshot` (namespace healthy) honors the
    // Snapshot's own plan regardless of the repository's onNamespaceDelete
    // policy (or whether it could even be resolved).
    let a = BTreeMap::new();
    for ns_policy in [
        None,
        Some(NamespaceDeletePolicy::Orphan),
        Some(NamespaceDeletePolicy::Delete),
    ] {
        for (policy, expected) in [
            (DeletionPolicy::Delete, DeletionPlan::DeleteSnapshot),
            (DeletionPolicy::Retain, DeletionPlan::RetainSnapshot),
            (DeletionPolicy::Orphan, DeletionPlan::OrphanSnapshot),
        ] {
            let plan = plan_deletion(DeletionFacts {
                policy,
                ns_terminating: false,
                ns_policy,
                ..base_facts(&a)
            });
            assert_eq!(plan, expected, "{policy:?}/{ns_policy:?}");
        }
    }
}

// -- named intent tests (approved semantics) -----------------------------

#[test]
fn external_owner_gone_delete_downgrades_to_cascade_guard_retain() {
    let a = BTreeMap::new();
    let plan = plan_deletion(DeletionFacts {
        owner: OwnerState::GoneOrReplaced,
        cascade: ScheduleDeletePolicy::Retain,
        ..base_facts(&a)
    });
    assert_eq!(plan, DeletionPlan::RetainSnapshotOnScheduleDelete);
}

#[test]
fn external_owner_exists_but_terminating_downgrades() {
    // Foreground-cascade: the schedule still exists (same uid) but is itself
    // terminating — GC hasn't reaped this Snapshot yet, but the schedule is
    // as good as gone.
    let owner_ref = schedule_owner_ref_fixture("sched-uid");
    let sched = schedule_fixture("sched-uid", true);
    let owner = owner_state_from(Some(&sched), &owner_ref);
    assert_eq!(owner, OwnerState::GoneOrReplaced);

    let a = BTreeMap::new();
    let plan = plan_deletion(DeletionFacts {
        owner,
        cascade: ScheduleDeletePolicy::Retain,
        ..base_facts(&a)
    });
    assert_eq!(plan, DeletionPlan::RetainSnapshotOnScheduleDelete);
}

#[test]
fn external_owner_uid_mismatch_downgrades() {
    // kro-style delete+recreate: a same-name schedule exists but with a
    // different uid, so the ownerRef points at a schedule that's really gone.
    let owner_ref = schedule_owner_ref_fixture("old-uid");
    let sched = schedule_fixture("new-uid", false);
    let owner = owner_state_from(Some(&sched), &owner_ref);
    assert_eq!(owner, OwnerState::GoneOrReplaced);

    let a = BTreeMap::new();
    let plan = plan_deletion(DeletionFacts {
        owner,
        cascade: ScheduleDeletePolicy::Retain,
        ..base_facts(&a)
    });
    assert_eq!(plan, DeletionPlan::RetainSnapshotOnScheduleDelete);
}

#[test]
fn cascade_delete_opt_in_still_deletes_when_owner_gone() {
    let a = BTreeMap::new();
    let allowed = plan_deletion(DeletionFacts {
        owner: OwnerState::GoneOrReplaced,
        cascade: ScheduleDeletePolicy::Delete,
        breaker: BreakerState::Allowed,
        ..base_facts(&a)
    });
    assert_eq!(allowed, DeletionPlan::DeleteSnapshot);

    // ...and still holdable: the opt-in cascade is still an external
    // deletion, so the breaker applies to it exactly as it would without the
    // cascade in play.
    let held = plan_deletion(DeletionFacts {
        owner: OwnerState::GoneOrReplaced,
        cascade: ScheduleDeletePolicy::Delete,
        breaker: BreakerState::Held,
        ..base_facts(&a)
    });
    assert_eq!(held, DeletionPlan::HoldSnapshotDeletion);
}

#[test]
fn single_external_delete_with_live_schedule_unchanged() {
    // Status quo: an Alive owner never puts the cascade guard in play, so a
    // lone external delete plans exactly as it did pre-M2.
    let a = BTreeMap::new();
    let plan = plan_deletion(DeletionFacts {
        owner: OwnerState::Alive,
        ..base_facts(&a)
    });
    assert_eq!(plan, DeletionPlan::DeleteSnapshot);
}

#[test]
fn operator_pruned_bypasses_guard_and_breaker() {
    for kind in [
        PrunedBy::Retention,
        PrunedBy::FailedHistory,
        PrunedBy::ReplicationRetention,
    ] {
        let a = pruned(kind);
        let plan = plan_deletion(DeletionFacts {
            owner: OwnerState::GoneOrReplaced, // would otherwise trigger the guard
            cascade: ScheduleDeletePolicy::Retain, // would otherwise downgrade
            breaker: BreakerState::Held,       // would otherwise hold
            ..base_facts(&a)
        });
        assert_eq!(plan, DeletionPlan::DeleteSnapshot, "{kind:?}");
    }
}

// -- plan_prune: the variant-aware (PrunedBy × DeletionPolicy) 5×3 matrix (M2) --

#[test]
fn plan_prune_matrix_covers_every_prunedby_x_policy_cell() {
    let cases = [
        (
            PrunedBy::Retention,
            DeletionPolicy::Delete,
            DeletionPlan::DeleteSnapshot,
        ),
        (
            PrunedBy::Retention,
            DeletionPolicy::Retain,
            DeletionPlan::RetainSnapshot,
        ),
        (
            PrunedBy::Retention,
            DeletionPolicy::Orphan,
            DeletionPlan::OrphanSnapshot,
        ),
        (
            PrunedBy::FailedHistory,
            DeletionPolicy::Delete,
            DeletionPlan::DeleteSnapshot,
        ),
        (
            PrunedBy::FailedHistory,
            DeletionPolicy::Retain,
            DeletionPlan::RetainSnapshot,
        ),
        (
            PrunedBy::FailedHistory,
            DeletionPolicy::Orphan,
            DeletionPlan::OrphanSnapshot,
        ),
        // The loud downgrade: a policy-cascade prune under an effective
        // `Delete` policy NEVER contacts the repository.
        (
            PrunedBy::PolicyCascade,
            DeletionPolicy::Delete,
            DeletionPlan::RetainSnapshotOnPolicyDelete,
        ),
        (
            PrunedBy::PolicyCascade,
            DeletionPolicy::Retain,
            DeletionPlan::RetainSnapshot,
        ),
        (
            PrunedBy::PolicyCascade,
            DeletionPolicy::Orphan,
            DeletionPlan::OrphanSnapshot,
        ),
        // A SnapshotReplication's own retention prune of its dest-side copies:
        // classifies OPERATOR exactly like Retention (bypasses guard+breaker).
        (
            PrunedBy::ReplicationRetention,
            DeletionPolicy::Delete,
            DeletionPlan::DeleteSnapshot,
        ),
        (
            PrunedBy::ReplicationRetention,
            DeletionPolicy::Retain,
            DeletionPlan::RetainSnapshot,
        ),
        (
            PrunedBy::ReplicationRetention,
            DeletionPolicy::Orphan,
            DeletionPlan::OrphanSnapshot,
        ),
        // `concurrencyPolicy: Replace` cancelling an in-flight run. The second
        // (quieter) downgrade: the victim is unfinished by construction and so
        // owns no kopia snapshot, and in the race where it committed one after
        // all we must NOT destroy it — the user asked to cancel a run in
        // progress, not to delete a backup that had just finished.
        (
            PrunedBy::ReplacedRun,
            DeletionPolicy::Delete,
            DeletionPlan::RetainSnapshot,
        ),
        (
            PrunedBy::ReplacedRun,
            DeletionPolicy::Retain,
            DeletionPlan::RetainSnapshot,
        ),
        (
            PrunedBy::ReplacedRun,
            DeletionPolicy::Orphan,
            DeletionPlan::OrphanSnapshot,
        ),
    ];
    // The matrix is total: every PrunedBy variant × every DeletionPolicy.
    assert_eq!(cases.len(), kopiur_api::snapshot::PrunedBy::ALL.len() * 3);
    for (kind, policy, expected) in cases {
        let a = pruned(kind);
        // Every operator prune bypasses BOTH the schedule cascade guard and
        // the breaker — set both to what would otherwise divert the
        // decision, so this test also proves the prune path short-circuits
        // them for every kind, not just Retention/FailedHistory.
        let plan = plan_deletion(DeletionFacts {
            policy,
            owner: OwnerState::GoneOrReplaced,
            cascade: ScheduleDeletePolicy::Retain,
            breaker: BreakerState::Held,
            ..base_facts(&a)
        });
        assert_eq!(plan, expected, "{kind:?}/{policy:?}");
    }
}

#[test]
fn policy_cascade_stamp_bypasses_schedule_cascade_guard_not_just_the_breaker() {
    // A composite of the two "bypass" mechanisms: a policy-cascade stamp
    // must resolve via the prune path (RetainSnapshotOnPolicyDelete), NOT
    // the schedule cascade guard, even when the owner is gone/replaced and
    // the schedule cascade is set to Retain (which would otherwise produce
    // the DIFFERENT plan RetainSnapshotOnScheduleDelete).
    let a = pruned(PrunedBy::PolicyCascade);
    let plan = plan_deletion(DeletionFacts {
        policy: DeletionPolicy::Delete,
        owner: OwnerState::GoneOrReplaced,
        cascade: ScheduleDeletePolicy::Retain,
        ..base_facts(&a)
    });
    assert_eq!(plan, DeletionPlan::RetainSnapshotOnPolicyDelete);
}

#[test]
fn skip_cleanup_annotation_wins_over_a_policy_cascade_stamp() {
    // Decision step 1 (skip-cleanup) is absolute — it wins even over an
    // operator prune stamp.
    let a = ann(&[
        (
            PRUNED_BY_ANNOTATION,
            PrunedBy::PolicyCascade.annotation_value(),
        ),
        (SKIP_SNAPSHOT_CLEANUP_ANNOTATION, "true"),
    ]);
    let plan = plan_deletion(DeletionFacts {
        policy: DeletionPolicy::Delete,
        ..base_facts(&a)
    });
    assert_eq!(plan, DeletionPlan::OrphanSnapshot);
}

#[test]
fn unknown_pruned_by_value_treated_external() {
    let a = ann(&[(PRUNED_BY_ANNOTATION, "garbage")]);
    let plan = plan_deletion(DeletionFacts {
        owner: OwnerState::GoneOrReplaced,
        cascade: ScheduleDeletePolicy::Retain,
        ..base_facts(&a)
    });
    // Unrecognized value parses to None => external => the cascade guard
    // applies exactly as if no pruned-by annotation were present at all.
    assert_eq!(plan, DeletionPlan::RetainSnapshotOnScheduleDelete);
}

#[test]
fn skip_cleanup_wins_even_over_held() {
    let a = ann(&[(SKIP_SNAPSHOT_CLEANUP_ANNOTATION, "true")]);
    let plan = plan_deletion(DeletionFacts {
        breaker: BreakerState::Held,
        ..base_facts(&a)
    });
    assert_eq!(plan, DeletionPlan::OrphanSnapshot);
}

#[test]
fn ns_terminating_default_orphan_beats_cascade_guard() {
    let a = BTreeMap::new();
    let plan = plan_deletion(DeletionFacts {
        owner: OwnerState::GoneOrReplaced, // would otherwise trigger the guard
        cascade: ScheduleDeletePolicy::Delete, // would otherwise cascade-delete
        ns_terminating: true,
        ns_policy: Some(NamespaceDeletePolicy::Orphan),
        ..base_facts(&a)
    });
    assert_eq!(plan, DeletionPlan::OrphanSnapshot);
}

#[test]
fn ns_terminating_unresolved_repo_orphans() {
    // Ports the pre-M2 fail-safe: when the repository can't be resolved while
    // the namespace terminates, the caller passes `ns_policy: None`, and that
    // must orphan regardless of the Snapshot's own policy.
    let a = BTreeMap::new();
    for policy in [
        DeletionPolicy::Delete,
        DeletionPolicy::Retain,
        DeletionPolicy::Orphan,
    ] {
        let plan = plan_deletion(DeletionFacts {
            policy,
            ns_terminating: true,
            ns_policy: None,
            ..base_facts(&a)
        });
        assert_eq!(plan, DeletionPlan::OrphanSnapshot, "{policy:?}");
    }
}

#[test]
fn ns_terminating_delete_optin_bypasses_guard_but_not_breaker() {
    let a = BTreeMap::new();
    // Guard bypassed: owner gone + cascade Retain would normally downgrade to
    // RetainSnapshotOnScheduleDelete, but ns_policy: Delete skips straight to
    // the breaker check instead.
    let allowed = plan_deletion(DeletionFacts {
        owner: OwnerState::GoneOrReplaced,
        cascade: ScheduleDeletePolicy::Retain,
        ns_terminating: true,
        ns_policy: Some(NamespaceDeletePolicy::Delete),
        breaker: BreakerState::Allowed,
        ..base_facts(&a)
    });
    assert_eq!(allowed, DeletionPlan::DeleteSnapshot);

    // Not the breaker: still holdable.
    let held = plan_deletion(DeletionFacts {
        owner: OwnerState::GoneOrReplaced,
        cascade: ScheduleDeletePolicy::Retain,
        ns_terminating: true,
        ns_policy: Some(NamespaceDeletePolicy::Delete),
        breaker: BreakerState::Held,
        ..base_facts(&a)
    });
    assert_eq!(held, DeletionPlan::HoldSnapshotDeletion);
}

#[test]
fn ns_terminating_delete_optin_overrides_policy_cascade_stamp() {
    // Failure-1 regression guard (PR #272): during namespace teardown the
    // SnapshotPolicy cleanup finalizer stamps its live children `pruned-by:
    // policy-cascade` (the default `onPolicyDelete: Retain`). That IMPLICIT stamp
    // must NOT override an EXPLICIT `onNamespaceDelete: Delete` opt-in — the
    // stamped child resolves as an ordinary external destructive deletion, so a
    // `deletionPolicy: Delete` snapshot IS reclaimed, not quietly retained. On
    // HEAD (before the fix) this returned RetainSnapshotOnPolicyDelete: the bug.
    let a = pruned(PrunedBy::PolicyCascade);
    let allowed = plan_deletion(DeletionFacts {
        ns_terminating: true,
        ns_policy: Some(NamespaceDeletePolicy::Delete),
        breaker: BreakerState::Allowed,
        ..base_facts(&a)
    });
    assert_eq!(allowed, DeletionPlan::DeleteSnapshot);

    // Still subject to the mass-deletion breaker, exactly like an unstamped
    // external delete under the same opt-in.
    let held = plan_deletion(DeletionFacts {
        ns_terminating: true,
        ns_policy: Some(NamespaceDeletePolicy::Delete),
        breaker: BreakerState::Held,
        ..base_facts(&a)
    });
    assert_eq!(held, DeletionPlan::HoldSnapshotDeletion);
}

#[test]
fn ns_terminating_policy_cascade_stays_nondestructive_under_default_ns_policy() {
    // The complement to the opt-in override: a `policy-cascade`-stamped child in
    // a terminating namespace under the DEFAULT ns policy (Orphan) or an
    // unresolved repository (None) stays non-destructive — the fix must not make
    // the default namespace-delete path start reclaiming data. Effective policy
    // is Delete (base_facts), so this proves the ns policy, not the stamp, wins.
    // (Passes on HEAD too — the ns-terminating Orphan/None arms short-circuit to
    // OrphanSnapshot before any prune check; this pins that invariant is kept.)
    let a = pruned(PrunedBy::PolicyCascade);
    for ns_policy in [None, Some(NamespaceDeletePolicy::Orphan)] {
        let plan = plan_deletion(DeletionFacts {
            ns_terminating: true,
            ns_policy,
            ..base_facts(&a)
        });
        assert_eq!(plan, DeletionPlan::OrphanSnapshot, "{ns_policy:?}");
    }
}

#[test]
fn ns_terminating_retention_prune_keeps_prune_semantics_never_held() {
    // A genuine OPERATOR prune (Retention/FailedHistory) in a terminating
    // namespace under `onNamespaceDelete: Delete` keeps its prune semantics: it
    // deletes on effective `Delete` and is NEVER held by the breaker, even with
    // the breaker tripping. `plan_ns_delete` routes it to `plan_prune`, not
    // `plan_external`, so the ns-teardown opt-in does not turn retention into a
    // breaker-gated mass deletion — retention must keep working during an
    // incident. This is the invariant the PolicyCascade fix must not disturb.
    for kind in [
        PrunedBy::Retention,
        PrunedBy::FailedHistory,
        PrunedBy::ReplicationRetention,
    ] {
        let a = pruned(kind);
        let plan = plan_deletion(DeletionFacts {
            ns_terminating: true,
            ns_policy: Some(NamespaceDeletePolicy::Delete),
            breaker: BreakerState::Held,
            ..base_facts(&a)
        });
        assert_eq!(plan, DeletionPlan::DeleteSnapshot, "{kind:?} never held");
    }
}

#[test]
fn breaker_never_holds_retain_or_orphan() {
    let a = BTreeMap::new();
    for policy in [DeletionPolicy::Retain, DeletionPolicy::Orphan] {
        let plan = plan_deletion(DeletionFacts {
            policy,
            breaker: BreakerState::Held,
            ..base_facts(&a)
        });
        assert_ne!(plan, DeletionPlan::HoldSnapshotDeletion, "{policy:?}");
    }
}

#[test]
fn orphaned_ownerref_children_get_their_own_policy() {
    // NoScheduleOwner: manual/discovered/`--cascade=orphan` children never
    // consult the cascade guard, whatever `cascade` happens to carry.
    let a = BTreeMap::new();
    for (policy, expected) in [
        (DeletionPolicy::Delete, DeletionPlan::DeleteSnapshot),
        (DeletionPolicy::Retain, DeletionPlan::RetainSnapshot),
        (DeletionPolicy::Orphan, DeletionPlan::OrphanSnapshot),
    ] {
        let plan = plan_deletion(DeletionFacts {
            policy,
            owner: OwnerState::NoScheduleOwner,
            cascade: ScheduleDeletePolicy::Retain,
            ..base_facts(&a)
        });
        assert_eq!(plan, expected, "{policy:?}");
    }
}

// -- Adopted origin: deletion planning (M5) -------------------------------
//
// `Origin::Adopted` rows run through `plan_deletion` exactly like a produced
// (Scheduled/Manual) row once `effective_deletion_policy` has resolved their
// policy — unlike Discovered, they are NOT forced to Retain. These lock that
// in end-to-end: `effective_deletion_policy(_, Some(Origin::Adopted))` feeding
// `plan_deletion`/`counts_toward_breaker`.

#[test]
fn adopted_external_delete_with_no_schedule_owner_deletes() {
    // Adopted rows are NOT forced-Retain like Discovered: an external delete
    // with no schedule owner and the breaker allowed deletes exactly like a
    // produced row's would.
    let a = BTreeMap::new();
    let policy = effective_deletion_policy(None, Some(Origin::Adopted));
    assert_eq!(policy, DeletionPolicy::Delete);
    let plan = plan_deletion(DeletionFacts {
        policy,
        owner: OwnerState::NoScheduleOwner,
        breaker: BreakerState::Allowed,
        ..base_facts(&a)
    });
    assert_eq!(plan, DeletionPlan::DeleteSnapshot);
}

#[test]
fn adopted_external_delete_counts_toward_and_is_held_by_the_breaker() {
    // Adopted external deletes count toward the per-repo mass-deletion breaker
    // exactly like produced ones — the breaker doesn't special-case origin.
    let a = BTreeMap::new();
    let policy = effective_deletion_policy(None, Some(Origin::Adopted));

    assert!(counts_toward_breaker(DeletionFacts {
        policy,
        owner: OwnerState::NoScheduleOwner,
        ..base_facts(&a)
    }));

    // Over threshold + unacked ⇒ held, never silently deleted.
    let plan = plan_deletion(DeletionFacts {
        policy,
        owner: OwnerState::NoScheduleOwner,
        breaker: BreakerState::Held,
        ..base_facts(&a)
    });
    assert_eq!(plan, DeletionPlan::HoldSnapshotDeletion);
}

#[test]
fn adopted_retention_prune_deletes_never_held() {
    // Retention is the whole point of adoption: an operator retention prune on
    // an adopted row deletes even with the breaker Held (operator prunes always
    // bypass the breaker, same as any produced row).
    let a = pruned(PrunedBy::Retention);
    let policy = effective_deletion_policy(Some(DeletionPolicy::Delete), Some(Origin::Adopted));
    let plan = plan_deletion(DeletionFacts {
        policy,
        owner: OwnerState::NoScheduleOwner,
        breaker: BreakerState::Held,
        ..base_facts(&a)
    });
    assert_eq!(plan, DeletionPlan::DeleteSnapshot);
}

#[test]
fn adopted_policy_cascade_prune_retains_kopia_data() {
    // A SnapshotPolicy-deletion cascade keeps kopia data even for an adopted
    // row: the loud downgrade (RetainSnapshotOnPolicyDelete) fires for Adopted
    // exactly as it does for a produced row under an effective Delete policy.
    let a = pruned(PrunedBy::PolicyCascade);
    let policy = effective_deletion_policy(None, Some(Origin::Adopted));
    let plan = plan_deletion(DeletionFacts {
        policy,
        ..base_facts(&a)
    });
    assert_eq!(plan, DeletionPlan::RetainSnapshotOnPolicyDelete);
}

// -- table test: every meaningful row of the decision matrix -------------

/// One row of the decision matrix: the facts that matter for that row plus
/// the expected [`DeletionPlan`]. `skip`/`pruned` build the annotations map;
/// everything else maps 1:1 onto [`DeletionFacts`].
struct Row {
    policy: DeletionPolicy,
    owner: OwnerState,
    cascade: ScheduleDeletePolicy,
    pruned: Option<PrunedBy>,
    skip: bool,
    ns_terminating: bool,
    ns_policy: Option<NamespaceDeletePolicy>,
    breaker: BreakerState,
    expected: DeletionPlan,
}

#[test]
fn plan_deletion_table_covers_every_meaningful_row() {
    use DeletionPlan::*;
    use DeletionPolicy as P;
    use NamespaceDeletePolicy as NDP;
    use OwnerState as O;
    use ScheduleDeletePolicy as SDP;

    let rows = [
        // -- namespace terminating, ns_policy unresolved (None): always Orphan,
        // whatever the per-CR policy.
        Row {
            policy: P::Delete,
            owner: O::Alive,
            cascade: SDP::Retain,
            pruned: None,
            skip: false,
            ns_terminating: true,
            ns_policy: None,
            breaker: BreakerState::Allowed,
            expected: OrphanSnapshot,
        },
        Row {
            policy: P::Retain,
            owner: O::Alive,
            cascade: SDP::Retain,
            pruned: None,
            skip: false,
            ns_terminating: true,
            ns_policy: None,
            breaker: BreakerState::Allowed,
            expected: OrphanSnapshot,
        },
        Row {
            policy: P::Orphan,
            owner: O::Alive,
            cascade: SDP::Retain,
            pruned: None,
            skip: false,
            ns_terminating: true,
            ns_policy: None,
            breaker: BreakerState::Allowed,
            expected: OrphanSnapshot,
        },
        // -- namespace terminating, ns_policy Orphan (default): always Orphan.
        Row {
            policy: P::Delete,
            owner: O::GoneOrReplaced,
            cascade: SDP::Delete,
            pruned: None,
            skip: false,
            ns_terminating: true,
            ns_policy: Some(NDP::Orphan),
            breaker: BreakerState::Allowed,
            expected: OrphanSnapshot,
        },
        // -- namespace terminating, ns_policy Delete (opt-in cascade): bypasses
        // the schedule cascade guard, but NOT the breaker/prune logic.
        Row {
            policy: P::Delete,
            owner: O::GoneOrReplaced,
            cascade: SDP::Retain,
            pruned: None,
            skip: false,
            ns_terminating: true,
            ns_policy: Some(NDP::Delete),
            breaker: BreakerState::Allowed,
            expected: DeleteSnapshot,
        },
        Row {
            policy: P::Delete,
            owner: O::GoneOrReplaced,
            cascade: SDP::Retain,
            pruned: None,
            skip: false,
            ns_terminating: true,
            ns_policy: Some(NDP::Delete),
            breaker: BreakerState::Held,
            expected: HoldSnapshotDeletion,
        },
        Row {
            policy: P::Delete,
            owner: O::GoneOrReplaced,
            cascade: SDP::Retain,
            pruned: Some(PrunedBy::Retention),
            skip: false,
            ns_terminating: true,
            ns_policy: Some(NDP::Delete),
            breaker: BreakerState::Held,
            expected: DeleteSnapshot,
        },
        Row {
            policy: P::Retain,
            owner: O::GoneOrReplaced,
            cascade: SDP::Retain,
            pruned: None,
            skip: false,
            ns_terminating: true,
            ns_policy: Some(NDP::Delete),
            breaker: BreakerState::Allowed,
            expected: RetainSnapshot,
        },
        Row {
            policy: P::Orphan,
            owner: O::GoneOrReplaced,
            cascade: SDP::Retain,
            pruned: None,
            skip: false,
            ns_terminating: true,
            ns_policy: Some(NDP::Delete),
            breaker: BreakerState::Allowed,
            expected: OrphanSnapshot,
        },
        // -- live namespace, owner gone/replaced, external (no prune): cascade
        // guard applies.
        Row {
            policy: P::Delete,
            owner: O::GoneOrReplaced,
            cascade: SDP::Retain,
            pruned: None,
            skip: false,
            ns_terminating: false,
            ns_policy: None,
            breaker: BreakerState::Allowed,
            expected: RetainSnapshotOnScheduleDelete,
        },
        Row {
            policy: P::Retain,
            owner: O::GoneOrReplaced,
            cascade: SDP::Retain,
            pruned: None,
            skip: false,
            ns_terminating: false,
            ns_policy: None,
            breaker: BreakerState::Allowed,
            expected: RetainSnapshot,
        },
        Row {
            policy: P::Orphan,
            owner: O::GoneOrReplaced,
            cascade: SDP::Retain,
            pruned: None,
            skip: false,
            ns_terminating: false,
            ns_policy: None,
            breaker: BreakerState::Allowed,
            expected: OrphanSnapshot,
        },
        Row {
            policy: P::Delete,
            owner: O::GoneOrReplaced,
            cascade: SDP::Delete,
            pruned: None,
            skip: false,
            ns_terminating: false,
            ns_policy: None,
            breaker: BreakerState::Allowed,
            expected: DeleteSnapshot,
        },
        Row {
            policy: P::Delete,
            owner: O::GoneOrReplaced,
            cascade: SDP::Delete,
            pruned: None,
            skip: false,
            ns_terminating: false,
            ns_policy: None,
            breaker: BreakerState::Held,
            expected: HoldSnapshotDeletion,
        },
        Row {
            policy: P::Retain,
            owner: O::GoneOrReplaced,
            cascade: SDP::Delete,
            pruned: None,
            skip: false,
            ns_terminating: false,
            ns_policy: None,
            breaker: BreakerState::Allowed,
            expected: RetainSnapshot,
        },
        Row {
            policy: P::Orphan,
            owner: O::GoneOrReplaced,
            cascade: SDP::Delete,
            pruned: None,
            skip: false,
            ns_terminating: false,
            ns_policy: None,
            breaker: BreakerState::Allowed,
            expected: OrphanSnapshot,
        },
        // -- live namespace, owner gone/replaced, operator-pruned: guard bypassed.
        Row {
            policy: P::Delete,
            owner: O::GoneOrReplaced,
            cascade: SDP::Retain,
            pruned: Some(PrunedBy::Retention),
            skip: false,
            ns_terminating: false,
            ns_policy: None,
            breaker: BreakerState::Held,
            expected: DeleteSnapshot,
        },
        Row {
            policy: P::Retain,
            owner: O::GoneOrReplaced,
            cascade: SDP::Retain,
            pruned: Some(PrunedBy::FailedHistory),
            skip: false,
            ns_terminating: false,
            ns_policy: None,
            breaker: BreakerState::Allowed,
            expected: RetainSnapshot,
        },
        Row {
            policy: P::Orphan,
            owner: O::GoneOrReplaced,
            cascade: SDP::Retain,
            pruned: Some(PrunedBy::Retention),
            skip: false,
            ns_terminating: false,
            ns_policy: None,
            breaker: BreakerState::Allowed,
            expected: OrphanSnapshot,
        },
        // -- live namespace, owner Alive: plain external, breaker gates Delete
        // only.
        Row {
            policy: P::Delete,
            owner: O::Alive,
            cascade: SDP::Retain,
            pruned: None,
            skip: false,
            ns_terminating: false,
            ns_policy: None,
            breaker: BreakerState::Allowed,
            expected: DeleteSnapshot,
        },
        Row {
            policy: P::Delete,
            owner: O::Alive,
            cascade: SDP::Retain,
            pruned: None,
            skip: false,
            ns_terminating: false,
            ns_policy: None,
            breaker: BreakerState::Held,
            expected: HoldSnapshotDeletion,
        },
        Row {
            policy: P::Retain,
            owner: O::Alive,
            cascade: SDP::Retain,
            pruned: None,
            skip: false,
            ns_terminating: false,
            ns_policy: None,
            breaker: BreakerState::Held,
            expected: RetainSnapshot,
        },
        Row {
            policy: P::Orphan,
            owner: O::Alive,
            cascade: SDP::Retain,
            pruned: None,
            skip: false,
            ns_terminating: false,
            ns_policy: None,
            breaker: BreakerState::Held,
            expected: OrphanSnapshot,
        },
        // -- live namespace, no schedule owner at all: same as Alive.
        Row {
            policy: P::Delete,
            owner: O::NoScheduleOwner,
            cascade: SDP::Retain,
            pruned: None,
            skip: false,
            ns_terminating: false,
            ns_policy: None,
            breaker: BreakerState::Allowed,
            expected: DeleteSnapshot,
        },
        Row {
            policy: P::Delete,
            owner: O::NoScheduleOwner,
            cascade: SDP::Retain,
            pruned: None,
            skip: false,
            ns_terminating: false,
            ns_policy: None,
            breaker: BreakerState::Held,
            expected: HoldSnapshotDeletion,
        },
        Row {
            policy: P::Retain,
            owner: O::NoScheduleOwner,
            cascade: SDP::Retain,
            pruned: None,
            skip: false,
            ns_terminating: false,
            ns_policy: None,
            breaker: BreakerState::Allowed,
            expected: RetainSnapshot,
        },
        Row {
            policy: P::Orphan,
            owner: O::NoScheduleOwner,
            cascade: SDP::Retain,
            pruned: None,
            skip: false,
            ns_terminating: false,
            ns_policy: None,
            breaker: BreakerState::Allowed,
            expected: OrphanSnapshot,
        },
        // -- skip-cleanup: absolute, beats everything else including Held and
        // ns-terminating.
        Row {
            policy: P::Delete,
            owner: O::GoneOrReplaced,
            cascade: SDP::Retain,
            pruned: None,
            skip: true,
            ns_terminating: false,
            ns_policy: None,
            breaker: BreakerState::Held,
            expected: OrphanSnapshot,
        },
        Row {
            policy: P::Delete,
            owner: O::Alive,
            cascade: SDP::Retain,
            pruned: None,
            skip: true,
            ns_terminating: true,
            ns_policy: None,
            breaker: BreakerState::Allowed,
            expected: OrphanSnapshot,
        },
    ];

    for (i, row) in rows.iter().enumerate() {
        let mut a = BTreeMap::new();
        if let Some(p) = row.pruned {
            a.insert(
                PRUNED_BY_ANNOTATION.to_string(),
                p.annotation_value().to_string(),
            );
        }
        if row.skip {
            a.insert(
                SKIP_SNAPSHOT_CLEANUP_ANNOTATION.to_string(),
                "true".to_string(),
            );
        }
        let plan = plan_deletion(DeletionFacts {
            policy: row.policy,
            annotations: &a,
            owner: row.owner,
            cascade: row.cascade,
            ns_terminating: row.ns_terminating,
            ns_policy: row.ns_policy,
            breaker: row.breaker,
        });
        assert_eq!(plan, row.expected, "row {i}");
    }
}

// -- schedule_owner_ref / owner_state_from --------------------------------

fn schedule_owner_ref_fixture(uid: &str) -> OwnerReference {
    OwnerReference {
        api_version: crate::consts::API_VERSION.to_string(),
        kind: "SnapshotSchedule".to_string(),
        name: "nightly".to_string(),
        uid: uid.to_string(),
        controller: Some(true),
        block_owner_deletion: Some(false),
    }
}

fn schedule_fixture(uid: &str, terminating: bool) -> kopiur_api::SnapshotSchedule {
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;

    let mut sched = kopiur_api::SnapshotSchedule::new(
        "nightly",
        kopiur_api::SnapshotScheduleSpec {
            policy_ref: Some(kopiur_api::common::PolicyRef {
                name: "pg".into(),
                namespace: None,
            }),
            policy_selector: None,
            schedule: kopiur_api::ScheduleSpec {
                cron: "H 2 * * *".into(),
                jitter: None,
                timezone: None,
                run_on_create: false,
                suspend: false,
                concurrency_policy: kopiur_api::ConcurrencyPolicy::Forbid,
                starting_deadline_seconds: None,
            },
            failed_jobs_history_limit: None,
            deletion: None,
        },
    );
    sched.metadata.namespace = Some("media".into());
    sched.metadata.uid = Some(uid.to_string());
    if terminating {
        sched.metadata.deletion_timestamp = Some(Time(k8s_openapi::jiff::Timestamp::now()));
    }
    sched
}

#[test]
fn owner_state_from_same_uid_live_is_alive() {
    let owner = schedule_owner_ref_fixture("uid-1");
    let sched = schedule_fixture("uid-1", false);
    assert_eq!(owner_state_from(Some(&sched), &owner), OwnerState::Alive);
}

#[test]
fn owner_state_from_404_is_gone_or_replaced() {
    let owner = schedule_owner_ref_fixture("uid-1");
    assert_eq!(owner_state_from(None, &owner), OwnerState::GoneOrReplaced);
}

#[test]
fn owner_state_from_terminating_is_gone_or_replaced() {
    let owner = schedule_owner_ref_fixture("uid-1");
    let sched = schedule_fixture("uid-1", true);
    assert_eq!(
        owner_state_from(Some(&sched), &owner),
        OwnerState::GoneOrReplaced
    );
}

#[test]
fn owner_state_from_uid_mismatch_is_gone_or_replaced() {
    let owner = schedule_owner_ref_fixture("old-uid");
    let sched = schedule_fixture("new-uid", false);
    assert_eq!(
        owner_state_from(Some(&sched), &owner),
        OwnerState::GoneOrReplaced
    );
}

#[test]
fn schedule_owner_ref_finds_the_controller_ownerref() {
    let mut backup = dummy_backup();
    backup.metadata.owner_references = Some(vec![schedule_owner_ref_fixture("uid-1")]);
    let found = schedule_owner_ref(&backup).expect("found");
    assert_eq!(found.uid, "uid-1");
    assert_eq!(found.kind, "SnapshotSchedule");
}

#[test]
fn schedule_owner_ref_is_none_without_a_schedule_owner() {
    // No ownerRef at all.
    let backup = dummy_backup();
    assert!(schedule_owner_ref(&backup).is_none());

    // A foreign-kind ownerRef (e.g. a Repository) doesn't count.
    let mut foreign = dummy_backup();
    foreign.metadata.owner_references = Some(vec![OwnerReference {
        api_version: crate::consts::API_VERSION.to_string(),
        kind: "Repository".to_string(),
        name: "nas".to_string(),
        uid: "uid-1".to_string(),
        controller: Some(true),
        block_owner_deletion: Some(false),
    }]);
    assert!(schedule_owner_ref(&foreign).is_none());
}

// -- breaker_state / clamp_ack --------------------------------------------

fn t(secs: i64) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::from_timestamp(secs, 0).unwrap()
}

#[test]
fn breaker_state_below_and_at_threshold() {
    let now = t(1_700_000_000);
    assert_eq!(breaker_state(4, 5, now, None), BreakerState::Allowed);
    assert_eq!(breaker_state(5, 5, now, None), BreakerState::Held);
}

#[test]
fn breaker_state_threshold_zero_disables() {
    let now = t(1_700_000_000);
    assert_eq!(
        breaker_state(1_000_000, 0, now, None),
        BreakerState::Allowed
    );
}

#[test]
fn breaker_state_ack_releases_at_or_before_deletion_timestamp_only() {
    let ack = t(1_700_000_000);
    let at_ack = t(1_700_000_000);
    let before_ack = t(1_699_999_000);
    let after_ack = t(1_700_000_001);
    assert_eq!(
        breaker_state(10, 5, at_ack, Some(ack)),
        BreakerState::Allowed
    );
    assert_eq!(
        breaker_state(10, 5, before_ack, Some(ack)),
        BreakerState::Allowed
    );
    // Newer than the ack: stays held despite the ack existing.
    assert_eq!(
        breaker_state(10, 5, after_ack, Some(ack)),
        BreakerState::Held
    );
}

#[test]
fn clamp_ack_pulls_future_acks_back_to_now() {
    let now = t(1_700_000_000);
    let future = t(1_700_001_000);
    let past = t(1_699_000_000);
    assert_eq!(clamp_ack(Some(future), now), Some(now));
    assert_eq!(clamp_ack(Some(past), now), Some(past));
    assert_eq!(clamp_ack(None, now), None);
}

// -- counts_toward_breaker -------------------------------------------------

#[test]
fn counts_toward_breaker_external_delete_is_true() {
    let a = BTreeMap::new();
    assert!(counts_toward_breaker(DeletionFacts {
        policy: DeletionPolicy::Delete,
        ..base_facts(&a)
    }));
}

#[test]
fn counts_toward_breaker_pruned_is_false() {
    let a = pruned(PrunedBy::Retention);
    assert!(!counts_toward_breaker(DeletionFacts {
        policy: DeletionPolicy::Delete,
        ..base_facts(&a)
    }));
}

#[test]
fn counts_toward_breaker_retain_and_orphan_are_false() {
    let a = BTreeMap::new();
    for policy in [DeletionPolicy::Retain, DeletionPolicy::Orphan] {
        assert!(
            !counts_toward_breaker(DeletionFacts {
                policy,
                ..base_facts(&a)
            }),
            "{policy:?}"
        );
    }
}

#[test]
fn counts_toward_breaker_skip_annotated_is_false() {
    let a = ann(&[(SKIP_SNAPSHOT_CLEANUP_ANNOTATION, "true")]);
    assert!(!counts_toward_breaker(DeletionFacts {
        policy: DeletionPolicy::Delete,
        ..base_facts(&a)
    }));
}

#[test]
fn counts_toward_breaker_cascade_retained_is_false() {
    // The cascade-wave-does-not-inflate-count guarantee: an owner-gone Retain
    // downgrade must not itself count as a pending destructive deletion.
    let a = BTreeMap::new();
    assert!(!counts_toward_breaker(DeletionFacts {
        policy: DeletionPolicy::Delete,
        owner: OwnerState::GoneOrReplaced,
        cascade: ScheduleDeletePolicy::Retain,
        ..base_facts(&a)
    }));
}

#[test]
fn counts_toward_breaker_policy_cascade_stamp_is_false_in_live_namespace() {
    // In a LIVE namespace a `policy-cascade` stamp is quiet-retained
    // (RetainSnapshotOnPolicyDelete), never a destructive delete, so it does not
    // count toward the breaker — even though `PolicyCascade` (unlike
    // Retention/FailedHistory) is no longer blanket-exempted. The plan check,
    // not a stamp short-circuit, is what excludes it here.
    let a = pruned(PrunedBy::PolicyCascade);
    assert!(!counts_toward_breaker(DeletionFacts {
        policy: DeletionPolicy::Delete,
        ..base_facts(&a)
    }));
}

#[test]
fn counts_toward_breaker_policy_cascade_stamp_is_true_under_ns_teardown_delete() {
    // The gap this fix closes (PR #272): during a namespace teardown with the
    // explicit `onNamespaceDelete: Delete` opt-in, a `policy-cascade`-stamped
    // child resolves to an external destructive DeleteSnapshot
    // (plan_ns_delete → plan_external), so it MUST count toward the per-repo
    // mass-deletion breaker exactly like an unstamped external child — otherwise
    // a large teardown that stamps all its children mass-deletes kopia data with
    // NO breaker hold and NO ack. On HEAD this returned false (any pruned-by was
    // blanket-exempt), silently nullifying the breaker in the common case.
    let a = pruned(PrunedBy::PolicyCascade);
    assert!(counts_toward_breaker(DeletionFacts {
        policy: DeletionPolicy::Delete,
        ns_terminating: true,
        ns_policy: Some(NamespaceDeletePolicy::Delete),
        ..base_facts(&a)
    }));
}

#[test]
fn counts_toward_breaker_retention_prune_stays_exempt_even_under_ns_teardown_delete() {
    // The stamp-exemption exists for OPERATOR prunes: Retention (and
    // FailedHistory) are bounded, deliberate, steady-state deletes that must
    // keep working during an incident and are NEVER held. That exemption holds
    // EVERYWHERE — including a terminating namespace under `Delete` — so an
    // operator prune never trips the breaker.
    for kind in [
        PrunedBy::Retention,
        PrunedBy::FailedHistory,
        PrunedBy::ReplicationRetention,
    ] {
        let a = pruned(kind);
        assert!(
            !counts_toward_breaker(DeletionFacts {
                policy: DeletionPolicy::Delete,
                ns_terminating: true,
                ns_policy: Some(NamespaceDeletePolicy::Delete),
                ..base_facts(&a)
            }),
            "{kind:?} must stay breaker-exempt under ns-teardown Delete"
        );
    }
}

#[test]
fn breaker_relevant_classifies_every_pruned_by_variant() {
    // The single source of truth for stamp exemption, pinned over PrunedBy::ALL
    // so a new variant cannot ship without a deliberate row here (the match in
    // `breaker_relevant` won't compile until classified, and this won't pass
    // until the expected set is updated). Operator prunes (retention,
    // failed-history, replication-retention, replaced-run) are exempt;
    // unstamped and policy-cascade count.
    use kopiur_api::snapshot::PrunedBy;
    assert!(super::plan::breaker_relevant(None), "unstamped is external");
    let relevant: Vec<_> = PrunedBy::ALL
        .iter()
        .filter(|p| super::plan::breaker_relevant(Some(**p)))
        .map(|p| p.annotation_value())
        .collect();
    assert_eq!(relevant, ["policy-cascade"]);
    let exempt: Vec<_> = PrunedBy::ALL
        .iter()
        .filter(|p| !super::plan::breaker_relevant(Some(**p)))
        .map(|p| p.annotation_value())
        .collect();
    assert_eq!(
        exempt,
        [
            "retention",
            "failed-history",
            "replication-retention",
            "replaced-run"
        ]
    );
}

#[test]
fn counts_toward_breaker_policy_cascade_stamp_is_false_under_ns_teardown_orphan() {
    // Complement to the Delete case: under the DEFAULT ns policy (Orphan) or an
    // unresolved repository (None), a terminating `policy-cascade` child plans
    // OrphanSnapshot — non-destructive — so it must NOT count toward the breaker.
    let a = pruned(PrunedBy::PolicyCascade);
    for ns_policy in [None, Some(NamespaceDeletePolicy::Orphan)] {
        assert!(
            !counts_toward_breaker(DeletionFacts {
                policy: DeletionPolicy::Delete,
                ns_terminating: true,
                ns_policy,
                ..base_facts(&a)
            }),
            "{ns_policy:?}"
        );
    }
}

// -- breaker_stores_ready / parse_mass_deletion_ack ------------------------

#[test]
fn breaker_stores_ready_requires_present_and_synced() {
    // The store-unset path must behave IDENTICALLY to the not-yet-synced path:
    // both are "can't count yet", never "nothing pending".
    assert!(!breaker_stores_ready(false, false));
    assert!(!breaker_stores_ready(false, true)); // unset, even if a flag says synced
    assert!(!breaker_stores_ready(true, false)); // present but cold
    assert!(breaker_stores_ready(true, true)); // the only trustworthy case
}

#[test]
fn parse_mass_deletion_ack_absent_is_none_not_invalid() {
    let now = chrono::Utc::now();
    assert_eq!(parse_mass_deletion_ack(None, now), (None, false));
}

#[test]
fn parse_mass_deletion_ack_parses_and_clamps_to_now() {
    let now = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    // A past value passes through; a future value is clamped back to now.
    let (past, invalid) = parse_mass_deletion_ack(Some("2025-06-01T00:00:00Z"), now);
    assert!(!invalid);
    assert_eq!(
        past,
        Some(
            chrono::DateTime::parse_from_rfc3339("2025-06-01T00:00:00Z")
                .unwrap()
                .with_timezone(&chrono::Utc)
        )
    );
    let (future, invalid) = parse_mass_deletion_ack(Some("2027-06-01T00:00:00Z"), now);
    assert!(!invalid);
    assert_eq!(future, Some(now));
}

#[test]
fn parse_mass_deletion_ack_unparseable_is_ignored_and_flagged() {
    // Fail-safe: a garbage value never disarms the breaker (None) and signals the
    // caller to warn (invalid = true).
    let now = chrono::Utc::now();
    assert_eq!(
        parse_mass_deletion_ack(Some("not-a-date"), now),
        (None, true)
    );
}

// -- should_emit_held_event (transition-only) ------------------------------

#[test]
fn should_emit_held_event_only_on_transition_into_held() {
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::{Condition, Time};
    let cond = |status: &str| Condition {
        type_: crate::consts::DELETION_HELD_CONDITION.into(),
        status: status.into(),
        reason: crate::consts::MASS_DELETION_BREAKER_REASON.into(),
        message: String::new(),
        last_transition_time: Time(k8s_openapi::jiff::Timestamp::now()),
        observed_generation: None,
    };
    // No prior condition, or a prior `False`, → emit (this is the transition).
    assert!(should_emit_held_event(&[]));
    assert!(should_emit_held_event(&[cond("False")]));
    // Already `True` → suppress (no re-emit while it stays held).
    assert!(!should_emit_held_event(&[cond("True")]));
}

// -- mass_deletion_ack_command / hold message ------------------------------

fn rref(kind: kopiur_api::common::RepositoryKind, name: &str, ns: Option<&str>) -> RepositoryRef {
    RepositoryRef {
        kind,
        name: name.into(),
        namespace: ns.map(Into::into),
    }
}

#[test]
fn ack_command_uses_namespaced_verb_for_a_repository() {
    use kopiur_api::common::RepositoryKind;
    let cmd = mass_deletion_ack_command(
        &rref(RepositoryKind::Repository, "nas", Some("backups")),
        "2026-01-02T03:04:05Z",
    );
    assert_eq!(
        cmd,
        "kubectl -n backups annotate repository/nas \
         kopiur.home-operations.com/allow-mass-deletion=\"2026-01-02T03:04:05Z\" --overwrite"
    );
}

#[test]
fn ack_command_uses_cluster_verb_and_no_namespace_for_a_cluster_repository() {
    use kopiur_api::common::RepositoryKind;
    let cmd = mass_deletion_ack_command(
        &rref(RepositoryKind::ClusterRepository, "shared", None),
        "2026-01-02T03:04:05Z",
    );
    assert_eq!(
        cmd,
        "kubectl annotate clusterrepository/shared \
         kopiur.home-operations.com/allow-mass-deletion=\"2026-01-02T03:04:05Z\" --overwrite"
    );
}

#[test]
fn hold_message_carries_counts_repo_ack_command_and_escape_hatch() {
    use kopiur_api::common::RepositoryKind;
    let msg = mass_deletion_hold_message(
        &rref(RepositoryKind::Repository, "nas", Some("backups")),
        12,
        10,
        "2026-01-02T03:04:05Z",
    );
    assert!(msg.contains("12 pending"), "count: {msg}");
    assert!(msg.contains("threshold of 10"), "threshold: {msg}");
    assert!(msg.contains("Repository `nas`"), "repo: {msg}");
    assert!(
        msg.contains("kubectl -n backups annotate repository/nas"),
        "ack command: {msg}"
    );
    assert!(msg.contains("2026-01-02T03:04:05Z"), "ack value: {msg}");
    assert!(
        msg.contains(SKIP_SNAPSHOT_CLEANUP_ANNOTATION),
        "escape hatch: {msg}"
    );
}

// -- schedule_cascade_retained_message (RetainSnapshotOnScheduleDelete executor) --

#[test]
fn schedule_cascade_retained_message_names_cr_and_opt_in() {
    let msg = schedule_cascade_retained_message("backups", "nightly-1");
    assert!(msg.contains("backups/nightly-1"), "cr name: {msg}");
    assert!(msg.contains("was kept"), "states retained: {msg}");
    assert!(
        msg.contains("spec.deletion.onScheduleDelete: Delete"),
        "names the opt-in: {msg}"
    );
}

#[test]
fn schedule_cascade_retained_message_does_not_promise_a_refresh_interval() {
    // Regression: the message used to promise rediscovery "within the
    // repository's catalog refresh interval", which is misleading now that
    // periodicRefresh defaults off — nothing runs on a timer unless the user
    // opted in. The real triggers are a catalog scan (bootstrap, spec change,
    // or a recreated policy's scan request), followed by default auto-adoption.
    let msg = schedule_cascade_retained_message("backups", "nightly-1");
    assert!(
        !msg.contains("within the repository's catalog refresh interval"),
        "must not promise a timer-driven refresh: {msg}"
    );
    assert!(
        msg.contains("next catalog scan"),
        "names the real trigger: {msg}"
    );
    assert!(
        msg.contains("auto-adopted"),
        "states the post-rediscovery outcome: {msg}"
    );
}

// -- policy_cascade_retained_message (RetainSnapshotOnPolicyDelete executor) --

#[test]
fn policy_cascade_retained_message_names_cr_retained_state_and_opt_in() {
    let msg = policy_cascade_retained_message("backups", "nightly-1", true);
    assert!(msg.contains("backups/nightly-1"), "cr name: {msg}");
    assert!(
        msg.contains("kept in the repository"),
        "states retained: {msg}"
    );
    assert!(
        msg.contains("rediscoverable/adoptable"),
        "states rediscoverable: {msg}"
    );
    assert!(
        msg.contains("spec.deletion.onPolicyDelete: Delete"),
        "names the opt-in: {msg}"
    );
}

#[test]
fn policy_cascade_retained_message_cancelled_mid_flight_names_no_completed_snapshot() {
    // A live child cascaded before its mover Job ever finished: there is no
    // kopia snapshot to "retain" — the message must say so, not lie about a
    // snapshot that never existed.
    let msg = policy_cascade_retained_message("backups", "nightly-2", false);
    assert!(
        msg.contains("never completed") && msg.contains("cancelled mid-flight"),
        "states not-completed: {msg}"
    );
    assert!(!msg.contains("kept in the repository"), "{msg}");
    assert!(
        msg.contains("rediscoverable/adoptable"),
        "still states rediscoverable: {msg}"
    );
    assert!(
        msg.contains("spec.deletion.onPolicyDelete: Delete"),
        "still names the opt-in: {msg}"
    );
}

// -- repo_mass_deletion_condition (repo-side, both kinds) ------------------

#[test]
fn repo_mass_deletion_condition_held_at_or_above_threshold() {
    use kopiur_api::common::RepositoryKind;
    let held = repo_mass_deletion_condition(
        &rref(RepositoryKind::Repository, "nas", Some("backups")),
        10,
        10,
        Some("2026-01-02T03:04:05Z"),
    );
    assert!(held.held);
    assert_eq!(
        held.reason,
        crate::consts::MASS_DELETION_THRESHOLD_EXCEEDED_REASON
    );
    assert!(
        held.message
            .contains("kubectl -n backups annotate repository/nas")
    );
}

#[test]
fn repo_mass_deletion_condition_clear_below_threshold_and_when_disabled() {
    use kopiur_api::common::RepositoryKind;
    let repo = rref(RepositoryKind::ClusterRepository, "shared", None);
    let below = repo_mass_deletion_condition(&repo, 9, 10, None);
    assert!(!below.held);
    assert_eq!(
        below.reason,
        crate::consts::MASS_DELETION_BELOW_THRESHOLD_REASON
    );
    // threshold 0 disables the breaker: never held even with a huge count.
    let disabled = repo_mass_deletion_condition(&repo, 1_000, 0, None);
    assert!(!disabled.held);
}

// -- effective_on_schedule_delete ------------------------------------------

#[test]
fn effective_on_schedule_delete_none_is_retain() {
    assert_eq!(
        effective_on_schedule_delete(None),
        ScheduleDeletePolicy::Retain
    );
    assert_eq!(
        effective_on_schedule_delete(Some(ScheduleDeletePolicy::Delete)),
        ScheduleDeletePolicy::Delete
    );
}

// --- delete_job_placement (the cascade Job cannot run in a terminating ns)

#[test]
fn non_terminating_delete_runs_in_the_snapshots_own_namespace() {
    // Status quo for a lone `kubectl delete snapshot`: the Job runs (and is
    // GC'd) next to the Snapshot, whatever the repository's shape.
    for repo_ns in [None, Some("repo-ns"), Some("app")] {
        assert_eq!(
            delete_job_placement(false, "app", repo_ns, Some("kopiur-system")),
            DeleteJobPlacement::RunIn("app".into())
        );
    }
}

#[test]
fn terminating_cluster_repo_runs_in_the_operator_namespace() {
    // The regression the e2e cascade test caught: NamespaceLifecycle rejects
    // creating the delete Job in the terminating namespace, so the cascade
    // must run it where the ClusterRepository's canonical Secret lives.
    assert_eq!(
        delete_job_placement(true, "app", None, Some("kopiur-system")),
        DeleteJobPlacement::RunIn("kopiur-system".into())
    );
}

#[test]
fn terminating_cluster_repo_without_operator_namespace_orphans() {
    // Nowhere survivable to run the Job: fail safe (release the finalizer,
    // keep the snapshot) rather than wedge namespace deletion forever, and
    // tell the operator admin exactly what to set.
    match delete_job_placement(true, "app", None, None) {
        DeleteJobPlacement::OrphanFallback { reason } => {
            assert!(reason.contains("KOPIUR_NAMESPACE"), "actionable: {reason}");
        }
        other => panic!("expected OrphanFallback, got {other:?}"),
    }
}

#[test]
fn terminating_namespaced_repo_in_another_namespace_runs_there() {
    // A cross-namespace Repository ref: its credential Secret (and any repo
    // PVC) live in the repository's namespace, which survives the cascade.
    assert_eq!(
        delete_job_placement(true, "app", Some("storage"), Some("kopiur-system")),
        DeleteJobPlacement::RunIn("storage".into())
    );
}

#[test]
fn terminating_namespaced_repo_in_the_same_namespace_orphans() {
    // The Repository dies with the namespace — its Secret/PVC are going
    // away too, so there is nothing survivable to clean against.
    match delete_job_placement(true, "app", Some("app"), Some("kopiur-system")) {
        DeleteJobPlacement::OrphanFallback { reason } => {
            assert!(
                reason.contains("kopia snapshot delete"),
                "actionable: {reason}"
            );
        }
        other => panic!("expected OrphanFallback, got {other:?}"),
    }
}

#[test]
fn terminating_operator_namespace_itself_orphans() {
    // Deleting the operator's own namespace: the fallback host is the
    // terminating namespace, so the cascade must orphan, not wedge.
    match delete_job_placement(true, "kopiur-system", None, Some("kopiur-system")) {
        DeleteJobPlacement::OrphanFallback { reason } => {
            assert!(
                reason.contains("kopiur-system"),
                "names the namespace: {reason}"
            );
        }
        other => panic!("expected OrphanFallback, got {other:?}"),
    }
}

// --- batch_job_placement (mirrors delete_job_placement, no per-Snapshot
// namespace fallback — a batch always runs at the repository's home) --------

#[test]
fn batch_placement_runs_in_the_namespaced_repos_home_namespace() {
    assert_eq!(
        batch_job_placement(Some("storage"), Some("kopiur-system"), None),
        DeleteJobPlacement::RunIn("storage".into())
    );
    // Terminating elsewhere doesn't matter.
    assert_eq!(
        batch_job_placement(Some("storage"), Some("kopiur-system"), Some("app")),
        DeleteJobPlacement::RunIn("storage".into())
    );
}

#[test]
fn batch_placement_runs_in_the_operator_namespace_for_cluster_repo() {
    assert_eq!(
        batch_job_placement(None, Some("kopiur-system"), None),
        DeleteJobPlacement::RunIn("kopiur-system".into())
    );
}

#[test]
fn batch_placement_orphans_when_repo_namespace_is_terminating() {
    match batch_job_placement(Some("storage"), Some("kopiur-system"), Some("storage")) {
        DeleteJobPlacement::OrphanFallback { reason } => {
            assert!(
                reason.contains("kopia snapshot delete"),
                "actionable: {reason}"
            );
        }
        other => panic!("expected OrphanFallback, got {other:?}"),
    }
}

#[test]
fn batch_placement_orphans_when_operator_namespace_is_terminating() {
    match batch_job_placement(None, Some("kopiur-system"), Some("kopiur-system")) {
        DeleteJobPlacement::OrphanFallback { reason } => {
            assert!(
                reason.contains("kopiur-system"),
                "names the namespace: {reason}"
            );
        }
        other => panic!("expected OrphanFallback, got {other:?}"),
    }
}

#[test]
fn batch_placement_orphans_when_operator_namespace_unknown() {
    match batch_job_placement(None, None, None) {
        DeleteJobPlacement::OrphanFallback { reason } => {
            assert!(reason.contains("KOPIUR_NAMESPACE"), "actionable: {reason}");
        }
        other => panic!("expected OrphanFallback, got {other:?}"),
    }
}

// --- pinned_repository_ref (status.resolved freezes the run's repo) ------

#[test]
fn pinned_ref_defaults_a_namespaced_repository_to_the_recipe_namespace() {
    use kopiur_api::common::{RepositoryKind, RepositoryRef};
    let r = RepositoryRef {
        kind: RepositoryKind::Repository,
        name: "nas".into(),
        namespace: None,
    };
    let pinned = pinned_repository_ref(&r, "billing");
    assert_eq!(pinned.namespace.as_deref(), Some("billing"));
    // An explicit cross-namespace ref is preserved as-is.
    let r = RepositoryRef {
        namespace: Some("storage".into()),
        ..r
    };
    assert_eq!(
        pinned_repository_ref(&r, "billing").namespace.as_deref(),
        Some("storage")
    );
}

#[test]
fn pinned_ref_never_pins_a_namespace_for_cluster_repositories() {
    use kopiur_api::common::{RepositoryKind, RepositoryRef};
    // The webhook forbids `namespace` on ClusterRepository refs; the pinned
    // ref must stay valid against the same validator.
    let r = RepositoryRef {
        kind: RepositoryKind::ClusterRepository,
        name: "shared".into(),
        namespace: Some("ignored".into()),
    };
    assert_eq!(pinned_repository_ref(&r, "billing").namespace, None);
}

// --- resolved_run_status (status.resolved frozen at run time, ADR §3.4) --

#[test]
fn resolved_run_status_pins_repository_and_concrete_source() {
    use kopiur_api::snapshot_policy::{PvcSource, Source};
    let cfg = config_with_source(
        "media",
        Source {
            pvc: Some(PvcSource {
                name: "media-data".into(),
            }),
            pvc_selector: None,
            nfs: None,
            source_path_override: None,
            source_path_strategy: None,
            ..Default::default()
        },
    );
    let repo = resolved_s3_repo();
    let (ws, _, _, _) =
        build_backup_run(&dummy_backup(), &cfg, &repo, "media-ns", "media").unwrap();
    let resolved = resolved_run_status(
        &cfg,
        "media-ns",
        &ws,
        kopiur_api::single_repository_ref(&cfg.spec).unwrap(),
        Default::default(),
    );
    // The deletion path re-resolves the repo from this pinned ref alone, so
    // it must carry the namespace the recipe resolved against.
    let pinned = resolved.repository.expect("repository pinned");
    assert_eq!(pinned.name, "repo");
    assert_eq!(pinned.namespace.as_deref(), Some("media-ns"));
    // ...and the concrete source the run snapshotted.
    assert_eq!(resolved.sources.len(), 1);
    assert_eq!(
        resolved.sources[0].pvc.as_deref(),
        Some("media-ns/media-data")
    );
    assert_eq!(
        resolved.sources[0].source_path.as_deref(),
        Some(ws.identity.source_path.as_str())
    );
}

// --- effective_deletion_policy ------------------------------------------

#[test]
fn discovered_is_forced_to_retain_regardless_of_spec() {
    for p in [
        None,
        Some(DeletionPolicy::Delete),
        Some(DeletionPolicy::Orphan),
        Some(DeletionPolicy::Retain),
    ] {
        assert_eq!(
            effective_deletion_policy(p, Some(Origin::Discovered)),
            DeletionPolicy::Retain
        );
    }
}

#[test]
fn produced_defaults_to_delete_when_unset() {
    assert_eq!(
        effective_deletion_policy(None, Some(Origin::Scheduled)),
        DeletionPolicy::Delete
    );
    assert_eq!(
        effective_deletion_policy(None, Some(Origin::Manual)),
        DeletionPolicy::Delete
    );
}

#[test]
fn produced_honors_explicit_spec_policy() {
    assert_eq!(
        effective_deletion_policy(Some(DeletionPolicy::Orphan), Some(Origin::Manual)),
        DeletionPolicy::Orphan
    );
    assert_eq!(
        effective_deletion_policy(Some(DeletionPolicy::Retain), Some(Origin::Scheduled)),
        DeletionPolicy::Retain
    );
}

#[test]
fn adopted_defaults_to_delete_like_produced_not_retain() {
    // M5: an adopted row is managed like any produced backup (Scheduled/Manual),
    // NOT forced to Retain like Discovered — retention is the whole point of
    // adoption, so the default must be Delete when the spec leaves it unset.
    assert_eq!(
        effective_deletion_policy(None, Some(Origin::Adopted)),
        DeletionPolicy::Delete
    );
    assert_eq!(
        effective_deletion_policy(Some(DeletionPolicy::Orphan), Some(Origin::Adopted)),
        DeletionPolicy::Orphan
    );
}

#[test]
fn replicated_defaults_to_delete_like_produced() {
    // A replication copy CR is minted WITH `deletionPolicy: Delete`; the
    // produced-row fallback matches that contract for hand-made rows too.
    assert_eq!(
        effective_deletion_policy(None, Some(Origin::Replicated)),
        DeletionPolicy::Delete
    );
    assert_eq!(
        effective_deletion_policy(Some(DeletionPolicy::Retain), Some(Origin::Replicated)),
        DeletionPolicy::Retain
    );
}

#[test]
fn unparseable_origin_is_forced_to_retain_regardless_of_spec() {
    // `None` = resolve_origin could not parse the origin marker: the finalizer
    // of a row this build cannot classify must never delete a manifest, while
    // Retain still releases the CR (never wedges deletion).
    for p in [
        None,
        Some(DeletionPolicy::Delete),
        Some(DeletionPolicy::Orphan),
        Some(DeletionPolicy::Retain),
    ] {
        assert_eq!(effective_deletion_policy(p, None), DeletionPolicy::Retain);
    }
}

// --- resolve_origin: status-first precedence over the origin label (M5) ----

/// A bare `Snapshot` with `status.origin`/the origin label set as given, for
/// exercising [`resolve_origin`]'s precedence. `None`/`None` mirrors a raw
/// `kubectl create` (no status yet, no label stamped).
fn backup_with_origin(status_origin: Option<Origin>, label: Option<&str>) -> Snapshot {
    let mut backup = dummy_backup();
    if let Some(o) = status_origin {
        backup.status = Some(kopiur_api::snapshot::SnapshotStatus {
            origin: Some(o),
            ..Default::default()
        });
    }
    if let Some(l) = label {
        backup
            .labels_mut()
            .insert(crate::consts::ORIGIN_LABEL.to_string(), l.to_string());
    }
    backup
}

#[test]
fn resolve_origin_defaults_to_manual_with_no_status_or_label() {
    assert_eq!(
        resolve_origin(&backup_with_origin(None, None)),
        Some(Origin::Manual)
    );
}

#[test]
fn resolve_origin_status_wins_over_a_conflicting_label() {
    // status.origin is canonical: a stale/mismatched `discovered` label (e.g.
    // from before an M6 adoption re-stamped status) must never demote an
    // already-adopted row back to Discovered.
    let backup = backup_with_origin(Some(Origin::Adopted), Some("discovered"));
    assert_eq!(resolve_origin(&backup), Some(Origin::Adopted));
}

#[test]
fn resolve_origin_reads_adopted_from_the_label_when_status_is_unset() {
    // Label-only adoption (status not yet stamped, e.g. mid-reconcile) still
    // resolves to Adopted — the label is the fallback, not just Discovered's.
    let backup = backup_with_origin(None, Some("adopted"));
    assert_eq!(resolve_origin(&backup), Some(Origin::Adopted));
}

#[test]
fn resolve_origin_every_canonical_label_value_resolves() {
    // Driven off Origin::ALL so a new variant (e.g. `replicated`) cannot ship
    // without label-fallback resolution.
    for origin in Origin::ALL {
        let backup = backup_with_origin(None, Some(origin.label_value()));
        assert_eq!(resolve_origin(&backup), Some(*origin), "{origin:?}");
    }
}

#[test]
fn resolve_origin_unrecognized_label_is_none_never_manual() {
    // THE safety fix: an origin label this build cannot parse (typo, forgery,
    // or a NEWER operator's value during version skew) must resolve to None —
    // the old `_ => Origin::Manual` arm routed such a row into the backup-run
    // machinery and minted a mover Job for a foreign snapshot.
    for garbage in ["Replicated", "frobnicated", "", "manual "] {
        let backup = backup_with_origin(None, Some(garbage));
        assert_eq!(resolve_origin(&backup), None, "{garbage:?}");
    }
    // status.origin stays canonical: a decoded status wins over a broken label.
    let backup = backup_with_origin(Some(Origin::Scheduled), Some("frobnicated"));
    assert_eq!(resolve_origin(&backup), Some(Origin::Scheduled));
}

// --- needs_terminal_pin: shared idempotence gate for the Discovered/Adopted
// steady-state pin arms (M5) -------------------------------------------------
//
// `reconcile_inner`'s `pin_discovered_row`/`pin_adopted_row` are thin async IO
// wrappers around a `snapshot_ready_status` patch; the one piece of actual
// decision logic they contain — whether a patch is needed at all this pass —
// is this pure predicate, extracted so the "only pin when unset/divergent,
// never re-patch once converged" idempotence is unit-tested without a cluster.
// The wrapper functions' IO (the patch calls, `ensure_finalizer`, the terminal
// requeue) is exercised live by the M8 e2e suite, not here.

#[test]
fn needs_terminal_pin_true_when_phase_unset() {
    assert!(super::plan::needs_terminal_pin(
        None,
        &SnapshotPhase::Discovered
    ));
    assert!(super::plan::needs_terminal_pin(
        None,
        &SnapshotPhase::Succeeded
    ));
}

#[test]
fn needs_terminal_pin_true_when_phase_diverges_from_target() {
    assert!(super::plan::needs_terminal_pin(
        Some(&SnapshotPhase::Pending),
        &SnapshotPhase::Succeeded
    ));
    assert!(super::plan::needs_terminal_pin(
        Some(&SnapshotPhase::Succeeded),
        &SnapshotPhase::Discovered
    ));
}

#[test]
fn needs_terminal_pin_false_once_converged() {
    // The idempotence both `pin_discovered_row` and `pin_adopted_row` rely on:
    // once the observed phase matches the arm's own target, no further patch.
    assert!(!super::plan::needs_terminal_pin(
        Some(&SnapshotPhase::Discovered),
        &SnapshotPhase::Discovered
    ));
    assert!(!super::plan::needs_terminal_pin(
        Some(&SnapshotPhase::Succeeded),
        &SnapshotPhase::Succeeded
    ));
}

#[test]
fn adopted_row_has_provenance_gates_the_succeeded_pin() {
    use kopiur_api::common::ResolvedIdentity;
    use kopiur_api::snapshot::{SnapshotInfo, SnapshotStatus};
    // I1: a user-applied BARE `origin: adopted` label with NO `status.snapshot`
    // resolves `Adopted` (label fallback) but carries NO controller-written
    // provenance — `pin_adopted_row` must NOT pin it `Succeeded`. A phantom
    // Succeeded row would enter GFS retention (displacing a real snapshot) and set
    // `has_history` (suppressing a recreated policy's scan). On HEAD
    // `pin_adopted_row` pinned ANY Adopted-resolving row.
    let forged = backup_with_origin(None, Some("adopted"));
    assert_eq!(resolve_origin(&forged), Some(Origin::Adopted));
    assert!(
        !super::plan::adopted_row_has_provenance(&forged),
        "a bare origin:adopted label carries no provenance"
    );
    // A genuine adopted row (adopt_one wrote `status.snapshot`) IS pinned.
    let mut genuine = dummy_backup();
    genuine.status = Some(SnapshotStatus {
        origin: Some(Origin::Adopted),
        snapshot: Some(SnapshotInfo {
            kopia_snapshot_id: "k-abc".into(),
            identity: ResolvedIdentity {
                username: "u".into(),
                hostname: "h".into(),
                source_path: Some("/d".into()),
            },
            description: None,
        }),
        ..Default::default()
    });
    assert!(
        super::plan::adopted_row_has_provenance(&genuine),
        "a controller-written adopted row carries provenance"
    );
}

fn job_with_status(status: Option<k8s_openapi::api::batch::v1::JobStatus>) -> Job {
    Job {
        status,
        ..Default::default()
    }
}

fn job_condition(type_: &str, status: &str) -> k8s_openapi::api::batch::v1::JobCondition {
    k8s_openapi::api::batch::v1::JobCondition {
        type_: type_.to_string(),
        status: status.to_string(),
        ..Default::default()
    }
}

// #103: the mover stamps `Succeeded` before its Job is terminal, so the
// SucceededSteadyState reap must wait until the Job is Complete/Failed/gone.
#[test]
fn staged_teardown_waits_for_a_still_running_job() {
    use k8s_openapi::api::batch::v1::JobStatus;
    let running = job_with_status(Some(JobStatus {
        active: Some(1),
        ..Default::default()
    }));
    assert!(
        !staged_teardown_ready(Some(&running)),
        "must not reap while the mover Job is still Active (#103)"
    );
    // No status at all is also non-terminal.
    assert!(!staged_teardown_ready(Some(&job_with_status(None))));
}

#[test]
fn staged_teardown_proceeds_on_terminal_or_absent_job() {
    use k8s_openapi::api::batch::v1::JobStatus;
    let complete = job_with_status(Some(JobStatus {
        conditions: Some(vec![job_condition("Complete", "True")]),
        succeeded: Some(1),
        ..Default::default()
    }));
    let failed = job_with_status(Some(JobStatus {
        conditions: Some(vec![job_condition("Failed", "True")]),
        ..Default::default()
    }));
    assert!(staged_teardown_ready(Some(&complete)), "Complete → reap");
    assert!(staged_teardown_ready(Some(&failed)), "Failed → reap");
    // TTL-reaped, or a discovered Snapshot that never owned a Job.
    assert!(staged_teardown_ready(None), "absent Job → reap");
}

// #784: a `Retry` from the staged-source cleanup must reach the requeue of
// every arm that used to drop it, and must change nothing when there is none.
#[test]
fn a_stage_retry_replaces_the_arms_action_and_a_complete_cleanup_keeps_it() {
    for action in [
        Action::await_change(),
        Action::requeue(Duration::from_secs(120)),
    ] {
        assert_eq!(
            with_stage_retry(action.clone(), io::StageCleanup::Complete),
            action
        );
        assert_eq!(
            with_stage_retry(action, io::StageCleanup::Retry),
            Action::requeue(STAGE_CLEANUP_RETRY)
        );
    }
}

// #784: a Snapshot deleted mid-run still has a live in-namespace Job, which
// replaces the pod the cleanup deletes. Only that Job is deleted: a finished
// one starts nothing, and one this Snapshot does not own is not ours to touch.
#[test]
fn only_a_live_job_of_this_snapshot_is_deleted_before_the_stage_cleanup() {
    use k8s_openapi::api::batch::v1::JobStatus;
    let owned_by = |uid: &str, status: Option<JobStatus>| {
        let mut job = job_with_status(status);
        job.metadata.owner_references = Some(vec![OwnerReference {
            kind: "Snapshot".into(),
            name: "nightly".into(),
            uid: uid.into(),
            ..Default::default()
        }]);
        job
    };
    let running = Some(JobStatus {
        active: Some(1),
        ..Default::default()
    });
    assert_eq!(staged_job_step(None, "uid-1"), StagedJobStep::Settled);
    assert_eq!(
        staged_job_step(Some(&owned_by("uid-1", running.clone())), "uid-1"),
        StagedJobStep::Delete
    );
    assert_eq!(
        staged_job_step(Some(&owned_by("uid-1", None)), "uid-1"),
        StagedJobStep::Delete,
        "a Job with no status yet is live"
    );
    assert_eq!(
        staged_job_step(Some(&owned_by("uid-2", running.clone())), "uid-1"),
        StagedJobStep::Leave
    );
    assert_eq!(
        staged_job_step(Some(&job_with_status(running)), "uid-1"),
        StagedJobStep::Leave,
        "no owner reference is not ours"
    );
    for terminal in ["Complete", "Failed"] {
        let finished = owned_by(
            "uid-1",
            Some(JobStatus {
                conditions: Some(vec![job_condition(terminal, "True")]),
                ..Default::default()
            }),
        );
        assert_eq!(
            staged_job_step(Some(&finished), "uid-1"),
            StagedJobStep::Settled,
            "{terminal}"
        );
    }
}

// The pin-Job lookup gate: never-pinned Snapshots (the overwhelmingly common
// case) skip the per-heartbeat GET; anything that ever spawned a pin mover —
// including one whose spec.pin was toggled back mid-flight — stays findable
// via the `Pinned` condition upserted before every pin Job is applied.
#[test]
fn pin_job_may_exist_covers_every_marker() {
    fn snap(pin: bool, pinned: Option<bool>, with_condition: bool) -> Snapshot {
        let mut s = dummy_backup();
        s.spec.pin = pin;
        let conditions = if with_condition {
            io::upsert_condition_status(
                &[],
                crate::consts::PINNED_CONDITION,
                "Unknown",
                "PinJobRunning",
                "a SnapshotPin mover Job is applying spec.pin",
                None,
            )
        } else {
            Vec::new()
        };
        s.status = Some(kopiur_api::snapshot::SnapshotStatus {
            pinned,
            conditions,
            ..Default::default()
        });
        s
    }
    assert!(
        !pin_job_may_exist(&snap(false, None, false)),
        "never pinned"
    );
    assert!(pin_job_may_exist(&snap(true, None, false)), "spec.pin set");
    assert!(
        pin_job_may_exist(&snap(false, Some(false), false)),
        "pin recorded"
    );
    assert!(
        pin_job_may_exist(&snap(false, None, true)),
        "mid-flight toggle-back: the spawn-time condition keeps the Job findable"
    );
}

// A FAILED pin Job is kept (as the TTL-based retry-backoff marker) only while
// its direction is still what the decision wants; a stale one is consumed so
// it can't block — or mis-satisfy — a future toggle.
#[test]
fn pin_job_still_wanted_matrix() {
    // Direction matches the pending action → keep as backoff.
    assert!(pin_job_still_wanted(Some(true), PinAction::Pin));
    assert!(pin_job_still_wanted(Some(false), PinAction::Unpin));
    // Direction contradicts the pending action → stale, consume.
    assert!(!pin_job_still_wanted(Some(false), PinAction::Pin));
    assert!(!pin_job_still_wanted(Some(true), PinAction::Unpin));
    // Nothing pending at all → any failed Job is stale.
    assert!(!pin_job_still_wanted(Some(true), PinAction::NoOp));
    assert!(!pin_job_still_wanted(None, PinAction::NoOp));
    // Legacy direction-less Job: assume it was this action's attempt.
    assert!(pin_job_still_wanted(None, PinAction::Pin));
    assert!(pin_job_still_wanted(None, PinAction::Unpin));
}

// A pin Job is consumed by the direction it APPLIED (the annotation), never by
// the currently-desired spec.pin — a stale Job must not satisfy the opposite
// toggle.
#[test]
fn pin_job_target_reads_the_direction_annotation() {
    let mut job = Job::default();
    assert_eq!(pin_job_target(&job), None, "legacy Job: unattributable");
    job.metadata.annotations = Some(std::collections::BTreeMap::from([(
        crate::consts::PIN_TARGET_ANNOTATION.to_string(),
        "true".to_string(),
    )]));
    assert_eq!(pin_job_target(&job), Some(true));
    job.metadata.annotations = Some(std::collections::BTreeMap::from([(
        crate::consts::PIN_TARGET_ANNOTATION.to_string(),
        "false".to_string(),
    )]));
    assert_eq!(pin_job_target(&job), Some(false));
    job.metadata.annotations = Some(std::collections::BTreeMap::from([(
        crate::consts::PIN_TARGET_ANNOTATION.to_string(),
        "garbage".to_string(),
    )]));
    assert_eq!(pin_job_target(&job), None, "unparseable = unattributable");
}

// --- staged_watchdog_budget: the pinned bind budget's three states ---

#[test]
fn staged_watchdog_budget_pins_zero_absent_and_positive() {
    // Explicit 0 = the user's "wait indefinitely".
    assert_eq!(staged_watchdog_budget(Some(0)), None);
    // A positive pin is used verbatim.
    assert_eq!(
        staged_watchdog_budget(Some(90)),
        Some(std::time::Duration::from_secs(90))
    );
    // A legacy stamp without the field (or a nonsense negative) gets the default
    // budget — never an accidental infinite wait.
    assert_eq!(
        staged_watchdog_budget(None),
        Some(crate::consts::DEFAULT_STAGING_TIMEOUT)
    );
    assert_eq!(
        staged_watchdog_budget(Some(-5)),
        Some(crate::consts::DEFAULT_STAGING_TIMEOUT)
    );
}

// --- tags_for: user tags merged under the reserved operator tags -----------

mod tags_for_tests {
    use super::*;

    fn backup_with_tags(pairs: &[(&str, &str)]) -> kopiur_api::Snapshot {
        // SnapshotSpec derives no Default; an empty spec via the wire shape.
        let empty: kopiur_api::SnapshotSpec =
            serde_json::from_value(serde_json::json!({})).unwrap();
        let mut snap = kopiur_api::Snapshot::new("b", empty);
        if !pairs.is_empty() {
            snap.spec.tags = Some(
                pairs
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
            );
        }
        snap
    }

    #[test]
    fn no_user_tags_yields_only_the_reserved_config_tag() {
        let tags = tags_for(&backup_with_tags(&[]), &sample_policy());
        assert_eq!(tags.len(), 1);
        assert_eq!(tags.get("kopiur:config").map(String::as_str), Some("pg"));
    }

    #[test]
    fn user_tags_are_merged_and_reserved_wins_last() {
        let backup = backup_with_tags(&[("reason", "pre-upgrade"), ("team", "billing")]);
        let tags = tags_for(&backup, &sample_policy());
        assert_eq!(tags.get("reason").map(String::as_str), Some("pre-upgrade"));
        assert_eq!(tags.get("team").map(String::as_str), Some("billing"));
        assert_eq!(
            tags.get("kopiur:config").map(String::as_str),
            Some("pg"),
            "reserved tag must be present and authoritative"
        );
    }

    #[test]
    fn invalid_stored_keys_are_skipped_never_fatal() {
        // Pre-validator stored objects can carry anything; the build path skips
        // (warn) rather than failing the backup of a stored object.
        let long_key = "k".repeat(64);
        let long_value = "v".repeat(257);
        let backup = backup_with_tags(&[
            ("env:prod", "colon"),        // first-colon mangled + reserved-collision risk
            ("kopiur-meta", "spoof"),     // reserved prefix
            (long_key.as_str(), "v"),     // oversize key
            ("big", long_value.as_str()), // oversize value
            ("", "empty"),                // empty key
            ("ok", "kept"),
        ]);
        let tags = tags_for(&backup, &sample_policy());
        assert_eq!(tags.get("ok").map(String::as_str), Some("kept"));
        assert_eq!(
            tags.len(),
            2,
            "only the valid user tag + the reserved tag: {tags:?}"
        );
    }

    #[test]
    fn user_tags_are_capped_at_the_admission_bound() {
        let pairs: Vec<(String, String)> = (0..15)
            .map(|i| (format!("k{i:02}"), "v".to_string()))
            .collect();
        let refs: Vec<(&str, &str)> = pairs
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let tags = tags_for(&backup_with_tags(&refs), &sample_policy());
        // 10 user tags + the reserved config tag.
        assert_eq!(tags.len(), kopiur_api::validate::MAX_SNAPSHOT_TAGS + 1);
        assert!(tags.contains_key("kopiur:config"));
    }
}

// --- recorded_meta: the kopiur-meta value stamped on every produced run -----

mod recorded_meta_tests {
    use super::*;
    use crate::io::InheritOutcome;
    use k8s_openapi::api::core::v1::{PodSecurityContext, SecurityContext};
    use kopiur_api::common::{MOVER_NONROOT_ID, MoverDefaults, MoverSpec, resolve_mover};
    use kopiur_api::{KOPIUR_META_SCHEMA_V1, RecordedSrc};

    fn inherited(uid: Option<i64>, pins_identity: bool) -> InheritOutcome {
        InheritOutcome::Inherited {
            pod: "app-0".into(),
            container: Some("app".into()),
            uid,
            pins_identity,
        }
    }

    fn sc_uid(uid: i64) -> SecurityContext {
        SecurityContext {
            run_as_user: Some(uid),
            ..Default::default()
        }
    }

    #[test]
    fn inherited_won_records_src_inherited() {
        // The workload pinned 1000 and the merge kept it.
        let resolved = resolve_mover(None, Some(&sc_uid(1000)), None, None, None, None);
        let meta = recorded_meta(&resolved, &inherited(Some(1000), true), None);
        assert_eq!(meta.schema, KOPIUR_META_SCHEMA_V1);
        assert_eq!(meta.src, RecordedSrc::Inherited);
        assert_eq!(meta.uid, Some(1000));
        assert_eq!(meta.fs_group, Some(MOVER_NONROOT_ID), "hardened fsGroup");
    }

    #[test]
    fn restore_only_snapshot_outcome_never_records_src_inherited() {
        // Defensive classification of the restore-only `InheritedFromSnapshot`
        // outcome (unreachable from a backup — validators): replaying a recorded
        // identity is NOT reading the live workload, so even if it ever reached a
        // backup's recorder it must not claim `src: inherited`.
        let resolved = resolve_mover(None, Some(&sc_uid(3001)), None, None, None, None);
        let meta = recorded_meta(
            &resolved,
            &InheritOutcome::InheritedFromSnapshot {
                snapshot: "app/pg-b1".into(),
                uid: Some(3001),
                src: RecordedSrc::Inherited,
            },
            None,
        );
        assert_ne!(meta.src, RecordedSrc::Inherited);
        assert_eq!(
            meta.src,
            RecordedSrc::Defaults,
            "no explicit context either"
        );
    }

    #[test]
    fn explicit_displacing_an_inherited_uid_records_src_explicit() {
        // The workload pinned 0 but the recipe's explicit context won with 3001.
        let mover = MoverSpec {
            security_context: Some(sc_uid(3001)),
            ..Default::default()
        };
        let resolved = resolve_mover(None, Some(&sc_uid(3001)), None, None, None, None);
        let meta = recorded_meta(&resolved, &inherited(Some(0), true), Some(&mover));
        assert_eq!(meta.src, RecordedSrc::Explicit);
        assert_eq!(meta.uid, Some(3001));
    }

    #[test]
    fn fallback_on_an_explicit_pod_level_uid_records_src_explicit() {
        // Inheritance failed; the run proceeded on the recipe's explicit
        // POD-level uid (the promotion carries it to the effective identity).
        let psc = PodSecurityContext {
            run_as_user: Some(2000),
            ..Default::default()
        };
        let mover = MoverSpec {
            pod_security_context: Some(psc.clone()),
            ..Default::default()
        };
        let resolved = resolve_mover(None, None, Some(&psc), None, None, None);
        let meta = recorded_meta(
            &resolved,
            &InheritOutcome::Fallback {
                reason: "no pod matches".into(),
            },
            Some(&mover),
        );
        assert_eq!(meta.src, RecordedSrc::Explicit);
        assert_eq!(meta.uid, Some(2000));
    }

    /// #552 follow-up: `privilegedMode: true` never picks a UID. With no pinned UID the
    /// backup runs as the image's non-root user, so the recorded identity stays absent /
    /// `src: defaults` — never a `uid: 0, src: explicit` a later
    /// `inheritSecurityContextFrom: {snapshot: {}}` restore would replay as root.
    #[test]
    fn privileged_mode_without_a_uid_records_no_uid_src_defaults() {
        let mover = MoverSpec {
            privileged_mode: Some(true),
            ..Default::default()
        };
        let resolved = resolve_mover(None, None, None, None, None, None)
            .with_privileged_mode(Some(true), kopiur_api::common::MoverOperation::Backup);
        let meta = recorded_meta(&resolved, &InheritOutcome::NotRequested, Some(&mover));
        assert_eq!(meta.uid, None);
        assert_eq!(meta.src, RecordedSrc::Defaults);
    }

    /// The other half: a recipe that pins `runAsUser: 0` itself and sets `privilegedMode`
    /// records uid 0 attributed to the recipe, as any explicit UID would.
    #[test]
    fn privileged_mode_with_explicit_root_records_uid_zero_src_explicit() {
        let mover = MoverSpec {
            security_context: Some(sc_uid(0)),
            privileged_mode: Some(true),
            ..Default::default()
        };
        let resolved = resolve_mover(None, Some(&sc_uid(0)), None, None, None, None)
            .with_privileged_mode(Some(true), kopiur_api::common::MoverOperation::Backup);
        let meta = recorded_meta(&resolved, &InheritOutcome::NotRequested, Some(&mover));
        assert_eq!(meta.uid, Some(0));
        assert_eq!(meta.src, RecordedSrc::Explicit);
    }

    #[test]
    fn moverdefaults_pinned_uid_records_src_defaults() {
        let defaults = MoverDefaults {
            security_context: Some(sc_uid(2000)),
            ..Default::default()
        };
        let resolved = resolve_mover(Some(&defaults), None, None, None, None, None);
        let meta = recorded_meta(&resolved, &InheritOutcome::NotRequested, None);
        assert_eq!(meta.src, RecordedSrc::Defaults);
        assert_eq!(meta.uid, Some(2000));
    }

    #[test]
    fn nothing_pinned_records_absent_uid_and_src_defaults() {
        // Absent uid = image-determined, recorded honestly (never baked to 65532).
        let resolved = resolve_mover(None, None, None, None, None, None);
        let meta = recorded_meta(&resolved, &InheritOutcome::NotRequested, None);
        assert_eq!(meta.src, RecordedSrc::Defaults);
        assert_eq!(meta.uid, None);
        assert_eq!(meta.gid, None);
        assert_eq!(meta.fs_group, Some(MOVER_NONROOT_ID));
    }

    #[test]
    fn inherit_that_pinned_nothing_over_moverdefaults_records_src_defaults() {
        // pins_identity: false — inheriting was a no-op; moverDefaults' uid is
        // what the mover ran as, and claiming `inherited` would be a lie.
        let defaults = MoverDefaults {
            security_context: Some(sc_uid(2000)),
            ..Default::default()
        };
        let resolved = resolve_mover(Some(&defaults), None, None, None, None, None);
        let meta = recorded_meta(&resolved, &inherited(None, false), None);
        assert_eq!(meta.src, RecordedSrc::Defaults);
        assert_eq!(meta.uid, Some(2000));
    }

    #[test]
    fn gid_records_the_effective_run_as_group() {
        let sc = SecurityContext {
            run_as_user: Some(3001),
            run_as_group: Some(3002),
            ..Default::default()
        };
        let mover = MoverSpec {
            security_context: Some(sc.clone()),
            ..Default::default()
        };
        let resolved = resolve_mover(None, Some(&sc), None, None, None, None);
        let meta = recorded_meta(&resolved, &InheritOutcome::NotRequested, Some(&mover));
        assert_eq!(meta.src, RecordedSrc::Explicit);
        assert_eq!(meta.gid, Some(3002));
    }
}

// --- inherit_verdict: what `inheritSecurityContextFrom` actually achieved. ---
//
// Pure, so every arm is exercised without a cluster. The property that matters most is that
// EVERY requested-inherit path yields a verdict — including the healthy one. An arm that
// returned `None` on success would make the condition write-once-and-stick: a user who fixed
// their recipe would keep a stale `InheritOverridden` forever.

#[cfg(test)]
mod inherit_verdict_tests {
    use super::*;
    use crate::io::InheritOutcome;
    use k8s_openapi::api::core::v1::{PodSecurityContext, SecurityContext};
    use kopiur_api::common::{MoverDefaults, MoverSpec, ResolvedMover, resolve_mover};

    /// A `ResolvedMover` whose effective uid is `uid` (container-level).
    fn resolved_with_uid(uid: Option<i64>) -> ResolvedMover {
        let sc = uid.map(|u| SecurityContext {
            run_as_user: Some(u),
            ..Default::default()
        });
        resolve_mover(None, sc.as_ref(), None, None, None, None)
    }

    fn inherited(uid: Option<i64>, pins_identity: bool) -> InheritOutcome {
        InheritOutcome::Inherited {
            pod: "app-7c9d8f5b6".into(),
            container: Some("app".into()),
            uid,
            pins_identity,
        }
    }

    #[test]
    fn no_inheritance_requested_yields_no_condition_at_all() {
        assert!(
            inherit_verdict(
                &InheritOutcome::NotRequested,
                &resolved_with_uid(None),
                None
            )
            .is_none(),
            "the condition must not appear on recipes that never asked to inherit"
        );
    }

    #[test]
    fn restore_only_snapshot_outcome_is_defensively_ignored_on_backups() {
        // `InheritedFromSnapshot` is restore-only (the variant is admission-rejected
        // on SnapshotPolicy and the backup reconciler passes no recorded source), so
        // the backup verdict must not invent a condition for it — the restore
        // reconciler owns that reporting.
        assert!(
            inherit_verdict(
                &InheritOutcome::InheritedFromSnapshot {
                    snapshot: "app/pg-b1".into(),
                    uid: Some(3001),
                    src: kopiur_api::recorded::RecordedSrc::Inherited,
                },
                &resolved_with_uid(Some(3001)),
                None
            )
            .is_none(),
            "a backup must never report the restore-only recorded-inherit outcome"
        );
    }

    #[test]
    fn a_working_inherit_reports_positively_so_a_stale_warning_clears() {
        // THE STICKY-CONDITION GUARD. If this arm returned None, a user who fixed an
        // InheritOverridden recipe would keep the stale False forever — nothing would flip it.
        let v = inherit_verdict(
            &inherited(Some(1000), true),
            &resolved_with_uid(Some(1000)),
            None,
        )
        .expect("a resolved inherit must still produce a verdict");
        assert!(
            v.ok,
            "inheritance resolved and stuck — this is the healthy state"
        );
        assert_eq!(v.reason, INHERIT_APPLIED_REASON);
        assert!(
            v.message.contains("app-7c9d8f5b6") && v.message.contains("uid 1000"),
            "the positive verdict should name the pod and the identity: {}",
            v.message
        );
    }

    #[test]
    fn groups_only_inherit_is_healthy_not_a_warning() {
        // No UID, but the workload contributed a group — the mover reads 0640 data through the
        // group bit. Legitimate; warning here would flag a working setup.
        let v = inherit_verdict(&inherited(None, true), &resolved_with_uid(None), None).unwrap();
        assert!(v.ok);
        assert_eq!(v.reason, INHERIT_APPLIED_REASON);
    }

    #[test]
    fn inherit_that_pinned_nothing_warns_and_names_the_real_identity() {
        let v = inherit_verdict(&inherited(None, false), &resolved_with_uid(None), None).unwrap();
        assert!(!v.ok);
        assert_eq!(v.reason, INHERIT_PINNED_NO_UID_REASON);
        assert!(
            v.message.contains("its own image's uid 65532"),
            "with no layer pinning a UID the mover really does run as 65532: {}",
            v.message
        );
    }

    #[test]
    fn pinned_nothing_does_not_claim_65532_when_moverdefaults_supplied_a_uid() {
        // The message used to hardcode "runs as its own image's UID 65532". If moverDefaults
        // pins a UID, the mover runs as THAT — saying 65532 would be a plain lie in the very
        // message meant to explain the problem.
        let defaults = MoverDefaults {
            security_context: Some(SecurityContext {
                run_as_user: Some(2000),
                ..Default::default()
            }),
            ..Default::default()
        };
        let resolved = resolve_mover(Some(&defaults), None, None, None, None, None);
        let v = inherit_verdict(&inherited(None, false), &resolved, None).unwrap();
        assert!(!v.ok);
        assert!(
            v.message.contains("uid 2000") && !v.message.contains("65532"),
            "must name the uid the mover actually runs as: {}",
            v.message
        );
    }

    #[test]
    fn an_overridden_inherit_names_the_recipe_when_the_recipe_won() {
        let explicit = MoverSpec {
            security_context: Some(SecurityContext {
                run_as_user: Some(1000),
                ..Default::default()
            }),
            ..Default::default()
        };
        let v = inherit_verdict(
            &inherited(Some(2500), true),
            &resolved_with_uid(Some(1000)),
            Some(&explicit),
        )
        .unwrap();
        assert!(!v.ok);
        assert_eq!(v.reason, INHERIT_OVERRIDDEN_REASON);
        assert!(
            v.message
                .contains("this recipe's explicit mover.securityContext.runAsUser")
                && v.message.contains("Remove mover.securityContext.runAsUser"),
            "{}",
            v.message
        );
    }

    #[test]
    fn moverdefaults_cannot_displace_an_inherited_uid_so_the_verdict_is_healthy() {
        // The matter-server regression, through the REAL fold pipeline: the workload
        // pins uid 2500 at the POD level, moverDefaults pins 1000 at the container
        // level. Pre-fix the moverDefaults value shadowed the inherited one across
        // dimensions and this reported InheritOverridden blaming moverDefaults "by
        // design"; post-fix the inherited identity wins every layer and the verdict is
        // the healthy InheritApplied. (This is also why the moverDefaults message
        // branch was deleted: the state it described is unrepresentable now.)
        let defaults = MoverDefaults {
            security_context: Some(SecurityContext {
                run_as_user: Some(1000),
                ..Default::default()
            }),
            ..Default::default()
        };
        let inherited_psc = PodSecurityContext {
            run_as_user: Some(2500),
            ..Default::default()
        };
        // What resolve_mover_security_contexts produces: inherited ⊂ explicit(unset).
        let (recipe_sc, recipe_psc) =
            kopiur_api::common::merge_context_pair(None, Some(&inherited_psc), None, None);
        let resolved = resolve_mover(
            Some(&defaults),
            recipe_sc.as_ref(),
            recipe_psc.as_ref(),
            None,
            None,
            None,
        );
        let v = inherit_verdict(&inherited(Some(2500), true), &resolved, None).unwrap();
        assert!(v.ok, "the inherited uid won every layer: {}", v.message);
        assert!(v.message.contains("uid 2500"), "{}", v.message);
    }

    #[test]
    fn an_overridden_inherit_names_the_pod_level_field_when_that_is_what_won() {
        // The recipe can displace the inherited uid from either dimension; the remedy
        // must name the field the user actually wrote.
        let explicit = MoverSpec {
            pod_security_context: Some(PodSecurityContext {
                run_as_user: Some(1000),
                ..Default::default()
            }),
            ..Default::default()
        };
        let inherited_sc = SecurityContext {
            run_as_user: Some(2500),
            ..Default::default()
        };
        let (recipe_sc, recipe_psc) = kopiur_api::common::merge_context_pair(
            Some(&inherited_sc),
            None,
            explicit.security_context.as_ref(),
            explicit.pod_security_context.as_ref(),
        );
        let resolved = resolve_mover(
            None,
            recipe_sc.as_ref(),
            recipe_psc.as_ref(),
            None,
            None,
            None,
        );
        let v = inherit_verdict(&inherited(Some(2500), true), &resolved, Some(&explicit)).unwrap();
        assert!(!v.ok);
        assert_eq!(v.reason, INHERIT_OVERRIDDEN_REASON);
        assert!(
            v.message.contains("mover.podSecurityContext.runAsUser"),
            "must name the pod-level field that actually won: {}",
            v.message
        );
    }

    #[test]
    fn a_fallback_names_the_identity_it_stood_in_with() {
        let v = inherit_verdict(
            &InheritOutcome::Fallback {
                reason: "no running workload pod mounts the backup source PVC `data`".into(),
            },
            &resolved_with_uid(Some(1000)),
            None,
        )
        .unwrap();
        assert!(!v.ok);
        assert_eq!(v.reason, INHERIT_FALLBACK_REASON);
        assert!(v.message.contains("uid 1000") && v.message.contains("not tracking the workload"));
    }
}

// --- repository_shaped_failure: the gate on the terminal-failure reverify
// nudge (#345). Truth table: only a repository-shaped failure (the connect op,
// or a RepositoryUnavailable class whatever the op) — or NO failure block at
// all (fail-safe) — may nudge; a source-level failure must not.

mod repository_shaped_failure_gate {
    use super::*;

    fn fb(op: Option<&str>, class: &str) -> FailureBlock {
        FailureBlock {
            kopia_error_class: class.to_string(),
            message: "boom".into(),
            stderr_tail: None,
            exit_code: Some(1),
            retry_recommended: false,
            op: op.map(str::to_string),
        }
    }

    #[test]
    fn no_failure_block_is_fail_safe_true() {
        // A controller-stamped MoverJobFailed with no mover-written failure:
        // no evidence it was source-level, so still nudge.
        assert!(repository_shaped_failure(None));
    }

    #[test]
    fn repository_connect_op_nudges_whatever_the_class() {
        // The connect op is repository-level by definition — even a class the
        // gate wouldn't otherwise care about (NotFound: missing repo path).
        assert!(repository_shaped_failure(Some(&fb(
            Some("repository connect"),
            "NotFound"
        ))));
        assert!(repository_shaped_failure(Some(&fb(
            Some("repository connect"),
            "RepositoryUnavailable"
        ))));
    }

    #[test]
    fn repository_unavailable_class_nudges_whatever_the_op() {
        // A backend that went away mid-backup surfaces on `snapshot create`.
        assert!(repository_shaped_failure(Some(&fb(
            Some("snapshot create"),
            "RepositoryUnavailable"
        ))));
    }

    #[test]
    fn source_level_failures_do_not_nudge() {
        // A broken PVC path (NotFound on `snapshot create`) proves nothing
        // about the backend: the probe would succeed anyway (#345).
        assert!(!repository_shaped_failure(Some(&fb(
            Some("snapshot create"),
            "NotFound"
        ))));
        assert!(!repository_shaped_failure(Some(&fb(
            Some("snapshot create"),
            "SourceError"
        ))));
    }

    #[test]
    fn gate_labels_match_the_producing_enums() {
        // The gate compares against the enums' stable labels; pin the exact
        // strings the mover persists so a label rename cannot silently
        // decouple the gate from what lands in status.failure.
        assert_eq!(
            kopiur_mover::error::KopiaOp::RepositoryConnect.as_str(),
            "repository connect"
        );
        assert_eq!(
            kopiur_kopia::KopiaErrorClass::RepositoryUnavailable.as_str(),
            "RepositoryUnavailable"
        );
    }

    #[test]
    fn mover_failed_message_is_byte_stable_and_names_op_and_class() {
        // Derived only from status.failure fields — repeated reconciles of the
        // same outcome must produce byte-identical text (no status churn).
        let f = fb(Some("repository connect"), "RepositoryUnavailable");
        let msg = mover_failed_message(Some(&f));
        assert_eq!(
            msg,
            "the backup failed (repository connect, RepositoryUnavailable): see \
             status.failure and the mover Job/pod logs"
        );
        assert_eq!(msg, mover_failed_message(Some(&f)), "must be deterministic");
        // No op recorded (a non-kopia mover failure): class only.
        let msg = mover_failed_message(Some(&fb(None, "Unknown")));
        assert_eq!(
            msg,
            "the backup failed (Unknown): see status.failure and the mover Job/pod logs"
        );
        // No failure block at all: the original generic text.
        assert_eq!(
            mover_failed_message(None),
            "the backup failed; see status.failure and the mover Job/pod logs"
        );
    }
}

// --- M5 (#382): missing-source-PVC bounded outcome --------------------------
//
// A Snapshot whose DIRECT source PVC vanished used to retry every 30-60s
// forever. It now parks behind the SourcePvcAvailable=False structural gate
// (stable status bytes, transition-gated Warning Event) and flips to terminal
// Failed once the deadline — anchored on the gate condition's
// lastTransitionTime, stamped once — expires. Every decision here is a pure
// function over fixtures.

mod missing_source_pvc {
    use super::*;
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::{Condition, Time};

    fn cond(type_: &str, status: &str, transition_rfc3339: &str) -> Condition {
        Condition {
            type_: type_.to_string(),
            status: status.to_string(),
            reason: "r".to_string(),
            message: "m".to_string(),
            last_transition_time: Time(transition_rfc3339.parse().expect("fixture timestamp")),
            observed_generation: None,
        }
    }

    fn gate_false(at: &str) -> Condition {
        cond(crate::consts::SOURCE_PVC_AVAILABLE_CONDITION, "False", at)
    }

    #[test]
    fn message_contains_only_the_pvc_identity_and_is_byte_stable() {
        // Stable status bytes: no timestamps, no attempt counters — volatile
        // text self-triggers the primary watch and hot-loops the reconciler.
        let a = source_pvc_missing_message("app", "data");
        let b = source_pvc_missing_message("app", "data");
        assert_eq!(a, b, "two renders must be byte-identical");
        assert!(a.contains("app/data"), "names the PVC: {a}");
        assert!(a.contains("recreate"), "says how to fix: {a}");
        assert!(a.contains("spec.sources"), "offers the policy lever: {a}");
        assert!(
            !a.chars().any(|c| c.is_ascii_digit()),
            "no volatile numerals (timestamps/counters): {a}"
        );
    }

    #[test]
    fn per_caller_mapping_staged_is_transient_direct_is_structural() {
        // The same 404 means different things per claim kind (the gap-audit
        // fix): a vanished operator-staged claim is a restage race (transient,
        // message names the staged claim — never "recreate your PVC"), while a
        // vanished DIRECT source PVC is the parked structural outcome.
        let staged = absent_claim_error(true, "app", "data-stage-abc");
        assert!(matches!(&staged, Error::MissingDependency(_)), "{staged:?}");
        assert_eq!(staged.class(), crate::error::ErrorClass::Transient);
        assert!(staged.to_string().contains("app/data-stage-abc"));
        assert!(staged.to_string().contains("staged"));
        assert!(!staged.to_string().contains("recreate the PVC"));

        let direct = absent_claim_error(false, "app", "data");
        assert!(matches!(&direct, Error::MissingSourcePvc(_)), "{direct:?}");
        assert_eq!(direct.class(), crate::error::ErrorClass::Structural);
        assert!(direct.to_string().contains("app/data"));
    }

    #[test]
    fn missing_since_reads_the_false_gate_transition_time_only() {
        // Anchor = the gate condition's lastTransitionTime, which
        // upsert_condition stamps ONCE (preserved while the status and message
        // stay unchanged) — the preflight `preflightSince` pattern without a
        // new status field.
        assert_eq!(source_pvc_missing_since(&[]), None, "no condition");
        let t = "2026-08-12T10:00:00Z";
        assert_eq!(
            source_pvc_missing_since(&[gate_false(t)]).as_deref(),
            Some(t),
            "False → its transition time"
        );
        let cleared = cond(crate::consts::SOURCE_PVC_AVAILABLE_CONDITION, "True", t);
        assert_eq!(
            source_pvc_missing_since(&[cleared]),
            None,
            "True (cleared) is not an anchor"
        );
        let other = cond("Ready", "False", t);
        assert_eq!(source_pvc_missing_since(&[other]), None, "other conditions");
    }

    #[test]
    fn deadline_expiry_is_a_pure_function_of_anchor_now_and_duration() {
        let deadline = Some(std::time::Duration::from_secs(1800));
        let anchor = "2026-08-12T10:00:00Z";
        let at = |s: &str| {
            chrono::DateTime::parse_from_rfc3339(s)
                .expect("fixture")
                .with_timezone(&chrono::Utc)
        };
        // Not yet.
        assert!(!source_pvc_deadline_expired(
            Some(anchor),
            deadline,
            at("2026-08-12T10:29:59Z")
        ));
        // Exactly at the boundary → expired (>=, matching preflight_expired).
        assert!(source_pvc_deadline_expired(
            Some(anchor),
            deadline,
            at("2026-08-12T10:30:00Z")
        ));
        assert!(source_pvc_deadline_expired(
            Some(anchor),
            deadline,
            at("2026-08-12T11:00:00Z")
        ));
        // No anchor yet (first failing pass): never expired.
        assert!(!source_pvc_deadline_expired(
            None,
            deadline,
            at("2026-08-12T11:00:00Z")
        ));
        // Deadline disabled (`0` → None): park forever, never flip.
        assert!(!source_pvc_deadline_expired(
            Some(anchor),
            None,
            at("2036-08-12T11:00:00Z")
        ));
        // An unparseable anchor never expires (fail-safe: no spurious Failed).
        assert!(!source_pvc_deadline_expired(
            Some("not-a-timestamp"),
            deadline,
            at("2026-08-12T11:00:00Z")
        ));
    }

    #[test]
    fn warning_event_fires_only_on_the_false_transition() {
        let t = "2026-08-12T10:00:00Z";
        // First sighting: no condition yet → publish.
        assert!(should_publish_source_pvc_missing_event(&[]));
        // Already False → steady-state park, do NOT republish every pass.
        assert!(!should_publish_source_pvc_missing_event(&[gate_false(t)]));
        // Recovered (True) then vanished again → a fresh transition → publish.
        let cleared = cond(crate::consts::SOURCE_PVC_AVAILABLE_CONDITION, "True", t);
        assert!(should_publish_source_pvc_missing_event(&[cleared]));
        // Unrelated conditions don't gate it.
        assert!(should_publish_source_pvc_missing_event(&[cond(
            "Ready", "False", t
        )]));
    }

    #[test]
    fn gate_clears_only_when_the_condition_already_exists() {
        let t = "2026-08-12T10:00:00Z";
        // Healthy wire: the condition never existed → no write, byte-identical
        // status for every Snapshot that never hit the gate.
        assert!(!source_pvc_gate_clear_needed(&[]));
        // Parked then recovered → flip it True exactly once.
        assert!(source_pvc_gate_clear_needed(&[gate_false(t)]));
        // Already cleared → no further writes (stable bytes).
        let cleared = cond(crate::consts::SOURCE_PVC_AVAILABLE_CONDITION, "True", t);
        assert!(!source_pvc_gate_clear_needed(&[cleared]));
    }

    #[test]
    fn missing_source_pvc_status_write_matches_the_gate_row() {
        // Pins the GATE_WRITERS contract (io/tests.rs): the park/Failed status
        // write carries exactly the registry row's type/polarity/reason, so
        // `kubectl kopiur doctor` sees the park (#359).
        let gate = &kopiur_api::gates::SOURCE_PVC_MISSING_GATE;
        assert_eq!(
            gate.condition,
            crate::consts::SOURCE_PVC_AVAILABLE_CONDITION
        );
        assert_eq!(gate.reason, crate::consts::SOURCE_PVC_MISSING_REASON);
        assert!(!gate.blocked_is_true(), "SourcePvcAvailable=False blocks");
        let backup = super::dummy_backup();
        let status = snapshot_ready_status_with_condition(
            &backup,
            SnapshotPhase::Pending,
            crate::consts::SOURCE_PVC_MISSING_REASON,
            &source_pvc_missing_message("app", "data"),
            crate::consts::SOURCE_PVC_AVAILABLE_CONDITION,
            false,
        );
        let conds = status["conditions"].as_array().expect("conditions");
        let written = conds
            .iter()
            .find(|c| c["type"] == gate.condition)
            .expect("the gate condition is in the write");
        assert_eq!(written["status"], gate.blocked_status);
        assert_eq!(written["reason"], gate.reason);
    }
}

// --- moverDefaults podLabels/podAnnotations reach a backup mover pod (M6) ---
//
// The reconciler's own Job-build path is async + kube IO, so this pins the pure
// DATA PATH it is made of, end to end and in the same order: the repository's
// `moverDefaults` → `resolve_mover` → the `MoverJobInputs` fields the backup
// site sets → `build_job`. A field dropped at any link fails here.

/// Render a mover Job the way a reconciler does — the real label set from that
/// site's own label builder, through the real `build_job`.
fn render_mover_job(
    labels: BTreeMap<String, String>,
    resolved_mover: &kopiur_api::common::ResolvedMover,
) -> k8s_openapi::api::batch::v1::Job {
    render_mover_job_for_snapshot(labels, resolved_mover, "db-1", "job-1")
}

fn render_mover_job_for_snapshot(
    labels: BTreeMap<String, String>,
    resolved_mover: &kopiur_api::common::ResolvedMover,
    snapshot: &str,
    job_name: &str,
) -> k8s_openapi::api::batch::v1::Job {
    use kopiur_mover::jobs::{JobLimits, MoverJobInputs, build_job};
    let mut ws = sample_backup_work_spec();
    ws.target_ref.name = snapshot.to_string();
    build_job(&MoverJobInputs {
        name: job_name,
        namespace: "prod",
        owner: kopiur_mover::jobs::owner_ref("Snapshot", snapshot, "uid-1"),
        work_spec: &ws,
        image: "ghcr.io/kopiur/mover:test",
        image_pull_policy: None,
        image_pull_secrets: &[],
        limits: JobLimits::default(),
        resources: resolved_mover.resources.clone(),
        security_context: resolved_mover.security_context.clone(),
        pod_security_context: resolved_mover.pod_security_context.clone(),
        node_selector: resolved_mover.node_selector.clone(),
        tolerations: resolved_mover.tolerations.clone(),
        affinity: resolved_mover.affinity.clone(),
        pod_labels: resolved_mover.pod_labels.clone(),
        pod_annotations: resolved_mover.pod_annotations.clone(),
        labels,
        source_volume: None,
        repo_volume: None,
        creds_secrets: Vec::new(),
        result_configmap: None,
        service_account: None,
        passthrough_env: Vec::new(),
        extra_env: Vec::new(),
        annotations: BTreeMap::new(),
        cache_volume: Default::default(),
        scratch_volume: None,
        readiness_exec: None,
    })
    .expect("the Job builds")
}

/// #552: a `privilegedMode: true` root mover's rendered container must actually carry the
/// capabilities that let root bypass permission checks — added on top of `drop: [ALL]` —
/// or it is uid 0 with no power over a `0660` file owned by someone else. Pinned through
/// the same `resolve_mover` → `with_privileged_mode` → `build_job` path the backup and
/// restore reconcilers take.
#[test]
fn privileged_mode_root_mover_job_carries_the_operation_capabilities() {
    use k8s_openapi::api::core::v1::SecurityContext;
    use kopiur_api::common::MoverOperation;
    let root = SecurityContext {
        run_as_user: Some(0),
        run_as_non_root: Some(false),
        ..Default::default()
    };
    let cases: [(MoverOperation, Option<bool>, &[&str]); 4] = [
        (MoverOperation::Backup, Some(true), &["DAC_OVERRIDE"]),
        (
            MoverOperation::Restore,
            Some(true),
            &["CHOWN", "DAC_OVERRIDE", "FOWNER", "FSETID"],
        ),
        (MoverOperation::Backup, None, &[]),
        (MoverOperation::Restore, None, &[]),
    ];
    for (op, privileged_mode, want) in cases {
        let resolved = kopiur_api::common::resolve_mover(None, Some(&root), None, None, None, None)
            .with_privileged_mode(privileged_mode, op);
        let job = render_mover_job(BTreeMap::new(), &resolved);
        let sc = job
            .spec
            .as_ref()
            .expect("spec")
            .template
            .spec
            .as_ref()
            .expect("pod spec")
            .containers[0]
            .security_context
            .clone()
            .expect("container securityContext");
        assert_eq!(sc.run_as_user, Some(0), "{op:?}");
        assert_eq!(sc.run_as_non_root, Some(false), "{op:?}");
        let caps = sc.capabilities.expect("capabilities");
        assert_eq!(caps.drop, Some(vec!["ALL".to_string()]), "{op:?}");
        let added = caps.add.unwrap_or_default();
        assert_eq!(
            added,
            want.iter().map(|c| c.to_string()).collect::<Vec<_>>(),
            "{op:?} {privileged_mode:?}"
        );
    }
}

/// #552 follow-up: `privilegedMode` with no pinned UID renders exactly the hardened
/// non-root Job it would without `privilegedMode` — no capabilities, no `runAsUser`,
/// `runAsNonRoot: true` kept.
#[test]
fn privileged_mode_without_a_uid_renders_the_unprivileged_container() {
    use kopiur_api::common::MoverOperation;
    for op in [MoverOperation::Backup, MoverOperation::Restore] {
        let plain = kopiur_api::common::resolve_mover(None, None, None, None, None, None);
        let privileged = plain.clone().with_privileged_mode(Some(true), op);
        let sc_of = |r: &kopiur_api::common::ResolvedMover| {
            render_mover_job(BTreeMap::new(), r)
                .spec
                .expect("spec")
                .template
                .spec
                .expect("pod spec")
                .containers[0]
                .security_context
                .clone()
                .expect("container securityContext")
        };
        let sc = sc_of(&privileged);
        assert_eq!(sc, sc_of(&plain), "{op:?}");
        assert_eq!(sc.run_as_user, None, "{op:?}");
        assert_eq!(sc.run_as_non_root, Some(true), "{op:?}");
        assert!(
            sc.capabilities
                .and_then(|c| c.add)
                .unwrap_or_default()
                .is_empty(),
            "{op:?}"
        );
    }
}

fn rendered_labels(job: &k8s_openapi::api::batch::v1::Job) -> BTreeMap<String, String> {
    job.metadata.labels.clone().unwrap_or_default()
}

fn rendered_pod_labels(job: &k8s_openapi::api::batch::v1::Job) -> BTreeMap<String, String> {
    job.spec
        .as_ref()
        .expect("spec")
        .template
        .metadata
        .as_ref()
        .expect("pod template metadata")
        .labels
        .clone()
        .unwrap_or_default()
}

/// The one repository every pool-label assertion below is keyed to, in the
/// NORMALIZED form `ResolvedRepository::repository_ref` produces.
fn pool_repo_ref() -> kopiur_api::common::RepositoryRef {
    resolved_s3_repo().repository_ref()
}

// --- POOL LABEL: presence on the backup site, absence on excluded sites ----
//
// These render each reconciler's OWN label builder (`backup_job_labels`,
// `batch_job_labels`, `maintenance_job_labels` — the exact functions the
// reconcilers call) through the real `build_job`, so the assertion is about
// the Job a reconciler actually produces, not about `pool::repo_pool_label`
// in isolation.

#[test]
fn a_rendered_backup_job_carries_the_pool_label_on_both_job_and_pod() {
    use kopiur_api::consts::REPO_POOL_LABEL;

    let repo_ref = pool_repo_ref();
    let cfg = config_with_source(
        "media",
        kopiur_api::snapshot_policy::Source {
            pvc: None,
            pvc_selector: None,
            nfs: Some(kopiur_api::backend::NfsVolume {
                server: "expanse.internal".into(),
                path: "/mnt/eros/Media".into(),
            }),
            source_path_override: None,
            source_path_strategy: None,
            ..Default::default()
        },
    );
    let labels = backup_job_labels(&cfg, Origin::Scheduled, &repo_ref);
    let resolved_mover = kopiur_api::common::resolve_mover(None, None, None, None, None, None);
    let job = render_mover_job(labels, &resolved_mover);

    let expected = crate::naming::repo_label(&repo_ref);
    assert_eq!(
        rendered_labels(&job)
            .get(REPO_POOL_LABEL)
            .map(String::as_str),
        Some(expected.as_str()),
        "the backup Job must be countable in its repository's pool",
    );
    assert_eq!(
        rendered_pod_labels(&job)
            .get(REPO_POOL_LABEL)
            .map(String::as_str),
        Some(expected.as_str()),
        "...and so must its pod",
    );
    // The value is the RESOLVED repository's hash, not a raw-spec-ref hash: a
    // `namespace: None` ref would land this run in a pool of its own.
    let denormalized = kopiur_api::common::RepositoryRef {
        namespace: None,
        ..repo_ref.clone()
    };
    assert_ne!(expected, crate::naming::repo_label(&denormalized));
}

#[test]
fn a_rendered_snapdel_batch_job_carries_no_pool_label() {
    use kopiur_api::consts::REPO_POOL_LABEL;

    let repo_ref = pool_repo_ref();
    let labels = batch_job_labels(&repo_ref);
    let resolved_mover = kopiur_api::common::resolve_mover(None, None, None, None, None, None);
    let job = render_mover_job(labels, &resolved_mover);

    assert!(
        !rendered_labels(&job).contains_key(REPO_POOL_LABEL),
        "a batch delete must not compete with backups for the pool: {:?}",
        rendered_labels(&job),
    );
    assert!(!rendered_pod_labels(&job).contains_key(REPO_POOL_LABEL));
    // It DOES carry the repo hash under its own key — the two labels share a
    // value shape, so this pins that they are not the same label.
    assert_eq!(
        rendered_labels(&job)
            .get(crate::consts::DELETE_REPO_LABEL)
            .map(String::as_str),
        Some(crate::naming::repo_label(&repo_ref).as_str()),
    );
}

#[test]
fn a_rendered_maintenance_job_carries_no_pool_label() {
    use kopiur_api::consts::REPO_POOL_LABEL;

    // Maintenance is the CURE for an overloaded repository; parking it behind a
    // saturated backup pool would make a struggling repo unmaintainable.
    let labels = crate::maintenance::maintenance_job_labels("nas-maint");
    let resolved_mover = kopiur_api::common::resolve_mover(None, None, None, None, None, None);
    let job = render_mover_job(labels, &resolved_mover);

    assert!(
        !rendered_labels(&job).contains_key(REPO_POOL_LABEL),
        "{:?}",
        rendered_labels(&job),
    );
    assert!(!rendered_pod_labels(&job).contains_key(REPO_POOL_LABEL));
}

#[test]
fn backup_mover_defaults_pod_metadata_reaches_the_pod_template() {
    use kopiur_mover::jobs::{JobLimits, MoverJobInputs, build_job};

    // Typed the cluster's way: JSON value -> typed (never YAML straight
    // into a typed value; see CLAUDE.md).
    let defaults: kopiur_api::common::MoverDefaults = serde_json::from_value(serde_json::json!({
        "podLabels": { "kueue.x-k8s.io/queue-name": "backups" },
        "podAnnotations": { "sidecar.istio.io/inject": "false" },
    }))
    .expect("valid moverDefaults");
    // Exactly what `build_backup_run` calls (recipe layers absent here).
    let resolved_mover =
        kopiur_api::common::resolve_mover(Some(&defaults), None, None, None, None, None);

    // ... and exactly the two fields the backup site threads into the Job build.
    let ws = sample_backup_work_spec();
    let job = build_job(&MoverJobInputs {
        name: "db-1",
        namespace: "prod",
        owner: kopiur_mover::jobs::owner_ref("Snapshot", "db-1", "uid-1"),
        work_spec: &ws,
        image: "ghcr.io/kopiur/mover:test",
        image_pull_policy: None,
        image_pull_secrets: &[],
        limits: JobLimits::default(),
        resources: resolved_mover.resources.clone(),
        security_context: resolved_mover.security_context.clone(),
        pod_security_context: resolved_mover.pod_security_context.clone(),
        node_selector: resolved_mover.node_selector.clone(),
        tolerations: resolved_mover.tolerations.clone(),
        affinity: resolved_mover.affinity.clone(),
        pod_labels: resolved_mover.pod_labels.clone(),
        pod_annotations: resolved_mover.pod_annotations.clone(),
        labels: BTreeMap::new(),
        source_volume: None,
        repo_volume: None,
        creds_secrets: Vec::new(),
        result_configmap: None,
        service_account: None,
        passthrough_env: Vec::new(),
        extra_env: Vec::new(),
        annotations: BTreeMap::new(),
        cache_volume: Default::default(),
        scratch_volume: None,
        readiness_exec: None,
    })
    .expect("the Job builds");

    let pod_meta = job
        .spec
        .as_ref()
        .expect("spec")
        .template
        .metadata
        .as_ref()
        .expect("pod template metadata");
    assert_eq!(
        pod_meta
            .labels
            .as_ref()
            .and_then(|l| l.get("kueue.x-k8s.io/queue-name"))
            .map(String::as_str),
        Some("backups"),
        "moverDefaults.podLabels must reach the mover POD",
    );
    assert_eq!(
        job.metadata
            .labels
            .as_ref()
            .and_then(|l| l.get("kueue.x-k8s.io/queue-name"))
            .map(String::as_str),
        Some("backups"),
        "...and the Job, so a Job-level controller can select it",
    );
    assert_eq!(
        pod_meta
            .annotations
            .as_ref()
            .and_then(|a| a.get("sidecar.istio.io/inject"))
            .map(String::as_str),
        Some("false"),
        "moverDefaults.podAnnotations must reach the mover POD",
    );
    assert!(
        job.metadata.annotations.is_none(),
        "...and must NOT be mirrored onto the Job",
    );
}

/// A minimal backup work spec for the Job-build assertion above.
fn sample_backup_work_spec() -> kopiur_mover::workspec::MoverWorkSpec {
    use kopiur_mover::workspec::{
        MoverOptions, MoverWorkSpec, Operation, RepositoryConnect, ResolvedIdentity, SnapshotOp,
        TargetRef,
    };
    MoverWorkSpec {
        version: 1,
        operation: Operation::Snapshot(SnapshotOp {
            stdin: None,
            source_path: "/data".into(),
            tags: BTreeMap::new(),
            policy: Default::default(),
            fail_fast: None,
            upload_limit_mb: None,
            force_hash_percent: None,
            create_extra_args: vec![],
            description: None,
        }),
        identity: ResolvedIdentity {
            username: "db".into(),
            hostname: "prod".into(),
            source_path: "/data".into(),
        },
        repository: RepositoryConnect::Filesystem {
            path: "/repo".into(),
        },
        target_ref: TargetRef {
            api_version: crate::consts::API_VERSION.into(),
            kind: "Snapshot".into(),
            name: "db-1".into(),
            namespace: "prod".into(),
            claim_key: None,
        },
        hook_plan: Default::default(),
        options: MoverOptions::default(),
        cache: Default::default(),
        throttle: Default::default(),
    }
}

// --- Repository mover-Job pool gate (M3) -------------------------------------

/// A `Snapshot` whose status carries `conditions` and `phase`.
fn backup_with_status(phase: Option<&str>, conditions: serde_json::Value) -> Snapshot {
    let mut b = dummy_backup();
    b.metadata.namespace = Some("apps".into());
    b.metadata.generation = Some(1);
    let mut status = serde_json::json!({ "conditions": conditions });
    if let Some(p) = phase {
        status["phase"] = serde_json::Value::String(p.to_string());
    }
    b.status = Some(serde_json::from_value(status).expect("status fixture"));
    b
}

fn slot_condition(status: &str, reason: &str) -> serde_json::Value {
    serde_json::json!([{
        "type": "RepositorySlotAvailable",
        "status": status,
        "reason": reason,
        "message": "waiting for a mover slot on Repository apps/nas: 1/1 jobs running; \
                    restores are never held",
        "lastTransitionTime": "2026-01-01T00:00:00Z",
    }])
}

#[test]
fn the_pool_gate_runs_only_at_first_launch() {
    use kopiur_api::snapshot::SnapshotPhase as P;
    // Gated: no status yet, or explicitly Pending.
    assert!(should_run_pool_gate(None));
    assert!(should_run_pool_gate(Some(&P::Pending)));
    // NOT gated. `Running` is the load-bearing one: a resumed run already held
    // a slot, and re-queuing it behind the backups that started after it both
    // demotes a live backup to Pending and can hold the resume indefinitely.
    for phase in [
        P::Running,
        P::Succeeded,
        P::Failed,
        P::Deleting,
        P::Discovered,
        P::Unchanged,
        P::Unknown("FromTheFuture".into()),
    ] {
        assert!(!should_run_pool_gate(Some(&phase)), "{phase:?}");
    }
}

#[test]
fn the_pool_gate_and_preflight_gate_agree_on_which_phases_launch() {
    // Both answer "is this a FIRST launch?", so a divergence would mean one
    // gate re-opening on a phase the other considers in-flight — exactly the
    // shape that would re-gate a resumed Running backup.
    use kopiur_api::snapshot::SnapshotPhase as P;
    for phase in [
        None,
        Some(P::Pending),
        Some(P::Running),
        Some(P::Succeeded),
        Some(P::Failed),
        Some(P::Deleting),
        Some(P::Discovered),
        Some(P::Unchanged),
        Some(P::Unknown("x".into())),
    ] {
        assert_eq!(
            should_run_pool_gate(phase.as_ref()),
            should_run_preflight(phase.as_ref()),
            "{phase:?}"
        );
    }
}

#[test]
fn a_failed_run_retried_through_pending_consults_the_gate() {
    use kopiur_api::snapshot::SnapshotPhase as P;
    // A retry is a NEW Snapshot (that is how a retry happens — see
    // `RunDecision::TerminalFailed`), so it arrives at the creation path with
    // no phase or `Pending` and MUST be admitted through the pool like any
    // other launch — a retry storm behind a saturated backend is precisely what
    // the cap exists to bound.
    assert!(should_run_pool_gate(Some(&P::Pending)));
    // While the CR still SAYS Failed it mints no Job at all
    // (`RunDecision::TerminalFailed`), so the gate correctly stays out of it.
    assert!(!should_run_pool_gate(Some(&P::Failed)));
    assert_eq!(run_decision(Some(&P::Failed)), RunDecision::TerminalFailed);
    assert_eq!(run_decision(Some(&P::Pending)), RunDecision::Run);
}

#[test]
fn the_heal_is_needed_only_when_a_park_is_actually_standing() {
    // "Only if present": a Snapshot that was never parked must not grow a
    // condition it never had, so its status stays byte-identical to a build
    // without the pool gate.
    let parked = backup_with_status(Some("Pending"), slot_condition("False", "WaitingForSlot"));
    assert!(crate::pool::slot_gate_is_false(
        &parked.status.as_ref().unwrap().conditions
    ));

    let admitted = backup_with_status(Some("Running"), slot_condition("True", "SlotAcquired"));
    assert!(!crate::pool::slot_gate_is_false(
        &admitted.status.as_ref().unwrap().conditions
    ));

    let never_parked = backup_with_status(Some("Pending"), serde_json::json!([]));
    assert!(!crate::pool::slot_gate_is_false(
        &never_parked.status.as_ref().unwrap().conditions
    ));
}

#[test]
fn the_park_status_pins_the_repository_and_parks_at_pending() {
    let backup = backup_with_status(Some("Pending"), serde_json::json!([]));
    let pinned = RepositoryRef {
        kind: RepositoryKind::Repository,
        name: "nas".into(),
        namespace: Some("apps".into()),
    };
    let status = park_status(&backup, "waiting for a mover slot", &pinned);
    assert_eq!(status["phase"], "Pending");
    // The pin is what makes a queued run attributable — the gauge labels from
    // it, and it is the only place `kubectl get -o yaml` names the repository.
    assert_eq!(status["resolved"]["repository"]["name"], "nas");
    assert_eq!(status["resolved"]["repository"]["namespace"], "apps");
    let conds = status["conditions"].as_array().expect("conditions");
    let slot = conds
        .iter()
        .find(|c| c["type"] == "RepositorySlotAvailable")
        .expect("the slot condition is written");
    assert_eq!(slot["status"], "False");
    assert_eq!(slot["reason"], "WaitingForSlot");
}

#[test]
fn a_second_identical_parked_pass_is_a_no_op_status_patch() {
    // The hot-loop guard: a queue may last minutes, and a status write that
    // differed between identical passes would bump `resourceVersion`,
    // re-trigger the primary watch and spin the reconciler for the whole wait.
    let pinned = RepositoryRef {
        kind: RepositoryKind::Repository,
        name: "nas".into(),
        namespace: Some("apps".into()),
    };
    let message = crate::pool::waiting_for_slot_message(
        "Repository",
        "apps/nas",
        1,
        1,
        crate::pool::PoolCaps {
            repo: std::num::NonZeroUsize::new(1),
            global: None,
        },
    );

    // Pass 1 over a fresh Snapshot.
    let first = backup_with_status(Some("Pending"), serde_json::json!([]));
    let desired = park_status(&first, &message, &pinned);

    // Pass 2 sees the status pass 1 wrote.
    let mut second = first.clone();
    let mut status_json = serde_json::to_value(second.status.as_ref().unwrap()).unwrap();
    for (k, v) in desired.as_object().unwrap() {
        status_json[k] = v.clone();
    }
    second.status = Some(serde_json::from_value(status_json.clone()).expect("round-trip"));

    let again = park_status(&second, &message, &pinned);
    assert!(
        io::status_patch_is_noop(Some(&status_json), &again),
        "an unchanged park must not write:\ncurrent={status_json}\ndesired={again}"
    );
    // And the repository pin is dropped from the second body entirely, since it
    // already matches — that is what keeps the comparison honest for a run that
    // later stamps a FULLER `resolved` block.
    assert!(again.get("resolved").is_none(), "{again}");
}

#[test]
fn the_park_status_restamps_the_pin_when_the_repository_changed() {
    // A fan-out child re-pinned to a different repository must not keep
    // advertising the old one while it queues.
    let old = RepositoryRef {
        kind: RepositoryKind::Repository,
        name: "old".into(),
        namespace: Some("apps".into()),
    };
    let new = RepositoryRef {
        kind: RepositoryKind::Repository,
        name: "new".into(),
        namespace: Some("apps".into()),
    };
    let mut backup = backup_with_status(Some("Pending"), serde_json::json!([]));
    let mut status_json = serde_json::to_value(backup.status.as_ref().unwrap()).unwrap();
    status_json["resolved"] = serde_json::json!({ "repository": old });
    backup.status = Some(serde_json::from_value(status_json).expect("round-trip"));

    let status = park_status(&backup, "waiting", &new);
    assert_eq!(status["resolved"]["repository"]["name"], "new");
}

#[test]
fn the_heal_preserves_conditions_written_between_the_gate_and_the_job() {
    // The audit-critical ordering. `fold_slot_heal` seeds from a LIVE re-read,
    // so the array it produces still carries whatever the staging/credential
    // writers put there after the gate ran. Seeding from the reconcile's stale
    // copy instead would erase those AND resurrect the stale `False` onto a
    // Snapshot whose Job is now running — a launched backup permanently
    // reporting that it is queued.
    let live_conditions: Vec<Condition> = serde_json::from_value(serde_json::json!([
        {
            "type": "RepositorySlotAvailable",
            "status": "False",
            "reason": "WaitingForSlot",
            "message": "waiting for a mover slot",
            "lastTransitionTime": "2026-01-01T00:00:00Z",
        },
        {
            // Written by the staging path AFTER the gate admitted this run.
            "type": "SourceStaged",
            "status": "True",
            "reason": "SourceStaged",
            "message": "the source was staged",
            "lastTransitionTime": "2026-01-01T00:00:05Z",
        },
    ]))
    .expect("conditions fixture");

    let healed = io::upsert_condition(
        &live_conditions,
        crate::consts::REPOSITORY_SLOT_AVAILABLE_CONDITION,
        true,
        crate::consts::SLOT_ACQUIRED_REASON,
        "holding a mover slot on Repository apps/nas",
        Some(1),
    );
    let slot = healed
        .iter()
        .find(|c| c.type_ == "RepositorySlotAvailable")
        .expect("the slot condition survives");
    assert_eq!(slot.status, "True");
    assert_eq!(slot.reason, "SlotAcquired");
    assert!(
        healed.iter().any(|c| c.type_ == "SourceStaged"),
        "the interleaved writer's condition must survive the heal: {healed:?}"
    );
    // Order-stable: the heal replaces in place, so the array does not churn.
    assert_eq!(healed[0].type_, "RepositorySlotAvailable");
    assert_eq!(healed[1].type_, "SourceStaged");
}

/// The fixture for the in-flight heal window: a Snapshot the Job-creation patch
/// FAILED on — the Job exists (so later passes return at the "Job exists,
/// non-terminal" arm and never see the pool gate again), but the CR still
/// carries the park.
fn in_flight_backup(phase: &str, conditions: serde_json::Value) -> Snapshot {
    let mut backup = backup_with_status(Some(phase), conditions);
    let mut status_json = serde_json::to_value(backup.status.as_ref().unwrap()).unwrap();
    status_json["resolved"] = serde_json::json!({
        "repository": RepositoryRef {
            kind: RepositoryKind::Repository,
            name: "nas".into(),
            namespace: Some("apps".into()),
        }
    });
    backup.status = Some(serde_json::from_value(status_json).expect("round-trip"));
    backup
}

#[test]
fn an_in_flight_run_heals_a_park_the_job_creation_patch_left_standing() {
    // The window: `apply_mover_objects` succeeded, the Job-creation status patch
    // did not. Without the in-flight heal NOTHING ever clears the park — the
    // reconcile returns at the "Job exists, non-terminal" arm forever, the
    // `kopiur_snapshot_waiting_for_slot` gauge counts a RUNNING backup as
    // queued, `KopiurSnapshotWaitingForSlot` false-pages at 30m, and
    // `concurrencyPolicy: Replace` reads the child as parked and stalls at
    // `ReplacementHeld`.
    let backup = in_flight_backup("Running", slot_condition("False", "WaitingForSlot"));

    let pinned = in_flight_heal_target(&backup)
        .expect("a Running Snapshot with a standing park must be healed");
    // Healed against the repository the park/Job-creation writers PINNED, so no
    // recipe resolution is needed on this path.
    assert_eq!(pinned.name, "nas");
    assert_eq!(pinned.namespace.as_deref(), Some("apps"));

    let healed = slot_heal_conditions(
        &backup.status.as_ref().unwrap().conditions,
        &pinned,
        backup.meta().generation,
    )
    .expect("a standing park produces a heal patch");
    let slot = healed
        .iter()
        .find(|c| c.type_ == crate::consts::REPOSITORY_SLOT_AVAILABLE_CONDITION)
        .expect("the slot condition is rewritten");
    assert_eq!(slot.status, "True");
    assert_eq!(slot.reason, crate::consts::SLOT_ACQUIRED_REASON);
    assert_eq!(slot.message, "holding a mover slot on Repository apps/nas");
}

#[test]
fn a_clean_in_flight_run_does_no_work_at_all() {
    // The zero-cost half of the contract. A backup that was never parked (or was
    // already healed) must not trigger the live re-read, must not patch, and must
    // leave its status byte-identical to a build without the pool gate.
    for conditions in [
        slot_condition("True", "SlotAcquired"),
        serde_json::json!([]),
    ] {
        let backup = in_flight_backup("Running", conditions);
        assert!(
            in_flight_heal_target(&backup).is_none(),
            "no park is standing, so the heal must short-circuit before any IO: {:?}",
            backup.status
        );
        // And the pure core agrees: nothing to write, so no patch body exists.
        let pinned = RepositoryRef {
            kind: RepositoryKind::Repository,
            name: "nas".into(),
            namespace: Some("apps".into()),
        };
        assert!(
            slot_heal_conditions(
                &backup.status.as_ref().unwrap().conditions,
                &pinned,
                backup.meta().generation,
            )
            .is_none()
        );
    }
}

#[test]
fn the_in_flight_heal_needs_the_pinned_repository() {
    // Belt-and-braces: both the park write and the Job-creation patch pin
    // `resolved.repository`, so a standing park without one is unreachable — but
    // if it ever happened we leave the condition alone rather than guessing a
    // repository into a user-visible message.
    let backup = backup_with_status(Some("Running"), slot_condition("False", "WaitingForSlot"));
    assert!(
        backup
            .status
            .as_ref()
            .and_then(|s| s.resolved.as_ref())
            .and_then(|r| r.repository.as_ref())
            .is_none()
    );
    assert!(in_flight_heal_target(&backup).is_none());
}

// --- Snapshot.spec.mover: per-run override over the policy's (#464) --------

/// A `Snapshot` carrying a per-run `mover`, decoded the cluster's way.
fn backup_with_mover(mover_json: serde_json::Value) -> Snapshot {
    let mut backup = dummy_backup();
    backup.spec.mover = Some(serde_json::from_value(mover_json).expect("valid MoverSpec JSON"));
    backup
}

#[test]
fn build_backup_run_lets_a_snapshot_mover_cache_win_the_per_run_budgets() {
    use kopiur_api::snapshot_policy::{PvcSource, Source};
    let mut cfg = config_with_source(
        "pg",
        Source {
            pvc: Some(PvcSource {
                name: "data".into(),
            }),
            ..Default::default()
        },
    );
    // The shared recipe's budgets.
    cfg.spec.mover = Some(
        serde_json::from_value(serde_json::json!({
            "cache": { "capacity": "8Gi", "contentCacheSizeMb": 4096, "metadataCacheSizeMb": 512 },
        }))
        .expect("valid MoverSpec"),
    );
    let repo = resolved_s3_repo();

    // No per-run override → the recipe's budgets, exactly as before this feature.
    let (ws, ..) = build_backup_run(&dummy_backup(), &cfg, &repo, "ns", "pg").unwrap();
    assert_eq!(ws.cache.content_cache_size_mb, Some(4096));
    assert_eq!(ws.cache.metadata_cache_size_mb, Some(512));

    // A one-shot raising only `contentCacheSizeMb` wins that field and inherits the
    // rest — the whole point of a partial per-run override on a GitOps-managed recipe.
    let backup = backup_with_mover(serde_json::json!({
        "cache": { "contentCacheSizeMb": 16384 },
    }));
    let (ws, ..) = build_backup_run(&backup, &cfg, &repo, "ns", "pg").unwrap();
    assert_eq!(ws.cache.content_cache_size_mb, Some(16384));
    assert_eq!(ws.cache.metadata_cache_size_mb, Some(512));
}

/// #613: a capacity with no budgets used to hand kopia nothing (its multi-GiB
/// defaults), so the cache outgrew a small volume. Now the budgets default to a
/// share of the capacity the run's volume actually has.
#[test]
fn build_backup_run_defaults_cache_budgets_to_a_share_of_capacity() {
    let cfg = policy_with_mover(serde_json::json!({ "cache": { "capacity": "2Gi" } }));
    let (ws, ..) =
        build_backup_run(&dummy_backup(), &cfg, &resolved_s3_repo(), "ns", "pg").unwrap();
    // 2048MiB × 60% / 15%.
    assert_eq!(ws.cache.content_cache_size_mb, Some(1228));
    assert_eq!(ws.cache.metadata_cache_size_mb, Some(307));
}

/// #613: percent budgets resolve against the capacity of the volume the run
/// mounts — for an Ephemeral cache that includes a per-run `capacity` override.
#[test]
fn build_backup_run_resolves_percent_budgets_against_the_mounted_volume() {
    let cfg = policy_with_mover(serde_json::json!({
        "cache": {
            "capacity": "2Gi",
            "contentCacheSize": { "percent": 63 },
            "metadataCacheSize": { "percent": 12 },
        },
    }));
    let repo = resolved_s3_repo();
    let (ws, ..) = build_backup_run(&dummy_backup(), &cfg, &repo, "ns", "pg").unwrap();
    assert_eq!(ws.cache.content_cache_size_mb, Some(1290));
    assert_eq!(ws.cache.metadata_cache_size_mb, Some(245));

    // A one-shot doubling the (ephemeral) volume doubles the budgets with it.
    let backup = backup_with_mover(serde_json::json!({ "cache": { "capacity": "4Gi" } }));
    let (ws, ..) = build_backup_run(&backup, &cfg, &repo, "ns", "pg").unwrap();
    assert_eq!(ws.cache.content_cache_size_mb, Some(2580));
    assert_eq!(ws.cache.metadata_cache_size_mb, Some(491));
}

/// #613: a merged config that cannot be resolved (a percent with no capacity on
/// any layer) refuses the run with a Validation error naming the field — never a
/// silent fall back to kopia's unbounded defaults.
#[test]
fn build_backup_run_refuses_a_percent_budget_with_no_capacity_anywhere() {
    let cfg = policy_with_mover(serde_json::json!({
        "cache": { "contentCacheSize": { "percent": 50 } },
    }));
    let err = build_backup_run(&dummy_backup(), &cfg, &resolved_s3_repo(), "ns", "pg")
        .expect_err("an unresolvable percent must refuse the run");
    let msg = err.to_string();
    assert!(matches!(err, crate::error::Error::Validation(_)), "{msg}");
    assert!(
        msg.contains("contentCacheSize") && msg.contains("capacity"),
        "{msg}"
    );
}

/// #613: the resolved budgets are pinned on the Snapshot.
#[test]
fn resolved_run_status_pins_the_resolved_cache() {
    let cfg = policy_with_mover(serde_json::json!({ "cache": { "capacity": "10Gi" } }));
    let (ws, ..) =
        build_backup_run(&dummy_backup(), &cfg, &resolved_s3_repo(), "ns", "pg").unwrap();
    let cache = kopiur_api::common::ResolvedCache {
        capacity: Some("10Gi".into()),
        content_cache_size_mb: ws.cache.content_cache_size_mb,
        metadata_cache_size_mb: ws.cache.metadata_cache_size_mb,
        claim: None,
    };
    let resolved = resolved_run_status(
        &cfg,
        "ns",
        &ws,
        kopiur_api::single_repository_ref(&cfg.spec).unwrap(),
        cache.clone(),
    );
    assert_eq!(resolved.cache, Some(cache));
    let v = serde_json::to_value(&resolved).unwrap();
    assert_eq!(v["cache"]["contentCacheSizeMb"], 6144);
    assert_eq!(v["cache"]["metadataCacheSizeMb"], 1536);
}

/// A `SnapshotPolicy` with one PVC source and the given `mover` JSON.
fn policy_with_mover(mover_json: serde_json::Value) -> SnapshotPolicy {
    use kopiur_api::snapshot_policy::{PvcSource, Source};
    let mut cfg = config_with_source(
        "pg",
        Source {
            pvc: Some(PvcSource {
                name: "data".into(),
            }),
            ..Default::default()
        },
    );
    cfg.spec.mover = Some(serde_json::from_value(mover_json).expect("valid MoverSpec JSON"));
    cfg
}

#[test]
fn a_snapshot_mover_cache_never_changes_the_policy_owned_persistent_cache_pvc() {
    use kopiur_api::common::CacheVolumeMode;
    // A PERSISTENT cache: one controller-owned PVC named per-policy and shared by
    // every child Snapshot of this policy.
    let cfg = policy_with_mover(serde_json::json!({
        "cache": {
            "capacity": "8Gi",
            "storageClassName": "fast",
            "mode": "Persistent",
            "contentCacheSizeMb": 4096,
        },
    }));
    let repo = resolved_s3_repo();

    // An ad-hoc Snapshot that tries to resize AND re-class the shared cache.
    let hostile = backup_with_mover(serde_json::json!({
        "cache": { "capacity": "500Gi", "storageClassName": "slow", "mode": "Ephemeral" },
    }));

    // Under `Persistent` the volume spec is derived from the POLICY alone.
    // `policy_cache_spec` takes no `Snapshot` at all — the absent parameter is the
    // guarantee — and `cache_volume_spec` hands exactly that through, so nothing the
    // Snapshot said can reach `ensure_cache_pvc`.
    let pvc_spec = super::cache_volume_spec(&repo, &cfg, hostile.spec.mover.as_ref())
        .expect("policy sets a cache");
    assert_eq!(pvc_spec, super::policy_cache_spec(&repo, &cfg).unwrap());
    assert_eq!(pvc_spec.capacity.as_deref(), Some("8Gi"));
    assert_eq!(pvc_spec.storage_class_name.as_deref(), Some("fast"));
    assert_eq!(pvc_spec.mode, Some(CacheVolumeMode::Persistent));

    // Meanwhile the MERGED view — what this run's Job-scoped BUDGETS use — does honor
    // the override. The two deliberately diverge under `Persistent`, which is exactly
    // why the PVC path must not use the merged one.
    let merged = kopiur_api::snapshot::effective_backup_mover(&hostile.spec, &cfg.spec)
        .and_then(|m| m.cache)
        .expect("merged cache");
    assert_eq!(merged.capacity.as_deref(), Some("500Gi"));
    assert_ne!(
        pvc_spec, merged,
        "the persistent cache PVC's spec must NOT track a per-run mover.cache override"
    );

    // And the per-run BUDGETS still flow through (the override left them unset, so the
    // policy's survive) — the override changed the volume knobs without dropping them.
    let (ws, ..) = build_backup_run(&hostile, &cfg, &repo, "ns", "pg").unwrap();
    assert_eq!(ws.cache.content_cache_size_mb, Some(4096));
}

#[test]
fn a_snapshot_mover_cache_does_size_and_class_an_ephemeral_cache_volume() {
    use kopiur_api::common::CacheVolumeMode;
    let repo = resolved_s3_repo();

    // (a) Policy mode EPHEMERAL: the volume is bound to THIS Job's pod and auto-GC'd
    //     with it, so there is no sibling-shared state and the per-run size/class win.
    let cfg = policy_with_mover(serde_json::json!({
        "cache": { "capacity": "8Gi", "storageClassName": "fast", "mode": "Ephemeral" },
    }));
    let run = backup_with_mover(serde_json::json!({
        "cache": { "capacity": "500Gi", "storageClassName": "slow" },
    }));
    let spec =
        super::cache_volume_spec(&repo, &cfg, run.spec.mover.as_ref()).expect("a cache is set");
    assert_eq!(spec.capacity.as_deref(), Some("500Gi"));
    assert_eq!(spec.storage_class_name.as_deref(), Some("slow"));
    assert_eq!(spec.mode, Some(CacheVolumeMode::Ephemeral));

    // (b) Policy sets NO cache at all: the mode defaults to Ephemeral, so a per-run
    //     `capacity` must upgrade the run off an `emptyDir` rather than be dropped.
    let mut bare = cfg.clone();
    bare.spec.mover = None;
    let spec = super::cache_volume_spec(&repo, &bare, run.spec.mover.as_ref())
        .expect("the per-run layer alone sets a cache");
    assert_eq!(spec.capacity.as_deref(), Some("500Gi"));
    assert_eq!(spec.mode, Some(CacheVolumeMode::Ephemeral));

    // (c) A per-run `mode: Persistent` must NOT mint the policy-named shared PVC.
    //     The mode is policy-owned, so it stays Ephemeral.
    let escalate = backup_with_mover(serde_json::json!({
        "cache": { "capacity": "500Gi", "mode": "Persistent" },
    }));
    let spec = super::cache_volume_spec(&repo, &cfg, escalate.spec.mover.as_ref())
        .expect("a cache is set");
    assert_eq!(
        spec.mode,
        Some(CacheVolumeMode::Ephemeral),
        "a per-run `mode: Persistent` must never promote the run onto the shared PVC"
    );

    // (d) Nothing anywhere is still an emptyDir.
    assert_eq!(
        super::cache_volume_spec(&repo, &bare, None),
        None,
        "no cache on any layer must stay `None` (emptyDir)"
    );
}

/// The Ephemeral spec really does reach the mounted volume, and gets there without a
/// single API call: the mock client below fails EVERY request, so this also proves the
/// ephemeral path never touches `ensure_cache_pvc` (which is what would let a per-run
/// size escape its Job).
#[tokio::test]
async fn an_ephemeral_per_run_capacity_reaches_the_mover_volume_with_no_api_call() {
    use http::{Request, Response, StatusCode};
    use kopiur_mover::jobs::CacheVolume;
    use kube::client::Body;

    let svc = tower::service_fn(move |_req: Request<Body>| async move {
        Ok::<_, std::convert::Infallible>(
            Response::builder()
                .status(StatusCode::INTERNAL_SERVER_ERROR)
                .header("content-type", "application/json")
                .body(Body::from(
                    br#"{"kind":"Status","apiVersion":"v1","status":"Failure","code":500}"#
                        .to_vec(),
                ))
                .unwrap(),
        )
    });
    let client = kube::Client::new(svc, "ns");

    let repo = resolved_s3_repo();
    let cfg = policy_with_mover(serde_json::json!({
        "cache": { "capacity": "8Gi", "storageClassName": "fast", "mode": "Ephemeral" },
    }));
    let run = backup_with_mover(serde_json::json!({
        "cache": { "capacity": "500Gi", "storageClassName": "slow" },
    }));

    let ctx = crate::context::Context::test_context(client);
    let resolved = crate::cache::resolve_cache_volume(
        &ctx,
        "ns",
        io::CachePvcOwner::Reference(Default::default()),
        "kopiur-cache-pg-ns-abc123",
        super::cache_volume_spec(&repo, &cfg, run.spec.mover.as_ref()).as_ref(),
    )
    .await
    .expect("the ephemeral path provisions nothing, so it cannot fail on the client");

    // #613: the budgets resolve against the volume actually mounted.
    assert_eq!(resolved.capacity.as_deref(), Some("500Gi"));
    assert_eq!(
        resolved.volume,
        CacheVolume::Ephemeral {
            capacity: "500Gi".into(),
            storage_class: Some("slow".into()),
        },
        "the per-run capacity/class must reach the mover's cache volume"
    );
}

// --- #760: where a backup's persistent cache claim lives -------------------

/// `policy_with_mover`, stored: with the namespace and UID the API server gives it.
fn stored_policy() -> SnapshotPolicy {
    let mut cfg = policy_with_mover(serde_json::json!({
        "cache": { "capacity": "5Gi", "mode": "Persistent" },
    }));
    cfg.metadata.namespace = Some("billing".into());
    cfg.metadata.uid = Some("uid-pg".into());
    cfg
}

fn cluster_repo(name: &str) -> kopiur_api::common::RepositoryRef {
    kopiur_api::common::RepositoryRef {
        kind: kopiur_api::common::RepositoryKind::ClusterRepository,
        name: name.into(),
        namespace: None,
    }
}

fn central_mover_site() -> io::MoverSite {
    io::MoverSite::Central(io::CentralSite {
        namespace: "kopiur-system".into(),
        job_name: "nightly-1f0c7a55d2e9b6a4".into(),
    })
}

#[test]
fn an_in_namespace_backup_keeps_its_policy_owned_cache_claim_beside_the_policy() {
    let cfg = stored_policy();
    let claim = super::backup_cache_claim(
        &io::MoverSite::InNamespace,
        &cfg,
        &dummy_backup(),
        "billing",
        &cluster_repo("shared"),
    )
    .unwrap()
    .expect("an in-namespace run always has a claim");
    assert_eq!(claim.namespace, "billing");
    // The historical name, byte for byte: an existing claim must keep matching.
    assert_eq!(claim.name, "kopiur-cache-pg");
    match claim.owner {
        io::CachePvcOwner::Reference(owner) => {
            assert_eq!(
                (owner.kind.as_str(), owner.name.as_str(), owner.uid.as_str()),
                ("SnapshotPolicy", "pg", "uid-pg")
            );
        }
        other => panic!("expected an owner reference, got {other:?}"),
    }
}

/// #760: a central mover runs in the operator namespace, so the warm cache has
/// to live there too. It used to be replaced by a fresh volume on every run.
#[test]
fn a_central_backup_keeps_its_cache_claim_in_the_operator_namespace() {
    let cfg = stored_policy();
    let claim = super::backup_cache_claim(
        &central_mover_site(),
        &cfg,
        &dummy_backup(),
        "billing",
        &cluster_repo("shared"),
    )
    .unwrap()
    .expect("a central run of a live policy has a claim");
    assert_eq!(claim.namespace, "kopiur-system");
    assert_eq!(
        claim.name,
        io::central_cache_pvc_name("pg", "uid-pg", "ClusterRepository/shared")
    );
    assert_eq!(
        claim.owner,
        io::CachePvcOwner::Central {
            kind: crate::io::CentralCacheOwnerKind::SnapshotPolicy {
                repository: "shared".into(),
                source_pvc: None
            },
            namespace: "billing".into(),
            name: "pg".into(),
            uid: "uid-pg".into(),
        }
    );

    // A kopia cache holds one repository's state: a second repository of the
    // same policy gets its own claim.
    let other = super::backup_cache_claim(
        &central_mover_site(),
        &cfg,
        &dummy_backup(),
        "billing",
        &cluster_repo("offsite"),
    )
    .unwrap()
    .unwrap();
    assert_ne!(other.name, claim.name);
}

/// A `pvcSelector` or group policy runs one mover for each source PVC, all at
/// the same time and each possibly on its own node. One `ReadWriteOnce` claim
/// for the policy would leave all but one of them `Pending` on a Multi-Attach
/// error, so each source gets its own claim. The claim records what it serves,
/// which is what the periodic sweep reads.
#[test]
fn a_central_backup_of_a_many_source_policy_gets_a_claim_for_each_source() {
    use kopiur_api::snapshot::{PvcTargetRef, SnapshotSourceRef, SnapshotSourceTarget};
    let cfg = stored_policy();
    let child = |pvc: &str| {
        let mut backup = dummy_backup();
        backup.spec.source = Some(SnapshotSourceRef {
            source_index: 0,
            target: SnapshotSourceTarget::Pvc(PvcTargetRef {
                namespace: "billing".into(),
                name: pvc.into(),
            }),
            group: None,
        });
        backup
    };
    let claim_of = |backup: &Snapshot| {
        super::backup_cache_claim(
            &central_mover_site(),
            &cfg,
            backup,
            "billing",
            &cluster_repo("shared"),
        )
        .unwrap()
        .expect("a claim")
    };
    let (a, b, single) = (
        claim_of(&child("data-a")),
        claim_of(&child("data-b")),
        claim_of(&dummy_backup()),
    );
    assert_ne!(a.name, b.name, "two sources must not share one claim");
    assert_ne!(a.name, single.name);
    assert_eq!(a.name, claim_of(&child("data-a")).name, "stable per source");
    assert_eq!(
        a.owner,
        io::CachePvcOwner::Central {
            kind: io::CentralCacheOwnerKind::SnapshotPolicy {
                repository: "shared".into(),
                source_pvc: Some("data-a".into()),
            },
            namespace: "billing".into(),
            name: "pg".into(),
            uid: "uid-pg".into(),
        }
    );
    // A single-source policy keeps one claim for the repository.
    assert_eq!(
        single.owner,
        io::CachePvcOwner::Central {
            kind: io::CentralCacheOwnerKind::SnapshotPolicy {
                repository: "shared".into(),
                source_pvc: None,
            },
            namespace: "billing".into(),
            name: "pg".into(),
            uid: "uid-pg".into(),
        }
    );
    // In-namespace such a policy keeps its one historical claim.
    let in_ns = super::backup_cache_claim(
        &io::MoverSite::InNamespace,
        &cfg,
        &child("data-a"),
        "billing",
        &cluster_repo("shared"),
    )
    .unwrap()
    .unwrap();
    assert_eq!(in_ns.name, "kopiur-cache-pg");
}

/// The policy's finalizer deletes its central claims, so a run that launches
/// while the policy is being deleted asks for none.
#[test]
fn a_central_backup_of_a_policy_being_deleted_gets_no_persistent_claim() {
    let mut cfg = stored_policy();
    cfg.metadata.deletion_timestamp = Some(k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(
        k8s_openapi::jiff::Timestamp::from_second(1_700_000_000).unwrap(),
    ));
    assert_eq!(
        super::backup_cache_claim(
            &central_mover_site(),
            &cfg,
            &dummy_backup(),
            "billing",
            &cluster_repo("shared"),
        )
        .unwrap(),
        None
    );
    // In-namespace the claim is owner-referenced, so the garbage collector
    // handles this case.
    assert!(
        super::backup_cache_claim(
            &io::MoverSite::InNamespace,
            &cfg,
            &dummy_backup(),
            "billing",
            &cluster_repo("shared"),
        )
        .unwrap()
        .is_some()
    );
}

#[test]
fn recorded_meta_reports_a_snapshot_level_security_context_as_the_identity_source() {
    use crate::io::InheritOutcome;
    use kopiur_api::RecordedSrc;
    use kopiur_api::snapshot_policy::{PvcSource, Source};
    let mut cfg = config_with_source(
        "pg",
        Source {
            pvc: Some(PvcSource {
                name: "data".into(),
            }),
            ..Default::default()
        },
    );
    cfg.spec.mover = Some(
        serde_json::from_value(serde_json::json!({
            "securityContext": { "runAsUser": 1000 },
        }))
        .expect("valid MoverSpec"),
    );
    let backup = backup_with_mover(serde_json::json!({
        "securityContext": { "runAsUser": 2000 },
    }));

    // The merged recipe mover is what the reconciler threads into `recorded_meta`, so
    // the `kopiur-meta` tag records the UID this run actually ran as — 2000, not the
    // policy's 1000.
    let recipe = kopiur_api::snapshot::effective_backup_mover(&backup.spec, &cfg.spec);
    let resolved = kopiur_api::common::resolve_mover(
        None,
        recipe.as_ref().and_then(|m| m.security_context.as_ref()),
        recipe
            .as_ref()
            .and_then(|m| m.pod_security_context.as_ref()),
        None,
        None,
        None,
    );
    let recorded =
        super::build::recorded_meta(&resolved, &InheritOutcome::NotRequested, recipe.as_ref());
    assert_eq!(recorded.uid, Some(2000));
    assert_eq!(recorded.src, RecordedSrc::Explicit);
}

// --- #464 round 2: the inherit heal must SURVIVE the rest of the launch pass -------------

/// The condition-writers-clobber guard for the #464 heal. Round 1 got the heal WRITTEN
/// (`io::tests::inherit_source_heal_conditions_clears_a_standing_hold_in_place` covers
/// that); this covers the half that actually decides whether `doctor` lies: the healed
/// `True` surviving every writer that follows it in the SAME reconcile.
///
/// A `conditions` merge patch REPLACES the array, so each later writer's BASE is the whole
/// question. Fed the LIVE array — what [`io::live_conditions`] now returns at each of those
/// sites — the heal survives. Fed the reconcile-START copy, as round 1's staging arms were,
/// the SAME writer resurrects `SecurityContextResolved=False` onto a Snapshot that is about
/// to go `Running`; and because the next pass builds from its own start-of-pass copy, the
/// heal is clobbered again, forever. That is not a cosmetic status wobble: `doctor`
/// suppresses a stale gate only on a TERMINAL phase, so it reports a healthy
/// `copyMethod: Snapshot` backup as "blocked … it will wait forever".
#[test]
fn the_inherit_heal_survives_the_rest_of_the_launch_pass() {
    let observed = Some(7);
    let held = io::upsert_gate(
        &[],
        &kopiur_api::gates::INHERIT_SOURCE_MISSING_GATE,
        "HELD: workloadSelector `app=pg` matched no pod",
        observed,
    );
    let healed =
        io::inherit_source_heal_conditions(&held, observed).expect("a standing hold heals");
    let resolved = |c: &[Condition]| -> (String, String) {
        let row = c
            .iter()
            .find(|c| c.type_ == kopiur_api::consts::SECURITY_CONTEXT_RESOLVED_CONDITION)
            .expect("the gate row must still be present, healed rather than removed");
        (row.status.clone(), row.reason.clone())
    };

    // Every writer that can follow the heal in the same launch pass, in the order
    // `reconcile_inner` runs them, each seeded from what the previous one produced — which
    // is exactly what a live re-read hands it.
    let waiting = staged_conditions(
        &healed,
        false,
        crate::consts::STAGING_WAITING_REASON,
        "waiting for the VolumeSnapshot to become readyToUse",
        observed,
    );
    let ready = staged_conditions(
        &waiting,
        true,
        SOURCE_STAGED_REASON,
        "staged source ready (Snapshot): pvc `staged`",
        observed,
    );
    let after_colocation = io::upsert_condition(
        &ready,
        crate::consts::SOURCE_PVC_AVAILABLE_CONDITION,
        true,
        crate::consts::SOURCE_PVC_FOUND_REASON,
        "source PVC `ns/data` found; the backup can launch",
        observed,
    );
    assert_eq!(
        resolved(&after_colocation),
        (
            "True".to_string(),
            kopiur_api::consts::INHERIT_SOURCE_RESOLVED_REASON.to_string()
        ),
        "the heal must survive staging + the colocation gate clear: {after_colocation:#?}"
    );

    // The round-1 shape, pinned as the defect: the SAME staging writer seeded from the
    // reconcile-START copy (`held`) instead of the live array. It does not merely fail to
    // heal — it writes the hold BACK.
    let clobbered = staged_conditions(
        &held,
        true,
        SOURCE_STAGED_REASON,
        "staged source ready (Snapshot): pvc `staged`",
        observed,
    );
    assert_eq!(
        resolved(&clobbered),
        (
            "False".to_string(),
            kopiur_api::consts::INHERIT_SOURCE_MISSING_REASON.to_string()
        ),
        "a stale-seeded staging write resurrects the hold — the bug this fix removes"
    );
}

/// The same guard for the OTHER clobber shape on the Snapshot side: the missing-source-PVC
/// park, which writes phase `Pending` (NON-terminal, so `doctor` does not suppress it) plus
/// its own gate. It must report the block it actually found and nothing else.
#[test]
fn the_missing_source_pvc_park_does_not_resurrect_the_inherit_hold() {
    let observed = Some(3);
    let healed = io::inherit_source_heal_conditions(
        &io::upsert_gate(
            &[],
            &kopiur_api::gates::INHERIT_SOURCE_MISSING_GATE,
            "HELD",
            observed,
        ),
        observed,
    )
    .expect("a standing hold heals");
    let backup: Snapshot = serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": { "name": "b", "namespace": "ns", "generation": 3 },
        "spec": { "snapshotPolicyRef": { "name": "p" } },
    }))
    .expect("Snapshot fixture");
    let status = snapshot_ready_status_with_condition_on(
        &backup,
        &healed,
        SnapshotPhase::Pending,
        crate::consts::SOURCE_PVC_MISSING_REASON,
        "source PVC `ns/data` does not exist",
        crate::consts::SOURCE_PVC_AVAILABLE_CONDITION,
        false,
    );
    let conds = status["conditions"].as_array().expect("conditions written");
    let row = conds
        .iter()
        .find(|c| c["type"] == kopiur_api::consts::SECURITY_CONTEXT_RESOLVED_CONDITION)
        .expect("the healed gate row must survive the park");
    assert_eq!(
        row["status"], "True",
        "the park must not re-report a block that has cleared: {status:#}"
    );
}

// --- #582: snapdel batch Jobs honor the repository's mover cache ------------

type RequestLog = Arc<std::sync::Mutex<Vec<(String, serde_json::Value)>>>;

/// A request-logging mock apiserver for `build_batch_job`: the persistent cache PVC
/// is absent (GET → 404) and its CREATE succeeds; every other call is a 500, so an
/// unexpected API dependency fails the test loudly instead of passing by accident.
fn snapdel_cache_client(log: RequestLog) -> kube::Client {
    use http::{Request, Response, StatusCode};
    use kube::client::Body;
    let svc = tower::service_fn(move |req: Request<Body>| {
        let log = log.clone();
        async move {
            let (method, path) = (req.method().clone(), req.uri().path().to_string());
            let bytes = http_body_util::BodyExt::collect(req.into_body())
                .await
                .map(|c| c.to_bytes())
                .unwrap_or_default();
            let body: serde_json::Value =
                serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
            log.lock()
                .unwrap()
                .push((format!("{method} {path}"), body.clone()));
            let pvc_path = path.contains("/persistentvolumeclaims");
            let not_found = serde_json::json!({
                "kind": "Status", "apiVersion": "v1", "status": "Failure",
                "reason": "NotFound", "code": 404,
            });
            let (status, response) = if method == http::Method::GET && path.ends_with("/secrets") {
                // The stale-projected-copy sweep: nothing to reap.
                (
                    StatusCode::OK,
                    serde_json::json!({
                        "kind": "SecretList", "apiVersion": "v1", "metadata": {}, "items": [],
                    }),
                )
            } else if method == http::Method::GET && path.ends_with("/secrets/creds") {
                // The repository password Secret exists in the Job namespace.
                (
                    StatusCode::OK,
                    serde_json::json!({
                        "kind": "PartialObjectMetadata", "apiVersion": "meta.k8s.io/v1",
                        "metadata": { "name": "creds", "namespace": "kopiur-system" },
                    }),
                )
            } else if method == http::Method::GET && path.contains("/secrets/") {
                (StatusCode::NOT_FOUND, not_found)
            } else if pvc_path && method == http::Method::GET {
                (
                    StatusCode::NOT_FOUND,
                    serde_json::json!({
                        "kind": "Status", "apiVersion": "v1", "status": "Failure",
                        "reason": "NotFound", "code": 404,
                    }),
                )
            } else if pvc_path && method == http::Method::POST {
                (StatusCode::CREATED, body)
            } else {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    serde_json::json!({
                        "kind": "Status", "apiVersion": "v1", "status": "Failure", "code": 500,
                    }),
                )
            };
            Ok::<_, std::convert::Infallible>(
                Response::builder()
                    .status(status)
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(&response).unwrap()))
                    .unwrap(),
            )
        }
    });
    kube::Client::new(svc, "default")
}

/// The #582 reporter's repository: a `ClusterRepository` whose `moverDefaults.cache`
/// is `cache`, with its credentials in the operator namespace (where its snapdel
/// Jobs run).
fn snapdel_repo(cache: serde_json::Value) -> (RepositoryRef, io::ResolvedRepository) {
    let mut repo = resolved_s3_repo();
    repo.kind = RepositoryKind::ClusterRepository;
    repo.repo_namespace = None;
    repo.encryption.password_secret_ref.namespace = Some("kopiur-system".into());
    repo.owner_ref = OwnerReference {
        api_version: crate::consts::API_VERSION.into(),
        kind: "ClusterRepository".into(),
        name: "garage".into(),
        uid: "uid-garage".into(),
        controller: Some(true),
        block_owner_deletion: Some(false),
    };
    repo.mover_defaults = Some(
        serde_json::from_value(serde_json::json!({ "cache": cache })).expect("valid moverDefaults"),
    );
    let repo_ref = RepositoryRef {
        kind: RepositoryKind::ClusterRepository,
        name: "garage".into(),
        namespace: None,
    };
    (repo_ref, repo)
}

fn snapdel_member() -> PendingMember {
    PendingMember {
        namespace: "media".into(),
        name: "app-20260101000000".into(),
        uid: "0b0f6a3e-4c1d-4b7a-9f2e-5d8c7a6b5e4f".into(),
        snapshot_id: "k0123456789abcdef".into(),
        anchor: kopiur_mover::workspec::SnapshotAnchor::default(),
        external: false,
        deletion_timestamp: chrono::DateTime::from_timestamp(1, 0).unwrap(),
        pinned: true,
        schedule_owned: false,
    }
}

fn job_cache_claim(job: &Job) -> Option<String> {
    job.spec
        .as_ref()?
        .template
        .spec
        .as_ref()?
        .volumes
        .as_ref()?
        .iter()
        .find_map(|v| {
            v.persistent_volume_claim
                .as_ref()
                .map(|p| p.claim_name.clone())
        })
}

fn job_work_spec(job: &Job) -> MoverWorkSpec {
    let pod = job.spec.as_ref().unwrap().template.spec.as_ref().unwrap();
    let raw = pod.containers[0]
        .env
        .as_ref()
        .unwrap()
        .iter()
        .find(|e| e.name == kopiur_mover::jobs::WORK_SPEC_ENV)
        .and_then(|e| e.value.clone())
        .expect("work spec rides the env");
    serde_json::from_str(&raw).expect("work spec decodes")
}

#[tokio::test]
async fn a_persistent_repo_cache_gives_snapdel_a_dedicated_owned_pvc() {
    let log: RequestLog = Arc::default();
    let ctx = Context::test_context(snapdel_cache_client(log.clone()));
    let (repo_ref, repo) = snapdel_repo(serde_json::json!({
        "mode": "Persistent", "capacity": "10Gi", "storageClassName": "local-hostpath",
        "metadataCacheSizeMb": 2048, "contentCacheSizeMb": 512,
    }));
    let members = [snapdel_member()];
    let job_name = batch_job_name(&repo_ref, &members);

    let job = build_batch_job(
        &ctx,
        "kopiur-system",
        &job_name,
        &repo_ref,
        &repo,
        &members,
        "media",
        "app-20260101000000",
    )
    .await
    .expect("the batch Job builds");

    let claim = crate::naming::snapdel_cache_pvc_name(&repo_ref);
    // The Job mounts the dedicated warm cache, not an emptyDir...
    assert_eq!(job_cache_claim(&job).as_deref(), Some(claim.as_str()));
    // ...and the cache budgets reach the work spec.
    let ws = job_work_spec(&job);
    assert_eq!(ws.cache.metadata_cache_size_mb, Some(2048));
    assert_eq!(ws.cache.content_cache_size_mb, Some(512));

    // The PVC was created in the Job's namespace, owned by the ClusterRepository.
    let log = log.lock().unwrap();
    let (_, created) = log
        .iter()
        .find(|(req, _)| req.starts_with("POST") && req.contains("/persistentvolumeclaims"))
        .expect("the dedicated cache PVC is created");
    let pvc: k8s_openapi::api::core::v1::PersistentVolumeClaim =
        serde_json::from_value(created.clone()).expect("a PVC body");
    assert_eq!(pvc.metadata.name.as_deref(), Some(claim.as_str()));
    assert_eq!(pvc.metadata.namespace.as_deref(), Some("kopiur-system"));
    let owners = pvc.metadata.owner_references.unwrap();
    assert_eq!(owners.len(), 1);
    assert_eq!(owners[0].kind, "ClusterRepository");
    assert_eq!(owners[0].uid, "uid-garage");
    let spec = pvc.spec.unwrap();
    assert_eq!(spec.storage_class_name.as_deref(), Some("local-hostpath"));
    assert_eq!(
        spec.access_modes.as_deref(),
        Some(&["ReadWriteOnce".to_string()][..])
    );
    assert_eq!(
        spec.resources.unwrap().requests.unwrap()["storage"].0,
        "10Gi"
    );
}

#[tokio::test]
async fn parallel_snapdel_jobs_never_share_a_persistent_cache_claim() {
    let log: RequestLog = Arc::default();
    let ctx = Context::test_context(snapdel_cache_client(log.clone()));
    let (repo_ref, mut repo) = snapdel_repo(serde_json::json!({
        "mode": "Persistent", "capacity": "10Gi", "storageClassName": "local-hostpath",
    }));
    repo.concurrency = Some(kopiur_api::common::ConcurrencySpec {
        max_concurrent_delete_jobs: Some(2),
        ..Default::default()
    });
    let members = [snapdel_member()];
    let job_name = batch_job_name(&repo_ref, &members);
    let job = build_batch_job(
        &ctx,
        "kopiur-system",
        &job_name,
        &repo_ref,
        &repo,
        &members,
        "media",
        "app-20260101000000",
    )
    .await
    .expect("the batch Job builds");

    assert_eq!(job_cache_claim(&job), None, "no shared RWO claim");
    let pod = job.spec.unwrap().template.spec.unwrap();
    let eph = pod
        .volumes
        .unwrap()
        .into_iter()
        .find_map(|v| v.ephemeral)
        .expect("a sized ephemeral cache instead");
    let tmpl = eph.volume_claim_template.unwrap().spec;
    assert_eq!(tmpl.storage_class_name.as_deref(), Some("local-hostpath"));
    assert!(
        !log.lock()
            .unwrap()
            .iter()
            .any(|(req, _)| req.contains("/persistentvolumeclaims")),
        "the coerced ephemeral cache provisions no PVC"
    );
}

// --- #547: pin Job names fit the WorkloadWithJob `<job>-pgt-0` budget --------

/// A repository's `moverDefaults.throttle` caps every mover that talks to its
/// backend. The snapdel batch Job downloads the repository index like any other,
/// so it must carry the throttle too, not a default (unthrottled) spec.
#[tokio::test]
async fn a_snapdel_batch_job_honors_the_repository_throttle() {
    let log: RequestLog = Arc::default();
    let ctx = Context::test_context(snapdel_cache_client(log));
    let (repo_ref, mut repo) = snapdel_repo(serde_json::json!({}));
    repo.mover_defaults = Some(
        serde_json::from_value(serde_json::json!({
            "throttle": { "downloadBytesPerSecond": 1048576, "readOpsPerSecond": 50 }
        }))
        .expect("valid moverDefaults"),
    );
    let members = [snapdel_member()];
    let job_name = batch_job_name(&repo_ref, &members);

    let job = build_batch_job(
        &ctx,
        "kopiur-system",
        &job_name,
        &repo_ref,
        &repo,
        &members,
        "media",
        "app-20260101000000",
    )
    .await
    .expect("the batch Job builds");

    let want = io::throttle_spec(repo.mover_defaults.as_ref());
    assert_ne!(want, kopiur_mover::workspec::ThrottleSpec::default());
    assert_eq!(job_work_spec(&job).throttle, want);
}

/// Source guard: no production mover work spec in the controller may hand kopia an
/// unthrottled `ThrottleSpec::default()`. Every mover that connects to a repository
/// takes `io::throttle_spec(repo.mover_defaults)`, so a repository's throttle caps
/// all of its traffic (snapdel and pin once skipped it). Test modules are excluded.
#[test]
fn no_production_mover_work_spec_drops_the_repository_throttle() {
    let sources = [
        ("snapshot/mod.rs", include_str!("mod.rs")),
        ("snapshot/build.rs", include_str!("build.rs")),
        ("restore/mod.rs", include_str!("../restore/mod.rs")),
        ("maintenance/mod.rs", include_str!("../maintenance/mod.rs")),
        ("verification.rs", include_str!("../verification.rs")),
        ("repository.rs", include_str!("../repository.rs")),
        (
            "cluster_repository.rs",
            include_str!("../cluster_repository.rs"),
        ),
        (
            "repository_replication.rs",
            include_str!("../repository_replication.rs"),
        ),
        (
            "snapshot_replication.rs",
            include_str!("../snapshot_replication.rs"),
        ),
    ];
    for (file, src) in sources {
        let production = src.split("#[cfg(test)]\nmod tests {").next().unwrap_or(src);
        for (i, line) in production.lines().enumerate() {
            assert!(
                !line
                    .trim_start()
                    .starts_with("throttle: Default::default()"),
                "{file}:{}: a mover work spec drops the repository throttle; \
                 use io::throttle_spec(repo.mover_defaults.as_ref())",
                i + 1
            );
        }
    }
}

#[test]
fn a_short_snapshots_pin_job_keeps_its_name_and_needs_no_legacy_lookup() {
    assert_eq!(pin_job_names("db-1"), ("db-1-pin".to_string(), None));
}

#[test]
fn a_long_scheduled_snapshots_pin_job_is_capped_with_a_legacy_fallback() {
    // A scheduled Snapshot is `<schedule>-<14 digits>`: a 40-char schedule name
    // makes a 55-char Snapshot, whose `-pin` Job (59) used to be valid but
    // overflows once Kubernetes appends `-pgt-0`.
    let snapshot = format!("{}-20260101000000", "s".repeat(40));
    let (current, legacy) = pin_job_names(&snapshot);
    assert!(current.len() + "-pgt-0".len() <= 63, "{current}");
    assert_eq!(current, pin_job_names(&snapshot).0, "deterministic");
    // The pre-#547 name is still looked up, so an in-flight pin finishes.
    assert_eq!(legacy, Some(format!("{snapshot}-pin")));
}

#[test]
fn an_uncreatable_legacy_pin_name_is_not_looked_up() {
    // > 63 chars could never have been created, so there is nothing to find.
    let (current, legacy) = pin_job_names(&"s".repeat(70));
    assert!(current.len() <= kopiur_api::consts::JOB_NAME_MAX);
    assert_eq!(legacy, None);
}

#[test]
fn a_central_pin_job_name_is_unique_per_namespace_and_never_the_backup_jobs() {
    // The operator namespace holds the Jobs of every namespace. Two Snapshots
    // named alike must get different pin Jobs, and a Snapshot's pin Job must
    // not share a name with its own central backup Job.
    for snapshot in ["db-1", &format!("{}-20260101000000", "s".repeat(40))] {
        let pin = central_pin_job_name("billing", snapshot);
        assert!(pin.len() + "-pgt-0".len() <= 63, "{pin}");
        assert_eq!(
            pin,
            central_pin_job_name("billing", snapshot),
            "deterministic"
        );
        assert_ne!(pin, central_pin_job_name("payments", snapshot));
        assert_ne!(pin, io::central_job_name("billing", snapshot));
        assert_ne!(pin, pin_job_names(snapshot).0);
        // Nor with the backup Job of a Snapshot that is itself named
        // `<snapshot>-pin`: that is no hash collision, it is the same input
        // unless the pin's hash has its own domain.
        assert_ne!(
            pin,
            io::central_job_name("billing", &format!("{snapshot}-pin"))
        );
    }
}

/// Both repository kinds, as a backup's repository reference (#689 was
/// reported against a `ClusterRepository`; the namespaced kind is the same bug).
fn both_repo_kinds() -> [kopiur_api::common::RepositoryRef; 2] {
    use kopiur_api::common::{RepositoryKind, RepositoryRef};
    [
        RepositoryRef {
            kind: RepositoryKind::Repository,
            name: "nas".into(),
            namespace: None,
        },
        RepositoryRef {
            kind: RepositoryKind::ClusterRepository,
            name: "shared".into(),
            namespace: None,
        },
    ]
}

#[test]
fn a_suspended_repository_of_either_kind_holds_a_backup_launch() {
    use crate::io::RepositoryAvailability as A;
    for rref in both_repo_kinds() {
        // Available: dispatch.
        assert_eq!(repository_launch_hold(A::Available, &rref, "apps"), None);
        // Not Ready: the pre-#689 park, unchanged.
        let (reason, msg) = repository_launch_hold(A::NotReady, &rref, "apps").expect("held");
        assert_eq!(reason, crate::consts::REPOSITORY_NOT_READY_REASON);
        assert!(msg.contains(&rref.name), "{msg}");
        // Suspended: held under its OWN reason, naming the repository + fix.
        let (reason, msg) = repository_launch_hold(A::Suspended, &rref, "apps").expect("held");
        assert_eq!(reason, "RepositorySuspended");
        assert_eq!(reason, crate::consts::REPOSITORY_SUSPENDED_REASON);
        assert!(msg.contains(&rref.name), "{msg}");
        assert!(msg.contains("spec.suspend: false"), "{msg}");
    }
}

/// End to end through the pure decision: a `ClusterRepository` that is
/// `suspend: true` while its phase still reads `Ready` (exactly #689) must
/// hold the backup — the old phase-only gate let it through.
#[test]
fn a_ready_but_suspended_cluster_repository_holds_the_backup() {
    let rref = &both_repo_kinds()[1];
    let availability = crate::io::RepositoryAvailability::decide(true, true);
    let (reason, _) = repository_launch_hold(availability, rref, "apps").expect("must hold");
    assert_eq!(reason, crate::consts::REPOSITORY_SUSPENDED_REASON);
}

/// #695: a VolumeSnapshot still becoming readyToUse INSIDE the staging deadline
/// is an expected wait, so its Event is `Normal`, reason = the wait's condition
/// reason — never the `Warning` "missing dependency" it used to be, which
/// doctor's recent-warnings check then flagged on healthy runs.
#[test]
fn an_in_deadline_staging_wait_is_a_normal_event_named_by_its_wait_reason() {
    for reason in [
        crate::consts::STAGING_WAITING_REASON,
        crate::consts::GROUP_STAGING_WAITING_REASON,
    ] {
        let event = staging_wait_event(
            reason,
            "waiting for VolumeSnapshot `ns/vs` to become readyToUse",
        );
        assert_eq!(event.type_, EventType::Normal, "{reason}");
        assert_eq!(event.reason, reason);
        assert_ne!(event.reason, crate::consts::MISSING_DEPENDENCY_REASON);
        assert!(
            event
                .note
                .as_deref()
                .is_some_and(|n| n.contains("readyToUse"))
        );
    }
}

/// Moving the wait off the error path must not slow it down: it polls on the
/// same jittered transient cadence `error_policy` used for it.
#[test]
fn an_in_deadline_staging_wait_polls_on_the_transient_cadence() {
    let d = staging_wait_requeue("media", "nightly-1");
    assert_eq!(
        d,
        crate::error::jittered_transient_requeue("Snapshot", Some("media"), "nightly-1")
    );
    assert!(d >= crate::error::TRANSIENT_BACKOFF && d < 2 * crate::error::TRANSIENT_BACKOFF);
}

/// Ratchet for #695: the `StagingOutcome::Waiting` arm of the reconciler must
/// not return an `Err` — every `Err` goes through `error_policy`, which
/// publishes a `Warning` Event, and an in-deadline wait is not a failure.
#[test]
fn the_staging_wait_arm_never_takes_the_error_path() {
    let src = include_str!("mod.rs");
    let start = src
        .find("io::StagingOutcome::Waiting {")
        .expect("the reconciler matches StagingOutcome::Waiting");
    let end = start
        + src[start..]
            .find("io::StagingOutcome::Failed {")
            .expect("the Failed arm follows the Waiting arm");
    let arm = &src[start..end];
    assert!(
        !arm.contains("Err(Error") && !arm.contains("Error::"),
        "the in-deadline staging wait must requeue with Ok(..), not an Err that \
         error_policy turns into a Warning Event:\n{arm}"
    );
}
