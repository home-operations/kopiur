use super::*;
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
use kube::core::ObjectMeta;

const REPO_UID: &str = "repo-uid-1234";

fn ownref(uid: &str, controller: bool) -> OwnerReference {
    OwnerReference {
        api_version: "kopiur.home-operations.com/v1alpha1".to_string(),
        kind: "Repository".to_string(),
        name: "repo".to_string(),
        uid: uid.to_string(),
        // The operator's own stamp (`owner_ref_for`) always sets
        // `controller: true`; a user-added GC-only ref leaves it unset.
        controller: controller.then_some(true),
        ..Default::default()
    }
}

fn job_with_refs(deleting: bool, refs: Vec<OwnerReference>) -> Job {
    Job {
        metadata: ObjectMeta {
            name: Some("repo-bootstrap".to_string()),
            owner_references: Some(refs),
            deletion_timestamp: deleting
                .then(|| Time(k8s_openapi::jiff::Timestamp::from_second(1_700_000_000).unwrap())),
            ..Default::default()
        },
        ..Default::default()
    }
}

/// A legacy Job as every prior operator version actually built it: a
/// controller ownerRef back to the reconciled CR.
fn job(deleting: bool, owner_uids: &[&str]) -> Job {
    job_with_refs(
        deleting,
        owner_uids.iter().map(|uid| ownref(uid, true)).collect(),
    )
}

/// The no-mover-overlap invariant: a visible legacy Job of OURS — deleting
/// or not — must never let the discovery successor be created this pass.
#[test]
fn visible_legacy_job_starts_a_foreground_delete() {
    assert_eq!(
        legacy_reap_step(Some(&job(false, &[REPO_UID])), REPO_UID),
        LegacyReapStep::StartDelete
    );
}

#[test]
fn deleting_legacy_job_keeps_waiting_until_fully_gone() {
    assert_eq!(
        legacy_reap_step(Some(&job(true, &[REPO_UID])), REPO_UID),
        LegacyReapStep::AwaitGone
    );
}

#[test]
fn absent_legacy_job_clears_the_successor_to_launch() {
    assert_eq!(legacy_reap_step(None, REPO_UID), LegacyReapStep::Clear);
}

/// The no-collateral-damage invariant: a user's unrelated Job that merely
/// collides on the `{name}-bootstrap` name — no ownerRef back to the
/// reconciled repository — is never deleted and never blocks the successor.
#[test]
fn name_colliding_foreign_job_is_left_alone_and_does_not_block() {
    assert_eq!(
        legacy_reap_step(Some(&job(false, &[])), REPO_UID),
        LegacyReapStep::Clear
    );
    assert_eq!(
        legacy_reap_step(Some(&job(false, &["some-other-owner"])), REPO_UID),
        LegacyReapStep::Clear
    );
}

/// A user Job carrying a NON-controller ownerRef to the repository (a
/// legitimate GC-with-the-CR tie, allowed in any number per object) is
/// NOT ours: only the operator's `controller: true` stamp counts.
#[test]
fn non_controller_owner_reference_does_not_count_as_ours() {
    assert_eq!(
        legacy_reap_step(
            Some(&job_with_refs(false, vec![ownref(REPO_UID, false)])),
            REPO_UID
        ),
        LegacyReapStep::Clear
    );
}

/// Ownership matches on ANY controller ownerRef carrying the CR's UID,
/// wherever it sits in the list.
#[test]
fn ownership_matches_any_owner_reference_with_the_repo_uid() {
    assert_eq!(
        legacy_reap_step(
            Some(&job_with_refs(
                false,
                vec![ownref("unrelated", false), ownref(REPO_UID, true)]
            )),
            REPO_UID
        ),
        LegacyReapStep::StartDelete
    );
}
