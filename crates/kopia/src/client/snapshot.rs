//! Snapshot verbs over a filesystem source: create, list, delete, verify,
//! estimate, pin/unpin and expire — with their option types and pure argv
//! builders. The stdin-fed create lives in [`super::stdin`].

use std::collections::BTreeMap;

use super::RawOutput;
use super::arg::{Arg, plain};
use super::connected::{ReadSession, Route, WriteSession};
use super::output::{decode_create_outcome, failed_create_manifest_id};
use super::push_tristate;
use crate::error::{KopiaError, tail_lines};
use crate::model::{
    SnapshotCreateOutcome, SnapshotCreateResult, SnapshotListEntry, SnapshotSource,
};

/// Options for `kopia snapshot verify`. All fields default to kopia's defaults
/// when `None`/empty.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VerifyOptions {
    /// `--sources`: restrict verification to these kopia sources
    /// (`username@hostname:path`). Empty (the default) verifies EVERY snapshot
    /// in the repository — kopia's own default. For a per-`SnapshotPolicy`
    /// verify against a shared repository that is both wrong (it re-verifies
    /// every other policy's data under a different identity) and expensive
    /// (`verifyFilesPercent` then samples the WHOLE repository, not just this
    /// policy's snapshots — issue #250), so the controller always scopes a
    /// quick verify to the policy's resolved identity.
    pub sources: Vec<String>,
    /// `--verify-files-percent`: randomly fully-read this percentage of files.
    pub verify_files_percent: Option<u8>,
    /// `--max-errors`: stop after this many errors (0 = never stop early).
    pub max_errors: Option<u32>,
    /// `--parallel`: verification parallelism (kopia default: 8).
    pub parallel: Option<u32>,
    /// `--file-parallelism`: parallelism for file verification (kopia default: unset).
    pub file_parallelism: Option<u32>,
    /// `--file-queue-length`: queue length for file verification (kopia default: 20000).
    pub file_queue_length: Option<u32>,
}

/// Options for `kopia snapshot create` (M4 flag sweep, issue #216 category
/// sweep). All-default reproduces kopia's own defaults / today's argv:
/// `fail_fast: None` (kopia default: keep going past per-file errors, subject
/// to the `errorHandling.ignore*Errors` policy knobs), `upload_limit_mb: None`
/// (kopia default: unlimited), `description: None` (kopia default: empty).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SnapshotCreateOptions {
    /// `--[no-]fail-fast`: abort the snapshot at the first error instead of
    /// collecting and continuing (kopia default: false — collect and continue).
    pub fail_fast: Option<bool>,
    /// `--upload-limit-mb`: abort the snapshot once this many MB have been
    /// uploaded (kopia default: 0 — unlimited).
    pub upload_limit_mb: Option<i64>,
    /// `--description`: free-form text recorded on the snapshot manifest
    /// (kopia default: empty).
    pub description: Option<String>,
    /// `--force-hash`: re-hash this percentage of files even when size and mtime
    /// match the previous snapshot (kopia default: 0 — reuse them unread). #708.
    pub force_hash_percent: Option<u8>,
    /// Verbatim extra `snapshot create` flags (`SnapshotPolicy.spec.kopiaArgs.
    /// snapshotCreate`, admission-checked against the kopia flag table),
    /// appended after every flag Kopiur sets.
    pub extra_args: Vec<String>,
}

impl<R: Route> WriteSession<R> {
    /// Create a snapshot of `source_path` with the given `tags`
    /// (`key:value`) and kopia's own defaults for `snapshot create`'s tuning
    /// knobs. Returns the parsed create result.
    ///
    /// `override_source`, when set, is passed to kopia as `--override-source`
    /// (format `username@hostname:path`). This is how Kopiur records snapshots
    /// under the operator-*resolved* identity (ADR §4.2 / anchoring principle 9)
    /// rather than the mover pod's ambient `user@host`. Without it kopia would
    /// attribute the snapshot to the pod, breaking the identity model that the
    /// whole catalog/retention/restore machinery keys on.
    pub async fn snapshot_create(
        &self,
        source_path: &str,
        tags: &BTreeMap<String, String>,
        override_source: Option<&str>,
    ) -> Result<SnapshotCreateResult, KopiaError> {
        self.snapshot_create_with(
            source_path,
            tags,
            override_source,
            &SnapshotCreateOptions::default(),
        )
        .await
    }

