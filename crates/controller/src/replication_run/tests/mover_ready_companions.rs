//! #871 I1: the mover merge-patches `conditions: [Ready]` at the end of a
//! failed run, REPLACING the array (dropping `Reconciling`/`Stalled`). The
//! controller's guarded `Ready` writer must still restore the companions —
//! otherwise a failed replication never gets `Stalled=True` and Flux reads it
//! as healthy — while keeping the mover's `Ready` message (the kopia error).

use super::*;
use crate::io::ReadyOutcome;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{Condition, Time};
use kopiur_api::RepositoryReplication;

const KOPIA_ERR: &str = "kopia: repository unreachable: dial tcp 10.0.0.1:9000";

fn rr_with(conditions: Vec<Condition>, generation: i64) -> RepositoryReplication {
    let mut rr: RepositoryReplication = serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "RepositoryReplication",
        "metadata": { "name": "offsite", "namespace": "ns", "uid": "u", "generation": generation },
        "spec": {
            "sourceRef": { "name": "nas" },
            "destination": { "filesystem": { "path": "/x" } },
            "schedule": { "cron": "0 5 * * *" }
        }
    }))
    .expect("RR");
    rr.status.get_or_insert_default().conditions = conditions;
    rr
}

fn mover_ready_only() -> Vec<Condition> {
    vec![Condition {
        type_: "Ready".into(),
        status: "False".into(),
        reason: "ReplicationFailed".into(),
        message: KOPIA_ERR.into(),
        last_transition_time: Time(k8s_openapi::jiff::Timestamp::now()),
        observed_generation: None,
    }]
}

fn writes(log: &std::sync::Mutex<Vec<(String, String, serde_json::Value)>>) -> usize {
    log.lock().expect("log").len()
}

#[tokio::test]
async fn mover_replaced_array_gets_stalled_back_and_keeps_the_kopia_message() {
    use super::suspension_heal::heal_client;
    let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let api: Api<RepositoryReplication> = Api::namespaced(heal_client(log.clone(), 200), "ns");
    let rr = rr_with(mover_ready_only(), 3);
    patch_ready_if_changed(
        &api,
        "offsite",
        &rr,
        ReadyOutcome::Stalled,
        "ReplicationFailed",
        "controller fallback text",
        None,
        None,
    )
    .await
    .expect("patch");
    assert_eq!(writes(&log), 1, "companions missing ⇒ one write");
    let body = log.lock().expect("log")[0].2.clone();
    let conds = body["status"]["conditions"]
        .as_array()
        .cloned()
        .expect("array");
    let find = |t: &str| conds.iter().find(|c| c["type"] == t).cloned().expect(t);
    assert_eq!(find("Stalled")["status"], "True");
    assert_eq!(find("Stalled")["reason"], "ReplicationFailed");
    assert_eq!(find("Reconciling")["status"], "False");
    assert_eq!(find("Ready")["message"], KOPIA_ERR, "mover's message kept");
    assert_eq!(find("Ready")["observedGeneration"], 3);
}

#[tokio::test]
async fn full_set_current_is_a_noop_and_a_stale_generation_writes() {
    use super::suspension_heal::heal_client;
    let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let api: Api<RepositoryReplication> = Api::namespaced(heal_client(log.clone(), 200), "ns");
    let full = crate::io::set_ready(
        &mover_ready_only(),
        Some(3),
        ReadyOutcome::Stalled,
        "ReplicationFailed",
        KOPIA_ERR,
    );
    // Everything already current ⇒ no write.
    let rr = rr_with(full.clone(), 3);
    patch_ready_if_changed(
        &api,
        "offsite",
        &rr,
        ReadyOutcome::Stalled,
        "ReplicationFailed",
        "x",
        None,
        None,
    )
    .await
    .expect("noop");
    assert_eq!(writes(&log), 0);
    // A newer generation (spec edit while Stalled) ⇒ restamp observedGeneration.
    let rr = rr_with(full, 4);
    patch_ready_if_changed(
        &api,
        "offsite",
        &rr,
        ReadyOutcome::Stalled,
        "ReplicationFailed",
        "x",
        None,
        None,
    )
    .await
    .expect("patch");
    assert_eq!(writes(&log), 1);
    let body = log.lock().expect("log")[0].2.clone();
    for c in body["status"]["conditions"].as_array().expect("array") {
        assert_eq!(c["observedGeneration"], 4, "{c}");
    }
    let ready = body["status"]["conditions"]
        .as_array()
        .expect("array")
        .iter()
        .find(|c| c["type"] == "Ready")
        .cloned()
        .expect("Ready");
    assert_eq!(ready["message"], KOPIA_ERR);
}
