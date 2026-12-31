//! The `KopiaSnapshotDeleted` condition: whether the kopia snapshot of a deleted
//! `Snapshot` behind a kopia server is gone, and what to do when it is not.
//!
//! It is also the operator's own memory. A batch Job's report goes with the Job, so what
//! it said about a member is written here first ([`super::server_reap_targets`]).

use std::time::Duration;

use chrono::{DateTime, Utc};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{Condition, Time};
use kube::runtime::controller::Action;
use kube::{Api, Resource, ResourceExt};

use kopiur_api::Snapshot;
use kopiur_api::backend::ServerLogin;
use kopiur_api::common::RepositoryRef;
use kopiur_api::consts::KOPIA_SNAPSHOT_DELETED_CONDITION;
use kopiur_api::gates::{
    SNAPSHOT_DELETE_NO_CONNECTION_GATE, SNAPSHOT_DELETE_READ_ONLY_GATE,
    SNAPSHOT_DELETE_REFUSED_GATE, SNAPSHOT_NOT_VISIBLE_GATE, SNAPSHOT_REPOSITORY_UNKNOWN_GATE,
    StructuralGate,
};
use kopiur_api::identity_string;
use kopiur_kopia::KopiaErrorClass;

use super::{KEPT_RETRY, KeepReason, MemberVerdict, NO_CONNECTION_RETRY, existing_conditions};
use crate::consts::{
    CHECK_KOPIA_SERVER_ACTION, KOPIA_SNAPSHOT_DELETE_RETRY_REASON, KOPIA_SNAPSHOT_GONE_REASON,
    REPOSITORY_UID_LABEL, SKIP_SNAPSHOT_CLEANUP_ANNOTATION,
};
use crate::context::Context;
use crate::error::Result;
use crate::io::{self, ResolvedRepository};
use crate::server_access::{ServerRefusal, acl_commands};

/// Whether `backup` is known to have been taken in, or adopted from, the very object
/// `repo` is, and not in an earlier one of the same name.
///
/// Every `Snapshot` behind a kopia server carries that object's UID before anything is
/// written ([`record_repository`]). One without it is from before the repository was
/// replaced by a server, or from another cluster.
pub fn belongs_to(backup: &Snapshot, repo: &ResolvedRepository) -> bool {
    let uid = &repo.owner_ref.uid;
    !uid.is_empty() && backup.labels().get(REPOSITORY_UID_LABEL) == Some(uid)
}

/// Write down which repository object `backup` is about to be taken in. Before the Job
/// exists, because without it the snapshot could never be deleted again.
pub(super) async fn record_repository(
    api: &Api<Snapshot>,
    backup: &Snapshot,
    repo: &ResolvedRepository,
) -> Result<()> {
    if belongs_to(backup, repo) {
        return Ok(());
    }
    let label = serde_json::json!({ REPOSITORY_UID_LABEL: repo.owner_ref.uid });
    let patch = serde_json::json!({ "metadata": { "labels": label } });
    api.patch(
        &backup.name_any(),
        &kube::api::PatchParams::apply(io::FIELD_MANAGER),
        &kube::api::Patch::Merge(&patch),
    )
    .await?;
    Ok(())
}

/// Whether a run was seen to have removed this `Snapshot`'s kopia snapshot, so that
/// only the finalizer is left.
pub(super) fn recorded_as_deleted(backup: &Snapshot) -> bool {
    gone_in(&existing_conditions(backup))
}

fn gone_in(conditions: &[Condition]) -> bool {
    conditions
        .iter()
        .any(|c| c.type_ == KOPIA_SNAPSHOT_DELETED_CONDITION && c.status == "True")
}

/// Whether `backup` is kept for a reason that says nothing about other deletes
/// ([`KeepReason::concerns_only_itself`]). A reason this build does not know counts as
/// one that does.
pub(super) fn kept_on_its_own(backup: &Snapshot) -> bool {
    let known = [
        KeepReason::Refused,
        KeepReason::NotVisible,
        KeepReason::OtherRepository,
        KeepReason::ReadOnly,
        KeepReason::NoConnection(ServerRefusal::Login),
    ];
    existing_conditions(backup).iter().any(|c| {
        known.iter().any(|reason| {
            reason.gate().matches(&c.type_, &c.status, &c.reason) && reason.concerns_only_itself()
        })
    })
}

/// How much longer to leave a snapshot alone that the server refused or did not show
/// ([`KEPT_RETRY`]). `None` when it may be tried.
pub(super) fn kept_for(backup: &Snapshot, now: DateTime<Utc>) -> Option<Duration> {
    let conditions = &backup.status.as_ref()?.conditions;
    let kept = conditions.iter().find(|c| {
        [KeepReason::Refused, KeepReason::NotVisible]
            .iter()
            .any(|r| r.gate().matches(&c.type_, &c.status, &c.reason))
    })?;
    let since = DateTime::from_timestamp(kept.last_transition_time.0.as_second(), 0)?;
    let age = now
        .signed_duration_since(since)
        .to_std()
        .unwrap_or_default();
    KEPT_RETRY.checked_sub(age).filter(|left| !left.is_zero())
}

