//! `mover.inheritSecurityContextFrom`: the inherit sources and outcomes, and
//! extracting a workload pod's security contexts (label-selected or the source
//! PVC's consumer).

use k8s_openapi::api::core::v1::{Pod, PodSecurityContext, SecurityContext};
use kube::api::ListParams;
use kube::{Api, ResourceExt};

use kopiur_api::common::PodSelector;
use kopiur_api::secctx_compat::{is_managed_by_kopiur, pod_mounts_claim, sort_running_first};

use crate::error::{Error, Result};

/// A (container, pod) security-context pair.
///
/// Both are `Option` and **either may be `None`** — including both, for a recipe with no
/// `mover` block at all (see [`ResolvedMoverSecurity::contexts`]). The stronger "at least one
/// is `Some`" invariant holds only for [`InheritSource::contexts`], where a fully
/// context-less workload is an error to inherit from; do not assume it here.
pub type InheritedContexts = (Option<SecurityContext>, Option<PodSecurityContext>);

/// One successful inherit: the copied contexts plus **which** pod/container they came from.
/// The provenance is not decoration — it is what lets the reconciler report the mover's
/// identity honestly (naming the pod in a condition/Event) instead of asserting a match from
/// the fact that the inherit code path ran, which is the bug this type exists to prevent.
#[derive(Debug, Clone, PartialEq)]
pub struct InheritSource {
    /// The workload's container + pod security contexts, copied verbatim.
    pub contexts: InheritedContexts,
    /// The pod the contexts were read from.
    pub pod: String,
    /// The container whose `securityContext` was copied. `None` when the pod exposed no
    /// container to choose (only reachable if the pod-level context alone carried the
    /// inherit) — an empty string would encode that as a *valid container named ""*.
    pub container: Option<String>,
}

impl InheritSource {
    /// The **effective** UID these inherited contexts pin, following kubelet precedence
    /// (`container.runAsUser ?? pod.runAsUser`). `None` when the workload pins no UID at
    /// either level — its identity then comes from its image's `USER`, which is unreadable
    /// from the spec, and inheriting contributes no UID at all.
    pub fn uid(&self) -> Option<i64> {
        kopiur_api::common::effective_run_as_user(
            self.contexts.0.as_ref(),
            self.contexts.1.as_ref(),
        )
    }

    /// Whether inheriting contributed **anything the mover would not have had anyway**: an
    /// effective UID, or a group the hardened defaults do not already supply.
    ///
    /// Groups are not a footnote. A workload that pins only `runAsGroup: 1000`, taking its UID
    /// from its image, still lets the mover read `0640` data through the group bit — so "no
    /// UID" alone does not mean inheriting achieved nothing.
    ///
    /// But a group is only a *contribution* if it beats the baseline. The hardened pod default
    /// already sets `fsGroup: 65532`, so a workload that pins nothing but `fsGroup: 65532`
    /// produces a mover byte-identical to the no-inherit default — inheriting was a no-op even
    /// though a group is technically present. Comparing against
    /// [`kopiur_api::common::hardened_pod_security_context`] rather than against "empty" is
    /// what makes this answer the question the caller is actually asking.
    pub fn pins_identity(&self) -> bool {
        use kopiur_api::secctx_compat::mover_identity;

        if self.uid().is_some() {
            return true;
        }
        // Borrow an all-`None` context rather than cloning the real one just to make a ref.
        static EMPTY_SC: std::sync::LazyLock<SecurityContext> =
            std::sync::LazyLock::new(SecurityContext::default);
        let sc = self.contexts.0.as_ref().unwrap_or(&EMPTY_SC);
        let inherited = mover_identity(sc, self.contexts.1.as_ref()).groups;

        // What the mover holds WITHOUT inheriting anything (the lowest merge layer).
        let baseline = mover_identity(
            &kopiur_api::common::hardened_security_context(),
            Some(&kopiur_api::common::hardened_pod_security_context()),
        )
        .groups;
        !inherited.is_subset(&baseline)
    }
}

