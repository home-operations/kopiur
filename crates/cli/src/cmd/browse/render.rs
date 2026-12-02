//! Rendering a directory manifest as a table or structured output.

use kopiur_kopia::model::EntryKind;
use kopiur_kopia::{DirEntry, DirManifest};

use crate::error::CliError;
use crate::output::{EMPTY_CELL, OutputFormat, Structured, Table, human_bytes, structured};

/// Trim a kopia mtime (RFC3339 with nanoseconds) to a stable, second-precision
/// display form; unparseable values pass through verbatim. Pure.
pub(super) fn format_mtime(mtime: &str) -> String {
    match chrono::DateTime::parse_from_rfc3339(mtime) {
        Ok(t) => t.format("%Y-%m-%d %H:%M:%S").to_string(),
        Err(_) => mtime.to_string(),
    }
}

/// Human entry-type label. kopia's single letters are kept recognizable but
/// spelled out for the table. Pure.
pub(super) fn entry_type_label(kind: EntryKind) -> String {
    match kind {
        EntryKind::Dir => "dir".to_string(),
        EntryKind::File => "file".to_string(),
        EntryKind::Symlink => "symlink".to_string(),
        EntryKind::Other(raw) => raw,
    }
}

/// An entry's name as listed: directories carry a trailing `/`. Pure.
pub(super) fn listed_name(entry: &DirEntry) -> String {
    match entry.kind() {
        EntryKind::Dir => format!("{}/", entry.name),
        EntryKind::File | EntryKind::Symlink | EntryKind::Other(_) => entry.name.clone(),
    }
}

/// Render a directory manifest per the output format. Exhaustive over
/// [`OutputFormat`]. Pure.
pub fn render_manifest(manifest: &DirManifest, format: OutputFormat) -> Result<String, CliError> {
    match format {
        OutputFormat::Table | OutputFormat::Wide => {
            if manifest.entries.is_empty() {
                return Ok("(empty directory)\n".to_string());
            }
            let wide = format == OutputFormat::Wide;
            let mut headers = vec!["NAME", "TYPE", "SIZE", "MODIFIED"];
            if wide {
                headers.push("OBJECT");
            }
            let mut table = Table::new(headers);
            for e in &manifest.entries {
                let mut row = vec![
                    listed_name(e),
                    entry_type_label(e.kind()),
                    e.display_size()
                        .map(human_bytes)
                        .unwrap_or_else(|| EMPTY_CELL.to_string()),
                    e.mtime
                        .as_deref()
                        .map(format_mtime)
                        .unwrap_or_else(|| EMPTY_CELL.to_string()),
                ];
                if wide {
                    row.push(e.obj.clone());
                }
                table.push(row);
            }
            Ok(table.render())
        }
        // The manifest verbatim — what `kopia show` emitted, machine-readable.
        OutputFormat::Json => structured(manifest, Structured::Json, "directory manifest"),
        OutputFormat::Yaml => structured(manifest, Structured::Yaml, "directory manifest"),
        // `-o name`: bare entry names, one per line (dirs keep the `/` marker).
        OutputFormat::Name => Ok(manifest
            .entries
            .iter()
            .map(|e| format!("{}\n", listed_name(e)))
            .collect()),
    }
}
