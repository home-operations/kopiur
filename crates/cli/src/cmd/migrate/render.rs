//! Rendering: the per-field accounting for stderr and the YAML stream.

// The pure translation core lives in the `kopiur-migrate` crate. The bare
// `kopia::`/`translate::`/`volsync_types::` paths used throughout this file
// resolve through these aliases, so the call sites stay byte-identical.
use kopiur_migrate::translate;
use kopiur_ops::OpsError;

use super::Translated;
use crate::error::CliError;

/// Render the accounting for stderr. Pure.
pub(super) fn render_notes(translated: &[Translated]) -> String {
    let mut out = String::new();
    for t in translated {
        out.push_str(&format!("{}:\n", t.source));
        for note in &t.translation.notes {
            let line = match &note.disposition {
                translate::Disposition::Mapped { to } => {
                    format!("  mapped      {} -> {to}\n", note.field)
                }
                translate::Disposition::Unmappable { reason } => {
                    format!("  UNMAPPABLE  {}: {reason}\n", note.field)
                }
                translate::Disposition::Ignored { reason } => {
                    format!("  ignored     {}: {reason}\n", note.field)
                }
            };
            out.push_str(&line);
        }
    }
    out
}

/// Does any emitted object still carry a REPLACE_ME marker? Pure.
pub(super) fn has_placeholder(objects: &[serde_json::Value]) -> bool {
    objects
        .iter()
        .any(|o| serde_json::to_string(o).is_ok_and(|s| s.contains("REPLACE_ME")))
}

/// Render the emitted objects as a multi-doc YAML stream headed by the banner.
pub(super) fn render_yaml(objects: &[serde_json::Value], banner: &str) -> Result<String, CliError> {
    let mut out = String::from(banner);
    out.push('\n');
    for obj in objects {
        out.push_str("---\n");
        out.push_str(&crate::output::to_yaml(obj).map_err(|e| {
            CliError::Ops(OpsError::Serialization {
                what: "translated manifest",
                source: e.into(),
            })
        })?);
    }
    Ok(out)
}
