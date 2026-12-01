//! End-to-end: self-managed webhook TLS (`webhook.tls.mode: self`).
//!
//! Gated by `#[cfg(feature = "e2e")]` + `#[ignore]`, skipping gracefully without
//! a cluster. The chart installs the webhook with self-managed TLS (no
//! cert-manager): the controller mints its own CA + serving cert into the
//! `kopiur-webhook-tls` Secret and injects the CA into both webhook
//! configurations' `caBundle`. This scenario asserts that whole bootstrap chain
//! against a real API server:
//!
//! 1. the serving Secret is minted (carries `tls.crt`/`tls.key`/`ca.crt`),
//! 2. `caBundle` is populated on the Validating + Mutating configs,
//! 3. a VALID CR is admitted — which, under `failurePolicy: Fail`, can only
//!    happen if the API server reached the webhook over TLS and trusted its cert
//!    (i.e. mint → Secret → pod TLS → caBundle → trust all worked), and
//! 4. an INVALID CR is rejected by the webhook (admission actually runs).
//!
//! Run: `mise run //crates/e2e:test`.

#![cfg(all(unix, feature = "e2e"))]

use kube::api::{DeleteParams, Patch, PatchParams, PostParams};
use kube::{Api, Client};

use k8s_openapi::api::admissionregistration::v1::{
    MutatingWebhookConfiguration, ValidatingWebhookConfiguration,
};
use k8s_openapi::api::core::v1::Secret;

use kopiur_api::consts::ALLOW_IDENTITY_CHANGE_ANNOTATION;
use kopiur_api::{
    ClusterRepository, Repository, RepositoryReplication, Restore, Snapshot, SnapshotPolicy,
};
use kopiur_e2e::{E2E_NAMESPACE, World, default_timeout, poll_interval, wait_until};

mod identity_guards;
mod snapshot_admission;
mod tls_bootstrap;

/// A spec-valid Repository (filesystem backend) — admission validates the spec
/// shape only, so the referenced Secret/PVC need not exist for it to be admitted.
fn valid_repository(name: &str) -> Repository {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Repository",
        "metadata": { "name": name, "namespace": E2E_NAMESPACE },
        "spec": {
            "backend": { "filesystem": { "path": "/repo", "volume": { "pvc": { "name": "kopiur-e2e-repo" } } } },
            "encryption": { "passwordSecretRef": { "name": "kopia-creds", "key": "KOPIA_PASSWORD" } },
            "create": { "enabled": true }
        }
    }))
    .expect("valid Repository JSON deserializes")
}
