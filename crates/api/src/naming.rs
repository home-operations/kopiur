//! The one stable hash behind every deterministic generated name.
//!
//! Kubernetes object names Kopiur derives from user-chosen CR names must be
//! **stable** — identical across reconciles, controller restarts, HA replicas
//! and toolchain upgrades — so a re-apply converges instead of leaking a renamed
//! sibling. Every such name hashes with **FNV-1a (64-bit)**, whose constants are
//! fixed by the algorithm, rather than `std`'s `DefaultHasher` (SipHash), which
//! is explicitly not guaranteed stable across Rust releases.
//!
//! One definition lives here so the controller, mover, ops and this crate's own
//! naming schemes (fan-out children, jitter) can never drift apart. Pure `std`.

/// FNV-1a 64-bit offset basis.
const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
/// FNV-1a 64-bit prime.
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// Streaming 64-bit FNV-1a, for hashes over more than one byte slice (e.g. the
/// jitter seed followed by the slot's little-endian bytes).
#[derive(Debug, Clone, Copy)]
pub struct Fnv1a(u64);

impl Default for Fnv1a {
    fn default() -> Self {
        Self::new()
    }
}

impl Fnv1a {
    /// A hasher at the FNV-1a offset basis.
    pub const fn new() -> Self {
        Self(FNV_OFFSET)
    }

    /// Mix `bytes` into the running hash.
    pub fn write(&mut self, bytes: &[u8]) -> &mut Self {
        for b in bytes {
            self.0 ^= u64::from(*b);
            self.0 = self.0.wrapping_mul(FNV_PRIME);
        }
        self
    }

    /// The hash of everything written so far.
    pub const fn finish(&self) -> u64 {
        self.0
    }
}

/// 64-bit FNV-1a over `bytes`.
pub fn fnv1a(bytes: &[u8]) -> u64 {
    Fnv1a::new().write(bytes).finish()
}

/// A short, stable 8-hex-char tag: the LOW 32 bits of [`fnv1a`] over `s`.
pub fn short_hash(s: &str) -> String {
    format!("{:08x}", fnv1a(s.as_bytes()) & 0xffff_ffff)
}

/// The FULL 64-bit [`fnv1a`] over `s` as 16 stable hex chars, for tags that must
/// disambiguate far more than a handful of siblings. Its last 8 chars are
/// [`short_hash`].
///
/// [`short_hash`]'s 32 bits are ample for a few values but NOT for a truncated
/// tag over hundreds of members: birthday collisions grow with the square of
/// the population. Callers take a prefix of this instead and state the bit
/// budget they are buying.
pub fn wide_hash(s: &str) -> String {
    format!("{:016x}", fnv1a(s.as_bytes()))
}

/// The one "cap with a full-name hash" scheme: `full` verbatim when it fits
/// `max` bytes, else its leading `max - 17` characters (with any trailing
/// `trim` characters removed) plus `-` and [`wide_hash`] of the WHOLE name, so
/// the result is at most `max`, deterministic, and distinct for two inputs that
/// share a head. [`capped_name`] (63) and the controller's `capped_job_name`
/// (57) are this with their own budgets; both name live objects, so their
/// outputs are pinned by tests and must never change.
pub fn capped_with_wide_hash(full: &str, max: usize, trim: &[char]) -> String {
    if full.len() <= max {
        return full.to_string();
    }
    // 16 hex + the joining dash.
    let keep = max.saturating_sub(17);
    let prefix: String = full.chars().take(keep).collect();
    format!("{}-{}", prefix.trim_end_matches(trim), wide_hash(full))
}

/// Cap a generated object name at the 63-character DNS-label limit while keeping
/// it unique and deterministic: long names keep their leading 46 characters
/// (minus any trailing `-`) plus `-` and [`wide_hash`] of the full name.
pub fn capped_name(full: &str) -> String {
    capped_with_wide_hash(full, 63, &['-'])
}

