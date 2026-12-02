//! `SnapshotPolicy.spec.hooks` (ADR §4.8): per-hook shape, including the
//! `httpRequest` header rules that mirror the `http` crate's parsers.

use crate::error::{ValidationError, ValidationResult};
use crate::snapshot_policy::{Hook, Hooks, HttpRequestHook};

/// Validate every hook in `spec.hooks`, accumulating one error per bad hook.
pub(super) fn validate_policy_hooks(h: &Hooks) -> Vec<ValidationError> {
    let mut errs = Vec::new();
    // Hooks (ADR §4.8): per-hook shape problems are caught at admission rather
    // than at the first backup run (where a quiesce hook failing on a typo would
    // abort the backup).
    for (list, hooks) in [
        ("beforeSnapshot", &h.before_snapshot),
        ("afterSnapshot", &h.after_snapshot),
    ] {
        for (i, hook) in hooks.iter().enumerate() {
            if let Err(e) = validate_hook(list, i, hook) {
                errs.push(e);
            }
        }
    }
    errs
}

/// Validate one hook entry — the controller executes these with the SAME parsers
/// (Go-style `timeout`, URL/method for `httpRequest`), so a value admitted here
/// can never fail to parse at run time. Exhaustive over [`Hook`].
fn validate_hook(list: &str, index: usize, hook: &Hook) -> ValidationResult {
    let field = |leaf: &str| format!("spec.hooks.{list}[{index}].{leaf}");
    let check_timeout = |leaf: &str, t: Option<&str>| -> ValidationResult {
        if let Some(t) = t
            && crate::duration::parse_go_duration(t).is_none()
        {
            return Err(ValidationError::InvalidFieldValue {
                field: field(leaf),
                reason: format!(
                    "{t:?} is not a valid duration. Fix: use a Go-style duration like 90s or 2m"
                ),
            });
        }
        Ok(())
    };
    match hook {
        Hook::WorkloadExec(h) => {
            if h.command.is_empty() {
                return Err(ValidationError::MissingRequiredField {
                    field: field("workloadExec.command"),
                });
            }
            check_timeout("workloadExec.timeout", h.timeout.as_deref())
        }
        Hook::RunJob(h) => check_timeout("runJob.timeout", h.timeout.as_deref()),
        Hook::HttpRequest(h) => {
            if !(h.url.starts_with("http://") || h.url.starts_with("https://")) {
                return Err(ValidationError::InvalidFieldValue {
                    field: field("httpRequest.url"),
                    reason: format!(
                        "{:?} must be an absolute http:// or https:// URL the controller can \
                         reach (e.g. http://notifier.tools.svc:8080/fire)",
                        h.url
                    ),
                });
            }
            if let Some(m) = &h.method {
                const METHODS: [&str; 7] =
                    ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];
                if !METHODS.contains(&m.to_ascii_uppercase().as_str()) {
                    return Err(ValidationError::InvalidFieldValue {
                        field: field("httpRequest.method"),
                        reason: format!(
                            "{m:?} is not an HTTP method; use one of GET, POST (default), PUT, \
                             PATCH, DELETE, HEAD, OPTIONS"
                        ),
                    });
                }
            }
            if let Some(e) = validate_http_hook_headers(h, list, index) {
                return Err(e);
            }
            check_timeout("httpRequest.timeout", h.timeout.as_deref())
        }
    }
}

/// Largest header name `http::HeaderName::from_bytes` will accept: `http` 1.4.2
/// rejects anything longer via its `MAX_HEADER_NAME_LEN = 65535` guard. Mirrored
/// EXACTLY here so a name admitted at the webhook can never fail to parse at run
/// time (the branch's "anything admitted never fails at runtime" guarantee).
const MAX_HEADER_NAME_LEN: usize = 65_535;

/// RFC 7230 token — exactly the character set `http::HeaderName` accepts. This
/// is the token check only; `http` ALSO caps the byte length at
/// [`MAX_HEADER_NAME_LEN`], enforced separately in [`header_name_error`].
fn is_valid_header_name(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|b| {
            matches!(b,
                b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9'
                | b'!' | b'#' | b'$' | b'%' | b'&' | b'\'' | b'*' | b'+'
                | b'-' | b'.' | b'^' | b'_' | b'`' | b'|' | b'~')
        })
}

