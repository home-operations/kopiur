//! Reconcile-loop and kube client/watch-plumbing instruments, and their
//! recording methods on [`Metrics`].

use opentelemetry::KeyValue;
use opentelemetry::metrics::{Counter, Histogram, Meter};

use super::Metrics;

/// Reconcile loop (kube-rs standard) plus the kube client + watch plumbing.
#[derive(Clone)]
pub(super) struct ReconcileInstruments {
    // Reconcile loop (kube-rs standard).
    reconciliations: Counter<u64>,
    reconcile_errors: Counter<u64>,
    reconcile_duration: Histogram<f64>,
    failure_events_dropped: Counter<u64>,

    // Kube client + watch plumbing (issue #382: the apiserver load had to be
    // attributed from the apiserver's own metrics; these make it self-reported).
    kube_client_requests: Counter<u64>,
    watcher_restarts: Counter<u64>,
}

impl ReconcileInstruments {
    /// Build every instrument of this family on the shared meter.
    pub(super) fn new(m: &Meter) -> Self {
        let reconciliations = m
            .u64_counter("kopiur_controller_reconciliations")
            .with_description("Total reconciliations per CRD kind.")
            .build();
        let reconcile_errors = m
            .u64_counter("kopiur_controller_reconcile_errors")
            .with_description("Total reconcile errors per CRD kind and error class.")
            .build();
        let failure_events_dropped = m
            .u64_counter("kopiur_controller_failure_events_dropped")
            .with_description(
                "Reconcile-failure Warning Events dropped instead of published, by cause \
                 (transport = API server unreachable; saturated = too many in-flight \
                 publishes; timeout = publish timed out). A burst usually means an API \
                 server outage.",
            )
            .build();
        let reconcile_duration = m
            .f64_histogram("kopiur_controller_reconcile_duration_seconds")
            .with_description("Reconcile duration in seconds per CRD kind.")
            .with_boundaries(vec![0.01, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0])
            .build();
        // --- kube client + watch plumbing (issue #382) ---
        let kube_client_requests = m
            .u64_counter("kopiur_kube_client_requests")
            .with_description(
                "HTTP requests the controller sends to the API server, by verb, group \
                 ('' = core, as in apiserver_request_total), kind (resource plural, plus \
                 '/subresource', or 'other'), and client (main = watches and reconcilers, \
                 exec = workloadExec, election = the leader Lease).",
            )
            .build();
        let watcher_restarts = m
            .u64_counter("kopiur_watcher_restarts")
            .with_description(
                "Watch errors on kopiur's own watch streams, by watched kind. Each error \
                 restarts the watch; a sustained rate means watch churn and extra LIST load.",
            )
            .build();
        Self {
            reconciliations,
            reconcile_errors,
            reconcile_duration,
            failure_events_dropped,
            kube_client_requests,
            watcher_restarts,
        }
    }
}

impl Metrics {
    // ---- reconcile loop ----------------------------------------------------

    /// Record a completed reconcile of `kind` lasting `seconds`.
    pub fn record_reconcile(&self, kind: &str, seconds: f64) {
        let attrs = [KeyValue::new("kind", kind.to_string())];
        self.reconcile.reconciliations.add(1, &attrs);
        self.reconcile.reconcile_duration.record(seconds, &attrs);
    }

    /// Record a reconcile error of `kind` with the given error `class`.
    pub fn record_error(&self, kind: &str, class: &str) {
        self.reconcile.reconcile_errors.add(
            1,
            &[
                KeyValue::new("kind", kind.to_string()),
                KeyValue::new("class", class.to_string()),
            ],
        );
    }

    /// Count a reconcile-failure Warning Event that was dropped instead of
    /// published. `cause` ∈ {"transport", "saturated", "timeout"} — see the
    /// counter description; a burst is the /metrics-visible signature of an
    /// apiserver outage (when Events themselves cannot get through).
    pub fn record_failure_event_dropped(&self, cause: &'static str) {
        self.reconcile
            .failure_events_dropped
            .add(1, &[KeyValue::new("cause", cause)]);
    }

    // ---- kube client + watch plumbing ---------------------------------------

    /// Build the tower [`crate::kube_metrics::KubeClientMetricsLayer`] that
    /// stamps `kopiur_kube_client_requests_total{..., client}` on every request
    /// of one kube client. `client` is a closed set at the call sites
    /// (`main`/`exec`/`election` in `startup::run`) — a `&'static str` so a new
    /// pool can't mint an unbounded label value at runtime.
    pub fn kube_client_layer(
        &self,
        client: &'static str,
    ) -> crate::kube_metrics::KubeClientMetricsLayer {
        crate::kube_metrics::KubeClientMetricsLayer::new(
            self.reconcile.kube_client_requests.clone(),
            client,
        )
    }

    /// Count one watch-stream error (→ backoff + watch restart) on a stream
    /// kopiur drives itself, labeled by the watched `kind`. `&str` (not
    /// `&'static`) because the referent streams derive the kind from
    /// `K::kind()` at runtime — still bounded: it is always a Kubernetes kind
    /// name, never free text.
    pub fn inc_watcher_restart(&self, kind: &str) {
        self.reconcile
            .watcher_restarts
            .add(1, &[KeyValue::new("kind", kind.to_string())]);
    }
}
