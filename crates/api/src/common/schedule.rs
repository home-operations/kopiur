//! Schedules: `CronSpec`, repository `ScheduleDefaults`, and the jitter / timezone
//! resolution ladders built on them.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// A single cron entry with optional deterministic jitter.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CronSpec {
    /// The cron expression, parsed by `croner`; may contain an `H` placeholder for deterministic jitter.
    pub cron: String,
    /// Optional deterministic jitter window as a Go-style duration string (e.g. `30m`, or
    /// a compound value such as `2h30m`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jitter: Option<String>,
    /// IANA timezone the cron is evaluated in (e.g. `America/Chicago`); absent uses
    /// the enclosing schedule's timezone, else the controller default (UTC).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
}

/// Resolve an optional IANA timezone name to a concrete zone, defaulting to UTC.
/// An unparseable name falls back to UTC defensively — the admission webhook rejects
/// bad names up front via `validate::validate_timezone`, so reconcile-time resolution
/// should never see one.
pub fn resolve_tz(name: Option<&str>) -> chrono_tz::Tz {
    name.and_then(|s| s.parse::<chrono_tz::Tz>().ok())
        .unwrap_or(chrono_tz::Tz::UTC)
}

/// Repo-level scheduling defaults, inherited at reconcile time by consumers that
/// don't set their own equivalent field (ADR §2.2 principle 10: sub-object, not a
/// leaf field, so a new default slots in without API breakage — which is exactly
/// how `jitter` joined `timezone` here).
///
/// Consumed by `SnapshotPolicy` verification, `RepositoryReplication`,
/// `Maintenance` scheduling, and `SnapshotSchedule` (the recurring-backup cron) —
/// all of which resolve their repository in-reconciler via
/// [`crate::common::RepositoryRef`]. The `SnapshotSchedule` consumer resolves its
/// target policy's repository default at slot-computation time (see
/// [`effective_timezone`] / [`effective_schedule_jitter`]) and is re-triggered by
/// a repository referent watch.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleDefaults {
    /// IANA timezone name applied to every consuming cron that doesn't set its own
    /// `timezone` (e.g. `America/New_York`). Set once here instead of repeating it
    /// on every `SnapshotPolicy.verification`, `RepositoryReplication.schedule`, and
    /// `Maintenance.schedule` cron.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    /// Deterministic jitter window (Go-style duration, e.g. `10m` or `1h30m`) applied to every
    /// consuming cron that doesn't set its own `jitter` — `SnapshotSchedule`,
    /// `Maintenance` (quick and full), `SnapshotPolicy` verification (quick and
    /// deep), and both replication kinds. Set once here instead of repeating it on
    /// every cron, so a whole repository's schedules spread their load off the
    /// top-of-the-hour thundering herd.
    ///
    /// The spread is deterministic per `(scheduleUID, slot)`, not random: the same
    /// slot always lands on the same instant, so a restart never re-rolls it.
    /// Capped at 24h by validation — jitter is a spread WITHIN a cron period, not a
    /// schedule offset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jitter: Option<String>,
}

/// **Pure.** Resolve a consuming cron's own optional `jitter` against a
/// repository-level `scheduleDefaults.jitter`: `own` wins when set, else
/// `repo_default`, else `None` (no jitter). Mirrors [`resolve_tz_with_default`]'s
/// shape for the timezone half of `scheduleDefaults`, minus a built-in fallback —
/// there is no "default jitter", absent simply means no spread.
///
/// The returned string is still the user's raw text; the scheduler parses it with
/// `crate::duration::parse_go_duration` exactly as it does an own-set value, and
/// the admission webhook has already rejected an unparseable or over-24h value at
/// BOTH levels (`validate_jitter` + `validate_jitter_bounds`).
///
/// ```
/// use kopiur_api::common::effective_jitter;
///
/// // The schedule's own jitter wins, even over a repo default.
/// assert_eq!(effective_jitter(Some("5m"), Some("1h")).as_deref(), Some("5m"));
/// // Absent own jitter inherits the repo default.
/// assert_eq!(effective_jitter(None, Some("1h")).as_deref(), Some("1h"));
/// // Both absent → no jitter.
/// assert_eq!(effective_jitter(None, None), None);
/// ```
pub fn effective_jitter(own: Option<&str>, repo_default: Option<&str>) -> Option<String> {
    own.or(repo_default).map(str::to_string)
}

