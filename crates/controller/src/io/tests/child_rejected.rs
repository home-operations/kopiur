//! #887 final review: an apiserver rejection of a child is surfaced on the
//! owning resource as a NON-terminal `Stalled=True`, by one shared mapping,
//! and cleared once a pass applies what was rejected.

use super::*;

use http::StatusCode;
use k8s_openapi::api::batch::v1::Job;
use kube::Api;

use crate::consts::{
    CHILD_REJECTED_REASON, MOVER_LAUNCH_REJECTED_REASON, READY_CONDITION, RECONCILING_CONDITION,
    STALLED_CONDITION,
};
use crate::error::Error;

pub(super) fn rejected(kind: &str, fields: &[&str]) -> Error {
    child_apply_error(
        kind,
        "media",
        "obj",
        kopiur_testkit::invalid_error("denied by policy no-jobs", fields),
    )
}

/// The applied-reasons set of a pass that applied objects of `kinds`.
pub(super) fn applied(kinds: &[&str]) -> crate::io::child_rejected::AppliedReasons {
    kinds
        .iter()
        .map(|kind| RejectedChild::of_kind(kind).reason())
        .collect()
}

pub(super) fn find<'a>(conditions: &'a [Condition], type_: &str) -> &'a Condition {
    conditions
        .iter()
        .find(|c| c.type_ == type_)
        .unwrap_or_else(|| panic!("no {type_} in {conditions:?}"))
}

/// T1: a typed Job whose apply the apiserver answers `422 Invalid` with
/// causes comes out of `io::apply` as `ChildRejected { kind: "Job" }`, with
/// the namespace and name of the Job and the causes still readable.
#[tokio::test]
async fn a_typed_job_apply_answered_422_is_child_rejected_with_its_kind() {
    let client = kopiur_testkit::routed_client("media", |_req| {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            kopiur_testkit::invalid_body("label too long", &["metadata.labels"]),
        )
    });
    let api: Api<Job> = Api::namespaced(client, "media");
    let job: Job = serde_json::from_value(serde_json::json!({
        "apiVersion": "batch/v1", "kind": "Job",
        "metadata": { "name": "restore-app", "namespace": "media" },
    }))
    .expect("job");
    let err = apply(&api, "restore-app", &job)
        .await
        .expect_err("the apply is rejected");
    let Error::ChildRejected {
        kind,
        namespace,
        name,
        source,
    } = &err
    else {
        panic!("a 422 Invalid is a child rejection: {err:?}");
    };
    assert_eq!(
        (kind.as_str(), namespace.as_str(), name.as_str()),
        ("Job", "media", "restore-app")
    );
    assert!(has_field_causes(source), "the causes survive: {source:?}");
}

#[test]
fn field_causes_tell_a_validation_failure_from_a_policy_denial() {
    assert!(has_field_causes(&kopiur_testkit::invalid_error(
        "x",
        &["metadata.name"]
    )));
    assert!(!has_field_causes(&kopiur_testkit::invalid_error("x", &[])));
    assert!(!has_field_causes(&kopiur_testkit::api_error(
        422, "Invalid", "x"
    )));
}

#[test]
fn each_rejected_kind_maps_to_its_own_reason_and_fix() {
    for (kind, want, reason) in [
        ("Job", RejectedChild::MoverJob, CHILD_REJECTED_REASON),
        (
            "RoleBinding",
            RejectedChild::MoverIdentity,
            MOVER_LAUNCH_REJECTED_REASON,
        ),
        (
            "Role",
            RejectedChild::MoverIdentity,
            MOVER_LAUNCH_REJECTED_REASON,
        ),
        (
            "ServiceAccount",
            RejectedChild::MoverIdentity,
            MOVER_LAUNCH_REJECTED_REASON,
        ),
        (
            "Secret",
            RejectedChild::MoverInputs,
            MOVER_LAUNCH_REJECTED_REASON,
        ),
        (
            "ConfigMap",
            RejectedChild::MoverInputs,
            MOVER_LAUNCH_REJECTED_REASON,
        ),
        (
            "PersistentVolumeClaim",
            RejectedChild::CacheClaim,
            MOVER_LAUNCH_REJECTED_REASON,
        ),
        ("Deployment", RejectedChild::Other, CHILD_REJECTED_REASON),
    ] {
        let got = RejectedChild::of_kind(kind);
        assert_eq!(got, want, "{kind}");
        assert_eq!(got.reason(), reason, "{kind}");
        let (_, message) =
            child_rejected_message("Snapshot", &rejected(kind, &[])).expect("a rejection");
        assert!(
            message.contains(&format!("{kind} `media/obj`")),
            "what: {message}"
        );
        assert!(message.contains("this Snapshot"), "{message}");
        assert!(
            message.contains("denied by policy no-jobs"),
            "why: {message}"
        );
        assert!(message.contains("Fix:"), "fix: {message}");
        assert!(message.contains("clears by itself"), "{message}");
        assert!(
            !message.contains("shorter"),
            "no rejection is blamed on a long name any more: {message}"
        );
    }
    let (_, rb) =
        child_rejected_message("Restore", &rejected("RoleBinding", &[])).expect("a rejection");
    assert!(rb.contains("roleRef"), "{rb}");
    assert!(child_rejected_message("Restore", &Error::Invariant("x".into())).is_none());
}

