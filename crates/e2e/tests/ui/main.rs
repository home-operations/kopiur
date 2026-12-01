//! End-to-end scenarios for the `kopiur-ui` web console, driven as a real person
//! would be driven through it: identity headers set by a proxy, a shared token
//! proving the request came from that proxy, and Kubernetes RBAC — not the console
//! — deciding what the impersonated user may see and do.
//!
//! Gated by `#[cfg(feature = "e2e")]` + `#[ignore]`, skipping gracefully without a
//! cluster. Driven by `KOPIUR_E2E_UI=1 mise run //crates/e2e:test` (the console is
//! not installed by the default e2e values; see `deploy/e2e/values-ui.yaml`).
//!
//! # Why this file exists
//!
//! Everything else about the console is unit-tested against fixtures or checked in
//! a browser. Three things had never run against a real apiserver before this
//! suite, and each of them is a place where being wrong is silent:
//!
//! 1. **Identity resolution from a live kubeconfig.** The console turns headers
//!    into `Impersonate-User`/`Impersonate-Group` and lets the apiserver authorize.
//!    A unit test can prove the headers are built; only a cluster proves the
//!    apiserver accepts them and answers as that person.
//! 2. **The impersonation self-check.** At startup the console asks, as its own
//!    ServiceAccount, whether it may impersonate `users` and `groups`, and holds
//!    itself out of the Service when it may not. Nothing but a real authorizer can
//!    answer that `SelfSubjectAccessReview`.
//! 3. **The browse session's pod exec.** Reading a file out of a snapshot means
//!    creating a Job, waiting for its pod, and `pods/exec`ing kopia into it over a
//!    websocket — as the browsing user, not as the console.
//!
//! # Both directions, always
//!
//! Every authorization scenario asserts what `e2e-editor` (bound to
//! `kopiur-ui-user` cluster-wide and `kopiur-ui-browse` in one namespace) *can* do
//! **and** that `e2e-nobody` (bound to nothing) is refused with a problem document
//! that names the role to bind. A suite that only walks the happy path proves half
//! an authorization system, and it is the wrong half: nobody files a bug when a
//! console shows them too much.
//!
//! # Transport
//!
//! Requests go through the apiserver's `services/proxy` subresource — see
//! `kopiur_e2e::ui` for why that is the honest transport here rather than a
//! convenience, and for which headers survive it.

#![cfg(all(unix, feature = "e2e"))]

use std::collections::BTreeSet;

use k8s_openapi::api::batch::v1::Job;
use kube::api::{Api, DeleteParams, ListParams};
use kube::{Client, ResourceExt};

use kopiur_api::consts::{ORIGIN_LABEL, SESSION_BROWSE, SESSION_LABEL};
use kopiur_api::{ClusterRepository, Repository, Snapshot, SnapshotPolicy};
use kopiur_e2e::ui::{Subject, Ui, UiRequest};
use kopiur_e2e::{E2E_NAMESPACE, Need, World, consts, default_timeout, poll_interval, wait_until};
use kopiur_ui_model::graph::{NodeKind, RepositoryGraph};
use kopiur_ui_model::identity::Me;
use kopiur_ui_model::views::{
    ActionReceipt, DirListing, DoctorOutcomeView, DoctorReportView, EntryKind, Page,
    RepositoryDetail, SessionInfo, SnapshotRow,
};

// `common` is shared by every e2e binary; from `tests/<bin>/main.rs` it sits one
// directory up.
#[path = "../common/mod.rs"]
mod common;

mod authorization;
mod browse;
mod impersonated_reads;

