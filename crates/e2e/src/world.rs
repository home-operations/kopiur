//! `World`: the declarative provisioning entry point for the e2e scenarios.
//!
//! A test states *what cluster state it requires* as data — `world.ensure(&[Need::Minio])`
//! — and the harness builds it idempotently. [`Need`] is an exhaustive enum, so a
//! new requirement forces a new `match` arm. Each branch is guarded by a
//! per-process `OnceCell`, so the (idempotent) work runs at most once per test
//! binary; re-runs across the six binaries are cheap (SSA no-ops + waits that
//! return immediately when already satisfied).
//!
//! The host-level mirror — the kind cluster, the loaded images, the node-side
//! hostPath dirs ([`consts::HOSTPATH_REPO`]/`SRC`/`RO_REPO`), and the helm
//! install — is owned by the mise `e2e-*` tasks, NOT this module.

use anyhow::Result;
use kube::Client;
use tokio::sync::OnceCell;

use crate::apply::{Fixture, apply_all};
use crate::kopia_server::KopiaServer;
use crate::{builders, consts, ensure_namespace, try_client, ui};

mod backends;
mod kopia_server;
mod minio;
mod tls;

use minio::s3_creds;

/// A cluster prerequisite a scenario declares. New requirement ⇒ new variant ⇒
/// every `match` over `Need` must account for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// hostPath repo/src PVs+PVCs, a restore-destination PVC, and the
    /// filesystem-backend credentials Secret, in the operator namespace.
    Filesystem,
    /// A running MinIO (Deployment+Service) with the S3 buckets created and the
    /// good/bad S3 credential Secrets, in the operator namespace.
    Minio,
    /// A SECOND MinIO (`minio-tls`) serving **HTTPS** with a leaf cert minted at
    /// test runtime from a throwaway private CA (rcgen): the serving Secret
    /// (`minio-tls-certs`), the CA ConfigMap (`minio-ca`, key `ca.crt`) in the
    /// operator namespace (where the scenario's Repository CR lives — the
    /// controller resolves `tls.caBundleRef` from the repository's namespace),
    /// and its own bucket created over HTTPS. Implies [`Need::Minio`] for the
    /// shared `kopia-s3-creds` Secret (root user/password are identical).
    MinioTls,
    /// The workload namespace with its own source PV/PVC and S3 credentials
    /// (implies [`Need::Minio`], since those creds target MinIO).
    WorkloadNs,
    /// The credential-projection workload namespace: its own source PV/PVC but
    /// DELIBERATELY no credentials Secret, so a mover there can only run if the
    /// operator projects the repository's Secret in. Implies [`Need::Minio`].
    ProjectionNs,
    /// A running SFTP server (atmoz/sftp) with a fixed host key + the client's
    /// authorized key, and the SFTP credentials Secret (private key + known_hosts)
    /// the mover reads. Implies [`Need::Filesystem`] for a backup source PVC.
    Sftp,
    /// A running WebDAV server (basic auth) and the WebDAV credentials Secret.
    /// Implies [`Need::Filesystem`] for a backup source PVC.
    WebDav,
    /// A running HTTP header-echo receiver (`mendhak/http-https-echo`) that logs
    /// every request's headers as JSON — the in-cluster target for the
    /// `httpRequest`-hook headers e2e (#290). No credentials Secret (the echo
    /// needs none); implies [`Need::Filesystem`] for a backup source PVC.
    HttpEcho,
    /// The rclone credentials Secret (an `rclone.conf` whose `s3` remote points at
    /// the in-cluster MinIO). Implies [`Need::Minio`].
    Rclone,
    /// A running in-cluster NFS server (exports `/exports`) plus the NFS repo
    /// credentials Secret (just `KOPIA_PASSWORD`). Backs both an inline-NFS
    /// filesystem repo and an NFS backup source. Implies [`Need::Filesystem`] for
    /// the backup source/restore-destination PVCs the scenarios reuse.
    Nfs,
    /// The error-handling source PV/PVC over the node-seeded `src-eh` dir (one
    /// root-owned, mode-0000 file) for the `errorHandling.ignoreFileErrors` e2e.
    /// Implies [`Need::Filesystem`] for the shared credentials Secret.
    ErrorSource,
    /// The web console's two test subjects, as a real administrator would grant
    /// them: `e2e-editor` bound to `kopiur-ui-user` cluster-wide and to
    /// `kopiur-ui-browse` in the operator namespace **only**, and `e2e-nobody`
    /// bound to nothing at all.
    ///
    /// `e2e-nobody` is provisioned by being *absent* — there is no object to
    /// create for "this person may do nothing". That is the point of the pair: a
    /// suite that only binds the permitted subject proves half an authorization
    /// system. Implies [`Need::Filesystem`] for the repo/source PVCs the console
    /// scenarios browse.
    UiSubjects,
    /// A real `kopia server` with its own repository, certificate and users, for
    /// `backend.kopiaServer`. Reach it through [`World::kopia_server`]; see
    /// [`crate::kopia_server`]. Implies [`Need::Filesystem`] for the backup source and
    /// restore destination.
    KopiaServer,
}

