//! Policy verbs (`kopia policy set/delete/show`, and the delete-then-set
//! replace), the [`PolicyArgs`] they apply, and the pure argv builders.

use super::connected::{ReadSession, Route, WriteSession};
use crate::error::KopiaError;

/// Policy fields kopia applies via `kopia policy set`. Mirrors the operator's
/// `SnapshotPolicy.spec.policy` without depending on the api crate, so the kopia
/// crate stays controller-agnostic. The caller translates the CRD policy into
/// this and the controller applies it before the first snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PolicyArgs {
    /// `--compression` algorithm (e.g. `zstd`, `none`).
    pub compression: Option<String>,
    /// `--splitter` algorithm.
    pub splitter: Option<String>,
    /// `--add-ignore` glob patterns.
    pub ignore: Vec<String>,
    /// `--add-never-compress` glob patterns.
    pub never_compress: Vec<String>,
    /// `--ignore-cache-dirs` tri-state (honor `CACHEDIR.TAG`). `None` leaves kopia's default.
    pub ignore_cache_dirs: Option<bool>,
    /// `--ignore-identical-snapshots` tri-state: skip writing a manifest when
    /// the source is byte-identical to the previous snapshot.
    ///
    /// This is a kopia **retention** knob, not a files one, despite living
    /// beside `ignore-cache-dirs` on the `policy set` command line.
    ///
    /// Kopiur pins it explicitly rather than inheriting: kopia's own default is
    /// `false`, but a repository's global policy (or a third-party `extraArgs`)
    /// can turn it on out of band, and a deduped run writes no manifest — which
    /// breaks the one-`Snapshot`-CR-owns-one-manifest invariant the finalizer,
    /// retention and restore all rest on. The mover therefore pins `false` at
    /// the identity scope on every run, and only an explicit
    /// `files.ignoreIdenticalSnapshots: true` raises it at the (more specific)
    /// path scope. See #351.
    pub ignore_identical_snapshots: Option<bool>,
    /// Backup-side error handling (`--ignore-file-errors`) tri-state. ADR-0005 §13(b).
    pub ignore_file_errors: Option<bool>,
    /// `--ignore-dir-errors` tri-state. ADR-0005 §13(b).
    pub ignore_dir_errors: Option<bool>,
    /// `--ignore-unknown-types` tri-state. ADR-0005 §13(b).
    pub ignore_unknown_types: Option<bool>,
    /// `--max-parallel-snapshots` upload parallelism. ADR-0005 §13(f).
    ///
    /// The one knob that can carry an explicit `inherit`
    /// ([`PolicyInt::Inherit`]): kopia rejects it on a path scope, so Kopiur
    /// writes it at the identity scope, which it rewrites but never deletes,
    /// so an unset value must be written as a reset rather than omitted (#681).
    pub max_parallel_snapshots: Option<PolicyInt>,
    /// `--max-parallel-file-reads` upload parallelism. ADR-0005 §13(f).
    pub max_parallel_file_reads: Option<u32>,
    /// `--keep-latest`: most-recent-N backups to keep per source.
    ///
    /// This field (and its five siblings below) exists ONLY so the mover can
    /// pin kopia's own create-time retention to effectively-infinite at the
    /// identity scope — see `kopiur_mover::workspec::KOPIA_KEEP_MAX`'s doc
    /// comment for the full hazard. There is deliberately no CRD/workspec
    /// surface that lets a user set these: kopia-side retention stays
    /// forbidden (`crates/api/src/error/repository.rs`'s `InlineRetentionForbidden`),
    /// and `PolicyArgsSpec::to_kopia` never populates them.
    pub keep_latest: Option<i64>,
    /// `--keep-hourly`. See [`Self::keep_latest`].
    pub keep_hourly: Option<i64>,
    /// `--keep-daily`. See [`Self::keep_latest`].
    pub keep_daily: Option<i64>,
    /// `--keep-weekly`. See [`Self::keep_latest`].
    pub keep_weekly: Option<i64>,
    /// `--keep-monthly`. See [`Self::keep_latest`].
    pub keep_monthly: Option<i64>,
    /// `--keep-annual`. See [`Self::keep_latest`].
    pub keep_annual: Option<i64>,
    /// Verbatim extra `policy set` flags (the CRD escape hatch).
    pub extra_args: Vec<String>,
}

/// The value of an integer `kopia policy set` knob that is written rather than
/// omitted: an explicit setting, or `inherit`, which clears the value stored at
/// that scope so the parent scope's applies.
///
/// It sits in an `Option` on [`PolicyArgs`], giving kopia's three argv states:
/// `None` omits the flag (kopia KEEPS whatever the scope already stores),
/// `Some(Set(n))` writes `n`, `Some(Inherit)` writes `inherit`. Omission is the
/// trap: on a scope Kopiur does not [replace](WriteSession::policy_replace), a
/// value removed from the spec would otherwise stay stored forever (#681).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyInt {
    /// Write this value.
    Set(u32),
    /// Write `inherit`: drop this scope's value, fall back to the parent's.
    Inherit,
}

