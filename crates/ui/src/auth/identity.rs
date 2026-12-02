//! Who a request runs as.
//!
//! [`Identity`] is the one value the whole backend keys on: it decides which
//! `Impersonate-*` headers go to the apiserver, which entry of the impersonating
//! client cache is used, which `SubjectAccessReview` answers apply, and which
//! per-identity exec semaphore a browse request takes. It is derived from the
//! trusted proxy headers (or the configured anonymous identity) and is never
//! influenced by an inbound `Impersonate-*` header — those are stripped.
//!
//! [`extract_identity`] is a pure function of the headers and the resolved
//! [`AuthConfig`], on purpose: the entire identity table — including every way a
//! caller might try to escalate — is a unit test with no cluster and no server in
//! it.

use std::collections::BTreeMap;

use http::header::{HeaderMap, HeaderName};
use kopiur_ui_model::identity::IdentitySource;

use crate::config::{AnonymousIdentity, AuthConfig, AuthMode};

mod error;
mod groups;
mod principal;

pub use error::AuthError;
use groups::{asserted_groups, check_group_bound};
pub use principal::is_forbidden_principal;
use principal::{check_principal, header_str, reject_forbidden};

/// The group every authenticated caller carries, and the one `system:` principal
/// that is not forbidden. Kubernetes adds it to every authenticated request and
/// RBAC bindings routinely target it, so an impersonated identity without it is
/// not the subject the apiserver would otherwise have seen.
pub const SYSTEM_AUTHENTICATED: &str = "system:authenticated";

/// The one `userextras` key kopiur-ui can source today: the address from the
/// configured email header. Emitted only when `extra_keys` names it, because the
/// UI's ClusterRole enumerates exactly those keys and the apiserver refuses an
/// `Impersonate-Extra-<key>` it does not grant.
pub const EMAIL_EXTRA_KEY: &str = "email";

/// Largest accepted length, in bytes, of a single principal (the username, one
/// group, or the email). Kubernetes imposes no such limit; this one exists so a
/// proxy bug cannot turn one request into a megabyte of impersonation headers.
pub const MAX_PRINCIPAL_BYTES: usize = 512;

/// Largest number of groups a single identity may assert.
///
/// Every group becomes one `Impersonate-Group` header on every apiserver call the
/// request makes, so the bound is on the outbound request as much as on the
/// identity.
pub const MAX_GROUPS: usize = 64;

/// Largest accepted groups-header value, in bytes, for the encoded formats.
///
/// Checked before decoding so a hostile value is refused before it is
/// allocated twice. Generous: [`MAX_GROUPS`] principals of
/// [`MAX_PRINCIPAL_BYTES`] each, doubled for JSON quoting and base64's 4/3.
pub const MAX_GROUPS_HEADER_BYTES: usize = MAX_GROUPS * MAX_PRINCIPAL_BYTES * 2;

/// The authenticated caller, as kopiur-ui will assert them to the apiserver.
///
/// `Eq` + `Hash` are load-bearing, not conveniences: the impersonating client
/// cache and the `SubjectAccessReview` cache are both keyed by the whole
/// identity, so two callers who differ in *any* field — one extra group, a
/// different `userextras` value — must never share a cached client or a cached
/// authorization decision. `BTreeMap` (not `HashMap`) for `extra` so that key
/// order is deterministic wherever the identity is rendered or hashed.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Identity {
    /// Username to impersonate (`Impersonate-User`).
    pub user: String,
    /// Groups to impersonate (`Impersonate-Group`, repeated).
    pub groups: Vec<String>,
    /// Groups the proxy asserted that `KOPIUR_UI_ALLOWED_GROUPS` removed,
    /// sorted. Never impersonated; reported on `/me` so a caller can see why a
    /// group they expected is missing instead of guessing.
    pub dropped_groups: Vec<String>,
    /// Email address the proxy supplied, when it did. Display only: never
    /// impersonated, never used for authorization.
    pub email: Option<String>,
    /// `userextras` entries to impersonate (`Impersonate-Extra-<key>`),
    /// restricted to the keys named by `KOPIUR_UI_IMPERSONATE_EXTRA_KEYS` — the
    /// same keys the UI's ClusterRole enumerates.
    pub extra: BTreeMap<String, Vec<String>>,
    /// Whether the proxy asserted this identity or it is the configured
    /// anonymous one. Reported on `kopiur_ui_requests_total{identity_source}` so
    /// a fallback to anonymous is visible rather than silent.
    pub source: IdentitySource,
}

