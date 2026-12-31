use super::*;
use std::sync::Arc;

use chrono::{DateTime, Utc};

use kopiur_api::backend::DirectBackend;
use kopiur_api::{
    ClusterRepository, Maintenance, Repository, RepositoryPhase, RepositoryReplication,
    SnapshotPolicy, SnapshotReplication,
};
use kopiur_ui_model::graph::{
    EdgeKind, GateHit, GateSeverityView, Health, NodeKind, NodePresence, RepositoryGraph,
};

use super::health::replication_edge_health;
use super::nodes::backend_location;
use crate::api::repository_refs::ListedRepositories;
use crate::api::repository_refs::tests::{everywhere, listed, only};
use kopiur_api::testutil::from_yaml;

/// The fixture cluster: two namespaced repositories (one seeded from the
/// other, one wearing a phase this build has never heard of), three cluster
/// repositories covering all three `allowedNamespaces` shapes, a
/// snapshot replication, a repository replication to a bare S3 destination,
/// a multi-repository policy and a policy whose ref dangles.
struct Fixture {
    repositories: Vec<Arc<Repository>>,
    cluster_repositories: Vec<Arc<ClusterRepository>>,
    policies: Vec<Arc<SnapshotPolicy>>,
    snapshot_replications: Vec<Arc<SnapshotReplication>>,
    repository_replications: Vec<Arc<RepositoryReplication>>,
}

fn fixture() -> Fixture {
    let primary: Repository = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Repository
metadata: { name: nas, namespace: media }
spec:
  backend: { filesystem: { path: /repo } }
  encryption: { passwordSecretRef: { name: nas-pw, key: password } }
status:
  phase: Ready
"#,
    );
    // Seeded from `nas`, and parked on a phase this build does not know.
    let mirror: Repository = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Repository
metadata: { name: mirror, namespace: media }
spec:
  backend: { s3: { bucket: mirror-bucket, prefix: kopiur/ } }
  encryption: { passwordSecretRef: { name: mirror-pw, key: password } }
  seed:
    from:
      repository: { kind: Repository, name: nas }
status:
  phase: Weird
  seed: { seededAt: "2026-09-01T00:00:00Z" }
"#,
    );
    let listed: ClusterRepository = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: ClusterRepository
metadata: { name: shared-list }
spec:
  backend: { s3: { bucket: shared } }
  encryption: { passwordSecretRef: { name: shared-pw, key: password } }
  allowedNamespaces: { list: [prod, staging] }
status:
  phase: Ready
"#,
    );
    let selected: ClusterRepository = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: ClusterRepository
metadata: { name: shared-selector }
spec:
  backend: { s3: { bucket: shared2 } }
  encryption: { passwordSecretRef: { name: shared-pw, key: password } }
  allowedNamespaces:
    selector: { matchLabels: { backup: "yes" } }
status:
  phase: Degraded
"#,
    );
    let everywhere: ClusterRepository = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: ClusterRepository
metadata: { name: shared-all }
spec:
  backend: { s3: { bucket: shared3 } }
  encryption: { passwordSecretRef: { name: shared-pw, key: password } }
  allowedNamespaces: { all: true }
status:
  phase: Ready
"#,
    );
    let multi: SnapshotPolicy = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: { name: nightly, namespace: media }
spec:
  repositories:
    - { kind: Repository, name: nas }
    - { kind: ClusterRepository, name: shared-list }
  sources:
    - pvc: { name: data }
"#,
    );
    let dangling: SnapshotPolicy = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: { name: orphaned, namespace: media }
spec:
  repository: { kind: Repository, name: gone }
  sources:
    - pvc: { name: data }
"#,
    );
    let snap_repl: SnapshotReplication = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotReplication
metadata: { name: offsite, namespace: media }
spec:
  sourceRef: { kind: Repository, name: nas }
  destinationRef: { kind: ClusterRepository, name: shared-list }
  schedule: { cron: "0 3 * * *" }
status:
  phase: Succeeded
"#,
    );
    let repo_repl: RepositoryReplication = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: RepositoryReplication
metadata: { name: blobsync, namespace: media }
spec:
  sourceRef: { kind: Repository, name: nas }
  destination: { s3: { bucket: dr-bucket, prefix: nas/ } }
  schedule: { cron: "0 5 * * *" }
status:
  phase: Failed
"#,
    );
    Fixture {
        repositories: vec![Arc::new(primary), Arc::new(mirror)],
        cluster_repositories: vec![Arc::new(listed), Arc::new(selected), Arc::new(everywhere)],
        policies: vec![Arc::new(multi), Arc::new(dangling)],
        snapshot_replications: vec![Arc::new(snap_repl)],
        repository_replications: vec![Arc::new(repo_repl)],
    }
}

/// What the fixture cluster's lists found, by a caller who may see all of it.
fn all_listed() -> ListedRepositories {
    everywhere(&[
        "Repository/media/nas",
        "Repository/media/mirror",
        "ClusterRepository/shared-list",
        "ClusterRepository/shared-selector",
        "ClusterRepository/shared-all",
    ])
}

fn built() -> RepositoryGraph {
    let f = fixture();
    build(&GraphInputs {
        repositories: &f.repositories,
        cluster_repositories: &f.cluster_repositories,
        policies: &f.policies,
        snapshot_replications: &f.snapshot_replications,
        repository_replications: &f.repository_replications,
        maintenances: &[],
        listed: &all_listed(),
        now: DateTime::parse_from_rfc3339("2026-09-08T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc),
    })
}

mod health;
mod replication_edges;
mod topology;