/// The one "bounded stem + whole suffix" scheme: `{stem}{suffix}` verbatim when
/// it fits `max` bytes, else `{stem-head}-{short_hash(stem)}{suffix}` within
/// `max`. The SUFFIX is never cut (it is what tells siblings — slots, modes,
/// objects, timestamps — apart); the stem is truncated, and the hash of the
/// whole stem keeps two long stems that share a head distinct.
///
/// A trailing `.` left by the cut is dropped (a `.-` seam is never valid in a
/// Kubernetes name, so no live object can carry one); a trailing `-` is kept,
/// because `--` is valid and existing names that contain it are lookup keys.
/// An empty head (a suffix too long to leave room) yields `{hash}{suffix}`.
///
/// Used by the controller's slot/run Job names (`suffixed_job_name`, 52), the
/// kopia web-UI server object names (63) and [`bounded_default_name`] (57).
pub fn bounded_name(stem: &str, suffix: &str, max: usize) -> String {
    if stem.len() + suffix.len() <= max {
        return format!("{stem}{suffix}");
    }
    let hash = short_hash(stem);
    // room for "-<hash>" + the suffix
    let keep = max.saturating_sub(suffix.len() + hash.len() + 1);
    let head: String = stem.chars().take(keep).collect();
    match head.trim_end_matches('.') {
        "" => format!("{hash}{suffix}"),
        head => format!("{head}-{hash}{suffix}"),
    }
}

/// A default CR name `{prefix}{token}-{stamp}` (e.g. `restore-<source>-<ts>`,
/// `<policy>-manual-<ts>`) that fits [`crate::consts::JOB_NAME_MAX`] (57), so a
/// controller that names a Job after the CR never has to rename it (#887).
///
/// A name that fits passes through byte-identical. A longer one keeps `prefix`
/// and the WHOLE `stamp` (the part that tells two runs apart) and truncates
/// `token` with [`bounded_name`]:
/// `{prefix}{token-head}-{short_hash(token)}-{stamp}`. Deterministic: the same
/// inputs always produce the same name.
pub fn bounded_default_name(prefix: &str, token: &str, stamp: &str) -> String {
    let max = crate::consts::JOB_NAME_MAX.saturating_sub(prefix.len());
    format!("{prefix}{}", bounded_name(token, &format!("-{stamp}"), max))
}

/// A Kubernetes LABEL VALUE derived from a CR name: [`capped_name`], so the
/// identity for every name of at most 63 characters (the label-value limit) and
/// a stable `<46-char head>-<wide_hash>` beyond it (#887).
///
/// CR names may be up to 253 characters, label values only 63. Every label that
/// carries a CR name — on a child the operator writes, AND in every selector or
/// comparison that reads it back — must go through this one function, so the
/// writer and the reader can never disagree. A reader that compares the raw
/// name against a capped label value silently finds nothing.
///
/// Upgrade-safe by construction: a value over 63 characters could never have
/// been stored, so no live object carries a label this would spell differently.
/// It is ONE-WAY: a hashed value cannot be parsed back into the name. A reader
/// that needs the name must resolve it (match `label_value(candidate)` against
/// the label) or read it from somewhere else.
pub fn label_value(name: &str) -> String {
    capped_name(name)
}

/// Whether `value` has the SHAPE [`label_value`] gives a name it had to hash:
/// it ends in `-` plus the 16 lowercase hex digits of a [`wide_hash`], with a
/// non-empty head before it.
///
/// `false` means `value` is certainly a name verbatim (no name over 63
/// characters produces it). `true` means it MAY be a hash: a CR can also be
/// named in exactly this shape, so a caller that gets `true` must still try
/// the value as a name first. What this buys a reader is the negative: an
/// ordinary label value never needs a search for the long name behind it.
pub fn has_hashed_label_shape(value: &str) -> bool {
    const HASH: usize = 16;
    let Some(split) = value.len().checked_sub(HASH + 1) else {
        return false;
    };
    split > 0
        && value.len() <= 63
        && value.is_char_boundary(split)
        && value.as_bytes()[split] == b'-'
        && value[split + 1..]
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The equality selector `{key}={label_value(name)}`: what every reader that
/// selects an owner's children by a name label must send, so it matches the
/// value the writers stamped (see [`label_value`]). Byte-identical to the raw
/// `{key}={name}` for every name of at most 63 characters.
pub fn name_label_selector(key: &str, name: &str) -> String {
    format!("{key}={}", label_value(name))
}

#[cfg(test)]
mod tests;