/// Resolve the caller's identity from the request headers.
///
/// Two rules here are the security of the whole crate:
///
/// * **Inbound `Impersonate-*` headers are never read.** The identity comes from
///   the configured header names or from the configured anonymous identity, full
///   stop; [`super::impersonate`] then strips any inbound `Impersonate-*` before
///   inserting its own.
/// * **`system:` principals are refused** ([`is_forbidden_principal`]) on
///   everything a proxy asserts. The anonymous identity is *not* re-checked here,
///   because it is validated at startup instead
///   (`reject_system_identity` in [`crate::config`]) — which is exactly what lets
///   the debug-only `--dev-allow-system-groups` escape hatch exist without ever
///   loosening the header path a caller can reach.
pub fn extract_identity(headers: &HeaderMap, cfg: &AuthConfig) -> Result<Identity, AuthError> {
    match &cfg.mode {
        AuthMode::AnonymousOnly(anonymous) => anonymous_identity(anonymous, cfg),
        AuthMode::Headers {
            user,
            groups,
            anonymous_fallback,
        } => match header_str(headers, user)? {
            Some(name) => header_identity(headers, cfg, user, name, groups.as_ref()),
            None => match anonymous_fallback {
                Some(anonymous) => anonymous_identity(anonymous, cfg),
                None => Err(AuthError::NoIdentity {
                    expected_header: Some(user.as_str().to_string()),
                }),
            },
        },
    }
}

/// Build the identity a proxy asserted in the configured headers.
fn header_identity(
    headers: &HeaderMap,
    cfg: &AuthConfig,
    user_header: &HeaderName,
    user: &str,
    groups_header: Option<&HeaderName>,
) -> Result<Identity, AuthError> {
    check_principal(user_header.as_str(), user)?;
    reject_forbidden(user)?;

    let groups = match groups_header {
        Some(header) => asserted_groups(headers, cfg, header)?,
        None => Vec::new(),
    };

    let email = match &cfg.email_header {
        Some(header) => match header_str(headers, header)? {
            Some(value) => {
                check_principal(header.as_str(), value)?;
                Some(value.to_string())
            }
            None => None,
        },
        None => None,
    };

    finish(
        user.to_string(),
        groups,
        email,
        IdentitySource::TrustedHeaders,
        cfg,
    )
}

/// Build the identity from the operator-chosen anonymous configuration.
///
/// Its principals are not re-validated against the `system:` deny-list: they came
/// from `KOPIUR_UI_ANONYMOUS_*` and were checked — or, in a debug build with
/// `--dev-allow-system-groups`, deliberately waved through — when the config
/// resolved. Nothing a caller sends reaches this path.
fn anonymous_identity(
    anonymous: &AnonymousIdentity,
    cfg: &AuthConfig,
) -> Result<Identity, AuthError> {
    finish(
        anonymous.user.clone(),
        anonymous.groups.clone(),
        None,
        IdentitySource::Anonymous,
        cfg,
    )
}

/// Apply the parts of the pipeline every identity shares: the optional group
/// allowlist, `system:authenticated`, canonical ordering, the group bound, and
/// the `userextras` projection.
fn finish(
    user: String,
    mut groups: Vec<String>,
    email: Option<String>,
    source: IdentitySource,
    cfg: &AuthConfig,
) -> Result<Identity, AuthError> {
    let mut dropped_groups = Vec::new();
    if let Some(allowed) = &cfg.allowed_groups {
        let (kept, dropped): (Vec<String>, Vec<String>) =
            groups.into_iter().partition(|g| allowed.contains(g));
        groups = kept;
        dropped_groups = dropped;
        dropped_groups.sort_unstable();
        dropped_groups.dedup();
        if !dropped_groups.is_empty() {
            tracing::debug!(
                user = %user,
                dropped = ?dropped_groups,
                "groups not in KOPIUR_UI_ALLOWED_GROUPS were not impersonated"
            );
        }
    }
    // Appended after the allowlist and never filtered by it: a caller whose every
    // group was filtered out is still an authenticated caller, and dropping this
    // would silently change which RoleBindings apply to them.
    if !groups.iter().any(|g| g == SYSTEM_AUTHENTICATED) {
        groups.push(SYSTEM_AUTHENTICATED.to_string());
    }
    // Canonical order, so two callers who differ only in the order their proxy
    // listed their groups share one cache entry and one set of outbound headers.
    groups.sort_unstable();
    groups.dedup();
    check_group_bound(&groups)?;

    let mut extra = BTreeMap::new();
    if let Some(address) = &email
        && cfg.extra_keys.iter().any(|k| k == EMAIL_EXTRA_KEY)
    {
        extra.insert(EMAIL_EXTRA_KEY.to_string(), vec![address.clone()]);
    }

    Ok(Identity {
        user,
        groups,
        dropped_groups,
        email,
        extra,
        source,
    })
}

#[cfg(test)]
mod tests;
