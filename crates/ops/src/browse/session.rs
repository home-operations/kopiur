//! The in-cluster browse session pod and its read-only exec transport.
//!
//! A mover `Job` (built with the same pure builders the operator uses) connects
//! to the repository **read-only**, signals readiness, and idles for its TTL;
//! callers exec the closed [`SessionCmd`](kopiur_kopia::SessionCmd) surface into
//! it. One warm session per repository — repeated `ls`/`cat` reuse it instantly.

use std::collections::BTreeMap;
use std::time::Duration;

use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::{ConfigMap, Pod};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference;
use kube::ResourceExt;
use kube::api::{Api, AttachParams, DeleteParams, ListParams, LogParams, PostParams};
use tokio::io::AsyncReadExt;

use kopiur_api::common::{MoverDefaults, RepositoryKind};
use kopiur_api::consts::{
    SESSION_BROWSE, SESSION_CREDS_LABEL, SESSION_CREDS_PROJECTED, SESSION_CREDS_REFUSED_ANNOTATION,
    SESSION_LABEL, SESSION_REPO_LABEL, SESSION_SNAPSHOT_ANNOTATION,
};
use kopiur_kopia::SessionCmd;
use kopiur_mover::jobs::{self, JobLimits, MoverJobInputs, VolumeMountSpec};
use kopiur_mover::repo_meta::{
    backend_to_repository_connect, filesystem_repo_mount_source, filesystem_repo_path,
};
use kopiur_mover::workspec::{
    BrowseSessionOp, MoverWorkSpec, Operation, ResolvedIdentity, TargetRef,
};

use super::resolve::{BrowseTarget, RepoHandle, SessionCreds, session_creds};
use crate::ctx::OpsCtx;
use crate::error::{OpsError, classify_kube};

/// The kopia binary inside the mover image (distroless: fixed path, no PATH).
pub const SESSION_KOPIA_BIN: &str = "/usr/local/bin/kopia";
/// The mover binary inside the image, re-invoked by the readinessProbe.
pub const SESSION_MOVER_BIN: &str = "/usr/local/bin/kopiur-mover";
/// The upstream label the Job controller stamps on its pods.
const JOB_NAME_LABEL: &str = "batch.kubernetes.io/job-name";
/// How long `ensure` waits for the session pod to become Ready. Covers image
/// pull + scheduling + a cold object-store connect; the pod's own probe budget
/// (2s × 60) sits inside this.
const READY_WAIT: Duration = Duration::from_secs(300);
/// The env var on the controller Deployment naming the mover image (mirrors
/// `kopiur_controller::config::MOVER_IMAGE_ENV` without a controller dep).
const MOVER_IMAGE_ENV: &str = "KOPIUR_MOVER_IMAGE";
/// The env var on the controller Deployment listing the mover pods'
/// `imagePullSecrets` names, comma-separated (mirrors
/// `kopiur_controller::config::MOVER_IMAGE_PULL_SECRETS_ENV`, #579).
const MOVER_IMAGE_PULL_SECRETS_ENV: &str = "KOPIUR_MOVER_IMAGE_PULL_SECRETS";
/// The chart labels identifying THE controller Deployment. Shared by the
/// mover-image lookup ([`resolve_mover_image`]) and the operator-namespace
/// discovery ([`super::resolve::resolve_ca_bundle`]); both demand exactly one
/// match cluster-wide and fail closed otherwise.
pub const CONTROLLER_DEPLOYMENT_SELECTOR: &str =
    "app.kubernetes.io/name=kopiur,app.kubernetes.io/component=controller";

/// Which mover image a session pod runs. Exhaustive: a caller that already
/// knows the image (a server told its own image by the chart) pins it; one that
/// does not (the CLI) asks for the fail-closed discovery below.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MoverImageSource {
    /// A pinned image (and its pull secrets), used verbatim.
    Fixed(MoverImage),
    /// Read both from the single controller Deployment's `KOPIUR_MOVER_IMAGE`
    /// and `KOPIUR_MOVER_IMAGE_PULL_SECRETS`.
    DiscoverFromControllerDeployment,
}

/// The mover image a session pod runs, plus the registry Secret NAMES set as
/// its `imagePullSecrets` (the same list the operator stamps on its own
/// movers). The names resolve in the session pod's namespace — nothing is
/// copied — so each Secret must exist there. Empty → no `imagePullSecrets`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoverImage {
    /// The image reference.
    pub image: String,
    /// `imagePullSecrets` names, in order, deduplicated.
    pub pull_secrets: Vec<String>,
}

impl From<&str> for MoverImage {
    /// An image with no pull secrets (a public registry).
    fn from(image: &str) -> Self {
        MoverImage {
            image: image.to_string(),
            pull_secrets: Vec::new(),
        }
    }
}

/// **Pure.** The image when the caller already knows it, or `None` when the
/// cluster must be asked. Split out of the async resolver so the "does this
/// bypass the cluster lookup?" decision is exhaustive over
/// [`MoverImageSource`] and directly testable — a new variant that silently
/// fell through to discovery would be a fail-open change to a fail-closed path.
pub fn pinned_mover_image(source: &MoverImageSource) -> Option<&MoverImage> {
    match source {
        MoverImageSource::Fixed(pinned) => Some(pinned),
        MoverImageSource::DiscoverFromControllerDeployment => None,
    }
}

