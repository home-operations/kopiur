//! Repository circuit-breaker observable gauges (backend-failure streak,
//! breaker-open window and cause) over both repository stores.

use kube::ResourceExt;
use opentelemetry::KeyValue;
use opentelemetry::metrics::Meter;

use super::ResourceStores;

// Repository circuit-breaker observability (M6, #345), over BOTH
// repository stores. `kind`/`namespace`/`name` labeling matches
// `kopiur_resource_phase`: a ClusterRepository carries namespace="".
//
// The consecutive-failures gauge is emitted whenever `status.health`
// exists (the probe has run at least once): a 0 after recovery is the
// informative "streak cleared" signal, and the store-backed philosophy —
// a series exists iff it is meaningful, and dies with the CR — is
// preserved because absence of health status (probe disabled / never
// ran) is genuinely "unknown", not a healthy 0.
pub(super) fn register_repository_consecutive_failures(m: &Meter, stores: &ResourceStores) {
    let repositories = stores.repositories.clone();
    let cluster_repositories = stores.cluster_repositories.clone();
    let _ = m
        .i64_observable_gauge("kopiur_repository_consecutive_backend_failures")
        .with_description(
            "Consecutive failed backend connects, from \
             status.health.consecutiveProbeFailures, per repository (kind, namespace, \
             name; namespace is empty for a ClusterRepository).",
        )
        .with_callback(move |o| {
            for r in repositories.state() {
                let Some(st) = r.status.as_ref() else {
                    continue;
                };
                if let Some(n) = repo_consecutive_backend_failures(st.health.as_ref()) {
                    o.observe(
                        n,
                        &repo_health_attrs(
                            "Repository",
                            &r.namespace().unwrap_or_default(),
                            &r.name_any(),
                        ),
                    );
                }
            }
            for r in cluster_repositories.state() {
                let Some(st) = r.status.as_ref() else {
                    continue;
                };
                if let Some(n) = repo_consecutive_backend_failures(st.health.as_ref()) {
                    o.observe(
                        n,
                        &repo_health_attrs("ClusterRepository", "", &r.name_any()),
                    );
                }
            }
        })
        .build();
}

// Breaker-open marker: the series EXISTS only while the breaker is open
// (phase Degraded + BackendReachable=False) and its value is the episode
// start (status.health.firstFailureAt), so `time() - metric` is "how long
// has this breaker been open" and recovery removes the series entirely.
pub(super) fn register_breaker_open_since(m: &Meter, stores: &ResourceStores) {
    let repositories = stores.repositories.clone();
    let cluster_repositories = stores.cluster_repositories.clone();
    let _ = m
        .i64_observable_gauge("kopiur_repository_breaker_open_since_timestamp_seconds")
        .with_description(
            "Unix timestamp of status.health.firstFailureAt while a repository is \
             Degraded with BackendReachable=False, per repository (kind, namespace, \
             name; namespace is empty for a ClusterRepository).",
        )
        .with_callback(move |o| {
            for r in repositories.state() {
                let Some(st) = r.status.as_ref() else {
                    continue;
                };
                if let Some(ts) =
                    breaker_open_since(st.phase.as_ref(), st.health.as_ref(), &st.conditions)
                {
                    o.observe(
                        ts,
                        &repo_health_attrs(
                            "Repository",
                            &r.namespace().unwrap_or_default(),
                            &r.name_any(),
                        ),
                    );
                }
            }
            for r in cluster_repositories.state() {
                let Some(st) = r.status.as_ref() else {
                    continue;
                };
                if let Some(ts) =
                    breaker_open_since(st.phase.as_ref(), st.health.as_ref(), &st.conditions)
                {
                    o.observe(
                        ts,
                        &repo_health_attrs("ClusterRepository", "", &r.name_any()),
                    );
                }
            }
        })
        .build();
}

