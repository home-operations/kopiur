//! The verdicts: whether the mover can read a backup source, and whether a future
//! workload can read what a restore mover writes.

use std::collections::BTreeSet;

use super::{
    CompatBasis, MoverIdentity, MoverReadCompat, MoverWriteIdentity, RestoreBasis, RestoreUnknown,
    RestoreWriteCompat, UnknownReason, WorkloadIdentity,
};

/// Assess whether a backup mover can read the source PVC's files, given the workload pods
/// mounting it. See the module docs for the conservative posture; the result is deterministic
/// (independent of `workloads` ordering).
///
/// `source_read_only` is the source mount's effective `readOnly` (`Source::readOnly`, default
/// `true`). It is load-bearing rather than incidental: the module's whole `fsGroup` posture
/// rests on the mount being read-only, and a writable source invalidates every group
/// comparison below — see [`UnknownReason::FsGroupMayApply`].
pub fn assess_read_compat(
    mover: &MoverIdentity,
    workloads: &[WorkloadIdentity],
    source_read_only: bool,
) -> MoverReadCompat {
    // Root that bypasses permission checks reads everything — independent of any workload
    // (so this holds even with no pod). Plain root under `drop: [ALL]` does not (#552); it
    // falls through to the ordinary uid/gid assessment below like any other UID.
    if mover.reads_any_file {
        return MoverReadCompat::Compatible {
            basis: CompatBasis::RootMover,
        };
    }
    if workloads.is_empty() {
        return MoverReadCompat::Unknown {
            why: UnknownReason::NoConsumerPod,
        };
    }
    let Some(mover_uid) = mover.uid else {
        return MoverReadCompat::Unknown {
            why: UnknownReason::MoverUidUnpinned,
        };
    };

    // Any workload with an unpinned writer makes the whole assessment undecidable.
    if workloads.iter().any(|w| w.has_unpinned_writer) {
        return MoverReadCompat::Unknown {
            why: UnknownReason::WorkloadUidUnpinned,
        };
    }
    // Compatible only if EVERY writer across all pods is exactly the mover's UID.
    let all_writers: BTreeSet<i64> = workloads
        .iter()
        .flat_map(|w| w.writer_uids.iter().copied())
        .collect();
    if all_writers == BTreeSet::from([mover_uid]) {
        return MoverReadCompat::Compatible {
            basis: CompatBasis::ExactUidMatch,
        };
    }
    // Everything below reasons about the ownership the WORKLOAD left on the volume. A
    // read-write mount plus an `fsGroup` breaks that premise at the root: the kubelet may
    // chgrp the whole tree to the mover's own `fsGroup` and add group-write before the
    // mover ever reads, at which point who wrote the files stops mattering. Bail out here
    // rather than after the group chain — `mover.groups` already contains `fs_group`, so
    // `shares_group` below would otherwise catch this first and blame "a shared group with
    // the workload", which is not what happened. Still `Unknown`, never `Compatible`: the
    // module reserves that for provable verdicts, and whether the kubelet performs the walk
    // is not a property of the spec (see `FsGroupMayApply`).
    if !source_read_only && mover.fs_group.is_some() {
        return MoverReadCompat::Unknown {
            why: UnknownReason::FsGroupMayApply,
        };
    }
    // UIDs differ somewhere. If the mover shares any group with any file group, a group-read
    // (mode we can't see) might let it through — abstain.
    let shares_group = workloads
        .iter()
        .any(|w| w.file_groups.iter().any(|g| mover.groups.contains(g)));
    if shares_group {
        return MoverReadCompat::Unknown {
            why: UnknownReason::OnlyGroupOverlap,
        };
    }
    // No UID match, no group bridge, every writer pinned → near-certain unreadable.
    MoverReadCompat::LikelyIncompatible {
        mover_uid,
        workload_uids: all_writers.into_iter().collect(),
    }
}

/// Assess whether the *future* consumer of a restore target can read what the mover writes.
/// `fsGroup` IS a positive signal here (fresh read-write volume). `future` is `None` when no
/// pod consumes the target yet (the common case → `ConsumerAbsent`).
pub fn assess_restore_compat(
    mover: &MoverWriteIdentity,
    future: Option<&WorkloadIdentity>,
) -> RestoreWriteCompat {
    let Some(w) = future else {
        return RestoreWriteCompat::Unknown {
            why: RestoreUnknown::ConsumerAbsent,
        };
    };
    // UID ownership: the workload runs as the UID that owns the restored files.
    if let (Some(mu), Some(wu)) = (mover.uid, w.primary_uid)
        && mu == wu
    {
        return RestoreWriteCompat::Compatible {
            basis: RestoreBasis::WorkloadOwnsFiles,
        };
    }
    // fsGroup bridge: setgid group ownership on the fresh volume + the workload joins it.
    if let (Some(mg), Some(wg)) = (mover.fs_group, w.fs_group)
        && mg == wg
    {
        return RestoreWriteCompat::Compatible {
            basis: RestoreBasis::FsGroupMatch,
        };
    }
    if w.primary_uid.is_none() {
        return RestoreWriteCompat::Unknown {
            why: RestoreUnknown::WorkloadUidUnpinned,
        };
    }
    // Both UID and fsGroup differ; a pinned mover UID vs a pinned, distinct workload UID with
    // no fsGroup bridge is the near-certain case. Otherwise modes are unknown — abstain.
    match (mover.uid, w.primary_uid) {
        (Some(_), Some(_)) => RestoreWriteCompat::LikelyIncompatible {
            mover_uid: mover.uid,
            workload_uid: w.primary_uid,
        },
        _ => RestoreWriteCompat::Unknown {
            why: RestoreUnknown::ModeUnknown,
        },
    }
}
