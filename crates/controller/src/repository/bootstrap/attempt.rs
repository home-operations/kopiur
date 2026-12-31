//! What a connect to a kopia server was tried with, and whether that changed since. It
//! answers two questions: whether a finished bootstrap Job still says something, and
//! whether a failing repository may skip the pause before its next try. Both would
//! otherwise make somebody who just corrected a password wait for it to be used.
//!
//! Direct storage has no such inputs, so nothing here ever fires for it: a connect there
//! is one or more billed requests, and a password that still decrypts the repository did
//! not change in any way that matters.

use std::collections::BTreeMap;
use std::time::Duration;

use chrono::{DateTime, Utc};
use kopiur_api::common::parse_rfc3339_utc;
use kopiur_api::repository::{RepositoryHealthStatus, RepositoryRoute, ServerConnectInputs};

use super::BootstrapScope;
use super::server::FreshConnect;
use crate::consts::BOOTSTRAP_CA_BUNDLE_HASH_ANNOTATION;
use crate::error::Result;
use crate::io;
use crate::repository::shared::RepoObject;

/// What a connect started now would use. `None` for direct storage.
///
/// The password is read where the bootstrap Job reads it: from the Secret of that name
/// in the Job's own namespace, whatever namespace the reference names
/// ([`launch_credentials`](super::launch_creds::launch_credentials) stamps the same one).
pub(crate) async fn live_inputs<R: RepoObject>(
    s: BootstrapScope<'_, R>,
    route: &RepositoryRoute,
) -> Result<Option<ServerConnectInputs>> {
    let server = match route {
        RepositoryRoute::Direct(_) => return Ok(None),
        RepositoryRoute::Server(server) => server,
    };
    let client = &s.ctx.client;
    let secret = &server.password_secret_ref().name;
    let operator_ns = s.ctx.operator_namespace.as_deref();
    let ca = io::resolve_backend_ca(client, s.backend, s.repo.referrer_ns(), operator_ns)
        .await
        // Not there or not readable: nothing to compare. The launch reports it.
        .unwrap_or_else(|e| {
            tracing::debug!(repo = %s.name, error = %e, "cannot compare the CA bundle");
            None
        });
    Ok(Some(ServerConnectInputs {
        url: Some(server.url().to_string()),
        credential_version: io::secret_resource_version(client, s.job_ns, secret).await?,
        ca_bundle_hash: ca.as_deref().map(ca_bundle_hash),
    }))
}

/// What the bootstrap Job with these annotations used. `None` for direct storage.
///
/// The URL is the spec's: a Job for an older generation is replaced before anybody reads
/// its result.
pub(crate) fn attempted_inputs(
    route: &RepositoryRoute,
    annotations: Option<&BTreeMap<String, String>>,
) -> Option<ServerConnectInputs> {
    match route {
        RepositoryRoute::Direct(_) => None,
        RepositoryRoute::Server(server) => Some(ServerConnectInputs {
            url: Some(server.url().to_string()),
            credential_version: io::bootstrap_job_credential_version(annotations)
                .map(str::to_string),
            ca_bundle_hash: annotations
                .and_then(|a| a.get(BOOTSTRAP_CA_BUNDLE_HASH_ANNOTATION))
                .cloned(),
        }),
    }
}

/// The annotation that lets [`attempted_inputs`] read the CA bundle back. Empty for
/// direct storage.
pub(crate) fn ca_bundle_annotation(
    route: &RepositoryRoute,
    pem: Option<&str>,
) -> BTreeMap<String, String> {
    match (route, pem) {
        (RepositoryRoute::Direct(_), _) | (RepositoryRoute::Server(_), None) => BTreeMap::new(),
        (RepositoryRoute::Server(_), Some(pem)) => BTreeMap::from([(
            BOOTSTRAP_CA_BUNDLE_HASH_ANNOTATION.to_string(),
            ca_bundle_hash(pem),
        )]),
    }
}

fn ca_bundle_hash(pem: &str) -> String {
    kopiur_api::naming::wide_hash(pem.trim())
}

