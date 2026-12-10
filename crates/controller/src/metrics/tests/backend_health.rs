use super::*;

/// Health status for a repository with a failing-probe streak, the loud
/// condition, and the breaker open (phase supplied by the caller).
fn unreachable_health_status(phase: &str, failures: i64) -> serde_json::Value {
    serde_json::json!({
        "phase": phase,
        "health": {
            "consecutiveProbeFailures": failures,
            "firstFailureAt": END_TIME,
        },
        "conditions": [{
            "type": "BackendReachable",
            "status": "False",
            "reason": "BackendUnreachable",
            "message": "connect failed",
            "lastTransitionTime": "2026-01-01T00:00:00Z",
        }],
    })
}

#[test]
fn repository_backend_failure_gauges_cover_both_kinds_and_close_with_recovery() {
    let m = Metrics::new();
    let degraded =
        repository_cr_with_status("apps", "nas", unreachable_health_status("Degraded", 4));
    // Recovered ClusterRepository: health exists with the streak cleared —
    // the 0 IS emitted (informative), but no breaker-open series.
    let recovered = cluster_repository_cr_with_status(
        "shared",
        serde_json::json!({
            "phase": "Ready",
            "health": { "lastHealthyAt": END_TIME },
            "conditions": [{
                "type": "BackendReachable",
                "status": "True",
                "reason": "Reachable",
                "message": "ok",
                "lastTransitionTime": "2026-01-01T00:00:00Z",
            }],
        }),
    );
    // Probe never ran: no health status, no series at all.
    let unprobed = repository_cr("apps", "cold", "Ready");

    let (repo_reader, mut repo_writer) = reflector::store::<Repository>();
    repo_writer.apply_watcher_event(&watcher::Event::Apply(degraded.clone()));
    repo_writer.apply_watcher_event(&watcher::Event::Apply(unprobed));
    let crepos = make_store(vec![recovered]);
    let (snaps, _, _, restores, policies) = empty_stores();
    m.register_resource_observers(ResourceStores {
        snapshots: snaps.0,
        repositories: repo_reader,
        cluster_repositories: crepos.0,
        restores: restores.0,
        policies: policies.0,
    });

    let text = String::from_utf8(m.gather()).unwrap();
    assert_eq!(
        series_value(
            &text,
            "kopiur_repository_consecutive_backend_failures",
            &["kind=\"Repository\"", "namespace=\"apps\"", "name=\"nas\""],
        )
        .as_deref(),
        Some("4"),
        "{text}"
    );
    // Cluster-scoped: namespace="" like kopiur_resource_phase; recovered → 0.
    assert_eq!(
        series_value(
            &text,
            "kopiur_repository_consecutive_backend_failures",
            &[
                "kind=\"ClusterRepository\"",
                "namespace=\"\"",
                "name=\"shared\""
            ],
        )
        .as_deref(),
        Some("0"),
        "{text}"
    );
    // No health status → no series (unknown, not a healthy 0).
    assert!(
        series_value(
            &text,
            "kopiur_repository_consecutive_backend_failures",
            &["name=\"cold\""],
        )
        .is_none(),
        "{text}"
    );
    // The breaker-open marker exists ONLY for the Degraded+unreachable repo,
    // valued at firstFailureAt.
    assert_eq!(
        series_value(
            &text,
            "kopiur_repository_breaker_open_since_timestamp_seconds",
            &["kind=\"Repository\"", "name=\"nas\""],
        )
        .as_deref(),
        Some(END_UNIX.to_string().as_str()),
        "{text}"
    );
    assert!(
        series_value(
            &text,
            "kopiur_repository_breaker_open_since_timestamp_seconds",
            &["name=\"shared\""],
        )
        .is_none(),
        "no breaker-open series for a closed breaker: {text}"
    );

    // The breaker closes (a connect succeeded): phase back to Ready, condition
    // True, streak 0 — the open-since series vanishes, the failures gauge drops
    // to an explicit 0.
    let healed = repository_cr_with_status(
        "apps",
        "nas",
        serde_json::json!({
            "phase": "Ready",
            "health": { "consecutiveProbeFailures": 0, "lastHealthyAt": END_TIME },
            "conditions": [{
                "type": "BackendReachable",
                "status": "True",
                "reason": "Reachable",
                "message": "ok",
                "lastTransitionTime": "2026-01-02T00:00:00Z",
            }],
        }),
    );
    repo_writer.apply_watcher_event(&watcher::Event::Apply(healed));
    let after = String::from_utf8(m.gather()).unwrap();
    assert!(
        series_value(
            &after,
            "kopiur_repository_breaker_open_since_timestamp_seconds",
            &["name=\"nas\""],
        )
        .is_none(),
        "open-since series must disappear when the breaker closes: {after}"
    );
    assert_eq!(
        series_value(
            &after,
            "kopiur_repository_consecutive_backend_failures",
            &["name=\"nas\""],
        )
        .as_deref(),
        Some("0"),
        "{after}"
    );

    // And the CR's deletion removes the remaining series entirely.
    repo_writer.apply_watcher_event(&watcher::Event::Delete(degraded));
    let gone = String::from_utf8(m.gather()).unwrap();
    assert!(
        series_value(
            &gone,
            "kopiur_repository_consecutive_backend_failures",
            &["name=\"nas\""],
        )
        .is_none(),
        "{gone}"
    );
}

