//! `bootstrap_declined` is three-way, not two-way (#435): which block
//! reason and class the mover relays.

use super::*;

// --- #435: `bootstrap_declined` is three-way, not two-way ----------------

/// A `BootstrapRepositoryOp` with everything at its default and `auto_create`
/// off — the shape every #435 case starts from.
fn declined_op(
    create_block: Option<kopiur_mover::workspec::CreateBlock>,
    pinned_unique_id: Option<&str>,
) -> BootstrapRepositoryOp {
    BootstrapRepositoryOp {
        auto_create: false,
        create_block,
        pinned_unique_id: pinned_unique_id.map(str::to_string),
        create_via_reinit_ack: false,
        scan_catalog: true,
        probe_only: false,
        create_options: Default::default(),
        epoch_parameters: Default::default(),
        blob_retention: None,
        maintenance_owner: None,
        catalog_foreign_prefilter_cluster: None,
        restamp_policy: Default::default(),
        maintenance_owner_aliases: Vec::new(),
        read_only: false,
        seed: None,
        max_returned_snapshots: None,
    }
}

fn target(kind: &str, name: &str, namespace: &str) -> kopiur_mover::workspec::TargetRef {
    kopiur_mover::workspec::TargetRef {
        api_version: kopiur_api::consts::API_VERSION.to_string(),
        kind: kind.to_string(),
        name: name.to_string(),
        namespace: namespace.to_string(),
        claim_key: None,
    }
}

/// A `NotFound` whose stderr says the storage holds no repository — the only
/// shape that reaches the decline arms at all.
fn uninitialized_error() -> KopiaError {
    KopiaError::NonZeroExit {
        args: "repository connect s3".to_string(),
        code: Some(1),
        class: KopiaErrorClass::NotFound,
        stderr_tail: "ERROR repository not initialized in the provided storage".to_string(),
    }
}

fn failure_class(r: &BootstrapResult) -> String {
    r.failure
        .as_ref()
        .map(|f| f.kopia_error_class.clone())
        .unwrap_or_default()
}

#[test]
fn bootstrap_declined_picks_the_block_reason_the_controller_sent() {
    let err = uninitialized_error();
    let t = target("Repository", "nas", "billing");

    // (1) The spec really is opted out on a never-bootstrapped repository:
    // "enable create" is the right advice, and stays.
    let spec_disabled = bootstrap_declined(
        &declined_op(
            Some(kopiur_mover::workspec::CreateBlock::SpecDisabled),
            None,
        ),
        &t,
        &err,
        true,
    );
    assert_eq!(
        failure_class(&spec_disabled),
        kopiur_mover::bootstrap::REPOSITORY_NOT_INITIALIZED_CLASS
    );

    // (2) A work spec from a controller older than #435 carries no block
    // reason at all — it only ever declined for the opt-out, so it keeps the
    // historical message byte-for-byte.
    let old_controller = bootstrap_declined(&declined_op(None, None), &t, &err, true);
    assert_eq!(
        failure_class(&old_controller),
        kopiur_mover::bootstrap::REPOSITORY_NOT_INITIALIZED_CLASS
    );
    assert_eq!(
        old_controller.failure.as_ref().unwrap().message,
        kopiur_mover::bootstrap::REPOSITORY_NOT_INITIALIZED_MESSAGE
    );

    // (3) THE #435 CASE: `spec.create.enabled` is true, the repository was
    // once Ready, and its bucket was deleted. "Set spec.create.enabled: true"
    // would be false advice; the user needs the annotate command.
    let pinned = bootstrap_declined(
        &declined_op(
            Some(kopiur_mover::workspec::CreateBlock::OnceReadyPinned {
                also_spec_disabled: false,
            }),
            Some("U1"),
        ),
        &t,
        &err,
        true,
    );
    assert_eq!(
        failure_class(&pinned),
        kopiur_mover::bootstrap::REPOSITORY_REINITIALIZE_BLOCKED_CLASS
    );
    let msg = &pinned.failure.as_ref().unwrap().message;
    assert!(!msg.contains("spec.create.enabled is false"), "{msg}");
    assert!(
        msg.contains(
            "kubectl annotate Repository nas -n billing \
                 kopiur.home-operations.com/allow-reinitialize=U1"
        ),
        "{msg}"
    );
    // Wave 2, finding 10: the annotation is routinely ALREADY present (a
    // stale value left in Git after the last re-initialize), so the command
    // must carry `--overwrite` or kubectl refuses it.
    assert!(
        msg.contains("allow-reinitialize=U1 --overwrite"),
        "the annotate command must carry --overwrite: {msg}"
    );
    // Byte-identical to what the controller's in-process path produces.
    assert_eq!(
        msg,
        &kopiur_mover::bootstrap::reinitialize_blocked_message(
            "Repository",
            "nas",
            Some("billing"),
            "U1",
            false,
        )
    );
}