/// Parse a comma-separated `KOPIUR_MOVER_IMAGE_PULL_SECRETS` value into
/// [`MoverImage::pull_secrets`] names — re-exported so a caller that pins the
/// image (the console) parses exactly like the operator does.
pub use kopiur_mover::jobs::parse_image_pull_secret_names;

/// **Pure.** The session pod's `imagePullSecrets` references for `mover`.
pub fn session_pull_secrets(
    mover: &MoverImage,
) -> Vec<k8s_openapi::api::core::v1::LocalObjectReference> {
    jobs::image_pull_secret_refs(&mover.pull_secrets)
}

/// Progress notifications while a session is being established. A session is
/// interactive: creating one can take a minute (image pull, cold connect), so
/// the caller decides how that is surfaced — the CLI prints to stderr, a server
/// logs or streams it.
///
/// The three named events are the session's lifecycle decisions; the `waiting_*`
/// hooks report the readiness poll and default to silence, so an implementation
/// that only cares about lifecycle need not write them.
pub trait SessionProgress: Send + Sync {
    /// A warm session already existed under the deterministic name; reusing it.
    fn reusing(&self, job: &str);
    /// No usable session existed; this Job is being created.
    fn starting(&self, job: &str);
    /// A concurrent caller won the create race; joining the session it made.
    fn joining(&self, job: &str);
    /// The readiness wait for the session pod has begun. Default: silent.
    fn waiting(&self, job: &str) {
        let _ = job;
    }
    /// One readiness poll elapsed without the pod being Ready. Default: silent.
    fn waiting_tick(&self) {}
    /// The readiness wait ended (ready, failed, or timed out). Default: silent.
    fn waiting_done(&self) {}
}

/// Reports session progress through `tracing` — the default for a server, which
/// has no terminal to draw on.
pub struct TracingProgress;

impl SessionProgress for TracingProgress {
    fn reusing(&self, job: &str) {
        tracing::info!(job, "reusing warm browse session");
    }
    fn starting(&self, job: &str) {
        tracing::info!(job, "starting browse session");
    }
    fn joining(&self, job: &str) {
        tracing::info!(
            job,
            "a concurrent command already started this session; joining it"
        );
    }
    fn waiting(&self, job: &str) {
        tracing::debug!(job, "waiting for the session pod to connect (read-only)");
    }
}

/// FNV-1a 64-bit — a tiny, dependency-free stable hash for deterministic
/// resource names. NOT a security boundary, just name disambiguation.
fn fnv1a64(s: &str) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// Deterministic session Job name for a repository:
/// `kopiur-browse-<name≤24>-<hash8 of kind/ns/name>`. Deterministic so a second
/// invocation finds (and reuses) the warm session; hashed so two repositories
/// whose truncated names collide still get distinct Jobs. Always well under the
/// 63-char limit pod names derive from.
pub fn session_job_name(kind: RepositoryKind, namespace: Option<&str>, name: &str) -> String {
    let key = format!("{kind:?}/{}/{name}", namespace.unwrap_or_default());
    let hash8 = format!("{:016x}", fnv1a64(&key));
    let short: String = name.chars().take(24).collect();
    format!("kopiur-browse-{short}-{}", &hash8[..8])
}

/// The labels stamped on a session Job (and selected on to find it):
/// `session=browse` + `session-repo=<Kind>-<name>`.
pub fn session_labels(kind: RepositoryKind, name: &str) -> BTreeMap<String, String> {
    BTreeMap::from([
        (SESSION_LABEL.to_string(), SESSION_BROWSE.to_string()),
        (
            SESSION_REPO_LABEL.to_string(),
            session_repo_label_value(kind, name),
        ),
    ])
}

/// Which of a repository's `moverDefaults` pod-metadata fields a browse SESSION
/// pod takes, as `(pod_labels, pod_annotations)`.
///
/// **ASYMMETRIC ON PURPOSE: annotations yes, labels no.**
///
/// `podAnnotations` are applied because the canonical use is a mesh sidecar
/// opt-out (`sidecar.istio.io/inject: "false"`), and that matters MORE for a
/// session than for a batch mover: an injected sidecar that never exits would
/// outlive the session's TTL and leave a pod running after the user's command
/// returned.
///
/// `podLabels` are NOT applied, because the canonical `podLabels` value is a
/// Kueue `kueue.x-k8s.io/queue-name` — which would park a human's interactive
/// `kubectl kopiur browse` behind the nightly backup queue. That is the same
/// hazard `kopiur_controller::pool` avoids by excluding `BrowseSession` from
/// the repository concurrency pool: a person waiting at a terminal is not batch
/// work, and the field alone cannot tell admission which it is.
///
/// A pure fn (not an inline expression at the Job-build site) so the asymmetry
/// is assertable without a cluster.
pub fn session_pod_metadata(defaults: Option<&MoverDefaults>) -> SessionPodMetadata {
    SessionPodMetadata {
        pod_labels: None,
        pod_annotations: defaults.and_then(|d| d.pod_annotations.clone()),
    }
}

