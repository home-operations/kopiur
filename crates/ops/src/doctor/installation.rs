//! Installation checks: CRDs present at this plugin's schema vintage, the
//! operator Deployment, and the live webhook admission probe.

use std::collections::BTreeSet;

use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition;
use kopiur_api::{ClusterRepository, Repository, Restore, Snapshot, SnapshotPolicy};
use kube::ResourceExt;
use kube::api::{Api, ListParams, PostParams};
use kube::core::CustomResourceExt as KubeCustomResourceExt;

use super::{Denial, Outcome, degraded_for, is_forbidden};
use crate::ctx::OpsCtx;
use crate::error::short_kube_error;

/// The 9 CRD names doctor expects, from the same types the plugin is built
/// against (so "installed" means "this plugin's schema vintage exists").
pub(super) fn expected_crds() -> Vec<(String, CustomResourceDefinition)> {
    fn entry<K: KubeCustomResourceExt>() -> (String, CustomResourceDefinition) {
        let crd = K::crd();
        (crd.metadata.name.clone().unwrap_or_default(), crd)
    }
    vec![
        entry::<Repository>(),
        entry::<ClusterRepository>(),
        entry::<SnapshotPolicy>(),
        entry::<Snapshot>(),
        entry::<kopiur_api::SnapshotSchedule>(),
        entry::<Restore>(),
        entry::<kopiur_api::Maintenance>(),
        entry::<kopiur_api::RepositoryReplication>(),
        entry::<kopiur_api::SnapshotReplication>(),
    ]
}

/// Top-level `spec` fields of the plugin's compiled-in `v1alpha1` schema that
/// the LIVE CRD lacks — the "stale CRD schema" signal. **Pure.**
///
/// Why this matters: Helm never upgrades the chart's `crds/` directory, so an
/// operator upgrade can leave old CRD schemas behind — and the apiserver then
/// silently PRUNES any new spec field from applied objects. For
/// `SnapshotPolicy.spec.repositories` the prune is at least loud downstream
/// (the webhook refuses the neither-field shape), but for most fields it is a
/// silent no-op, which is why doctor checks the live schema directly. One
/// direction only: a live CRD with EXTRA fields (cluster newer than the
/// plugin) is fine, matching the newer-CRD tolerance elsewhere in doctor.
pub(super) fn missing_spec_fields(
    expected: &CustomResourceDefinition,
    live: &CustomResourceDefinition,
) -> Vec<String> {
    fn spec_field_names(crd: &CustomResourceDefinition) -> Option<BTreeSet<String>> {
        let version = crd
            .spec
            .versions
            .iter()
            .find(|v| v.name == kopiur_api::VERSION)?;
        let schema = version.schema.as_ref()?.open_api_v3_schema.as_ref()?;
        let spec = schema.properties.as_ref()?.get("spec")?;
        Some(spec.properties.as_ref()?.keys().cloned().collect())
    }
    let Some(expected_fields) = spec_field_names(expected) else {
        return Vec::new();
    };
    match spec_field_names(live) {
        // No readable v1alpha1 spec schema at all: everything is missing.
        None => expected_fields.into_iter().collect(),
        Some(live_fields) => expected_fields.difference(&live_fields).cloned().collect(),
    }
}

