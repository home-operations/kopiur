//! Phase-handling exhaustiveness ratchet — the guard that catches a *silent*
//! phase branch.
//!
//! # Why this exists
//!
//! The repo's load-bearing idea is that an invalid state is unrepresentable and
//! reconcilers `match` exhaustively, so a new enum variant cannot compile until
//! every handler accounts for it. Four constructs opt out of that guarantee
//! *without the compiler ever saying so*, and they have shipped bugs:
//!
//! * **`matches!`** is definitionally non-exhaustive — it carries an implicit
//!   `_ => false`. `kubectl kopiur doctor`'s `check_stuck` classified stuck work
//!   with `matches!` over `SnapshotPhase`/`RestorePhase`, so `Deleting` read as
//!   terminal and a wedged finalizer was invisible (**#359**, defect 2).
//! * **A `_ =>` arm** in an otherwise exhaustive `match` does the same thing
//!   with more ceremony. When **#351** added `SnapshotPhase::Unchanged` (a
//!   deduped backup is a healthy terminal outcome), two wildcard arms swallowed
//!   it: `metrics.rs::policy_backup_health`'s (now
//!   `metrics/observers/policy.rs`) `_ => continue` left the last
//!   *failed* run as the winning observation forever, pinning the policy
//!   unhealthy so `KopiurSnapshotFailed`'s recovery gate could never clear; and
//!   `snapshot_policy.rs::consecutive_failures`' `_ => {}` dropped `Unchanged`
//!   runs out of the streak entirely. Neither was a compile error.
//! * **`==` / `!=` against one variant** answers a set-shaped question with a
//!   single-variant test. Adding a variant never breaks an equality, so this is
//!   the one class the `Unknown(String)` decode fallback added in this same
//!   change *cannot* catch: the new variant simply inherits the `else`.
//! * **`if let <Enum>::X = …`** is the same single-variant probe again, spelled
//!   so that none of the three scans above can see it — there is no `matches!`,
//!   no `match` block and no `==` anywhere in it.
//!
//! And one drift class with no construct at all:
//!
//! * **A gate condition born controller-side.** #359's actual symptom was that
//!   the reconciler grew a gate (`MoverPermitted=False` /
//!   `PrivilegedMoverNotPermitted`) that the CLI never learned about, so doctor
//!   reported all-green over a permanently parked Snapshot. Shared-by-
//!   construction is now the design (the typed registry in `kopiur_api::gates`),
//!   and this ratchet is what keeps a new condition from quietly skipping it.
//!
//! # What it checks
//!
//! Five rules over the *scrubbed* source (see [`crate::scan`]) of
//! [`SCAN_CRATES`]. Every hit must be covered by an entry in
//! `crates/xtask/phase-allowlist.yaml` carrying a written reason:
//!
//! * **Rule A** — a `matches!(…)` whose arguments name a [`phase_enums`] enum.
//!   All three delimiters (`(`, `[`, `{`) count.
//! * **Rule B** — a `match` block that names a phase enum *at its own level* and
//!   has an arm-initial wildcard: `_ =>`, `_ if … =>`, or a `_` that is the sole
//!   payload of a wrapper pattern (`Some(_) =>`, `Ok(_) =>`, `&_ =>`). The
//!   wrapper case is not a nicety — every phase in this repo is read as
//!   `Option<&Phase>`, so `Some(_)` is the most natural spelling of the next
//!   #351. A named variant with a binding hole (`SnapshotPhase::Unknown(_)`) is
//!   not a wildcard and is deliberately not charged.
//! * **Rule C** — a `pub const …_CONDITION` still defined in
//!   [`CONTROLLER_CONSTS_REL`], i.e. not hoisted into `kopiur_api` where both
//!   the controller and the CLI can share it. Its [`CONTROLLER_CONSTS_DIR_REL`]
//!   submodules are read too.
//! * **Rule D** — an `==` / `!=` comparison against a phase-enum variant.
//! * **Rule E** — a `let` pattern (`if let` / `while let` / `let … else`) naming
//!   a phase-enum variant. Rule A's question in a spelling A, B and D all miss.
//!
//! Both directions fail, which is what makes it a ratchet rather than a
//! snapshot: an **uncovered** hit fails (write the reason or rewrite the code),
//! and a **stale** entry — one that matches no hit any more — fails too, so the
//! list drains as the code is paid down instead of rotting. A **duplicate**
//! entry fails as well, because only the first of two identical keys is ever
//! consulted and the second is a reason nobody reads.
//!
//! # Deliberate limits
//!
//! * **`crates/e2e` is not scanned.** The harness asserts on phases as *strings*
//!   (`wait_phase("Succeeded")`), which carry no `Enum::` token for a text
//!   scanner to see. Rules A/B/D/E are structurally blind there. That is
//!   acceptable — e2e is a test tier, and a test asserting a concrete expected
//!   outcome is not a production classification.
//! * **Test code is not scanned**, at the file level (`tests/`, `foo/tests.rs`)
//!   and in-file (`#[cfg(test)]`). Verified zero loss at introduction: no
//!   production-relevant phase classification lives in test code today.
//! * **Not every equality is visible to Rule D.** A compare has to name a
//!   variant *path* for the scanner to see it. Three shapes in the reviewed
//!   Tier-3 inventory do not, and Rule D does not pretend to cover them:
//!   `repository_ready` and `request_repository_reverify` (under `io/repo/`) compare
//!   against a `ready` **binding** (`== ready` / `!= ready`), and
//!   `snapshot/plan/run.rs::needs_terminal_pin` is generic over its caller's target
//!   (`observed != Some(target)`). A rewrite of one of those into the same defect
//!   would not be caught here; the `Unknown`-variant fallback and the reviewed
//!   inventory in the PR are what cover them. The same blindness applies to Rule
//!   E: `if let Some(p) = phase.filter(|p| p.is_unknown())` names no variant path
//!   and is invisible, which is a good reason to prefer a named predicate like
//!   [`SnapshotPhase::is_unknown`](kopiur_api::SnapshotPhase::is_unknown) — it
//!   moves the exhaustive `match` into `crates/api` where the compiler guards it.
//! * **Enum discovery is `crates/api`-scoped**, plus [`MOVER_PHASE`] named
//!   explicitly. It is not "every `*Phase` type in the workspace" because
//!   `crates/controller/src/hooks.rs` defines an unrelated `HookPhase` (a
//!   `Pre`/`Post` hook slot, not a CR status phase); folding it in would flag
//!   every hook dispatch as a phase-handling defect. The api half is
//!   self-ratcheting — see [`discover_api_phase_enums`] — so a *sixth* CR phase
//!   enum cannot be added without this list being updated.
//! * **Rule B's wrapper-wildcard charge can over-report.** It asks "does this
//!   block mention a phase enum at its own level, and does it have a wildcard
//!   alternative" — it does not know what the scrutinee's *type* is. So a match
//!   whose wildcard is over something else entirely, but whose arm bodies
//!   happen to name a phase, is charged:
//!
//!   ```text
//!   match res {
//!       Ok(_)  => SnapshotPhase::Succeeded,
//!       Err(_) => SnapshotPhase::Failed,
//!   }
//!   ```
//!
//!   That is exhaustive and correct, and it yields two Rule B findings. Zero
//!   occurrences today. The remedy is an allowlist entry with a reason, which is
//!   the right cost for a shape this rare — the alternative is type inference,
//!   and a scanner that guesses types would start *under*-reporting the case
//!   Rule B exists for. Pinned by
//!   `rule_b_over_reports_a_wildcard_over_a_non_phase_scrutinee` so the limit
//!   stays visible rather than becoming folklore.
//! * **It is a text scanner, not a parser.** It cannot see through a macro that
//!   generates a `match`, and it reports the *file and line* of the construct,
//!   not a call graph. Under-reporting is the intended direction: the check must
//!   never fail on valid source.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;