impl KeepReason {
    /// The registered condition that reports it.
    pub fn gate(self) -> &'static StructuralGate {
        match self {
            KeepReason::Refused => &SNAPSHOT_DELETE_REFUSED_GATE,
            KeepReason::NotVisible => &SNAPSHOT_NOT_VISIBLE_GATE,
            KeepReason::OtherRepository => &SNAPSHOT_REPOSITORY_UNKNOWN_GATE,
            KeepReason::ReadOnly => &SNAPSHOT_DELETE_READ_ONLY_GATE,
            KeepReason::NoConnection(_) => &SNAPSHOT_DELETE_NO_CONNECTION_GATE,
        }
    }
}

/// What the message about a kept snapshot names.
#[derive(Debug, Clone, Copy)]
pub struct Kept<'a> {
    /// The user the server knows Kopiur as.
    pub login: &'a ServerLogin,
    /// The repository object.
    pub repository: &'a RepositoryRef,
    /// The `Snapshot`.
    pub backup: &'a Snapshot,
}

/// Why the snapshot is kept and what to do about it. From the configuration and the
/// recorded status only, so the same state always gives the same bytes.
pub fn keep_message(reason: KeepReason, kept: Kept<'_>) -> String {
    let Kept {
        login,
        repository,
        backup,
    } = kept;
    let repository = repository_label(repository);
    let info = backup.status.as_ref().and_then(|s| s.snapshot.as_ref());
    let id = info.map_or("(unknown)", |s| s.kopia_snapshot_id.as_str());
    let identity = info.map_or_else(
        || "an unknown identity".to_string(),
        |s| identity_string(&s.identity),
    );
    let [allow_snapshots, allow_policies] = acl_commands(login);
    let allow = format!("`{allow_snapshots}` and `{allow_policies}`, then `kopia server refresh`");
    let give_up = format!("`{SKIP_SNAPSHOT_CLEANUP_ANNOTATION}: \"true\"`");
    let again = KEPT_RETRY.as_secs() / 60;
    match reason {
        KeepReason::Refused => format!(
            "the kopia server does not let the login {login} delete snapshot {id} of {identity}, \
             so it still exists. Fix: on the server, run {allow}; kopiur tries again every \
             {again} minutes. To keep the snapshot and only remove this object, annotate it \
             {give_up}"
        ),
        KeepReason::NotVisible => format!(
            "the kopia server shows the login {login} no snapshot of {identity}, so snapshot {id} \
             is either gone or hidden from it, and kopiur cannot tell which. Fix: if the login \
             has no access to that identity, run {allow} on the server; kopiur tries again every \
             {again} minutes. If it has access, the snapshot is probably gone: check on the \
             server with `kopia snapshot list --all --json`, and when it is not there, annotate \
             this Snapshot {give_up}. That gives up a snapshot that does still exist: it stays \
             on the server until somebody deletes it there"
        ),
        KeepReason::OtherRepository => format!(
            "nothing shows that snapshot {id} of {identity} was taken in the {repository} that \
             exists now. A repository of that name may have been replaced since, so nothing was \
             deleted, and its data may still be where the old one kept it. Fix: delete the \
             snapshot there if you do not need it, then annotate this Snapshot {give_up}"
        ),
        KeepReason::ReadOnly => format!(
            "{repository} is mode: ReadOnly, so snapshot {id} of {identity} is not deleted. Fix: \
             set spec.mode: ReadWrite on the repository, or, to keep the snapshot and only remove \
             this object, annotate it {give_up}"
        ),
        KeepReason::NoConnection(refusal) => {
            let (cause, fix) = match refusal {
                ServerRefusal::Login => (
                    format!("the kopia server refuses the login {login}"),
                    "correct the password Secret or the account on the server",
                ),
                ServerRefusal::Certificate => (
                    "the kopia server shows a certificate that spec.backend.kopiaServer.trust \
                     does not accept"
                        .to_string(),
                    "if you changed the certificate, update spec.backend.kopiaServer.trust",
                ),
            };
            format!(
                "{cause}, so {repository} cannot connect and snapshot {id} of {identity} is not \
                 deleted. Fix: {fix}; kopiur goes on by itself once the repository connects, \
                 which a suspended one does only after spec.suspend: false. To \
                 keep the snapshot and only remove this object, annotate it {give_up}"
            )
        }
    }
}

