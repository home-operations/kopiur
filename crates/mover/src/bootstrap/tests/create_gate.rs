//! The bootstrap create gate and the bootstrap result on the wire: blocked
//! classes, the acked re-initialize, and old-wire decoding.

use super::*;

#[test]
fn a_mover_error_becomes_a_bootstrap_failure_without_inventing_a_class() {
    // The seed paths can fail outside a kopia invocation (credential
    // staging, a missing source password). Class, retry hint and message
    // must all come from the typed error rather than a hand-written trio
    // that could drift.
    let err = crate::error::MoverError::SeedPasswordMissing {
        env_key: crate::env::SEED_KOPIA_PASSWORD,
    };
    let r = BootstrapResult::from_mover_error(&err);
    assert!(!r.success);
    assert!(r.seed.is_none());
    let f = r.failure.unwrap();
    assert_eq!(f.kopia_error_class, err.kopia_class().as_str());
    assert_eq!(f.retry_recommended, err.retry_recommended());
    assert_eq!(f.message, err.to_string());
}

#[test]
fn create_blocked_on_auth_and_lock() {
    // An existing repo we can't open / is locked must never be recreated.
    assert!(!should_attempt_create(
        CreateGrant::Enabled,
        KopiaErrorClass::AuthFailure,
        false
    ));
    assert!(!should_attempt_create(
        CreateGrant::Enabled,
        KopiaErrorClass::Locked,
        false
    ));
}

/// Wave 2, finding 10: the re-initialize hint carries `--overwrite` (the
/// annotation is routinely already present with a stale value) and stays
/// under the 1024-byte Event note clamp for realistic inputs, with the
/// command leading so truncation can never eat it. Both kinds, both
/// `also_spec_disabled` legs.
#[test]
fn reinitialize_hint_has_overwrite_and_fits_an_event_note() {
    let long_name = "a".repeat(63);
    let long_ns = "b".repeat(63);
    let id = "c".repeat(32);
    for (kind, ns) in [
        ("Repository", Some(long_ns.as_str())),
        ("ClusterRepository", None),
    ] {
        for also in [false, true] {
            let msg = reinitialize_blocked_message(kind, &long_name, ns, &id, also);
            assert!(msg.len() < 1024, "{kind} also={also}: {} bytes", msg.len());
            let cmd = format!(
                "kubectl annotate {kind} {long_name}{} {}={id} --overwrite",
                kubectl_namespace_flag(ns),
                kopiur_api::consts::ALLOW_REINITIALIZE_ANNOTATION
            );
            assert!(
                msg.starts_with(&format!("To re-initialize, run: {cmd}")),
                "{msg}"
            );
            assert_eq!(msg.contains(" -n "), ns.is_some(), "{msg}");
            assert_eq!(msg.contains("spec.create.enabled is also false"), also);
        }
    }
}

/// Review wave 2, finding 1b: under an acked re-initialize the create arm
/// needs the backend to have PROVED empty. A plain `NotFound` — an unbound
/// NFS mount, a wrong bucket prefix, a path that is not there — declines
/// with the connect's real class, exactly as it would with no ack at all;
/// only kopia's "repository not initialized" on stderr opens create. The
/// ordinary first-bootstrap grant is unchanged (kopia's own `create` is its
/// backstop), and `Denied` never creates.
#[test]
fn an_acked_create_needs_the_backend_to_prove_empty() {
    for class in ALL_CLASSES {
        for uninit in [false, true] {
            let acked =
                bootstrap_init_action(false, false, CreateGrant::ReinitAck, Some(class), uninit);
            let expect = if class == KopiaErrorClass::NotFound && uninit {
                BootstrapInitAction::Create
            } else {
                BootstrapInitAction::Fail
            };
            assert_eq!(acked, expect, "ReinitAck {class:?} uninit={uninit}");
            assert_eq!(
                should_attempt_create(CreateGrant::ReinitAck, class, uninit),
                expect == BootstrapInitAction::Create,
                "{class:?} uninit={uninit}"
            );
            // `Enabled` ignores the proof: it creates on every class the
            // denylist does not name, proven-empty or not.
            let enabled =
                bootstrap_init_action(false, false, CreateGrant::Enabled, Some(class), uninit);
            assert_eq!(
                enabled,
                bootstrap_init_action(false, false, CreateGrant::Enabled, Some(class), !uninit),
                "Enabled must not read `uninitialized` ({class:?})"
            );
            // `Denied` never creates.
            assert_ne!(
                bootstrap_init_action(false, false, CreateGrant::Denied, Some(class), uninit),
                BootstrapInitAction::Create
            );
        }
    }
    // A seed still wins over an acked create on a proven-empty backend.
    assert_eq!(
        bootstrap_init_action(
            true,
            false,
            CreateGrant::ReinitAck,
            Some(KopiaErrorClass::NotFound),
            true
        ),
        BootstrapInitAction::Seed
    );
    // The wire pair maps totally; `via_reinit_ack` without `auto_create` is
    // meaningless and reads as Denied.
    assert_eq!(CreateGrant::from_flags(false, false), CreateGrant::Denied);
    assert_eq!(CreateGrant::from_flags(false, true), CreateGrant::Denied);
    assert_eq!(CreateGrant::from_flags(true, false), CreateGrant::Enabled);
    assert_eq!(CreateGrant::from_flags(true, true), CreateGrant::ReinitAck);
}

