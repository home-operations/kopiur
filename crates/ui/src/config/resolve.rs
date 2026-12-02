//! [`UiArgs::resolve`]: raw flags to a [`UiConfig`], enforcing every
//! fail-closed rule from the module docs.

use super::parse::{csv, nonempty, parse_addr, parse_duration_or_default};
use super::{
    ADDR_ENV, AnonymousIdentity, AuthConfig, AuthMode, CLIENT_CACHE_TTL_ENV, CacheLimits,
    ConfigError, DEFAULT_ADDR, DEFAULT_CLIENT_CACHE_TTL, DEFAULT_DOWNLOAD_CHUNK_TIMEOUT,
    DEFAULT_GROUPS_SEPARATOR, DEFAULT_OPS_ADDR, DEFAULT_SAR_TTL, DEFAULT_SESSION_READY_TIMEOUT,
    DEFAULT_SESSION_TTL, DOWNLOAD_CHUNK_TIMEOUT_ENV, OPS_ADDR_ENV, SAR_TTL_ENV,
    SESSION_READY_TIMEOUT_ENV, SESSION_TTL_ENV, SessionLimits, TlsPaths, UiArgs, UiConfig,
};
use http::header::HeaderName;
use std::collections::BTreeSet;
use std::path::PathBuf;

/// Header names that can never be identity inputs. `impersonate-` is matched as
/// a PREFIX (`Impersonate-User`, `-Group`, `-Extra-*`, `-Uid`) — those are the
/// headers kopiur-ui writes to the apiserver, so honoring an inbound one would
/// let a caller choose their own impersonation.
pub(super) const RESERVED_HEADER_PREFIXES: &[&str] = &["impersonate-"];

/// Header names that can never be identity inputs, matched exactly. Both are
/// credentials a browser attaches on its own.
pub(super) const RESERVED_HEADER_NAMES: &[&str] = &["authorization", "cookie"];

/// The one `system:` identity an anonymous mode may use: every authenticated
/// request already carries it, so it grants nothing on its own.
pub(super) const ALLOWED_SYSTEM_IDENTITY: &str = "system:authenticated";

/// Kubernetes' built-in super-user group, which bypasses RBAC entirely.
pub(super) const SYSTEM_MASTERS: &str = "system:masters";

impl UiArgs {
    /// Whether the debug-only `--dev-allow-system-groups` hatch is open.
    ///
    /// A release build has no such flag, so this is a compile-time `false` there
    /// and the branch it guards folds away — the escape hatch cannot exist in a
    /// shipped image even as dead code.
    #[cfg(debug_assertions)]
    fn system_anonymous_allowed(&self) -> bool {
        self.dev_allow_system_groups
    }

    /// Release builds have no escape hatch. See the debug-build twin above.
    #[cfg(not(debug_assertions))]
    fn system_anonymous_allowed(&self) -> bool {
        false
    }