#[test]
fn breaker_open_since_requires_degraded_phase_and_the_false_condition() {
    use kopiur_api::RepositoryPhase;
    let health: kopiur_api::repository::RepositoryHealthStatus = serde_json::from_value(
        serde_json::json!({ "consecutiveProbeFailures": 3, "firstFailureAt": END_TIME }),
    )
    .unwrap();
    let unreachable: Vec<k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition> =
        serde_json::from_value(serde_json::json!([{
            "type": "BackendReachable",
            "status": "False",
            "reason": "BackendUnreachable",
            "message": "down",
            "lastTransitionTime": "2026-01-01T00:00:00Z",
        }]))
        .unwrap();

    // Open: Degraded + BackendReachable=False → firstFailureAt.
    assert_eq!(
        breaker_open_since(
            Some(&RepositoryPhase::Degraded),
            Some(&health),
            &unreachable
        ),
        Some(END_UNIX)
    );
    // Degraded for a NON-breaker reason (condition not False) → absent: a
    // retryable bootstrap failure is Degraded too, but it is not an open breaker.
    assert_eq!(
        breaker_open_since(Some(&RepositoryPhase::Degraded), Some(&health), &[]),
        None
    );
    // Not Degraded → absent even with a stale False condition.
    assert_eq!(
        breaker_open_since(Some(&RepositoryPhase::Ready), Some(&health), &unreachable),
        None
    );
    // Open but no firstFailureAt recorded → no fabricated timestamp.
    let no_first: kopiur_api::repository::RepositoryHealthStatus =
        serde_json::from_value(serde_json::json!({ "consecutiveProbeFailures": 3 })).unwrap();
    assert_eq!(
        breaker_open_since(
            Some(&RepositoryPhase::Degraded),
            Some(&no_first),
            &unreachable
        ),
        None
    );
}

/// The reason-labeled breaker gauge (#413/#414): same open window as the
/// timestamp gauge, with each `BackendReachable=False` reason mapped to
/// its stable label value and unknown reasons bounded to `other`.
#[test]
fn breaker_open_reason_maps_the_cause_within_the_open_window() {
    use kopiur_api::RepositoryPhase;
    let br_false =
        |reason: &str| -> Vec<k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition> {
            serde_json::from_value(serde_json::json!([{
                "type": "BackendReachable",
                "status": "False",
                "reason": reason,
                "message": "m",
                "lastTransitionTime": "2026-01-01T00:00:00Z",
            }]))
            .unwrap()
        };
    let degraded = Some(&RepositoryPhase::Degraded);
    assert_eq!(
        breaker_open_reason(degraded, &br_false("BackendUnreachable")),
        Some("unreachable")
    );
    assert_eq!(
        breaker_open_reason(degraded, &br_false("RepositoryVanished")),
        Some("vanished")
    );
    assert_eq!(
        breaker_open_reason(degraded, &br_false("ProbeDeadlineExceeded")),
        Some("timed_out")
    );
    // A future reason stays a BOUNDED label, never unbounded cardinality.
    assert_eq!(
        breaker_open_reason(degraded, &br_false("SomeFutureReason")),
        Some("other")
    );
    // Same open-window rule as breaker_open_since: no condition, or not
    // Degraded, → no series.
    assert_eq!(breaker_open_reason(degraded, &[]), None);
    assert_eq!(
        breaker_open_reason(
            Some(&RepositoryPhase::Ready),
            &br_false("BackendUnreachable")
        ),
        None
    );
}

#[test]
fn repo_consecutive_backend_failures_emits_iff_health_exists() {
    assert_eq!(repo_consecutive_backend_failures(None), None);
    let empty: kopiur_api::repository::RepositoryHealthStatus =
        serde_json::from_value(serde_json::json!({})).unwrap();
    assert_eq!(repo_consecutive_backend_failures(Some(&empty)), Some(0));
    let failing: kopiur_api::repository::RepositoryHealthStatus =
        serde_json::from_value(serde_json::json!({ "consecutiveProbeFailures": 7 })).unwrap();
    assert_eq!(repo_consecutive_backend_failures(Some(&failing)), Some(7));
}
