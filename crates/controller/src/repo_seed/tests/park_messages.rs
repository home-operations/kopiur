use super::*;

#[test]
fn every_seed_park_and_progress_message_says_what_why_and_how_to_fix_it() {
    let messages = [
        seeding_message("S3", 86_400),
        waiting_for_seed_source_message("Repository/offsite", "it is not Ready"),
        bare_path_seed_source_message("Repository/offsite", "/srv/kopia"),
    ];
    for m in &messages {
        // The what/why/fix rule, plus the C1 wrapped-whitespace regression:
        // a Rust line continuation authored badly leaves a run of spaces in
        // the rendered string, which users see verbatim in a condition.
        assert!(!m.contains("   "), "wrapped source whitespace in: {m}");
        assert!(m.len() > 80, "too terse to be actionable: {m}");
    }
    assert!(messages[0].contains("86400"), "{}", messages[0]);
    assert!(
        messages[0].contains("spec.seed.failurePolicy"),
        "{}",
        messages[0]
    );
    // The PROGRESS message must name the phase the launch patch actually
    // writes — `health::launch_phase` yields `Initializing` (or keeps
    // `Degraded` while an earlier attempt is retried), never `Pending`.
    // `Pending` belongs to the PARK, which is the one arm that returns
    // before the launch patch, and its own message says so.
    assert!(messages[0].contains("Initializing"), "{}", messages[0]);
    assert!(
        !messages[0].contains("Pending"),
        "the seeding progress message must not claim a phase the launch \
             patch never writes: {}",
        messages[0]
    );
    assert!(messages[1].contains("not Ready"), "{}", messages[1]);
    assert!(messages[1].contains("Pending"), "{}", messages[1]);
    assert!(messages[1].contains("Fix:"), "{}", messages[1]);
    assert!(messages[2].contains("volume"), "{}", messages[2]);
    assert!(messages[2].contains("Fix:"), "{}", messages[2]);
}

/// An S3 backend federating as `sa`, and one with static keys, for the
/// migrate-mode workload-identity matrix below.
fn s3_wi(bucket: &str, sa: &str) -> Backend {
    serde_json::from_value(serde_json::json!({
        "s3": { "bucket": bucket, "auth": { "workloadIdentity": { "serviceAccountName": sa } } }
    }))
    .expect("backend")
}
fn s3_static(bucket: &str) -> Backend {
    serde_json::from_value(serde_json::json!({
        "s3": { "bucket": bucket, "auth": { "secretRef": { "name": "keys" } } }
    }))
    .expect("backend")
}
fn gcs_wi(bucket: &str, sa: &str) -> Backend {
    serde_json::from_value(serde_json::json!({
        "gcs": { "bucket": bucket, "auth": { "workloadIdentity": { "serviceAccountName": sa } } }
    }))
    .expect("backend")
}

