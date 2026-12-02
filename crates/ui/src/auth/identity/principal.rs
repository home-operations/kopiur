//! Validating one principal: the reserved-name deny-list, the byte bound, and
//! reading a header value as text.

use http::header::{HeaderMap, HeaderName, HeaderValue};

use super::{AuthError, MAX_PRINCIPAL_BYTES, SYSTEM_AUTHENTICATED};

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

/// Read a single-valued header as a trimmed string, or `None` when it is absent
/// or blank.
///
/// Blank is treated as absent because a proxy that did not authenticate anyone
/// commonly forwards the header with an empty value, and "" is not an identity.
pub(super) fn header_str<'a>(
    headers: &'a HeaderMap,
    name: &HeaderName,
) -> Result<Option<&'a str>, AuthError> {
    match headers.get(name) {
        Some(value) => {
            let text = value_str(name.as_str(), value)?.trim();
            Ok((!text.is_empty()).then_some(text))
        }
        None => Ok(None),
    }
}

/// Decode a header value, refusing anything that is not ASCII text.
pub(super) fn value_str<'a>(header: &str, value: &'a HeaderValue) -> Result<&'a str, AuthError> {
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
pub(super) fn check_principal(header: &str, value: &str) -> Result<(), AuthError> {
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
pub(super) fn reject_forbidden(principal: &str) -> Result<(), AuthError> {
    if is_forbidden_principal(principal) {
        return Err(AuthError::ForbiddenPrincipal {
            principal: principal.to_string(),
            why: "system: names are reserved for Kubernetes",
        });
    }
    Ok(())
}