/// What [`session_pod_metadata`] decides a session pod carries. `pod_labels` is
/// a field rather than an omission so the deliberate `None` is visible at the
/// Job-build site and cannot be "fixed" by someone who assumes it was forgotten.
#[derive(Debug, PartialEq, Eq)]
pub struct SessionPodMetadata {
    /// Always `None` — see [`session_pod_metadata`].
    pub pod_labels: Option<BTreeMap<String, String>>,
    /// `moverDefaults.podAnnotations`, passed through.
    pub pod_annotations: Option<BTreeMap<String, String>>,
}

/// The `session-repo` label value, `<Kind>-<name>`, clamped to the 63-char
/// label-value limit (the hashed Job name keeps clamped repositories distinct).
pub fn session_repo_label_value(kind: RepositoryKind, name: &str) -> String {
    let kind_str = match kind {
        RepositoryKind::Repository => "Repository",
        RepositoryKind::ClusterRepository => "ClusterRepository",
    };
    let mut v = format!("{kind_str}-{name}");
    v.truncate(63);
    v
}

/// Pull the mover image out of the controller Deployment's
/// `KOPIUR_MOVER_IMAGE` env (any container), so session pods run the exact
/// image the operator stamps into its own movers — plus that same container's
/// `KOPIUR_MOVER_IMAGE_PULL_SECRETS` (absent → none), so a private-registry
/// image can actually be pulled. Pure.
pub fn mover_image_from_deployments(deployments: &[Deployment]) -> Option<MoverImage> {
    deployments.iter().find_map(|d| {
        d.spec
            .as_ref()?
            .template
            .spec
            .as_ref()?
            .containers
            .iter()
            .find_map(|c| {
                let env = c.env.as_ref()?;
                let value = |name: &str| {
                    env.iter()
                        .find_map(|e| (e.name == name).then(|| e.value.clone()).flatten())
                };
                Some(MoverImage {
                    image: value(MOVER_IMAGE_ENV)?,
                    pull_secrets: jobs::parse_image_pull_secret_names(
                        &value(MOVER_IMAGE_PULL_SECRETS_ENV).unwrap_or_default(),
                    ),
                })
            })
    })
}

/// Whether a session Job is already finished/failed/being-deleted (so a new
/// one must replace it rather than be "reused"). Pure.
pub fn job_is_terminal(job: &Job) -> bool {
    if job.metadata.deletion_timestamp.is_some() {
        return true;
    }
    job.status
        .as_ref()
        .and_then(|s| s.conditions.as_ref())
        .is_some_and(|conds| {
            conds
                .iter()
                .any(|c| (c.type_ == "Complete" || c.type_ == "Failed") && c.status == "True")
        })
}

/// Build the session's mover work spec. Browse ignores the identity/targetRef
/// operationally, but they are filled honestly: the identity names the client as
/// the actor, the targetRef names the repository the session holds open. Pure.
pub fn session_work_spec(target: &BrowseTarget, ttl: Duration) -> MoverWorkSpec {
    MoverWorkSpec {
        version: 1,
        operation: Operation::BrowseSession(BrowseSessionOp {
            ttl_seconds: ttl.as_secs(),
        }),
        identity: ResolvedIdentity {
            username: "kubectl-kopiur-browse".into(),
            hostname: target.namespace.clone(),
            source_path: String::new(),
        },
        repository: backend_to_repository_connect(
            &target.repo.backend,
            target.ca_bundle_pem.clone(),
        ),
        target_ref: TargetRef {
            api_version: kopiur_api::consts::API_VERSION.into(),
            kind: match target.repo.kind {
                RepositoryKind::Repository => "Repository".into(),
                RepositoryKind::ClusterRepository => "ClusterRepository".into(),
            },
            name: target.repo.name.clone(),
            namespace: target.namespace.clone(),
            claim_key: None,
        },
        hook_plan: Default::default(),
        options: Default::default(),
        cache: Default::default(),
        throttle: Default::default(),
    }
}

/// A live, Ready session pod the closed [`SessionCmd`] surface can be exec'd
/// into.
pub struct ExecSession {
    client: kube::Client,
    /// The session Job's (and ConfigMap's) namespace.
    pub namespace: String,
    /// The session Job name.
    pub job_name: String,
    /// The Ready pod execed into.
    pub pod: String,
}

