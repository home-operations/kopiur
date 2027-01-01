//! Kopia policy payloads: the recipe-derived [`PolicyArgsSpec`] and its
//! identity/path scope plan, plus the identity-scope retention pin that keeps
//! kopia's own create-time retention a no-op.

use serde::{Deserialize, Serialize};

/// What [`PolicyArgsSpec::scope_plan`] writes at each kopia policy scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourcePolicyPlan {
    /// `policy_replace`d at `username@hostname:/source/path`.
    pub path: kopiur_kopia::PolicyArgs,
    /// `policy_set` at `username@hostname`.
    pub identity: kopiur_kopia::PolicyArgs,
}

/// Serializable mirror of [`kopiur_kopia::PolicyArgs`] for the work spec (the kopia
/// client's type isn't serde). The controller fills it from the flattened
/// `SnapshotPolicy` policy knobs; the mover converts back and REPLACES the kopia
/// policy at the snapshot's source path with it (delete, then `policy set`; see
/// `DirectClient::policy_replace`) before creating the snapshot. This
/// is what makes `compression`/`files`/`errorHandling`/`upload`/`extraArgs`
/// actually reach kopia (no-inert-fields). ADR-0005 §13(b)/§13(f).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PolicyArgsSpec {
    /// `--compression` algorithm.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compression: Option<String>,
    /// `--add-ignore` globs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ignore: Vec<String>,
    /// `--add-never-compress` globs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub never_compress: Vec<String>,
    /// `--[no-]ignore-cache-dirs`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignore_cache_dirs: Option<bool>,
    /// `--ignore-identical-snapshots` (`files.ignoreIdenticalSnapshots`).
    ///
    /// Only ever `Some(true)`: an opt-in raises the knob at the PATH scope,
    /// which beats the `false` the mover pins at the identity scope on every
    /// run. Leaving it `None` when the user did not opt in keeps
    /// [`Self::is_empty`] meaningful, so an otherwise-unconfigured policy still
    /// skips the path-scoped `policy set` entirely. See #351.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignore_identical_snapshots: Option<bool>,
    /// `--[no-]ignore-file-errors`. ADR-0005 §13(b).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignore_file_errors: Option<bool>,
    /// `--[no-]ignore-dir-errors`. ADR-0005 §13(b).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignore_dir_errors: Option<bool>,
    /// `--[no-]ignore-unknown-types`. ADR-0005 §13(b).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignore_unknown_types: Option<bool>,
    /// `--max-parallel-snapshots`. ADR-0005 §13(f).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_parallel_snapshots: Option<u32>,
    /// `--max-parallel-file-reads`. ADR-0005 §13(f).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_parallel_file_reads: Option<u32>,
    /// Verbatim extra `policy set` flags (the CRD escape hatch).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_args: Vec<String>,
}

impl PolicyArgsSpec {
    /// Whether every knob is unset. Only decides wire serialization: the mover
    /// replaces the path-scoped kopia policy on every run whether or not this
    /// is empty, since an empty spec must still clear what an earlier run
    /// stored there (#681).
    pub fn is_empty(&self) -> bool {
        self.compression.is_none()
            && self.ignore.is_empty()
            && self.never_compress.is_empty()
            && self.ignore_cache_dirs.is_none()
            && self.ignore_identical_snapshots.is_none()
            && self.ignore_file_errors.is_none()
            && self.ignore_dir_errors.is_none()
            && self.ignore_unknown_types.is_none()
            && self.max_parallel_snapshots.is_none()
            && self.max_parallel_file_reads.is_none()
            && self.extra_args.is_empty()
    }

    /// Convert to the kopia client's [`PolicyArgs`](kopiur_kopia::PolicyArgs).
    /// `splitter` is never set here — the object splitter is a repository property
    /// (ADR-0004 §4b removed the per-policy splitter). The six `keep_*`
    /// (create-time retention) fields are likewise never set here: `PolicyArgsSpec`
    /// is the wire work-spec, and Kopiur's `KOPIA_KEEP_MAX` pin is deliberately NOT
    /// user-configurable — the mover applies it directly at the identity scope
    /// (`crates/mover/src/flow/snapshot.rs`, via [`identity_retention_policy`]), so it
    /// never rides this struct.
    pub fn to_kopia(&self) -> kopiur_kopia::PolicyArgs {
        kopiur_kopia::PolicyArgs {
            compression: self.compression.clone(),
            splitter: None,
            ignore: self.ignore.clone(),
            never_compress: self.never_compress.clone(),
            ignore_cache_dirs: self.ignore_cache_dirs,
            ignore_identical_snapshots: self.ignore_identical_snapshots,
            ignore_file_errors: self.ignore_file_errors,
            ignore_dir_errors: self.ignore_dir_errors,
            ignore_unknown_types: self.ignore_unknown_types,
            max_parallel_snapshots: self
                .max_parallel_snapshots
                .map(kopiur_kopia::PolicyInt::Set),
            max_parallel_file_reads: self.max_parallel_file_reads,
            extra_args: self.extra_args.clone(),
            ..Default::default()
        }
    }

