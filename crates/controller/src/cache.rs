//! Mover kopia-cache resolution: combine a repository's `cacheDefaults` with a
//! run's `mover.cache`, and project the result onto the two consumers — the
//! connect-time cache budgets ([`kopiur_kopia::CacheTuning`]) and (in the Job
//! builder) the cache volume. One place so backup/restore/maintenance resolve the
//! cache identically (ADR §3.1).

mod budgets;
mod resize;
mod snapdel;
mod volume;

pub use budgets::*;
pub use resize::*;
pub use snapdel::*;
pub use volume::*;

#[cfg(test)]
mod tests;