impl ExecSession {
    /// Find-or-create the session Job for the target's repository, then wait
    /// for its pod to become Ready (the read-only connect succeeded).
    pub async fn ensure(
        ctx: &OpsCtx,
        target: &BrowseTarget,
        ttl: Duration,
        image: &MoverImageSource,
        progress: &dyn SessionProgress,
    ) -> Result<ExecSession, OpsError> {
        let ns = target.session_namespace.clone();
        let jobs_api: Api<Job> = Api::namespaced(ctx.client.clone(), &ns);
        let labels = session_labels(target.repo.kind, &target.repo.name);
        let selector = labels
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(",");

        let expected_name = session_job_name(
            target.repo.kind,
            target.repo.namespace.as_deref(),
            &target.repo.name,
        );
        // Sessions are shared per repository, so this snapshot may join one
        // another snapshot started. Its own credential gates still apply: a
        // snapshot whose run never opted into projection is refused here, not
        // let in through a session whose copy someone else's snapshot earned.
        session_creds(target, &expected_name)?;
        let existing = jobs_api
            .list(&ListParams::default().labels(&selector))
            .await
            .map_err(|e| classify_kube("list", "Job", "jobs", Some(&ns), None, e))?
            .items
            .into_iter()
            // The session-repo LABEL clamps at 63 chars, so two long repo
            // names can share it — the deterministic NAME disambiguates.
            .find(|j| j.metadata.name.as_deref() == Some(expected_name.as_str()));

        // `created`: whether this call made the Job, so anything the operator
        // later records on it is about this session (see `stuck_verdict`).
        let (job_name, created) = match existing {
            Some(job) if !job_is_terminal(&job) => {
                progress.reusing(&job.name_any());
                (job.name_any(), false)
            }
            Some(job) => {
                // A finished/expired session under the deterministic name: replace it.
                let name = job.name_any();
                let _ = jobs_api.delete(&name, &DeleteParams::background()).await;
                wait_job_gone(&jobs_api, &name).await?;
                let name = create_session_job(ctx, target, ttl, &labels, image, progress).await?;
                (name, true)
            }
            None => {
                let name = create_session_job(ctx, target, ttl, &labels, image, progress).await?;
                (name, true)
            }
        };

        let pod = wait_pod_ready(&ctx.client, &ns, &job_name, created, progress).await?;
        Ok(ExecSession {
            client: ctx.client.clone(),
            namespace: ns,
            job_name,
            pod,
        })
    }

    /// Exec one session command and capture its full stdout (manifest/list
    /// JSON). Non-zero exits surface kopia's stderr.
    pub async fn exec_capture(&self, cmd: SessionCmd) -> Result<Vec<u8>, OpsError> {
        let mut buf = Vec::new();
        self.exec_stream(cmd, &mut buf).await?;
        Ok(buf)
    }

    /// Exec one session command, streaming stdout **byte-for-byte** into
    /// `sink` (the file-content path; binary-safe, no line splitting). Returns
    /// the byte count.
    pub async fn exec_stream(
        &self,
        cmd: SessionCmd,
        sink: &mut (dyn tokio::io::AsyncWrite + Unpin + Send),
    ) -> Result<u64, OpsError> {
        let argv = cmd.argv(SESSION_KOPIA_BIN);
        let what = argv[1..].join(" ");
        let pods: Api<Pod> = Api::namespaced(self.client.clone(), &self.namespace);
        let mut attached = pods
            .exec(
                &self.pod,
                argv.clone(),
                &AttachParams::default()
                    .stdin(false)
                    .stdout(true)
                    .stderr(true),
            )
            .await
            .map_err(|e| {
                classify_kube(
                    "create",
                    "Pod",
                    "pods/exec",
                    Some(&self.namespace),
                    Some(&self.pod),
                    e,
                )
            })?;

        let mut stdout = attached.stdout().ok_or_else(|| OpsError::SessionExec {
            what: what.clone(),
            stderr: "no stdout stream attached".into(),
        })?;
        let mut stderr = attached.stderr().ok_or_else(|| OpsError::SessionExec {
            what: what.clone(),
            stderr: "no stderr stream attached".into(),
        })?;
        let status_fut = attached
            .take_status()
            .ok_or_else(|| OpsError::SessionExec {
                what: what.clone(),
                stderr: "no status stream attached".into(),
            })?;

        let copy = tokio::io::copy(&mut stdout, sink);
        let read_err = async {
            let mut buf = String::new();
            let _ = stderr.read_to_string(&mut buf).await;
            buf
        };
        let (copied, err_text, status) = tokio::join!(copy, read_err, status_fut);
        let n = copied.map_err(|source| OpsError::StreamIo {
            what: format!("streaming `{what}` output"),
            source,
        })?;

        // The apiserver reports the exec result as a V1Status on the error
        // channel; anything but an explicit Success is a failed read.
        let ok = status
            .as_ref()
            .is_some_and(|s| s.status.as_deref() == Some("Success"));
        if ok {
            Ok(n)
        } else {
            let detail = status
                .as_ref()
                .and_then(|s| s.message.clone())
                .unwrap_or_default();
            let stderr_text = if err_text.trim().is_empty() {
                detail
            } else {
                err_text.trim_end().to_string()
            };
            Err(OpsError::SessionExec {
                what,
                stderr: stderr_text,
            })
        }
    }
}