    /// Create a snapshot honoring the operator's [`SnapshotCreateOptions`]
    /// (`failFast`, `uploadLimitMb`, `description` — M4 flag sweep, issue #216).
    /// Same identity/tags contract as [`Self::snapshot_create`], which now
    /// delegates here with an all-default `opts` (byte-for-byte the same argv
    /// as before this option struct existed).
    pub async fn snapshot_create_with(
        &self,
        source_path: &str,
        tags: &BTreeMap<String, String>,
        override_source: Option<&str>,
        opts: &SnapshotCreateOptions,
    ) -> Result<SnapshotCreateResult, KopiaError> {
        let args = snapshot_create_args(source_path, None, tags, override_source, opts);
        let args = plain(&args);
        let out = self.runner().run_with_env(&args, &BTreeMap::new()).await?;
        let out = self.settle_create(&args, out).await?;
        match decode_create_outcome(&out)? {
            SnapshotCreateOutcome::Created(r) => Ok(*r),
            SnapshotCreateOutcome::Unchanged => Err(KopiaError::EmptyOutput {
                context: "snapshot create result".to_string(),
                stderr_tail: tail_lines(&out.stderr),
            }),
        }
    }

    /// [`Self::snapshot_create_with`], but able to say "kopia deliberately
    /// wrote no manifest".
    ///
    /// `snapshot create` has exactly one legitimate silent success: with the
    /// retention knob `ignoreIdenticalSnapshots` on and the source
    /// byte-identical to the previous snapshot, kopia exits **0**, prints
    /// nothing on stdout, and says so only on stderr. Through `run_json` that
    /// was a hard `EmptyOutput` error and terminally failed the `Snapshot` CR
    /// (#351).
    ///
    /// Returning an enum rather than an `Option`/sentinel is deliberate: a
    /// deduped run owns **no kopia manifest**, and callers that quietly treated
    /// it as an ordinary success would go looking for one — which is how a CR
    /// ends up claiming its predecessor's manifest and deleting it on prune.
    /// The variant forces every caller to decide.
    ///
    /// Any *other* empty stdout still fails, loudly and now with kopia's own
    /// stderr attached. A failed run leaves no snapshot behind
    /// ([`Self::settle_create`]).
    pub async fn snapshot_create_outcome_with(
        &self,
        source_path: &str,
        tags: &BTreeMap<String, String>,
        override_source: Option<&str>,
        opts: &SnapshotCreateOptions,
    ) -> Result<SnapshotCreateOutcome, KopiaError> {
        let args = snapshot_create_args(source_path, None, tags, override_source, opts);
        let args = plain(&args);
        let out = self.runner().run_with_env(&args, &BTreeMap::new()).await?;
        decode_create_outcome(&self.settle_create(&args, out).await?)
    }

    /// Require a zero exit from a `snapshot create`, deleting the manifest a
    /// failed one left behind (#933).
    ///
    /// kopia saves the manifest first and reports fatal file errors after, so a
    /// create that exits 1 on an unreadable file still leaves a snapshot that
    /// lists as complete. The caller only ever sees the error, so no `Snapshot`
    /// would own that manifest and retention would never remove it, while a
    /// restore of the latest snapshot or a replication would pick it up. Its id
    /// is on the failed run's stdout, and nowhere else.
    ///
    /// Best-effort: a failed cleanup is logged with the id, and the create's own
    /// error is returned either way.
    pub(super) async fn settle_create(
        &self,
        args: &[Arg],
        out: RawOutput,
    ) -> Result<RawOutput, KopiaError> {
        if out.code == Some(0) {
            return Ok(out);
        }
        if let Some(id) = failed_create_manifest_id(&out.stdout) {
            match self.snapshot_delete(&id).await {
                Ok(()) => tracing::info!(%id, "deleted the partial snapshot of the failed backup"),
                Err(error) => tracing::warn!(
                    %id,
                    %error,
                    "could not delete the partial snapshot of the failed backup. Fix: run \
                     `kopia snapshot delete {id} --delete` on the repository"
                ),
            }
        }
        Err(self.runner().non_zero_exit(args, out.code, &out.stderr))
    }
}

