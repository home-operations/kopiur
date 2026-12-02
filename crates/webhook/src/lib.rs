#![warn(missing_docs)]
#![doc = include_str!("../README.md")]

pub mod config;
pub mod error;
pub mod handlers;
pub mod identity_collision;
pub mod identity_fork;
pub mod identity_repo_edit;
pub mod metrics;
pub mod referent;
pub mod replication_overlap;
pub mod routes;
pub mod secctx;
pub mod tenancy;
#[cfg(test)]
pub(crate) mod test_support;

pub use routes::{AppState, app};