#[test]
fn the_rejection_is_written_once_and_healed_once() {
    let ready = set_ready(&[], Some(1), ReadyOutcome::Reconciling, "Launching", "m");
    let stalled = child_rejected_conditions(&ready, CHILD_REJECTED_REASON, "why", Some(1))
        .expect("a transition");
    let c = find(&stalled, STALLED_CONDITION);
    assert_eq!(
        (c.status.as_str(), c.reason.as_str(), c.message.as_str()),
        ("True", CHILD_REJECTED_REASON, "why")
    );
    // The other conditions are untouched.
    assert_eq!(find(&stalled, RECONCILING_CONDITION).status, "True");
    // The same rejection again writes nothing (no status churn every 5m).
    assert_eq!(
        child_rejected_conditions(&stalled, CHILD_REJECTED_REASON, "why", Some(1)),
        None
    );
    // A different message or reason is a real change.
    assert!(child_rejected_conditions(&stalled, CHILD_REJECTED_REASON, "other", Some(1)).is_some());

    // A pass that applied nothing of that class is no evidence it is over.
    assert_eq!(
        child_rejected_heal_conditions(&stalled, Some(1), &applied(&[])),
        None
    );
    assert_eq!(
        child_rejected_heal_conditions(&stalled, Some(1), &applied(&["Secret"])),
        None,
        "a credentials Secret applied says nothing about a rejected Job"
    );
    // The spec changed and the pass got through: the rejected child is gone.
    assert!(child_rejected_heal_conditions(&stalled, Some(2), &applied(&[])).is_some());
    let healed = child_rejected_heal_conditions(&stalled, Some(1), &applied(&["Job"]))
        .expect("a transition");
    let c = find(&healed, STALLED_CONDITION);
    assert_eq!(
        (c.status.as_str(), c.reason.as_str()),
        ("False", "NotStalled")
    );
    // Nothing standing: nothing to heal, nothing written.
    assert_eq!(
        child_rejected_heal_conditions(&healed, Some(1), &applied(&["Job"])),
        None
    );
    assert_eq!(
        child_rejected_heal_conditions(&ready, Some(1), &applied(&["Job"])),
        None
    );
}

/// A TERMINAL `Stalled=True` (some other reason) is neither a child rejection
/// to heal nor one to keep.
#[test]
fn a_terminal_stall_is_not_a_child_rejection() {
    let terminal = set_ready(&[], Some(1), ReadyOutcome::Stalled, "MoverJobFailed", "m");
    assert!(terminally_stalled(&terminal));
    assert_eq!(
        child_rejected_heal_conditions(&terminal, Some(1), &applied(&["Job"])),
        None
    );
    // And the reconciler's own verdict is never overwritten by a rejection
    // (the two writers would undo each other on every pass).
    assert_eq!(
        child_rejected_conditions(&terminal, CHILD_REJECTED_REASON, "why", Some(1)),
        None
    );

    let standing = child_rejected_conditions(
        &set_ready(&[], Some(1), ReadyOutcome::Reconciling, "Launching", "m"),
        MOVER_LAUNCH_REJECTED_REASON,
        "why",
        Some(1),
    )
    .expect("a transition");
    assert!(
        !terminally_stalled(&standing),
        "a rejection being retried is not a final verdict"
    );
}

/// The reconciler writes `Ready`/`Reconciling` BEFORE the apply that is being
/// rejected. If that write cleared the standing rejection, every pass would
/// flip `Stalled` False then True, and each flip is a watch event that starts
/// the next pass: a hot loop. So `set_ready` leaves it for a non-stalled
/// outcome, and `ready_set_current` calls that current.
#[test]
fn set_ready_keeps_a_standing_child_rejection_and_a_terminal_verdict_replaces_it() {
    let standing = child_rejected_conditions(
        &set_ready(&[], Some(1), ReadyOutcome::Reconciling, "Launching", "m"),
        CHILD_REJECTED_REASON,
        "why",
        Some(1),
    )
    .expect("a transition");
    for outcome in [ReadyOutcome::Reconciling, ReadyOutcome::Ready] {
        let next = set_ready(&standing, Some(1), outcome, "Launching", "m");
        let c = find(&next, STALLED_CONDITION);
        assert_eq!(
            (c.status.as_str(), c.reason.as_str(), c.message.as_str()),
            ("True", CHILD_REJECTED_REASON, "why"),
            "{outcome:?}"
        );
        assert!(
            ready_set_current(&next, Some(1), outcome, "Launching"),
            "{outcome:?}: what set_ready wrote is current, so the pass writes nothing more"
        );
    }
    assert_eq!(
        set_ready(
            &standing,
            Some(1),
            ReadyOutcome::Reconciling,
            "Launching",
            "m"
        ),
        standing,
        "byte-identical: no write, no watch event"
    );
    let failed = set_ready(
        &standing,
        Some(1),
        ReadyOutcome::Stalled,
        "MoverJobFailed",
        "x",
    );
    assert_eq!(find(&failed, STALLED_CONDITION).reason, "MoverJobFailed");
    assert_eq!(find(&failed, READY_CONDITION).status, "False");
}
