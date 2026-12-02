//! Shaping and persisting a [`BootstrapResult`]: catalog-preparation logging,
//! the ConfigMap size backstop, and the result ConfigMap write.

use tracing::{error, info, warn};

use kopiur_mover::bootstrap::{BootstrapResult, RESULT_CONFIGMAP_KEY};
use kopiur_mover::env::RESULT_CONFIGMAP;
use kopiur_mover::error::{MoverError, Result};
use kopiur_mover::status::kube_client;
use kopiur_mover::workspec::MoverWorkSpec;

/// A fresh per-run salt for the catalog membership digest (issue #476): the
/// wall clock's nanoseconds. It only has to differ between runs so a truncated
/// hash collision (which can only ever KEEP a stale row) does not persist from
/// scan to scan — it is not a secret. Kept at the call site so
/// [`kopiur_mover::bootstrap::prepare_catalog_entries`] stays pure.
pub(crate) fn digest_salt() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        // A clock before 1970 is absurd but not fatal: any constant salt is
        // still correct, just not re-rolled.
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

/// Log what [`kopiur_mover::bootstrap::prepare_catalog_entries`] produced: one
/// info line per scan, plus a warning when the membership digest is missing.
/// All informational: the mover returns the result either way, and the
/// controller derives (and surfaces) the catalog coverage from it.
pub(crate) fn log_catalog_preparation(
    prepared: &kopiur_mover::bootstrap::PreparedCatalog,
    snapshot_count: Option<i64>,
    cap: usize,
) {
    let (digest_ids, digest_width) = match &prepared.listed_ids {
        Some(kopiur_mover::digest::ListedIds::Digest(d)) => (Some(d.count), Some(d.width)),
        Some(kopiur_mover::digest::ListedIds::Invalid(_)) | None => (None, None),
    };
    info!(
        snapshot_count,
        returned = prepared.entries.len(),
        cap,
        truncated = prepared.truncated,
        foreign_dropped = prepared.foreign_suffix_dropped,
        digest_ids,
        digest_width,
        "prepared the catalog"
    );
    warn_if_digest_missing(prepared.listed_ids.as_ref(), snapshot_count);
}

/// Warn when a scan could not carry a membership digest (issue #476). Split
/// from [`log_catalog_preparation`] only to keep each under the complexity bar.
fn warn_if_digest_missing(
    listed_ids: Option<&kopiur_mover::digest::ListedIds>,
    snapshot_count: Option<i64>,
) {
    let why = match listed_ids {
        Some(kopiur_mover::digest::ListedIds::Digest(_)) => return,
        // Never produced by `prepare_catalog_entries`; matched so a future
        // change that does produce it is still reported.
        Some(kopiur_mover::digest::ListedIds::Invalid(reason)) => {
            format!("the mover built an invalid digest ({reason}); this is a kopiur bug")
        }
        None => "too many snapshots to track. Fix: lower the snapshot count with retention \
                 and maintenance"
            .to_string(),
    };
    warn!(
        snapshot_count,
        budget_bytes = kopiur_mover::digest::DIGEST_BUDGET_BYTES,
        why = %why,
        "catalog coverage will be Partial: discovered Snapshots whose kopia snapshots \
         were deleted outside the window will not be removed (spec.catalog.retain still \
         applies)"
    );
}

/// Apply the ConfigMap size backstop (issue #237) to a bootstrap result, warning
/// if trailing discovered entries had to be trimmed. The count cap
/// (`MAX_RETURNED_SNAPSHOTS`) is not a size cap, so a large catalog could otherwise
/// produce a result the apiserver rejects — wedging the repository at
/// `Bootstrapped: False` forever. The trimming decision itself is the pure,
/// unit-tested [`kopiur_mover::bootstrap::enforce_result_size_budget`]; it trims
/// only the materialization window, never the membership digest (issue #476).
fn size_guarded_result(result: &BootstrapResult) -> BootstrapResult {
    let guarded = kopiur_mover::bootstrap::enforce_result_size_budget(
        result.clone(),
        kopiur_mover::bootstrap::RESULT_SIZE_BUDGET_BYTES,
    );
    if guarded.snapshots.len() < result.snapshots.len() {
        warn!(
            kept = guarded.snapshots.len(),
            total = result.snapshots.len(),
            "bootstrap result too large for the ConfigMap; dropped the oldest discovered \
             entries"
        );
    }
    guarded
}

/// Persist a [`BootstrapResult`] into the work-spec ConfigMap (best-effort). The
/// controller reads it from key [`RESULT_CONFIGMAP_KEY`].
pub(crate) async fn write_bootstrap_result(
    spec: &MoverWorkSpec,
    result: &BootstrapResult,
    result_configmap: Option<&str>,
) {
    let cm_name = match result_configmap {
        Some(n) => n,
        None => {
            warn!("{RESULT_CONFIGMAP} unset; bootstrap result not persisted");
            return;
        }
    };
    let ns = &spec.target_ref.namespace;
    let guarded = size_guarded_result(result);
    match write_result_configmap(cm_name, ns, &guarded).await {
        Ok(()) => info!(configmap = %cm_name, "wrote bootstrap result"),
        // Loud (issue #237): a rejected write leaves the controller unable to read
        // the result, so the Repository stays `Bootstrapped: False` and all backup
        // work is gated. The size guard above should prevent the 1 MiB case, so a
        // failure here points at RBAC or another apiserver rejection worth surfacing.
        Err(e) => error!(
            error = %e,
            configmap = %cm_name,
            entries = guarded.snapshots.len(),
            "could not write the bootstrap result, so the repository stays \
             Bootstrapped=False. Fix: check the mover's ConfigMap RBAC"
        ),
    }
}

/// Merge-patch the result JSON into the ConfigMap's `data` (adds
/// [`RESULT_CONFIGMAP_KEY`] without disturbing the work-spec key).
async fn write_result_configmap(
    cm_name: &str,
    namespace: &str,
    result: &BootstrapResult,
) -> Result<()> {
    use k8s_openapi::api::core::v1::ConfigMap;
    use kube::api::{Patch, PatchParams};

    let client = kube_client().await?;
    let api: kube::Api<ConfigMap> = kube::Api::namespaced(client, namespace);
    let body = serde_json::json!({
        "data": {
            RESULT_CONFIGMAP_KEY: serde_json::to_string(result)
                .map_err(|source| MoverError::ResultSerialize { source })?
        }
    });
    api.patch(
        cm_name,
        &PatchParams::apply("kopiur.home-operations.com/mover"),
        &Patch::Merge(&body),
    )
    .await
    .map_err(|source| MoverError::ResultConfigMapPatch {
        configmap: cm_name.to_string(),
        namespace: namespace.to_string(),
        source: Box::new(source),
    })?;
    Ok(())
}
