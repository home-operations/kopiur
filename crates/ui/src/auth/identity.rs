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

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};

use base64::Engine as _;
use base64::alphabet;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};

use http::header::{HeaderMap, HeaderName, HeaderValue};

use kopiur_ui_model::identity::IdentitySource;

use crate::config::{AnonymousIdentity, AuthConfig, AuthMode, GroupsFormat};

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

/// Base64 decoders for [`GroupsFormat::Base64Json`]: standard first (what Envoy
/// emits), then URL-safe, each indifferent to padding — the encoding is the
/// proxy's choice, and being strict about `=` would refuse a correct list.
const BASE64_ENGINES: [GeneralPurpose; 2] = [
    GeneralPurpose::new(
        &alphabet::STANDARD,
        GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
    ),
    GeneralPurpose::new(
        &alphabet::URL_SAFE,
        GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
    ),
];

/// Set once the "your groups header looks base64-encoded" warning has been
/// logged, so a misconfigured proxy produces one actionable line, not one per
/// request.
static ENCODED_GROUPS_WARNED: AtomicBool = AtomicBool::new(false);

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

/// Everything that can go wrong establishing who a caller is.
///
/// Each variant maps to exactly one status code in [`crate::api::problem`], and
/// each message states what happened, why, and what to do — an operator reading a
/// 401 in the browser's network tab should not have to read this source.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AuthError {
    /// No identity was presented, and none is configured as a fallback.
    #[error(
        "no caller identity was presented{}. \
         Fix: open the UI through the authenticating proxy, or set KOPIUR_UI_ANONYMOUS_USER \
         with KOPIUR_UI_ANONYMOUS_FALLBACK=true to give such requests a fixed identity",
        .expected_header.as_ref().map(|h| format!(" in the {h} header")).unwrap_or_default()
    )]
    NoIdentity {
        /// The header the proxy was expected to set, when header mode is active.
        expected_header: Option<String>,
    },

    /// A configured identity header carried something that cannot be a
    /// Kubernetes principal.
    #[error(
        "the {header} header is not a usable identity: {reason}. \
         Fix: correct what the authenticating proxy puts in {header}"
    )]
    InvalidHeaderValue {
        /// The header whose value was refused.
        header: String,
        /// What is wrong with it.
        reason: String,
    },

    /// A user or group the UI refuses to impersonate.
    #[error(
        "refusing to impersonate {principal:?}: {why}. \
         Fix: have the proxy send the caller's real user and groups, and bind kopiur-ui-user \
         to them"
    )]
    ForbiddenPrincipal {
        /// The offending user or group.
        principal: String,
        /// Why it is refused.
        why: &'static str,
    },

    /// The groups header's value is not in the configured [`GroupsFormat`].
    #[error(
        "the {header} header is not a {format} groups list: {reason}. \
         Fix: set ui.auth.groupsFormat (KOPIUR_UI_GROUPS_FORMAT) to the encoding your proxy \
         sends — delimited for oauth2-proxy, base64Json for Envoy Gateway claimToHeaders, json \
         for a plain JSON array"
    )]
    MalformedGroupsHeader {
        /// The groups header.
        header: String,
        /// The format it was read as.
        format: GroupsFormat,
        /// What is wrong with it.
        reason: String,
    },

    /// More groups than the UI will impersonate on one request.
    #[error(
        "the caller sent {count} groups; kopiur-ui accepts at most {max}. \
         Fix: send fewer groups from the proxy, or set KOPIUR_UI_ALLOWED_GROUPS to the groups \
         that grant kopiur access"
    )]
    TooManyGroups {
        /// How many groups were asserted.
        count: usize,
        /// The bound.
        max: usize,
    },

    /// Header mode is configured with a shared secret and the request had none.
    #[error(
        "the request carried no proxy shared secret. \
         Fix: have the proxy send the secret in X-Kopiur-Proxy-Token, matching \
         KOPIUR_UI_PROXY_SECRET_FILE"
    )]
    ProxySecretMissing,

    /// The process is running on the placeholder
    /// [`super::AuthState::unconfigured`] — nothing resolved a real
    /// configuration into it.
    ///
    /// A build bug, never a caller error, and deliberately not a fallback: the
    /// alternative to refusing is serving requests as *some* identity nobody
    /// chose.
    #[error(
        "kopiur-ui was started without wiring its authentication state, so it refuses every \
         request. \
         Fix: this is a kopiur-ui bug; report it at \
         https://github.com/home-operations/kopiur/issues"
    )]
    NotWired,

    /// The presented shared secret is not the configured one.
    #[error(
        "the proxy shared secret in X-Kopiur-Proxy-Token is wrong. \
         Fix: give the proxy and kopiur-ui the same Secret, and restart both after rotating it"
    )]
    ProxySecretMismatch,
}

