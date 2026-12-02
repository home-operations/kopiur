//! Recent warnings: `Warning` events on kopiur objects within the last hour.

use chrono::{DateTime, Utc};
use k8s_openapi::api::events::v1::Event;
use kube::api::{Api, ListParams};

use super::{Outcome, degraded_for};
use crate::ctx::OpsCtx;

pub(super) async fn check_warnings(ctx: &OpsCtx, now: DateTime<Utc>) -> Outcome {
    let api: Api<Event> = ctx.scoped_api();
    let listed = match api
        .list(&ListParams::default().fields("type=Warning"))
        .await
    {
        Ok(l) => l,
        Err(e) => {
            return degraded_for("list", "events.events.k8s.io", ctx.scope.namespace(), &e);
        }
    };
    let recent = recent_warnings(&listed.items, now);
    if recent.is_empty() {
        Outcome::Pass
    } else {
        // Warnings are informational here — the specific checks above turn the
        // actionable ones into Fails; this is the catch-all surface.
        Outcome::Warn(warnings_note(&recent))
    }
}

/// When one Event last happened: the series' last observation, else the
/// event time, else (core/v1-emitted aggregated events) `lastTimestamp`, else
/// `creationTimestamp` — which is only the FIRST occurrence. **Pure.**
pub(super) fn event_last_seen(e: &Event) -> Option<DateTime<Utc>> {
    let at = e
        .series
        .as_ref()
        .map(|s| s.last_observed_time.0)
        .or_else(|| e.event_time.as_ref().map(|t| t.0))
        .or_else(|| e.deprecated_last_timestamp.as_ref().map(|t| t.0))
        .or_else(|| e.metadata.creation_timestamp.as_ref().map(|t| t.0));
    at.and_then(|t| DateTime::from_timestamp(t.as_second(), 0))
}

/// The Warning Events on kopiur objects seen in the last hour, one line each,
/// deduplicated, **newest first** — a repeated warning by its latest
/// occurrence. [`warnings_note`] caps this list, so the order is what decides
/// which warnings a reader sees: it was alphabetical, and an older warning
/// whose reason sorted early could push the newest failure out of the cap.
/// **Pure.**
pub(super) fn recent_warnings(events: &[Event], now: DateTime<Utc>) -> Vec<String> {
    let cutoff = now - chrono::Duration::hours(1);
    let mut latest: std::collections::BTreeMap<String, DateTime<Utc>> =
        std::collections::BTreeMap::new();
    for (line, at) in events
        .iter()
        .filter(|e| {
            e.regarding
                .as_ref()
                .and_then(|r| r.api_version.as_deref())
                .map(|v| v.starts_with(kopiur_api::GROUP))
                .unwrap_or(false)
        })
        .filter_map(|e| event_last_seen(e).filter(|t| *t > cutoff).map(|at| (e, at)))
        .map(|(e, at)| {
            let line = format!(
                "{} {}/{}: {}",
                e.reason.clone().unwrap_or_default(),
                e.regarding
                    .as_ref()
                    .and_then(|r| r.namespace.clone())
                    .unwrap_or_default(),
                e.regarding
                    .as_ref()
                    .and_then(|r| r.name.clone())
                    .unwrap_or_default(),
                e.note.clone().unwrap_or_default()
            );
            (line, at)
        })
    {
        let seen = latest.entry(line).or_insert(at);
        *seen = (*seen).max(at);
    }
    let mut recent: Vec<(String, DateTime<Utc>)> = latest.into_iter().collect();
    // Newest first; equal times fall back to the text, so the order is stable.
    recent
        .sort_by(|(a_line, a_at), (b_line, b_at)| b_at.cmp(a_at).then_with(|| a_line.cmp(b_line)));
    recent.into_iter().map(|(line, _)| line).collect()
}

/// The recent-warnings sentence, capped: the first five entries of the
/// newest-first list [`recent_warnings`] builds, in full, and a count of the rest, so a noisy hour cannot bury the report.
/// `kubectl get events --field-selector type=Warning -A` lists them all. **Pure.**
pub(super) fn warnings_note(recent: &[String]) -> String {
    const SHOWN: usize = 5;
    let shown = recent
        .iter()
        .take(SHOWN)
        .cloned()
        .collect::<Vec<_>>()
        .join(" | ");
    let rest = recent.len().saturating_sub(SHOWN);
    let more = if rest == 0 {
        String::new()
    } else {
        format!(
            " | (+{rest} more; `kubectl get events -A --field-selector type=Warning` lists them)"
        )
    };
    format!(
        "{} warning(s) on kopiur objects in the last hour: {shown}{more}",
        recent.len()
    )
}
