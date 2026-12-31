//! Recent warnings: `Warning` events on kopiur objects within the last hour.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use k8s_openapi::api::events::v1::Event;
use kube::api::{Api, ListParams};

use super::{
    CheckResult, DoctorCheck, FindingKind, FindingSeverity, FindingTarget, ObjectFinding,
    OtherObjectFinding, Outcome, SUMMARY_CAP, degraded_for, join_capped,
};
use crate::ctx::OpsCtx;

/// The recent-warnings check. `event_text` is applied to every event note it
/// quotes ([`DoctorParams::event_text`](super::DoctorParams::event_text)).
pub(super) async fn check_warnings(
    ctx: &OpsCtx,
    event_text: fn(&str) -> String,
    now: DateTime<Utc>,
) -> CheckResult {
    let api: Api<Event> = ctx.scoped_api();
    match api
        .list(&ListParams::default().fields("type=Warning"))
        .await
    {
        Ok(listed) => warnings_result(&recent_warnings(&listed.items, now, event_text)),
        Err(e) => CheckResult::new(
            DoctorCheck::RecentWarnings,
            degraded_for("list", "events.events.k8s.io", ctx.scope.namespace(), &e),
        ),
    }
}

/// The check's result from the warnings [`recent_warnings`] found: the capped
/// sentence, and one finding per warning. Warnings are informational: the other
/// checks turn the actionable ones into Fails, and this is the catch-all.
/// **Pure.**
pub(super) fn warnings_result(recent: &[WarningSeen]) -> CheckResult {
    if recent.is_empty() {
        return CheckResult::new(DoctorCheck::RecentWarnings, Outcome::Pass);
    }
    let lines: Vec<String> = recent.iter().map(WarningSeen::line).collect();
    let mut result = CheckResult::with_denials(
        DoctorCheck::RecentWarnings,
        Outcome::Warn(warnings_note(&lines)),
        recent.iter().filter_map(WarningSeen::finding).collect(),
        Vec::new(),
    );
    result.other_objects = recent.iter().filter_map(WarningSeen::other).collect();
    result.note = unknown_kinds_note(&result.other_objects);
    result
}

/// Which warnings are on kinds this build does not know, and why. **Pure.**
fn unknown_kinds_note(others: &[OtherObjectFinding]) -> Option<String> {
    if others.is_empty() {
        return None;
    }
    let kinds: BTreeSet<&str> = others.iter().map(|o| o.kind.as_str()).collect();
    let kinds: Vec<String> = kinds.into_iter().map(str::to_string).collect();
    Some(format!(
        "{} of these are on kinds this version does not know ({}); upgrade it to the operator's \
         version",
        others.len(),
        join_capped(&kinds, SUMMARY_CAP)
    ))
}

/// One distinct warning on a kopiur object.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct WarningSeen {
    reason: String,
    /// `regarding.kind`, as written: a newer operator can have a kind this
    /// build does not know.
    kind: String,
    namespace: Option<String>,
    name: String,
    /// The event's note, already through the caller's `event_text`.
    note: String,
    /// Its latest occurrence.
    at: DateTime<Utc>,
}

impl WarningSeen {
    fn of(e: &Event, at: DateTime<Utc>, event_text: fn(&str) -> String) -> Self {
        let regarding = e.regarding.clone().unwrap_or_default();
        Self {
            reason: e.reason.clone().unwrap_or_default(),
            kind: regarding.kind.unwrap_or_default(),
            namespace: regarding.namespace,
            name: regarding.name.unwrap_or_default(),
            note: event_text(e.note.as_deref().unwrap_or_default()),
            at,
        }
    }

    /// `BackupFailed media/nightly-1: <note>`, for the check's sentence.
    pub(super) fn line(&self) -> String {
        format!(
            "{} {}/{}: {}",
            self.reason,
            self.namespace.as_deref().unwrap_or_default(),
            self.name,
            self.note
        )
    }

    fn message(&self) -> String {
        format!("{}: {}", self.reason, self.note)
    }