/// Whether a principal is one kopiur-ui refuses to impersonate.
///
/// Everything in the `system:` namespace is reserved for Kubernetes' own
/// principals and is a privilege escalation to assert — `system:masters` bypasses
/// RBAC entirely, and the rest name components rather than people. The single
/// exception is [`SYSTEM_AUTHENTICATED`], which every authenticated request
/// already carries and which many bindings target.
///
/// Deliberately case-sensitive: Kubernetes principals are, so `System:masters`
/// is a different (and unprivileged) subject than `system:masters` — treating
/// them alike would refuse a legitimate name without protecting anything.
pub fn is_forbidden_principal(principal: &str) -> bool {
    principal.starts_with("system:") && principal != SYSTEM_AUTHENTICATED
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

/// Collect the groups from *every* occurrence of the groups header.
///
/// A proxy is free to send one header with a list, several headers with one
/// list each, or any mixture; all of them mean the same thing and all are read.
/// Whatever the [`GroupsFormat`], every decoded group then passes the same
/// checks, so an encoded format can never smuggle in what a delimited one
/// could not.
fn asserted_groups(
    headers: &HeaderMap,
    cfg: &AuthConfig,
    header: &HeaderName,
) -> Result<Vec<String>, AuthError> {
    let mut groups = Vec::new();
    for value in headers.get_all(header) {
        let raw = value_str(header.as_str(), value)?.trim();
        for group in decode_groups(raw, cfg, header)? {
            let group = group.trim();
            if group.is_empty() {
                continue;
            }
            // Bound the *raw* count as we go, not only the deduped set at the
            // end: a proxy sending a hundred thousand repeats of one group would
            // otherwise be validated and allocated in full before the check that
            // was supposed to stop it.
            check_group_bound(&groups)?;
            check_principal(header.as_str(), group)?;
            reject_forbidden(group)?;
            groups.push(group.to_string());
        }
    }
    Ok(groups)
}

/// Turn one groups-header value into its list of (unchecked) groups, per the
/// configured [`GroupsFormat`].
///
/// The delimited path borrows from the header: only groups that pass the checks
/// in [`asserted_groups`] are copied, so a flood of repeats is refused at the
/// group bound without allocating each one first. The encoded paths must own
/// their decoded strings, and are bounded instead by
/// [`MAX_GROUPS_HEADER_BYTES`] before they decode anything.
fn decode_groups<'a>(
    raw: &'a str,
    cfg: &AuthConfig,
    header: &HeaderName,
) -> Result<Vec<Cow<'a, str>>, AuthError> {
    let malformed = |reason: String| AuthError::MalformedGroupsHeader {
        header: header.as_str().to_string(),
        format: cfg.groups_format,
        reason,
    };
    match cfg.groups_format {
        GroupsFormat::Delimited => {
            let groups = split_groups(raw, &cfg.groups_separator);
            warn_if_encoded(header, &groups);
            Ok(groups.into_iter().map(Cow::Borrowed).collect())
        }
        GroupsFormat::Json => {
            check_encoded_len(raw).map_err(malformed)?;
            owned(parse_json_groups(raw.as_bytes())).map_err(malformed)
        }
        GroupsFormat::Base64Json => {
            check_encoded_len(raw).map_err(malformed)?;
            let bytes = decode_base64(raw).ok_or_else(|| {
                malformed("the value is not base64 (standard or URL-safe)".to_string())
            })?;
            owned(parse_json_groups(&bytes)).map_err(malformed)
        }
    }
}

/// Lift decoded (owned) groups into the borrowed-or-owned shape the delimited
/// path shares.
fn owned<'a>(groups: Result<Vec<String>, String>) -> Result<Vec<Cow<'a, str>>, String> {
    groups.map(|gs| gs.into_iter().map(Cow::Owned).collect())
}

/// Refuse an encoded groups value before decoding it if it is implausibly big.
fn check_encoded_len(raw: &str) -> Result<(), String> {
    if raw.len() > MAX_GROUPS_HEADER_BYTES {
        return Err(format!(
            "{} bytes is longer than the {MAX_GROUPS_HEADER_BYTES}-byte limit",
            raw.len()
        ));
    }
    Ok(())
}

/// Decode base64 in either alphabet, padded or not.
fn decode_base64(raw: &str) -> Option<Vec<u8>> {
    BASE64_ENGINES
        .iter()
        .find_map(|engine| engine.decode(raw).ok())
}

/// Parse a JSON array of strings. Anything else — an object, a bare string, an
/// array holding a number — is refused rather than coerced.
fn parse_json_groups(bytes: &[u8]) -> Result<Vec<String>, String> {
    serde_json::from_slice::<Vec<String>>(bytes)
        .map_err(|e| format!("it is not a JSON array of strings ({e})"))
}