/// **Pure.** Decide the effective jitter window for a `SnapshotSchedule`, given the
/// schedule's own `spec.schedule.jitter` (`own`) and the `scheduleDefaults.jitter`
/// of each *matched* target policy's repository (`candidates`, one entry per
/// matched policy; `None` = that repo sets no default).
///
/// The jitter counterpart of [`effective_timezone`], and deliberately the same
/// fan-out shape — but it returns a bare `Option<String>` rather than a
/// `(value, ambiguity)` pair, because there is no fallback value to report an
/// ambiguity *against*: disagreement resolves to "no jitter", which is exactly what
/// `None` already means. The caller logs the warn; this function just resolves.
///
/// Rules (the reconciler does the GETs and passes the data in):
/// - `own` set → that window wins, no lookups.
/// - `own` unset, **no** matched policies → `None`.
/// - `own` unset, all matched policies agree → that value (which may itself be
///   `None`, i.e. no repo sets a default).
/// - `own` unset, matched policies disagree → `None` (no jitter). Mixing "a window"
///   with "no default" is a genuine disagreement, same as [`effective_timezone`].
///
/// A single `policyRef` therefore never disagrees (one repository).
///
/// ```
/// use kopiur_api::common::effective_schedule_jitter;
///
/// // Own jitter wins outright.
/// assert_eq!(effective_schedule_jitter(Some("5m"), &[]).as_deref(), Some("5m"));
///
/// // Unset own, one agreeing default across matched policies.
/// let defs = [Some("1h".to_string()), Some("1h".to_string())];
/// assert_eq!(effective_schedule_jitter(None, &defs).as_deref(), Some("1h"));
///
/// // Unset own, disagreeing defaults → no jitter.
/// let defs = [Some("1h".to_string()), None];
/// assert_eq!(effective_schedule_jitter(None, &defs), None);
/// ```
pub fn effective_schedule_jitter(
    own: Option<&str>,
    candidates: &[Option<String>],
) -> Option<String> {
    match resolve_schedule_jitter(own, candidates) {
        ScheduleJitterResolution::Agreed(window) => window,
        ScheduleJitterResolution::Disagreed { .. } => None,
    }
}

/// The outcome of [`resolve_schedule_jitter`] — the fan-out jitter resolution
/// WITH the ambiguity signal [`effective_schedule_jitter`] throws away.
///
/// `effective_schedule_jitter` collapses a disagreement to `None`, which is
/// indistinguishable from "everyone agreed there is no jitter" — so a caller that
/// wants to warn an operator about the disagreement cannot see it. This enum is
/// the resolver's real return type; the `Option`-returning function delegates to
/// it for the callers that genuinely don't care. Exhaustive `match` at the call
/// site is what makes "we resolved to no jitter" and "we gave up on disagreeing
/// defaults" two decisions instead of one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScheduleJitterResolution {
    /// Every candidate agreed (or `own` won outright, or there was nothing to
    /// inherit): this is the effective window, `None` meaning no jitter.
    Agreed(Option<String>),
    /// Matched policies' repositories set *differing* `scheduleDefaults.jitter`
    /// values, so no window can be chosen unambiguously — the effective window is
    /// `None` (no jitter) and the caller should warn, recommending an explicit
    /// `spec.schedule.jitter`.
    Disagreed {
        /// The distinct candidates (sorted) that disagreed, for the log message.
        /// A repository setting no default renders as `(none)` — mixing "a window"
        /// with "no default" is a genuine disagreement, so it must be visible.
        candidates: Vec<String>,
    },
}