/// The session pod's `envFrom` entries for `creds` (password-first, as
/// [`session_creds`] returns them), keyed so a password stored under a custom
/// `passwordSecretRef.key` still reaches kopia as `KOPIA_PASSWORD` (#725). Pure.
fn session_env_from(
    creds: &[SessionCreds],
    encryption: &kopiur_api::common::Encryption,
) -> Vec<jobs::CredsEnvFrom> {
    jobs::repo_creds(
        creds.iter().map(|c| c.env_from_name().to_string()),
        encryption,
    )
}

/// Create the session Job (the work spec rides its pod env — the session is
/// one self-cleaning object), returning the Job name.
async fn create_session_job(
    ctx: &OpsCtx,
    target: &BrowseTarget,
    ttl: Duration,
    labels: &BTreeMap<String, String>,
    image: &MoverImageSource,
    progress: &dyn SessionProgress,
) -> Result<String, OpsError> {
    let ns = &target.session_namespace;
    let name = session_job_name(
        target.repo.kind,
        target.repo.namespace.as_deref(),
        &target.repo.name,
    );
    // The browse session talks to a single repository; its Secret(s) load
    // verbatim, from the operator's copies when they live elsewhere.
    let creds = session_creds(target, &name)?;
    let creds_secrets = session_env_from(&creds, &target.repo.encryption);
    let projection = session_projection_metadata(&creds, &target.snapshot);
    let work_spec = session_work_spec(target, ttl);
    let mover = resolve_mover_image(ctx, image).await?;
    let pull_secrets = session_pull_secrets(&mover);

    // The repository volume (filesystem backends) is mounted READ-ONLY — the
    // kopia connect is already read-only; this makes the mount match.
    let repo_volume =
        filesystem_repo_mount_source(&target.repo.backend).map(|source| VolumeMountSpec {
            source,
            mount_path: filesystem_repo_path(&target.repo.backend)
                .expect("a backend with a repo volume has a repo path"),
            // Derived from the access the mover connects with (see
            // `RepositoryAccess`), so the two cannot drift.
            read_only: kopiur_mover::workspec::BrowseSessionOp::REPOSITORY_ACCESS
                .mounts_read_only(),
        });

    // Workload identity: the session pod must run as the backend's federated
    // ServiceAccount (and, for Azure, carry the webhook opt-in label) — there
    // is no credential Secret to envFrom. Static-Secret repos keep no SA (the
    // session pod never talks to the kube API; the namespace default suffices).
    let workload_identity = kopiur_api::creds::backend_workload_identity(&target.repo.backend);
    let session_pod_meta = session_pod_metadata(target.repo.mover_defaults.as_ref());
    let mut labels = labels.clone();
    labels.extend(projection.labels);
    if matches!(
        workload_identity,
        Some((_, kopiur_api::creds::WorkloadIdentityCloud::Azure))
    ) {
        labels.insert(
            kopiur_api::consts::AZURE_WORKLOAD_IDENTITY_LABEL.to_string(),
            kopiur_api::consts::AZURE_WORKLOAD_IDENTITY_LABEL_VALUE.to_string(),
        );
    }

    let inputs = MoverJobInputs {
        name: &name,
        namespace: ns,
        owner: owner_ref_for_repo(&target.repo),
        work_spec: &work_spec,
        image: &mover.image,
        image_pull_policy: None,
        image_pull_secrets: &pull_secrets,
        limits: JobLimits {
            backoff_limit: 0,
            // The TTL bounds the session; the deadline backstops a pod that
            // never finishes connecting.
            active_deadline_seconds: Some(ttl.as_secs() as i64 + 120),
            ttl_seconds_after_finished: Some(60),
        },
        resources: None,
        // The hardened baseline every mover gets when no moverDefaults/recipe
        // overlays apply — a read-only session never needs elevation.
        security_context: kopiur_api::common::hardened_security_context(),
        pod_security_context: None,
        node_selector: None,
        tolerations: None,
        affinity: None,
        // Annotations yes, labels no — see `session_pod_metadata` for why.
        pod_labels: session_pod_meta.pod_labels,
        pod_annotations: session_pod_meta.pod_annotations,
        labels,
        source_volume: None,
        repo_volume,
        creds_secrets,
        result_configmap: None,
        // The session pod never talks to the kube API: no ServiceAccount for a
        // static-Secret repo (the namespace default, no extra rights). A
        // workload-identity repo runs as its federated SA — that's the
        // credential.
        service_account: workload_identity.map(|(wi, _)| wi.service_account_name.as_str()),
        passthrough_env: Vec::new(),
        extra_env: Vec::new(),
        annotations: projection.annotations,
        cache_volume: Default::default(),
        scratch_volume: None,
        readiness_exec: Some(vec![SESSION_MOVER_BIN.to_string(), "ready".to_string()]),
    };

    // The session is ONE object: the Job carries the work spec inline in its
    // pod env, so there is no sidecar ConfigMap to create (or leak — #224).
    let job = jobs::build_job(&inputs).map_err(|source| OpsError::Serialization {
        what: "browse session work spec",
        source: Box::new(source),
    })?;
    let jobs_api: Api<Job> = Api::namespaced(ctx.client.clone(), ns);
    progress.starting(&name);
    let created = match jobs_api.create(&PostParams::default(), &job).await {
        Ok(created) => created,
        // A concurrent caller won the race: the session exists — reuse it.
        Err(kube::Error::Api(ae)) if ae.code == 409 => {
            progress.joining(&name);
            return Ok(name);
        }
        Err(e) => {
            return Err(classify_kube(
                "create",
                "Job",
                "jobs",
                Some(ns),
                Some(&name),
                e,
            ));
        }
    };
    Ok(created.name_any())
}