// Breaker-open state with the CAUSE (#413/#414): value 1 for the same
// open window as the timestamp gauge above, plus a `reason` label
// (unreachable/vanished/timed_out) so alert rules can split a hard
// outage — backups, replication AND maintenance paused — from the
// self-healing slow-connect spiral, where maintenance keeps running
// and the deadline escalates automatically.
pub(super) fn register_breaker_open(m: &Meter, stores: &ResourceStores) {
    let repositories = stores.repositories.clone();
    let cluster_repositories = stores.cluster_repositories.clone();
    let _ = m
        .i64_observable_gauge("kopiur_repository_breaker_open")
        .with_description(
            "1 while a repository is Degraded with BackendReachable=False, per repository \
             (kind, namespace, name) and reason (unreachable|vanished|timed_out). \
             Backups and replication pause; maintenance still runs for timed_out.",
        )
        .with_callback(move |o| {
            for r in repositories.state() {
                let Some(st) = r.status.as_ref() else {
                    continue;
                };
                if let Some(reason) = breaker_open_reason(st.phase.as_ref(), &st.conditions) {
                    let [kind, ns, name] = repo_health_attrs(
                        "Repository",
                        &r.namespace().unwrap_or_default(),
                        &r.name_any(),
                    );
                    o.observe(1, &[kind, ns, name, KeyValue::new("reason", reason)]);
                }
            }
            for r in cluster_repositories.state() {
                let Some(st) = r.status.as_ref() else {
                    continue;
                };
                if let Some(reason) = breaker_open_reason(st.phase.as_ref(), &st.conditions) {
                    let [kind, ns, name] =
                        repo_health_attrs("ClusterRepository", "", &r.name_any());
                    o.observe(1, &[kind, ns, name, KeyValue::new("reason", reason)]);
                }
            }
        })
        .build();
}

/// `kind`/`namespace`/`name` attributes for the repository breaker gauges,
/// matching `kopiur_resource_phase` (a `ClusterRepository` gets `namespace=""`).
fn repo_health_attrs(kind: &'static str, ns: &str, name: &str) -> [KeyValue; 3] {
    [
        KeyValue::new("kind", kind),
        KeyValue::new("namespace", ns.to_string()),
        KeyValue::new("name", name.to_string()),
    ]
}

/// Value for `kopiur_repository_consecutive_backend_failures`: `Some` whenever
/// health status exists (the probe has run), defaulting an unset counter to 0 —
/// a recovered repository's explicit 0 is informative, while a repository whose
/// probe never ran is genuinely unknown and gets no series. Pure so the
/// emission rule is unit-tested off-OTel.
pub(in crate::metrics) fn repo_consecutive_backend_failures(
    health: Option<&kopiur_api::repository::RepositoryHealthStatus>,
) -> Option<i64> {
    health.map(|h| h.consecutive_probe_failures.unwrap_or(0))
}

/// Value for `kopiur_repository_breaker_open_since_timestamp_seconds`: `Some`
/// (the `firstFailureAt` unix seconds) ONLY while the breaker is open — phase
/// `Degraded` AND `BackendReachable=False` — so the series exists exactly for
/// the open window and disappears on recovery. Pure so the open-window rule is
/// unit-tested off-OTel.
pub(in crate::metrics) fn breaker_open_since(
    phase: Option<&kopiur_api::RepositoryPhase>,
    health: Option<&kopiur_api::repository::RepositoryHealthStatus>,
    conditions: &[k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition],
) -> Option<i64> {
    if phase != Some(&kopiur_api::RepositoryPhase::Degraded) {
        return None;
    }
    let backend_unreachable = conditions
        .iter()
        .any(|c| c.type_ == crate::consts::BACKEND_REACHABLE_CONDITION && c.status == "False");
    if !backend_unreachable {
        return None;
    }
    health?
        .first_failure_at
        .as_deref()
        .and_then(kopiur_api::common::rfc3339_unix_secs)
}

/// The `reason` label for `kopiur_repository_breaker_open`: `Some` exactly for
/// the same open window as [`breaker_open_since`] (phase `Degraded` +
/// `BackendReachable=False`), carrying the failure kind so alerting can
/// distinguish a hard outage (`unreachable`/`vanished` — backups, replication
/// AND maintenance paused) from the self-healing slow-connect spiral
/// (`timed_out` — maintenance keeps running, deadline escalation is automatic;
/// issues #413/#414). Label values match `ProbeFailureKind::label()`; a reason
/// this build has never seen maps to `other` rather than an unbounded label.
pub(in crate::metrics) fn breaker_open_reason(
    phase: Option<&kopiur_api::RepositoryPhase>,
    conditions: &[k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition],
) -> Option<&'static str> {
    if phase != Some(&kopiur_api::RepositoryPhase::Degraded) {
        return None;
    }
    let c = conditions
        .iter()
        .find(|c| c.type_ == crate::consts::BACKEND_REACHABLE_CONDITION && c.status == "False")?;
    Some(match c.reason.as_str() {
        r if r == crate::consts::BACKEND_UNREACHABLE_REASON => {
            crate::health::ProbeFailureKind::Unreachable.label()
        }
        r if r == crate::consts::REPOSITORY_VANISHED_REASON => {
            crate::health::ProbeFailureKind::Vanished.label()
        }
        r if r == crate::consts::PROBE_DEADLINE_EXCEEDED_REASON => {
            crate::health::ProbeFailureKind::TimedOut.label()
        }
        _ => "other",
    })
}
