//! The guard on repository edits that change the names kopia records snapshots
//! under (`backend.kopiaServer.snapshotIdentity` and `login`).

use crate::backend::{Backend, SnapshotIdentityMode};
use crate::error::{IdentityError, ValidationError};

/// The `username@hostname` part a repository's snapshots are recorded under.
#[derive(PartialEq, Eq)]
enum RecordedAs<'a> {
    /// Each policy's own identity.
    Policy,
    /// The kopia server login, whose policies differ only by path.
    Login {
        username: &'a str,
        hostname: &'a str,
    },
}

impl<'a> RecordedAs<'a> {
    /// Reads the wire fields rather than the parsed route, so an old object that
    /// no longer validates can still be compared.
    fn of(backend: &'a Backend) -> Self {
        match backend.kopia_server() {
            None => Self::Policy,
            Some(server) => match server.snapshot_identity {
                SnapshotIdentityMode::PerPolicy => Self::Policy,
                SnapshotIdentityMode::Login => Self::Login {
                    username: &server.login.username,
                    hostname: &server.login.hostname,
                },
            },
        }
    }
}

/// Whether moving a repository from `old` to `new` changes the name every one of
/// its policies is recorded under.
///
/// In `PerPolicy` mode the login is only a credential, so changing it does not.
pub fn recorded_names_change(old: &Backend, new: &Backend) -> bool {
    RecordedAs::of(old) != RecordedAs::of(new)
}

/// Pure decision for the guard on [`recorded_names_change`]. Unlike an
/// `identityDefaults` edit this re-identifies policies with an explicit
/// `spec.identity` too, so `consumers_with_history` must include them.
///
/// ```
/// use kopiur_api::backend::Backend;
/// use kopiur_api::validate::detect_recorded_names_change;
///
/// let server = |login: &str, mode: &str| -> Backend {
///     serde_json::from_value(serde_json::json!({ "kopiaServer": {
///         "url": "https://kopia.example.com:51515",
///         "login": { "username": login, "hostname": "cluster-a",
///                    "passwordSecretRef": { "name": "kopia-login" } },
///         "snapshotIdentity": mode,
///     } })).unwrap()
/// };
/// let consumers = ["billing/pg".to_string()];
/// let check = |old: &Backend, new: &Backend, acked: bool, consumers: &[String]| {
///     detect_recorded_names_change(old, new, acked, consumers).is_some()
/// };
///
/// let (per_policy, login) = (server("kopiur", "PerPolicy"), server("kopiur", "Login"));
/// assert!(check(&per_policy, &login, false, &consumers));
/// assert!(check(&login, &server("other", "Login"), false, &consumers));
/// // The login only opens the connection in PerPolicy mode.
/// assert!(!check(&per_policy, &server("other", "PerPolicy"), false, &consumers));
/// // Acknowledged, or nothing recorded yet.
/// assert!(!check(&per_policy, &login, true, &consumers));
/// assert!(!check(&per_policy, &login, false, &[]));
/// ```
pub fn detect_recorded_names_change(
    old: &Backend,
    new: &Backend,
    acknowledged: bool,
    consumers_with_history: &[String],
) -> Option<ValidationError> {
    if acknowledged || consumers_with_history.is_empty() || !recorded_names_change(old, new) {
        return None;
    }
    Some(
        IdentityError::RecordedNamesWouldChange {
            consumers: consumers_with_history.to_vec(),
        }
        .into(),
    )
}
