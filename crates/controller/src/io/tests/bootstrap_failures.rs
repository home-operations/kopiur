use super::*;

// --- regression (apiserver-outage e2e, PR #287): a bootstrap Job that
// straddled the outage failed with NO result (its result-ConfigMap write hit
// the dead apiserver; the Job then blew activeDeadlineSeconds). The reconciler
// parked the Repository at terminal `Failed` and re-read the SAME dead Job
// every 120s until its TTL reaped it — minutes-to-hours of self-heal latency
// for a failure that carries no backend verdict at all. A result-less Job
// failure is infrastructure, not a repository verdict: it must recycle the
// Job and retry (phase Degraded, the retryable-class semantics the in-process
// path already uses). Typed backend verdicts keep parking terminally. ---
#[test]
fn only_result_less_job_failures_recycle_for_retry() {
    assert!(
        BootstrapFailure::JobFailedWithoutResult {
            job_name: "flap-repo-bootstrap".to_string(),
        }
        .recycles_for_retry(),
        "no result = no backend verdict = retry, never a terminal park"
    );
    // A typed kopia rejection IS a backend verdict — parking at Failed is right.
    assert!(
        !BootstrapFailure::Backend {
            class: KopiaErrorClass::AccessDenied,
            message: "Access Denied".to_string(),
        }
        .recycles_for_retry()
    );
    // Create-disabled on an absent repo needs a spec change, not a retry loop.
    assert!(!BootstrapFailure::RepositoryNotInitialized.recycles_for_retry());
    // #435: a wiped once-Ready backend needs a HUMAN (an ack or a restored
    // backend), not a retry loop either — both re-trigger the reconciler.
    assert!(
        !BootstrapFailure::RepositoryReinitializeBlocked {
            message: "blocked".to_string(),
        }
        .recycles_for_retry()
    );
}

// --- #345 M4: the strict-verdict reroute. A `RepositoryUnavailable` verdict on
// a once-bootstrapped repository recycles-and-retries as `Degraded` (feeding the
// unified backend sensor) instead of parking terminal `Failed` — without it, a
// breaker-opened `Degraded` repository is overwritten to `Failed` one pass later
// by its own strict retry. Everything else keeps its pre-M4 route. ---
#[test]
fn only_a_bootstrapped_backend_outage_reroutes_to_degraded() {
    let backend = |class: KopiaErrorClass| BootstrapFailure::Backend {
        class,
        message: "boom".to_string(),
    };

    // THE reroute: RepositoryUnavailable + bootstrapped.
    assert!(
        backend(KopiaErrorClass::RepositoryUnavailable).retryable_outage_for_bootstrapped(true),
        "an outage on a once-bootstrapped repo must retry as Degraded, not park Failed"
    );
    // A never-bootstrapped repo keeps fail-fast terminal Failed: a
    // first-bootstrap misconfiguration must still fail loudly for GitOps.
    assert!(
        !backend(KopiaErrorClass::RepositoryUnavailable).retryable_outage_for_bootstrapped(false)
    );

    // Deliberately NOT `class.is_retryable()`: Locked (a stale kopia lock) and
    // SourceError are not outages — looping them Degraded forever would hide
    // them (audit 3c). Every other class needs a config change anyway.
    for class in [
        KopiaErrorClass::Locked,
        KopiaErrorClass::SourceError,
        KopiaErrorClass::AuthFailure,
        KopiaErrorClass::AccessDenied,
        KopiaErrorClass::PermissionDenied,
        KopiaErrorClass::NotFound,
        KopiaErrorClass::ServerAccessDenied,
        KopiaErrorClass::ServerCertificateUntrusted,
        KopiaErrorClass::UnsupportedOnServer,
        KopiaErrorClass::Unknown,
    ] {
        assert!(
            !backend(class).retryable_outage_for_bootstrapped(true),
            "{class:?} must keep its pre-M4 terminal park"
        );
        assert!(!backend(class).retryable_outage_for_bootstrapped(false));
    }

    // The create-disabled / wiped-backend sentinel NEVER reroutes: while
    // Degraded the strict retry runs with auto-create forbidden, so this
    // verdict is exactly how a real wipe escalates out of the retry loop to a
    // visible terminal Failed.
    assert!(!BootstrapFailure::RepositoryNotInitialized.retryable_outage_for_bootstrapped(true));
    assert!(!BootstrapFailure::RepositoryNotInitialized.retryable_outage_for_bootstrapped(false));
    // #435's sibling sentinel takes the same route, for the same reason: it IS
    // the escalation out of the Degraded retry loop.
    let reinit = BootstrapFailure::RepositoryReinitializeBlocked {
        message: "blocked".to_string(),
    };
    assert!(!reinit.retryable_outage_for_bootstrapped(true));
    assert!(!reinit.retryable_outage_for_bootstrapped(false));
    assert_eq!(reinit.route(true), FailureRoute::Terminal);

    // A result-less Job failure is JobFailedWithoutResult's own route
    // (recycles_for_retry, flat 120s) — unaffected by M4.
    let result_less = BootstrapFailure::JobFailedWithoutResult {
        job_name: "repo-discovery".to_string(),
    };
    assert!(!result_less.retryable_outage_for_bootstrapped(true));
    assert!(
        result_less.recycles_for_retry(),
        "the result-less recycle route must survive M4 untouched"
    );
}

