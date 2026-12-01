//! What `mover.privilegedMode: true` actually grants a mover (#552).
//!
//! The hardened base layer ([`super::hardened_security_context`]) drops **every** Linux
//! capability, and the field-wise merge keeps that `drop: [ALL]` unless a layer sets its
//! own `capabilities`. So a mover running as `runAsUser: 0` with nothing else is root
//! *without* `CAP_DAC_OVERRIDE`: the kernel applies normal owner/group/other permission
//! checks to it, and a `0660` file owned by another uid/gid is unreadable. Before #552,
//! `privilegedMode` only tripped the namespace gate and granted nothing on top.
//!
//! This module is the single, pure definition of the grant. It runs on the RESOLVED
//! mover context (after the `hardened ⊂ moverDefaults ⊂ inherited ⊂ explicit` merge),
//! so the webhook and the controller compute it identically.
//!
//! # The contract
//!
//! `privilegedMode` **never changes the UID**. Who the mover runs as decides who owns
//! the repository blobs it writes; silently switching an existing `65532` mover to root
//! would leave root-owned blobs on a filesystem repository that every other (non-root)
//! mover then cannot read, and breaks outright on an NFS export with `root_squash`.
//!
//! When `privilegedMode` is `true`:
//!
//! - If the effective (merged container/pod) `runAsUser` is **`0`**, the capabilities the
//!   [`MoverOperation`] needs are **added** on top of `drop: [ALL]`, unioned with any
//!   `capabilities.add` a layer already set (never removing one).
//! - Otherwise — a pinned non-zero UID, or no UID at all (the image's unprivileged
//!   `65532`) — it is inert: Kubernetes sets no ambient capabilities, so added
//!   capabilities would do nothing for a non-root process. Nothing is granted and the
//!   case is reported ([`PrivilegedModeEffect::InertNonRootUid`] /
//!   [`PrivilegedModeEffect::InertUnsetUid`]) so the webhook and the controller can tell
//!   the user to set `runAsUser: 0`.
//!
//! Every capability granted here is in the Pod Security Standards **baseline** allow
//! list ("Adding additional capabilities beyond those listed below must be disallowed:
//! AUDIT_WRITE, CHOWN, DAC_OVERRIDE, FOWNER, FSETID, KILL, MKNOD, NET_BIND_SERVICE,
//! SETFCAP, SETGID, SETPCAP, SETUID, SYS_CHROOT" —
//! <https://kubernetes.io/docs/concepts/security/pod-security-standards/#baseline>).
//! That is why a backup gets `DAC_OVERRIDE` and not the narrower-sounding
//! `DAC_READ_SEARCH`: the latter is NOT on the baseline list, so it would make a
//! privileged mover fail admission in a `baseline`-enforced namespace. (A root mover
//! already violates `restricted`, which requires `runAsNonRoot`.)

use k8s_openapi::api::core::v1::{Capabilities, PodSecurityContext, SecurityContext};

use super::effective_run_as_user;

/// `CAP_DAC_OVERRIDE`: bypass file read/write/execute permission checks.
pub const CAP_DAC_OVERRIDE: &str = "DAC_OVERRIDE";
/// `CAP_DAC_READ_SEARCH`: bypass file read and directory search checks. Never granted
/// by kopiur (not PSS-baseline), but honored when a user adds it themselves.
pub const CAP_DAC_READ_SEARCH: &str = "DAC_READ_SEARCH";
/// `CAP_CHOWN`: change a file's owner and group to any uid/gid.
pub const CAP_CHOWN: &str = "CHOWN";
/// `CAP_FOWNER`: bypass owner-only checks (chmod, utimes, …) on files it doesn't own.
pub const CAP_FOWNER: &str = "FOWNER";
/// `CAP_FSETID`: keep setuid/setgid bits when changing a file's owner or mode.
pub const CAP_FSETID: &str = "FSETID";

/// What a mover Job does, for deciding which capabilities `privilegedMode` grants.
/// Exhaustive on purpose: a new mover operation does not compile until it states what
/// privilege it needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoverOperation {
    /// Snapshot a source volume (reads arbitrary files).
    Backup,
    /// Restore into a target volume (writes files and reproduces their owner and mode).
    Restore,
    /// Repository maintenance.
    Maintenance,
    /// Snapshot verification.
    Verify,
    /// Repository create/connect.
    Bootstrap,
    /// Repository-to-repository replication.
    RepositoryReplicate,
    /// Snapshot replication.
    SnapshotReplicate,
    /// Batched kopia snapshot deletion.
    SnapshotDelete,
    /// Pin/unpin a kopia snapshot.
    SnapshotPin,
    /// Browse a snapshot's contents.
    Browse,
}

impl MoverOperation {
    /// The capabilities `privilegedMode: true` adds for this operation. Empty means
    /// `privilegedMode` grants nothing beyond tripping the namespace gate.
    pub fn privileged_capabilities(self) -> &'static [&'static str] {
        match self {
            // Read every file in the source regardless of owner and mode.
            MoverOperation::Backup => &[CAP_DAC_OVERRIDE],
            // Write into directories it doesn't own (DAC_OVERRIDE), give each file its
            // recorded owner (CHOWN), then set mode/times on a file it no longer owns
            // (FOWNER) without the kernel clearing setuid/setgid bits (FSETID).
            MoverOperation::Restore => &[CAP_CHOWN, CAP_DAC_OVERRIDE, CAP_FOWNER, CAP_FSETID],
            // These only talk to the repository (or the kopia cache the operator owns
            // through fsGroup). None of them mounts a user source/target volume — browse
            // reads snapshot content through kopia, not from a PVC — so there is no file
            // owned by a foreign uid for a capability to unlock.
            MoverOperation::Maintenance
            | MoverOperation::Verify
            | MoverOperation::Bootstrap
            | MoverOperation::RepositoryReplicate
            | MoverOperation::SnapshotReplicate
            | MoverOperation::SnapshotDelete
            | MoverOperation::SnapshotPin
            | MoverOperation::Browse => &[],
        }
    }
}

