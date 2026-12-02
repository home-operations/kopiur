//! Selecting the one live pod a stream target execs into.

use super::*;

fn pod(name: &str, phase: &str, terminating: bool) -> Pod {
    Pod {
        metadata: ObjectMeta {
            name: Some(name.to_string()),
            // A `Time` without adding a date-library dev-dependency: it deserializes
            // from an RFC3339 string, which is exactly what the API server sends.
            deletion_timestamp: terminating.then(|| {
                serde_json::from_str::<Time>("\"2026-01-01T00:00:00Z\"").expect("valid Time")
            }),
            ..Default::default()
        },
        status: Some(PodStatus {
            phase: Some(phase.to_string()),
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[test]
fn exactly_one_running_pod_is_selected() {
    let pods = vec![pod("pg-0", "Running", false)];
    let got = pick_stream_pod(&pods, "app=postgres", "bundlecop").expect("one running pod");
    assert_eq!(got.metadata.name.as_deref(), Some("pg-0"));
}

#[test]
fn zero_matches_says_the_workload_must_be_running() {
    let err = pick_stream_pod(&[], "app=postgres", "bundlecop").unwrap_err();
    assert!(
        err.contains("no pod matches podSelector `app=postgres`"),
        "{err}"
    );
    assert!(err.contains("bundlecop"), "{err}");
    assert!(
        err.contains("scale it up") || err.contains("fix the selector"),
        "{err}"
    );
}

#[test]
fn matches_but_none_running_is_its_own_message() {
    let pods = vec![
        pod("pg-0", "Pending", false),
        pod("pg-1", "Succeeded", false),
    ];
    let err = pick_stream_pod(&pods, "app=postgres", "bundlecop").unwrap_err();
    assert!(err.contains("none is Running"), "{err}");
    assert!(err.contains("2 pod(s)"), "{err}");
}

#[test]
fn a_terminating_pod_does_not_count_as_live() {
    let pods = vec![pod("pg-0", "Running", true)];
    let err = pick_stream_pod(&pods, "app=postgres", "bundlecop").unwrap_err();
    assert!(err.contains("none is Running and not terminating"), "{err}");
}

#[test]
fn several_running_pods_refuses_and_names_them() {
    let pods = vec![pod("pg-0", "Running", false), pod("pg-1", "Running", false)];
    let err = pick_stream_pod(&pods, "app=postgres", "bundlecop").unwrap_err();
    assert!(err.contains("matched 2 running pods"), "{err}");
    assert!(err.contains("pg-0, pg-1"), "{err}");
    assert!(err.contains("arbitrary replica"), "{err}");
}

#[test]
fn a_terminating_pod_is_ignored_leaving_one_winner() {
    let pods = vec![pod("pg-0", "Running", true), pod("pg-1", "Running", false)];
    let got = pick_stream_pod(&pods, "app=postgres", "ns").expect("the live one wins");
    assert_eq!(got.metadata.name.as_deref(), Some("pg-1"));
}
