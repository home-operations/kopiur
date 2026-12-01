//! Shared human-readable formatting for report cells and summary lines.
//!
//! One implementation, because a byte count rendered `1.5 KiB` in `kubectl
//! kopiur snapshots list` and `1536 B` in the web UI would be the same fact
//! told two ways. Everything here is pure and unit-tested.

/// Placeholder for an absent value in table cells, matching `kubectl`'s
/// `<none>`-adjacent convention without the angle brackets.
pub const EMPTY_CELL: &str = "-";

/// Humanize a byte count: `512 B`, `1.5 KiB`, `2.0 GiB`. Binary units, one
/// decimal, matching kopia's own reporting style.
pub fn human_bytes(bytes: i64) -> String {
    const UNITS: [&str; 5] = ["KiB", "MiB", "GiB", "TiB", "PiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = "";
    for u in UNITS {
        value /= 1024.0;
        unit = u;
        if value < 1024.0 {
            break;
        }
    }
    format!("{value:.1} {unit}")
}

#[cfg(test)]
mod tests;