    /// The finding on its object; `None` for a kind this build does not know,
    /// which is [`Self::other`]'s.
    fn finding(&self) -> Option<ObjectFinding> {
        let target = FindingTarget {
            kind: FindingKind::parse(&self.kind)?,
            namespace: self.namespace.clone(),
            name: self.name.clone(),
        };
        let mut finding = target.finding(FindingSeverity::Warn, self.message());
        finding.at = Some(self.at);
        Some(finding)
    }

    /// The same for a kind this build does not know, and only for one.
    fn other(&self) -> Option<OtherObjectFinding> {
        if FindingKind::parse(&self.kind).is_some() {
            return None;
        }
        Some(OtherObjectFinding {
            kind: self.kind.clone(),
            namespace: self.namespace.clone(),
            name: self.name.clone(),
            severity: FindingSeverity::Warn,
            message: self.message(),
            at: Some(self.at),
        })
    }
}

/// When one Event last happened: the series' last observation, else the event
/// time, else what a core/v1 writer set (`lastTimestamp`, then
/// `firstTimestamp`), else `creationTimestamp` — which is only the FIRST
/// occurrence. The console's event list dates its rows by this too. **Pure.**
pub fn event_last_seen(e: &Event) -> Option<DateTime<Utc>> {
    let at = e
        .series
        .as_ref()
        .map(|s| s.last_observed_time.0)
        .or_else(|| e.event_time.as_ref().map(|t| t.0))
        .or_else(|| e.deprecated_last_timestamp.as_ref().map(|t| t.0))
        .or_else(|| e.deprecated_first_timestamp.as_ref().map(|t| t.0))
        .or_else(|| e.metadata.creation_timestamp.as_ref().map(|t| t.0))?;
    let nanos = u32::try_from(at.subsec_nanosecond()).unwrap_or(0);
    DateTime::from_timestamp(at.as_second(), nanos)
}

/// The Warning Events on kopiur objects seen in the last hour, deduplicated,
/// **newest first** — a repeated warning by its latest occurrence.
/// [`warnings_note`] caps this list, so the order is what decides which
/// warnings a reader sees: it was alphabetical, and an older warning whose
/// reason sorted early could push the newest failure out of the cap. **Pure.**
pub(super) fn recent_warnings(
    events: &[Event],
    now: DateTime<Utc>,
    event_text: fn(&str) -> String,
) -> Vec<WarningSeen> {
    let cutoff = now - chrono::Duration::hours(1);
    let on_kopiur_object = |e: &&Event| {
        e.regarding
            .as_ref()
            .and_then(|r| r.api_version.as_deref())
            .is_some_and(|v| v.starts_with(kopiur_api::GROUP))
    };
    let mut latest: BTreeMap<WarningSeen, DateTime<Utc>> = BTreeMap::new();
    for e in events.iter().filter(on_kopiur_object) {
        let Some(at) = event_last_seen(e).filter(|t| *t > cutoff) else {
            continue;
        };
        // Keyed with one fixed time, so only the words tell warnings apart.
        let seen = latest
            .entry(WarningSeen::of(e, cutoff, event_text))
            .or_insert(at);
        *seen = (*seen).max(at);
    }
    let mut recent: Vec<WarningSeen> = latest
        .into_iter()
        .map(|(warning, at)| WarningSeen { at, ..warning })
        .collect();
    // Newest first; equal times fall back to the text, so the order is stable.
    recent.sort_by(|a, b| b.at.cmp(&a.at).then_with(|| a.cmp(b)));
    recent
}

/// The recent-warnings sentence: a count, the first [`SUMMARY_CAP`] entries of
/// the newest-first list in full, and how many more there are, so a noisy hour
/// cannot bury the report. **Pure.**
pub(super) fn warnings_note(recent: &[String]) -> String {
    let shown = recent
        .iter()
        .take(SUMMARY_CAP)
        .cloned()
        .collect::<Vec<_>>()
        .join(" | ");
    let rest = recent.len().saturating_sub(SUMMARY_CAP);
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
