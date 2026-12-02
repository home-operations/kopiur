//! Scanning: run every rule over one source, discover the declared phase
//! enums, and collect the working tree's findings.

use std::collections::BTreeSet;

use anyhow::Result;

use super::allowlist::normalize_ws;
use super::probes::{compares, condition_consts, let_patterns, matches_calls};
use super::text::{line_of, mentions_enum};
use super::wildcard::{mask_nested, match_blocks, wildcard_arm_heads};
use super::{CONTROLLER_CONSTS_REL, Finding, Rule, SCAN_CRATES, phase_enums};
use crate::scan;

// --- scanning --------------------------------------------------------------

/// Scan one already-scrubbed, line-preserving source for Rules A, B and D.
pub fn scan_source(file: &str, scrubbed: &str, enums: &[&str]) -> Vec<Finding> {
    let chars: Vec<char> = scrubbed.chars().collect();
    let mut out = Vec::new();

    for (at, call) in matches_calls(scrubbed) {
        if mentions_enum(&call, enums) {
            out.push(Finding {
                rule: Rule::NonExhaustiveMatches,
                file: file.to_string(),
                line: line_of(&chars, at),
                snippet: normalize_ws(&call),
            });
        }
    }

    for block in match_blocks(scrubbed) {
        let masked = mask_nested(&block.body);
        if !mentions_enum(&masked, enums) {
            continue;
        }
        for (rel, head) in wildcard_arm_heads(&masked, enums) {
            // `rel` indexes the masked body, which is line-aligned with the
            // original because `mask_nested` keeps the newlines it removes.
            let line = line_of(&chars, block.body_at)
                + masked.chars().take(rel).filter(|c| *c == '\n').count();
            out.push(Finding {
                rule: Rule::WildcardArm,
                file: file.to_string(),
                line,
                snippet: format!("match {} … {}", block.scrutinee, head),
            });
        }
    }

    for (at, pattern, head) in let_patterns(scrubbed) {
        if mentions_enum(&pattern, enums) {
            out.push(Finding {
                rule: Rule::IfLetProbe,
                file: file.to_string(),
                line: line_of(&chars, at),
                snippet: head,
            });
        }
    }

    for (at, left, op, right) in compares(scrubbed) {
        if mentions_enum(&right, enums) || mentions_enum(&left, enums) {
            out.push(Finding {
                rule: Rule::PhaseCompare,
                file: file.to_string(),
                line: line_of(&chars, at),
                snippet: normalize_ws(&format!("{left} {op} {right}")),
            });
        }
    }
    out
}

/// The `*Phase` enums actually declared in `crates/api/src`.
///
/// The self-ratchet behind [`API_PHASE_ENUMS`](super::API_PHASE_ENUMS): a sixth CR phase enum cannot be
/// added without this check noticing, so the rules cannot quietly stop covering
/// a new one.
pub fn discover_api_phase_enums() -> Result<BTreeSet<String>> {
    let mut out = BTreeSet::new();
    for (_, raw) in scan::sources(&["api"])? {
        let scrubbed = scan::scrub(&scan::strip_cfg_test(&raw));
        out.extend(declared_phase_enums(&scrubbed));
    }
    Ok(out)
}

/// Every `pub enum <Name>Phase` declared in `text`.
///
/// ```
/// use xtask::phases::declared_phase_enums;
/// let found = declared_phase_enums("pub enum SnapshotPhase { A }\npub enum Backend { B }");
/// assert_eq!(found, vec!["SnapshotPhase".to_string()]);
/// ```
pub fn declared_phase_enums(text: &str) -> Vec<String> {
    const HEAD: &str = "pub enum ";
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(rel) = text[from..].find(HEAD) {
        from += rel + HEAD.len();
        let name: String = text[from..]
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        if name.ends_with("Phase") {
            out.push(name);
        }
    }
    out
}

/// Every finding in the working tree, sorted.
pub fn collect() -> Result<Vec<Finding>> {
    let enums = phase_enums();
    let mut out = Vec::new();
    for (path, raw) in scan::sources(SCAN_CRATES)? {
        let file = scan::rel_display(&path);
        let scrubbed = scan::scrub_lines(&scan::strip_cfg_test_lines(&raw));
        out.extend(scan_source(&file, &scrubbed, &enums));
        if file == CONTROLLER_CONSTS_REL {
            let chars: Vec<char> = scrubbed.chars().collect();
            for (at, name) in condition_consts(&scrubbed) {
                out.push(Finding {
                    rule: Rule::ControllerCondition,
                    file: file.clone(),
                    line: line_of(&chars, at),
                    snippet: name,
                });
            }
        }
    }
    out.sort();
    Ok(out)
}