/// The namespaced repository every scenario reads, browses and snapshots into.
const REPO: &str = "e2e-ui";
/// Its node-side repo dir (`REPO_SUBPATHS`).
const REPO_SUBPATH: &str = "ui";
/// The cluster-scoped repository, so `/repositories/cluster-repository/{name}`
/// resolves against a real cluster-scoped object rather than a second namespaced one.
const CLUSTER_REPO: &str = "e2e-ui-cluster";
/// Its own node-side repo dir — two CRs must not share one kopia repo.
const CLUSTER_REPO_SUBPATH: &str = "ui-cluster";
/// The policy whose snapshots the filter assertions expect to see.
const POLICY: &str = "e2e-ui-pol";
/// A second policy in the same namespace and repository, so `?policy=` filtering
/// has something it must LEAVE OUT. Without it the filter would pass by returning
/// everything.
const OTHER_POLICY: &str = "e2e-ui-other";
/// The fixture snapshot the browse and read scenarios use.
const SNAPSHOT: &str = "e2e-ui-snap";
/// The fixture snapshot under [`OTHER_POLICY`].
const OTHER_SNAPSHOT: &str = "e2e-ui-other-snap";

// --- fixtures ------------------------------------------------------------------

/// Bring up everything the console scenarios read: both repositories, both
/// policies, and one succeeded snapshot under each — plus the RBAC bindings that
/// make `e2e-editor` a permitted user and leave `e2e-nobody` unable to do anything.
///
/// Idempotent, and called by every scenario rather than relying on test ordering:
/// nextest gives no cross-test ordering guarantee, and a browse scenario that
/// silently depended on an actions scenario having run first would fail as
/// "browse is broken" the day someone ran one test on its own.
async fn setup() -> Option<(Client, Ui)> {
    let world = World::connect().await?;
    world
        .ensure(&[Need::UiSubjects])
        .await
        .expect("provision the console's repo PVCs and RBAC bindings");
    let client = world.client().clone();

    common::ensure_repo(&client, REPO_SUBPATH).await;
    common::ensure_repo(&client, CLUSTER_REPO_SUBPATH).await;

    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    common::create_idempotent(
        &repos,
        &common::cr(common::repository_json(
            REPO,
            REPO_SUBPATH,
            serde_json::json!({}),
        )),
        "create the console e2e Repository",
    )
    .await;

    let cluster_repos: Api<ClusterRepository> = Api::all(client.clone());
    common::create_idempotent(
        &cluster_repos,
        &common::cr(common::cluster_repository_json(
            CLUSTER_REPO,
            CLUSTER_REPO_SUBPATH,
            serde_json::json!({}),
        )),
        "create the console e2e ClusterRepository",
    )
    .await;

    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    for policy in [POLICY, OTHER_POLICY] {
        common::create_idempotent(
            &policies,
            &common::cr(policy_json(policy)),
            &format!("create SnapshotPolicy {policy}"),
        )
        .await;
    }

    let snapshots: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    for (name, policy) in [(SNAPSHOT, POLICY), (OTHER_SNAPSHOT, OTHER_POLICY)] {
        common::create_idempotent(
            &snapshots,
            &common::cr(snapshot_json(name, policy)),
            &format!("create Snapshot {name}"),
        )
        .await;
    }
    for name in [SNAPSHOT, OTHER_SNAPSHOT] {
        common::wait_phase(&snapshots, name, "Succeeded")
            .await
            .unwrap_or_else(|e| {
                panic!(
                    "fixture Snapshot {E2E_NAMESPACE}/{name} never reached Succeeded, so the \
                     console scenarios have nothing real to read: {e}"
                )
            });
    }

    // The ClusterRepository is only ever read through the console, never backed up
    // into, but a detail view of a repository still bootstrapping would assert
    // against a half-built object.
    common::wait_phase(&cluster_repos, CLUSTER_REPO, "Ready")
        .await
        .unwrap_or_else(|e| {
            panic!("fixture ClusterRepository {CLUSTER_REPO} never reached Ready: {e}")
        });

    Some((client.clone(), Ui::new(client)))
}

fn policy_json(name: &str) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": name, "namespace": E2E_NAMESPACE },
        "spec": {
            "repository": { "kind": "Repository", "name": REPO },
            "sources": [ { "pvc": { "name": consts::PVC_SRC } } ],
            // PVC_SRC is a statically-provisioned hostPath PVC; the default
            // copyMethod (Snapshot) would fail preflight against it.
            "copyMethod": "Direct",
            "retention": { "keepLatest": 5 }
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
