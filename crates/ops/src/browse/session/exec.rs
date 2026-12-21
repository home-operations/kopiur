//! [`ExecSession`]: ensuring the warm session Job exists, exec'ing the
//! closed [`SessionCmd`] surface into it, and creating the Job.

use std::collections::BTreeMap;
use std::time::Duration;

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::Pod;
use kube::ResourceExt;
use kube::api::{Api, AttachParams, DeleteParams, ListParams, PostParams};
use tokio::io::AsyncReadExt;

use kopiur_kopia::SessionCmd;
use kopiur_mover::jobs::{self, JobLimits, MoverJobInputs};
use kopiur_mover::repo_meta::filesystem_repo_volume;
use kopiur_mover::workspec::BrowseSessionOp;

use super::{
    MoverImageSource, SESSION_KOPIA_BIN, SESSION_MOVER_BIN, SessionProgress, job_is_terminal,
    owner_ref_for_repo, resolve_mover_image, session_job_name, session_labels,
    session_pod_metadata, session_projection_metadata, session_pull_secrets, session_work_spec,
    wait_job_gone, wait_pod_ready,
};
use crate::browse::resolve::{BrowseTarget, SessionCreds, session_creds};
use crate::ctx::OpsCtx;
use crate::error::{OpsError, classify_kube};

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
        // Sessions are shared per repository and namespace, so this snapshot
        // may join one another snapshot started, whatever credentials that
        // session loads. A snapshot whose run did not opt into projection is
        // self-managed, and may share a session whose copy another snapshot
        // earned: the session reads the same repository either way, and the
        // caller execs into it as themselves, so their own access to this
        // namespace is what admits them.
        //
        // This snapshot's own refusal still applies: a run that opted in, of a
        // ClusterRepository that does not allow it, is refused here, before
        // joining anything. The plan also says which kind of Secret a pod
        // stuck on a missing one is waiting for.
        let creds = session_creds(target, &expected_name)?;
        let existing = jobs_api
            .list(&ListParams::default().labels(&selector))
            .await
            .map_err(|e| classify_kube("list", "Job", "jobs", Some(&ns), None, e))?
            .items
            .into_iter()
            // The session-repo LABEL is selected for, but the deterministic
            // NAME is what identifies the session: an older client's label
            // was a bare 63-byte cut that two long repository names shared.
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

        let pod = wait_pod_ready(&ctx.client, &ns, &job_name, created, &creds, progress).await?;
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
pub(super) fn session_env_from(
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
pub(super) async fn create_session_job(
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
    // verbatim: from the namespace (as the repository references them, or the
    // user's self-managed ones), or from the operator's copies.
    let creds = session_creds(target, &name)?;
    let creds_secrets = session_env_from(&creds, &target.repo.encryption);
    let projection = session_projection_metadata(&creds, &target.snapshot);
    let work_spec = session_work_spec(target, ttl);
    let mover = resolve_mover_image(ctx, image).await?;
    let pull_secrets = session_pull_secrets(&mover);

    // The repository volume (filesystem backends) is mounted READ-ONLY — the
    // kopia connect is already read-only; this makes the mount match.
    // Derived from the access the mover connects with (see `RepositoryAccess`),
    // so the two cannot drift.
    let repo_volume =
        filesystem_repo_volume(&target.repo.backend, BrowseSessionOp::REPOSITORY_ACCESS);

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
