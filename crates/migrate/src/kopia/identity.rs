//! Fork snapshot-identity parity: the username/hostname the fork recorded in the
//! kopia repository, reproduced bug-for-bug so adoption never forks history.

/// The fork's fallback identity when sanitization leaves nothing
/// (`builder.go` `defaultUsername`).
pub const FORK_DEFAULT_IDENTITY: &str = "volsync-default";

/// The fork's username length cap (`builder.go` `maxUsernameLength`).
const FORK_MAX_USERNAME_LEN: usize = 50;

/// The path the fork's mover snapshots when no `sourcePathOverride` is set
/// (its PVC mount point).
pub const FORK_DEFAULT_SOURCE_PATH: &str = "/data";

/// Port of the fork's `internal/controller/mover/kopia/builder.go::sanitizeForIdentifier`.
/// Keeps `[a-zA-Z0-9-]`; `_` is kept when `allow_underscore` else mapped to `-`;
/// `.` is kept only when `allow_dots` (otherwise DROPPED); everything else is
/// dropped. Then trims leading/trailing `-` (+`_` when allowed, +`.` when
/// allowed). **Bug-for-bug parity is required**: the emitted identity must equal
/// what the fork wrote into the kopia repository, or snapshot history forks.
fn sanitize_for_identifier(input: &str, allow_underscore: bool, allow_dots: bool) -> String {
    let mut out = String::with_capacity(input.len());
    for c in input.chars() {
        match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '-' => out.push(c),
            '_' if allow_underscore => out.push(c),
            '_' => out.push('-'),
            '.' if allow_dots => out.push(c),
            _ => {}
        }
    }
    let trim: &[char] = match (allow_underscore, allow_dots) {
        (true, true) => &['-', '_', '.'],
        (true, false) => &['-', '_'],
        (false, true) => &['-', '.'],
        (false, false) => &['-'],
    };
    out.trim_matches(trim).to_string()
}

/// The fork's default kopia **username** for a ReplicationSource: its
/// `metadata.name` through `sanitizeForIdentifier(name, true, false)` (keeps
/// `_`, drops `.`), trimmed, then truncated to 50 bytes — truncation happens
/// AFTER trimming, with **no re-trim**, so a truncated result may end in `-`/`_`
/// (parity with `builder.go::generateUsername`). Empty → `volsync-default`.
pub fn sanitize_username(object_name: &str) -> String {
    let valid = sanitize_for_identifier(object_name, true, false);
    if valid.is_empty() {
        return FORK_DEFAULT_IDENTITY.to_string();
    }
    if valid.len() > FORK_MAX_USERNAME_LEN {
        return valid[..FORK_MAX_USERNAME_LEN].to_string();
    }
    valid
}

/// The fork's default kopia **hostname**: the namespace through
/// `sanitizeForIdentifier(ns, false, true)` (`_`→`-`, dots KEPT), with NO length
/// cap; empty falls back to the sanitized object name, then `volsync-default`
/// (parity with `builder.go::generateHostname`/`sanitizeForHostname`).
pub fn sanitize_hostname(namespace: &str, fallback_name: &str) -> String {
    let ns = sanitize_for_identifier(namespace, false, true);
    if !ns.is_empty() {
        return ns;
    }
    let name = sanitize_for_identifier(fallback_name, false, true);
    if !name.is_empty() {
        return name;
    }
    FORK_DEFAULT_IDENTITY.to_string()
}

/// Resolve the kopia identity the fork recorded for a ReplicationSource:
/// explicit overrides are used **verbatim** (the fork applies no sanitization
/// to them); defaults are the sanitized name/namespace.
pub fn fork_identity(
    rs_name: &str,
    namespace: &str,
    username_override: Option<&str>,
    hostname_override: Option<&str>,
) -> (String, String) {
    let username = match username_override {
        Some(u) if !u.is_empty() => u.to_string(),
        _ => sanitize_username(rs_name),
    };
    let hostname = match hostname_override {
        Some(h) if !h.is_empty() => h.to_string(),
        _ => sanitize_hostname(namespace, rs_name),
    };
    (username, hostname)
}