pub(super) async fn check_crds(ctx: &OpsCtx) -> Outcome {
    let api: Api<CustomResourceDefinition> = Api::all(ctx.client.clone());
    let mut missing = Vec::new();
    for (name, expected) in expected_crds() {
        match api.get_opt(&name).await {
            Ok(Some(crd)) => {
                let serves_v1alpha1 = crd
                    .spec
                    .versions
                    .iter()
                    .any(|v| v.name == kopiur_api::VERSION && v.served);
                if !serves_v1alpha1 {
                    return Outcome::Fail {
                        what: format!("CRD {name} does not serve {}", kopiur_api::VERSION),
                        why: "this plugin (and the operator) speak v1alpha1 only".into(),
                        fix: "upgrade the kopiur CRDs (helm upgrade, or apply deploy/crds/)".into(),
                    };
                }
                let stale = missing_spec_fields(&expected, &crd);
                if !stale.is_empty() {
                    return Outcome::Fail {
                        what: format!(
                            "CRD {name} schema is stale: missing spec field(s) {}",
                            stale.join(", ")
                        ),
                        why: "Helm does not upgrade CRDs, so the API server drops these fields \
                              from every object you apply"
                            .into(),
                        fix: "kubectl apply --server-side -f deploy/crds/ (or your GitOps CRD \
                              upgrade path)"
                            .into(),
                    };
                }
            }
            Ok(None) => missing.push(name),
            Err(e) => return degraded_for("get", "customresourcedefinitions", None, &e),
        }
    }
    if missing.is_empty() {
        Outcome::Pass
    } else {
        Outcome::Fail {
            what: format!("missing CRD(s): {}", missing.join(", ")),
            why: "without the CRDs the API server rejects every kopiur object".into(),
            fix:
                "install kopiur (helm install kopiur oci://ghcr.io/home-operations/charts/kopiur) \
                  or apply deploy/crds/"
                    .into(),
        }
    }
}

/// **Pure.** The "nothing matched" text for a Deployment lookup, naming WHERE
/// we looked. A caller that pinned the operator namespace searched only there,
/// and the unqualified wording would send the reader hunting cluster-wide for
/// something we never asked about.
pub(super) fn deployment_not_found(
    component: &str,
    operator_namespace: Option<&str>,
    selector: &str,
) -> String {
    match operator_namespace {
        Some(ns) => {
            format!("no {component} Deployment found in namespace {ns} (label {selector})")
        }
        None => format!("no {component} Deployment found (label {selector})"),
    }
}

/// Find kopiur Deployments by the chart's labels — across namespaces, or in
/// `operator_namespace` when the caller already knows where the operator runs.
/// Returns the outcome plus whether the Deployment EXISTS at all (the admission
/// probe gates on existence — a present-but-unready webhook should be probed,
/// since that is exactly when "failed calling webhook" surfaces).
pub(super) async fn check_deployment(
    ctx: &OpsCtx,
    operator_namespace: Option<&str>,
    component: &str,
    required: bool,
) -> (Outcome, bool) {
    let api: Api<Deployment> = match operator_namespace {
        Some(ns) => Api::namespaced(ctx.client.clone(), ns),
        None => Api::all(ctx.client.clone()),
    };
    let selector = format!("app.kubernetes.io/name=kopiur,app.kubernetes.io/component={component}");
    let listed = match api.list(&ListParams::default().labels(&selector)).await {
        Ok(l) => l,
        Err(e) => {
            return (
                degraded_for("list", "deployments", operator_namespace, &e),
                true,
            );
        }
    };
    let missing = deployment_not_found(component, operator_namespace, &selector);
    let Some(deploy) = listed.items.first() else {
        if !required {
            return (
                Outcome::Warn(format!("{missing}; skipped if not installed")),
                false,
            );
        }
        return (
            Outcome::Fail {
                what: missing,
                why: "without the controller nothing reconciles — backups will not run".into(),
                fix: "install kopiur (helm install …) or check the release's namespace".into(),
            },
            false,
        );
    };
    let ready = deploy
        .status
        .as_ref()
        .and_then(|s| s.ready_replicas)
        .unwrap_or(0);
    let outcome = if ready >= 1 {
        Outcome::Pass
    } else {
        Outcome::Fail {
            what: format!(
                "{component} Deployment {}/{} has 0 ready replicas",
                deploy.metadata.namespace.clone().unwrap_or_default(),
                deploy.name_any()
            ),
            why: "the pods are not Ready (crash loop, image pull, scheduling, …)".into(),
            fix: format!(
                "kubectl -n {} describe deploy/{} and check the pod events/logs",
                deploy.metadata.namespace.clone().unwrap_or_default(),
                deploy.name_any()
            ),
        }
    };
    (outcome, true)
}