impl PolicyInt {
    /// The flag's argv value (`"4"`, `"inherit"`). Verified against kopia
    /// 0.23.1's `applyOptionalInt`, which accepts `inherit` (and `default`).
    fn argv_value(self) -> String {
        match self {
            PolicyInt::Set(n) => n.to_string(),
            PolicyInt::Inherit => "inherit".into(),
        }
    }
}

/// The kopia invocations that make a target's DEFINED policy exactly a
/// [`PolicyArgs`] (see [`WriteSession::policy_replace`]). Pure, so the argv is
/// unit-testable without spawning kopia.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PolicyReplacePlan {
    /// `kopia policy delete <target>`: always runs first. A no-op success
    /// when the target has no policy yet.
    pub(crate) delete: Vec<String>,
    /// `kopia policy set <target> …`, or `None` when the spec writes no flag
    /// at all, where the delete alone leaves the target exactly as specified
    /// (and a flagless `policy set` fails with "no changes specified").
    pub(crate) set: Option<Vec<String>>,
}

impl<R: Route> WriteSession<R> {
    /// Apply a policy to `target` (an identity string, a path, or `--global`)
    /// via `kopia policy set`. The operator calls this before the first snapshot
    /// so `SnapshotPolicy.spec.policy` (compression/splitter/ignore) is honored.
    pub async fn policy_set(&self, target: &str, policy: &PolicyArgs) -> Result<(), KopiaError> {
        let args = policy_set_args(target, policy);
        self.runner().run_ok(&args).await.map(|_| ())
    }

    /// Remove the policy defined at `target` (`kopia policy delete <target>`),
    /// so the target inherits everything from its parent scopes again. kopia
    /// treats a target with no policy as success (it deletes the manifests
    /// labelled for the target, of which there may be none).
    pub async fn policy_delete(&self, target: &str) -> Result<(), KopiaError> {
        self.runner()
            .run_ok(&policy_delete_args(target))
            .await
            .map(|_| ())
    }

    /// Make the policy DEFINED at `target` exactly `policy`: delete what kopia
    /// stores there, then `policy set` the spec onto the now-empty policy.
    ///
    /// [`Self::policy_set`] cannot do this on its own, and that is #681: every
    /// list flag (`--add-ignore`, `--add-never-compress`, …) is a set union into
    /// the stored list, and an omitted scalar flag keeps its stored value, so a
    /// rule or knob removed from the spec stays in force. The single-call
    /// alternative does not exist either: kopia 0.23.1's `--clear-ignore`
    /// returns before applying the `--add-ignore` flags beside it, so clear+add
    /// in one call stores an EMPTY list.
    ///
    /// Only for a target the caller owns outright (the mover's per-source path
    /// scope): anything set there out of band is deleted too. NOT for
    /// `--global` or an identity scope, which hold settings Kopiur does not own.
    ///
    /// Two kopia calls, so not atomic: between them the target inherits its
    /// parents. A snapshot of the same source that reads its policy inside
    /// that window runs without this scope's settings; the next replace
    /// rewrites them. If the set fails, the error is returned and the target
    /// is left with no policy until the next successful replace.
    pub async fn policy_replace(
        &self,
        target: &str,
        policy: &PolicyArgs,
    ) -> Result<(), KopiaError> {
        let plan = policy_replace_plan(target, policy);
        self.runner().run_ok(&plan.delete).await?;
        if let Some(set) = &plan.set {
            self.runner().run_ok(set).await?;
        }
        Ok(())
    }
}

impl<R: Route> ReadSession<R> {
    /// Show the effective policy for `target` (`kopia policy show <target>
    /// --json`), parsed as a generic JSON value.
    pub async fn policy_show(&self, target: &str) -> Result<serde_json::Value, KopiaError> {
        let args = vec![
            "policy".into(),
            "show".into(),
            target.to_string(),
            "--json".into(),
        ];
        self.runner().run_json(&args, "policy show").await
    }
}

/// Push a kopia `policy set` boolean knob. These are VALUED flags
/// (`--flag=true|false`, "inherit" being the unset state) — NOT kingpin
/// `--flag/--no-flag` booleans: a bare `--ignore-file-errors` fails with
/// "expected argument for flag" (caught by the `policy_knobs` e2e; the old
/// `--no-` form never reached kopia). Verified against
/// `kopia policy set --help` (0.23).
pub(super) fn push_valued_tristate(args: &mut Vec<String>, flag: &str, value: Option<bool>) {
    match value {
        Some(true) => args.push(format!("--{flag}=true")),
        Some(false) => args.push(format!("--{flag}=false")),
        None => {}
    }
}

