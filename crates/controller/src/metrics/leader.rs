//! Leader-election instruments and their recording methods on [`Metrics`].

use opentelemetry::KeyValue;
use opentelemetry::metrics::{Counter, Gauge, Histogram, Meter};

use super::Metrics;

/// Leader election. #319 was invisible on /metrics — it could only be found
/// by grepping logs — so the election now reports its own health.
#[derive(Clone)]
pub(super) struct LeaderInstruments {
    leader_is_leader: Gauge<i64>,
    leader_transitions: Counter<u64>,
    leader_renew_failures: Counter<u64>,
    leader_renew_duration: Histogram<f64>,
}

impl LeaderInstruments {
    /// Build every instrument of this family on the shared meter.
    pub(super) fn new(m: &Meter) -> Self {
        // --- leader election ---
        //
        // Issue #319 (the controller abdicating ~15×/day off ordinary API
        // latency) was diagnosable only by grepping logs for "abdicating": there
        // was no /metrics signal at all. `leader_renew_duration` is the one that
        // would have shown it in a single panel — a p99 pinned at the renew
        // deadline is the whole story — and the others make flapping alertable.
        let leader_is_leader = m
            .i64_gauge("kopiur_leader_is_leader")
            .with_description(
                "1 if this replica holds the leader Lease, 0 otherwise. Resource gauges are \
                 reported only by the leader.",
            )
            .build();
        let leader_transitions = m
            .u64_counter("kopiur_leader_transitions")
            .with_description(
                "Times this replica became leader. Normally once per process start; a \
                 climbing rate means leadership is flapping.",
            )
            .build();
        let leader_renew_failures = m
            .u64_counter("kopiur_leader_renew_failures")
            .with_description(
                "Failed leader Lease renew attempts, by reason (stalled|transport|conflict). \
                 They are retried and do not by themselves lose leadership; a sustained rate \
                 is an early warning.",
            )
            .build();
        let leader_renew_duration = m
            .f64_histogram("kopiur_leader_renew_duration_seconds")
            .with_description(
                "Duration of one leader Lease renew attempt. Healthy is a few milliseconds; \
                 a p99 near the renew deadline means leadership is at risk.",
            )
            .with_boundaries(vec![0.005, 0.01, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0])
            .build();
        Self {
            leader_is_leader,
            leader_transitions,
            leader_renew_failures,
            leader_renew_duration,
        }
    }
}

impl Metrics {
    /// Record whether this replica currently holds the election Lease, bumping
    /// the transition counter on each acquisition.
    pub fn set_leader(&self, leading: bool) {
        self.leader.leader_is_leader.record(leading as i64, &[]);
        if leading {
            self.leader.leader_transitions.add(1, &[]);
        }
    }

    /// Record one renew attempt: how long it took, and why it failed if it did.
    ///
    /// `reason` is `None` on success. Kept as a closed set of `&'static str`
    /// at the call sites rather than free-form text — this is a metric label,
    /// and unbounded cardinality here would be a footgun on a busy cluster.
    pub fn record_leader_renew(&self, seconds: f64, reason: Option<&'static str>) {
        self.leader.leader_renew_duration.record(seconds, &[]);
        if let Some(reason) = reason {
            self.leader
                .leader_renew_failures
                .add(1, &[KeyValue::new("reason", reason)]);
        }
    }
}
