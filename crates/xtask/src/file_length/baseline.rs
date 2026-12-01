//! The checked-in `file-length-baseline.yaml`: today's offenders, shrink-only.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result};
use serde::Deserialize;

use super::Finding;
use crate::paths::workspace_root;

/// Workspace-relative path of the baseline.
pub const BASELINE_REL: &str = "crates/xtask/file-length-baseline.yaml";

/// The header [`Baseline::render`] writes. The file is rendered by hand rather
/// than through a YAML serializer so this explanation survives every `--fix`.
const HEADER: &str = "\
# Shrink-only baseline for `cargo xtask check-file-length`
# (crates/xtask/src/file_length.rs). Do not edit by hand except to delete.
#
# files:         hand-written .rs/.ts/.tsx/.css files under crates/ that were
#                already over the 500-line cap when the ratchet landed, with
#                their line count (`wc -l`). A listed file may not grow; when it
#                shrinks, `cargo xtask check-file-length --fix` lowers its entry,
#                and once it is at or under 500 lines the entry is removed.
# inline_tests:  production files under crates/*/src/ that still carry an
#                inline `#[cfg(test)] mod x { … }` body. Move the tests to their
#                own file (`mod tests;` → `x/tests.rs`) and the entry goes.
#
# Nothing may be ADDED here: a new offender is fixed by splitting the file or
# moving its tests out, never by baselining it. `--fix` never raises or adds.
";

/// The parsed baseline.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Baseline {
    /// Over-cap files and the line count each may not exceed.
    #[serde(default, rename = "files")]
    pub entries: BTreeMap<String, usize>,
    /// Files still allowed an inline `#[cfg(test)] mod x { … }` body.
    #[serde(default)]
    pub inline_tests: BTreeSet<String>,
}

impl Baseline {
    /// Parse baseline YAML.
    pub fn parse(raw: &str) -> Result<Self> {
        Ok(serde_saphyr::from_str(raw)?)
    }

    /// Read and parse the checked-in baseline.
    pub fn load() -> Result<Self> {
        let p = workspace_root().join(BASELINE_REL);
        let raw =
            std::fs::read_to_string(&p).with_context(|| format!("reading {}", p.display()))?;
        Self::parse(&raw).with_context(|| format!("parsing {}", p.display()))
    }

    /// Render the baseline as the YAML [`Baseline::save`] writes.
    pub fn render(&self) -> String {
        let mut out = String::from(HEADER);
        if self.entries.is_empty() {
            out.push_str("\nfiles: {}\n");
        } else {
            out.push_str("\nfiles:\n");
            for (file, lines) in &self.entries {
                out.push_str(&format!("  {file}: {lines}\n"));
            }
        }
        if self.inline_tests.is_empty() {
            out.push_str("\ninline_tests: []\n");
        } else {
            out.push_str("\ninline_tests:\n");
            for file in &self.inline_tests {
                out.push_str(&format!("  - {file}\n"));
            }
        }
        out
    }

    /// Write the baseline back to its checked-in path.
    pub fn save(&self) -> Result<()> {
        let p = workspace_root().join(BASELINE_REL);
        std::fs::write(&p, self.render()).with_context(|| format!("writing {}", p.display()))
    }

    /// Tighten the baseline to what `findings` prove: lower a shrunk file's
    /// entry, drop a stale one. Never raises an entry and never adds one — a
    /// grown or new offender stays a finding for a human to fix.
    pub fn fix(&mut self, findings: &[Finding]) {
        for f in findings {
            match f {
                Finding::Shrank { file, lines, .. } => {
                    self.entries.insert(file.clone(), *lines);
                }
                Finding::Stale { file } => {
                    self.entries.remove(file);
                }
                Finding::StaleInlineTests { file } => {
                    self.inline_tests.remove(file);
                }
                Finding::OverCap { .. } | Finding::Grew { .. } | Finding::InlineTests { .. } => {}
            }
        }
    }
}