/// Handle to a reachable cluster plus per-`Need` idempotency latches.
pub struct World {
    client: Client,
    fs: OnceCell<()>,
    minio: OnceCell<()>,
    minio_tls: OnceCell<()>,
    workload_ns: OnceCell<()>,
    projection_ns: OnceCell<()>,
    sftp: OnceCell<()>,
    webdav: OnceCell<()>,
    http_echo: OnceCell<()>,
    rclone: OnceCell<()>,
    /// Holds the nfs `Service` ClusterIP once provisioned — the in-tree NFS
    /// volume is mounted by the kubelet in the node's host netns, which cannot
    /// resolve cluster Service DNS, so scenarios address the server by IP.
    nfs: OnceCell<String>,
    error_source: OnceCell<()>,
    ui_subjects: OnceCell<()>,
    kopia_server: OnceCell<KopiaServer>,
}

impl World {
    /// Connect to the cluster, or `None` (printing a skip notice) when none is
    /// reachable — so an `--features e2e` run is a graceful no-op off-cluster.
    pub async fn connect() -> Option<World> {
        let client = try_client().await?;
        Some(World {
            client,
            fs: OnceCell::new(),
            minio: OnceCell::new(),
            minio_tls: OnceCell::new(),
            workload_ns: OnceCell::new(),
            projection_ns: OnceCell::new(),
            sftp: OnceCell::new(),
            webdav: OnceCell::new(),
            http_echo: OnceCell::new(),
            rclone: OnceCell::new(),
            nfs: OnceCell::new(),
            error_source: OnceCell::new(),
            ui_subjects: OnceCell::new(),
            kopia_server: OnceCell::new(),
        })
    }

    /// The underlying kube client (for the scenario's own CR operations).
    pub fn client(&self) -> &Client {
        &self.client
    }

    /// The address scenarios must use for the NFS server's `volume.nfs.server` /
    /// `source.nfs.server`: the nfs `Service` ClusterIP, resolved when
    /// [`Need::Nfs`] was provisioned. The in-tree NFS volume is mounted by the
    /// kubelet in the node's host network namespace, which has no cluster DNS, so
    /// the FQDN ([`consts::NFS_HOST`]) fails with `Failed to resolve server` —
    /// the ClusterIP is routable from the node via kube-proxy.
    ///
    /// Panics if called before `ensure(&[Need::Nfs])`.
    pub fn nfs_host(&self) -> &str {
        self.nfs
            .get()
            .expect("nfs_host() called before ensure(&[Need::Nfs]) provisioned the NFS server")
    }

    /// The kopia server fixture.
    ///
    /// Panics if called before `ensure(&[Need::KopiaServer])`.
    pub fn kopia_server(&self) -> &KopiaServer {
        self.kopia_server
            .get()
            .expect("kopia_server() called before ensure(&[Need::KopiaServer])")
    }

