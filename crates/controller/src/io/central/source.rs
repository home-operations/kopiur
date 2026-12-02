//! The source a central mover backs up: which shapes central execution
//! supports, where it mounts them, and the staged PVC's cross-namespace
//! `dataSourceRef`.

use super::*;

use k8s_openapi::api::core::v1::{PersistentVolumeClaim, TypedObjectReference};

use kopiur_api::CopyMethod;

use crate::io::staging::SNAPSHOT_GROUP;

/// Where a central mover pod mounts its source volume, whatever the source is.
///
/// A central mover pod holds the shared repository credentials, so nothing a
/// tenant writes may decide where a volume is mounted in it: a volume mounted
/// over the mover's own binaries would run tenant code with those credentials.
/// The path kopia RECORDS is separate (the identity's `sourcePath`, passed as
/// `--override-source`), so a `sourcePathOverride` and the default
/// `/pvc/<name>` are recorded exactly as an in-namespace run records them.
pub const CENTRAL_SOURCE_MOUNT_PATH: &str = "/source";

/// **Pure.** Whether two absolute mount paths overlap: they are the same
/// directory, or one is inside the other. Compared by whole path segments, so
/// `/source` and `/sources` do not overlap. Empty and `.` segments are
/// dropped first (`/./source//repo` is `/source/repo`). A path with a `..`
/// segment is not resolved: it is reported as overlapping, because what it
/// names depends on the directories around it.
pub fn mount_paths_overlap(a: &str, b: &str) -> bool {
    let segments = |p: &str| -> Vec<String> {
        p.split('/')
            .filter(|s| !s.is_empty() && *s != ".")
            .map(str::to_string)
            .collect()
    };
    let (a, b) = (segments(a), segments(b));
    if a.iter().chain(&b).any(|s| s == "..") {
        return true;
    }
    let shared = a.len().min(b.len());
    a[..shared] == b[..shared]
}

/// Why a filesystem repository mounted at `repo_path` cannot serve a central
/// backup, if it cannot: the mover pod mounts the repository volume there and
/// the source at [`CENTRAL_SOURCE_MOUNT_PATH`], and Kubernetes rejects a pod
/// whose two mounts overlap.
pub fn central_repo_mount_refusal(
    repo_path: Option<&str>,
    repository: &str,
) -> Option<(&'static str, String)> {
    let repo_path = repo_path.filter(|p| mount_paths_overlap(p, CENTRAL_SOURCE_MOUNT_PATH))?;
    Some((
        REASON_CENTRAL_UNSUPPORTED,
        format!(
            "ClusterRepository `{repository}` sets `execution.mode: Central` and keeps its \
             filesystem repository at `{repo_path}`, which overlaps `{CENTRAL_SOURCE_MOUNT_PATH}`, \
             the path a central mover pod mounts its source at. Fix: use a filesystem path \
             outside `{CENTRAL_SOURCE_MOUNT_PATH}` for the repository, or remove `execution` \
             from the ClusterRepository. The next scheduled run (or a new Snapshot) retries"
        ),
    ))
}

/// The shape of the source one run backs up, as far as central execution cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CentralSource {
    /// A single PVC.
    Pvc,
    /// A PVC that is a member of a `groupBy: VolumeGroupSnapshot` consistency
    /// group.
    GroupMember,
    /// An NFS export, which the mover pod itself would mount.
    Nfs,
    /// A `stream` source (the mover execs into a workload pod).
    Stream,
    /// Nothing to back up: a `pvcSelector` source with no PVC pinned.
    Nothing,
}

impl CentralSource {
    /// Classify the source one run covers. `grouped` is whether the `Snapshot`
    /// is a member of a consistency group.
    pub fn of(source: &kopiur_api::expand::EffectiveSource, grouped: bool) -> CentralSource {
        if source.stream.is_some() {
            CentralSource::Stream
        } else if source.pvc.is_some() {
            if grouped {
                CentralSource::GroupMember
            } else {
                CentralSource::Pvc
            }
        } else if source.nfs_path.is_some() {
            CentralSource::Nfs
        } else {
            CentralSource::Nothing
        }
    }
}

/// Why this source cannot be backed up centrally, if it cannot. A PVC crosses
/// namespaces as a CSI snapshot or a CSI clone. What is left cannot leave the
/// workload namespace, or must not, and refusing it is what keeps a `Central`
/// repository from quietly running a mover there after all.
pub fn central_source_refusal(
    copy_method: CopyMethod,
    source: CentralSource,
    repository: &str,
) -> Option<(&'static str, String)> {
    let why = match (source, copy_method) {
        (
            CentralSource::Pvc | CentralSource::GroupMember,
            CopyMethod::Snapshot | CopyMethod::Clone,
        ) => return None,
        // Technically a pod in any namespace can mount an NFS export. That is
        // the problem: the workload namespace's Pod Security level may forbid
        // `nfs` volumes (the `restricted` level does), and a mover pod in the
        // operator namespace is not subject to it. A tenant could have it mount
        // any export the nodes can reach, then restore that data to themselves.
        (CentralSource::Nfs, _) => {
            "an NFS source is mounted by the mover pod itself, and in the operator namespace \
             that mount would bypass the Pod Security rules of the workload namespace"
        }
        (CentralSource::Pvc | CentralSource::GroupMember, CopyMethod::Direct) => {
            "`copyMethod: Direct` mounts the live source PVC, and a pod can only mount a PVC of \
             its own namespace"
        }
        (CentralSource::Stream, _) => {
            "a `stream` source runs a command inside a workload pod, which a central mover does \
             not do"
        }
        (CentralSource::Nothing, _) => "the source names no PVC and no NFS export",
    };
    Some((
        REASON_CENTRAL_UNSUPPORTED,
        format!(
            "ClusterRepository `{repository}` sets `execution.mode: Central`, which backs up a \
             PVC under `copyMethod: Snapshot` or `Clone`; {why}. Fix: change \
             the source or the copy method, or point this SnapshotPolicy at a repository \
             without `execution.mode: Central`. The next scheduled run (or a new Snapshot) \
             retries"
        ),
    ))
}