/// What `inheritSecurityContextFrom` produced for this run. Exhaustively matched by the
/// reconcilers so a new variant cannot be silently ignored (§5.5).
#[derive(Debug, Clone, PartialEq)]
pub enum InheritOutcome {
    /// The recipe requested no inheritance — the explicit contexts are the only source.
    NotRequested,
    /// Inherited from a live workload pod.
    Inherited {
        /// The pod the contexts were read from.
        pod: String,
        /// The container whose `securityContext` was copied; `None` when the pod exposed
        /// none to choose (see [`InheritSource::container`]).
        container: Option<String>,
        /// The effective UID the **inherited layer alone** pins, before the recipe's explicit
        /// context is overlaid (see [`InheritSource::uid`]). Compared against the resolved UID
        /// to detect an inherit that an explicit `runAsUser` silently displaced.
        uid: Option<i64>,
        /// Whether the inherited layer pinned any identity at all — see
        /// [`InheritSource::pins_identity`]. `false` means inheriting was a provable no-op.
        pins_identity: bool,
    },
    /// Inheritance could not resolve a workload pod, and the recipe's explicit context — which
    /// pins a real identity — stands in for it. Never silent: the reconciler reports this.
    Fallback {
        /// The actionable reason inheritance failed, for the condition/Event message.
        reason: String,
    },
    /// Restore-only: inherited the identity RECORDED on the backup
    /// (`inheritSecurityContextFrom.snapshot` — `Snapshot.status.recorded`, decoded
    /// from the `kopiur-meta` kopia tag) instead of reading a live pod.
    InheritedFromSnapshot {
        /// `namespace/name` of the `Snapshot` CR the recorded identity came from.
        snapshot: String,
        /// The recorded EFFECTIVE `runAsUser` the inherited layer contributed
        /// (`RecordedSnapshotMeta::uid`); `None` when the backup mover's UID was
        /// image-determined, so inheriting contributed no UID at all.
        uid: Option<i64>,
        /// Which layer pinned the recorded identity at BACKUP time. Only
        /// [`RecordedSrc::Inherited`] means it tracked the workload — condition
        /// text keys its honesty on this.
        src: kopiur_api::recorded::RecordedSrc,
    },
}

/// The recorded-identity source for a restore's `inheritSecurityContextFrom.snapshot`,
/// resolved by the RESTORE reconciler before
/// [`resolve_mover_security_contexts`](super::resolve_mover_security_contexts) runs: the `Snapshot` CR (direct for
/// `snapshotRef`; via the CR-catalog search for `fromPolicy`/`identity`) and its
/// decoded `status.recorded`, when present.
#[derive(Debug, Clone, PartialEq)]
pub struct SnapshotRecordedSource {
    /// `namespace/name` of the `Snapshot` CR, for condition/Event messages.
    pub snapshot: String,
    /// The CR's `status.recorded`; `None` when the row carries none (pre-feature
    /// or foreign backup) — resolution then holds with an actionable error
    /// unless the explicit context pins a fallback identity.
    pub meta: Option<kopiur_api::recorded::RecordedSnapshotMeta>,
}

/// The mover's recipe-layer security contexts plus how they were arrived at.
///
/// `contexts` feeds [`kopiur_api::common::resolve_mover`] as `recipe_sc`/`recipe_psc`;
/// `outcome` lets the caller report provenance instead of guessing.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedMoverSecurity {
    /// The recipe layer's container + pod contexts.
    pub contexts: InheritedContexts,
    /// How `contexts` was arrived at.
    pub outcome: InheritOutcome,
    /// Pods from an **unfiltered** namespace LIST, reusable by the compat assessment so it
    /// need not LIST again.
    ///
    /// `Some` ONLY on the `pvcConsumer` path, which lists the whole namespace. This is a
    /// correctness invariant, not an optimization toggle:
    ///
    /// - `workloadSelector` lists **label-filtered** ([`resolve_inherited_security_context`]),
    ///   so its result is a subset of the claim's consumers. Feeding it to
    ///   `workload_identities` would narrow the writer set and could flip a
    ///   `LikelyIncompatible` verdict to `Compatible` — a false `SecurityContextCompatible=True`,
    ///   the very bug the honest assessment exists to kill.
    /// - `NotRequested` lists nothing, so an empty `Vec` would be indistinguishable from
    ///   "listed, found zero consumers" and would suppress `True` for every non-inherit run.
    ///
    /// Hence `None` for both: the assessment then does its own unfiltered LIST, as today.
    pub unfiltered_pods: Option<Vec<Pod>>,
}

