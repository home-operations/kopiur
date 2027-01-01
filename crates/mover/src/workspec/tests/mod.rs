use std::collections::BTreeMap;

use super::*;

mod blob_retention;
mod bootstrap_ops;
mod connect_backends;
mod epoch_drift;
mod golden_direct;
mod maintenance_ops;
mod operation_shape;
mod policy_args;
mod replicate_ops;
mod restore_ops;
mod seed_ops;
mod server_connect;
mod snapshot_delete_ops;
mod snapshot_ops;
mod verify_ops;

fn sample_identity() -> ResolvedIdentity {
    ResolvedIdentity {
        username: "mydb".into(),
        hostname: "prod".into(),
        source_path: "/pvc/mydb".into(),
    }
}

fn sample_target() -> TargetRef {
    TargetRef {
        api_version: "kopiur.home-operations.com/v1alpha1".into(),
        kind: "Snapshot".into(),
        name: "mydb-20260601".into(),
        namespace: "prod".into(),
        claim_key: None,
    }
}

fn roundtrip(spec: &MoverWorkSpec) -> MoverWorkSpec {
    let json = serde_json::to_string_pretty(spec).unwrap();
    serde_json::from_str(&json).unwrap()
}

fn sample_snapshot_replicate_op() -> SnapshotReplicateOp {
    SnapshotReplicateOp {
        destination: DirectConnect::S3 {
            bucket: "offsite".into(),
            endpoint: Some("https://minio.remote".into()),
            prefix: Some("copies/".into()),
            region: None,
            disable_tls: false,
            disable_tls_verification: false,
            ca_bundle_pem: None,
            ambient_credentials: false,
        },
        destination_repository: ReplicationRepositoryRef {
            kind: "ClusterRepository".into(),
            name: "offsite".into(),
            namespace: None,
            uid: "dest-uid-1".into(),
            unique_id: None,
        },
        source_repository: ReplicationSourceRef {
            kind: "Repository".into(),
            name: "nas-primary".into(),
            namespace: Some("backups".into()),
        },
        include: vec![IdentityMatcherSpec {
            username: Some("my*".into()),
            hostname: None,
            source_path: None,
        }],
        exclude: vec![IdentityMatcherSpec {
            username: None,
            hostname: Some("staging".into()),
            source_path: None,
        }],
        latest_only: true,
        parallel: Some(4),
        policies: PolicyCopyModeSpec::Copy,
        pruning: PruningSpec::Retention(ReplicationRetentionSpec {
            keep_daily: Some(7),
            keep_weekly: Some(4),
            ..Default::default()
        }),
        destination_throttle: ThrottleSpec {
            upload_bytes_per_second: Some(5 * 1024 * 1024),
            write_ops_per_second: Some(50),
            ..Default::default()
        },
    }
}
