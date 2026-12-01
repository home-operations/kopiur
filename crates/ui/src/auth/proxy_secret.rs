//! Verifying that a request really arrived through the configured proxy.
//!
//! Identity headers are only trustworthy if nothing else can set them, and in a
//! cluster anything that can reach the Service can. The proxy therefore proves it
//! knows a shared secret, compared in constant time — a byte-by-byte `==` returns
//! early on the first mismatch and leaks the matched prefix length, which is
//! enough to recover the secret one byte at a time.

use constant_time_eq::constant_time_eq;
use http::header::HeaderMap;

use super::identity::AuthError;

/// Header the proxy presents the shared secret in.
///
/// Lowercase because [`HeaderMap`] lookups are case-insensitive over a lowercase
/// name and this constant doubles as the documented chart contract.
pub const PROXY_TOKEN_HEADER: &str = "x-kopiur-proxy-token";

/// Check the request's proxy shared secret against the configured one.
///
/// `expected` is `None` when the deployment has no shared secret — anonymous-only
/// mode, where there is no identity header to forge, or header mode with
/// `--acknowledge-no-proxy-secret`, where the operator took responsibility for
/// closing the hole some other way. Both are decided in
/// [`crate::config::UiArgs::resolve`]; this function only enforces what it was
/// given, and `None` is therefore `Ok`.
///
/// The comparison is constant-time in the *content* of the two values. It is not
/// constant-time in their *length*, which [`constant_time_eq`] short-circuits on:
/// a secret's length is not a secret worth defending, and the alternative (hashing
/// both sides first) buys nothing here.
pub fn verify_proxy_secret(headers: &HeaderMap, expected: Option<&[u8]>) -> Result<(), AuthError> {
    let Some(expected) = expected else {
        return Ok(());
    };
    let Some(presented) = headers.get(PROXY_TOKEN_HEADER) else {
        return Err(AuthError::ProxySecretMissing);
    };
    if constant_time_eq(presented.as_bytes(), expected) {
        Ok(())
    } else {
        Err(AuthError::ProxySecretMismatch)
    }
}

#[cfg(test)]
mod tests;