/// Live admission probe: a dry-run create of a deliberately-invalid
/// SnapshotPolicy. Denied = the webhook intercepts (healthy); admitted = it is
/// not intercepting; transport error = broken wiring. Zero cluster mutation
/// (server-side dryRun).
pub(super) async fn check_webhook_admission(ctx: &OpsCtx, webhook_installed: bool) -> Outcome {
    if !webhook_installed {
        return Outcome::Warn(
            "webhook not installed; specs are only checked by the controller, not at apply time"
                .into(),
        );
    }
    let ns = ctx.namespace.as_str();
    let api: Api<SnapshotPolicy> = Api::namespaced(ctx.client.clone(), ns);
    // Invalid on purpose: a ClusterRepository ref must not carry a namespace
    // (api::validate refuses it; shared by webhook and controller).
    let invalid: SnapshotPolicy = serde_json::from_value(serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "SnapshotPolicy",
        "metadata": { "name": "kopiur-doctor-probe", "namespace": ns },
        "spec": {
            "repository": { "kind": "ClusterRepository", "name": "x", "namespace": "not-allowed" },
            "sources": [ { "pvc": { "name": "x" } } ]
        }
    }))
    .expect("probe fixture");
    // The probe never persists anything (server-side `dryRun`), so the context's
    // field manager only ever shows up in an apiserver audit entry — but it
    // still names which front end ran the probe.
    let params = PostParams {
        dry_run: true,
        field_manager: Some(ctx.field_manager.clone()),
    };
    let result = api.create(&params, &invalid).await;
    classify_admission_probe(result.as_ref().map(|_| ()), ns)
}

/// **Pure.** What the admission probe's answer means. `namespace` is where the
/// dry run was sent.
///
/// The order matters. A webhook denial can arrive as a 403, so the two
/// "denied the request" arms and the "failed calling webhook" arm are read
/// before the 403 arm: only a refusal that is none of those is the caller
/// lacking `create`.
pub fn classify_admission_probe(result: Result<(), &kube::Error>, namespace: &str) -> Outcome {
    let message = match result {
        Err(kube::Error::Api(status)) => status.message.as_str(),
        Ok(()) | Err(_) => "",
    };
    let denied_by_a_webhook = message.contains("denied the request");
    match result {
        // Denied BY KOPIUR's webhook: reachable and validating. Healthy. (The
        // apiserver names the denying webhook; a Kyverno/OPA denial must not
        // mask a broken kopiur webhook behind failurePolicy: Ignore.)
        Err(_) if denied_by_a_webhook && message.contains("kopiur") => Outcome::Pass,
        Err(_) if denied_by_a_webhook => Outcome::Warn(format!(
            "a non-kopiur webhook denied the probe, so kopiur's webhook could not be \
             checked: {message}"
        )),
        // Admitted: the webhook did NOT intercept an invalid object.
        Ok(()) => Outcome::Fail {
            what: "an invalid SnapshotPolicy passed admission (dry-run)".into(),
            why: "the webhook is not checking kopiur objects, so bad specs fail later instead \
                  of at apply time"
                .into(),
            fix: "check the ValidatingWebhookConfiguration, the webhook Service, and the \
                  webhook pod logs"
                .into(),
        },
        // Webhook wired but unreachable: the failurePolicy surfaces as an error.
        Err(_) if message.contains("failed calling webhook") => Outcome::Fail {
            what: "the API server cannot call the kopiur webhook".into(),
            why: format!("admission requests error instead of validating: {message}"),
            fix: "check the webhook Service, the CA bundle, and the webhook pod logs \
                  (kubectl -n <ns> logs deploy/<release>-webhook)"
                .into(),
        },
        Err(e) if is_forbidden(e) => Outcome::NotPermitted(vec![Denial::new(
            "create",
            "snapshotpolicies",
            Some(namespace),
        )]),
        Err(e) => Outcome::Warn(format!(
            "admission probe inconclusive: {}",
            short_kube_error(e)
        )),
    }
}
