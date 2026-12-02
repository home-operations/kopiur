//! Action builders: pure "flags/intent → CR to apply" cores, one module per verb.

pub mod catalog;
pub mod recorded;
pub mod restore;
pub mod snapshot;

/// Render one failure block + log tail pair (the mover's last words) onto a
/// one-line failure summary: ` (<class>): <message>`, then the kopia stderr
/// tail and the log tail as headed blocks. Shared by the Snapshot and the
/// direct/per-claim Restore summaries. Pure.
pub(crate) fn push_failure_and_tail(
    out: &mut String,
    failure: Option<&kopiur_api::common::FailureBlock>,
    log_tail: Option<&str>,
) {
    if let Some(f) = failure {
        out.push_str(&format!(" ({}): {}", f.kopia_error_class, f.message));
        if let Some(stderr) = &f.stderr_tail {
            out.push_str(&format!("\n--- kopia stderr tail ---\n{stderr}"));
        }
    }
    if let Some(tail) = log_tail {
        out.push_str(&format!("\n--- log tail ---\n{tail}"));
    }
}
