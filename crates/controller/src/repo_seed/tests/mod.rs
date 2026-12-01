use super::*;
use kopiur_api::common::Encryption;
use kopiur_mover::workspec::{PolicyCopyModeSpec, RepositoryConnect, SeedModeSpec};
mod conditions;
mod park_messages;
mod seed_op_payload;
mod seed_plan;
mod success_fold;

/// Build a `SeedSpec` the way the apiserver hands one over: a JSON value
/// (what a decoded CR body is) into the typed struct. Never YAML
/// straight into a typed value — `from.backend` is an externally-tagged
/// enum, and only the JSON path decodes it the way the cluster does.
fn seed_spec(v: serde_json::Value) -> SeedSpec {
    serde_json::from_value(v).expect("typed")
}

fn s3(bucket: &str) -> Backend {
    serde_json::from_value(serde_json::json!({ "s3": { "bucket": bucket } })).expect("backend")
}
