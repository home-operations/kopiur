//! Metric-lifetime ratchet: a series that names a Kubernetes object must not
//! outlive that object.
//!
//! # Why this exists
//!
//! A synchronous OpenTelemetry instrument (`Gauge`, `Counter`, `Histogram`)
//! can overwrite a series but never drop one, and the Prometheus reader's
//! cumulative collection re-exports every attribute set it has ever seen. So a
//! sync instrument labelled with an object's identity keeps that object's
//! series — with its last value — until the controller restarts:
//!
//! * #172/#175: a deleted Snapshot's `kopiur_resource_phase{…}==1` and
//!   `kopiur_snapshot_*` series lingered and kept firing staleness alerts;
//! * #861: a deleted SnapshotPolicy's
//!   `kopiur_snapshot_verified_timestamp_seconds` did the same, and the audit
//!   that followed found seven more sync gauges and five object-labelled
//!   counters with the same defect — one of them (`kopiur_snapshot_refusals`)
//!   keyed by a per-run Snapshot, so it grew one series per backup.
//!
//! The fix is structural: an object-labelled series is either derived from a
//! reflector store at collection time (`crates/controller/src/metrics/observers/`)
//! or recorded through an object-bound instrument
//! (`crates/controller/src/metrics/bound/`), which exports a value only while
//! its object, by UID, is in that store. This check keeps it that way.
//!
//! # What it checks
//!
//! Over the scrubbed, non-test source of [`SCAN_CRATES`]:
//!
//! * **Rule G — sync gauge.** Every `.i64_gauge(` / `.u64_gauge(` /
//!   `.f64_gauge(` builder. A gauge is the instrument this defect hurts most
//!   (a frozen last value reads as current), so each one is named in the
//!   allowlist with the reason its labels never name an object.
//! * **Rule L — object-identity label.** A `KeyValue::new("<key>", …)` whose
//!   key is in [`IDENTITY_KEYS`] anywhere outside [`EXEMPT_PREFIXES`]. That is
//!   a sync instrument (or a hand-built observer) carrying an object's name,
//!   which is exactly the shape that leaks.
//!
//! Both directions fail, as in the phase ratchet: an uncovered finding, a stale
//! allowlist entry (the code was paid down — delete the entry) and a duplicate
//! entry (only the first is read).
//!
//! # Deliberate limits
//!
//! * It is a text scanner. A label key built from a variable
//!   (`KeyValue::new(key, …)`) or a metric name from a `const` is invisible.
//!   Every call site today uses literals; keep it that way.
//! * Test code is not scanned (fixtures build labels freely).
//! * It does not judge cardinality of non-identity labels (`reason`,
//!   `outcome`, …). Those are closed sets by convention at each call site.

use std::collections::BTreeMap;

use anyhow::Result;
use serde::Deserialize;

use crate::scan;

/// Crates whose source is scanned: every crate that builds OTel instruments.
pub const SCAN_CRATES: &[&str] = &[
    "cli",
    "controller",
    "mover",
    "ops",
    "serve",
    "telemetry",
    "ui",
    "webhook",
];

/// Label keys that name one object. A series carrying one of these must live
/// exactly as long as that object.
pub const IDENTITY_KEYS: &[&str] = &[
    "name",
    "policy",
    "schedule",
    "repository",
    "repo_name",
    "snapshot",
    "restore",
    "maintenance",
];

/// Where object-identity labels are built correctly: the store-backed
/// observers (a series exists iff its object is in the store) and the
/// object-bound instruments (exported only while the object, by UID, is).
pub const EXEMPT_PREFIXES: &[&str] = &[
    "crates/controller/src/metrics/observers",
    "crates/controller/src/metrics/bound",
];

/// The sync gauge builders Rule G flags.
const GAUGE_BUILDERS: &[&str] = &[".i64_gauge(", ".u64_gauge(", ".f64_gauge("];

/// The label constructor Rule L inspects.
const KEY_VALUE_NEW: &str = "KeyValue::new(";

/// Where the reviewed exemptions live, relative to the workspace root.
const ALLOWLIST_REL: &str = "crates/xtask/metric-lifetime-allowlist.yaml";

