use super::*;

#[test]
fn recorded_metrics_reach_the_prometheus_exposition() {
    let metrics = UiMetrics::new(Arc::new(MetricsProvider::new("kopiur-ui-test")));

    metrics.inc_request("/api/v1/me", 200, &IdentitySource::TrustedHeaders);
    metrics.inc_request("/api/v1/me", 401, &IdentitySource::Anonymous);
    metrics.inc_session_started();
    metrics.inc_download_incomplete(DownloadIncomplete::Short);
    metrics.inc_sar(false);
    metrics.set_identity_cache_size(3);
    metrics.set_exec_inflight(1);
    metrics.set_cache_objects("Snapshot", 12);
    metrics.set_sar_cache_size(7);

    let text = String::from_utf8(metrics.gather()).expect("exposition must be UTF-8");

    // The names the chart's ServiceMonitor and the docs promise. The
    // exporter appends `_total` to counters, so assert the exported name.
    for needle in [
        "kopiur_ui_requests_total",
        "kopiur_ui_identity_cache_size",
        "kopiur_ui_sessions_started_total",
        "kopiur_ui_download_incomplete_total",
        "kopiur_ui_exec_inflight",
        "kopiur_ui_cache_objects",
        "kopiur_ui_sar_total",
        "kopiur_ui_sar_cache_size",
    ] {
        assert!(text.contains(needle), "missing {needle} in:\n{text}");
    }

    // The labels a dashboard joins on.
    assert!(
        text.contains("identity_source=\"trusted-headers\""),
        "{text}"
    );
    assert!(text.contains("identity_source=\"anonymous\""), "{text}");
    assert!(text.contains("cause=\"download-short\""), "{text}");
    assert!(text.contains("allowed=\"false\""), "{text}");
}

#[test]
fn every_identity_source_and_download_cause_has_a_distinct_label() {
    let labels = [
        identity_source_label(&IdentitySource::TrustedHeaders),
        identity_source_label(&IdentitySource::Anonymous),
    ];
    assert_ne!(labels[0], labels[1]);

    let causes = [
        DownloadIncomplete::Short,
        DownloadIncomplete::Overrun,
        DownloadIncomplete::ClientCancelled,
    ];
    let labels: std::collections::BTreeSet<_> = causes.iter().map(|c| c.label()).collect();
    assert_eq!(
        labels.len(),
        causes.len(),
        "two causes sharing a label would merge an integrity failure into an \
             expected-nonzero bucket: {labels:?}"
    );
}

#[test]
fn only_a_size_mismatch_counts_as_an_integrity_failure() {
    // The split the alert rule is written against: a person cancelling a
    // download must never fire the "the backup may be corrupt" page.
    assert!(DownloadIncomplete::Short.is_integrity_failure());
    assert!(DownloadIncomplete::Overrun.is_integrity_failure());
    assert!(!DownloadIncomplete::ClientCancelled.is_integrity_failure());
}
