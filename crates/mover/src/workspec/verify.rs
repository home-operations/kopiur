//! Verify payloads: [`VerifyOp`] and its quick/deep tiers.

use serde::{Deserialize, Serialize};

/// Which verification tier to run (ADR-0005 §4). Externally-tagged on the wire so
/// it round-trips as `{ "quick": {} }` / `{ "deep": {...} }` and a new tier cannot
/// compile until handled. Mirrors Maintenance's quick/full split.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum VerifyTier {
    /// `kopia snapshot verify` (blob-level integrity), run often.
    Quick(QuickVerify),
    /// Scratch-restore the latest snapshot into an ephemeral volume, then discard.
    /// Run rarely; the heaviest, most thorough restorability proof.
    Deep(DeepVerify),
}

impl VerifyTier {
    /// Stable discriminant string for logging/metrics/status.
    pub fn kind_str(&self) -> &'static str {
        match self {
            VerifyTier::Quick(_) => "quick",
            VerifyTier::Deep(_) => "deep",
        }
    }
}

/// Quick (blob-level) verification knobs — a serializable mirror of
/// [`kopiur_kopia::VerifyOptions`] (the kopia type isn't serde).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuickVerify {
    /// `--verify-files-percent`: fully read this percentage of files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_files_percent: Option<u8>,
    /// `--max-errors`: stop after this many errors (0 = never stop early).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_errors: Option<u32>,
    /// `--parallel`: verification parallelism.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parallel: Option<u32>,
    /// `--file-parallelism`: parallelism for file verification. `#[serde(default)]`
    /// so old-wire work specs (predating this field) still decode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_parallelism: Option<u32>,
    /// `--file-queue-length`: queue length for file verification. `#[serde(default)]`
    /// so old-wire work specs (predating this field) still decode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_queue_length: Option<u32>,
}

impl QuickVerify {
    /// Convert to the kopia client's [`VerifyOptions`](kopiur_kopia::VerifyOptions).
    ///
    /// `sources` is left empty here — the tier knobs carry no identity. The
    /// mover scopes the verify to the run's resolved identity
    /// (`spec.identity.source_spec()`) at the call site (issue #250).
    pub fn to_kopia(&self) -> kopiur_kopia::VerifyOptions {
        kopiur_kopia::VerifyOptions {
            sources: Vec::new(),
            verify_files_percent: self.verify_files_percent,
            max_errors: self.max_errors,
            parallel: self.parallel,
            file_parallelism: self.file_parallelism,
            file_queue_length: self.file_queue_length,
        }
    }
}

/// Deep (scratch-restore) verification knobs (ADR-0005 §4). The latest snapshot for
/// the run's identity is restored into an ephemeral volume mounted at
/// [`Self::scratch_path`], then discarded; restore options reuse the kopia restore
/// path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeepVerify {
    /// Absolute path inside the mover pod where the ephemeral scratch volume is
    /// mounted and the snapshot is restored.
    pub scratch_path: String,
    /// The snapshot manifest id to restore. Resolved by the controller (newest for
    /// the identity); `None` lets the mover resolve the latest itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<String>,
    /// `restore --parallel`: restore parallelism for the scratch-restore (deep
    /// verify IS a restore under the hood). `#[serde(default)]` so old-wire work
    /// specs (predating this field) still decode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parallel: Option<u32>,
}

/// Payload for a verification run (ADR-0005 §4). Owns its own connect lifecycle
/// like maintenance: the controller decides which tier is due and passes the
/// optional CEL `successExpr` down; the mover runs the verify, evaluates the
/// predicate over the result, and PATCHes the `SnapshotPolicy` `.status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifyOp {
    /// Which tier to run.
    pub tier: VerifyTier,
    /// Optional CEL pass/fail predicate over the verify result (ADR-0005 §15).
    /// Validated at admission; when set and it evaluates `false`, the run fails.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub success_expr: Option<String>,
    /// The normalized repository key (`kopiur_api::common::repo_key`) this run
    /// verifies, set ONLY for a multi-repository policy (#368): the mover then
    /// stamps its success into `status.verificationStamps[<key>]` (an
    /// entry-keyed merge-patch, so concurrent per-repo verifies never clobber)
    /// instead of the flat `status.lastVerified`. `None` = the classic
    /// single-repo flow, whose status write stays byte-identical.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository_key: Option<String>,
    /// The `status.verificationStamps` key this run owns (#456). A verify run
    /// is one cell of a (repository x member) grid: the repository dimension
    /// comes from a multi-repository policy (#368) and the member dimension
    /// from a `pvcSelector` policy fanning out one kopia source per matched PVC.
    /// Shapes: `<repo key>` (repository only, the #368 wire),
    /// `<repo key>#<member6>`, or `#<member6>` (a single-repository fan-out).
    ///
    /// A DISTINCT field from [`Self::repository_key`] rather than a
    /// reinterpretation of it, because that one also drives the Job's
    /// `repo_tag6` name segment, its `verify-repo` label value and the
    /// projected-credentials prefix — and in-flight Jobs minted before #456
    /// carry the old shape in their embedded work spec, so the mover falls back
    /// to `repository_key` when this is absent.
    ///
    /// `None` = the classic flat `status.lastVerified` write.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stamp_key: Option<String>,
}