/// Whether anything a connect depends on is known to have changed since `used`.
pub(crate) fn inputs_changed(
    used: Option<&ServerConnectInputs>,
    live: Option<&ServerConnectInputs>,
) -> bool {
    let (Some(used), Some(live)) = (used, live) else {
        return false;
    };
    let ServerConnectInputs {
        url,
        credential_version,
        ca_bundle_hash,
    } = used;
    differ(url.as_deref(), live.url.as_deref())
        || differ(
            credential_version.as_deref(),
            live.credential_version.as_deref(),
        )
        || differ(ca_bundle_hash.as_deref(), live.ca_bundle_hash.as_deref())
}

/// The least time between two connects that did not wait for their turn. A Secret is
/// compared by its `resourceVersion`, which also moves when something rewrites it with
/// the same content, and there is no telling the two apart without keeping a hash of the
/// password. So the first change is followed at once, and a stream of them at this pace.
pub(crate) const EARLY_CONNECT_INTERVAL: Duration = Duration::from_secs(120);

/// How much longer until a connect may start early again, or `None` when it may now.
/// `last` is `status.health.lastEarlyConnectAt`; one nobody can read holds nothing up.
fn early_connect_wait(last: Option<&str>, now: DateTime<Utc>) -> Option<Duration> {
    let last = parse_rfc3339_utc(last?)?;
    let age = now.signed_duration_since(last).to_std().unwrap_or_default();
    EARLY_CONNECT_INTERVAL
        .checked_sub(age)
        .filter(|left| !left.is_zero())
}

/// Whether a connect should not wait for its turn, and whether it may start yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EarlyConnect {
    /// A connect now would use something that was not tried yet. Never for direct storage.
    pub(crate) wanted: bool,
    /// How much longer the last early one holds the next ([`EARLY_CONNECT_INTERVAL`]).
    pub(crate) wait: Option<Duration>,
}

impl EarlyConnect {
    pub(crate) fn decide(
        health: Option<&RepositoryHealthStatus>,
        fresh: FreshConnect,
        live: Option<&ServerConnectInputs>,
        now: DateTime<Utc>,
    ) -> Self {
        let last_failed = health.and_then(|h| h.last_failed_connect.as_ref());
        // A person changes a URL, once, and everything else waits for it. The wait is for
        // Secrets that something rewrites all the time.
        let first_try_of_url = match fresh {
            FreshConnect::UrlAcknowledged => {
                let tried = last_failed.and_then(|l| l.url.as_deref());
                tried != live.and_then(|l| l.url.as_deref())
            }
            FreshConnect::NotNeeded | FreshConnect::PasswordChanged => false,
        };
        Self {
            wanted: match last_failed {
                // What it used was not enough; anything else is worth a try.
                Some(_) => inputs_changed(last_failed, live),
                None => fresh.needed(),
            },
            wait: early_connect_wait(health.and_then(|h| h.last_early_connect_at.as_deref()), now)
                .filter(|_| !first_try_of_url),
        }
    }
}

/// Something nobody recorded, or that is not there, is no difference: the launch itself
/// reports a missing Secret.
pub(super) fn differ(a: Option<&str>, b: Option<&str>) -> bool {
    matches!((a, b), (Some(a), Some(b)) if a != b)
}

/// Note in the status `patch` of a failed connect what it was tried with, so that the
/// same again waits and anything else does not. Nothing for direct storage.
///
/// Every field is written, the absent ones as `null`: a merge patch would otherwise keep
/// what an earlier attempt left there.
pub(crate) fn note_failed_attempt(
    patch: &mut serde_json::Value,
    attempt: Option<&ServerConnectInputs>,
) {
    let Some(ServerConnectInputs {
        url,
        credential_version,
        ca_bundle_hash,
    }) = attempt
    else {
        return;
    };
    patch["health"]["lastFailedConnect"] = serde_json::json!({
        "url": url,
        "credentialVersion": credential_version,
        "caBundleHash": ca_bundle_hash,
    });
}
