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

#[cfg(test)]
mod tests;