/// **Pure.** The jitter counterpart of [`effective_timezone`], reporting
/// disagreement instead of silently swallowing it (see
/// [`ScheduleJitterResolution`]). `own` is the schedule's own
/// `spec.schedule.jitter`; `candidates` carries one entry per matched target
/// policy repository (`None` = that repository sets no default).
///
/// Rules (the reconciler does the GETs and passes the data in):
/// - `own` set → that window wins, no lookups, never ambiguous.
/// - `own` unset, **no** candidates → `Agreed(None)`.
/// - `own` unset, all candidates equal → `Agreed(that value)` (possibly `None`).
/// - `own` unset, candidates differ → `Disagreed` (effective window: no jitter).
///
/// A single `policyRef` over a single-repository policy therefore never disagrees.
///
/// ```
/// use kopiur_api::common::{ScheduleJitterResolution, resolve_schedule_jitter};
///
/// // Own jitter wins outright.
/// assert_eq!(
///     resolve_schedule_jitter(Some("5m"), &[]),
///     ScheduleJitterResolution::Agreed(Some("5m".to_string())),
/// );
/// // Unset own, one agreeing default across matched policies.
/// let defs = [Some("1h".to_string()), Some("1h".to_string())];
/// assert_eq!(
///     resolve_schedule_jitter(None, &defs),
///     ScheduleJitterResolution::Agreed(Some("1h".to_string())),
/// );
/// // Unset own, disagreeing defaults → reported, not silently dropped.
/// let defs = [Some("1h".to_string()), None];
/// assert_eq!(
///     resolve_schedule_jitter(None, &defs),
///     ScheduleJitterResolution::Disagreed {
///         candidates: vec!["(none)".to_string(), "1h".to_string()],
///     },
/// );
/// ```
pub fn resolve_schedule_jitter(
    own: Option<&str>,
    candidates: &[Option<String>],
) -> ScheduleJitterResolution {
    if let Some(own) = own {
        return ScheduleJitterResolution::Agreed(Some(own.to_string()));
    }
    let Some(first) = candidates.first() else {
        // Nothing matched → nothing to inherit.
        return ScheduleJitterResolution::Agreed(None);
    };
    if candidates.iter().all(|c| c == first) {
        return ScheduleJitterResolution::Agreed(first.clone());
    }
    let mut distinct: Vec<String> = candidates
        .iter()
        .map(|c| {
            c.clone()
                .unwrap_or_else(|| JITTER_NONE_CANDIDATE.to_string())
        })
        .collect();
    distinct.sort();
    distinct.dedup();
    ScheduleJitterResolution::Disagreed {
        candidates: distinct,
    }
}

/// How "this repository sets no `scheduleDefaults.jitter`" renders in a
/// [`ScheduleJitterResolution::Disagreed`] candidate list.
const JITTER_NONE_CANDIDATE: &str = "(none)";

/// Resolve a consuming cron's own optional IANA timezone against a repository-level
/// default, falling back to UTC (mirrors [`resolve_tz`]): `own` wins when set, else
/// `repo_default` (typically `Repository`/`ClusterRepository`
/// `spec.scheduleDefaults.timezone`), else UTC. An unparseable name at whichever
/// level is selected falls back to UTC defensively, same as `resolve_tz` — the
/// admission webhook rejects bad names up front for both levels via
/// `validate::validate_timezone`, so reconcile-time resolution should never see one.
///
/// ```
/// use kopiur_api::common::resolve_tz_with_default;
///
/// // The schedule's own timezone wins, even over a repo default.
/// assert_eq!(
///     resolve_tz_with_default(Some("America/Chicago"), Some("UTC")),
///     "America/Chicago".parse::<chrono_tz::Tz>().unwrap(),
/// );
/// // Absent own timezone falls through to the repo default.
/// assert_eq!(
///     resolve_tz_with_default(None, Some("America/New_York")),
///     "America/New_York".parse::<chrono_tz::Tz>().unwrap(),
/// );
/// // Both absent → UTC.
/// assert_eq!(resolve_tz_with_default(None, None), chrono_tz::Tz::UTC);
/// ```
pub fn resolve_tz_with_default(own: Option<&str>, repo_default: Option<&str>) -> chrono_tz::Tz {
    resolve_tz(own.or(repo_default))
}