/// Review wave 2, finding 1b — the mover's half of the second lock. The
/// controller granted create via a valid ack, and the connect came back a
/// PLAIN `NotFound` (an unbound mount, a wrong prefix — no "repository not
/// initialized" on stderr). That is not the wiped backend the ack meant, so
/// the init decision is `Fail`, and the decline carries the connect's REAL
/// class rather than creating, and rather than the re-initialize hint (the
/// hint is for a proven-empty backend with NO ack).
#[test]
fn an_acked_create_declines_a_plain_not_found_with_its_real_class() {
    let mut op = declined_op(None, Some("U1"));
    op.auto_create = true;
    op.create_via_reinit_ack = true;
    let plain = KopiaError::NonZeroExit {
        args: "repository connect filesystem".to_string(),
        code: Some(1),
        class: KopiaErrorClass::NotFound,
        stderr_tail: "ERROR open /repo/kopia.repository: no such file or directory".to_string(),
    };
    let uninitialized = plain
        .stderr_tail()
        .is_some_and(kopiur_kopia::notfound_is_uninitialized);
    assert!(
        !uninitialized,
        "a missing path must not read as an empty backend"
    );

    assert_eq!(
        bootstrap_init_action(
            op.seed.is_some(),
            false,
            CreateGrant::from_flags(op.auto_create, op.create_via_reinit_ack),
            Some(plain.class()),
            uninitialized,
        ),
        BootstrapInitAction::Fail
    );
    let declined = bootstrap_declined(
        &op,
        &target("Repository", "nas", "billing"),
        &plain,
        uninitialized,
    );
    assert_eq!(
        failure_class(&declined),
        KopiaErrorClass::NotFound.to_string()
    );
    assert_ne!(
        failure_class(&declined),
        kopiur_mover::bootstrap::REPOSITORY_REINITIALIZE_BLOCKED_CLASS
    );

    // The SAME op against a backend that PROVED empty is the create arm.
    assert_eq!(
        bootstrap_init_action(
            false,
            false,
            CreateGrant::from_flags(op.auto_create, op.create_via_reinit_ack),
            Some(KopiaErrorClass::NotFound),
            true,
        ),
        BootstrapInitAction::Create
    );
}

#[test]
fn bootstrap_declined_derives_the_namespace_flag_from_the_kind_not_the_target_ref() {
    // A ClusterRepository's work spec sets `target_ref.namespace` to the
    // OPERATOR's namespace. Using it would emit `kubectl annotate
    // clusterrepository shared -n kopiur-system ...`, which does not work on a
    // cluster-scoped object.
    let r = bootstrap_declined(
        &declined_op(
            Some(kopiur_mover::workspec::CreateBlock::OnceReadyPinned {
                also_spec_disabled: false,
            }),
            Some("U1"),
        ),
        &target("ClusterRepository", "shared", "kopiur-system"),
        &uninitialized_error(),
        true,
    );
    let msg = &r.failure.as_ref().unwrap().message;
    assert!(!msg.contains("kopiur-system"), "{msg}");
    assert!(!msg.contains(" -n "), "{msg}");
}

