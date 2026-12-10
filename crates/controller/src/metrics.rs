//! Controller metrics (ADR §4.13 / §4.10).
//!
//! Instrumented **once** against the OpenTelemetry metrics API and fanned out to
//! two readers by [`kopiur_telemetry::MetricsProvider`]: an always-on Prometheus
//! exporter (the `/metrics` pull endpoint + `ServiceMonitor`) and — when
//! `OTEL_EXPORTER_OTLP_ENDPOINT` is set — an OTLP push reader. Recording a value
//! updates both; there is no double instrumentation.
//!
//! Every metric is under the `kopiur_` namespace. The Prometheus exporter
//! applies the usual OTel→Prometheus conventions, so a `u64_counter` named
//! `kopiur_controller_reconciliations` is exported as
//! `kopiur_controller_reconciliations_total`. The `/metrics` text is rendered by
//! [`Metrics::gather`]; the HTTP server lives in `lib.rs`.
//!
//! [`Metrics`] is cloned into the shared [`crate::context::Context`]; the
//! OpenTelemetry instruments and the provider are internally reference-counted,
//! so clones share state.

use std::sync::Arc;

use opentelemetry::metrics::Meter;

use kopiur_telemetry::MetricsProvider;

mod bound;
mod credentials;
mod labels;
mod leader;
mod observers;
mod reconcile;
mod repository;
mod snapshot;

pub use bound::{Owned, OwnerKind};
pub use labels::{
    BatchJobOutcome, BatchMemberOutcome, PolicyCascadeMode, ReplicationKind, ReplicationRunOutcome,
    ReplicationRunTrigger, SeedOutcomeLabel, SnapshotDeletionOutcome,
};
pub use observers::ResourceStores;

/// Resident set size (RSS) of the current process in bytes, read from Linux
/// `/proc/self/statm` (field 2 is the resident page count). Returns `None` off
/// Linux or on any read/parse failure, so the gauge is simply absent rather than
/// fabricated — telemetry is non-critical.
fn resident_memory_bytes() -> Option<i64> {
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    let resident_pages: i64 = statm.split_whitespace().nth(1)?.parse().ok()?;
    // SAFETY: `sysconf` is a pure lookup with no preconditions or side effects.
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    (page_size > 0).then(|| resident_pages.saturating_mul(page_size))
}

/// All controller metrics, sharing one meter provider + Prometheus registry.
///
/// The instruments are grouped by family, one submodule each, and every
/// family's recording methods are `impl Metrics` blocks beside its
/// instruments. Store-backed observable gauges are not held here at all; see
/// [`Metrics::register_resource_observers`].
#[derive(Clone)]
pub struct Metrics {
    provider: Arc<MetricsProvider>,
    reconcile: reconcile::ReconcileInstruments,
    snapshot: snapshot::SnapshotInstruments,
    credentials: credentials::CredentialInstruments,
    repository: repository::RepositoryInstruments,
    leader: leader::LeaderInstruments,
    /// The object-bound instruments' registry ([`bound`]), registered with
    /// the reflector stores by [`Metrics::register_resource_observers`].
    bound: bound::Registry,
}

impl Default for Metrics {
    fn default() -> Self {
        Self::new()
    }
}

impl Metrics {
    /// Build the meter provider (Prometheus + optional OTLP) and every
    /// instrument. Infallible: a provider build failure degrades to an empty
    /// `/metrics` rather than crashing the controller (telemetry is non-critical).
    pub fn new() -> Self {
        let provider = MetricsProvider::new("kopiur-controller");
        let m = provider.meter();
        let reconcile = reconcile::ReconcileInstruments::new(m);
        register_process_gauges(m);
        let leader = leader::LeaderInstruments::new(m);
        let bound = bound::Registry::default();
        let snapshot = snapshot::SnapshotInstruments::new(m, &bound);
        let credentials = credentials::CredentialInstruments::new(m);
        let repository = repository::RepositoryInstruments::new(m, &bound);

        Metrics {
            provider: Arc::new(provider),
            reconcile,
            snapshot,
            credentials,
            repository,
            leader,
            bound,
        }
    }

    // ---- exposition --------------------------------------------------------

    /// Render the Prometheus text exposition for the `/metrics` endpoint.
    pub fn gather(&self) -> Vec<u8> {
        self.provider.gather()
    }
}

// Process RSS, sampled at scrape time. The returned handle is a phantom
// marker — the callback is retained by the meter provider — so it is built
// and discarded. Surfaces the controller's footprint on `/metrics` and guards
// the memory-reduction work (mimalloc, worker-thread cap, scoped/metadata
// watches) against regressions. Bytes; absent off Linux.
// Bytes are in the name (matching kopiur_snapshot_size_bytes etc.) with no
// `with_unit` — the Prometheus exporter appends a unit suffix, which would
// otherwise produce a doubled `..._bytes_bytes`.
fn register_process_gauges(m: &Meter) {
    let _ = m
        .i64_observable_gauge("kopiur_process_resident_memory_bytes")
        .with_description("Resident set size (RSS) of the controller process, in bytes.")
        .with_callback(|observer| {
            if let Some(rss) = resident_memory_bytes() {
                observer.observe(rss, &[]);
            }
        })
        .build();
}

#[cfg(test)]
mod tests;
