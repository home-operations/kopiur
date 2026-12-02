//! Pure fork-kopia → kopiur translation (`perfectra1n/volsync`'s kopia mover).
//!
//! Unlike restic, the fork's repository **IS a kopia repository**: translation
//! adopts it in place — same backend, same `KOPIA_PASSWORD` (referenced from
//! the existing Secret, never copied), and every existing snapshot preserved.
//! The one property that makes adoption seamless is **identity continuity**:
//! the fork records snapshots as `<sanitized-name>@<sanitized-namespace>:/data`
//! (or explicit overrides), so every translated `SnapshotPolicy` pins
//! `spec.identity` + `sources[0].sourcePathOverride` to exactly that identity.
//! Omitting the pin would silently fork the snapshot history.
//!
//! Same accounting contract as [`super::translate`]: every fork field the
//! translator reads lands in an explicit [`Disposition`](crate::translate::Disposition) — nothing is silently
//! dropped.
//!
//! Module map: `identity` (fork username/hostname parity), `creds` (scheme
//! enum + credential rename plan), `backend` (`KOPIA_REPOSITORY` → kopiur
//! backend), `cache` (mover cache knobs), `source` / `destination` (the
//! ReplicationSource / ReplicationDestination translators).

mod backend;
mod cache;
mod creds;
mod destination;
mod identity;
mod source;

pub use backend::{KopiaBackendInput, KopiaBackendPlan, backend_from_kopia_repository};
pub use creds::{CredRename, KopiaScheme, rename_plan};
pub use destination::translate_destination;
pub use identity::{
    FORK_DEFAULT_IDENTITY, FORK_DEFAULT_SOURCE_PATH, fork_identity, sanitize_hostname,
    sanitize_username,
};
pub use source::translate_source;

#[cfg(test)]
mod tests;
