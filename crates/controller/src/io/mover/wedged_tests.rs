use super::*;
use k8s_openapi::api::core::v1::Pod;
use k8s_openapi::api::core::v1::{
    ContainerState, ContainerStateWaiting, ContainerStatus, PodCondition, PodStatus,
};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
use kube::core::ObjectMeta;

/// A pod created `age_secs` ago whose `mover` container is waiting on `reason`.
fn waiting_pod(reason: &str, created_unix: i64) -> Pod {
    Pod {
        metadata: ObjectMeta {
            creation_timestamp: Some(Time(
                k8s_openapi::jiff::Timestamp::from_second(created_unix).unwrap(),
            )),
            ..Default::default()
        },
        status: Some(PodStatus {
            container_statuses: Some(vec![ContainerStatus {
                name: "mover".to_string(),
                state: Some(ContainerState {
                    waiting: Some(ContainerStateWaiting {
                        reason: Some(reason.to_string()),
                        message: Some("a kubelet detail".to_string()),
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            }]),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn unschedulable_pod(created_unix: i64) -> Pod {
    Pod {
        metadata: ObjectMeta {
            creation_timestamp: Some(Time(
                k8s_openapi::jiff::Timestamp::from_second(created_unix).unwrap(),
            )),
            ..Default::default()
        },
        status: Some(PodStatus {
            conditions: Some(vec![PodCondition {
                type_: "PodScheduled".to_string(),
                status: "False".to_string(),
                reason: Some("Unschedulable".to_string()),
                message: Some("0/6 nodes are available".to_string()),
                ..Default::default()
            }]),
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[test]
fn create_container_config_error_past_grace_is_wedged() {
    // The exact production failure: an impossible securityContext parks the container
    // in CreateContainerConfigError. Past the grace window it must fail fast.
    let pods = [waiting_pod("CreateContainerConfigError", 0)];
    match classify_wedged_pods(&pods, 300, 600) {
        WedgedVerdict::Wedged { reason, message } => {
            assert_eq!(reason, "CreateContainerConfigError");
            assert!(message.contains("mover"), "message names the container");
        }
        other => panic!("expected Wedged, got {other:?}"),
    }
}

#[test]
fn within_grace_is_not_yet_failed() {
    // Same wedge, but only 60s old with a 300s grace → keep waiting, don't fail.
    let pods = [waiting_pod("CreateContainerConfigError", 540)];
    assert_eq!(
        classify_wedged_pods(&pods, 300, 600),
        WedgedVerdict::Within {
            reason: "CreateContainerConfigError".to_string()
        }
    );
}

#[test]
fn image_pull_backoff_and_unschedulable_are_wedge_reasons() {
    assert!(matches!(
        classify_wedged_pods(&[waiting_pod("ImagePullBackOff", 0)], 300, 600),
        WedgedVerdict::Wedged { .. }
    ));
    assert!(matches!(
        classify_wedged_pods(&[unschedulable_pod(0)], 300, 600),
        WedgedVerdict::Wedged { reason, .. } if reason == "Unschedulable"
    ));
}

#[test]
fn a_normal_starting_pod_is_progressing() {
    // No wedged reason (e.g. ContainerCreating is transient and not in the set) →
    // Progressing, so a legitimately slow/long mover is never failed by this path.
    let pods = [waiting_pod("ContainerCreating", 0)];
    assert_eq!(
        classify_wedged_pods(&pods, 300, 600),
        WedgedVerdict::Progressing
    );
    // And no pods at all (Job just created) is Progressing too.
    assert_eq!(
        classify_wedged_pods(&[], 300, 600),
        WedgedVerdict::Progressing
    );
}
