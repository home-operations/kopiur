//! The operator + mover install artifacts: cluster-scoped and namespaced
//! flavours of the controller and mover RBAC.

use anyhow::Result;
use k8s_openapi::api::core::v1::ServiceAccount;
use k8s_openapi::api::rbac::v1::{
    ClusterRole, ClusterRoleBinding, Role, RoleBinding, RoleRef, Subject,
};

use super::rules::{
    READ_VERBS, central_mover_rules, kopia_crd_rules, leader_election_rules, mover_rules,
    snapshot_replication_mover_rules, stream_mover_rules, webhook_cert_cluster_rules,
    webhook_cert_secret_rules, workload_rules,
};
use super::{
    CENTRAL_MOVER_NAME, CLUSTERROLE_NAME, DEFAULT_LEASE_NAME, DEFAULT_NAMESPACE, LEADER_ROLE_NAME,
    MOVER_CLUSTERROLE_NAME, MOVER_ROLE_NAME, ROLE_NAME, SA_NAME, SNAPSHOT_REPLICATION_MOVER_NAME,
    STREAM_MOVER_NAME, document, metadata, render, rule,
};
use crate::artifact::Artifact;

pub(super) fn cluster_artifact() -> Result<Artifact> {
    let mut rules = kopia_crd_rules(true);
    rules.extend(workload_rules());
    // Read Namespaces to check the privileged-movers opt-in annotation (ADR
    // §4.11/§G16). Cluster-scoped resource → cluster install only; a namespaced
    // install can't grant it and the controller fails the check open there.
    rules.push(rule(&[""], &["namespaces".into()], READ_VERBS));
    // RWO Multi-Attach avoidance: discover the node a ReadWriteOnce source/
    // destination PVC is attached to so the mover can be pinned there. The bound
    // PV's `nodeAffinity` (topology-pinned volumes) and the CSI `VolumeAttachment`
    // (ground-truth attached node) are read-only fallbacks when no consuming pod is
    // found. `patch` lets staging flip a staged PVC's bound PV from a `Retain` reclaim
    // policy to `Delete` before deleting it, so a `Retain` StorageClass doesn't leak the
    // PV + backend volume (ADR §3.3). All cluster-scoped → cluster install only (a
    // namespaced install can't grant them; co-location then relies on the
    // consuming-pod lookup, which is namespace-local and still works).
    rules.push(rule(
        &[""],
        &["persistentvolumes".into()],
        &["get", "list", "watch", "patch"],
    ));
    rules.push(rule(
        &["storage.k8s.io"],
        &["volumeattachments".into()],
        READ_VERBS,
    ));
    // CSI snapshot staging (`copyMethod: Snapshot`/`Clone`, ADR §3.3): read
    // StorageClasses to resolve the source PVC's provisioner (driver); read
    // VolumeSnapshotClasses to pick the driver's class + detect whether the snapshot
    // stack is installed; delete VolumeSnapshotContents on cleanup. All cluster-scoped →
    // cluster install only (a namespaced install can't stage CSI snapshots).
    rules.push(rule(
        &["storage.k8s.io"],
        &["storageclasses".into()],
        READ_VERBS,
    ));
    rules.push(rule(
        &["snapshot.storage.k8s.io"],
        &["volumesnapshotclasses".into()],
        READ_VERBS,
    ));
    // Cluster-scoped, and the reason `groupBy: VolumeGroupSnapshot` cannot work
    // on a namespaced install: resolving the class for a group capture is a
    // cluster-wide read, exactly like its per-volume counterpart above.
    rules.push(rule(
        &["groupsnapshot.storage.k8s.io"],
        &["volumegroupsnapshotclasses".into()],
        READ_VERBS,
    ));
    rules.push(rule(
        &["snapshot.storage.k8s.io"],
        &["volumesnapshotcontents".into()],
        &["get", "list", "watch", "delete"],
    ));
    // Self-managed webhook TLS (`webhook.tls.mode: self`): both halves fit a
    // ClusterRole.
    rules.extend(webhook_cert_cluster_rules());
    rules.extend(webhook_cert_secret_rules());
    // Leader election deliberately NOT here: the Lease is namespace-local, so
    // the cluster artifact pairs this ClusterRole with a small Role+RoleBinding
    // below instead of granting leases cluster-wide.

    let clusterrole = ClusterRole {
        metadata: metadata(CLUSTERROLE_NAME, None),
        rules: Some(rules),
        ..Default::default()
    };

    let sa = ServiceAccount {
        metadata: metadata(SA_NAME, Some(DEFAULT_NAMESPACE)),
        ..Default::default()
    };

    let binding = ClusterRoleBinding {
        metadata: metadata(CLUSTERROLE_NAME, None),
        role_ref: RoleRef {
            api_group: "rbac.authorization.k8s.io".to_string(),
            kind: "ClusterRole".to_string(),
            name: CLUSTERROLE_NAME.to_string(),
        },
        subjects: Some(vec![Subject {
            kind: "ServiceAccount".to_string(),
            name: SA_NAME.to_string(),
            namespace: Some(DEFAULT_NAMESPACE.to_string()),
            api_group: None,
        }]),
    };

    // Leader election: the Lease is namespace-local, so pair the ClusterRole
    // with a small Role+RoleBinding instead of a cluster-wide leases grant
    // (which would reach node-heartbeat and other controllers' Leases).
    let leader_role = Role {
        metadata: metadata(LEADER_ROLE_NAME, Some(DEFAULT_NAMESPACE)),
        rules: Some(leader_election_rules(DEFAULT_LEASE_NAME)),
    };
    let leader_binding = RoleBinding {
        metadata: metadata(LEADER_ROLE_NAME, Some(DEFAULT_NAMESPACE)),
        role_ref: RoleRef {
            api_group: "rbac.authorization.k8s.io".to_string(),
            kind: "Role".to_string(),
            name: LEADER_ROLE_NAME.to_string(),
        },
        subjects: Some(vec![Subject {
            kind: "ServiceAccount".to_string(),
            name: SA_NAME.to_string(),
            namespace: Some(DEFAULT_NAMESPACE.to_string()),
            api_group: None,
        }]),
    };

    let content = document(&[
        render(&sa)?,
        render(&clusterrole)?,
        render(&binding)?,
        render(&leader_role)?,
        render(&leader_binding)?,
    ]);
    Ok(Artifact::new(
        "rbac/operator-clusterrole.yaml".to_string(),
        content,
    ))
}

