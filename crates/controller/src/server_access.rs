//! What a kopia server changes for everything that uses a repository: who has to refuse
//! writes, and what to tell somebody whose login was refused.

use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use kopiur_api::backend::{ServerLogin, SnapshotIdentityMode};
use kopiur_api::common::{FailureBlock, RepositoryMode};
use kopiur_api::repository::{RepositoryRoute, ServerAccess};
use kopiur_kopia::{KopiaErrorClass, ServerDenial};

use crate::consts::{
    BACKEND_REACHABLE_CONDITION, READY_CONDITION, REPOSITORY_BOOTSTRAPPED_CONDITION,
};

/// Who keeps a `mode: ReadOnly` repository from being written to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KopiaWrites {
    /// Start the run. Either writing is fine, or kopia refuses it on a read-only
    /// connection and the run reports that.
    UpToKopia,
    /// Do not even start it. A kopia server carries out writes from a client that
    /// connected read-only, so only Kopiur can keep the promise.
    RefusedHere,
}

impl KopiaWrites {
    /// The one place this is decided, for every kopia verb that writes: create, pin,
    /// delete and policy changes.
    pub fn in_repository(route: &RepositoryRoute, mode: RepositoryMode) -> Self {
        match (route, mode.allows_writes()) {
            (RepositoryRoute::Direct(_), _) | (RepositoryRoute::Server(_), true) => Self::UpToKopia,
            (RepositoryRoute::Server(_), false) => Self::RefusedHere,
        }
    }
}

/// Why a kopia server and a repository do not come together. No run gets further than the
/// connect until somebody changes something.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerRefusal {
    /// The server refuses the login.
    Login,
    /// The repository does not trust the server's certificate.
    Certificate,
}

impl ServerRefusal {
    /// What the last connect ended with, according to a repository's `conditions`. A
    /// connect that works writes all of these as `True`, so this holds from the first
    /// refusal until then, also while the next try is running.
    pub fn reported_in(conditions: &[Condition]) -> Option<Self> {
        let reported = [
            READY_CONDITION,
            REPOSITORY_BOOTSTRAPPED_CONDITION,
            BACKEND_REACHABLE_CONDITION,
        ];
        conditions
            .iter()
            .filter(|c| c.status == "False" && reported.contains(&c.type_.as_str()))
            .find_map(|c| {
                [
                    (KopiaErrorClass::ServerAccessDenied, Self::Login),
                    (
                        KopiaErrorClass::ServerCertificateUntrusted,
                        Self::Certificate,
                    ),
                ]
                .into_iter()
                .find_map(|(class, refusal)| (c.reason == class.as_str()).then_some(refusal))
            })
    }
}

/// The commands that let `login` work under any identity, to be run on the server.
/// Both are needed: with only the snapshot rule a backup fails after it wrote its
/// snapshot.
pub fn acl_commands(login: &ServerLogin) -> [String; 2] {
    ["snapshot", "policy"].map(|target| {
        format!("kopia server acl add --user {login} --access FULL --target type={target}")
    })
}

/// What a refused run has to say, or `None` when `failure` is no refusal by a kopia
/// server. `refused` is the identity the run worked under, as kopia records it.
///
/// Built from the configuration and the kind of refusal only, never from kopia's output,
/// so repeated failures give the same bytes.
pub fn refusal_message(
    route: &RepositoryRoute,
    refused: Option<&str>,
    failure: Option<&FailureBlock>,
) -> Option<String> {
    let server = match route {
        RepositoryRoute::Direct(_) => return None,
        RepositoryRoute::Server(server) => server,
    };
    let failure = failure.filter(|f| refused_by_server(Some(f)))?;
    let stderr = failure.stderr_tail.as_deref().unwrap_or_default();
    Some(match ServerDenial::from_stderr(stderr) {
        ServerDenial::Login => format!(
            "login {}: {}",
            server.login(),
            ServerDenial::Login.message(&[])
        ),
        ServerDenial::AccessRule => rule_refusal_message(server, refused),
    })
}

/// Whether a kopia server refused the login or the operation. Only a run against one can
/// report that class.
pub fn refused_by_server(failure: Option<&FailureBlock>) -> bool {
    failure.is_some_and(|f| {
        KopiaErrorClass::from_label(&f.kopia_error_class) == KopiaErrorClass::ServerAccessDenied
    })
}

/// The login is fine, but the server's access rules do not let it act as `refused`.
fn rule_refusal_message(server: &ServerAccess, refused: Option<&str>) -> String {
    let login = server.login();
    let identity = refused.unwrap_or("this identity");
    match server.snapshot_identity() {
        SnapshotIdentityMode::PerPolicy => {
            let [snapshot, policy] = acl_commands(login);
            format!(
                "the kopia server does not let the login {login} work as {identity}. Fix: on the \
                 server, run `{snapshot}` and `{policy}`, then `kopia server refresh`. These let \
                 the login read and delete every user's snapshots; to avoid that, use \
                 snapshotIdentity: Login"
            )
        }
        // Everything is recorded under the login itself, which kopia's default rules allow.
        SnapshotIdentityMode::Login => format!(
            "the kopia server does not let the login {login} work as {identity}, although that \
             is its own. Fix: on the server, check with `kopia server acl list` that the default \
             rules for `*@*` are still there; `kopia server acl enable --reset` brings them back"
        ),
    }
}

#[cfg(test)]
mod tests;