/// Validate a single header name against everything `http::HeaderName` enforces
/// — the RFC 7230 token set AND the [`MAX_HEADER_NAME_LEN`] byte cap — returning
/// the first problem as a ready-to-return [`ValidationError`]. A length problem
/// is not a token problem, so each carries its own what/why/fix message. Split
/// out of [`validate_http_hook_headers`] to keep that function's branch count
/// (and cognitive complexity) unchanged.
fn header_name_error(name: &str, list: &str, i: usize, j: usize) -> Option<ValidationError> {
    if !is_valid_header_name(name) {
        return Some(ValidationError::InvalidFieldValue {
            field: format!("spec.hooks.{list}[{i}].httpRequest.headers[{j}].name"),
            reason: format!(
                "{name:?} is not a valid HTTP header name. Fix: use only letters, digits, and \
                 !#$%&'*+-.^_`|~ (no spaces)"
            ),
        });
    }
    if name.len() > MAX_HEADER_NAME_LEN {
        return Some(ValidationError::InvalidFieldValue {
            field: format!("spec.hooks.{list}[{i}].httpRequest.headers[{j}].name"),
            reason: format!(
                "header name is {} bytes; the maximum is {MAX_HEADER_NAME_LEN}",
                name.len()
            ),
        });
    }
    None
}

/// Field-content bytes `http::HeaderValue::from_str` accepts: HTAB, or any
/// byte >= 0x20 except DEL (0x7F). Blocks CR/LF header injection.
fn is_valid_header_value(value: &str) -> bool {
    value
        .bytes()
        .all(|b| b == b'\t' || (b >= 0x20 && b != 0x7f))
}

/// True when the URL's authority component carries `user[:pass]@` credentials.
fn url_has_userinfo(url: &str) -> bool {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    authority.contains('@')
}

/// Validate an `httpRequest` hook's headers so a value admitted here can never
/// fail `http::HeaderName`/`HeaderValue` parsing at run time. Extracted from
/// [`validate_hook`] to keep that match arm below the cognitive-complexity
/// ratchet. Returns the first problem found, matching the arm's early-return
/// style; the field paths mirror the CRD shape
/// (`spec.hooks.{list}[{i}].httpRequest.headers[{j}].{name|value}`).
fn validate_http_hook_headers(
    h: &HttpRequestHook,
    list: &str,
    i: usize,
) -> Option<ValidationError> {
    let mut seen: Vec<String> = Vec::new();
    for (j, header) in h.headers.iter().enumerate() {
        if let Some(e) = header_name_error(&header.name, list, i, j) {
            return Some(e);
        }
        if !is_valid_header_value(&header.value) {
            return Some(ValidationError::InvalidFieldValue {
                field: format!("spec.hooks.{list}[{i}].httpRequest.headers[{j}].value"),
                reason: "header values cannot contain control characters (including CR/LF). \
                         Fix: put multi-line data in `body`"
                    .into(),
            });
        }
        let lower = header.name.to_ascii_lowercase();
        if seen.contains(&lower) {
            return Some(ValidationError::InvalidFieldValue {
                field: format!("spec.hooks.{list}[{i}].httpRequest.headers[{j}].name"),
                reason: format!(
                    "duplicate header {:?}. Fix: set it once, with comma-separated values if \
                     needed",
                    header.name
                ),
            });
        }
        seen.push(lower);
    }
    if url_has_userinfo(&h.url)
        && h.headers
            .iter()
            .any(|hd| hd.name.eq_ignore_ascii_case("authorization"))
    {
        return Some(ValidationError::InvalidFieldValue {
            field: format!("spec.hooks.{list}[{i}].httpRequest.headers"),
            reason: "an Authorization header conflicts with credentials in the URL \
                     (user:pass@…). Fix: use one or the other"
                .into(),
        });
    }
    None
}