#[test]
fn bootstrap_failure_job_without_result_has_its_own_reason_and_actionable_message() {
    let f = BootstrapFailure::JobFailedWithoutResult {
        job_name: "e2e-evt-fail-bootstrap".to_string(),
    };
    // Distinct, machine-readable reason — never conflated with a kopia class.
    assert_eq!(f.reason(), BOOTSTRAP_JOB_FAILED_REASON);
    assert_eq!(
        KopiaErrorClass::from_label(f.reason()),
        KopiaErrorClass::Unknown
    );
    let msg = f.condition_message();
    assert!(
        msg.contains("e2e-evt-fail-bootstrap"),
        "names the Job: {msg}"
    );
    assert!(
        msg.contains("ServiceAccount"),
        "explains a likely cause: {msg}"
    );
    assert!(
        msg.contains("kubectl logs"),
        "gives a concrete next step: {msg}"
    );
    assert!(!msg.is_empty());
}

#[test]
fn bootstrap_failure_not_initialized_is_actionable_and_distinct() {
    let f = BootstrapFailure::RepositoryNotInitialized;
    // Its own reason — never a kopia class, never the result-less Job reason.
    assert_eq!(f.reason(), REPOSITORY_NOT_INITIALIZED_REASON);
    assert_ne!(f.reason(), BOOTSTRAP_JOB_FAILED_REASON);
    assert_eq!(
        KopiaErrorClass::from_label(f.reason()),
        KopiaErrorClass::Unknown,
        "the reason must not round-trip to a kopia class (it is a kopiur policy outcome)"
    );
    let msg = f.condition_message();
    assert!(
        msg.contains("spec.create.enabled: true"),
        "message must tell the operator how to fix it: {msg}"
    );
    assert!(!msg.is_empty());
}

/// #435: the sibling sentinel, and the whole point of splitting it out — the
/// bug report was a user told to "set spec.create.enabled: true" when it was
/// already true and their bucket had been deleted.
#[test]
fn bootstrap_failure_reinitialize_blocked_is_distinct_and_carries_the_annotate_command() {
    let message = kopiur_mover::bootstrap::reinitialize_blocked_message(
        "Repository",
        "nas",
        Some("billing"),
        "U1",
        false,
    );
    let f = BootstrapFailure::RepositoryReinitializeBlocked {
        message: message.clone(),
    };
    assert_eq!(
        f.reason(),
        crate::consts::REPOSITORY_REINITIALIZE_BLOCKED_REASON
    );
    assert_ne!(f.reason(), REPOSITORY_NOT_INITIALIZED_REASON);
    assert_eq!(
        KopiaErrorClass::from_label(f.reason()),
        KopiaErrorClass::Unknown,
        "a kopiur policy outcome, not a kopia class"
    );
    let msg = f.condition_message();
    assert_eq!(msg, message, "the message is relayed verbatim");
    assert!(
        !msg.contains("spec.create.enabled is false"),
        "the #435 bug: this user's spec.create.enabled is TRUE. {msg}"
    );
    assert!(
        msg.contains(
            "kubectl annotate Repository nas -n billing \
             kopiur.home-operations.com/allow-reinitialize=U1"
        ),
        "the exact command must be present: {msg}"
    );
    // It IS an absent repository (feeds the probe's `RepositoryVanished` copy)
    // and it is terminal for a human.
    assert!(f.is_repository_absent());
    assert_eq!(
        crate::health::probe_failure_kind(&f),
        crate::health::ProbeFailureKind::Vanished
    );

    // Both blocked at once: ONE message names both fixes, so the user is not
    // sent round the loop twice.
    let both = kopiur_mover::bootstrap::reinitialize_blocked_message(
        "Repository",
        "nas",
        Some("billing"),
        "U1",
        true,
    );
    assert!(both.contains("spec.create.enabled is also false and must be true"));

    // A ClusterRepository is cluster-scoped: no `-n` in the command, whatever
    // the work spec's `target_ref.namespace` says (it is the OPERATOR's).
    let cluster = kopiur_mover::bootstrap::reinitialize_blocked_message(
        "ClusterRepository",
        "shared",
        None,
        "U1",
        false,
    );
    assert!(!cluster.contains(" -n "), "cluster-scoped: {cluster}");
    assert!(
        cluster.contains(
            "kubectl annotate ClusterRepository shared \
             kopiur.home-operations.com/allow-reinitialize=U1"
        ),
        "{cluster}"
    );

    // Event-note budget: the command leads, so truncation can never eat it.
    let note = truncate_for_note(&message, EVENT_NOTE_MAX_BYTES);
    assert!(note.len() <= EVENT_NOTE_MAX_BYTES);
    assert!(
        note.contains("allow-reinitialize=U1"),
        "the annotate command must survive the 1024-byte clamp: {note}"
    );
}