impl<R: Route> ReadSession<R> {
    /// List COMPLETE snapshots, optionally filtered by source identity. With no
    /// filter this lists all snapshots in the repository.
    ///
    /// **Incomplete manifests are dropped**: kopia's JSON
    /// listing emits the checkpoints an interrupted `snapshot create` leaves
    /// behind even without `--incomplete`, and no caller of a "snapshot list"
    /// means a partial upload (issue #477). Use
    /// [`Self::snapshot_list_all_with_incomplete`] for manifest-id presence.
    pub async fn snapshot_list(
        &self,
        filter: Option<&SnapshotSource>,
    ) -> Result<Vec<SnapshotListEntry>, KopiaError> {
        let mut args = vec!["snapshot".into(), "list".into(), "--json".into()];
        if let Some(src) = filter {
            // kopia accepts the identity string as a positional source filter.
            args.push(src.identity());
        }
        Ok(complete_only(
            self.runner().run_json(&args, "snapshot list").await?,
        ))
    }

    /// List EVERY snapshot in the repository regardless of owning identity
    /// (`kopia snapshot list --json --all`).
    ///
    /// **What `--all` actually does** (verified against kopia 0.23.1, whose help
    /// text — "Show all snapshots (not just current username/host)" — reads more
    /// broadly than the behavior): the flag only takes effect when a `<source>`
    /// positional is supplied. A *source-less* `snapshot list --json` already
    /// returns every identity in the repository, foreign ones included; it is
    /// NOT scoped to the connected `user@host`. So [`Self::snapshot_list`] with
    /// `filter: None` is not, today, the identity-scoped call the flag name
    /// suggests.
    ///
    /// Use this one anyway wherever the count or the set is load-bearing —
    /// replication enumeration, post-migrate verification, the `spec.seed`
    /// empty-repository backstop. Those are decisions that strand or accept a
    /// repository, and none of them should rest on a kopia default that could
    /// change without the flag name changing with it. The behavior above is
    /// pinned by the `sync_to_seeds_*` integration test, which asserts a
    /// foreign-identity-only repository lists its snapshots BOTH ways.
    ///
    /// Complete snapshots only, like [`Self::snapshot_list`].
    pub async fn snapshot_list_all(&self) -> Result<Vec<SnapshotListEntry>, KopiaError> {
        Ok(complete_only(
            self.snapshot_list_all_with_incomplete().await?,
        ))
    }

    /// [`Self::snapshot_list_all`] WITHOUT dropping incomplete manifests: every
    /// manifest id in the repository, checkpoints included (tell them apart with
    /// [`SnapshotListEntry::incomplete_reason`] / [`crate::partition_incomplete`]).
    /// For manifest-id PRESENCE checks — e.g. "is this id still there to
    /// delete?" — and for callers that report what they skipped. Never pick a
    /// snapshot to restore, verify or replicate from this listing.
    pub async fn snapshot_list_all_with_incomplete(
        &self,
    ) -> Result<Vec<SnapshotListEntry>, KopiaError> {
        self.runner()
            .run_json(&snapshot_list_all_args(), "snapshot list --all")
            .await
    }
}

impl<R: Route> WriteSession<R> {
    /// Delete many snapshot manifests in ONE kopia invocation
    /// (`kopia snapshot delete <id>... --delete`): one repository open and one
    /// index load for the whole set, instead of one per id (issue #477).
    ///
    /// **All-or-nothing** (verified against a real kopia 0.23.1 repository):
    /// kopia's CLI loop stops at the first failing id, and its write session
    /// flushes only when every id succeeded. On any error NOTHING was deleted,
    /// even the ids kopia already logged as "Deleting snapshot …".
    ///
    /// So unlike [`Self::snapshot_delete`], a `no snapshots matched` failure is
    /// NOT remapped to success. Here it means one id was absent and the whole
    /// call committed nothing. Pass only ids a fresh listing shows present, and
    /// keep the call small enough for one argv (callers chunk).
    pub async fn snapshot_delete_many(&self, ids: &[String]) -> Result<(), KopiaError> {
        let mut args = vec!["snapshot".to_string(), "delete".to_string()];
        args.extend(ids.iter().cloned());
        args.push("--delete".into());
        self.runner().run_ok(&args).await.map(|_| ())
    }