/// Which rule a [`Finding`] broke.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
pub enum Rule {
    /// A sync gauge builder.
    #[serde(rename = "sync-gauge")]
    SyncGauge,
    /// An object-identity label outside the exempt modules.
    #[serde(rename = "identity-label")]
    IdentityLabel,
}

impl Rule {
    /// The allowlist spelling.
    pub fn id(self) -> &'static str {
        match self {
            Rule::SyncGauge => "sync-gauge",
            Rule::IdentityLabel => "identity-label",
        }
    }

    /// What the rule flags and what to do about it.
    pub fn title(self) -> &'static str {
        match self {
            Rule::SyncGauge => {
                "a sync gauge — it re-exports its last value for every label set it \
                 ever saw, until the process restarts. If its labels name an object, \
                 use `metrics::bound::BoundGauge` (or a store-backed observer); if \
                 they never do, allowlist it with that reason."
            }
            Rule::IdentityLabel => {
                "an object-identity label on an instrument outside `metrics/observers` \
                 and `metrics/bound` — the series will outlive the object it names. \
                 Record through `BoundGauge`/`BoundCounter`, or allowlist it with \
                 the reason a lingering series is harmless."
            }
        }
    }
}

/// One flagged construct.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Finding {
    /// Which rule.
    pub rule: Rule,
    /// Workspace-relative, `/`-separated.
    pub file: String,
    /// 1-based line.
    pub line: usize,
    /// The metric name (Rule G) or the label key (Rule L): the allowlist key.
    pub key: String,
}

/// One reviewed exemption.
#[derive(Debug, Clone, Deserialize)]
pub struct Entry {
    /// Which rule it exempts.
    pub rule: Rule,
    /// The file it was reviewed in. No globs.
    pub file: String,
    /// The metric name (Rule G) or label key (Rule L).
    pub key: String,
    /// Why it is safe. Required, and checkable against the code.
    pub reason: String,
}

/// The parsed allowlist file.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Allowlist {
    /// Constructs knowingly left as they are.
    #[serde(default)]
    pub allow: Vec<Entry>,
}

/// The outcome of one pass.
#[derive(Debug, Default)]
pub struct Report {
    /// Findings no entry covers.
    pub uncovered: Vec<Finding>,
    /// Entries matching no finding.
    pub stale: Vec<Entry>,
    /// Entries repeating an earlier entry's key.
    pub duplicates: Vec<Entry>,
    /// Findings in total, covered or not.
    pub examined: usize,
}

impl Report {
    /// Whether the ratchet passes.
    pub fn ok(&self) -> bool {
        self.uncovered.is_empty() && self.stale.is_empty() && self.duplicates.is_empty()
    }
}

/// **Pure.** Scan one file. `raw` is the original text (for the string
/// literals the rules key on); `scrubbed` is [`scan::scrub_lines`] over its
/// test-stripped form (so only real code is matched, at its real line).
pub fn scan_source(file: &str, raw: &str, scrubbed: &str) -> Vec<Finding> {
    let raw_lines: Vec<&str> = raw.lines().collect();
    let exempt = EXEMPT_PREFIXES.iter().any(|p| file.starts_with(p));
    let mut out = Vec::new();
    for (idx, line) in scrubbed.lines().enumerate() {
        for builder in GAUGE_BUILDERS {
            for nth in 0..line.matches(builder).count() {
                out.push(Finding {
                    rule: Rule::SyncGauge,
                    file: file.to_string(),
                    line: idx + 1,
                    key: nth_literal_after(&raw_lines, idx, builder, nth)
                        .unwrap_or_else(|| "<non-literal name>".to_string()),
                });
            }
        }
        if exempt {
            continue;
        }
        // Every constructor on the line, not just the first: a label array
        // is often written on one line, and its identity key is rarely the
        // first element (`[KeyValue::new("namespace", …), KeyValue::new("name", …)]`).
        for nth in 0..line.matches(KEY_VALUE_NEW).count() {
            let Some(key) = nth_literal_after(&raw_lines, idx, KEY_VALUE_NEW, nth) else {
                continue;
            };
            if IDENTITY_KEYS.contains(&key.as_str()) {
                out.push(Finding {
                    rule: Rule::IdentityLabel,
                    file: file.to_string(),
                    line: idx + 1,
                    key,
                });
            }
        }
    }
    out
}

