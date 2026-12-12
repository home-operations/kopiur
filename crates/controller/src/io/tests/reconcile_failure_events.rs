use super::super::events::{
    EVENT_NOTE_MAX_BYTES, TRUNCATION_MARKER, event_ref, reconcile_failure_event,
};
use crate::consts::{
    APPLY_GRANT_ACTION, BLOCKED_ON_GRANT_REASON, CHECK_API_SERVER_ACTION, CHECK_CREDENTIALS_ACTION,
    CHECK_REFERENCES_ACTION, CHECK_WEBHOOK_CONFIGURATION_ACTION, FIX_SCHEDULE_ACTION,
    FIX_SPEC_ACTION, INVALID_SCHEDULE_REASON, INVALID_SPEC_REASON, INVARIANT_VIOLATED_REASON,
    KUBE_API_ERROR_REASON, MISSING_DEPENDENCY_REASON, REPORT_ISSUE_ACTION,
    SERIALIZATION_FAILED_REASON, WEBHOOK_SETUP_FAILED_REASON,
};
use crate::error::Error;
use kopiur_kopia::{KopiaError, KopiaErrorClass};

const TEST_UID: u32 = 65532;

fn kube_error() -> kube::Error {
    kube::Error::Api(
        kube::core::Status::failure(
            "the server is currently unable to handle the request",
            "ServiceUnavailable",
        )
        .boxed(),
    )
}

fn serde_error() -> serde_json::Error {
    serde_json::from_str::<serde_json::Value>("{not json").unwrap_err()
}

/// The full reason/action table, one row per `Error` variant. Constructing
/// every variant here means a new variant cannot ship without an explicit
/// row (mirroring the exhaustive `match` in `reconcile_failure_event`).
#[test]
fn every_error_variant_has_a_reason_action_and_actionable_note() {
    let cases: Vec<(Error, &str, &str, &str)> = vec![
        (
            Error::Kube(kube_error()),
            KUBE_API_ERROR_REASON,
            CHECK_API_SERVER_ACTION,
            "retried automatically",
        ),
        (
            Error::Validation("spec.retention.daily must be >= 1".into()),
            INVALID_SPEC_REASON,
            FIX_SPEC_ACTION,
            "Fix the field",
        ),
        (
            Error::MissingDependency("Repository apps/nas".into()),
            MISSING_DEPENDENCY_REASON,
            CHECK_REFERENCES_ACTION,
            "Create it, or fix the reference",
        ),
        (
            Error::BlockedOnGrant("namespace `app` has not opted in to privileged movers".into()),
            BLOCKED_ON_GRANT_REASON,
            APPLY_GRANT_ACTION,
            "reconciles automatically",
        ),
        (
            Error::Serialization(serde_error()),
            SERIALIZATION_FAILED_REASON,
            REPORT_ISSUE_ACTION,
            "report it",
        ),
        (
            Error::InvalidSchedule("bad cron `* *`".into()),
            INVALID_SCHEDULE_REASON,
            FIX_SCHEDULE_ACTION,
            "Fix the cron expression",
        ),
        (
            Error::Invariant("Snapshot has no namespace".into()),
            INVARIANT_VIOLATED_REASON,
            REPORT_ISSUE_ACTION,
            "report it",
        ),
        (
            Error::WebhookSetup("no such webhook configuration".into()),
            WEBHOOK_SETUP_FAILED_REASON,
            CHECK_WEBHOOK_CONFIGURATION_ACTION,
            "until TLS setup succeeds",
        ),
        (
            Error::WebhookCert(crate::webhook_tls::CertError::Generate(
                rcgen::Error::CouldNotParseCertificate,
            )),
            WEBHOOK_SETUP_FAILED_REASON,
            CHECK_WEBHOOK_CONFIGURATION_ACTION,
            "until TLS setup succeeds",
        ),
    ];
    for (err, reason, action, note_phrase) in cases {
        let ev = reconcile_failure_event(&err, TEST_UID);
        assert_eq!(ev.reason, reason, "reason for {err}");
        assert_eq!(ev.action, action, "action for {err}");
        assert!(
            ev.note.contains(note_phrase),
            "note for {err} should contain {note_phrase:?}: {}",
            ev.note
        );
        // The note embeds the error's own message (the detail reaches the
        // user) — for compact errors. A giant upstream Display (a raw kube
        // Status debug dump) is summarized to stay under the ramble cap, so
        // skip the strict containment there and rely on the phrase + shape
        // checks below.
        if err.to_string().chars().count() <= 200 {
            assert!(
                ev.note.contains(&err.to_string()),
                "note for {err} should embed the error message"
            );
        }
        // ...and every variant's note is well-formed per the shared shape
        // checker (lead-with-specific, no doubled spaces, no volatile temp
        // fragments, not a ramble). This is the structural lint over the whole
        // reconcile-event surface — a new variant with a sloppy note fails here.
        assert_eq!(
            kopiur_api::message_shape_issue(&ev.note),
            None,
            "event note for {err} is not well-formed: {}",
            ev.note
        );
    }
}

