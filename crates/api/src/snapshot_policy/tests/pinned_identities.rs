//! `pinned_identities_for` / `expand_per_source`: what a policy writes to ONE
//! repository, read from its pins — shared by the webhook's admission overlap
//! check and the controller's runtime backstop (#368, X-1).

use super::*;
use crate::common::{RepositoryRef, ResolvedIdentity};

fn policy(yaml: &str) -> SnapshotPolicy {
    from_yaml(yaml)
}

fn repo(name: &str) -> RepositoryRef {
    RepositoryRef {
        kind: RepositoryKind::Repository,
        name: name.into(),
        namespace: None,
    }
}

const MULTI_REPO: &str = r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: { name: pg, namespace: billing }
spec:
  repositories:
    - { kind: Repository, name: other }
    - { kind: Repository, name: dst }
  sources: [ { pvc: { name: data } } ]
status:
  resolved:
    sources:
      - { pvc: billing/data, sourcePath: /pvc/data }
      - { pvc: billing/wal, sourcePath: /pvc/wal }
    repositories:
      - repository: { kind: Repository, name: other }
        identity: { username: pg, hostname: elsewhere }
      - repository: { kind: Repository, name: dst }
        identity: { username: pg, hostname: billing.dest }
"#;

#[test]
fn pinned_identities_for_multi_repo_uses_destination_entry() {
    // A multi-repo policy pins per-repo identities; its top-level
    // resolved.identity is None. The destination's OWN entry wins — the other
    // member's identity may differ under different identityDefaults — crossed
    // with every resolved source path.
    let p = policy(MULTI_REPO);
    let ids = pinned_identities_for(&p, &repo("dst"), "billing", "billing").expect("dest entry");
    let triples: Vec<(&str, Option<&str>)> = ids
        .iter()
        .map(|i| (i.hostname.as_str(), i.source_path.as_deref()))
        .collect();
    assert_eq!(
        triples,
        vec![
            ("billing.dest", Some("/pvc/data")),
            ("billing.dest", Some("/pvc/wal"))
        ]
    );
    let other = pinned_identities_for(&p, &repo("other"), "billing", "billing").expect("other");
    assert!(other.iter().all(|i| i.hostname == "elsewhere"));
    // No entry for the destination (and no top-level identity) → None, so the
    // webhook falls back to live resolution and the controller counts nothing.
    assert_eq!(
        pinned_identities_for(&p, &repo("absent"), "billing", "billing"),
        None
    );
    // The destination ref resolves relative to the CONSUMER's namespace.
    assert_eq!(
        pinned_identities_for(&p, &repo("dst"), "billing", "apps"),
        None
    );
}

#[test]
fn pinned_identities_for_single_repo_uses_the_top_level_identity() {
    let p = policy(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: { name: pg, namespace: billing }
spec:
  repository: { kind: Repository, name: dst }
  sources: [ { pvcSelector: { labelSelector: { matchLabels: { app: pg } } } } ]
status:
  resolved:
    identity: { username: pg, hostname: billing }
    sources:
      - { pvc: billing/data-0, sourcePath: /pvc/data-0 }
      - { pvc: billing/data-1, sourcePath: /pvc/data-1 }
"#,
    );
    let ids = pinned_identities_for(&p, &repo("dst"), "billing", "billing").expect("pinned");
    let paths: Vec<Option<&str>> = ids.iter().map(|i| i.source_path.as_deref()).collect();
    assert_eq!(paths, vec![Some("/pvc/data-0"), Some("/pvc/data-1")]);
    assert!(
        ids.iter()
            .all(|i| i.username == "pg" && i.hostname == "billing")
    );

    // A never-resolved policy has nothing pinned.
    let unresolved = policy(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: { name: new, namespace: billing }
spec:
  repository: { kind: Repository, name: dst }
  sources: [ { pvc: { name: data } } ]
"#,
    );
    assert_eq!(
        pinned_identities_for(&unresolved, &repo("dst"), "billing", "billing"),
        None
    );
}

#[test]
fn expand_per_source_falls_back_to_the_base_identity() {
    let p = policy(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: { name: pg, namespace: billing }
spec:
  repository: { kind: Repository, name: dst }
  sources: [ { pvc: { name: data } } ]
"#,
    );
    let base = ResolvedIdentity {
        username: "pg".into(),
        hostname: "billing".into(),
        source_path: Some("/pvc/data".into()),
    };
    assert_eq!(expand_per_source(&p, base.clone()), vec![base]);
}