/// Matched `SnapshotSchedule` target policies disagreed on their repositories'
/// `scheduleDefaults.timezone`, so [`effective_timezone`] could not pick one
/// unambiguously and fell back to UTC. The controller surfaces this as a status
/// condition recommending an explicit `spec.schedule.timezone`.
///
/// This case only arises for the `policySelector` fan-out form (a single
/// `policyRef` has exactly one repository, so it can never disagree with itself).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimezoneAmbiguity {
    /// The distinct candidate zones (IANA names, sorted) that disagreed, for the
    /// human-readable condition message.
    pub candidates: Vec<String>,
}

/// **Pure.** Decide the effective timezone a `SnapshotSchedule`'s cron is
/// evaluated in, given the schedule's own `spec.schedule.timezone` (`own`) and the
/// `scheduleDefaults.timezone` of each *matched* target policy's repository
/// (`policy_repo_defaults`, one entry per matched policy; `None` = that repo sets
/// no default). Mirrors [`resolve_tz`] fallback semantics (an unparseable name
/// degrades to UTC — the webhook rejects bad names up front).
///
/// Rules (the reconciler does the GETs and passes the data in):
/// - `own` set → that zone wins, no lookups, never ambiguous.
/// - `own` unset, **no** matched policies → UTC, not ambiguous.
/// - `own` unset, all matched policies resolve to **one** zone → that zone.
/// - `own` unset, matched policies resolve to **differing** zones → UTC plus a
///   [`TimezoneAmbiguity`] (recommend an explicit `spec.schedule.timezone`).
///
/// A single `policyRef` therefore never yields ambiguity (one repository). Repos
/// with no default resolve to UTC, so mixing "a zone" with "no default" is a
/// genuine disagreement and is reported.
///
/// ```
/// use kopiur_api::common::effective_timezone;
///
/// // Own timezone wins outright.
/// let (tz, amb) = effective_timezone(Some("America/Chicago"), &[]);
/// assert_eq!(tz.name(), "America/Chicago");
/// assert!(amb.is_none());
///
/// // Unset own, one agreeing default across matched policies.
/// let defs = [Some("Europe/Berlin".to_string()), Some("Europe/Berlin".to_string())];
/// let (tz, amb) = effective_timezone(None, &defs);
/// assert_eq!(tz.name(), "Europe/Berlin");
/// assert!(amb.is_none());
///
/// // Unset own, disagreeing defaults → UTC + ambiguity signal.
/// let defs = [Some("Europe/Berlin".to_string()), None];
/// let (tz, amb) = effective_timezone(None, &defs);
/// assert_eq!(tz, chrono_tz::Tz::UTC);
/// assert!(amb.is_some());
/// ```
pub fn effective_timezone(
    own: Option<&str>,
    policy_repo_defaults: &[Option<String>],
) -> (chrono_tz::Tz, Option<TimezoneAmbiguity>) {
    if own.is_some() {
        return (resolve_tz(own), None);
    }
    // No matched policies → nothing to inherit from.
    if policy_repo_defaults.is_empty() {
        return (chrono_tz::Tz::UTC, None);
    }
    // Resolve each matched policy's repo default to a concrete zone, then reduce to
    // the distinct set. A repo with no default resolves to UTC (via `resolve_tz`),
    // so it can legitimately disagree with a repo that sets one.
    let mut zones: Vec<chrono_tz::Tz> = policy_repo_defaults
        .iter()
        .map(|d| resolve_tz(d.as_deref()))
        .collect();
    zones.sort_by(|a, b| a.name().cmp(b.name()));
    zones.dedup();
    if zones.len() == 1 {
        (zones[0], None)
    } else {
        let candidates = zones.iter().map(|z| z.name().to_string()).collect();
        (chrono_tz::Tz::UTC, Some(TimezoneAmbiguity { candidates }))
    }
}