#[test]
fn bootstrap_declined_still_relays_a_real_kopia_class() {
    // Not "uninitialized": a denied bucket is a backend verdict, and neither
    // "enable create" nor "acknowledge the wipe" is the right advice.
    let denied = KopiaError::NonZeroExit {
        args: "repository connect s3".to_string(),
        code: Some(1),
        class: KopiaErrorClass::AccessDenied,
        stderr_tail: "Access Denied".to_string(),
    };
    let r = bootstrap_declined(
        &declined_op(
            Some(kopiur_mover::workspec::CreateBlock::OnceReadyPinned {
                also_spec_disabled: false,
            }),
            Some("U1"),
        ),
        &target("Repository", "nas", "billing"),
        &denied,
        false,
    );
    assert_eq!(failure_class(&r), KopiaErrorClass::AccessDenied.as_str());
}

// --- MOV-9: one persisted-password probe for migrate-seed and srepl -------

/// The probe runs with `KOPIA_PASSWORD` REMOVED (the polarity that proves
/// `snapshot migrate` can open the source from the persisted password), and
/// both callers report the same actionable what/why/fix message: the seed in
/// its `BootstrapResult`, snapshot replication in its failed status PATCH.
#[cfg(unix)]
#[tokio::test]
async fn probe_persisted_password_message_names_config_and_fix() {
    let s = shim(
        r#"#!/bin/sh
if [ -n "$KOPIA_PASSWORD" ]; then echo "probe ran WITH the env password" 1>&2; exit 7; fi
case "$*" in
  "repository status"*) echo "invalid repository password" 1>&2; exit 1 ;;
  *) echo "unexpected argv: $*" 1>&2; exit 9 ;;
esac
"#,
    );
    let config = "/var/cache/kopia/seed-source.config";
    let client = KopiaClient::builder()
        .binary(s.path())
        .env(kopiur_api::creds::KOPIA_PASSWORD_ENV, "ambient")
        .build();
    let source = DirectReadClient::assume_connected(&client);
    let (err, msg) = *probe_persisted_password(&source, config, KopiaOp::SeedSourcePasswordProbe)
        .await
        .expect_err("the persisted password does not open the source");
    assert_eq!(err.kopia_class(), KopiaErrorClass::AuthFailure, "{err:?}");
    assert!(msg.starts_with(&err.to_string()), "{msg}");
    assert!(msg.contains(config), "{msg}");
    assert!(
        msg.contains("Fix: check the source repository's encryption Secret"),
        "{msg}"
    );

    // The migrate-seed result body carries the message, not the bare error.
    let seed = seed_probe_failure(&err, msg.clone());
    assert!(!seed.success);
    let failure = seed.failure.expect("a failed seed carries a failure block");
    assert_eq!(failure.message, msg);
    assert_eq!(
        failure.op.as_deref(),
        Some(KopiaOp::SeedSourcePasswordProbe.as_str())
    );

    // The snapshot-replication PATCH body carries the same message.
    let body = snapshot_replicate_failed_body(&msg, None);
    assert_eq!(
        body["status"]["conditions"][0]["message"],
        msg.as_str(),
        "{body}"
    );
}

// --- WI-38: one base builder for every mover kopia client ------------------

#[test]
fn base_client_builder_sets_check_for_updates_and_timeout() {
    let c = base_client_builder(Some("/opt/kopia"), Some(Duration::from_secs(42))).build();
    assert_eq!(c.binary(), &PathBuf::from("/opt/kopia"));
    assert_eq!(c.default_timeout(), Some(Duration::from_secs(42)));
    assert_eq!(
        c.common_env()
            .get(kopiur_kopia::env::CHECK_FOR_UPDATES_ENV)
            .map(String::as_str),
        Some("false")
    );
    // The serve path: no override, no timeout, update check still off.
    let serve = base_client_builder(None, None).build();
    assert_eq!(serve.binary(), &PathBuf::from("kopia"));
    assert_eq!(serve.default_timeout(), None);
    assert_eq!(
        serve
            .common_env()
            .get(kopiur_kopia::env::CHECK_FOR_UPDATES_ENV)
            .map(String::as_str),
        Some("false")
    );
}