/// Whether a single delimited "group" is really Envoy's base64-encoded JSON
/// array — the signature of `groupsFormat` left at `delimited` behind Envoy
/// Gateway. `W` is base64 for a leading `[`, so the cheap prefix test keeps the
/// decode off every ordinary request.
pub(crate) fn looks_like_base64_json_array(group: &str) -> bool {
    group.starts_with('W')
        && decode_base64(group).is_some_and(|bytes| parse_json_groups(&bytes).is_ok())
}

/// Log, once per process, that the groups header looks base64-encoded while
/// the format is `delimited`. Behaviour is unchanged — the format is never
/// guessed — but the misconfiguration stops being silent: the only other
/// symptom is one long unreadable group that matches no RoleBinding.
fn warn_if_encoded(header: &HeaderName, groups: &[&str]) {
    if ENCODED_GROUPS_WARNED.load(Ordering::Relaxed) {
        return;
    }
    if groups
        .iter()
        .any(|g| looks_like_base64_json_array(g.trim()))
        && !ENCODED_GROUPS_WARNED.swap(true, Ordering::Relaxed)
    {
        tracing::warn!(
            header = header.as_str(),
            "the groups header looks like a base64-encoded JSON array (what Envoy Gateway's \
             claimToHeaders sends for a list claim), but it is being read as a delimited list, \
             so the whole value is treated as one group. Fix: set ui.auth.groupsFormat to \
             base64Json (KOPIUR_UI_GROUPS_FORMAT=base64Json)"
        );
    }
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

/// Bound the group count once the final set is known.
///
/// Checked on the emitted set rather than on the raw header, so a proxy that
/// repeats a group is not a 400 — what matters is how many `Impersonate-Group`
/// headers the identity turns into.
fn check_group_bound(groups: &[String]) -> Result<(), AuthError> {
    if groups.len() > MAX_GROUPS {
        return Err(AuthError::TooManyGroups {
            count: groups.len(),
            max: MAX_GROUPS,
        });
    }
    Ok(())
}

/// Split one groups-header value on the configured separator, trimming and
/// dropping empties.
///
/// An empty separator means "the whole value is one group": splitting on an empty
/// pattern would otherwise explode the value into single characters.
fn split_groups<'a>(value: &'a str, separator: &str) -> Vec<&'a str> {
    let parts: Vec<&str> = if separator.is_empty() {
        vec![value]
    } else {
        value.split(separator).collect()
    };
    parts
        .into_iter()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect()
}

/// Read a single-valued header as a trimmed string, or `None` when it is absent
/// or blank.
///
/// Blank is treated as absent because a proxy that did not authenticate anyone
/// commonly forwards the header with an empty value, and "" is not an identity.
fn header_str<'a>(headers: &'a HeaderMap, name: &HeaderName) -> Result<Option<&'a str>, AuthError> {
    match headers.get(name) {
        Some(value) => {
            let text = value_str(name.as_str(), value)?.trim();
            Ok((!text.is_empty()).then_some(text))
        }
        None => Ok(None),
    }
}

/// Decode a header value, refusing anything that is not ASCII text.
fn value_str<'a>(header: &str, value: &'a HeaderValue) -> Result<&'a str, AuthError> {
    value.to_str().map_err(|_| AuthError::InvalidHeaderValue {
        header: header.to_string(),
        reason: "the value is not valid ASCII text".to_string(),
    })
}

/// Validate one principal: printable ASCII, non-empty, within
/// [`MAX_PRINCIPAL_BYTES`].
///
/// Visible ASCII (`!` through `~`) plus the space, and nothing else. That
/// excludes CR, LF, NUL, tab and DEL — the bytes a header-smuggling attempt
/// needs. The space is allowed because directory groups like `Domain Users`
/// are ordinary and Kubernetes accepts them; callers trim first, so it is only
/// ever interior.
fn check_principal(header: &str, value: &str) -> Result<(), AuthError> {
    if value.is_empty() {
        return Err(AuthError::InvalidHeaderValue {
            header: header.to_string(),
            reason: "the value is empty".to_string(),
        });
    }
    if value.len() > MAX_PRINCIPAL_BYTES {
        return Err(AuthError::InvalidHeaderValue {
            header: header.to_string(),
            reason: format!(
                "{} bytes is longer than the {MAX_PRINCIPAL_BYTES}-byte limit",
                value.len()
            ),
        });
    }
    match value
        .bytes()
        .find(|&b| !(b.is_ascii_graphic() || b == b' '))
    {
        Some(bad) => Err(AuthError::InvalidHeaderValue {
            header: header.to_string(),
            reason: format!(
                "it contains the byte 0x{bad:02x}; only printable ASCII (space through ~) is \
                 allowed"
            ),
        }),
        None => Ok(()),
    }
}

/// Refuse a `system:` principal asserted by a proxy.
fn reject_forbidden(principal: &str) -> Result<(), AuthError> {
    if is_forbidden_principal(principal) {
        return Err(AuthError::ForbiddenPrincipal {
            principal: principal.to_string(),
            why: "system: names are reserved for Kubernetes",
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests;