#[test]
fn kopia_failures_reuse_the_class_reason_and_backend_remediation() {
    // A kopia failure must surface exactly like the bootstrap-failure
    // Events: reason = the kopia class label, note = the per-class
    // remediation (here: credentials hint for AuthFailure).
    let err = Error::Kopia(KopiaError::NonZeroExit {
        args: "repository connect".into(),
        code: Some(1),
        class: KopiaErrorClass::AuthFailure,
        stderr_tail: "invalid repository password".into(),
    });
    let ev = reconcile_failure_event(&err, TEST_UID);
    assert_eq!(ev.reason, KopiaErrorClass::AuthFailure.as_str());
    assert_eq!(ev.action, CHECK_CREDENTIALS_ACTION);
    assert!(ev.note.contains("password was rejected"));
    assert!(ev.note.contains("KOPIA_PASSWORD"));
}

#[test]
fn failure_notes_are_clamped_to_the_event_limit() {
    // An unbounded upstream message (huge kube error / dependency list)
    // must not blow the 1024-byte Event note cap, or the apiserver
    // rejects the Event and the user sees nothing at all.
    let err = Error::MissingDependency("x".repeat(5000));
    let ev = reconcile_failure_event(&err, TEST_UID);
    assert!(ev.note.len() <= EVENT_NOTE_MAX_BYTES);
    assert!(ev.note.contains(TRUNCATION_MARKER));
}

#[test]
fn event_ref_strips_the_resource_version() {
    // The Recorder's dedup-cache key hashes the reference WITHOUT
    // resourceVersion but compares it WITH — a churning rv would mint a
    // new Event object per repeat instead of aggregating series.count.
    let mut m = kopiur_api::Maintenance::new(
        "nas-maintenance",
        kopiur_api::MaintenanceSpec {
            repository: super::ref_of(kopiur_api::common::RepositoryKind::Repository, "nas", None),
            schedule: kopiur_api::maintenance::default_maintenance_schedule(),
            ownership: kopiur_api::Ownership {
                owner: "lease".into(),
                owner_aliases: Vec::new(),
                takeover_policy: Default::default(),
            },
            mover: None,
            failure_policy: None,
            credential_projection: None,
            readiness: None,
        },
    );
    m.metadata.namespace = Some("apps".into());
    m.metadata.uid = Some("uid-1234".into());
    m.metadata.resource_version = Some("987654".into());

    let r = event_ref(&m);
    assert_eq!(r.resource_version, None, "resourceVersion must be stripped");
    assert_eq!(r.name.as_deref(), Some("nas-maintenance"));
    assert_eq!(r.namespace.as_deref(), Some("apps"));
    assert_eq!(r.uid.as_deref(), Some("uid-1234"));
}