/// #435: the two ack diagnostics' messages. Both are event notes, so both must
/// fit the budget, and the invalid one must name BOTH values (the user's and the
/// expected one) plus a runnable fix.
#[test]
fn reinitialize_ack_diagnostic_messages_name_both_values_and_fit_the_note_budget() {
    let invalid = crate::io::invalid_reinitialize_ack_message(
        "Repository",
        "nas",
        Some("billing"),
        "U2",
        "U1",
    );
    assert!(
        invalid.contains("`U1`"),
        "names what the user set: {invalid}"
    );
    assert!(
        invalid.contains("`U2`"),
        "names what kopiur expects: {invalid}"
    );
    assert!(
        invalid.contains("--overwrite"),
        "the key already exists, so plain `kubectl annotate` would fail: {invalid}"
    );
    assert!(truncate_for_note(&invalid, EVENT_NOTE_MAX_BYTES).len() <= EVENT_NOTE_MAX_BYTES);

    // A ClusterRepository is cluster-scoped, so the fix command carries no `-n`
    // — shared with the block message through `kubectl_namespace_flag`.
    let cluster = crate::io::invalid_reinitialize_ack_message(
        "ClusterRepository",
        "shared",
        None,
        "U2",
        "U1",
    );
    assert!(!cluster.contains(" -n "), "{cluster}");

    let ignored = crate::io::reinitialize_ack_ignored_message("ClusterRepository", "U1");
    assert!(ignored.contains("U1"));
    assert!(
        ignored.contains("nothing to re-initialize"),
        "says why it did nothing: {ignored}"
    );
    assert!(truncate_for_note(&ignored, EVENT_NOTE_MAX_BYTES).len() <= EVENT_NOTE_MAX_BYTES);
}

#[test]
fn bootstrap_job_failed_message_is_bounded_for_the_event_note() {
    // Even a pathological Job name must yield a note within the apiserver's
    // 1024-byte limit once clamped (regression: the 422 Event bug).
    let long_name = "a".repeat(5000);
    let note = truncate_for_note(
        &bootstrap_job_failed_message(&long_name),
        EVENT_NOTE_MAX_BYTES,
    );
    assert!(
        note.len() <= EVENT_NOTE_MAX_BYTES,
        "note is {} bytes, exceeds the {EVENT_NOTE_MAX_BYTES}-byte Event limit",
        note.len()
    );
}

#[test]
fn truncate_for_note_is_a_noop_under_budget() {
    let s = "short message";
    assert_eq!(truncate_for_note(s, EVENT_NOTE_MAX_BYTES), s);
}

#[test]
fn truncate_for_note_clamps_and_marks_when_over_budget() {
    let s = "x".repeat(5000);
    let out = truncate_for_note(&s, EVENT_NOTE_MAX_BYTES);
    assert_eq!(out.len(), EVENT_NOTE_MAX_BYTES);
    assert!(out.ends_with(TRUNCATION_MARKER));
}

#[test]
fn truncate_for_note_respects_utf8_boundaries() {
    // A multibyte char straddling the cut must not panic or produce invalid
    // UTF-8 — the result is always valid and within budget.
    let s = "é".repeat(100); // each 'é' is 2 bytes
    let out = truncate_for_note(&s, 51);
    assert!(out.len() <= 51);
    assert!(out.ends_with(TRUNCATION_MARKER));
}
