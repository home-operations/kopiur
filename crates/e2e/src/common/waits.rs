//! Polling a CR's `status` (phase, conditions, Ready) and waiting for a mover Job.

use super::*;

/// Poll a CR until `status.phase == want_phase`.
pub async fn wait_phase<K>(api: &Api<K>, name: &str, want_phase: &str) -> anyhow::Result<()>
where
    K: kube::Resource + Clone + DeserializeOwned + Serialize + std::fmt::Debug,
    <K as kube::Resource>::DynamicType: Default,
{
    wait_until(
        &format!("{name} phase={want_phase}"),
        default_timeout(),
        poll_interval(),
        || async {
            let Some(obj) = api.get_opt(name).await? else {
                return Ok(None);
            };
            let v = serde_json::to_value(&obj).unwrap_or_default();
            let phase = v
                .get("status")
                .and_then(|s| s.get("phase"))
                .and_then(|p| p.as_str())
                .unwrap_or("");
            Ok((phase == want_phase).then_some(()))
        },
    )
    .await
}

/// Read a CR's `status` as JSON (or `null`).
pub async fn status_json<K>(api: &Api<K>, name: &str) -> serde_json::Value
where
    K: kube::Resource + Clone + DeserializeOwned + Serialize + std::fmt::Debug,
    <K as kube::Resource>::DynamicType: Default,
{
    match api.get_opt(name).await.ok().flatten() {
        Some(obj) => serde_json::to_value(&obj)
            .ok()
            .and_then(|v| v.get("status").cloned())
            .unwrap_or(serde_json::Value::Null),
        None => serde_json::Value::Null,
    }
}

/// A typed kube object's `status` as JSON (or `null` when it has none / does not
/// serialize). The synchronous sibling of [`status_json`] for an object already in
/// hand (e.g. the result of a `wait_until` poll).
pub fn status_of<K: Serialize>(obj: &K) -> serde_json::Value {
    serde_json::to_value(obj)
        .ok()
        .and_then(|v| v.get("status").cloned())
        .unwrap_or(serde_json::Value::Null)
}

/// The condition object `status.conditions[type=type_]`, if present.
pub fn find_condition<'a>(
    status: &'a serde_json::Value,
    type_: &str,
) -> Option<&'a serde_json::Value> {
    status
        .get("conditions")
        .and_then(|c| c.as_array())
        .and_then(|a| {
            a.iter()
                .find(|c| c.get("type").and_then(|t| t.as_str()) == Some(type_))
        })
}

/// `status.conditions[type=type_].<field>` as a string (`status`, `reason`,
/// `message`, …), or `None` when the condition or the field is absent.
pub fn condition_field(status: &serde_json::Value, type_: &str, field: &str) -> Option<String> {
    find_condition(status, type_)
        .and_then(|c| c.get(field))
        .and_then(|f| f.as_str())
        .map(str::to_string)
}

/// Poll a CR until its `status.conditions[type=type_].status` equals `want`,
/// returning the matching condition object.
pub async fn wait_condition<K>(
    api: &Api<K>,
    name: &str,
    type_: &str,
    want: &str,
) -> anyhow::Result<serde_json::Value>
where
    K: kube::Resource + Clone + DeserializeOwned + Serialize + std::fmt::Debug,
    <K as kube::Resource>::DynamicType: Default,
{
    wait_until(
        &format!("{name} {type_}={want}"),
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_json(api, name).await;
            let cond = find_condition(&s, type_).cloned();
            Ok(cond.filter(|c| c.get("status").and_then(|s| s.as_str()) == Some(want)))
        },
    )
    .await
}

/// Wait until a CR's kstatus `Ready` condition is `True`, returning the condition.
///
/// Prefer this over a bare [`wait_phase`] whenever the next thing you assert is a
/// controller-HEALED field — a kstatus condition, `status.hooks.*`, a
/// `kopiur_resource_phase` metric, or anything else written *after* the terminal
/// phase. Kopiur writes terminal state in two passes: the mover stamps the
/// terminal `status.phase`, then the controller's FOLLOW-UP reconcile heals the
/// derived fields a beat later (that reconcile is debounced). Gating on the phase
/// and reading a healed field immediately races that heal and reads a stale value
/// — the exact bug behind `restore_completed_reports_kstatus_ready`,
/// `http_request_post_hook_hits_in_cluster_receiver`, and
/// `metrics_reflect_backup_lifecycle`. Gating on `Ready=True` waits for the heal.
/// See `docs/src/content/docs/dev/watch-and-reconcile.md` ("Two-pass terminal heal").
pub async fn wait_ready<K>(api: &Api<K>, name: &str) -> anyhow::Result<serde_json::Value>
where
    K: kube::Resource + Clone + DeserializeOwned + Serialize + std::fmt::Debug,
    <K as kube::Resource>::DynamicType: Default,
{
    wait_condition(api, name, "Ready", "True").await
}

/// Wait until the mover `Job` named `name` (in `ns`) exists, returning it.
pub async fn wait_for_job(jobs: &Api<Job>, name: &str) -> Job {
    wait_until(
        &format!("mover Job {name} created"),
        default_timeout(),
        poll_interval(),
        || async { jobs.get_opt(name).await },
    )
    .await
    .unwrap_or_else(|_| panic!("mover Job {name} should be created"))
}

#[cfg(test)]
mod tests;