/// What [`apply_privileged_mode`] did to a resolved mover context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrivilegedModeEffect {
    /// `privilegedMode` is not `true`; the context is unchanged.
    NotRequested,
    /// `privilegedMode` is `true` but the operation needs no capability; unchanged.
    NothingToGrant,
    /// The mover runs as root, so the operation's capabilities were added.
    Granted,
    /// A layer pins a non-zero UID, so capabilities would be inert; nothing was granted.
    InertNonRootUid {
        /// The pinned effective UID.
        uid: i64,
    },
    /// No layer pins a UID, so the mover runs as the image's non-root user and
    /// capabilities would be inert; nothing was granted and the UID is left alone.
    InertUnsetUid,
}

impl PrivilegedModeEffect {
    /// A short user-facing message for the inert cases (`None` otherwise).
    pub fn warning(&self) -> Option<String> {
        match self {
            PrivilegedModeEffect::InertNonRootUid { uid } => Some(format!(
                "privilegedMode grants capabilities only to a root mover; this one runs as \
                 UID {uid}. Fix: set securityContext.runAsUser: 0."
            )),
            PrivilegedModeEffect::InertUnsetUid => Some(
                "privilegedMode grants capabilities only to a root mover. Fix: set \
                 securityContext.runAsUser: 0."
                    .to_string(),
            ),
            PrivilegedModeEffect::NotRequested
            | PrivilegedModeEffect::NothingToGrant
            | PrivilegedModeEffect::Granted => None,
        }
    }
}

/// Decide what `privilegedMode` does to a resolved `(container, pod)` context without
/// changing it. Pure; the decision half of [`apply_privileged_mode`].
pub fn privileged_mode_effect(
    sc: &SecurityContext,
    psc: Option<&PodSecurityContext>,
    privileged_mode: Option<bool>,
    op: MoverOperation,
) -> PrivilegedModeEffect {
    if privileged_mode != Some(true) {
        return PrivilegedModeEffect::NotRequested;
    }
    if op.privileged_capabilities().is_empty() {
        return PrivilegedModeEffect::NothingToGrant;
    }
    match effective_run_as_user(Some(sc), psc) {
        None => PrivilegedModeEffect::InertUnsetUid,
        Some(0) => PrivilegedModeEffect::Granted,
        Some(uid) => PrivilegedModeEffect::InertNonRootUid { uid },
    }
}

/// Apply `privilegedMode` to a resolved mover context (see the module docs for the
/// contract). Pure and idempotent. Only ever touches `capabilities` — never the UID.
pub fn apply_privileged_mode(
    mut sc: SecurityContext,
    psc: Option<PodSecurityContext>,
    privileged_mode: Option<bool>,
    op: MoverOperation,
) -> (
    SecurityContext,
    Option<PodSecurityContext>,
    PrivilegedModeEffect,
) {
    let effect = privileged_mode_effect(&sc, psc.as_ref(), privileged_mode, op);
    match &effect {
        PrivilegedModeEffect::Granted => {
            sc.capabilities = Some(add_capabilities(
                sc.capabilities.take(),
                op.privileged_capabilities(),
            ));
        }
        PrivilegedModeEffect::NotRequested
        | PrivilegedModeEffect::NothingToGrant
        | PrivilegedModeEffect::InertNonRootUid { .. }
        | PrivilegedModeEffect::InertUnsetUid => {}
    }
    (sc, psc, effect)
}

/// Union `grant` into `caps.add`, keeping `drop` and every capability already added.
/// A capability already present (with or without the `CAP_` prefix, any case) is not
/// duplicated.
fn add_capabilities(caps: Option<Capabilities>, grant: &[&str]) -> Capabilities {
    let mut caps = caps.unwrap_or_default();
    let mut add = caps.add.take().unwrap_or_default();
    for cap in grant {
        if !add.iter().any(|have| same_capability(have, cap)) {
            add.push((*cap).to_string());
        }
    }
    caps.add = Some(add);
    caps
}

/// Whether two capability names refer to the same capability. Kubernetes accepts both
/// `DAC_OVERRIDE` and `CAP_DAC_OVERRIDE`.
pub fn same_capability(a: &str, b: &str) -> bool {
    fn norm(s: &str) -> String {
        let up = s.trim().to_ascii_uppercase();
        up.strip_prefix("CAP_").map(str::to_string).unwrap_or(up)
    }
    norm(a) == norm(b)
}

/// Whether a container context can read any file regardless of owner and mode: it is
/// `privileged: true`, or it adds `DAC_OVERRIDE` or `DAC_READ_SEARCH`. Only meaningful
/// for a root process (capabilities are inert for any other UID).
pub fn bypasses_read_permission_checks(sc: &SecurityContext) -> bool {
    sc.privileged == Some(true)
        || sc
            .capabilities
            .as_ref()
            .and_then(|c| c.add.as_ref())
            .is_some_and(|add| {
                add.iter().any(|c| {
                    same_capability(c, CAP_DAC_OVERRIDE) || same_capability(c, CAP_DAC_READ_SEARCH)
                })
            })
}

#[cfg(test)]
mod tests;