/// The `crates/api` CR status-phase enums. Self-ratcheted against the real
/// source by [`discover_api_phase_enums`].
pub const API_PHASE_ENUMS: &[&str] = &[
    "ManualRunPhase",
    "ReplicationManualRunPhase",
    "RepositoryPhase",
    "RepositoryReplicationPhase",
    "RestoreClaimPhase",
    "RestorePhase",
    "SnapshotPhase",
    "SnapshotReplicationPhase",
    "TriggerPhase",
];

/// The mover's own job-outcome phase, which lives in `crates/mover` rather than
/// `crates/api` and so has to be named explicitly.
///
/// It is in scope for the same reason as the CR phases: the controller reads a
/// mover result and turns it into a `Snapshot`/`Restore` phase, so a wildcard
/// there loses the same information one arm earlier.
pub const MOVER_PHASE: &str = "MoverPhase";

/// Every phase enum the ratchet reasons about — [`API_PHASE_ENUMS`] plus
/// [`MOVER_PHASE`].
pub fn phase_enums() -> Vec<&'static str> {
    let mut v = API_PHASE_ENUMS.to_vec();
    v.push(MOVER_PHASE);
    v.sort_unstable();
    v
}

/// Crates whose source is scanned.
///
/// `api` is included even though it is the *definition* site: its own
/// classifications (`is_terminal`, the `phase_serde!` round-trips, the gate
/// registry) are exactly where a `_ =>` would do the most damage, because every
/// consumer inherits the answer.
pub const SCAN_CRATES: &[&str] = &[
    "api",
    "cli",
    "controller",
    "kopia",
    "mover",
    "ops",
    "ui",
    "ui-model",
    "webhook",
];