    /// Delete a single snapshot by manifest id. kopia's `snapshot delete`
    /// requires `--delete` to actually remove (otherwise it dry-runs) and does
    /// not support `--json`; success is signaled by exit code 0.
    ///
    /// IDEMPOTENT: an already-absent snapshot (`no snapshots matched <id>` on
    /// stderr) is success — that IS the goal state. kopia dedups
    /// identical-content snapshot manifests, so several `Snapshot` CRs can
    /// legitimately pin the SAME kopia id; when GFS retention prunes more than
    /// one of them, the first finalizer's delete removes the manifest and the
    /// rest would otherwise fail terminally, wedging their CRs in `Deleting`
    /// forever (caught by the retention e2e under suite load).
    pub async fn snapshot_delete(&self, id: &str) -> Result<(), KopiaError> {
        let args = vec![
            "snapshot".into(),
            "delete".into(),
            id.to_string(),
            "--delete".into(),
        ];
        match self.runner().run_ok(&args).await {
            Ok(_) => Ok(()),
            Err(KopiaError::NonZeroExit { stderr_tail, .. })
                if stderr_tail.contains("no snapshots matched") =>
            {
                tracing::debug!(%id, "snapshot already absent; delete is idempotent");
                Ok(())
            }
            Err(e) => Err(e),
        }
    }
}

impl<R: Route> ReadSession<R> {
    /// Verify repository/snapshot integrity (`kopia snapshot verify`). Success is
    /// exit code 0; a verification failure surfaces as a non-zero exit.
    pub async fn snapshot_verify(&self, opts: &VerifyOptions) -> Result<(), KopiaError> {
        let args = verify_args(opts);
        self.runner().run_ok(&args).await.map(|_| ())
    }

    /// Estimate the size/scope of snapshotting `source_path`
    /// (`kopia snapshot estimate`). Best-effort; success is exit code 0.
    pub async fn snapshot_estimate(&self, source_path: &str) -> Result<(), KopiaError> {
        let args = vec![
            "snapshot".into(),
            "estimate".into(),
            source_path.to_string(),
        ];
        self.runner().run_ok(&args).await.map(|_| ())
    }
}

impl<R: Route> WriteSession<R> {
    /// Add a pin to a snapshot so maintenance/expiration never deletes it
    /// (`kopia snapshot pin <id> --add <pin>`). Used to protect snapshots whose
    /// `Snapshot` carries `deletionPolicy: Retain`.
    pub async fn snapshot_pin(&self, id: &str, pin: &str) -> Result<(), KopiaError> {
        let args = vec![
            "snapshot".into(),
            "pin".into(),
            id.to_string(),
            "--add".into(),
            pin.to_string(),
        ];
        self.runner().run_ok(&args).await.map(|_| ())
    }

    /// Remove a pin from a snapshot (`kopia snapshot pin <id> --remove <pin>`).
    pub async fn snapshot_unpin(&self, id: &str, pin: &str) -> Result<(), KopiaError> {
        let args = vec![
            "snapshot".into(),
            "pin".into(),
            id.to_string(),
            "--remove".into(),
            pin.to_string(),
        ];
        self.runner().run_ok(&args).await.map(|_| ())
    }

    /// Expire snapshots per the repository's policy
    /// (`kopia snapshot expire --all`). When `delete` is false this is a dry-run
    /// (kopia requires `--delete` to actually remove). Success is exit code 0.
    pub async fn snapshot_expire(&self, delete: bool) -> Result<(), KopiaError> {
        let mut args = vec!["snapshot".into(), "expire".into(), "--all".into()];
        if delete {
            args.push("--delete".into());
        }
        self.runner().run_ok(&args).await.map(|_| ())
    }
}