/// The first `"…"` literal after the `nth` (0-based) occurrence of `token`,
/// searching raw line `idx` and the two lines after it (rustfmt puts a long
/// call's first argument on the next line). Callers ask only for occurrences
/// that are on line `idx` itself, so the window never reaches a later line's
/// constructor first. `None` when the argument is not a literal.
pub fn nth_literal_after(
    raw_lines: &[&str],
    idx: usize,
    token: &str,
    nth: usize,
) -> Option<String> {
    let window = raw_lines
        .iter()
        .skip(idx)
        .take(3)
        .copied()
        .collect::<Vec<_>>()
        .join("\n");
    let (at, _) = window.match_indices(token).nth(nth)?;
    let arg = window[at + token.len()..].trim_start();
    let rest = arg.strip_prefix('"')?;
    Some(rest[..rest.find('"')?].to_string())
}

/// **Pure.** Decide the report from findings and the allowlist.
pub fn evaluate(findings: &[Finding], allow: &Allowlist) -> Report {
    let key = |rule: Rule, file: &str, k: &str| (rule, file.to_string(), k.to_string());
    let mut covered: BTreeMap<(Rule, String, String), bool> = BTreeMap::new();
    let mut report = Report {
        examined: findings.len(),
        ..Default::default()
    };
    for e in &allow.allow {
        if covered
            .insert(key(e.rule, &e.file, &e.key), false)
            .is_some()
        {
            report.duplicates.push(e.clone());
        }
    }
    for f in findings {
        match covered.get_mut(&key(f.rule, &f.file, &f.key)) {
            Some(used) => *used = true,
            None => report.uncovered.push(f.clone()),
        }
    }
    for e in &allow.allow {
        if covered.get(&key(e.rule, &e.file, &e.key)) == Some(&false) {
            report.stale.push(e.clone());
        }
    }
    report.uncovered.sort();
    report
}

/// Collect the working tree's findings.
pub fn collect() -> Result<Vec<Finding>> {
    let mut out = Vec::new();
    for (path, raw) in scan::sources(SCAN_CRATES)? {
        let file = scan::rel_display(&path);
        let scrubbed = scan::scrub_lines(&scan::strip_cfg_test_lines(&raw));
        out.extend(scan_source(&file, &raw, &scrubbed));
    }
    Ok(out)
}

/// Run the ratchet against the working tree. Returns the process exit code.
pub fn run() -> Result<i32> {
    let allow: Allowlist = crate::yaml::load_checked_in(ALLOWLIST_REL)?;
    let report = evaluate(&collect()?, &allow);
    if report.ok() {
        println!(
            "check-metric-lifetimes: OK ({} construct(s) flagged, all {} allowlisted; {} crates scanned)",
            report.examined,
            allow.allow.len(),
            SCAN_CRATES.len(),
        );
        return Ok(0);
    }
    if !report.uncovered.is_empty() {
        eprintln!(
            "check-metric-lifetimes: {} metric construct(s) can outlive the object they name.\n\
             A sync instrument never drops a series: a deleted object's series keeps its last\n\
             value until the controller restarts (#172/#175, #861).\n\
             Fix the code, or add it to {ALLOWLIST_REL} with a reason.\n",
            report.uncovered.len()
        );
        let mut last = None;
        for f in &report.uncovered {
            if last != Some(f.rule) {
                eprintln!("  {} — {}", f.rule.id(), f.rule.title());
                last = Some(f.rule);
            }
            eprintln!("    {}:{}  {}", f.file, f.line, f.key);
        }
        eprintln!();
    }
    for (what, entries) in [
        ("match nothing any more — delete them", &report.stale),
        ("repeat an earlier entry — merge them", &report.duplicates),
    ] {
        if !entries.is_empty() {
            eprintln!(
                "check-metric-lifetimes: {} allowlist entr(ies) {what}:",
                entries.len()
            );
            for e in entries {
                eprintln!("    {} {}  {}", e.rule.id(), e.file, e.key);
            }
            eprintln!();
        }
    }
    Ok(1)
}

#[cfg(test)]
mod tests;