/// Resolve `inheritSecurityContextFrom` to the workload's **container** AND **pod**
/// security contexts: find a pod in `ns` matching the selector, pick the named
/// container (or the pod's first), and return that container's `securityContext`
/// together with the pod's `spec.securityContext` (so the mover inherits the app's
/// `fsGroup` too, not just its UID). A `Running` pod is preferred so a
/// terminating/pending replica isn't read. Returns `Err(MissingDependency)` — a
/// transient, requeue-on-the-fast-cadence condition — when no pod matches, the named
/// container is absent, or the pod has neither context to inherit.
pub async fn resolve_inherited_security_context(
    client: &kube::Client,
    ns: &str,
    selector: &PodSelector,
) -> Result<InheritSource> {
    let query = kopiur_api::expand::label_selector_string(&selector.pod_selector);
    if query.is_empty() {
        return Err(Error::MissingDependency(format!(
            "mover.inheritSecurityContextFrom.podSelector is empty in namespace `{ns}`. Fix: \
             set matchLabels or matchExpressions to select the workload pod to inherit from"
        )));
    }
    let api: Api<Pod> = Api::namespaced(client.clone(), ns);
    let pods = api.list(&ListParams::default().labels(&query)).await?.items;
    inherited_security_context_from_pods(&pods, selector.container.as_deref(), ns, &query)
}

/// Pure core of [`resolve_inherited_security_context`]: from the pods matching the
/// selector, pick a workload pod, then return its chosen container's
/// `securityContext` and the pod-level `spec.securityContext`.
///
/// The pick is the same rule as [`pvc_consumer_security_context_from_pods`]:
/// **kopiur-managed pods are excluded** (a selector that also matches a mover must
/// never inherit from it) and the rest are ordered `Running` first, then by
/// `(namespace, name)`, so the same pod — and therefore the same UID/GID — is
/// chosen across reconciles, HA leaders and restarts. Returns an actionable
/// `Err(MissingDependency)` when no non-kopiur pod matches, the named container is
/// absent, or the pod sets **neither** a container nor a pod securityContext to
/// inherit. Pure (the `list` IO is the caller's) so the pick/extract logic is
/// unit-tested directly.
pub fn inherited_security_context_from_pods(
    pods: &[Pod],
    container: Option<&str>,
    ns: &str,
    query: &str,
) -> Result<InheritSource> {
    let mut candidates: Vec<&Pod> = pods.iter().filter(|p| !is_managed_by_kopiur(p)).collect();
    sort_running_first(&mut candidates);
    let Some(pod) = candidates.first() else {
        return Err(Error::MissingDependency(format!(
            "no pod matches mover.inheritSecurityContextFrom (`{query}`) in namespace `{ns}`; \
             the workload must be running to inherit its UID/GID. Scale it up, or fix \
             podSelector.matchLabels. To keep backups running while it is down, set \
             mover.securityContext.runAsUser as a fallback."
        )));
    };
    // `None` claim: a label selector names a workload, not a volume, so there is no claim to
    // identify the app container by — an unnamed container falls back to the pod's first.
    extract_inherited_contexts(pod, container, None, ns)
}