#[test]
fn the_migrate_backend_parks_pick_the_right_gate_row_for_the_right_problem() {
    // The DECISION half, including gate SELECTION — which is the part a
    // reason-equality assertion cannot reach (a row's `reason` equals its
    // own const by construction). Every case pins the gate row the park
    // carries, so re-pointing an arm at the wrong row fails here.
    use kopiur_api::gates::{SEED_SOURCE_AUTH_CONFLICT_GATE, SEED_SOURCE_NOT_READY_GATE};

    let fs = |path: &str, pvc: &str| -> Backend {
        serde_json::from_value(serde_json::json!({
            "filesystem": { "path": path, "volume": { "pvc": { "name": pvc } } }
        }))
        .expect("backend")
    };
    // gate == None means "no park at all".
    let cases: &[(&str, Backend, Backend, Option<&'static str>)] = &[
        // Distinct storage, distinct in-pod paths, no federation: allowed.
        (
            "two ordinary filesystem repositories",
            fs("/repo", "local"),
            fs("/seed-src", "source"),
            None,
        ),
        (
            "no workload identity on either object store",
            s3_static("local"),
            s3_static("source"),
            None,
        ),
        (
            "both federate as the SAME ServiceAccount",
            s3_wi("local", "kopiur-dr"),
            s3_wi("source", "kopiur-dr"),
            None,
        ),
        // A GCS static key travels as a --credentials-file path, never
        // ambient env, so it cannot be picked up by the federated side.
        (
            "GCS federation beside a static S3 side is safe",
            gcs_wi("local", "kopiur-dr"),
            s3_static("source"),
            None,
        ),
        // A SECOND repository CR over the same storage: admission's
        // self-reference check is by NAME, so only this catches it.
        (
            "the source resolves to this repository's own storage",
            fs("/repo", "shared"),
            fs("/repo", "shared"),
            Some(SEED_SOURCE_NOT_READY_GATE.reason),
        ),
        (
            "the same bucket under a different CR",
            s3_static("shared"),
            s3_static("shared"),
            Some(SEED_SOURCE_NOT_READY_GATE.reason),
        ),
        // The most probable authoring of a migrate seed: both left at the
        // default `/repo`, over genuinely different volumes.
        (
            "two distinct filesystem repositories at one in-pod path",
            fs("/repo", "local"),
            fs("/repo", "source"),
            Some(SEED_SOURCE_NOT_READY_GATE.reason),
        ),
        (
            "both federate as DIFFERENT ServiceAccounts",
            s3_wi("local", "kopiur-new"),
            s3_wi("source", "kopiur-old"),
            Some(SEED_SOURCE_AUTH_CONFLICT_GATE.reason),
        ),
        (
            "local federates, same-kind source is static",
            s3_wi("local", "kopiur-dr"),
            s3_static("source"),
            Some(SEED_SOURCE_AUTH_CONFLICT_GATE.reason),
        ),
        (
            "source federates, same-kind local is static",
            s3_static("local"),
            s3_wi("source", "kopiur-dr"),
            Some(SEED_SOURCE_AUTH_CONFLICT_GATE.reason),
        ),
    ];
    for (what, local, source, want) in cases {
        let park = migrate_source_backend_park("Repository/offsite", local, source);
        match (park, want) {
            (None, None) => {}
            (Some(p), Some(reason)) => {
                assert_eq!(
                    p.gate.reason, *reason,
                    "{what}: parked on the wrong gate row"
                );
                // A park that doctor cannot explain is worse than none.
                assert_eq!(
                    kopiur_api::gates::STRUCTURAL_GATES
                        .iter()
                        .filter(|g| g.matches(
                            kopiur_api::consts::SEEDED_CONDITION,
                            kopiur_api::gates::CONDITION_FALSE,
                            p.gate.reason
                        ))
                        .count(),
                    1,
                    "{what}: the park's row must be registered exactly once"
                );
            }
            (got, _) => panic!(
                "{what}: expected {want:?}, got {:?}",
                got.map(|p| p.gate.reason)
            ),
        }
    }
    // The auth arm must be reached only AFTER the two storage arms: two
    // sides on one bucket with mismatched federation is a same-storage
    // problem, and telling the operator to align ServiceAccounts would send
    // them somewhere that cannot help.
    let overlapping = migrate_source_backend_park(
        "Repository/offsite",
        &s3_wi("shared", "kopiur-new"),
        &s3_wi("shared", "kopiur-old"),
    )
    .expect("an overlapping pair must park");
    assert_eq!(overlapping.gate.reason, SEED_SOURCE_NOT_READY_GATE.reason);
}

#[test]
fn every_migrate_backend_park_message_says_what_why_and_how_to_fix_it() {
    // The MESSAGE half. The auth wording is rebuilt rather than borrowed
    // from the validator (which cannot name the resolved source CR, and
    // names no ServiceAccount on the one-sided arm), so it needs its own
    // pin.
    let both = seed_source_auth_conflict_message(
        "Repository/offsite",
        &s3_wi("local", "kopiur-new"),
        &s3_wi("source", "kopiur-old"),
    );
    let one_sided = seed_source_auth_conflict_message(
        "ClusterRepository/archive",
        &s3_wi("local", "kopiur-new"),
        &s3_static("source"),
    );
    let other_side = seed_source_auth_conflict_message(
        "Repository/offsite",
        &s3_static("local"),
        &s3_wi("source", "kopiur-old"),
    );
    let same_storage = seed_source_same_storage_message("Repository/offsite", &s3_static("shared"));
    let collision = seed_mount_path_collision_message("Repository/offsite", "/repo");

    for m in [&both, &one_sided, &other_side, &same_storage, &collision] {
        // WHAT is blocked, and the source it names.
        assert!(m.contains("spec.seed"), "{m}");
        assert!(
            m.contains("Repository/offsite") || m.contains("ClusterRepository/"),
            "{m}"
        );
        // ...and HOW to fix it, concretely.
        assert!(m.contains("Fix:"), "{m}");
        assert!(m.len() > 80, "too terse to be actionable: {m}");
        // The C1 wrapped-whitespace regression: a badly-authored Rust line
        // continuation leaves a run of spaces users read verbatim.
        assert!(!m.contains("   "), "wrapped source whitespace in: {m}");
    }

    // Auth: WHY (one pod, one SA) plus BOTH ways out, so neither is a dead
    // end — and a namespace instruction that is true for BOTH kinds (a
    // ClusterRepository's seeding Job does not run in "this namespace").
    for m in [&both, &one_sided, &other_side] {
        assert!(m.contains("one ServiceAccount"), "{m}");
        assert!(m.contains("auth.workloadIdentity"), "{m}");
        assert!(m.contains("static credential Secret"), "{m}");
        assert!(m.contains("ClusterRepository"), "{m}");
        assert!(
            !m.contains("this namespace can read"),
            "the remediation must not assume the CR's own namespace — a ClusterRepository's \
                 bootstrap Job runs in the operator's (or its passwordSecretRef's): {m}"
        );
    }
    // The both-federated arm must name BOTH ServiceAccounts — naming only
    // one leaves the reader guessing which side to change.
    assert!(both.contains("kopiur-new"), "{both}");
    assert!(both.contains("kopiur-old"), "{both}");
    // The one-sided arms name the federated side and say why a same-kind
    // static partner is the problem.
    assert!(one_sided.contains("kopiur-new"), "{one_sided}");
    assert!(other_side.contains("kopiur-old"), "{other_side}");

    // Same storage: names the shared storage and the field to fix.
    assert!(same_storage.contains("same S3 storage"), "{same_storage}");
    assert!(
        same_storage.contains("spec.seed.from.repository"),
        "{same_storage}"
    );
    assert!(same_storage.contains("S3"), "{same_storage}");
    // Collision: names the path AND that changing it moves no data.
    assert!(collision.contains("/repo"), "{collision}");
    assert!(collision.contains("mountPath"), "{collision}");
    assert!(collision.contains("moves no data"), "{collision}");
}

#[test]
fn the_defensive_validator_refuses_the_seeds_admission_would_have() {
    // One validator, two callers. The reconcile-side call is what stands
    // between a CR that reached etcd with the webhook disabled and a
    // seeding mover pointed somewhere it must never go — so pin that the
    // shared validator actually bites on the reconcile-side inputs.
    use kopiur_api::backend::FilesystemBackend;
    let bare = Backend::Filesystem(FilesystemBackend {
        path: "/repo".into(),
        volume: None,
    });
    let seed = seed_spec(serde_json::json!({
        "from": { "repository": { "name": "offsite" } }
    }));

    // A bare-path repository can never be seeded: the mover mounts nothing.
    let errs = kopiur_api::validate::validate_repository_seed(
        Some(&seed),
        &bare,
        Default::default(),
        None,
        RepositoryKind::Repository,
    );
    assert!(!errs.is_empty(), "a bare-path repository must be refused");

    // A ReadOnly repository can never complete a seed.
    let errs = kopiur_api::validate::validate_repository_seed(
        Some(&seed),
        &s3("target"),
        kopiur_api::common::RepositoryMode::ReadOnly,
        None,
        RepositoryKind::Repository,
    );
    assert!(!errs.is_empty(), "a ReadOnly repository must be refused");

    // ...and the ordinary shape is accepted, so the gate is not vacuous.
    let errs = kopiur_api::validate::validate_repository_seed(
        Some(&seed),
        &s3("target"),
        Default::default(),
        None,
        RepositoryKind::Repository,
    );
    assert!(errs.is_empty(), "{errs:?}");
}
