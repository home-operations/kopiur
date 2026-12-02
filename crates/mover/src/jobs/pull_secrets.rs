//! Registry `imagePullSecrets` for mover pods: parsing the comma-separated
//! config value and rendering the pod-spec field.

use k8s_openapi::api::core::v1::LocalObjectReference;

/// Parse a comma-separated list of registry Secret NAMES (the value of the
/// controller's/console's `KOPIUR_MOVER_IMAGE_PULL_SECRETS`) into pod
/// `imagePullSecrets` references: entries are trimmed, empties dropped, and
/// duplicates removed keeping the first occurrence's order. `"a, ,b,a"` →
/// `[a, b]`; `""` → `[]`.
pub fn parse_image_pull_secrets(raw: &str) -> Vec<LocalObjectReference> {
    image_pull_secret_refs(&parse_image_pull_secret_names(raw))
}

/// [`parse_image_pull_secrets`] as bare names, for callers whose config types
/// keep `Eq` (k8s-openapi's `LocalObjectReference` is `PartialEq` only).
pub fn parse_image_pull_secret_names(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for name in raw.split(',').map(str::trim).filter(|n| !n.is_empty()) {
        if !out.iter().any(|seen| seen == name) {
            out.push(name.to_string());
        }
    }
    out
}

/// Secret names → pod `imagePullSecrets` references, order preserved.
pub fn image_pull_secret_refs(names: &[String]) -> Vec<LocalObjectReference> {
    names
        .iter()
        .map(|name| LocalObjectReference { name: name.clone() })
        .collect()
}

/// The pod-spec `imagePullSecrets` value: `None` when there are none, so a pod
/// without a private registry renders exactly as it did before the field was
/// wired (no `imagePullSecrets: []`). Shared by the mover Job and the kopia
/// server Deployment.
pub fn image_pull_secrets_field(
    secrets: &[LocalObjectReference],
) -> Option<Vec<LocalObjectReference>> {
    (!secrets.is_empty()).then(|| secrets.to_vec())
}
