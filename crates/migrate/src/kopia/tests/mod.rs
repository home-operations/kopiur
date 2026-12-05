use super::*;

use std::collections::BTreeMap;

use crate::translate::{Disposition, FieldNote, Translation};
use crate::volsync_types::{MoverVolume, ReplicationDestinationSpec, ReplicationSourceSpec};

mod backend_parsing;
mod identity_parity;
mod mover_placement;
mod translate_destination;
mod translate_source;

fn source_spec(v: serde_json::Value) -> ReplicationSourceSpec {
    serde_json::from_value(v).unwrap()
}

fn dest_spec(v: serde_json::Value) -> ReplicationDestinationSpec {
    serde_json::from_value(v).unwrap()
}

fn repo_ref() -> serde_json::Value {
    serde_json::json!({ "kind": "Repository", "name": "adopted" })
}

fn data(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn plan_for(url: &str, d: &BTreeMap<String, String>) -> KopiaBackendPlan {
    backend_from_kopia_repository(&KopiaBackendInput {
        url,
        secret_name: "vs-secret",
        repo_name: "vs-secret-kopiur",
        data: d,
        mover_volumes: None,
    })
    .unwrap()
}

/// Every emitted backend must parse as the REAL kopiur Backend enum.
fn assert_valid_backend(plan: &KopiaBackendPlan) {
    let _typed: kopiur_api::backend::Backend =
        serde_json::from_value(plan.backend.clone()).expect("valid Backend");
}
