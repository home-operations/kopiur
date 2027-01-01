//! The mover binary's operation layer: one module per [`Operation`] flow
//! (snapshot, restore, delete, pin, bootstrap, maintenance, verify, replicate,
//! snapshot replication, browse session, `serve`), plus the shared connect
//! funnel ([`connect`]), cache-volume handling ([`cache`]) and the stale-id
//! self-heal ([`heal`]) several of them rely on.
//!
//! Binary-only: everything here drives kopia and the apiserver for one Job run.
//! The pure, unit-tested decisions those flows act on live in the
//! `kopiur_mover` library crate.
//!
//! [`Operation`]: kopiur_mover::workspec::Operation

use kopiur_kopia::KopiaError;
use kopiur_mover::error::{KopiaOp, MoverError};

pub(crate) mod bootstrap;
pub(crate) mod browse;
pub(crate) mod cache;
pub(crate) mod connect;
pub(crate) mod delete;
pub(crate) mod generic;
pub(crate) mod heal;
pub(crate) mod maintenance;
pub(crate) mod pin;
pub(crate) mod replicate;
pub(crate) mod restore;
pub(crate) mod result_configmap;
pub(crate) mod serve;
pub(crate) mod snapshot;
pub(crate) mod snapshot_replicate;
pub(crate) mod verify;

/// Wrap a kopia failure with the [`KopiaOp`] naming the invocation, so a
/// failure's message/log always says *which* invocation failed.
pub(crate) fn kopia(op: KopiaOp) -> impl Fn(KopiaError) -> MoverError {
    move |source| MoverError::Kopia { op, source }
}