/// Extract the inherited `(container, pod)` security contexts from one chosen workload
/// pod, plus the pod-level `spec.securityContext`. Shared by `workloadSelector` and
/// `pvcConsumer`. Errors when the named container is absent or the pod sets neither context.
///
/// Container choice, in order: the **named** container (a config error if absent); else, when
/// `claim` is known (`pvcConsumer`), the single container that **mounts the claim**; else the
/// pod's first. The claim-mounter step matters on sidecar-injected pods, where "first" is
/// whatever the injector prepended (`istio-proxy`, uid 1337) rather than the app that wrote
/// the data.
fn extract_inherited_contexts(
    pod: &Pod,
    container: Option<&str>,
    claim: Option<&str>,
    ns: &str,
) -> Result<InheritSource> {
    let containers = pod
        .spec
        .as_ref()
        .map(|s| s.containers.as_slice())
        .unwrap_or(&[]);
    let chosen = match container {
        Some(name) => Some(containers.iter().find(|c| c.name == name).ok_or_else(|| {
            Error::MissingDependency(format!(
                "pod `{}` (matched by mover.inheritSecurityContextFrom in `{ns}`) has no \
                 container `{name}`. Fix: correct `inheritSecurityContextFrom.container`",
                pod.name_any()
            ))
        })?),
        None => claim
            .and_then(|c| kopiur_api::secctx_compat::container_mounting_claim(pod, c))
            .or_else(|| containers.first()),
    };
    let container_sc = chosen.and_then(|c| c.security_context.clone());
    let pod_sc = pod.spec.as_ref().and_then(|s| s.security_context.clone());
    if container_sc.is_none() && pod_sc.is_none() {
        return Err(Error::MissingDependency(format!(
            "pod `{}` (mover.inheritSecurityContextFrom, `{ns}`) sets no securityContext, so \
             there is nothing to inherit; its UID comes from its container image. Set runAsUser \
              on the workload, or set mover.securityContext.runAsUser to that UID.",
            pod.name_any()
        )));
    }
    Ok(InheritSource {
        contexts: (container_sc, pod_sc),
        pod: pod.name_any(),
        container: chosen.map(|c| c.name.clone()),
    })
}

/// Resolve `inheritSecurityContextFrom.pvcConsumer` (backup sources only): find the
/// workload pod(s) that mount the backup source PVC `claim` in `ns` and inherit one's
/// security context — so the mover's UID/GID matches the workload *by construction*, with
/// no hand-written selector. `Err(MissingDependency)` (transient, requeue) when there is no
/// source PVC, or no non-kopiur pod currently mounts it.
pub async fn resolve_pvc_consumer_security_context(
    client: &kube::Client,
    ns: &str,
    source_pvc: Option<&str>,
    container: Option<&str>,
) -> Result<(InheritSource, Vec<Pod>)> {
    let claim = source_pvc.ok_or_else(|| {
        Error::MissingDependency(
            "mover.inheritSecurityContextFrom.pvcConsumer needs a backup with a single PVC \
             source, and this run has none. Fix: use workloadSelector or set \
             mover.securityContext"
                .to_string(),
        )
    })?;
    let api: Api<Pod> = Api::namespaced(client.clone(), ns);
    // Unfiltered on purpose: the compat assessment needs EVERY pod mounting the claim, so
    // this list is handed back for reuse rather than re-listed. See `ResolvedMoverSecurity`.
    let pods = api.list(&ListParams::default()).await?.items;
    let source = pvc_consumer_security_context_from_pods(&pods, claim, ns, container)?;
    Ok((source, pods))
}

/// Pure core of [`resolve_pvc_consumer_security_context`]: from all pods in the namespace,
/// pick the workload consuming `claim` and return its security contexts. **Excludes
/// kopiur-managed pods** (the mover itself mounts the source PVC — it must never inherit
/// from itself). Selection is deterministic: a `Running` consumer is preferred, ties broken
/// by `(namespace, name)` so the same pod is chosen across reconciles. Pure (the `list` IO
/// is the caller's) so the discovery/pick is unit-tested directly.
pub fn pvc_consumer_security_context_from_pods(
    pods: &[Pod],
    claim: &str,
    ns: &str,
    container: Option<&str>,
) -> Result<InheritSource> {
    let mut consumers: Vec<&Pod> = pods
        .iter()
        .filter(|p| pod_mounts_claim(p, claim))
        .filter(|p| !is_managed_by_kopiur(p))
        .collect();
    // Deterministic order: Running first, then lexicographic (namespace, name).
    sort_running_first(&mut consumers);
    let pod = consumers.first().ok_or_else(|| {
        Error::MissingDependency(format!(
            "no running workload pod mounts the backup source PVC `{claim}` in namespace \
             `{ns}`, so pvcConsumer has no UID/GID to inherit. Scale the workload up. To \
             keep backups running while it is down, set mover.securityContext.runAsUser as a \
             fallback."
        ))
    })?;
    // Pass the claim: with no explicit `container`, prefer the one that actually MOUNTS the
    // source PVC over the pod's first, which on a sidecar-injected pod is the injected proxy.
    extract_inherited_contexts(pod, container, Some(claim), ns)
}
