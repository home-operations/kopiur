//! Mover-pod volume shapes: where a mounted volume's data comes from
//! ([`MountSource`]), how the kopia cache / deep-verify scratch volume is
//! provisioned ([`CacheVolume`]), and their `Volume`/`VolumeMount` renderers.

use std::collections::BTreeMap;

use k8s_openapi::api::core::v1::{
    EmptyDirVolumeSource, EphemeralVolumeSource, NFSVolumeSource, PersistentVolumeClaimSpec,
    PersistentVolumeClaimTemplate, PersistentVolumeClaimVolumeSource, Volume, VolumeMount,
    VolumeResourceRequirements,
};
use k8s_openapi::apimachinery::pkg::api::resource::Quantity;

// Doc-link target only (rustdoc resolves intra-doc links in this scope).
#[cfg(doc)]
use super::build_job;

/// Where a mover-pod volume's data comes from. Mirrors `api::backend::RepoVolume`
/// / a backup source: a PVC by name, or an inline NFS export. A new variant must
/// be handled in [`build_job`]'s volume construction before it compiles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MountSource {
    /// A `PersistentVolumeClaim` in the mover's namespace.
    Pvc {
        /// Name of the `PersistentVolumeClaim` to mount.
        claim_name: String,
    },
    /// An inline NFS export, mounted with no PVC.
    Nfs {
        /// NFS server hostname or IP.
        server: String,
        /// Exported path on the NFS server.
        path: String,
    },
}

/// How the mover's writable kopia cache volume is provisioned (ADR §3.1). A new
/// variant must be handled in [`build_job`]'s cache-volume construction before it
/// compiles. `Default` = [`CacheVolume::EmptyDir`], the historical behavior.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum CacheVolume {
    /// Ephemeral and unsized: an `emptyDir` (the default; what an unset cache yields).
    #[default]
    EmptyDir,
    /// Ephemeral and sized: an inline generic ephemeral volume — a PVC bound to the
    /// pod's lifetime, auto-provisioned and auto-GC'd, honoring `capacity` (+ optional
    /// `storage_class`). Fresh each run.
    Ephemeral {
        /// PVC size (e.g. `10Gi`).
        capacity: String,
        /// StorageClass; `None` uses the cluster default.
        storage_class: Option<String>,
    },
    /// Persistent: a controller-owned PVC reused across runs (a warm kopia cache).
    /// The controller provisions/owns it; here we only mount it by name.
    Pvc {
        /// Name of the cache PVC to mount.
        claim_name: String,
    },
}

/// A volume mounted into the mover pod at a path, from either a PVC or NFS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeMountSpec {
    /// What backs the volume.
    pub source: MountSource,
    /// Absolute mount path inside the mover container.
    pub mount_path: String,
    /// Whether the mount is read-only. Drives BOTH the volume source's `readOnly` and the
    /// container `volumeMount`'s — the kubelet needs both to be false before it will apply
    /// `fsGroup`. Snapshot sources default to read-only (`Source::readOnly`).
    pub read_only: bool,
}

impl VolumeMountSpec {
    /// A PVC-backed mount.
    pub fn pvc(
        claim_name: impl Into<String>,
        mount_path: impl Into<String>,
        read_only: bool,
    ) -> Self {
        VolumeMountSpec {
            source: MountSource::Pvc {
                claim_name: claim_name.into(),
            },
            mount_path: mount_path.into(),
            read_only,
        }
    }

    /// An inline-NFS-backed mount.
    pub fn nfs(
        server: impl Into<String>,
        path: impl Into<String>,
        mount_path: impl Into<String>,
        read_only: bool,
    ) -> Self {
        VolumeMountSpec {
            source: MountSource::Nfs {
                server: server.into(),
                path: path.into(),
            },
            mount_path: mount_path.into(),
            read_only,
        }
    }

    /// Build the k8s `Volume` (named `name`) for this mount's source.
    pub(super) fn to_volume(&self, name: &str) -> Volume {
        match &self.source {
            MountSource::Pvc { claim_name } => Volume {
                name: name.to_string(),
                persistent_volume_claim: Some(PersistentVolumeClaimVolumeSource {
                    claim_name: claim_name.clone(),
                    read_only: Some(self.read_only),
                }),
                ..Default::default()
            },
            MountSource::Nfs { server, path } => Volume {
                name: name.to_string(),
                nfs: Some(NFSVolumeSource {
                    server: server.clone(),
                    path: path.clone(),
                    read_only: Some(self.read_only),
                }),
                ..Default::default()
            },
        }
    }

    /// Build the k8s `VolumeMount` (named `name`) for this mount.
    pub(super) fn to_volume_mount(&self, name: &str) -> VolumeMount {
        VolumeMount {
            name: name.to_string(),
            mount_path: self.mount_path.clone(),
            read_only: Some(self.read_only),
            ..Default::default()
        }
    }
}

/// The `Volume` source (the `name` is set by the caller) for the mover's kopia
/// cache, per the resolved [`CacheVolume`]. Exhaustive `match` so a new variant
/// must be handled before it compiles.
pub(super) fn cache_volume_source(cache: &CacheVolume) -> Volume {
    match cache {
        CacheVolume::EmptyDir => Volume {
            empty_dir: Some(EmptyDirVolumeSource::default()),
            ..Default::default()
        },
        CacheVolume::Ephemeral {
            capacity,
            storage_class,
        } => Volume {
            ephemeral: Some(EphemeralVolumeSource {
                volume_claim_template: Some(PersistentVolumeClaimTemplate {
                    metadata: None,
                    spec: PersistentVolumeClaimSpec {
                        access_modes: Some(vec!["ReadWriteOnce".to_string()]),
                        resources: Some(VolumeResourceRequirements {
                            requests: Some(BTreeMap::from([(
                                "storage".to_string(),
                                Quantity(capacity.clone()),
                            )])),
                            limits: None,
                        }),
                        storage_class_name: storage_class.clone(),
                        ..Default::default()
                    },
                }),
            }),
            ..Default::default()
        },
        CacheVolume::Pvc { claim_name } => Volume {
            persistent_volume_claim: Some(PersistentVolumeClaimVolumeSource {
                claim_name: claim_name.clone(),
                read_only: Some(false),
            }),
            ..Default::default()
        },
    }
}