/// Generate the namespaced RBAC artifact (§4.11/§4.12 namespaced-install mode).
pub(super) fn namespaced_artifact() -> Result<Artifact> {
    // No cluster-scoped clusterrepositories. The controller still mints the mover
    // SA + RoleBinding in the (single) workload namespace, so the SA/rolebinding
    // minting rules are retained.
    let mut rules = kopia_crd_rules(false);
    rules.extend(workload_rules());
    // Self-managed webhook TLS (`webhook.tls.mode: self`): only the Secret write
    // is namespace-local and fits a Role. The cluster-scoped webhook-config patch
    // cannot live in a Role — a self-mode namespaced install pairs this Role with
    // the small ClusterRole the chart renders.
    rules.extend(webhook_cert_secret_rules());
    // Leader election Lease (lives in the release namespace, so a Role covers it).
    rules.extend(leader_election_rules(DEFAULT_LEASE_NAME));

    let role = Role {
        metadata: metadata(ROLE_NAME, Some(DEFAULT_NAMESPACE)),
        rules: Some(rules),
    };

    let sa = ServiceAccount {
        metadata: metadata(SA_NAME, Some(DEFAULT_NAMESPACE)),
        ..Default::default()
    };

    let binding = RoleBinding {
        metadata: metadata(ROLE_NAME, Some(DEFAULT_NAMESPACE)),
        role_ref: RoleRef {
            api_group: "rbac.authorization.k8s.io".to_string(),
            kind: "Role".to_string(),
            name: ROLE_NAME.to_string(),
        },
        subjects: Some(vec![Subject {
            kind: "ServiceAccount".to_string(),
            name: SA_NAME.to_string(),
            namespace: Some(DEFAULT_NAMESPACE.to_string()),
            api_group: None,
        }]),
    };

    let content = document(&[render(&sa)?, render(&role)?, render(&binding)?]);
    Ok(Artifact::new(
        "rbac/operator-role.yaml".to_string(),
        content,
    ))
}

