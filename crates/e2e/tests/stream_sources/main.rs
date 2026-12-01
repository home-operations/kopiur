//! e2e: `SnapshotPolicy.spec.sources[].stream` — capture a command's stdout as one
//! virtual file, and stream it back into a pod on restore.
//!
//! These are the acceptance criteria for the feature, and they are written to fail
//! for the RIGHT reason. In particular:
//!
//! * `stream_backup_and_restore_is_byte_identical` proves the data path end-to-end
//!   with content, not just phases — a Snapshot that says `Succeeded` while storing
//!   nothing would pass a phase-only assertion.
//! * `failing_producer_leaves_no_usable_snapshot` is the one that matters most. The
//!   producer writes real bytes and THEN exits non-zero, which is exactly the shape
//!   that would silently store a truncated database dump. It asserts both that the
//!   Snapshot failed AND that the repository holds no snapshot for that identity.
//! * `stream_content_never_appears_in_logs_or_status` greps the operator and mover
//!   output for the payload. The payload is a distinctive sentinel precisely so a
//!   leak cannot hide in ordinary noise.
//!
//! Gated by `#[cfg(feature = "e2e")]` + `#[ignore]`; driven by
//! `mise run //crates/e2e:test`.

#![cfg(all(unix, feature = "e2e"))]

// `common` is shared by every e2e binary; from `tests/<bin>/main.rs` it sits one
// directory up.
#[path = "../common/mod.rs"]
mod common;

use common::{
    cr, drop_producer, ensure_producer, ensure_producer_labeled, ensure_repo, repository_json,
    wait_phase,
};
use kube::api::{DeleteParams, ListParams, LogParams, PostParams};
use kube::{Api, Client, ResourceExt};

use k8s_openapi::api::core::v1::{Namespace, Pod};

use kopiur_api::{Repository, Restore, Snapshot, SnapshotPolicy};
use kopiur_e2e::{E2E_NAMESPACE, Need, World, default_timeout, poll_interval, wait_until};

mod namespace_gate;
mod producer_failures;
mod round_trip;

const SUBPATH: &str = "stream";
const REPO: &str = "e2e-stream-repo";

/// Opt the e2e namespace in to stream-exec movers. Without this the Snapshot parks
/// at `MoverPermitted=False` — which is itself asserted by `gate_blocks_until_namespace_opts_in`.
async fn annotate_namespace(client: &Client, ns: &str, on: bool) {
    let api: Api<Namespace> = Api::all(client.clone());
    let patch = serde_json::json!({
        "metadata": { "annotations": {
            kopiur_api::consts::STREAM_EXEC_ANNOTATION: if on { Some("true") } else { None },
        }}
    });
    // `PatchParams::default()`, NOT `apply(..).force()`: kube-client validates
    // that `force` is only meaningful with `Patch::Apply` and rejects the call
    // outright ("PatchParams::force only works with Patch::Apply") before it ever
    // reaches the API server. A merge patch is what this needs anyway — turning
    // the opt-in OFF relies on RFC-7386's explicit `null` clearing the key, and
    // server-side apply cannot express a removal that way (it drops fields by
    // omitting them from the applied config, and treats a `null` as invalid).
    // Matches `kopiur_e2e::annotate_namespace`, which has always done this.
    api.patch(
        ns,
        &kube::api::PatchParams::default(),
        &kube::api::Patch::Merge(&patch),
    )
    .await
    .expect("annotate namespace for stream-exec");
}

fn stream_policy_json(
    name: &str,
    repo: &str,
    app_label: &str,
    command: serde_json::Value,
    file_name: &str,
) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": name, "namespace": E2E_NAMESPACE },
        "spec": {
            "repository": { "kind": "Repository", "name": repo },
            "identity": { "username": name, "hostname": "e2e" },
            "sources": [{
                "stream": {
                    "fileName": file_name,
                    "workloadExec": {
                        "podSelector": { "matchLabels": { "app": app_label } },
                        "container": "db",
                        "command": command,
                        "timeout": "5m"
                    }
                }
            }]
        }
    })
}

fn snapshot_json(name: &str, policy: &str) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": { "name": name, "namespace": E2E_NAMESPACE },
        "spec": { "policyRef": { "name": policy } }
    })
}