/// Split [`PolicyArgs`] into the path-scoped part and an optional
/// identity-scoped part. kopia rejects `--max-parallel-snapshots` on a
/// path-scoped policy ("max parallel snapshots cannot be specified for paths,
/// only global, username@hostname or @hostname" — the `policy_knobs` e2e
/// regression), so that one knob must be applied in a second `policy set`
/// against the bare `username@hostname` identity. Pure.
pub fn split_policy_scopes(mut policy: PolicyArgs) -> (PolicyArgs, Option<PolicyArgs>) {
    let identity = policy.max_parallel_snapshots.take().map(|n| PolicyArgs {
        max_parallel_snapshots: Some(n),
        ..Default::default()
    });
    (policy, identity)
}

/// The `kopia policy set` argv [`WriteSession::policy_set`] runs. Public for the
/// same round-trip tests as [`snapshot_create_argv`](super::snapshot_create_argv).
pub fn policy_set_argv(target: &str, policy: &PolicyArgs) -> Vec<String> {
    policy_set_args(target, policy)
}

/// The two argvs [`WriteSession::policy_replace`] runs for `target`: the
/// `policy delete`, then the `policy set` (`None` when the spec sets no flag).
/// Public for the same round-trip tests as [`snapshot_create_argv`](super::snapshot_create_argv).
pub fn policy_replace_argv(
    target: &str,
    policy: &PolicyArgs,
) -> (Vec<String>, Option<Vec<String>>) {
    let plan = policy_replace_plan(target, policy);
    (plan.delete, plan.set)
}

/// Build the args for `kopia policy set <target>` plus flags. Pure.
pub(super) fn policy_set_args(target: &str, policy: &PolicyArgs) -> Vec<String> {
    policy_set_many_args(&[target.to_string()], policy)
}

/// [`policy_set_args`] for several targets in one invocation. Pure.
pub(super) fn policy_set_many_args(targets: &[String], policy: &PolicyArgs) -> Vec<String> {
    let mut args = vec!["policy".into(), "set".into()];
    args.extend(targets.iter().cloned());
    if let Some(c) = &policy.compression {
        args.push("--compression".into());
        args.push(c.clone());
    }
    if let Some(s) = &policy.splitter {
        args.push("--splitter".into());
        args.push(s.clone());
    }
    for pat in &policy.ignore {
        args.push("--add-ignore".into());
        args.push(pat.clone());
    }
    for pat in &policy.never_compress {
        args.push("--add-never-compress".into());
        args.push(pat.clone());
    }
    push_valued_tristate(&mut args, "ignore-cache-dirs", policy.ignore_cache_dirs);
    push_valued_tristate(
        &mut args,
        "ignore-identical-snapshots",
        policy.ignore_identical_snapshots,
    );
    push_valued_tristate(&mut args, "ignore-file-errors", policy.ignore_file_errors);
    push_valued_tristate(&mut args, "ignore-dir-errors", policy.ignore_dir_errors);
    push_valued_tristate(
        &mut args,
        "ignore-unknown-types",
        policy.ignore_unknown_types,
    );
    if let Some(n) = policy.max_parallel_snapshots {
        args.push("--max-parallel-snapshots".into());
        args.push(n.argv_value());
    }
    if let Some(n) = policy.max_parallel_file_reads {
        args.push("--max-parallel-file-reads".into());
        args.push(n.to_string());
    }
    if let Some(n) = policy.keep_latest {
        args.push("--keep-latest".into());
        args.push(n.to_string());
    }
    if let Some(n) = policy.keep_hourly {
        args.push("--keep-hourly".into());
        args.push(n.to_string());
    }
    if let Some(n) = policy.keep_daily {
        args.push("--keep-daily".into());
        args.push(n.to_string());
    }
    if let Some(n) = policy.keep_weekly {
        args.push("--keep-weekly".into());
        args.push(n.to_string());
    }
    if let Some(n) = policy.keep_monthly {
        args.push("--keep-monthly".into());
        args.push(n.to_string());
    }
    if let Some(n) = policy.keep_annual {
        args.push("--keep-annual".into());
        args.push(n.to_string());
    }
    args.extend(policy.extra_args.iter().cloned());
    args
}

/// Build the args for `kopia policy delete <target>`. Pure.
fn policy_delete_args(target: &str) -> Vec<String> {
    vec!["policy".into(), "delete".into(), target.to_string()]
}

/// Plan [`WriteSession::policy_replace`]: the delete, then the spec's
/// `policy set` unless it carries no flag. Pure.
pub(super) fn policy_replace_plan(target: &str, policy: &PolicyArgs) -> PolicyReplacePlan {
    let set = policy_set_args(target, policy);
    // `policy_set_args` always starts with `policy set <target>`; anything past
    // those three words is a flag kopia will apply.
    let writes_something = set.len() > 3;
    PolicyReplacePlan {
        delete: policy_delete_args(target),
        set: writes_something.then_some(set),
    }
}
