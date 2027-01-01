use super::*;

/// #414 deadline escalation: base << min(streak, 4), capped at
/// max(base, the shared backoff cap), never reducing an explicit override.
#[test]
fn escalated_deadline_ladder() {
    // Default base: the ladder runs in lockstep with the relaunch backoff.
    for (streak, expected) in [(0, 120), (1, 240), (2, 480), (3, 960), (4, 1800), (5, 1800)] {
        assert_eq!(
            escalated_bootstrap_deadline(120, streak),
            expected,
            "streak {streak}"
        );
    }
    // An explicit override below the cap escalates from ITS base…
    assert_eq!(escalated_bootstrap_deadline(900, 1), 1800);
    // …and one above the cap is respected verbatim, never reduced.
    assert_eq!(escalated_bootstrap_deadline(7_200, 0), 7_200);
    assert_eq!(escalated_bootstrap_deadline(7_200, 3), 7_200);
    // Degenerate inputs stay safe.
    assert_eq!(escalated_bootstrap_deadline(120, -1), 120);
    assert_eq!(escalated_bootstrap_deadline(120, i64::MAX), 1800);
    assert_eq!(escalated_bootstrap_deadline(i64::MAX, 4), i64::MAX);
    // The attempt window derived from the escalated value only ever widens
    // as the streak grows — the #273-class undercut is unrepresentable.
    for streak in 0..6 {
        assert!(
            probe_attempt_timeout(escalated_bootstrap_deadline(120, streak + 1))
                >= probe_attempt_timeout(escalated_bootstrap_deadline(120, streak))
        );
    }
}

/// Escalation is keyed on DEADLINE-reasoned failures only: a crash-loop or
/// outage streak must never inflate the deadline.
#[test]
fn timeout_streak_only_counts_deadline_reasons() {
    let boot_false = |reason: &str| Condition {
        type_: REPOSITORY_BOOTSTRAPPED_CONDITION.to_string(),
        status: "False".to_string(),
        reason: reason.to_string(),
        message: "m".to_string(),
        last_transition_time: k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(
            k8s_openapi::jiff::Timestamp::now(),
        ),
        observed_generation: None,
    };
    // Deadline reasons on either condition count the full streak.
    assert_eq!(
        timeout_streak(&[boot_false(BOOTSTRAP_DEADLINE_EXCEEDED_REASON)], 3),
        3
    );
    assert_eq!(
        timeout_streak(
            &[reachable_cond("False", PROBE_DEADLINE_EXCEEDED_REASON)],
            2
        ),
        2
    );
    // Non-deadline reasons — and True conditions — contribute nothing.
    assert_eq!(timeout_streak(&[boot_false("BootstrapJobFailed")], 3), 0);
    assert_eq!(
        timeout_streak(&[reachable_cond("False", BACKEND_UNREACHABLE_REASON)], 5),
        0
    );
    assert_eq!(
        timeout_streak(&[reachable_cond("True", BACKEND_REACHABLE_REASON)], 5),
        0
    );
    assert_eq!(timeout_streak(&[], 5), 0);
    // A negative streak clamps to zero.
    assert_eq!(
        timeout_streak(&[boot_false(BOOTSTRAP_DEADLINE_EXCEEDED_REASON)], -2),
        0
    );
}

/// The one `BootstrapFailure` → sensor-kind mapping (#414): only the
/// genuine not-initialized sentinel reads Vanished, only a deadline kill
/// reads TimedOut, everything else is the conservative Unreachable.
#[test]
fn probe_failure_kind_maps_each_failure_conservatively() {
    use crate::io::{BootstrapFailure, SeedFailure};
    use kopiur_kopia::KopiaErrorClass;
    assert_eq!(
        probe_failure_kind(&BootstrapFailure::RepositoryNotInitialized),
        ProbeFailureKind::Vanished
    );
    assert_eq!(
        probe_failure_kind(&BootstrapFailure::JobDeadlineExceeded {
            job_name: "j".into(),
            deadline_secs: 120,
        }),
        ProbeFailureKind::TimedOut
    );
    for failure in [
        BootstrapFailure::Backend {
            class: KopiaErrorClass::RepositoryUnavailable,
            message: "m".into(),
        },
        BootstrapFailure::JobFailedWithoutResult {
            job_name: "j".into(),
        },
        BootstrapFailure::Seed {
            failure: SeedFailure::SourceNotFound,
            message: "m".into(),
        },
        BootstrapFailure::SeedMoverTooOld,
        BootstrapFailure::InternalInconsistency {
            message: "m".into(),
        },
    ] {
        assert_eq!(
            probe_failure_kind(&failure),
            ProbeFailureKind::Unreachable,
            "{failure:?} must read as the conservative Unreachable"
        );
    }
}

/// A kopia server that refuses the login or shows another certificate did answer. That is
/// no blip to wait out, and no outage to look for: it counts at once, under its own reason.
#[test]
fn a_kopia_servers_refusals_count_at_once_and_keep_their_names() {
    use crate::io::BootstrapFailure;
    use kopiur_kopia::KopiaErrorClass;
    let kind = |class| {
        probe_failure_kind(&BootstrapFailure::Backend {
            class,
            message: "m".into(),
        })
    };
    for (class, want, label) in [
        (
            KopiaErrorClass::ServerAccessDenied,
            ProbeFailureKind::LoginRefused,
            "login_refused",
        ),
        (
            KopiaErrorClass::ServerCertificateUntrusted,
            ProbeFailureKind::CertificateUntrusted,
            "certificate_untrusted",
        ),
    ] {
        let kind = kind(class);
        assert_eq!((kind, kind.label()), (want, label));
        assert_eq!(kind.failure_threshold(3), 1);
        let now = "2026-06-01T00:00:00Z";
        let update = reconcile_probe_failure(&[], None, kind, 3, now, Some(1));
        let c = update
            .conditions
            .iter()
            .find(|c| c.type_ == BACKEND_REACHABLE_CONDITION)
            .expect("raised by the first one");
        assert_eq!(c.status, "False");
        assert_ne!(c.reason, BACKEND_UNREACHABLE_REASON);
        assert!(update.event.is_some());
    }
    for kind in [
        ProbeFailureKind::Vanished,
        ProbeFailureKind::Unreachable,
        ProbeFailureKind::TimedOut,
    ] {
        assert_eq!(kind.failure_threshold(3), 3, "{kind:?}");
    }
}