/// Generate the cluster-scoped mover `ClusterRole`. The per-namespace
/// `kopiur-mover` ServiceAccount and its RoleBinding are minted by the controller
/// at runtime (in each mover Job's namespace), so only the role is shipped.
pub(super) fn mover_cluster_artifact() -> Result<Artifact> {
    let clusterrole = ClusterRole {
        metadata: metadata(MOVER_CLUSTERROLE_NAME, None),
        rules: Some(mover_rules(true)),
        ..Default::default()
    };
    // The dedicated snapshot-replication mover role ships alongside (same
    // runtime minting model: SA + RoleBinding created per namespace by the
    // controller, only for snapshot-replication Jobs).
    let srepl_clusterrole = ClusterRole {
        metadata: metadata(SNAPSHOT_REPLICATION_MOVER_NAME, None),
        rules: Some(snapshot_replication_mover_rules()),
        ..Default::default()
    };
    // The dedicated stream-source mover role ships alongside for the same reason:
    // `pods/exec` must never reach the SA every ordinary mover Job runs as.
    let stream_clusterrole = ClusterRole {
        metadata: metadata(STREAM_MOVER_NAME, None),
        rules: Some(stream_mover_rules(true)),
        ..Default::default()
    };
    // The dedicated central mover role: one ServiceAccount bound in many
    // namespaces, so it carries the two status subresources only.
    let central_clusterrole = ClusterRole {
        metadata: metadata(CENTRAL_MOVER_NAME, None),
        rules: Some(central_mover_rules()),
        ..Default::default()
    };
    let content = document(&[
        render(&clusterrole)?,
        render(&srepl_clusterrole)?,
        render(&stream_clusterrole)?,
        render(&central_clusterrole)?,
    ]);
    Ok(Artifact::new(
        "rbac/mover-clusterrole.yaml".to_string(),
        content,
    ))
}

/// Generate the namespaced mover `Role` (namespaced-install mode). Same minimal
/// rules as the ClusterRole MINUS `clusterrepositories/status` (see
/// [`mover_rules`] — an entry the binder can't hold trips RBAC escalation
/// prevention on the controller's runtime RoleBinding mint); the controller
/// mints the SA + RoleBinding in the workload namespace at runtime.
pub(super) fn mover_namespaced_artifact() -> Result<Artifact> {
    let role = Role {
        metadata: metadata(MOVER_ROLE_NAME, Some(DEFAULT_NAMESPACE)),
        rules: Some(mover_rules(false)),
    };
    // Same rules in both flavours: everything the snapshot-replication mover
    // touches is namespaced, so no `clusterrepositories/status`-style
    // escalation-prevention carve-out applies here.
    let srepl_role = Role {
        metadata: metadata(SNAPSHOT_REPLICATION_MOVER_NAME, Some(DEFAULT_NAMESPACE)),
        rules: Some(snapshot_replication_mover_rules()),
    };
    let stream_role = Role {
        metadata: metadata(STREAM_MOVER_NAME, Some(DEFAULT_NAMESPACE)),
        rules: Some(stream_mover_rules(false)),
    };
    let content = document(&[render(&role)?, render(&srepl_role)?, render(&stream_role)?]);
    Ok(Artifact::new("rbac/mover-role.yaml".to_string(), content))
}