/// The one file Rule C reads: condition-type constants still defined
/// controller-side instead of in `kopiur_api::consts` (plus its
/// [`CONTROLLER_CONSTS_DIR_REL`] submodules).
pub const CONTROLLER_CONSTS_REL: &str = "crates/controller/src/consts.rs";

/// The directory holding [`CONTROLLER_CONSTS_REL`]'s submodules (one per
/// vocabulary family), which Rule C reads too: a condition const moved into a
/// submodule is still controller-side.
pub const CONTROLLER_CONSTS_DIR_REL: &str = "crates/controller/src/consts/";

/// Whether `file` (workspace-relative) is part of the controller's `consts`
/// module — the root or any of its submodules.
fn is_controller_consts(file: &str) -> bool {
    file == CONTROLLER_CONSTS_REL || file.starts_with(CONTROLLER_CONSTS_DIR_REL)
}

/// Where the reviewed exemptions live, relative to the workspace root.
const ALLOWLIST_REL: &str = "crates/xtask/phase-allowlist.yaml";

// --- rules -----------------------------------------------------------------

/// Which construct a [`Finding`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rule {
    /// `matches!(…)` over a phase enum — implicit `_ => false`.
    NonExhaustiveMatches,
    /// A `match` over a phase enum with an arm-initial `_ =>` / `_ if … =>`.
    WildcardArm,
    /// A `…_CONDITION` const defined controller-side, invisible to the CLI.
    ControllerCondition,
    /// `==` / `!=` against a single phase variant.
    PhaseCompare,
    /// `if let <Enum>::X = …` — Rule A's question, in a spelling no other rule
    /// can see.
    IfLetProbe,
}

impl Rule {
    /// The rule's short label, as the brief and the error output name it.
    pub fn id(self) -> &'static str {
        match self {
            Rule::NonExhaustiveMatches => "A",
            Rule::WildcardArm => "B",
            Rule::ControllerCondition => "C",
            Rule::PhaseCompare => "D",
            Rule::IfLetProbe => "E",
        }
    }

    /// One line saying what the rule flags and what to do about it.
    pub fn title(self) -> &'static str {
        match self {
            Rule::NonExhaustiveMatches => {
                "`matches!` over a phase enum — non-exhaustive by construction \
                 (implicit `_ => false`). Rewrite as an exhaustive `match`."
            }
            Rule::WildcardArm => {
                "a `match` over a phase enum with a `_ =>` arm — a new variant \
                 inherits an answer nobody chose. Name every arm."
            }
            Rule::ControllerCondition => {
                "a gate condition defined controller-side — the CLI cannot see it \
                 (#359). Hoist it to `kopiur_api::consts` and register it in \
                 `kopiur_api::gates`, or declare it CLI-irrelevant."
            }
            Rule::PhaseCompare => {
                "`==`/`!=` against one phase variant — adding a variant never \
                 breaks an equality, so the new variant silently takes the \
                 `else`. Rewrite as an exhaustive classification, or record why \
                 the question really is one bit."
            }
            Rule::IfLetProbe => {
                "`if let` naming one phase variant — the same non-exhaustive \
                 single-variant probe Rule A flags, in a spelling `matches!`, \
                 `match` and `==` scanning all miss. Rewrite as an exhaustive \
                 `match`, or record why the question really is one bit."
            }
        }
    }
}

/// One flagged construct.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Finding {
    /// Which rule flagged it.
    pub rule: Rule,
    /// Workspace-relative path, `/`-separated.
    pub file: String,
    /// 1-based line of the construct in the original file.
    pub line: usize,
    /// The construct, whitespace-normalized. This is the allowlist key, and it
    /// is deliberately reflow-proof: rustfmt moving a line break must not
    /// invalidate a reviewed exemption.
    pub snippet: String,
}

impl Finding {
    /// The `(file, canonical snippet)` pair an allowlist entry has to match.
    pub fn key(&self) -> (String, String) {
        (self.file.clone(), normalize_code(&self.snippet))
    }
}

mod allowlist;
mod collect;
mod probes;
mod text;
mod wildcard;

pub use allowlist::{Allowlist, Entry, normalize_code, normalize_ws};
pub use collect::{collect, declared_phase_enums, discover_api_phase_enums, scan_source};
pub use probes::{compares, condition_consts, let_patterns, matches_calls};
pub use text::{balanced, mentions_enum};
pub use wildcard::{
    MASK, MatchBlock, mask_nested, match_blocks, pattern_is_wildcard_shape, wildcard_arm_heads,
};

// --- the check itself ------------------------------------------------------

