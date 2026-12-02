//! Repository parameter payloads (epoch parameters, blob retention) and the
//! pure drift checks between desired and observed `repository status`.

use serde::{Deserialize, Serialize};

/// One MiB in bytes. kopia's `--epoch-advance-on-size-mb` flag multiplies by this — `7`
/// yields `7340032`, NOT 7_000_000 — even though its own log renders the result as "7.3 MB".
/// Getting this wrong makes the drift comparison below never converge, which would re-run
/// `set-parameters` on every bootstrap and invalidate every other client's format cache each
/// time.
const MIB: i64 = 1_048_576;

/// Serializable mirror of the epoch knobs from `Repository.spec.parameters.epoch`, carried
/// on [`BootstrapRepositoryOp`](super::BootstrapRepositoryOp). `serde(default)` throughout: an older controller's work
/// spec has no `parameters` key and must still decode.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EpochParametersSpec {
    /// Go-style duration, already rendered with a unit for kopia's CLI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_duration: Option<String>,
    /// Go-style duration, already rendered with a unit for kopia's CLI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_frequency: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[allow(missing_docs)]
    pub advance_on_count: Option<i64>,
    /// MiB (kopia's flag is `-mb` but means MiB).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advance_on_size_mb: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[allow(missing_docs)]
    pub checkpoint_frequency: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[allow(missing_docs)]
    pub delete_parallelism: Option<i64>,
}

impl EpochParametersSpec {
    /// Build from the api crate's `EpochParameters`, rendering each duration through
    /// [`kopiur_api::render_go_duration`] so what reaches kopia's argv is never the user's
    /// raw text. kopia rejects a bare number (`3600`) that `parse_go_duration` accepts, so
    /// passing the string through would admit at the webhook and fail in the mover; an
    /// unparseable value (already rejected at admission) drops to `None` rather than
    /// forwarding garbage.
    pub fn from_api(e: &kopiur_api::repository::EpochParameters) -> Self {
        let render = |s: &Option<String>| -> Option<String> {
            s.as_deref()
                .and_then(kopiur_api::parse_go_duration)
                .map(kopiur_api::render_go_duration)
        };
        Self {
            min_duration: render(&e.min_duration),
            refresh_frequency: render(&e.refresh_frequency),
            advance_on_count: e.advance_on_count,
            advance_on_size_mb: e.advance_on_size_mb,
            checkpoint_frequency: e.checkpoint_frequency,
            delete_parallelism: e.delete_parallelism,
        }
    }