    /// Turn the raw flag/env surface into a validated [`UiConfig`], or explain
    /// why it cannot be one.
    ///
    /// With several mistakes present, the first one reported is the one this
    /// order picks, so the order is part of the diagnostics. It is, exactly as
    /// the body runs it:
    ///
    /// 1. Bind addresses → [`ConfigError::InvalidAddr`].
    /// 2. Durations and the allowed-group list → [`ConfigError::InvalidDuration`],
    ///    [`ConfigError::InvalidAllowedGroups`].
    /// 3. The anonymous identity's deny-list →
    ///    [`ConfigError::ForbiddenAnonymousGroup`]. Ahead of the header names
    ///    because it is checked for *any* configured anonymous identity, whether
    ///    or not a header mode ends up using it — see the body.
    /// 4. Header names → [`ConfigError::InvalidHeaderName`],
    ///    [`ConfigError::ReservedHeaderName`].
    /// 5. [`ConfigError::AnonymousWithoutUser`] — a fallback with nothing to fall
    ///    back to. Ahead of `NoIdentitySource` because it names something the
    ///    operator actually typed, rather than reporting the general absence it
    ///    causes.
    /// 6. Mode selection → [`ConfigError::NoIdentitySource`].
    /// 7. The proxy secret → [`ConfigError::ProxySecretUnreadable`],
    ///    [`ConfigError::ProxySecretRequired`]. Last because it only applies once
    ///    header mode has been established in step 6.
    pub fn resolve(self) -> Result<UiConfig, ConfigError> {
        let addr = parse_addr(ADDR_ENV, &self.addr, DEFAULT_ADDR)?;
        let ops_addr = parse_addr(OPS_ADDR_ENV, &self.ops_addr, DEFAULT_OPS_ADDR)?;

        let session = SessionLimits {
            ttl: parse_duration_or_default(
                SESSION_TTL_ENV,
                &self.session_ttl,
                DEFAULT_SESSION_TTL,
            )?,
            ready_timeout: parse_duration_or_default(
                SESSION_READY_TIMEOUT_ENV,
                &self.session_ready_timeout,
                DEFAULT_SESSION_READY_TIMEOUT,
            )?,
            max_starts: self.max_session_starts,
            max_exec_per_identity: self.max_exec_per_identity,
            max_exec_global: self.max_exec_global,
        };
        let client_cache = CacheLimits {
            size: self.client_cache_size,
            ttl: parse_duration_or_default(
                CLIENT_CACHE_TTL_ENV,
                &self.client_cache_ttl,
                DEFAULT_CLIENT_CACHE_TTL,
            )?,
        };
        let sar_ttl = parse_duration_or_default(SAR_TTL_ENV, &self.sar_ttl, DEFAULT_SAR_TTL)?;

        // An empty value is "unset" as everywhere else, but a non-empty value
        // that parses to no groups (`","`, `" , "`) is a typo, and both readings
        // of it are wrong: "allow nothing" locks every caller out, "unset" quietly
        // widens impersonation to every group the proxy asserts. Refuse instead.
        // Read the debug-only dev hatch BEFORE any field is moved out of `self`.
        let system_anonymous_allowed = self.system_anonymous_allowed();
        let allowed_groups = match nonempty(self.allowed_groups) {
            Some(raw) => {
                let groups: BTreeSet<String> = csv(Some(&raw)).into_iter().collect();
                if groups.is_empty() {
                    return Err(ConfigError::InvalidAllowedGroups { value: raw });
                }
                Some(groups)
            }
            None => None,
        };

        // The anonymous identity is validated whenever one is configured at all,
        // even in header mode where it may never be used: a `system:` identity
        // sitting in the environment is a misconfiguration waiting for someone to
        // flip KOPIUR_UI_ANONYMOUS_FALLBACK on, and finding it then is too late.
        let anonymous_user = nonempty(self.anonymous_user);
        let anonymous_groups = csv(self.anonymous_groups.as_deref());
        if system_anonymous_allowed {
            tracing::warn!(
                "--dev-allow-system-groups is set: the anonymous identity may be a system: \
                 principal; debug builds only, never use it on a real cluster"
            );
        } else {
            if let Some(user) = &anonymous_user {
                reject_system_identity(user)?;
            }
            for group in &anonymous_groups {
                reject_system_identity(group)?;
            }
        }
        let anonymous = anonymous_user.map(|user| AnonymousIdentity {
            user,
            groups: anonymous_groups,
        });

        let user_header = header_name(nonempty(self.user_header))?;
        let groups_header = header_name(nonempty(self.groups_header))?;
        let email_header = header_name(nonempty(self.email_header))?;

        // A fallback with nothing to fall back to is a direct contradiction of
        // what the operator typed, so it is reported ahead of the more general
        // "nothing is configured" error.
        if self.anonymous_fallback && anonymous.is_none() {
            return Err(ConfigError::AnonymousWithoutUser);
        }

        let (mode, proxy_secret) = match (user_header, anonymous) {
            (Some(user), anonymous) => {
                let mode = AuthMode::Headers {
                    user,
                    groups: groups_header,
                    anonymous_fallback: self.anonymous_fallback.then_some(anonymous).flatten(),
                };
                (
                    mode,
                    resolve_proxy_secret(
                        nonempty(self.proxy_secret_file),
                        self.acknowledge_no_proxy_secret,
                    )?,
                )
            }
            // No identity header means nothing can forge one, so anonymous-only
            // mode needs no proxy secret: there is no trust boundary to protect.
            (None, Some(anonymous)) => (AuthMode::AnonymousOnly(anonymous), None),
            (None, None) => return Err(ConfigError::NoIdentitySource),
        };

        let groups_separator = if self.groups_separator.is_empty() {
            DEFAULT_GROUPS_SEPARATOR.to_string()
        } else {
            self.groups_separator
        };

        let tls = match (nonempty(self.tls_cert), nonempty(self.tls_key)) {
            (Some(cert), Some(key)) => Some(TlsPaths {
                cert: PathBuf::from(cert),
                key: PathBuf::from(key),
            }),
            // Half a keypair is a typo, not a request for TLS. Serving plain HTTP
            // is the documented default, and the startup log says which is in use.
            _ => None,
        };

        Ok(UiConfig {
            addr,
            ops_addr,
            auth: AuthConfig {
                mode,
                groups_separator,
                groups_format: self.groups_format,
                email_header,
                extra_keys: csv(self.impersonate_extra_keys.as_deref()),
                allowed_groups,
                proxy_secret,
            },
            operator_namespace: nonempty(self.operator_namespace),
            mover_image: nonempty(self.mover_image),
            mover_image_pull_secrets: kopiur_ops::browse::session::parse_image_pull_secret_names(
                self.mover_image_pull_secrets.as_deref().unwrap_or_default(),
            ),
            cache_enabled: self.cache,
            session,
            download_max_bytes: self.max_download_bytes,
            download_chunk_timeout: parse_duration_or_default(
                DOWNLOAD_CHUNK_TIMEOUT_ENV,
                &self.download_chunk_timeout,
                DEFAULT_DOWNLOAD_CHUNK_TIMEOUT,
            )?,
            manifest_max_bytes: self.max_manifest_bytes,
            snapshot_list_cap: self.snapshot_list_cap,
            client_cache,
            sar_ttl,
            sar_cache_size: self.sar_cache_size,
            tls,
            cors_origins: csv(self.cors_origins.as_deref()),
        })
    }
}

