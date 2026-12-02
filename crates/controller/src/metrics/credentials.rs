//! Credential-projection and periodic-sweep instruments (projected Secrets,
//! work-spec ConfigMaps, VolumeGroupSnapshots) and their recording methods on
//! [`Metrics`].

use opentelemetry::KeyValue;
use opentelemetry::metrics::{Counter, Gauge, Meter};

use super::Metrics;

/// Credential projection and the periodic sweep's reclaim/leak instruments.
#[derive(Clone)]
pub(super) struct CredentialInstruments {
    work_spec_cms_swept: Counter<u64>,
    projected_secrets_swept: Counter<u64>,
    creds_secrets_reaped: Counter<u64>,
    projected_secrets_live: Gauge<i64>,
    group_snapshots_live: Gauge<i64>,
    secrets_projected: Counter<u64>,
}

impl CredentialInstruments {
    /// Build every instrument of this family on the shared meter.
    pub(super) fn new(m: &Meter) -> Self {
        let work_spec_cms_swept = m
            .u64_counter("kopiur_work_spec_cms_swept")
            .with_description("Orphaned mover work-spec ConfigMaps deleted by the periodic sweep.")
            .build();
        let projected_secrets_swept = m
            .u64_counter("kopiur_projected_secrets_swept")
            .with_description(
                "Legacy per-run projected credential Secrets deleted by the periodic sweep.",
            )
            .build();
        let creds_secrets_reaped = m
            .u64_counter("kopiur_creds_secrets_reaped")
            .with_description(
                "Projected credential Secrets deleted once no mover Job needs them, by `by` \
                 (terminal = the owning CR's reconciler, sweep = the periodic sweep). A steady \
                 `by=sweep` rate means the reconciler cleanup is not working.",
            )
            .build();
        let projected_secrets_live = m
            .i64_gauge("kopiur_projected_secrets_live")
            .with_description(
                "Projected credential Secrets that currently exist, sampled each sweep. \
                 Alert on deriv() > 0 over a day (a leak).",
            )
            .build();
        let group_snapshots_live = m
            .i64_gauge("kopiur_volume_group_snapshots_live")
            .with_description(
                "Shared CSI VolumeGroupSnapshots that currently exist, sampled each sweep. \
                 Alert on deriv() > 0 over a day (a leak).",
            )
            .build();
        let secrets_projected = m
            .u64_counter("kopiur_secrets_projected")
            .with_description(
                "Credential Secrets copied into a mover Job's namespace \
                 (spec.credentialProjection).",
            )
            .build();
        Self {
            work_spec_cms_swept,
            projected_secrets_swept,
            creds_secrets_reaped,
            projected_secrets_live,
            group_snapshots_live,
            secrets_projected,
        }
    }
}

impl Metrics {
    /// Count `n` credential Secrets projected into mover namespace `ns` (opt-in
    /// `spec.credentialProjection`).
    pub fn inc_secrets_projected(&self, ns: &str, n: u64) {
        self.credentials
            .secrets_projected
            .add(n, &[KeyValue::new("namespace", ns.to_string())]);
    }

    /// Count `n` orphaned work-spec ConfigMaps deleted by one sweep pass.
    pub fn inc_work_spec_cms_swept(&self, n: u64) {
        self.credentials.work_spec_cms_swept.add(n, &[]);
    }

    /// Count `n` legacy per-run projected credential Secrets deleted by one
    /// sweep pass.
    pub fn inc_projected_secrets_swept(&self, n: u64) {
        self.credentials.projected_secrets_swept.add(n, &[]);
    }

    /// Count `n` projected credential Secrets reaped once no mover Job could still
    /// load them. `by` is the mechanism — `terminal` (the consuming CR's reconciler)
    /// or `sweep` (the periodic backstop) — and the two are deliberately NOT summed:
    /// in steady state the reconciler should get there first, so a persistent
    /// `by=sweep` rate is the signal that its reap has stopped firing.
    pub fn inc_creds_secrets_reaped(&self, by: &'static str, n: u64) {
        self.credentials
            .creds_secrets_reaped
            .add(n, &[opentelemetry::KeyValue::new("by", by)]);
    }

    /// Record the projected credential Secrets alive after a sweep pass.
    pub fn set_projected_secrets_live(&self, n: i64) {
        self.credentials.projected_secrets_live.record(n, &[]);
    }

    /// Record the shared `VolumeGroupSnapshot`s alive after a sweep pass.
    pub fn set_group_snapshots_live(&self, n: i64) {
        self.credentials.group_snapshots_live.record(n, &[]);
    }
}