/// The object in the workload namespace that a central staged PVC is filled
/// from, through a cross-namespace `dataSourceRef`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrossNamespaceSource<'a> {
    /// A CSI `VolumeSnapshot` of the source PVC (`copyMethod: Snapshot`).
    VolumeSnapshot(&'a str),
    /// The source PVC itself, as a CSI clone (`copyMethod: Clone`).
    Pvc(&'a str),
}

impl CrossNamespaceSource<'_> {
    /// The API group, as a `ReferenceGrant` writes it (`""` is the core group).
    pub fn group(&self) -> &'static str {
        match self {
            CrossNamespaceSource::VolumeSnapshot(_) => SNAPSHOT_GROUP,
            CrossNamespaceSource::Pvc(_) => "",
        }
    }

    /// The kind.
    pub fn kind(&self) -> &'static str {
        match self {
            CrossNamespaceSource::VolumeSnapshot(_) => "VolumeSnapshot",
            CrossNamespaceSource::Pvc(_) => "PersistentVolumeClaim",
        }
    }

    /// The object's name.
    pub fn name(&self) -> &str {
        match self {
            CrossNamespaceSource::VolumeSnapshot(name) | CrossNamespaceSource::Pvc(name) => name,
        }
    }

    /// The `dataSourceRef` a claim in another namespace uses to name this
    /// object in `source_ns`. The core group is written as an absent
    /// `apiGroup`, which is how the API server and the CSI provisioner read it.
    pub fn data_source_ref(&self, source_ns: &str) -> TypedObjectReference {
        TypedObjectReference {
            api_group: match self {
                CrossNamespaceSource::VolumeSnapshot(_) => Some(SNAPSHOT_GROUP.to_string()),
                CrossNamespaceSource::Pvc(_) => None,
            },
            kind: self.kind().to_string(),
            name: self.name().to_string(),
            namespace: Some(source_ns.to_string()),
        }
    }
}

/// Turn a staged PVC built for the `Snapshot`'s own namespace into its central
/// form: the data source becomes a cross-namespace `dataSourceRef` to `source`
/// in `source_ns`, and ownership moves from an owner reference to the central
/// marks. `dataSource` is cleared because the API server rejects a claim that
/// sets it together with `dataSourceRef.namespace`.
pub fn centralize_staged_pvc(
    pvc: &mut PersistentVolumeClaim,
    source_ns: &str,
    source: CrossNamespaceSource<'_>,
    snapshot_name: &str,
    uid: &str,
) {
    mark_central(&mut pvc.metadata, source_ns, snapshot_name, uid);
    if let Some(spec) = pvc.spec.as_mut() {
        spec.data_source = None;
        spec.data_source_ref = Some(source.data_source_ref(source_ns));
    }
}

/// Whether the claim the API server STORED still points at `source` in
/// `source_ns`. `false` means the `CrossNamespaceVolumeDataSource` feature gate
/// is off on kube-apiserver, which clears the reference and leaves a claim for
/// an empty volume.
pub fn cross_namespace_ref_survived(
    stored: &PersistentVolumeClaim,
    source_ns: &str,
    source: CrossNamespaceSource<'_>,
) -> bool {
    stored
        .spec
        .as_ref()
        .and_then(|s| s.data_source_ref.as_ref())
        .is_some_and(|r| {
            r.kind == source.kind()
                && r.name == source.name()
                && r.namespace.as_deref() == Some(source_ns)
        })
}

/// The message for a staged PVC whose cross-namespace reference was dropped.
pub fn cross_namespace_disabled_message(namespace: &str, pvc: &str) -> String {
    format!(
        "kube-apiserver dropped the cross-namespace `dataSourceRef` of staged PVC \
         `{namespace}/{pvc}`, so it would have been an empty volume; the PVC was deleted and no \
         backup was taken. The `CrossNamespaceVolumeDataSource` feature gate is off. Fix: enable \
         `CrossNamespaceVolumeDataSource=true` on kube-apiserver and kube-controller-manager, and \
         pass `--feature-gates=CrossNamespaceVolumeDataSource=true` to the CSI driver's \
         external-provisioner; or remove `execution` from the ClusterRepository. The next \
         scheduled run (or a new Snapshot) retries"
    )
}