    /// Split into what the mover writes at each kopia policy scope before a
    /// `snapshot create`: the per-source PATH scope, which it REPLACES (#681),
    /// and the `username@hostname` IDENTITY scope, which it writes but never
    /// deletes (it carries the mandatory retention pin plus the one knob kopia
    /// refuses on a path, `--max-parallel-snapshots`).
    pub fn scope_plan(&self) -> SourcePolicyPlan {
        let (path, identity) = kopiur_kopia::split_policy_scopes(self.to_kopia());
        SourcePolicyPlan {
            path,
            identity: identity_retention_policy(identity),
        }
    }

    /// Resolve a [`PolicyArgsSpec`] from a `SnapshotPolicy` spec's flattened policy
    /// knobs (ADR-0004 §4b, ADR-0005 §13(b)/§13(f)). The single mapping the
    /// controller uses so the policy fields are never inert. `max_parallel_*` are
    /// `i64` on the CRD (schemars) and clamped to `u32` for kopia's flag.
    pub fn from_policy(spec: &kopiur_api::SnapshotPolicySpec) -> PolicyArgsSpec {
        let (compression, never_compress) = match &spec.compression {
            Some(c) => (c.compressor.clone(), c.never_compress.clone()),
            None => (None, Vec::new()),
        };
        let (ignore, ignore_cache_dirs, ignore_identical_snapshots) = match &spec.files {
            // `ignore_cache_dirs` is a bool on the CRD; only emit the flag when true
            // (Some(true)) — an unset/false leaves kopia's default rather than forcing
            // `--no-ignore-cache-dirs`, matching the "absent = kopia default" contract.
            //
            // `ignore_identical_snapshots` follows the same only-when-true rule, but
            // for a different reason: `false` is not "leave kopia's default", it is a
            // guarantee Kopiur needs, so the mover pins it at the identity scope on
            // EVERY run instead of relying on this path-scoped spec (#351).
            Some(f) => (
                f.ignore_rules.clone(),
                f.ignore_cache_dirs.then_some(true),
                f.ignore_identical_snapshots.then_some(true),
            ),
            // The apiserver only server-side-defaults NESTED fields when the parent
            // object is present, so a `SnapshotPolicy` that omits `files:` entirely
            // (the common case) never gets `Files.ignore_rules`'s schema default
            // applied. Fall back to the SAME `default_ignore_rules()` fn the API
            // layer wires as the serde/schemars default, so there is one source of
            // truth for the OS-artifact exclude set regardless of which of the two
            // "absent" shapes (`files:` missing vs. `files: {}`) the spec took.
            None => (
                kopiur_api::snapshot_policy::default_ignore_rules(),
                None,
                None,
            ),
        };
        let eh = spec.error_handling.as_ref();
        let up = spec.upload.as_ref();
        PolicyArgsSpec {
            compression,
            ignore,
            never_compress,
            ignore_cache_dirs,
            ignore_identical_snapshots,
            ignore_file_errors: eh.and_then(|e| e.ignore_file_errors.then_some(true)),
            ignore_dir_errors: eh.and_then(|e| e.ignore_dir_errors.then_some(true)),
            ignore_unknown_types: eh.and_then(|e| e.ignore_unknown_types.then_some(true)),
            max_parallel_snapshots: up
                .and_then(|u| u.max_parallel_snapshots)
                .map(|n| n.max(0) as u32),
            max_parallel_file_reads: up
                .and_then(|u| u.max_parallel_file_reads)
                .map(|n| n.max(0) as u32),
            // The legacy `spec.extraArgs` and `spec.kopiaArgs.policySet` are the
            // same list (admission refuses both at once); a stored object can
            // only carry the legacy one, so concatenating is exact either way.
            extra_args: spec
                .extra_args
                .iter()
                .chain(spec.kopia_args.iter().flat_map(|k| k.policy_set.iter()))
                .cloned()
                .collect(),
        }
    }
}

