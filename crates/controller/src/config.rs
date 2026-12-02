//! The single place for the controller's runtime configuration: the clap
//! surface ([`ControllerArgs`]), the resolved config the rest of the crate
//! consumes ([`ControllerConfig`]), and the names of every environment
//! variable the controller reads. Every knob is a `--flag` with its
//! `KOPIUR_*` env var as fallback (flag > env > default); the env names are
//! the chart contract and must never change. Domain string constants
//! (labels/finalizers/annotations) live in [`crate::consts`]; OTLP env var
//! names are owned by [`kopiur_telemetry::env`] and re-exported here so
//! callers have one import.

mod args;
mod env;
mod resolve;
mod tuning;
mod types;

pub use args::ControllerArgs;
pub use env::*;
pub use resolve::{ConfigError, ControllerConfig};
pub use tuning::*;
pub use types::{
    LeaderElection, LeaseTimings, MAX_LEASE_DURATION, PullPolicy, RoleKind, WatchScope,
    effective_mover_pull_policy,
};

#[cfg(test)]
mod tests;
