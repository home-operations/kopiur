//! Unit tests for the phase-handling ratchet.
//!
//! The decision half (`evaluate`) is pure, so the ratchet is testable without
//! touching disk. The scanning half is where a WRONG answer would come from,
//! and both directions of wrong matter here:
//!
//! * a **miss** (a real `matches!` / `_ =>` / `==` the scanner does not see) is
//!   the ratchet silently not working — so every rule has a hit fixture *and* a
//!   near-miss fixture that must not fire;
//! * a **false hit** would make the check unusable and push people to blanket
//!   exemptions — so the scrub-immunity and boundary cases are pinned too.

use super::text::char_lit_end;
use super::*;

mod enum_discovery;
mod evaluate;
mod normalization;
mod rule_a_matches;
mod rule_b_wildcard_arms;
mod rule_c_condition_consts;
mod rule_d_compares;
mod rule_e_if_let;
mod working_tree;

fn enums() -> Vec<&'static str> {
    phase_enums()
}

fn allow_of(entries: &[(&str, &str)]) -> Allowlist {
    Allowlist {
        allow: entries
            .iter()
            .map(|(f, s)| Entry {
                file: (*f).to_string(),
                snippet: (*s).to_string(),
                reason: "reviewed in the fixture".to_string(),
            })
            .collect(),
    }
}

fn scan(src: &str) -> Vec<Finding> {
    scan_source("crates/fixture/src/lib.rs", src, &enums())
}

fn rules(findings: &[Finding]) -> Vec<Rule> {
    findings.iter().map(|f| f.rule).collect()
}
