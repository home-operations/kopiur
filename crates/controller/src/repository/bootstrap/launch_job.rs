//! Build and apply a fresh bootstrap Job, once for both repository kinds: the
//! work spec, the seed-arming pass, the credential step + run identity
//! ([`super::launch_creds`]), the Job itself, the seed-attempt marker and the
//! launch status stamp.

use std::collections::BTreeMap;
use std::time::Duration;

use kube::ResourceExt;
use kube::runtime::controller::Action;

use kopiur_api::RepositoryPhase;
use kopiur_api::common::CatalogBounds;

use super::BootstrapScope;
use super::launch_creds::creds_then_identity;
use super::server::StorageSettings;
use super::work_spec::{BootstrapWorkSpecInputs, bootstrap_work_spec};
use crate::error::Result;
use crate::health;
use crate::io;
use crate::jobs::{self, JobLimits, MoverJobInputs};
use crate::repo_seed;
use crate::repository::shared::RepoObject;
use crate::repository::status;

/// What [`super::launch::bootstrap_via_mover`] decided about this pass, carried
/// into the launch.
pub(crate) struct LaunchPlan<'a> {
    /// The `reverify-requested` token to stamp as honored (loop guard).
    pub reverify_token: Option<&'a str>,
    /// The phase before this pass.
    pub prior_phase: Option<&'a RepositoryPhase>,
    /// The pinned `status.uniqueId`, if any.
    pub pinned_unique_id: Option<&'a str>,
    /// The VALID `allow-reinitialize` ack, stamped on the Job (#435).
    pub launch_reinit_ack: Option<&'a str>,
    /// The phase-gated create permission.
    pub effective_create: health::EffectiveCreate,
    /// Arm / resume / clear for `spec.seed` (#380 + #435).
    pub seed_plan: repo_seed::ReinitSeedPlan,
    /// `spec.health.probe` is enabled.
    pub probe_enabled: bool,
    /// `status.health.probeAttemptAt`, if stamped.
    pub probe_attempt_at: Option<&'a str>,
    /// The escalated bootstrap-Job deadline (#414).
    pub bootstrap_deadline_secs: i64,
    /// This launch is a probe-style re-run of an already-`Ready` repository.
    pub probe_style_launch: bool,
    /// Catalog work (refresh, spec change, scan token) is due.
    pub catalog_create_due: bool,
    /// The launch is (also) driven by a pending scan-request token.
    pub token_driven_scan_request: bool,
    /// The launch does not wait for its turn, because what the connect to a kopia server
    /// depends on has changed.
    pub early: bool,
}