/// What a session Job whose credentials the operator copies carries, so the
/// operator finds it and can check it: the `session-creds=projected` label it
/// watches, and the `Snapshot` it was started for, whose pinned opt-in the
/// operator re-reads before copying anything.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct SessionProjectionMetadata {
    /// Labels added to the Job.
    pub labels: BTreeMap<String, String>,
    /// Annotations added to the Job.
    pub annotations: BTreeMap<String, String>,
}

/// [`SessionProjectionMetadata`] for a session loading `creds`: empty unless one
/// of them is a copy. Pure.
pub fn session_projection_metadata(
    creds: &[SessionCreds],
    snapshot: &str,
) -> SessionProjectionMetadata {
    if !creds
        .iter()
        .any(|c| matches!(c, SessionCreds::Projected { .. }))
    {
        return SessionProjectionMetadata::default();
    }
    SessionProjectionMetadata {
        labels: BTreeMap::from([(
            SESSION_CREDS_LABEL.to_string(),
            SESSION_CREDS_PROJECTED.to_string(),
        )]),
        annotations: BTreeMap::from([(
            SESSION_SNAPSHOT_ANNOTATION.to_string(),
            snapshot.to_string(),
        )]),
    }
}

/// The session Job's ownerReference: the Repository/ClusterRepository it holds
/// open, so deleting the repository reaps any session.
fn owner_ref_for_repo(repo: &RepoHandle) -> OwnerReference {
    let kind = match repo.kind {
        RepositoryKind::Repository => "Repository",
        RepositoryKind::ClusterRepository => "ClusterRepository",
    };
    jobs::owner_ref(kind, &repo.name, &repo.uid)
}

