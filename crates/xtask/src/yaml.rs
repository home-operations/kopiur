//! The one YAML emitter every generated artifact goes through, so CRDs and RBAC
//! share a single formatting policy.

/// Serialize `value` as YAML the way `kubectl` does: one physical line per single-line string, never wrapped into a folded
/// `>-` block. Multi-line strings still render as `|` literal blocks.
pub fn to_string<T: serde::Serialize>(value: &T) -> Result<String, serde_saphyr::SerializeError> {
    let mut options = serde_saphyr::SerializerOptions::default();
    options.folded_wrap_chars = usize::MAX;
    serde_saphyr::to_string_with_options(value, options)
}

/// Read and parse a checked-in YAML file at `rel` (workspace-relative) — the
/// one loader behind every ratchet's allowlist/baseline.
pub fn load_checked_in<T: serde::de::DeserializeOwned>(rel: &str) -> anyhow::Result<T> {
    load_file(&crate::paths::workspace_root().join(rel))
}

/// [`load_checked_in`] for an absolute path. A read or parse failure names the
/// file, so a bad edit to an allowlist points straight at it.
pub fn load_file<T: serde::de::DeserializeOwned>(p: &std::path::Path) -> anyhow::Result<T> {
    use anyhow::Context;
    let raw = std::fs::read_to_string(p).with_context(|| format!("reading {}", p.display()))?;
    serde_saphyr::from_str(&raw).with_context(|| format!("parsing {}", p.display()))
}

#[cfg(test)]
mod tests;
