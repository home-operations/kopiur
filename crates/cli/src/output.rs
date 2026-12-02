//! Output rendering: the `-o` format enum, a small padded-column table writer,
//! and deterministic humanizers for bytes and ages. All pure — every command
//! builds its output through these and the dispatcher prints once.
//!
//! The byte humanizer and the empty-cell placeholder live in
//! [`kopiur_ops::format`] and are re-exported here: the shared layer's reports
//! render the same cells, and a table where `-` meant one thing in the CLI and
//! another in the web UI would be two conventions wearing one name.

use chrono::{DateTime, Utc};

/// Placeholder for an absent value in table cells. Re-exported from the shared
/// operations layer so the CLI and the web UI agree on "nothing reported".
pub use kopiur_ops::format::EMPTY_CELL;
/// Humanize a byte count. Re-exported from the shared operations layer so a
/// size reads identically wherever it is rendered.
pub use kopiur_ops::format::human_bytes;

/// Serialize `value` as YAML the way `kubectl` does: one physical line per single-line string, never wrapped into a folded
/// `>-` block. Multi-line strings still render as `|` literal blocks.
pub fn to_yaml<T: serde::Serialize>(value: &T) -> Result<String, serde_saphyr::SerializeError> {
    let mut options = serde_saphyr::SerializerOptions::default();
    options.folded_wrap_chars = usize::MAX;
    serde_saphyr::to_string_with_options(value, options)
}

/// The two machine-readable `-o` formats. Call sites map their
/// [`OutputFormat::Yaml`]/[`OutputFormat::Json`] arms onto this in their own
/// exhaustive `match`, then render through [`structured`] — so the encoding
/// and the error mapping live in exactly one place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Structured {
    /// `-o yaml`.
    Yaml,
    /// `-o json`.
    Json,
}

/// Render `value` as `-o yaml` / `-o json`.
///
/// YAML is always produced from a [`serde_json::Value`] first, so an
/// externally-tagged enum is emitted in the cluster's plain-mapping encoding
/// whatever the YAML emitter's own enum style (convention #6) — the output
/// must not depend on whether `T` happens to contain one today. JSON is
/// `serde_json` already (the cluster's encoding), pretty-printed with a
/// trailing newline. A serialization failure maps to
/// [`OpsError::Serialization`] naming `what`.
///
/// [`OpsError::Serialization`]: kopiur_ops::OpsError::Serialization
pub fn structured<T: serde::Serialize + ?Sized>(
    value: &T,
    fmt: Structured,
    what: &'static str,
) -> Result<String, crate::error::CliError> {
    let fail = |source: Box<dyn std::error::Error + Send + Sync>| {
        crate::error::CliError::Ops(kopiur_ops::OpsError::Serialization { what, source })
    };
    match fmt {
        Structured::Yaml => {
            let value = serde_json::to_value(value).map_err(|e| fail(e.into()))?;
            to_yaml(&value).map_err(|e| fail(e.into()))
        }
        Structured::Json => {
            let mut s = serde_json::to_string_pretty(value).map_err(|e| fail(e.into()))?;
            s.push('\n');
            Ok(s)
        }
    }
}

/// The error for `-o name` on a command whose output is a report rather than a
/// resource. `what` is the full phrase naming the report and the alternative,
/// e.g. `"status report as -o name (status is a report, not a resource; use -o json)"`.
pub fn not_a_resource(what: &'static str) -> crate::error::CliError {
    crate::error::CliError::Ops(kopiur_ops::OpsError::Serialization {
        what,
        source: Box::new(std::io::Error::other("unsupported output format")),
    })
}

/// Every `-o` value the plugin accepts. Dispatchers `match` this exhaustively,
/// so adding a format forces every command to handle it.
#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum OutputFormat {
    /// Human-readable columns (the default).
    #[default]
    Table,
    /// Table plus the extra detail columns.
    Wide,
    /// Kubernetes objects as YAML (a `v1/List` for list commands).
    Yaml,
    /// Kubernetes objects as JSON (a `v1/List` for list commands).
    Json,
    /// `<resource>.<group>/<name>` lines, like `kubectl -o name`.
    Name,
}

/// A padded-column table. Cells are plain strings; rendering left-aligns each
/// column to its widest cell with a two-space gap, like `kubectl get`.
pub struct Table {
    headers: Vec<&'static str>,
    rows: Vec<Vec<String>>,
}

impl Table {
    /// Start a table with the given column headers.
    pub fn new(headers: Vec<&'static str>) -> Self {
        Self {
            headers,
            rows: Vec::new(),
        }
    }

    /// Append one row. Must have exactly as many cells as there are headers —
    /// a mismatch is a programming error, caught loudly in tests.
    pub fn push(&mut self, row: Vec<String>) {
        assert_eq!(
            row.len(),
            self.headers.len(),
            "table row width must match headers"
        );
        self.rows.push(row);
    }

    /// Number of data rows.
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// True when no data rows have been added.
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// Render with each column padded to its widest cell, two-space gaps, and
    /// no trailing whitespace.
    pub fn render(&self) -> String {
        let cols = self.headers.len();
        let mut widths: Vec<usize> = self.headers.iter().map(|h| h.len()).collect();
        for row in &self.rows {
            for (i, cell) in row.iter().enumerate() {
                widths[i] = widths[i].max(cell.len());
            }
        }
        let mut out = String::new();
        let write_row = |cells: Vec<&str>, out: &mut String| {
            for (i, cell) in cells.iter().enumerate() {
                if i + 1 == cols {
                    out.push_str(cell);
                } else {
                    out.push_str(&format!("{cell:<width$}  ", width = widths[i]));
                }
            }
            // No trailing spaces even when the last cell is short.
            while out.ends_with(' ') {
                out.pop();
            }
            out.push('\n');
        };
        write_row(self.headers.to_vec(), &mut out);
        for row in &self.rows {
            write_row(row.iter().map(String::as_str).collect(), &mut out);
        }
        out
    }
}

/// Humanize an age the way `kubectl get` does: the largest single unit
/// (`42s`, `12m`, `5h`, `3d`, `2y`). Takes `now` explicitly so it is
/// deterministic and testable.
pub fn human_age(then: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let secs = (now - then).num_seconds().max(0);
    match secs {
        s if s < 120 => format!("{s}s"),
        s if s < 60 * 60 => format!("{}m", s / 60),
        s if s < 48 * 60 * 60 => format!("{}h", s / 3600),
        s if s < 365 * 24 * 60 * 60 => format!("{}d", s / 86400),
        s => format!("{}y", s / (365 * 24 * 60 * 60)),
    }
}

#[cfg(test)]
mod tests;
