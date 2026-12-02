//! Unit tests for selector expansion (#346).
//!
//! Everything here is pure: the cluster IO lives in `match_pvcs`, and the
//! decisions — which source governs, what the kopia path is, what the child is
//! called, and whether two matched PVCs would collide — are all testable
//! off-cluster.

use super::restore_path::{SourceShape, source_shape};
use super::*;
use crate::error::ValidationError;
use crate::naming::short_hash;
use crate::snapshot::{PvcTargetRef, SnapshotSourceGroup, SnapshotSourceRef, SnapshotSourceTarget};
use crate::snapshot_policy::SnapshotPolicy;
use crate::snapshot_policy::{
    NamespaceSelector, PvcSelector, PvcSource, Source, SourcePathStrategy,
};
use std::collections::BTreeMap;

mod effective_source;
mod expand_sources;
mod group_by;
mod identity_source_path;
mod mint_cells;
mod multi_repo_naming;
mod naming;
mod restore_path;
mod restore_source_shape;

fn policy_with(sources: Vec<Source>) -> SnapshotPolicy {
    let mut p: SnapshotPolicy = serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "app", "namespace": "billing" },
        "spec": {
            "repository": { "kind": "Repository", "name": "nas" },
            "sources": [],
        }
    }))
    .expect("valid SnapshotPolicy");
    p.spec.sources = sources;
    p
}

fn selector_source(strategy: Option<SourcePathStrategy>, namespaces: Vec<&str>) -> Source {
    Source {
        pvc: None,
        pvc_selector: Some(PvcSelector {
            namespace_selector: if namespaces.is_empty() {
                None
            } else {
                Some(NamespaceSelector {
                    match_names: namespaces.into_iter().map(String::from).collect(),
                })
            },
            label_selector: None,
        }),
        source_path_strategy: strategy,
        ..Default::default()
    }
}

fn pvc_source(name: &str) -> Source {
    Source {
        pvc: Some(PvcSource {
            name: name.to_string(),
        }),
        ..Default::default()
    }
}

fn target(ns: &str, name: &str) -> PvcTargetRef {
    PvcTargetRef {
        namespace: ns.to_string(),
        name: name.to_string(),
    }
}

// --- restore_source_path (#443): which member fills THIS pvc ----------------

fn nfs_source(path: &str) -> Source {
    Source {
        pvc: None,
        pvc_selector: None,
        nfs: Some(crate::backend::NfsVolume {
            server: "nas.lan".into(),
            path: path.to_string(),
        }),
        ..Default::default()
    }
}

// --- the ONE identity-path derivation (#451) --------------------------------
//
// Five identity sites (`config_identity`, `config_identity_for_path`,
// `resolve_config_identity`, `verify_identity`, the webhook's
// `resolve_policy_identity`) used to each re-derive the kopia source path from
// `sources.first()`'s `pvc`/`nfs` by hand. A `stream` source has NEITHER, so
// every one of them resolved a pathless-or-`/data` identity while the BACKUP
// side recorded `/stream/<fileName>` — silently making a streamed snapshot
// unrestorable via `fromPolicy`, unverifiable, unadoptable, and invisible to the
// collision guard. They all route through [`identity_source_path`] now.

/// A `stream` source as the API SERVER delivers it — the schema defaults
/// (`readOnly`, `sourcePathStrategy`) materialized onto it, which is what a
/// hand-built `Source` literal cannot reproduce.
fn stream_source(file_name: &str) -> Source {
    crate::testutil::from_yaml(&format!(
        r#"
stream:
  fileName: {file_name}
  workloadExec:
    podSelector:
      matchLabels: {{ app: postgres }}
    command: ["sh", "-ec", "pg_dumpall"]
readOnly: true
sourcePathStrategy: PvcName
"#
    ))
}