    /// Ensure every declared prerequisite exists (idempotent, deduped).
    pub async fn ensure(&self, needs: &[Need]) -> Result<()> {
        for need in needs {
            match need {
                Need::Filesystem => {
                    self.fs.get_or_try_init(|| self.ensure_filesystem()).await?;
                }
                Need::Minio => {
                    self.minio.get_or_try_init(|| self.ensure_minio()).await?;
                }
                Need::MinioTls => {
                    self.minio_tls
                        .get_or_try_init(|| self.ensure_minio_tls())
                        .await?;
                }
                Need::WorkloadNs => {
                    self.workload_ns
                        .get_or_try_init(|| self.ensure_workload_ns())
                        .await?;
                }
                Need::ProjectionNs => {
                    self.projection_ns
                        .get_or_try_init(|| self.ensure_projection_ns())
                        .await?;
                }
                Need::Sftp => {
                    self.sftp.get_or_try_init(|| self.ensure_sftp()).await?;
                }
                Need::WebDav => {
                    self.webdav.get_or_try_init(|| self.ensure_webdav()).await?;
                }
                Need::HttpEcho => {
                    self.http_echo
                        .get_or_try_init(|| self.ensure_http_echo())
                        .await?;
                }
                Need::Rclone => {
                    self.rclone.get_or_try_init(|| self.ensure_rclone()).await?;
                }
                Need::Nfs => {
                    self.nfs.get_or_try_init(|| self.ensure_nfs()).await?;
                }
                Need::KopiaServer => {
                    self.kopia_server
                        .get_or_try_init(|| self.ensure_kopia_server())
                        .await?;
                }
                Need::UiSubjects => {
                    // Implies Filesystem (the repo/source PVCs and the creds
                    // Secret) — the same direct latch the other implied needs
                    // use, rather than async recursion.
                    self.fs.get_or_try_init(|| self.ensure_filesystem()).await?;
                    self.ui_subjects
                        .get_or_try_init(|| self.ensure_ui_subjects())
                        .await?;
                }
                Need::ErrorSource => {
                    // Implies Filesystem (the shared creds Secret) — same direct
                    // latch the other implied needs use (no async recursion).
                    self.fs.get_or_try_init(|| self.ensure_filesystem()).await?;
                    self.error_source
                        .get_or_try_init(|| self.ensure_error_source())
                        .await?;
                }
            }
        }
        Ok(())
    }

    /// The `src-eh` source PV/PVC (operator namespace) over the node-seeded dir
    /// holding the deliberately unreadable file.
    /// Bind the console's human roles to the permitted test subject, exactly as
    /// `docs/src/content/docs/ui.mdx` tells an administrator to.
    ///
    /// Two bindings, two shapes, on purpose:
    ///
    /// * `kopiur-ui-user` cluster-wide, because the console is a fleet view;
    /// * `kopiur-ui-browse` as a **namespaced** RoleBinding in the operator
    ///   namespace, because that grant hands the subject that namespace's
    ///   repository credentials — a session pod loads them from its environment
    ///   and `pods/exec create` cannot be narrowed to one pod by RBAC. Binding it
    ///   cluster-wide here would quietly make the suite prove something safer than
    ///   what it documents.
    ///
    /// There is deliberately no third binding: `e2e-nobody` exists precisely so a
    /// refusal can be asserted against a subject the apiserver has never heard of.
    async fn ensure_ui_subjects(&self) -> Result<()> {
        let fixtures: Vec<Fixture> = vec![
            builders::cluster_role_binding_for_user(
                consts::UI_USER_BINDING,
                consts::UI_USER_ROLE,
                ui::EDITOR_USER,
            )
            .into(),
            builders::role_binding_for_user(
                consts::OPERATOR_NS,
                consts::UI_BROWSE_BINDING,
                consts::UI_BROWSE_ROLE,
                ui::EDITOR_USER,
            )
            .into(),
        ];
        apply_all(&self.client, &fixtures).await
    }

