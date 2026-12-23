//! Pure builders + cleanup planning for the kopia **web-UI server** (`spec.server`).
//!
//! When a `Repository`/`ClusterRepository` requests a server, the controller runs
//! `kopia server start` in a long-lived `Deployment` and exposes it via a `Service`
//! (ClusterIP by default — networking is the user's job). This module is the
//! **pure builder** (mirrors [`crate::jobs`]): given resolved inputs it produces the
//! `ConfigMap` + `Deployment` + `Service` (+ optional generated `Secret`) with the
//! `replicas: 1` / `Recreate` / hardened-securityContext defaults the feature needs.
//! No `kube::Client`, no IO — unit-tested directly.
//!
//! See [`crate::server::plan_server`] for the desired-vs-observed cleanup decision
//! that owner-ref GC cannot make (toggle-off / namespace migration).

mod build;
mod ensure;
mod inputs;
mod layout;
mod legacy;
mod plan;
mod reconcile;
mod settle;

pub use build::{
    build_generated_secret, build_server_config_map, build_server_deployment, build_server_service,
};
pub use inputs::{
    PvcMount, ResolvedAuth, ServerBuildInputs, ServerRepoVolume, build_server_work_spec,
    server_spec_hash,
};
#[cfg(test)]
use layout::object_labels;
pub use layout::{
    LegacyServerNames, SERVER_CACHE_DIR, SERVER_CONFIG_DIR, SERVER_CONFIG_FILE, SERVER_LOG_DIR,
    SERVER_SPEC_ENV, SERVER_SPEC_FILE, SERVER_SPEC_MOUNT, generated_secret_name,
    legacy_server_names, selector_labels, server_object_name,
};
pub use legacy::{LegacyReap, owned_by_instance, reap_legacy_server_objects};
pub use plan::{
    ServerAction, ServerCredsPlan, ServerCredsSource, mirrored_creds_secret_name, plan_server,
    plan_server_creds,
};
pub use reconcile::{
    ServerOutcome, ServerReconcileCtx, ServerReconciled, ServerStatusPin, delete_mirrored_creds,
    reconcile_server, server_status_json,
};
pub use settle::{record_legacy_reap, settle_server};

#[cfg(test)]
mod tests;