#[test]
fn create_attempted_for_absent_or_unknown_when_enabled() {
    assert!(should_attempt_create(
        CreateGrant::Enabled,
        KopiaErrorClass::NotFound,
        false
    ));
    assert!(should_attempt_create(
        CreateGrant::Enabled,
        KopiaErrorClass::RepositoryUnavailable,
        false
    ));
    assert!(should_attempt_create(
        CreateGrant::Enabled,
        KopiaErrorClass::Unknown,
        false
    ));
    assert!(should_attempt_create(
        CreateGrant::Enabled,
        KopiaErrorClass::SourceError,
        false
    ));
}

#[test]
fn create_never_attempted_when_disabled() {
    for class in [
        KopiaErrorClass::NotFound,
        KopiaErrorClass::AuthFailure,
        KopiaErrorClass::Unknown,
        KopiaErrorClass::RepositoryUnavailable,
    ] {
        assert!(!should_attempt_create(CreateGrant::Denied, class, false));
    }
}

#[test]
fn ready_result_roundtrips_via_serde() {
    let r = BootstrapResult::ready(
        true,
        Some("abc".into()),
        Some(3),
        vec![],
        false,
        0,
        Some(42),
    );
    let back: BootstrapResult = serde_json::from_str(&serde_json::to_string(&r).unwrap()).unwrap();
    assert_eq!(back, r);
    assert!(back.success && back.created);
    assert_eq!(back.unique_id.as_deref(), Some("abc"));
    assert_eq!(back.snapshot_count, Some(3));
    assert_eq!(back.foreign_suffix_dropped, 0);
    assert_eq!(back.index_blob_count, Some(42));
}

#[test]
fn bootstrap_result_old_wire_json_without_foreign_suffix_dropped_still_decodes() {
    // Pre-M4 mover writes never carried this key.
    let old = r#"{"success":true,"created":false,"uniqueId":"abc","snapshotCount":3,
                       "snapshots":[],"snapshotsTruncated":false}"#;
    let parsed: BootstrapResult = serde_json::from_str(old).unwrap();
    assert!(parsed.success);
    assert_eq!(parsed.foreign_suffix_dropped, 0);
}

#[test]
fn failed_result_roundtrips_with_failure_block() {
    let err = KopiaError::EmptyOutput {
        context: "repository status".into(),
        stderr_tail: String::new(),
    };
    let f = BootstrapResult::failed(&err);
    let back: BootstrapResult = serde_json::from_str(&serde_json::to_string(&f).unwrap()).unwrap();
    assert_eq!(back, f);
    assert!(!back.success);
    assert_eq!(back.failure.unwrap().kopia_error_class, "Unknown");
}

#[test]
fn not_initialized_is_an_actionable_non_retryable_failure() {
    let r = BootstrapResult::not_initialized();
    assert!(!r.success, "a not-initialized repo is a terminal failure");
    let f = r.failure.expect("not_initialized carries a failure block");
    // The sentinel class is what the controller keys on — it must be the shared
    // const, NOT a kopia class label, so it never collides with `from_label`.
    assert_eq!(f.kopia_error_class, REPOSITORY_NOT_INITIALIZED_CLASS);
    assert_ne!(
        f.kopia_error_class,
        KopiaErrorClass::NotFound.as_str(),
        "must not collapse back into a bare kopia NotFound"
    );
    // Actionable: the message names the exact field the operator must flip.
    assert!(
        f.message.contains("spec.create.enabled: true"),
        "message must tell the operator how to fix it, got: {}",
        f.message
    );
    // It needs a spec change, so the operator should not blindly retry.
    assert!(!f.retry_recommended);
}

#[test]
fn not_initialized_roundtrips_via_serde() {
    let r = BootstrapResult::not_initialized();
    let back: BootstrapResult = serde_json::from_str(&serde_json::to_string(&r).unwrap()).unwrap();
    assert_eq!(back, r);
    assert_eq!(
        back.failure.unwrap().kopia_error_class,
        REPOSITORY_NOT_INITIALIZED_CLASS
    );
}