/// Parse a configured header name, rejecting the ones the UI reserves.
///
/// The reserved check covers every identity header, not just the user header:
/// `Impersonate-*` is what kopiur-ui writes to the apiserver (so honoring an
/// inbound one would let a caller pick their own impersonation), and
/// `Authorization`/`Cookie` are credentials the browser attaches by itself — none
/// of which becomes safe just because it was configured as the *groups* header.
pub(super) fn header_name(value: Option<String>) -> Result<Option<HeaderName>, ConfigError> {
    let Some(raw) = value else {
        return Ok(None);
    };
    let parsed =
        HeaderName::try_from(raw.as_str()).map_err(|source| ConfigError::InvalidHeaderName {
            header: raw.clone(),
            source,
        })?;
    // `HeaderName` is always lowercase, so this comparison is case-insensitive
    // over whatever the operator typed.
    let lower = parsed.as_str();
    if RESERVED_HEADER_NAMES.contains(&lower)
        || RESERVED_HEADER_PREFIXES
            .iter()
            .any(|p| lower.starts_with(p))
    {
        return Err(ConfigError::ReservedHeaderName {
            header: lower.to_string(),
        });
    }
    Ok(Some(parsed))
}

/// Refuse a `system:` user or group in an anonymous identity.
///
/// `system:authenticated` is the one exception: every authenticated request
/// already carries it, so impersonating it grants nothing on its own.
pub(super) fn reject_system_identity(value: &str) -> Result<(), ConfigError> {
    let forbidden = value == SYSTEM_MASTERS
        || (value.starts_with("system:") && value != ALLOWED_SYSTEM_IDENTITY);
    if forbidden {
        return Err(ConfigError::ForbiddenAnonymousGroup {
            group: value.to_string(),
        });
    }
    Ok(())
}

/// Read the proxy shared secret, or establish that running without one was
/// deliberate.
///
/// A file that is empty or all whitespace counts as NO secret, not as an empty
/// one: an empty expected value would authenticate any caller that sends an empty
/// `X-Kopiur-Proxy-Token`, which is strictly worse than having no check at all.
/// Surrounding whitespace is trimmed because a Secret written with `echo` carries
/// a trailing newline the proxy will not send.
pub(super) fn resolve_proxy_secret(
    path: Option<String>,
    acknowledged: bool,
) -> Result<Option<Vec<u8>>, ConfigError> {
    if let Some(path) = path {
        let path = PathBuf::from(path);
        let raw = std::fs::read_to_string(&path)
            .map_err(|source| ConfigError::ProxySecretUnreadable { path, source })?;
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Ok(Some(trimmed.as_bytes().to_vec()));
        }
    }
    if acknowledged {
        return Ok(None);
    }
    Err(ConfigError::ProxySecretRequired)
}