/// Build the args for `kopia snapshot create <source> --json [flags]` plus
/// options. Pure so it is unit-testable without spawning kopia. `--fail-fast`
/// is a kingpin `--[no-]flag` tri-state (smoke-tested against the pinned
/// kopia 0.23.1: `snapshot create --fail-fast --upload-limit-mb 100
/// --description "smoke test"` is accepted; the real-kopia integration test
/// in `crates/kopia/tests/integration_roundtrip/` is the permanent guard).
/// All-default `opts` reproduces the pre-M4 argv byte-for-byte (tested).
pub(super) fn snapshot_create_args(
    source_path: &str,
    stdin_file: Option<&str>,
    tags: &BTreeMap<String, String>,
    override_source: Option<&str>,
    opts: &SnapshotCreateOptions,
) -> Vec<String> {
    let mut args = vec![
        "snapshot".into(),
        "create".into(),
        source_path.to_string(),
        "--json".into(),
    ];
    // `--stdin-file <name>` switches kopia from walking `source_path` on disk to
    // reading STDIN and storing it as ONE regular file of that name inside a virtual
    // directory rooted at `source_path`. The value is stored VERBATIM as the entry
    // name — kopia does not sanitize it — which is why callers must have validated it
    // as a single safe path segment (`validate_stream_file_name`).
    if let Some(name) = stdin_file {
        args.push("--stdin-file".into());
        args.push(name.to_string());
    }
    if let Some(src) = override_source {
        args.push("--override-source".into());
        args.push(src.to_string());
    }
    for (k, v) in tags {
        args.push("--tags".into());
        args.push(format!("{k}:{v}"));
    }
    push_tristate(&mut args, "fail-fast", opts.fail_fast);
    if let Some(mb) = opts.upload_limit_mb {
        args.push("--upload-limit-mb".into());
        args.push(mb.to_string());
    }
    if let Some(desc) = &opts.description {
        args.push("--description".into());
        args.push(desc.clone());
    }
    if let Some(pct) = opts.force_hash_percent {
        args.push("--force-hash".into());
        args.push(pct.to_string());
    }
    args.extend(opts.extra_args.iter().cloned());
    args
}

/// The `kopia snapshot create` argv for a path source with no source override: exactly what [`WriteSession::snapshot_create_with`] runs for those
/// inputs. Public so the flag-coverage round-trip tests can assert what a
/// `SnapshotPolicy` field puts on the command line without spawning kopia.
pub fn snapshot_create_argv(
    source_path: &str,
    tags: &BTreeMap<String, String>,
    opts: &SnapshotCreateOptions,
) -> Vec<String> {
    snapshot_create_args(source_path, None, tags, None, opts)
}

/// Build the args for `kopia snapshot verify` plus options. Pure.
pub(super) fn verify_args(opts: &VerifyOptions) -> Vec<String> {
    let mut args = vec!["snapshot".into(), "verify".into()];
    for src in &opts.sources {
        args.push("--sources".into());
        args.push(src.clone());
    }
    if let Some(pct) = opts.verify_files_percent {
        args.push("--verify-files-percent".into());
        args.push(pct.to_string());
    }
    if let Some(m) = opts.max_errors {
        args.push("--max-errors".into());
        args.push(m.to_string());
    }
    if let Some(p) = opts.parallel {
        args.push("--parallel".into());
        args.push(p.to_string());
    }
    if let Some(p) = opts.file_parallelism {
        args.push("--file-parallelism".into());
        args.push(p.to_string());
    }
    if let Some(q) = opts.file_queue_length {
        args.push("--file-queue-length".into());
        args.push(q.to_string());
    }
    args
}

/// Build the args for `kopia snapshot list --json --all`. Pure so the
/// every-identity list argv is unit-testable without spawning kopia.
/// Drop incomplete manifests from a raw listing, logging what was dropped.
fn complete_only(entries: Vec<SnapshotListEntry>) -> Vec<SnapshotListEntry> {
    let (complete, incomplete) = crate::partition_incomplete(entries);
    for e in &incomplete {
        tracing::debug!(
            id = %e.id,
            source = %e.source.identity(),
            reason = e.incomplete_reason().unwrap_or_default(),
            "skipping incomplete snapshot manifest"
        );
    }
    complete
}

pub(super) fn snapshot_list_all_args() -> Vec<String> {
    vec![
        "snapshot".into(),
        "list".into(),
        "--json".into(),
        "--all".into(),
    ]
}
