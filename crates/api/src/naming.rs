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

/// Cap a generated object name at the 63-character DNS-label limit while keeping
/// it unique and deterministic: long names keep their leading 46 characters
/// (minus any trailing `-`) plus `-` and [`wide_hash`] of the full name.
pub fn capped_name(full: &str) -> String {
    if full.len() <= 63 {
        return full.to_string();
    }
    let prefix: String = full.chars().take(46).collect();
    format!("{}-{}", prefix.trim_end_matches('-'), wide_hash(full))
}

/// A default CR name `{prefix}{token}-{stamp}` (e.g. `restore-<source>-<ts>`,
/// `<policy>-manual-<ts>`) that fits [`crate::consts::JOB_NAME_MAX`] (57), so a
/// controller that names a Job after the CR never has to rename it (#887).
///
/// A name that fits passes through byte-identical. A longer one keeps `prefix`
/// and the WHOLE `stamp` (the part that tells two runs apart) and truncates
/// `token`, appending `-` and [`short_hash`] of the full token so two long
/// sources sharing a head stay distinct:
/// `{prefix}{token-head}-{short_hash(token)}-{stamp}`. Deterministic: the same
/// inputs always produce the same name. `token` is a Kubernetes object name or
/// a kopia username, so it is already DNS-safe; a trailing `-`/`.` left by the
/// cut is trimmed.
pub fn bounded_default_name(prefix: &str, token: &str, stamp: &str) -> String {
    use crate::consts::JOB_NAME_MAX;
    let full = format!("{prefix}{token}-{stamp}");
    if full.len() <= JOB_NAME_MAX {
        return full;
    }
    let hash = short_hash(token);
    // prefix + head + "-" + hash + "-" + stamp
    let fixed = prefix.len() + 1 + hash.len() + 1 + stamp.len();
    let keep = JOB_NAME_MAX.saturating_sub(fixed);
    let head: String = token.chars().take(keep).collect();
    let head = head.trim_end_matches(['-', '.']);
    if head.is_empty() {
        format!("{prefix}{hash}-{stamp}")
    } else {
        format!("{prefix}{head}-{hash}-{stamp}")
    }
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

#[cfg(test)]
mod tests;