    /// Whether nothing is declared (so the whole set-parameters step is skipped and a
    /// repository that never mentions `spec.parameters` is completely unaffected).
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// The `set-parameters` flags needed to bring `observed` in line with `desired`, or `None`
/// when they already agree.
///
/// Pure and unit-tested, deliberately mirroring [`maintenance_restamp_target`](super::maintenance_restamp_target): read live
/// state, compare, mutate only on drift. That matters more here than for the maintenance
/// owner — `kopia repository set-parameters` invalidates every other client's cached format
/// blob, so an unconditional apply would churn the whole fleet on every bootstrap.
///
/// Comparison is in kopia's OWN units (nanoseconds, bytes), never on the rendered strings:
/// `"6h"`, `"360m"` and `"21600s"` are the same parameter, and a string compare would report
/// drift forever.
pub fn epoch_drift(
    desired: &EpochParametersSpec,
    observed: Option<&kopiur_kopia::model::EpochParameters>,
) -> Option<kopiur_kopia::client::SetParametersArgs> {
    if desired.is_empty() {
        return None;
    }
    // No observation (older kopia, or a status we could not read) → apply what is declared
    // rather than silently skip. `set-parameters` is idempotent.
    let Some(o) = observed else {
        return Some(kopiur_kopia::client::SetParametersArgs {
            epoch_min_duration: desired.min_duration.clone(),
            epoch_refresh_frequency: desired.refresh_frequency.clone(),
            epoch_advance_on_count: desired.advance_on_count,
            epoch_advance_on_size_mb: desired.advance_on_size_mb,
            epoch_checkpoint_frequency: desired.checkpoint_frequency,
            epoch_delete_parallelism: desired.delete_parallelism,
            // Epoch drift never touches retention; `parameters_drift` merges the two.
            retention_mode: None,
            retention_period: None,
        });
    };
    // Compare a desired duration against an observed nanosecond count.
    //
    // `try_from`, never `as`: `as` on a u128 that exceeds i64::MAX WRAPS (silently, and to
    // a negative number), which would report drift against every possible observation and
    // re-run set-parameters on every bootstrap. Admission rejects durations beyond kopia's
    // i64-nanosecond range, so this is the belt to that braces — an unrepresentable value
    // is treated as "no comparable target" rather than as garbage.
    let dur_drift = |want: &Option<String>, have_ns: i64| -> Option<String> {
        let want = want.as_deref()?;
        let want_ns = i64::try_from(kopiur_api::parse_go_duration(want)?.as_nanos()).ok()?;
        (want_ns != have_ns).then(|| want.to_string())
    };
    let num_drift = |want: Option<i64>, have: i64| -> Option<i64> { want.filter(|w| *w != have) };
    let args = kopiur_kopia::client::SetParametersArgs {
        epoch_min_duration: dur_drift(&desired.min_duration, o.min_epoch_duration_ns),
        epoch_refresh_frequency: dur_drift(
            &desired.refresh_frequency,
            o.epoch_refresh_frequency_ns,
        ),
        epoch_advance_on_count: num_drift(desired.advance_on_count, o.advance_on_count),
        // MiB on the flag, bytes in the report — so compare in BYTES, never in MiB (#458).
        //
        // kopia stores this threshold as `declared << 20`, so `desired * MIB` is bit-for-bit
        // what a converged repository reports and the comparison converges exactly. The
        // inverse (`observed / MIB`) truncates: a repository holding 10 MiB + 1 byte reads
        // back as `10`, a declared `10` looks converged, and kopiur silently never corrects
        // a threshold the user asked for.
        //
        // `saturating_mul`, not `*`: a declared value near i64::MAX would otherwise overflow
        // (a debug-build panic in the mover, a wrapped negative in release). Saturation can
        // only ever read as drift, which sends the value to kopia and surfaces its refusal
        // as the Warning event — the honest outcome for a value no repository can hold.
        epoch_advance_on_size_mb: desired
            .advance_on_size_mb
            .filter(|w| w.saturating_mul(MIB) != o.advance_on_total_size_bytes),
        epoch_checkpoint_frequency: num_drift(desired.checkpoint_frequency, o.checkpoint_frequency),
        epoch_delete_parallelism: num_drift(desired.delete_parallelism, o.delete_parallelism),
        // Epoch drift never touches retention; `parameters_drift` merges the two.
        retention_mode: None,
        retention_period: None,
    };
    (!args.is_empty()).then_some(args)
}

/// `bytes → MiB`, rounded UP — hand-rolled because `i64::div_ceil` is still unstable
/// (`int_roundings`) and this crate builds on stable.
///
/// `saturating_add` keeps the `+ (MIB - 1)` bias from overflowing on a pathological
/// observation. The negative branch is not decoration: Rust's integer division truncates
/// toward zero, which for a negative value already IS the ceiling, so routing negatives
/// through the biased form would round them the wrong way.
fn bytes_to_mib_ceil(bytes: i64) -> i64 {
    if bytes < 0 {
        bytes / MIB
    } else {
        bytes.saturating_add(MIB - 1) / MIB
    }
}

/// Mirror kopia's reported epoch parameters into the api crate's status type, rendering
/// nanosecond durations back to Go-style strings so `status.parameters.epoch` is directly
/// comparable to `spec.parameters.epoch`.
pub fn observed_epoch(
    o: &kopiur_kopia::model::EpochParameters,
) -> kopiur_api::repository::ObservedEpochParameters {
    let dur =
        |ns: i64| kopiur_api::render_go_duration(std::time::Duration::from_nanos(ns.max(0) as u64));
    kopiur_api::repository::ObservedEpochParameters {
        enabled: o.enabled,
        min_duration: dur(o.min_epoch_duration_ns),
        refresh_frequency: dur(o.epoch_refresh_frequency_ns),
        cleanup_safety_margin: dur(o.cleanup_safety_margin_ns),
        advance_on_count: o.advance_on_count,
        // Rounded UP (#458). The mirror exists to be honest about what the repository holds,
        // and kopia's byte threshold need not be a whole number of MiB (`set-parameters`
        // only writes multiples, but a repository configured by hand or by a future kopia
        // need not be). Rounding down would print exactly the declared value while the
        // repository held something else — re-introducing, in `status`, the silent
        // convergence that `epoch_drift` was just fixed to stop. Drift itself is computed on
        // the exact byte count, never on this rounded mirror.
        advance_on_size_mb: bytes_to_mib_ceil(o.advance_on_total_size_bytes),
        checkpoint_frequency: o.checkpoint_frequency,
        delete_parallelism: o.delete_parallelism,
    }
}

/// Object-lock blob retention for the work spec (#332).
///
/// **Deliberately has no `Default` impl**, and rides `BootstrapRepositoryOp` as an
/// `Option<_>` rather than as an `is_empty()` sentinel the way [`EpochParametersSpec`] does.
/// That difference is load-bearing: `mode` is mandatory, so *some* value would have to be the
/// default, and whichever one it was would make "the user never mentioned blobRetention"
/// indistinguishable from "the user asked to disable it". A repository that never declares
/// retention would then issue `--retention-mode none` and silently strip a lock configured by
/// hand. `None` = unmanaged, `Some(mode: "none")` = disable, and the absent `Default` is what
/// stops the sentinel pattern being reintroduced.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlobRetentionSpec {
    /// kopia's argv value: `"none"`, `"GOVERNANCE"`, or `"COMPLIANCE"`.
    pub mode: String,
    /// Go-style duration, already rendered with a unit for kopia's CLI. `None` when
    /// disabling — kopia ignores a period on the `none` path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub period: Option<String>,
}