/// The value the mover pins every one of kopia's six retention `--keep-*`
/// fields to, at the identity scope, before the first `snapshot create` on
/// that identity (M0b, confirmed data-loss bug).
///
/// kopia's `snapshot create` unconditionally applies the *source's* retention
/// policy after every create — even under `--override-source`
/// (`policy.ApplyRetentionPolicy(ctx, rep, sourceInfo, true)`,
/// `cli/command_snapshot_create.go`) — and with no policy set, kopia's OWN
/// defaults apply (keep-latest 10, hourly 48, daily 7, weekly 4, monthly 24,
/// annual 3; `snapshot/policy/retention_policy.go`). `snapshot/policy/expire.go`
/// then deletes any manifest with no retention reason and no pin. So any
/// `SnapshotPolicy.spec.retention` window wider than kopia's defaults (e.g.
/// `keepDaily: 30`) has kopia silently deleting manifests that Succeeded
/// `Snapshot` CRs still reference — surfacing only at restore.
///
/// Kopiur's design is that CR-driven GFS (`SnapshotPolicy.spec.retention`,
/// enforced by pruning `Snapshot` CRs) is the SOLE deleter. Pinning every
/// `--keep-*` field to this value at the identity scope (the path scope
/// inherits it when unset there) makes kopia's own create-time retention
/// effectively a no-op, restoring that invariant. This is NOT
/// user-configurable — kopia-side retention stays forbidden
/// (`crates/api/src/error/repository.rs`'s `InlineRetentionForbidden`) — so it is
/// hardcoded here rather than exposed on `PolicyArgsSpec`/any CRD.
///
/// The value itself is kopia's largest safely round-tripping retention count:
/// its policy fields are a Go `int` (`policy.OptionalInt`), and `i32::MAX` is
/// the conventional "no effective limit" sentinel for a flag of this shape —
/// comfortably larger than any real backup history, while avoiding the
/// overflow risk of reaching for an unbounded value on a numeric CLI flag.
pub const KOPIA_KEEP_MAX: i64 = i32::MAX as i64; // 2_147_483_647

/// The retention pin alone: kopia's six `--keep-*` fields at [`KOPIA_KEEP_MAX`].
/// Every flow that lets kopia write snapshots needs it first: a backup (through
/// [`identity_retention_policy`]) and `snapshot migrate`, which applies the
/// destination's retention at each upload checkpoint (#935).
pub fn retention_pin_policy() -> kopiur_kopia::PolicyArgs {
    kopiur_kopia::PolicyArgs {
        keep_latest: Some(KOPIA_KEEP_MAX),
        keep_hourly: Some(KOPIA_KEEP_MAX),
        keep_daily: Some(KOPIA_KEEP_MAX),
        keep_weekly: Some(KOPIA_KEEP_MAX),
        keep_monthly: Some(KOPIA_KEEP_MAX),
        keep_annual: Some(KOPIA_KEEP_MAX),
        ..Default::default()
    }
}

/// Build the identity-scope `policy set` args applied before every `snapshot
/// create` (M0b, confirmed data-loss bug): kopia's six `--keep-*` retention
/// fields, ALWAYS pinned to [`KOPIA_KEEP_MAX`], with `user_identity_policy`
/// (the one knob `split_policy_scopes` moves to the identity scope —
/// currently only `max_parallel_snapshots`) folded in on top. That knob is
/// written as `inherit` when the operator did not configure it: this scope is
/// written but never replaced, so omitting the flag would keep a value an
/// earlier spec stored there (#681). Lives in the library (not the mover
/// binary) so the mandatory pin and the #708 flag round-trip tests can reach it
/// without spawning kopia.
pub fn identity_retention_policy(
    user_identity_policy: Option<kopiur_kopia::PolicyArgs>,
) -> kopiur_kopia::PolicyArgs {
    kopiur_kopia::PolicyArgs {
        // Floor, same shape and same reasoning as the six `keep_*` pins above:
        // a kopia-side retention setting Kopiur did not choose must not silently
        // change what a backup run produces. With `ignoreIdenticalSnapshots` on,
        // kopia writes NO manifest for an unchanged source — so a `Snapshot` CR
        // that expected to own one owns nothing, and the whole
        // finalizer/retention/restore model rests on that 1:1. kopia's own
        // default is `false`, but a repository's global policy or a third-party
        // `extraArgs` can flip it out of band, which is how #351 was reachable
        // without the CRD field ever having been wired.
        //
        // Explicitly `false`, not unset: unset INHERITS, and inheriting is the
        // bug. An opt-in (`files.ignoreIdenticalSnapshots: true`) overrides this
        // from the more specific path scope.
        ignore_identical_snapshots: Some(false),
        max_parallel_snapshots: Some(
            user_identity_policy
                .and_then(|p| p.max_parallel_snapshots)
                .unwrap_or(kopiur_kopia::PolicyInt::Inherit),
        ),
        ..retention_pin_policy()
    }
}
