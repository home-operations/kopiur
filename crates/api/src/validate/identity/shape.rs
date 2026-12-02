//! The shape of identity components, cluster names, and source paths (kopia's
//! `username@hostname:path` contract).

use crate::error::{IdentityError, ValidationResult};

/// Generous byte cap for a single identity component. kopia imposes none; this only
/// bounds adversarial input (a hostname mirrors DNS's 253 here).
pub(crate) const IDENTITY_MAX_LEN: usize = 253;

/// The shape problem (if any) with a kopia identity `username`/`hostname` component.
/// kopia (`snapshot.ParseSourceInfo`) splits a source on the **first** `@` and
/// **first** `:` with no escaping, so an embedded delimiter silently reparses the
/// identity into a *different* one; whitespace and ASCII control characters survive
/// verbatim but make the identity un-typeable/un-findable on a later
/// `snapshot list --source`. This is the minimal shape rule — NOT a character class;
/// dots, dashes, slashes and unicode letters all pass.
fn identity_char_problem(value: &str) -> Option<String> {
    if value.is_empty() {
        return Some("must not be empty".to_string());
    }
    if value.len() > IDENTITY_MAX_LEN {
        return Some(format!(
            "is {} bytes; the maximum is {IDENTITY_MAX_LEN}",
            value.len()
        ));
    }
    if value.contains('@') {
        return Some("must not contain '@' (kopia's username/hostname delimiter)".to_string());
    }
    if value.contains(':') {
        return Some("must not contain ':' (kopia's hostname/path delimiter)".to_string());
    }
    if let Some(c) = value.chars().find(|c| c.is_ascii_whitespace()) {
        return Some(format!("must not contain whitespace (found {c:?})"));
    }
    if let Some(c) = value.chars().find(|c| c.is_ascii_control()) {
        return Some(format!("must not contain control characters (found {c:?})"));
    }
    None
}

/// Validate a resolved kopia identity component (`username`/`hostname`). Shape-only
/// (see [`identity_char_problem`]); `field` names the surface for the message. Called
/// both from the static admission validator (on explicit overrides) and from
/// [`crate::resolve_identity`] (on the fully-resolved value, covering CEL results and
/// defaults), so a bad identity can never be pinned.
pub fn validate_identity_component(field: &str, value: &str) -> ValidationResult {
    match identity_char_problem(value) {
        None => Ok(()),
        Some(reason) => Err(IdentityError::IdentityComponentInvalid {
            field: field.to_string(),
            value: value.to_string(),
            reason,
        }
        .into()),
    }
}

/// Maximum length of `Repository`/`ClusterRepository` `identityDefaults.cluster`.
/// A cluster identity is a short, human-chosen suffix appended onto a namespace
/// name — not free text — so this is generous headroom well under DNS's 253-byte
/// label ceiling, not a real constraint in practice.
pub const CLUSTER_NAME_MAX_LEN: usize = 32;

/// Validate a `Repository`/`ClusterRepository` `identityDefaults.cluster`: an RFC 1123 label
/// (`^[a-z0-9]([a-z0-9-]*[a-z0-9])?$`), 1..=[`CLUSTER_NAME_MAX_LEN`] characters,
/// with dots called out explicitly as forbidden even though a well-formed RFC
/// 1123 label never contains one anyway — the message needs to explain *why* to
/// whoever hits it: `cluster` is concatenated onto a namespace as
/// `<namespace>.<cluster>` for the default hostname (see
/// [`crate::identity::resolve_identity`]), and [`crate::identity::classify_hostname`]
/// splits that hostname back apart at the FIRST `.`, so a dot anywhere in
/// `cluster` would make that split ambiguous.
pub fn validate_cluster_name(value: &str) -> ValidationResult {
    if value.is_empty() {
        return Err(IdentityError::ClusterNameInvalid {
            value: value.to_string(),
            reason: "must not be empty".to_string(),
        }
        .into());
    }
    if value.len() > CLUSTER_NAME_MAX_LEN {
        return Err(IdentityError::ClusterNameInvalid {
            value: value.to_string(),
            reason: format!(
                "is {} characters; the maximum is {CLUSTER_NAME_MAX_LEN}",
                value.len()
            ),
        }
        .into());
    }
    if value.contains('.') {
        return Err(IdentityError::ClusterNameInvalid {
            value: value.to_string(),
            reason: "must not contain '.' — the first '.' in a hostname is the \
                     namespace/cluster delimiter"
                .to_string(),
        }
        .into());
    }
    let is_rfc1123_label = value
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .as_bytes()
            .last()
            .is_some_and(u8::is_ascii_alphanumeric);
    if !is_rfc1123_label {
        return Err(IdentityError::ClusterNameInvalid {
            value: value.to_string(),
            reason: "must be a lowercase RFC 1123 label: lowercase alphanumeric \
                     characters or '-', starting and ending with an alphanumeric \
                     character"
                .to_string(),
        }
        .into());
    }
    Ok(())
}

/// Validate a kopia identity `sourcePath` (the part after the first `:`). Lenient:
/// spaces and `:` are allowed (only the first `:` is kopia's delimiter, and the rest
/// is the path verbatim), but the path must be non-empty and free of newlines / ASCII
/// control characters.
pub fn validate_source_path(field: &str, value: &str) -> ValidationResult {
    let reason = if value.is_empty() {
        Some("must not be empty when set".to_string())
    } else {
        value
            .chars()
            .find(|c| c.is_ascii_control())
            .map(|c| format!("must not contain control characters (found {c:?})"))
    };
    match reason {
        None => Ok(()),
        Some(reason) => Err(IdentityError::IdentitySourcePathInvalid {
            field: field.to_string(),
            value: value.to_string(),
            reason,
        }
        .into()),
    }
}

// --- Fork-on-edit guard (re-identifying a policy with history orphans snapshots) ---
