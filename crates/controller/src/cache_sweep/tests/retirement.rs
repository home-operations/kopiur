use super::*;

/// A central cache claim of the policy `billing/<policy>`, created long ago.
fn central_claim(name: &str, pvc_uid: &str, policy: &str, policy_uid: &str) -> serde_json::Value {
    serde_json::json!({
        "metadata": {
            "name": name, "namespace": "kopiur-system", "uid": pvc_uid,
            "creationTimestamp": LONG_AGO,
            "labels": {
                CACHE_PVC_COMPONENT_LABEL: CACHE_PVC_COMPONENT,
                CENTRAL_POLICY_UID_LABEL: policy_uid,
            },
            "annotations": {
                CENTRAL_POLICY_ANNOTATION: format!("billing/{policy}"),
                CACHE_REPOSITORY_ANNOTATION: "shared",
            },
        },
    })
}

/// The first pass that finds an unused claim of a LIVE policy only retires it.
/// Deleting it at once can take it from under a mover that Kubernetes does not
/// protect yet: a run that picked the claim and has not created its Job, or a
/// Job whose pod is not scheduled. The claim of an owner that is gone has no
/// mover left, and is deleted at once, by UID.
#[tokio::test]
async fn the_first_pass_retires_a_predecessor_and_deletes_only_the_orphan() {
    let (outcome, log) = one_pass(World {
        central: vec![
            central_claim("kopiur-cache-gone-1", "pvc-orphan", "gone", "uid-gone"),
            central_claim("kopiur-cache-pg-2", "pvc-in-use", "pg", "uid-pg"),
        ],
        predecessor: Some(predecessor_claim()),
        ..World::default()
    })
    .await;
    assert_eq!(
        outcome,
        CacheSweepOutcome {
            central: 1,
            predecessors: 0,
            retired: 0
        }
    );
    let deletes = with_method(&log, "DELETE");
    assert_eq!(deletes.len(), 1, "{log:?}");
    assert!(
        deletes[0].contains("/namespaces/kopiur-system/persistentvolumeclaims/kopiur-cache-gone-1")
            && deletes[0].contains(r#""preconditions":{"uid":"pvc-orphan"}"#),
        "the orphan is deleted, by UID: {}",
        deletes[0]
    );
    let patches = with_method(&log, "PATCH");
    assert_eq!(patches.len(), 1, "{log:?}");
    assert!(
        patches[0].contains(PREDECESSOR)
            && patches[0].contains(crate::io::CACHE_RETIRED_ANNOTATION)
            && patches[0].contains(r#""uid":"pvc-predecessor""#),
        "the predecessor is retired, and the patch names the claim that was read: {}",
        patches[0]
    );
}

/// A later pass deletes a retired claim, wherever it is and whatever retired
/// it: the predecessor of a policy, or the claims of a cache reset. This holds
/// when the repository has left `Central` again in between, which is why the
/// drain does not depend on a central claim that is in use.
#[tokio::test]
async fn a_later_pass_deletes_a_retired_claim_that_no_job_mounts() {
    let (outcome, log) = one_pass(World {
        everywhere: vec![retired(predecessor_claim(), LONG_AGO)],
        ..World::default()
    })
    .await;
    assert_eq!(outcome.retired, 1, "{log:?}");
    let position = |method: &str, needle: &str| {
        log.iter()
            .position(|l| l.starts_with(method) && l.contains(needle))
            .unwrap_or_else(|| panic!("no {method} {needle} in {log:?}"))
    };
    assert!(
        position("GET", "/apis/batch/v1/namespaces/billing/jobs") < position("DELETE", PREDECESSOR),
        "the Jobs are read before the claim is deleted: {log:?}"
    );
    assert!(
        with_method(&log, "PATCH").is_empty(),
        "a retired claim is not marked again: {log:?}"
    );
}

/// A Job with retries left starts a new pod after an attempt fails, when its
/// `Snapshot` already reads `Failed`. A retired claim stays while such a Job
/// mounts it, and while its grace period runs.
#[tokio::test]
async fn a_retired_claim_stays_while_a_job_mounts_it_or_its_grace_period_runs() {
    let (outcome, log) = one_pass(World {
        everywhere: vec![retired(predecessor_claim(), LONG_AGO)],
        jobs: vec![job_mounting(
            "billing",
            "kopiur-cache-pg",
            serde_json::json!([]),
        )],
        ..World::default()
    })
    .await;
    assert_eq!(outcome.retired, 0);
    assert!(with_method(&log, "DELETE").is_empty(), "{log:?}");

    let just_now = chrono::Utc::now().to_rfc3339();
    let (outcome, log) = one_pass(World {
        everywhere: vec![retired(predecessor_claim(), &just_now)],
        ..World::default()
    })
    .await;
    assert_eq!(outcome.retired, 0);
    assert!(with_method(&log, "DELETE").is_empty(), "{log:?}");
    assert!(
        !log.iter().any(|l| l.contains("/jobs")),
        "the Jobs are only read after the grace period: {log:?}"
    );
}

/// A central claim that an earlier pass or a reset retired is deleted on a
/// later pass, even when its policy uses a persistent cache again by then:
/// nothing mounts a retired claim, so keeping it would keep the runs cold.
#[tokio::test]
async fn a_retired_central_claim_is_deleted_even_when_its_policy_uses_it_again() {
    let mut claim = retired(
        central_claim("kopiur-cache-pg-2", "pvc-retired", "pg", "uid-pg"),
        LONG_AGO,
    );
    // Younger than the min-age floor: the mark decides, not the age.
    claim["metadata"]["creationTimestamp"] = chrono::Utc::now().to_rfc3339().into();
    let (outcome, log) = one_pass(World {
        central: vec![claim.clone()],
        everywhere: vec![claim],
        ..World::default()
    })
    .await;
    assert_eq!(
        outcome,
        CacheSweepOutcome {
            central: 0,
            predecessors: 0,
            retired: 1
        },
        "{log:?}"
    );
    let deletes = with_method(&log, "DELETE");
    assert_eq!(deletes.len(), 1, "deleted once, by the drain: {log:?}");
    assert!(
        deletes[0].starts_with(
            "DELETE /api/v1/namespaces/kopiur-system/persistentvolumeclaims/kopiur-cache-pg-2 "
        ),
        "{log:?}"
    );
    assert!(
        !log.iter().any(|l| l.contains("/snapshotpolicies/")),
        "a retired claim is not judged again: {log:?}"
    );
}

/// A policy can live in the operator namespace. The claim it used beside
/// itself is then in the operator namespace too, with an owner reference and
/// no central mark, so the loop over the central claims never judges it. A
/// drain that left the operator namespace out stranded such a claim once its
/// repository went back to `InNamespace`: retired for good, and every later
/// backup of the policy on a per-run volume.
#[tokio::test]
async fn a_retired_owner_referenced_claim_in_the_operator_namespace_is_drained() {
    let mut claim = retired(predecessor_claim(), LONG_AGO);
    claim["metadata"]["namespace"] = "kopiur-system".into();
    let (outcome, log) = one_pass(World {
        central: vec![claim.clone()],
        everywhere: vec![claim],
        ..World::default()
    })
    .await;
    assert_eq!(outcome.retired, 1, "{log:?}");
    assert!(
        log.iter().any(|l| l.starts_with(
            "DELETE /api/v1/namespaces/kopiur-system/persistentvolumeclaims/kopiur-cache-pg "
        )),
        "{log:?}"
    );
}
