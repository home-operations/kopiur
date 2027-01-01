//! OPS-14: the status report names repositories the way the console does —
//! `Repository/<ns>/<name>` / `ClusterRepository/<name>` via `repo_key`.

use super::*;

#[test]
fn status_snapshot_replication_row_names_repo_with_namespace() {
    let r: SnapshotReplication = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotReplication
metadata: { name: r, namespace: media }
spec:
  sourceRef: { kind: Repository, name: nas }
  destinationRef: { kind: ClusterRepository, name: offsite }
  schedule: { cron: "0 6 * * *" }
"#,
    );
    let row = snapshot_replication_row(&r);
    assert_eq!(row.source, "Repository/media/nas");
    assert_eq!(row.destination, "ClusterRepository/offsite");
}

#[test]
fn status_policy_repository_display_is_namespaced() {
    let policy = |repository: &str| -> SnapshotPolicy {
        from_yaml(&format!(
            r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: {{ name: nightly, namespace: media }}
spec:
  repository: {repository}
  sources: [{{ pvc: {{ name: data }} }}]
"#
        ))
    };
    let display = |p: &SnapshotPolicy| policy_repository_display(&p.spec, "media");
    // Absent ref namespace = the policy's own.
    assert_eq!(
        display(&policy("{ kind: Repository, name: nas }")),
        "Repository/media/nas"
    );
    assert_eq!(
        display(&policy(
            "{ kind: Repository, name: nas, namespace: shared }"
        )),
        "Repository/shared/nas"
    );
    assert_eq!(
        display(&policy("{ kind: ClusterRepository, name: offsite }")),
        "ClusterRepository/offsite"
    );
}

/// Whoever runs the server runs its maintenance. The column says so whatever the
/// operator has written so far, so it never reads as something that is missing.
#[test]
fn a_kopia_servers_maintenance_is_the_servers() {
    for status in ["{}", "{ phase: Ready }"] {
        let repo: Repository = from_yaml(&format!(
            r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Repository
metadata: {{ name: nas, namespace: default }}
spec:
  backend:
    kopiaServer:
      url: https://kopia:51515
      login: {{ username: u, hostname: h, passwordSecretRef: {{ name: p }} }}
status: {status}
"#
        ));
        let row = repo_row((&repo).into());
        assert_eq!(row.maintenance, "ManagedByServer", "{status}");
    }
}
