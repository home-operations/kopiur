//! Annotation-requested (`kubectl kopiur maintenance run`) runs: the annotation
//! parser, the run mode, and the manual-run lifecycle phase.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The `kubectl kopiur` invocation that stamps a `Maintenance` run request,
/// quoted in the fix hint when the annotation does not parse.
const MAINTENANCE_RUN_COMMAND: &str = "kubectl kopiur maintenance run";

/// Parse the `run-requested`/`run-mode` annotations into a manual-run request.
/// `Ok(None)` = no request; `Err` = the annotations are present but malformed
/// (the messages say how to fix). Shared by the admission webhook and the
/// controller so validation cannot fork (SKILL "one validator, two callers").
///
/// The timestamp half is [`crate::common::parse_run_requested_at`] — the one
/// parser every "run it now" surface shares (both replication kinds call it
/// directly); only the `run-mode` companion is maintenance-specific.
pub fn parse_run_annotations(
    annotations: Option<&std::collections::BTreeMap<String, String>>,
) -> Result<Option<(chrono::DateTime<chrono::Utc>, ManualRunMode)>, String> {
    let Some(at) = crate::common::parse_run_requested_at(annotations, MAINTENANCE_RUN_COMMAND)?
    else {
        return Ok(None);
    };
    let mode = match annotations.and_then(|a| a.get(crate::consts::RUN_MODE_ANNOTATION)) {
        None => ManualRunMode::Quick,
        Some(raw_mode) => ManualRunMode::parse(raw_mode).ok_or_else(|| {
            format!(
                "annotation {} must be `quick` or `full` (got {raw_mode:?}). \
                 Fix: re-annotate with a valid mode",
                crate::consts::RUN_MODE_ANNOTATION
            )
        })?,
    };
    Ok(Some((at, mode)))
}

/// Which maintenance kind a manual (annotation-requested) run performs; the wire
/// values are the `run-mode` annotation values. Defaults to `quick`.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum ManualRunMode {
    /// `kopia maintenance run` (quick); the default when `run-mode` is absent.
    #[default]
    Quick,
    /// `kopia maintenance run --full`.
    Full,
}

impl ManualRunMode {
    /// Parse a `run-mode` annotation value. Exact-match, lowercase — the same
    /// strings serde uses on the wire.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "quick" => Some(Self::Quick),
            "full" => Some(Self::Full),
            _ => None,
        }
    }

    /// The stable wire/annotation string.
    pub fn label(self) -> &'static str {
        match self {
            Self::Quick => "quick",
            Self::Full => "full",
        }
    }
}

/// Lifecycle of a manual run.
///
/// **Closed on the wire, open on decode.** The CRD schema still admits exactly
/// `Running`/`Succeeded`/`Failed` — the apiserver rejects anything else on
/// every write — but [`Self::Unknown`] exists so a value written by a NEWER
/// kopiur decodes instead of failing the typed watch for the whole Kind. The
/// schema `description` this type publishes deliberately still reads "Closed
/// enum." and is frozen there; see `phase_serde!` on why the rustdoc and the
/// schema text diverge.
///
/// ```
/// use kopiur_api::maintenance::ManualRunPhase;
///
/// assert_eq!(serde_json::to_value(ManualRunPhase::Running).unwrap(), "Running");
/// // An unrecognized phase from a newer operator decodes instead of erroring.
/// let p: ManualRunPhase = serde_json::from_value(serde_json::json!("Queued")).unwrap();
/// assert_eq!(p, ManualRunPhase::Unknown("Queued".into()));
/// assert_eq!(serde_json::to_value(&p).unwrap(), "Queued");
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ManualRunPhase {
    /// The mover Job for this request is in flight.
    Running,
    /// The run finished successfully or yielded the lease cleanly (see the `LeaseOwned` condition).
    Succeeded,
    /// The run's Job failed; conditions carry the detail.
    Failed,
    /// A phase string this build does not recognize (newer operator, or legacy
    /// stored data). Decode-compat only — hidden from the CRD schema, never
    /// produced by this build. Never counted as a finished run, so a
    /// re-run request is never deduped against it.
    Unknown(String),
}

crate::common::phase_serde!(ManualRunPhase, "Lifecycle of a manual run. Closed enum.");

impl crate::common::PhaseLabel for ManualRunPhase {
    const ALL: &'static [Self] = &[Self::Running, Self::Succeeded, Self::Failed];
    fn label(&self) -> &str {
        match self {
            Self::Running => "Running",
            Self::Succeeded => "Succeeded",
            Self::Failed => "Failed",
            Self::Unknown(s) => s,
        }
    }
    fn unknown(raw: String) -> Self {
        Self::Unknown(raw)
    }
}