/// Resolve the mover image a session pod runs. A [`MoverImageSource::Fixed`]
/// image is used verbatim; [`MoverImageSource::DiscoverFromControllerDeployment`]
/// reads it from the controller Deployment (label
/// `app.kubernetes.io/name=kopiur,app.kubernetes.io/component=controller`,
/// env `KOPIUR_MOVER_IMAGE`). The discovery FAILS rather than degrades:
/// - a pinned stale-default fallback would be a mover that cannot parse a
///   BrowseSession work spec — a guaranteed-broken session is worse than an
///   actionable error;
/// - it demands EXACTLY ONE matching Deployment cluster-wide, so a spoofed
///   kopiur-labeled Deployment in another namespace cannot silently redirect
///   session pods (and their repository credentials) to an attacker-chosen
///   image — two matches fail closed and name both.
///
/// Deliberately resolve-only for the CLI: there is no `--image` flag, so a
/// session always runs what the operator runs.
async fn resolve_mover_image(
    ctx: &OpsCtx,
    image: &MoverImageSource,
) -> Result<MoverImage, OpsError> {
    if let Some(pinned) = pinned_mover_image(image) {
        return Ok(pinned.clone());
    }
    let selector = CONTROLLER_DEPLOYMENT_SELECTOR;
    let api: Api<Deployment> = Api::all(ctx.client.clone());
    let list = api
        .list(&ListParams::default().labels(selector))
        .await
        .map_err(|e| classify_kube("list", "Deployment", "deployments", None, None, e))?;
    match list.items.as_slice() {
        [] => Err(OpsError::MoverImageUnresolvable {
            why: format!("no Deployment matches {selector} in any namespace"),
            fix: "check that the kopiur operator is installed (browsing uses its mover image)"
                .into(),
        }),
        [only] => mover_image_from_deployments(std::slice::from_ref(only)).ok_or_else(|| {
            OpsError::MoverImageUnresolvable {
                why: format!(
                    "the controller Deployment {}/{} has no {MOVER_IMAGE_ENV} env var",
                    only.metadata.namespace.clone().unwrap_or_default(),
                    only.metadata.name.clone().unwrap_or_default()
                ),
                fix: "check the chart/deployment; the operator must know its mover image".into(),
            }
        }),
        many => Err(OpsError::MoverImageUnresolvable {
            why: format!(
                "{} Deployments match {selector}: {}, so the mover image is ambiguous",
                many.len(),
                many.iter()
                    .map(|d| format!(
                        "{}/{}",
                        d.metadata.namespace.clone().unwrap_or_default(),
                        d.metadata.name.clone().unwrap_or_default()
                    ))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            fix: "remove the extra or stale controller Deployment (there should be only one)"
                .into(),
        }),
    }
}

/// Poll until the session Job's pod reports Ready (the mover wrote its
/// readiness marker after the read-only connect), reporting each poll through
/// `progress`. On pod failure, surfaces the pod's log tail.
async fn wait_pod_ready(
    client: &kube::Client,
    namespace: &str,
    job_name: &str,
    created: bool,
    progress: &dyn SessionProgress,
) -> Result<String, OpsError> {
    let pods: Api<Pod> = Api::namespaced(client.clone(), namespace);
    let jobs: Api<Job> = Api::namespaced(client.clone(), namespace);
    let selector = format!("{JOB_NAME_LABEL}={job_name}");
    let started = std::time::Instant::now();
    let deadline = started + READY_WAIT;
    // The Secret the pod was last seen waiting on, so a deadline reached while
    // waiting on the operator's copy says so rather than "timed out".
    let mut stuck_on: Option<String> = None;
    progress.waiting(job_name);
    let result = loop {
        if std::time::Instant::now() > deadline {
            break Err(match stuck_on.as_deref() {
                Some(secret) => stuck_on_secret(job_name, namespace, secret),
                None => OpsError::SessionNotReady {
                    job: job_name.to_string(),
                    after: format!("{}s", READY_WAIT.as_secs()),
                },
            });
        }
        // The Job itself, each round: its uid picks out this session's pods,
        // and the operator records a refusal on it. A failed read is neither:
        // no pod matches, and the deadline still ends the wait.
        let job = jobs.get_opt(job_name).await.ok().flatten();
        let uid = job.as_ref().and_then(|j| j.uid()).unwrap_or_default();
        let refusal = job.as_ref().and_then(|j| {
            j.annotations()
                .get(SESSION_CREDS_REFUSED_ANNOTATION)
                .cloned()
        });
        let list = pods
            .list(&ListParams::default().labels(&selector))
            .await
            .map_err(|e| classify_kube("list", "Pod", "pods", Some(namespace), None, e));
        let list: Vec<Pod> = match list {
            Ok(l) => l
                .items
                .into_iter()
                .filter(|p| is_session_pod(p, &uid))
                .collect(),
            Err(e) => break Err(e),
        };
        if let Some(pod) = list.iter().find(|p| pod_is_ready(p)) {
            break Ok(pod.name_any());
        }
        if let Some(secret) = list.iter().find_map(missing_secret) {
            if let Some(stop) = stuck_verdict(
                job_name,
                namespace,
                &secret,
                refusal.as_deref(),
                created,
                started.elapsed(),
            ) {
                break Err(stop);
            }
            stuck_on = Some(secret);
        }
        if let Some(failed) = list.iter().find(|p| pod_phase(p) == Some("Failed")) {
            let tail = pod_log_tail(&pods, &failed.name_any()).await;
            break Err(OpsError::SessionPodFailed {
                job: job_name.to_string(),
                namespace: namespace.to_string(),
                detail: tail,
            });
        }
        progress.waiting_tick();
        tokio::time::sleep(Duration::from_secs(2)).await;
    };
    progress.waiting_done();
    result
}

/// How long a session pod may wait on a missing Secret of its own namespace
/// before the wait gives up on it: nothing will create that one but a person.
/// A missing *copy* is waited out for the whole readiness budget instead, since
/// the operator may be a retry away from writing it, unless it has said it
/// will not ([`stuck_verdict`]).
const MISSING_SECRET_GRACE: Duration = Duration::from_secs(30);

/// The credential Secret a pod is waiting for, when the kubelet cannot start it
/// because that Secret does not exist (`CreateContainerConfigError`,
/// `secret "<name>" not found`). Pure.
fn missing_secret(pod: &Pod) -> Option<String> {
    pod.status
        .as_ref()
        .and_then(|s| s.container_statuses.as_ref())
        .into_iter()
        .flatten()
        .filter_map(|c| c.state.as_ref()?.waiting.as_ref())
        .filter(|w| w.reason.as_deref() == Some("CreateContainerConfigError"))
        .find_map(|w| {
            let message = w.message.as_deref()?;
            let rest = message.strip_prefix("secret \"")?;
            let (name, tail) = rest.split_once('"')?;
            tail.trim_start()
                .starts_with("not found")
                .then(|| name.to_string())
        })
}

/// How long a refusal found on a reused session may be stale: the operator's
/// re-check interval, plus a little for the write to land.
const STALE_REFUSAL: Duration =
    Duration::from_secs(kopiur_api::consts::SESSION_CREDS_RECHECK_SECS + 5);

/// **Pure.** Whether `pod` belongs to this session: owned by the Job with
/// `job_uid`, and not on its way out. A session Job's name is reused, so the
/// previous session's pod can still be terminating under the same `job-name`
/// label, holding credentials this session was never given.
fn is_session_pod(pod: &Pod, job_uid: &str) -> bool {
    pod.metadata.deletion_timestamp.is_none()
        && pod
            .owner_references()
            .iter()
            .any(|o| o.kind == "Job" && o.uid == job_uid)
}

/// **Pure.** Whether a session pod stuck on `secret` after `waited` should end
/// the wait, and with what. A missing copy (`{job}-creds-*`) ends it only when
/// the operator recorded a refusal on the Job; otherwise the operator may still
/// write it, and the wait goes on. A missing Secret of the namespace itself ends
/// it after [`MISSING_SECRET_GRACE`].
///
/// A refusal on a session this call `created` is about it. One on a reused
/// session may predate a gate someone just fixed, so it is trusted only once
/// the operator has had its re-check ([`STALE_REFUSAL`]) and still says so.
fn stuck_verdict(
    job: &str,
    namespace: &str,
    secret: &str,
    refusal: Option<&str>,
    created: bool,
    waited: Duration,
) -> Option<OpsError> {
    let projected = secret.starts_with(&format!("{job}-creds-"));
    let refusal = refusal.filter(|_| created || waited > STALE_REFUSAL);
    match (projected, refusal) {
        (true, Some(reason)) => Some(OpsError::SessionCredsRefused {
            job: job.to_string(),
            reason: reason.to_string(),
        }),
        (true, None) => None,
        (false, _) => {
            (waited > MISSING_SECRET_GRACE).then(|| stuck_on_secret(job, namespace, secret))
        }
    }
}

/// The error for a session pod stuck on `secret`: the operator's missing copy,
/// or a Secret of the session's own namespace that is not there. Pure.
fn stuck_on_secret(job: &str, namespace: &str, secret: &str) -> OpsError {
    OpsError::SessionCredsMissing {
        job: job.to_string(),
        namespace: namespace.to_string(),
        secret: secret.to_string(),
        projected: secret.starts_with(&format!("{job}-creds-")),
    }
}

/// Whether a pod's `Ready` condition is `True`. Pure.
fn pod_is_ready(pod: &Pod) -> bool {
    pod.status
        .as_ref()
        .and_then(|s| s.conditions.as_ref())
        .is_some_and(|conds| {
            conds
                .iter()
                .any(|c| c.type_ == "Ready" && c.status == "True")
        })
}

/// A pod's phase string, if reported.
fn pod_phase(pod: &Pod) -> Option<&str> {
    pod.status.as_ref().and_then(|s| s.phase.as_deref())
}

/// Best-effort tail of a failed session pod's logs for the error message.
async fn pod_log_tail(pods: &Api<Pod>, pod: &str) -> String {
    match pods
        .logs(
            pod,
            &LogParams {
                tail_lines: Some(15),
                ..Default::default()
            },
        )
        .await
    {
        Ok(text) if !text.trim().is_empty() => text.trim_end().to_string(),
        _ => "(no pod logs available)".to_string(),
    }
}

/// Poll until a Job is fully gone (its replacement can then be created under
/// the same deterministic name).
async fn wait_job_gone(jobs_api: &Api<Job>, name: &str) -> Result<(), OpsError> {
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        match jobs_api.get_opt(name).await {
            Ok(None) => return Ok(()),
            Ok(Some(_)) if std::time::Instant::now() > deadline => {
                return Err(OpsError::SessionNotReady {
                    job: name.to_string(),
                    after: "60s (deleting the previous, expired session)".to_string(),
                });
            }
            Ok(Some(_)) => tokio::time::sleep(Duration::from_millis(500)).await,
            Err(e) => {
                return Err(classify_kube("get", "Job", "jobs", None, Some(name), e));
            }
        }
    }
}

