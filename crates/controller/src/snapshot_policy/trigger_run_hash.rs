//! The hash that identifies one `spec.trigger.manual` run (#871): the value of
//! the trigger-token annotation on its Snapshots and, by its first 8
//! characters, the hash segment of their names. See [`run_hash`] for how a run
//! gets one and why it is not simply the hash of the token.

use kube::ResourceExt;
use sha2::{Digest, Sha256};

use kopiur_api::SnapshotPolicy;
#[cfg(doc)]
use kopiur_api::consts::TRIGGER_TOKEN_ANNOTATION;

/// The full lowercase hex SHA-256 of `token` — the run hash a build from
/// before `status.trigger.hash` used, kept so a run recorded without a hash
/// still finds its children ([`run_hash`]).
pub(crate) fn trigger_hash(token: &str) -> String {
    hex(Sha256::digest(token.as_bytes()).as_slice())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Lowercase hex SHA-256 over `parts`, each length-prefixed so no two
/// different part lists hash the same bytes.
fn sha256_hex(parts: &[&str]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part.as_bytes());
    }
    hex(hasher.finalize().as_slice())
}

/// Whether `hash` is what this module writes: 64 lowercase hex characters.
fn well_formed(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The hash of the run `token` requests on `policy` — the value of
/// [`TRIGGER_TOKEN_ANNOTATION`] on every child it mints, and (its first 8
/// characters) the hash segment of their names.
///
/// * Recorded for this token with a hash ⇒ that hash, verbatim: a run keeps
///   its names for as long as it is the recorded one.
/// * Recorded for this token with a MALFORMED hash (the CRD field is a plain
///   string, so a hand-edited status can hold anything) ⇒ a well-formed hash
///   that matches none of the run's children. Its manifest children are then
///   never found, so the run ends `Failed`; nothing is adopted, and nothing
///   downstream ever slices a value that is not 64 hex characters.
/// * Recorded for this token without one (a pre-hash build wrote it) ⇒
///   [`trigger_hash`], the names that build gave its children.
/// * Not recorded yet (a new request) ⇒ a hash over the token, the policy's
///   UID and the PREVIOUS recorded run (its token and `requestedAt`). The UID
///   keeps a re-created policy from adopting the Snapshots its predecessor
///   retained; the previous run keeps a value used before from adopting the
///   Snapshots of its earlier use.
///
/// A new request's hash is a pure function of what is stored, so every pass
/// before its first status write derives the same one — minting stays an
/// idempotent apply even when that write is retried or the cache lags.
pub(crate) fn run_hash(policy: &SnapshotPolicy, token: &str) -> String {
    let stored = policy.status.as_ref().and_then(|s| s.trigger.as_ref());
    let recorded = stored.filter(|r| r.manual.as_deref() == Some(token));
    match (recorded, recorded.and_then(|r| r.hash.as_deref())) {
        (Some(_), Some(hash)) if well_formed(hash) => hash.to_string(),
        (Some(_), Some(hash)) => {
            tracing::warn!(
                policy = %policy.name_any(),
                recorded = %kopiur_api::recorded::truncate_utf8(hash, 80),
                "status.trigger.hash is not 64 lowercase hex characters, so it is ignored; \
                 the run for this token cannot find its Snapshots and fails. Fix: set a new \
                 spec.trigger.manual token"
            );
            sha256_hex(&[
                "malformed-recorded-hash",
                token,
                &policy.uid().unwrap_or_default(),
                hash,
            ])
        }
        (Some(_), None) => trigger_hash(token),
        (None, _) => sha256_hex(&[
            token,
            &policy.uid().unwrap_or_default(),
            stored.and_then(|p| p.manual.as_deref()).unwrap_or_default(),
            stored
                .and_then(|p| p.requested_at.as_deref())
                .unwrap_or_default(),
        ]),
    }
}
