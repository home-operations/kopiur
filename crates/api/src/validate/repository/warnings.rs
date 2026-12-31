//! Non-blocking repository admission warnings.

use crate::backend::{Backend, RepoVolume};
use crate::common::MoverDefaults;

/// The actionable admission warning for an inline-NFS filesystem repo whose
/// `moverDefaults` grant write access only via `fsGroup`. **`fsGroup` is silently
/// ignored on NFS** (the kubelet doesn't recursively chown in-tree NFS mounts), so
/// the mover/server/bootstrap reach the export as the unprivileged uid and the
/// repo `connect`/`create` fails with `permission denied`. Non-blocking (a user
/// fixing it NAS-side via Mapall can ignore it). Kept short for the admission
/// response (kube truncates very long warnings).
pub const NFS_FSGROUP_WARNING: &str = "NFS filesystem repo: fsGroup is ignored on NFS. \
     Fix: grant the mover write access via moverDefaults.podSecurityContext.supplementalGroups \
     (with a group-writable export), securityContext.runAsUser, or NAS-side Mapall";

/// The actionable admission warning for an S3 backend pairing `tls.caBundleRef`
/// with `tls.insecureSkipVerify: true`: kopia's `--disable-tls-verification`
/// wins, so the referenced CA bundle is ignored while insecureSkipVerify is set.
/// Deliberately a WARNING, never a hard error — the `ClusterRepository` and
/// `RepositoryReplication` reconcilers defensively re-validate the FULL spec on
/// every reconcile and hard-error on failure, so promoting this combination to
/// an error would brick every already-persisted CR carrying it on operator
/// upgrade, with no admission request in flight for a user to react to. (The
/// `caBundleRef` + `disableTls` contradiction IS a hard error, but only because
/// `caBundleRef` never worked at all before this validation existed — no
/// working CR can carry it.) Kept short for the admission response (kube
/// truncates very long warnings).
pub const S3_TLS_SKIP_VERIFY_WARNING: &str = "s3 tls: caBundleRef is ignored while \
     insecureSkipVerify is set; remove insecureSkipVerify once the CA bundle works";

/// Whether `moverDefaults` configures an NFS-effective write identity — i.e. a
/// `runAsUser` (container or pod) that owns the export, or a `supplementalGroups`
/// the export is group-writable by. `fsGroup` deliberately does **not** count: it
/// is a no-op on NFS.
fn nfs_write_identity_configured(mover_defaults: Option<&MoverDefaults>) -> bool {
    let Some(md) = mover_defaults else {
        return false;
    };
    let container_uid = md.security_context.as_ref().and_then(|sc| sc.run_as_user);
    let pod_uid = md
        .pod_security_context
        .as_ref()
        .and_then(|psc| psc.run_as_user);
    let suppl_groups = md
        .pod_security_context
        .as_ref()
        .and_then(|psc| psc.supplemental_groups.as_ref())
        .is_some_and(|g| !g.is_empty());
    container_uid.is_some() || pod_uid.is_some() || suppl_groups
}

/// Non-blocking admission warnings for a `Repository`/`ClusterRepository`. Shared
/// by both handlers (the rules can't fork). Today: the inline-NFS + `fsGroup`-only
/// footgun (see [`NFS_FSGROUP_WARNING`]) and the S3 `caBundleRef` +
/// `insecureSkipVerify` shadowing (see [`S3_TLS_SKIP_VERIFY_WARNING`]). Takes the
/// resolved `backend` + `moverDefaults` so it serves both kinds without
/// re-deriving them.
pub fn repository_warnings(
    backend: &Backend,
    mover_defaults: Option<&MoverDefaults>,
) -> Vec<String> {
    let mut warnings = Vec::new();
    match backend {
        Backend::Filesystem(fs) => {
            let inline_nfs = match &fs.volume {
                Some(RepoVolume::Nfs(_)) => true,
                Some(RepoVolume::Pvc(_)) | None => false,
            };
            if inline_nfs && !nfs_write_identity_configured(mover_defaults) {
                warnings.push(NFS_FSGROUP_WARNING.to_string());
            }
        }
        Backend::S3(s3) => {
            if s3
                .tls
                .as_ref()
                .is_some_and(|t| t.ca_bundle_ref.is_some() && t.insecure_skip_verify)
            {
                warnings.push(S3_TLS_SKIP_VERIFY_WARNING.to_string());
            }
        }
        Backend::Azure(_)
        | Backend::Gcs(_)
        | Backend::B2(_)
        | Backend::Sftp(_)
        | Backend::WebDav(_)
        | Backend::Rclone(_)
        | Backend::Gdrive(_)
        | Backend::KopiaServer(_) => {}
    }
    warnings
}