impl BlobRetentionSpec {
    /// Build from the api crate's `BlobRetention`, rendering the period through
    /// [`kopiur_api::render_go_duration`] for the same reason [`EpochParametersSpec::from_api`]
    /// does — what reaches kopia's argv is never the user's raw text.
    ///
    /// Returns `None` for `disabled: false`. That is not "enable": there is nothing to enable
    /// without a mode and a period, so it reads as "leave the repository alone", exactly like
    /// omitting the block. Erring toward doing nothing is the only safe reading for a
    /// ransomware control.
    pub fn from_api(r: &kopiur_api::repository::BlobRetention) -> Option<Self> {
        use kopiur_api::repository::BlobRetention as B;
        let render = |w: &kopiur_api::repository::RetentionWindow| {
            kopiur_api::parse_go_duration(&w.period).map(kopiur_api::render_go_duration)
        };
        match r {
            B::Governance(w) => Some(Self {
                mode: "GOVERNANCE".into(),
                period: render(w),
            }),
            B::Compliance(w) => Some(Self {
                mode: "COMPLIANCE".into(),
                period: render(w),
            }),
            B::Disabled(true) => Some(Self {
                mode: "none".into(),
                period: None,
            }),
            B::Disabled(false) => None,
        }
    }
}

/// The `set-parameters` flags needed to bring observed blob retention in line with `desired`,
/// or `None` when they already agree.
///
/// Same doctrine as [`epoch_drift`]: compare in kopia's OWN units (nanoseconds), never on the
/// rendered strings, and mutate only on drift because `set-parameters` invalidates every other
/// client's cached format blob.
pub fn blob_retention_drift(
    desired: Option<&BlobRetentionSpec>,
    observed: Option<&kopiur_kopia::model::BlobRetention>,
) -> Option<kopiur_kopia::client::SetParametersArgs> {
    // Unmanaged: the repository is never touched. This is the inert case that makes adding
    // the feature a no-op for every existing repository.
    let desired = desired?;

    if desired.mode == "none" {
        // Only disable what is actually on. When nothing was observed we cannot tell whether
        // there is anything to disable, and a blind `--retention-mode=none` against a backend
        // that cannot object-lock hard-fails — so do nothing. This asymmetry with the enable
        // path below (which DOES apply on no observation) is deliberate.
        let currently_on = observed.is_some_and(|o| o.is_enabled());
        return currently_on.then(|| kopiur_kopia::client::SetParametersArgs {
            retention_mode: Some("none".into()),
            ..Default::default()
        });
    }

    // `try_from`, never `as` — see `epoch_drift`: a wrapping cast reports drift against every
    // observation and re-applies on every bootstrap forever.
    let want_period = desired.period.as_deref()?;
    let want_ns = i64::try_from(kopiur_api::parse_go_duration(want_period)?.as_nanos()).ok()?;
    let converged = observed.is_some_and(|o| o.mode == desired.mode && o.period_ns == want_ns);
    // Emit BOTH flags whenever either drifts: kopia validates the merged blobcfg, and sending
    // the pair unconditionally is one fewer invariant to keep true.
    (!converged).then(|| kopiur_kopia::client::SetParametersArgs {
        retention_mode: Some(desired.mode.clone()),
        retention_period: Some(want_period.to_string()),
        ..Default::default()
    })
}

/// Every `set-parameters` flag needed this bootstrap, in ONE invocation.
///
/// Epoch tuning and blob retention are independent settings that share a single kopia
/// command, and that command rewrites the repository-global format blob — forcing every other
/// kopia client to reconnect. Applying them as two commands would pay that cost twice, so the
/// two drift results are merged here rather than dispatched separately.
pub fn parameters_drift(
    epoch_desired: &EpochParametersSpec,
    epoch_observed: Option<&kopiur_kopia::model::EpochParameters>,
    retention_desired: Option<&BlobRetentionSpec>,
    retention_observed: Option<&kopiur_kopia::model::BlobRetention>,
) -> Option<kopiur_kopia::client::SetParametersArgs> {
    let epoch = epoch_drift(epoch_desired, epoch_observed);
    let retention = blob_retention_drift(retention_desired, retention_observed);
    match (epoch, retention) {
        (None, None) => None,
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        // Disjoint field sets, so the merge is total: retention's two fields over epoch's six.
        (Some(a), Some(b)) => Some(kopiur_kopia::client::SetParametersArgs {
            retention_mode: b.retention_mode,
            retention_period: b.retention_period,
            ..a
        }),
    }
}

/// Mirror kopia's reported blob retention into the api crate's status type, rendering the
/// nanosecond period back to a Go-style string so `status.parameters.blobRetention` is
/// directly comparable to `spec.parameters.blobRetention`.
pub fn observed_blob_retention(
    o: &kopiur_kopia::model::BlobRetention,
) -> kopiur_api::repository::ObservedBlobRetention {
    kopiur_api::repository::ObservedBlobRetention {
        enabled: o.is_enabled(),
        mode: o.mode.clone(),
        period: kopiur_api::render_go_duration(std::time::Duration::from_nanos(
            o.period_ns.max(0) as u64
        )),
    }
}