    async fn ensure_error_source(&self) -> Result<()> {
        let fixtures: Vec<Fixture> = vec![
            builders::hostpath_pv(consts::PV_SRC_EH, consts::HOSTPATH_SRC_EH, "1Gi").into(),
            builders::static_pvc(
                consts::OPERATOR_NS,
                consts::PVC_SRC_EH,
                consts::PV_SRC_EH,
                "1Gi",
            )
            .into(),
        ];
        apply_all(&self.client, &fixtures).await
    }

    async fn ensure_filesystem(&self) -> Result<()> {
        let fixtures: Vec<Fixture> = vec![
            builders::hostpath_pv(consts::PV_REPO, consts::HOSTPATH_REPO, "1Gi").into(),
            builders::hostpath_pv(consts::PV_SRC, consts::HOSTPATH_SRC, "1Gi").into(),
            builders::static_pvc(
                consts::OPERATOR_NS,
                consts::PVC_REPO,
                consts::PV_REPO,
                "1Gi",
            )
            .into(),
            builders::static_pvc(consts::OPERATOR_NS, consts::PVC_SRC, consts::PV_SRC, "1Gi")
                .into(),
            builders::dynamic_pvc(consts::OPERATOR_NS, consts::PVC_DST, "1Gi").into(),
            builders::opaque_secret(
                consts::OPERATOR_NS,
                consts::SECRET_FS_CREDS,
                &[(consts::KEY_KOPIA_PASSWORD, consts::KOPIA_PASSWORD)],
            )
            .into(),
        ];
        apply_all(&self.client, &fixtures).await
    }

    async fn ensure_workload_ns(&self) -> Result<()> {
        // The workload-namespace S3 creds target MinIO, so it must exist first.
        // Drive the MinIO cell directly (not via `ensure`) to avoid a recursive
        // `async fn` cycle while still deduping through the same latch.
        self.minio.get_or_try_init(|| self.ensure_minio()).await?;
        ensure_namespace(&self.client, consts::WORKLOAD_NS).await?;
        let fixtures: Vec<Fixture> = vec![
            builders::hostpath_pv(consts::PV_SRC_XNS, consts::HOSTPATH_SRC, "1Gi").into(),
            builders::static_pvc(
                consts::WORKLOAD_NS,
                consts::PVC_SRC,
                consts::PV_SRC_XNS,
                "1Gi",
            )
            .into(),
            builders::opaque_secret(consts::WORKLOAD_NS, consts::SECRET_S3_CREDS, &s3_creds())
                .into(),
        ];
        apply_all(&self.client, &fixtures).await
    }

    /// The credential-projection namespace: a source PV/PVC over the same node
    /// source dir as the other namespaces, but NO credentials Secret — the whole
    /// point is that a mover there has nothing to load via envFrom unless the
    /// operator projects the repository's Secret in (`spec.credentialProjection`).
    async fn ensure_projection_ns(&self) -> Result<()> {
        self.minio.get_or_try_init(|| self.ensure_minio()).await?;
        ensure_namespace(&self.client, consts::PROJECTION_NS).await?;
        let fixtures: Vec<Fixture> = vec![
            builders::hostpath_pv(consts::PV_SRC_PROJ, consts::HOSTPATH_SRC, "1Gi").into(),
            builders::static_pvc(
                consts::PROJECTION_NS,
                consts::PVC_SRC,
                consts::PV_SRC_PROJ,
                "1Gi",
            )
            .into(),
            // A dynamically-provisioned restore destination (the projection Restore
            // scenario restores a snapshot into it).
            builders::dynamic_pvc(consts::PROJECTION_NS, consts::PVC_DST, "1Gi").into(),
        ];
        apply_all(&self.client, &fixtures).await
    }
}
