//! Reading the asserted groups out of the groups header in each configured
//! encoding — delimited, JSON, or base64-encoded JSON — under the size bounds.

use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, Ordering};

use base64::Engine as _;
use base64::alphabet;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};

use http::header::{HeaderMap, HeaderName};

use crate::config::{AuthConfig, GroupsFormat};

use super::principal::{check_principal, reject_forbidden, value_str};
use super::{AuthError, MAX_GROUPS, MAX_GROUPS_HEADER_BYTES};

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

/// Collect the groups from *every* occurrence of the groups header.
///
/// A proxy is free to send one header with a list, several headers with one
/// list each, or any mixture; all of them mean the same thing and all are read.
/// Whatever the [`GroupsFormat`], every decoded group then passes the same
/// checks, so an encoded format can never smuggle in what a delimited one
/// could not.
pub(super) fn asserted_groups(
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

/// Bound the group count once the final set is known.
///
/// Checked on the emitted set rather than on the raw header, so a proxy that
/// repeats a group is not a 400 — what matters is how many `Impersonate-Group`
/// headers the identity turns into.
pub(super) fn check_group_bound(groups: &[String]) -> Result<(), AuthError> {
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