/// Find the session Job for a repository (the `session end` lookup). Returns
/// `None` when no session exists.
pub async fn find_session_job(
    ctx: &OpsCtx,
    namespace: &str,
    kind: RepositoryKind,
    repo_namespace: Option<&str>,
    repo_name: &str,
) -> Result<Option<Job>, OpsError> {
    let jobs_api: Api<Job> = Api::namespaced(ctx.client.clone(), namespace);
    let labels = session_labels(kind, repo_name);
    let selector = labels
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(",");
    let expected = session_job_name(kind, repo_namespace, repo_name);
    let list = jobs_api
        .list(&ListParams::default().labels(&selector))
        .await
        .map_err(|e| classify_kube("list", "Job", "jobs", Some(namespace), None, e))?;
    // Same clamped-label caveat as `ensure`: confirm by deterministic name.
    Ok(list
        .items
        .into_iter()
        .find(|j| j.metadata.name.as_deref() == Some(expected.as_str())))
}

/// Delete a session Job (background propagation reaps its pod). The session's
/// whole spec rides the Job env, so the Job is the only object. The trailing
/// best-effort ConfigMap delete cleans up a LEGACY session's work-spec
/// ConfigMap (client versions that mounted the spec) — a 404 no-op otherwise.
pub async fn delete_session(ctx: &OpsCtx, namespace: &str, job_name: &str) -> Result<(), OpsError> {
    let jobs_api: Api<Job> = Api::namespaced(ctx.client.clone(), namespace);
    jobs_api
        .delete(job_name, &DeleteParams::background())
        .await
        .map_err(|e| classify_kube("delete", "Job", "jobs", Some(namespace), Some(job_name), e))?;
    let cms: Api<ConfigMap> = Api::namespaced(ctx.client.clone(), namespace);
    let _ = cms.delete(job_name, &DeleteParams::default()).await;
    Ok(())
}

#[cfg(test)]
mod tests;