/// `Repository media/nas`, or `ClusterRepository nas`.
fn repository_label(repository: &RepositoryRef) -> String {
    let kind = repository.kind.kind_str();
    match repository.namespace.as_deref() {
        Some(namespace) => format!("{kind} {namespace}/{}", repository.name),
        None => format!("{kind} {}", repository.name),
    }
}

/// `existing` with `verdict` written down. `at` is when the run finished, and becomes the
/// condition's transition time: [`kept_for`] counts from it, and it keeps the condition
/// the same however often one result is read. `None` for a verdict that needs no
/// record, and for any verdict on a snapshot that is recorded as gone: asked about it
/// again, the server may answer as if it were hidden.
pub(super) fn verdict_conditions(
    existing: &[Condition],
    verdict: &MemberVerdict,
    at: Option<DateTime<Utc>>,
    kept: Kept<'_>,
) -> Option<Vec<Condition>> {
    if gone_in(existing) {
        return None;
    }
    let generation = kept.backup.meta().generation;
    let mut next = match verdict {
        MemberVerdict::Settled { deleted } => io::upsert_condition(
            existing,
            KOPIA_SNAPSHOT_DELETED_CONDITION,
            true,
            KOPIA_SNAPSHOT_GONE_REASON,
            match deleted {
                true => "the kopia snapshot was deleted; this object goes next",
                false => "the kopia snapshot did not exist any more; this object goes next",
            },
            generation,
        ),
        MemberVerdict::Kept(reason) => io::upsert_gate(
            existing,
            reason.gate(),
            &keep_message(*reason, kept),
            generation,
        ),
        MemberVerdict::Retry { .. } => return None,
    };
    let stamp = at.and_then(|at| k8s_openapi::jiff::Timestamp::from_second(at.timestamp()).ok());
    if let (Some(stamp), Some(c)) = (
        stamp,
        next.iter_mut()
            .find(|c| c.type_ == KOPIA_SNAPSHOT_DELETED_CONDITION),
    ) {
        c.last_transition_time = Time(stamp);
    }
    Some(next)
}

/// Keep the finalizer and say why: phase `Deleting`, the condition, and a Warning Event
/// when it is news. Deletes nothing.
pub(super) async fn hold_undeleted(
    ctx: &Context,
    api: &Api<Snapshot>,
    reason: KeepReason,
    at: Option<DateTime<Utc>>,
    kept: Kept<'_>,
) -> Result<Action> {
    let backup = kept.backup;
    let name = backup.name_any();
    mark_deleting(api, backup).await?;
    let verdict = MemberVerdict::Kept(reason);
    io::rewrite_live_conditions(api, &name, |live| {
        verdict_conditions(live, &verdict, at, kept).filter(|next| next != live)
    })
    .await?;
    let told = existing_conditions(backup)
        .iter()
        .any(|c| reason.gate().matches(&c.type_, &c.status, &c.reason));
    if !told {
        let message = keep_message(reason, kept);
        tracing::warn!(backup = %name, reason = reason.gate().reason, "keeping the finalizer");
        io::publish_warning_event(
            ctx,
            backup,
            reason.gate().reason,
            CHECK_KOPIA_SERVER_ACTION,
            &message,
        )
        .await;
    }
    let wait = match reason {
        KeepReason::NoConnection(_) => NO_CONNECTION_RETRY,
        KeepReason::Refused
        | KeepReason::NotVisible
        | KeepReason::OtherRepository
        | KeepReason::ReadOnly => kept_for(backup, Utc::now()).unwrap_or(KEPT_RETRY),
    };
    Ok(Action::requeue(wait))
}

/// Report an attempt that failed and will be repeated: phase `Deleting`, and the
/// condition as `Unknown`.
pub(super) async fn report_retry(
    api: &Api<Snapshot>,
    backup: &Snapshot,
    class: Option<&str>,
) -> Result<()> {
    mark_deleting(api, backup).await?;
    let why = class.map_or(
        "the delete run ended before it got to this snapshot",
        |class| KopiaErrorClass::from_label(class).summary(),
    );
    let message = format!("the kopia snapshot is not deleted yet: {why}. kopiur tries again");
    io::rewrite_live_conditions(api, &backup.name_any(), |live| {
        if gone_in(live) {
            return None;
        }
        let next = io::upsert_condition_status(
            live,
            KOPIA_SNAPSHOT_DELETED_CONDITION,
            "Unknown",
            KOPIA_SNAPSHOT_DELETE_RETRY_REASON,
            &message,
            backup.meta().generation,
        );
        (next != live).then_some(next)
    })
    .await?;
    Ok(())
}

async fn mark_deleting(api: &Api<Snapshot>, backup: &Snapshot) -> Result<()> {
    let current = serde_json::to_value(&backup.status).ok();
    io::patch_status_if_changed(
        api,
        &backup.name_any(),
        current.as_ref(),
        serde_json::json!({ "phase": "Deleting" }),
    )
    .await?;
    Ok(())
}