/// Build + apply the Job (the ConfigMap carries the result: the mover writes it
/// back under `result.json`).
pub(crate) async fn launch_job<R: RepoObject>(
    s: BootstrapScope<'_, R>,
    job_name: &str,
    plan: LaunchPlan<'_>,
) -> Result<Action> {
    let BootstrapScope {
        ctx,
        repo,
        name,
        job_ns,
        api,
        backend,
    } = s;
    // Part A: the mover work spec only carries `auto_create` for a never-bootstrapped
    // repo. A once-`Ready` repo (pinned `uniqueId`) re-runs its bootstrap as a pure
    // connect probe — it can never silently recreate over a vanished backend, unless
    // the human acknowledged THIS pinned id (#435).
    let cluster = repo.any().identity_cluster();
    let foreign = CatalogBounds::effective_foreign_snapshots(repo.spec_catalog());
    // M6: bootstrap must not stamp/restamp a maintenance owner at all for a
    // ReadOnly repo (the clobber-the-primary's-owner bug this fixes), a
    // deliberate `spec.maintenance.enabled: false` opt-out, or a repository an
    // externally-authored Maintenance already covers (its own ownership.owner
    // has no relation to ours) — see `io::bootstrap_maintenance_owner_plan`.
    let read_only = !repo.any().mode().allows_writes();
    let route = repo.any().route()?;
    let settings = StorageSettings::of(repo, &route);
    let foreign_maintenance =
        io::maintenance_covered_by_foreign(ctx, R::KIND, R::KIND_STR, name, repo.referrer_ns());
    // A namespaced Repository's CA bundle ConfigMap lives in the
    // repository's own namespace; a cluster-scoped one's in the operator's
    // (see `io::resolve_backend_ca`).
    let ca_bundle_pem = io::resolve_backend_ca(
        &ctx.client,
        backend,
        repo.referrer_ns(),
        ctx.operator_namespace.as_deref(),
    )
    .await?;
    let ca_bundle_stamp = super::attempt::ca_bundle_annotation(&route, ca_bundle_pem.as_deref());
    // #380: the seed-arming pass. Resolves the source (a migrate reference's
    // repository CR, a blob backend's CA bundle), its credentials and its
    // volume — or decides the seed cannot start yet and parks. Never reached
    // for a repository that has already bootstrapped: `seed_armed` is false
    // once `status.uniqueId` is pinned.
    let owner = io::owner_ref_for(repo, R::KIND_STR)?;
    // A namespace-less `kind: Repository` seed reference resolves in this
    // repository's own namespace — or, cluster-scoped, the operator's — the
    // same rule its credential `secretRef`s follow.
    let source_default_ns = repo.seed_source_default_ns(ctx, job_ns);
    let seed_ctx = repo_seed::SeedContext {
        job_ns,
        source_default_ns: &source_default_ns,
        ca_referrer_ns: repo.referrer_ns(),
        name,
        owner: owner.clone(),
        kind: R::KIND,
        repo_backend: backend,
        repo_mode: repo.any().mode(),
        repo_create: repo.spec_create(),
    };
    let armed = repo_seed::arm_seed(
        ctx,
        repo.any().spec_seed(),
        plan.seed_plan.armed,
        plan.seed_plan.resume,
        &seed_ctx,
    )
    .await?;
    let seed = match armed {
        repo_seed::SeedArming::NotArmed => None,
        repo_seed::SeedArming::Park(park) => {
            return status::park_on_seed_source(repo, api, name, park.gate, &park.message).await;
        }
        repo_seed::SeedArming::Armed(armed) => Some(armed),
    };
    let mut work_spec = bootstrap_work_spec(
        backend,
        BootstrapWorkSpecInputs {
            kind: R::KIND,
            name,
            job_ns,
            auto_create: plan.effective_create.allowed,
            create_block: plan.effective_create.block,
            pinned_unique_id: plan.pinned_unique_id.map(str::to_string),
            create_via_reinit_ack: plan.effective_create.via_reinit_ack,
            // Probe-only (#414): a probe-style launch with no catalog work due
            // skips the O(snapshots) listing. A scan-token/refresh/spec-driven
            // launch — even one that coincides with a due probe — runs in full.
            probe_only: plan.probe_style_launch && !plan.catalog_create_due,
            create: settings.create,
            throttle: repo_seed::seed_bootstrap_throttle(
                plan.seed_plan.armed,
                repo.any().spec_seed(),
                settings.mover_defaults,
            ),
            cluster,
            foreign,
            read_only,
            maintenance_enabled: settings.maintenance,
            foreign_maintenance,
            parameters: settings.parameters,
            ca_bundle_pem,
            seed: seed.as_ref().map(|s| s.op.clone()),
        },
    )?;
    // #476 e2e hook: an internal annotation may SHRINK the catalog window.
    super::apply_catalog_window_override(&mut work_spec, repo.annotations());

    // The credential step, THEN the run identity (arbiter CTL-C-1): a bootstrap
    // that is going to fail on a missing Secret mints no SA or RoleBinding.
    let (creds, mover_identity) =
        creds_then_identity(s, &owner, seed.as_ref().map(|armed| &armed.source_backend)).await?;
    // This repository's own Secrets load VERBATIM (kopia reads the plain names
    // at connect and persists them into its config); a seed source's ride under
    // `KOPIUR_SEED_` so its keys cannot collide with the identically-named
    // ambient ones. Appended without deduping, for the same reason replication
    // loads a shared Secret twice: the mover reads the two copies under
    // different env-var names.
    let mut creds_secrets = io::repo_creds(creds.names, &route.credentials());
    if let Some(s) = seed.as_ref() {
        creds_secrets.extend(s.creds.iter().cloned());
        if s.projected > 0 {
            ctx.metrics.inc_secrets_projected(job_ns, s.projected);
        }
    }
    let mut labels = bootstrap_job_labels(R::OWNER_LABEL, name);
    mover_identity.decorate_labels(&mut labels);
    // A filesystem backend mounts its repo volume (PVC / inline NFS) read-write so
    // the mover can create/connect the repository; object stores mount nothing.
    let repo_volume =
        io::filesystem_repo_volume(backend, kopiur_mover::workspec::RepositoryAccess::ReadWrite);
    // The bootstrap (connect/create) Job has no recipe `mover`, but inherits the
    // repository's `moverDefaults` — the bootstrap-gap fix (ADR-0004 §1): a
    // filesystem repo on a non-65532-owned directory becomes bootstrappable by
    // setting an effective write identity in `moverDefaults` once, with no
    // special-case knob. For a **PVC** (block CSI) that is `podSecurityContext.fsGroup`
    // or `securityContext.runAsUser`; for **inline NFS** `fsGroup` is silently a
    // no-op (the kubelet never recursively chowns an in-tree NFS mount), so use
    // `podSecurityContext.supplementalGroups` against a group-writable export, or
    // `securityContext.runAsUser` matching the export owner, or remap NAS-side
    // (TrueNAS Mapall). Not subject to the privileged-mover namespace gate: it runs
    // in the repo's own namespace and is authored by the repo owner.
    let resolved_mover =
        kopiur_api::common::resolve_mover(repo.spec_mover_defaults(), None, None, None, None, None);
    // spec.bootstrap.failurePolicy lets callers raise the deadline for a slow
    // backend (e.g. an rclone remote whose connect loads metadata through the
    // rclone/WebDAV bridge) or tune the retry budget; unset keeps the built-in
    // bootstrap defaults.
    let bootstrap_fp = repo
        .spec_bootstrap()
        .and_then(|b| b.failure_policy.as_ref());
    let inputs = MoverJobInputs {
        name: job_name,
        namespace: job_ns,
        owner,
        work_spec: &work_spec,
        image: &ctx.mover_image,
        image_pull_policy: ctx.mover_pull_policy(),
        image_pull_secrets: &ctx.mover_image_pull_secrets,
        // Bound the bootstrap Job: a pod that never schedules (missing mover SA,
        // image-pull failure) otherwise never reaches a `Failed` condition, so the
        // controller never finalizes and the repository hangs `Initializing` with
        // no Event. The deadline forces it terminal so `finalize_bootstrap` runs.
        // Shared with `health::probe_attempt_timeout`, so the bound on a probe Job's
        // life and the gate that waits for its result can never disagree.
        // A SEEDING bootstrap replaces those limits wholesale (#380): it copies
        // a whole repository once, so its deadline comes from
        // `spec.seed.failurePolicy` and defaults to 24h. Every non-seeding
        // bootstrap keeps the values above byte-for-byte.
        limits: repo_seed::seed_job_limits(
            plan.seed_plan.armed,
            repo.any().spec_seed(),
            JobLimits {
                // The spec base under deadline escalation (#414) — doubled per
                // consecutive deadline-killed attempt, computed once above so
                // the Job limit and the probe-attempt window cannot disagree.
                active_deadline_seconds: Some(plan.bootstrap_deadline_secs),
                backoff_limit: bootstrap_fp
                    .and_then(|fp| fp.backoff_limit)
                    .unwrap_or(JobLimits::default().backoff_limit),
                ttl_seconds_after_finished: resolved_mover.ttl_seconds_after_finished,
            },
        ),
        resources: resolved_mover.resources.clone(),
        security_context: resolved_mover.security_context.clone(),
        pod_security_context: resolved_mover.pod_security_context.clone(),
        node_selector: resolved_mover.node_selector.clone(),
        tolerations: resolved_mover.tolerations.clone(),
        affinity: resolved_mover.affinity.clone(),
        // moverDefaults.podLabels/podAnnotations, applied to EVERY mover pod
        // (podLabels also to the Job; podAnnotations pod-only).
        pod_labels: resolved_mover.pod_labels.clone(),
        pod_annotations: resolved_mover.pod_annotations.clone(),
        labels,
        // Generation + the `allow-reinitialize` ack this launch was made with
        // (#435): an annotation edit bumps no generation, so the ack stamp is what
        // lets `stale_bootstrap_job` recycle a terminal "reinitialize blocked" Job
        // the moment the user acknowledges, instead of at the kube TTL.
        annotations: {
            let mut a = super::bootstrap_generation_annotation(repo.meta().generation);
            a.extend(super::bootstrap_reinit_ack_annotation(
                plan.launch_reinit_ack,
            ));
            a.extend(super::bootstrap_credential_annotation(
                creds.version.as_deref(),
            ));
            a.extend(ca_bundle_stamp);
            a
        },
        // The bootstrap's own `repo_volume` slot is taken, so a filesystem seed
        // SOURCE rides the spare one; the Job builder just turns it into a pod
        // volume/mount at that backend's path, which admission guarantees
        // differs from this repository's.
        source_volume: seed.as_ref().and_then(|s| s.source_volume.clone()),
        repo_volume,
        creds_secrets,
        result_configmap: Some(job_name),
        service_account: mover_identity.service_account.as_deref(),
        passthrough_env: ctx.mover_env_passthrough.clone(),
        extra_env: seed
            .as_ref()
            .map(|s| s.extra_env.clone())
            .unwrap_or_default(),
        // Bootstrap is a short connect/create probe: an emptyDir cache suffices.
        cache_volume: Default::default(),
        scratch_volume: None,
        readiness_exec: None,
    };
    let cm = jobs::build_result_config_map(&inputs);
    let job = jobs::build_job(&inputs)?;
    // #380: stamp the durable seed-attempt marker BEFORE the Job exists. The
    // ORDER is the whole point — a seed that dies after initializing the
    // backend must be recognizable as ours on the next pass, and a marker
    // written afterwards would be missing for exactly the crash window it
    // exists to cover. A duplicate stamp is harmless (`startedAt` is preserved,
    // and the patch is skipped when nothing changed); a missing one is not.
    // Conditions-free, deliberately: the launch path never writes conditions,
    // and doing so from the possibly-stale cached object would replace the
    // whole array.
    // #435: an ack'd re-initialize is a first bootstrap by decree, so the OLD
    // repository's `status.seed` must not leak into it. Cleared with an explicit
    // RFC 7386 null (the technique `probe_failure_health_patch` uses) BEFORE the
    // fresh marker, so the marker merges into an absent object instead of
    // inheriting a stale `seededAt`/`snapshotCount` from a copy into storage that
    // no longer exists.
    if plan.seed_plan.clear_status {
        io::patch_status(
            api,
            name,
            serde_json::json!({ "seed": serde_json::Value::Null }),
        )
        .await?;
    }
    if let Some(s) = seed.as_ref()
        && let Some(patch) = repo_seed::seed_marker_patch(
            // The same flag: a marker stamped over a cleared `status.seed` must
            // not inherit the old repository's `seededAt`.
            if plan.seed_plan.clear_status {
                None
            } else {
                repo.any().seed()
            },
            s.mode,
            &s.source_description,
            &chrono::Utc::now().to_rfc3339(),
        )
    {
        io::patch_status(api, name, patch).await?;
    }
    io::apply_mover_objects(&ctx.client, job_ns, job_name, Some(&cm), &job).await?;
    if let Some(s) = seed.as_ref() {
        tracing::info!(
            repo = %name,
            mode = s.mode.as_str(),
            source = %s.source_description,
            resume = plan.seed_plan.resume,
            repo_kind = R::KIND_STR,
            "launching a seeding repository bootstrap Job"
        );
    }
    // Stamp the reverify token (loop guard): this request is now honored.
    // A health-probe re-run of an already-`Ready` repo keeps its phase `Ready`
    // (`probe_style_launch`) so backups/replication are never paused while the
    // probe connects; a `Degraded` repo's strict retry keeps `Degraded`
    // (`health::launch_phase` — no Initializing flap while the breaker is
    // open); only a first bootstrap or a spec-change re-bootstrap shows
    // `Initializing`.
    let mut create_status = if plan.probe_style_launch {
        serde_json::json!({ "backend": backend.kind_str() })
    } else {
        serde_json::json!({ "phase": health::launch_phase(plan.prior_phase), "backend": backend.kind_str() })
    };
    if let Some(token) = plan.reverify_token {
        create_status["lastReverifyAt"] = serde_json::Value::String(token.to_string());
    }
    // Launch-side probe stamp (#273) — the loop guard that lets the probe terminate.
    // `lastProbeAt` is only written at FINALIZE, so it cannot bound the launch: gating
    // the recycle on it alone deletes every Job whose completion would have cleared
    // it. Stamping here means the next pass reads `AwaitingResult` and lets the
    // finished Job through to `finalize_bootstrap`.
    //
    // Written as `now` for a probe-style launch and as an explicit `null` otherwise, so
    // a STRICT relaunch actively clears a stale stamp rather than inheriting it — a
    // stamp left over from an abandoned probe would make this strict result read as a
    // probe. Skipped entirely when there is nothing to say, keeping the patch a no-op
    // for repositories that never enable the probe.
    if plan.probe_enabled || plan.probe_attempt_at.is_some() || plan.probe_style_launch {
        create_status["health"] = health::probe_attempt_health_patch(
            plan.probe_style_launch
                .then(|| chrono::Utc::now().to_rfc3339())
                .as_deref(),
        );
    }
    if plan.early {
        create_status["health"]["lastEarlyConnectAt"] =
            serde_json::Value::String(chrono::Utc::now().to_rfc3339());
    }
    // Rate-limit backoff for the scan-request token: stamped BEFORE the outcome is
    // known (a probe-style failure never lands in `run_catalog_scan`, so the
    // honored-write there is not a reliable place to bound retries) — see
    // `catalog::scan_requested_due`. Merge-patched under `catalog` so the other
    // `status.catalog` fields (lastRefreshAt, scanRequestHonored, ...) are untouched.
    if plan.token_driven_scan_request {
        create_status["catalog"] = serde_json::json!({
            "scanRequestAttemptAt": chrono::Utc::now().to_rfc3339(),
        });
    }
    io::patch_status(api, name, create_status).await?;
    tracing::info!(repo = %name, repo_kind = R::KIND_STR, backend = backend.kind_str(), namespace = %job_ns, "launched repository bootstrap Job");
    Ok(Action::requeue(Duration::from_secs(15)))
}

/// The owner back-reference label a bootstrap/discovery Job carries:
/// `owner_label` = [`kopiur_api::naming::label_value`] of the repository name
/// (#887; identical up to 63 characters). Pure.
pub(crate) fn bootstrap_job_labels(owner_label: &str, name: &str) -> BTreeMap<String, String> {
    BTreeMap::from([(
        owner_label.to_string(),
        kopiur_api::naming::label_value(name),
    )])
}
