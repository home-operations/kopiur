//! RAW kopia against a scenario's isolated filesystem repository: what the
//! repository really holds, and changes made behind Kopiur's back.

use super::*;

use k8s_openapi::api::core::v1::Pod;

/// Run `kopia <args>` against the isolated repo dir of `subpath` (the shared
/// repository password) in a one-shot pod named `pod`, and return its output.
/// Panics when kopia fails, with its output.
///
/// This reads the repository itself, so unlike
/// [`observed_snapshot_count`] it can tell WHICH manifests exist, and read
/// policies, and unlike a CR it cannot repeat a claim Kopiur made.
pub async fn raw_kopia(client: &Client, pod: &str, subpath: &str, args: &[&str]) -> String {
    ensure_repo(client, subpath).await;
    let pods: Api<Pod> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    // An in-place retry of the scenario finds the previous attempt's pod.
    drop_raw_kopia_pod(&pods, pod).await;
    pods.create(
        &PostParams::default(),
        &crate::builders::repo_kopia_pod(E2E_NAMESPACE, pod, subpath, args),
    )
    .await
    .unwrap_or_else(|e| panic!("create raw kopia pod {pod}: {e}"));
    crate::wait::pod_succeeded(client, E2E_NAMESPACE, pod)
        .await
        .unwrap_or_else(|e| panic!("`kopia {}` in {subpath}: {e:#}", args.join(" ")));
    let out = crate::wait::pod_logs(client, E2E_NAMESPACE, pod)
        .await
        .unwrap_or_else(|e| panic!("read the output of raw kopia pod {pod}: {e:#}"));
    drop_raw_kopia_pod(&pods, pod).await;
    out
}

async fn drop_raw_kopia_pod(pods: &Api<Pod>, pod: &str) {
    let _ = pods
        .delete(pod, &DeleteParams::default().grace_period(0))
        .await;
    wait_until(
        &format!("raw kopia pod {pod} is gone"),
        default_timeout(),
        poll_interval(),
        || async { Ok(pods.get_opt(pod).await?.is_none().then_some(())) },
    )
    .await
    .unwrap_or_else(|e| panic!("raw kopia pod {pod} should delete: {e}"));
}

/// Parse the JSON array in `out`. Pod logs merge stderr into stdout, so any line
/// kopia prints before the array is skipped. Panics when there is none: an
/// unreadable listing must never pass for an empty one.
pub fn json_array(out: &str) -> Vec<serde_json::Value> {
    let start = out
        .lines()
        .position(|l| l.starts_with('['))
        .unwrap_or_else(|| panic!("no JSON array in kopia output:\n{out}"));
    let json: String = out
        .lines()
        .skip(start)
        .flat_map(|l| [l, "\n"])
        .collect::<String>();
    serde_json::Deserializer::from_str(&json)
        .into_iter::<Vec<serde_json::Value>>()
        .next()
        .and_then(Result::ok)
        .unwrap_or_else(|| panic!("kopia output is not a JSON array:\n{out}"))
}

/// Every snapshot manifest in the repo dir of `subpath`, whatever its identity
/// and whether or not a `Snapshot` CR knows it
/// (`kopia snapshot list --all --json`).
pub async fn raw_snapshots(client: &Client, pod: &str, subpath: &str) -> Vec<serde_json::Value> {
    json_array(
        &raw_kopia(
            client,
            pod,
            subpath,
            &["snapshot", "list", "--all", "--json"],
        )
        .await,
    )
}

/// The `id` of each manifest [`raw_snapshots`] returned.
pub fn manifest_ids(snapshots: &[serde_json::Value]) -> std::collections::BTreeSet<String> {
    snapshots
        .iter()
        .map(|s| {
            s["id"]
                .as_str()
                .unwrap_or_else(|| panic!("a manifest without an id: {s}"))
                .to_string()
        })
        .collect()
}

#[cfg(test)]
mod tests;