/// The outcome of one phase pass.
#[derive(Debug, Default)]
pub struct Report {
    /// Findings no allowlist entry covers.
    pub uncovered: Vec<Finding>,
    /// Allowlist entries that match no finding — the code was paid down (or the
    /// snippet was mistyped), so the exemption has to go.
    pub stale: Vec<Entry>,
    /// Entries sharing a `(file, snippet)` key with an earlier one. Only the
    /// first would ever be consulted, so the rest are invisible reasons: a
    /// reviewer reads two justifications where the ratchet honors one, and
    /// deleting the *live* one silently promotes a duplicate instead of failing.
    pub duplicates: Vec<Entry>,
    /// How many constructs were flagged in total (covered or not).
    pub examined: usize,
}

impl Report {
    /// Whether the ratchet passes.
    pub fn ok(&self) -> bool {
        self.uncovered.is_empty() && self.stale.is_empty() && self.duplicates.is_empty()
    }
}

/// **Pure.** Decide the report from an already-collected finding set and
/// allowlist, so the whole ratchet is unit-testable without touching disk.
pub fn evaluate(findings: &[Finding], allow: &Allowlist) -> Report {
    let mut covered: BTreeMap<(String, String), bool> = BTreeMap::new();
    let mut report = Report {
        examined: findings.len(),
        ..Default::default()
    };
    for e in &allow.allow {
        if covered.insert(e.key(), false).is_some() {
            report.duplicates.push(e.clone());
        }
    }
    for f in findings {
        let key = f.key();
        match covered.get_mut(&key) {
            Some(used) => *used = true,
            None => report.uncovered.push(f.clone()),
        }
    }
    for e in &allow.allow {
        if covered.get(&e.key()) == Some(&false) {
            report.stale.push(e.clone());
        }
    }
    report.uncovered.sort();
    report
}

/// Run the ratchet against the working tree. Returns the process exit code.
pub fn run() -> Result<i32> {
    let allow = Allowlist::load()?;
    let findings = collect()?;
    let report = evaluate(&findings, &allow);

    // Self-ratchet: the hard-coded enum list must still be the real one. Reported
    // alongside the rule findings rather than instead of them — short-circuiting
    // here would hide every uncovered construct behind one unrelated failure, and
    // the run that adds a phase enum is exactly the run with the most to say.
    let discovered = discover_api_phase_enums()?;
    let expected: BTreeSet<String> = API_PHASE_ENUMS.iter().map(|s| (*s).to_string()).collect();
    let enums_drifted = discovered != expected;
    if enums_drifted {
        eprintln!(
            "check-phases: the `*Phase` enums declared in crates/api/src no longer match\n\
             `xtask::phases::API_PHASE_ENUMS`. A phase enum this list does not name is a\n\
             phase enum none of the rules cover.\n\
             \n  declared: {discovered:?}\n  expected: {expected:?}\n"
        );
    }

    if report.ok() && !enums_drifted {
        println!(
            "check-phases: OK ({} construct(s) flagged, all {} allowlisted; \
             {} phase enums, {} crates scanned)",
            report.examined,
            allow.allow.len(),
            phase_enums().len(),
            SCAN_CRATES.len(),
        );
        return Ok(0);
    }
    if !report.uncovered.is_empty() {
        eprintln!(
            "check-phases: {} phase-handling construct(s) are not covered by a reviewed\n\
             exemption. Each one lets a NEW phase variant take an answer nobody chose —\n\
             the defect class behind #351 (`Unchanged` swallowed by `_ =>`) and #359\n\
             (doctor's `matches!` calling a wedged `Deleting` terminal).\n\
             Rewrite it, or add it to {ALLOWLIST_REL} with a reason.\n",
            report.uncovered.len()
        );
        let mut last = None;
        for f in &report.uncovered {
            if last != Some(f.rule) {
                eprintln!("  Rule {} — {}", f.rule.id(), f.rule.title());
                last = Some(f.rule);
            }
            eprintln!("    {}:{}  {}", f.file, f.line, f.snippet);
        }
        eprintln!();
    }
    if !report.stale.is_empty() {
        eprintln!(
            "check-phases: {} allowlist entr(ies) match nothing any more — the construct was\n\
             rewritten (good) or the snippet is mistyped. Delete them from {ALLOWLIST_REL}:\n",
            report.stale.len()
        );
        for e in &report.stale {
            eprintln!("    {}  {}", e.file, normalize_ws(&e.snippet));
        }
        eprintln!();
    }
    if !report.duplicates.is_empty() {
        eprintln!(
            "check-phases: {} allowlist entr(ies) repeat a (file, snippet) already listed.\n\
             Only the first is ever consulted, so the others are reasons nobody reads.\n\
             Merge them into one entry in {ALLOWLIST_REL}:\n",
            report.duplicates.len()
        );
        for e in &report.duplicates {
            eprintln!("    {}  {}", e.file, normalize_ws(&e.snippet));
        }
    }
    Ok(1)
}

#[cfg(test)]
mod tests;
